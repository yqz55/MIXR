//! The only component allowed to temporarily change the Windows audio policy.
//! A recording switch and a playback mute have independent lifetimes. Write
//! the undo information before the first change, including partial failures.
mod recovery;

use super::{
    Apartment,
    cable::{self, PolicyConfig, device_id},
};
use serde::{Deserialize, Serialize};
use std::{
    io,
    sync::{Mutex, MutexGuard},
};
use windows::{
    Win32::{
        Foundation::ERROR_NOT_FOUND,
        Media::Audio::{Endpoints::IAudioEndpointVolume, *},
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
    },
    core::{HSTRING, Interface},
};

const ROLES: [ERole; 3] = [eConsole, eMultimedia, eCommunications];
type Defaults = [Option<String>; 3];

trait AudioPolicy {
    fn current(&self, flow: EDataFlow, role: ERole) -> io::Result<Option<String>>;
    fn select(&self, flow: EDataFlow, id: &str, role: ERole) -> io::Result<()>;
    fn virtual_device(&self, id: &str) -> io::Result<bool>;
    fn muted(&self, id: &str) -> io::Result<bool>;
    fn mute(&self, id: &str, on: bool) -> io::Result<()>;

    fn snapshot(&self, flow: EDataFlow) -> io::Result<Defaults> {
        // Read all roles before any change. Windows can link console and multimedia.
        let mut ids = Defaults::default();
        for (slot, role) in ids.iter_mut().zip(ROLES) {
            *slot = self.current(flow, role)?;
        }
        Ok(ids)
    }
}

fn enumerator() -> io::Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_INPROC_SERVER) }
        .map_err(io::Error::other)
}

fn active_device(
    devices: &IMMDeviceEnumerator,
    id: &str,
    flow: EDataFlow,
) -> io::Result<IMMDevice> {
    if id.is_empty() || id.contains('\0') {
        return Err(io::ErrorKind::InvalidData.into());
    }
    unsafe {
        let device = devices
            .GetDevice(&HSTRING::from(id))
            .map_err(io::Error::other)?;
        let endpoint: IMMEndpoint = device.cast().map_err(io::Error::other)?;
        if endpoint.GetDataFlow().map_err(io::Error::other)? != flow
            || device.GetState().map_err(io::Error::other)? != DEVICE_STATE_ACTIVE
        {
            return Err(changed());
        }
        Ok(device)
    }
}

fn volume(devices: &IMMDeviceEnumerator, id: &str) -> io::Result<IAudioEndpointVolume> {
    let device = active_device(devices, id, eRender)?;
    unsafe { device.Activate(CLSCTX_INPROC_SERVER, None) }.map_err(io::Error::other)
}

impl AudioPolicy for IMMDeviceEnumerator {
    fn current(&self, flow: EDataFlow, role: ERole) -> io::Result<Option<String>> {
        match unsafe { self.GetDefaultAudioEndpoint(flow, role) } {
            Ok(device) => device_id(&device).map(Some),
            Err(e) if e.code() == ERROR_NOT_FOUND.to_hresult() => Ok(None),
            Err(e) => Err(io::Error::other(e)),
        }
    }

    fn select(&self, flow: EDataFlow, id: &str, role: ERole) -> io::Result<()> {
        active_device(self, id, flow)?;
        PolicyConfig::new()?.set_default(id, role)?;
        // The policy call can complete before the audio service publishes
        // the new default. Read it back without issuing a second write.
        for attempt in 0..=5 {
            if attempt != 0 {
                std::thread::sleep(std::time::Duration::from_millis(20));
            }
            if self.current(flow, role)?.as_deref() == Some(id) {
                return Ok(());
            }
        }
        Err(changed())
    }

    fn virtual_device(&self, id: &str) -> io::Result<bool> {
        let device = unsafe { self.GetDevice(&HSTRING::from(id)) }.map_err(io::Error::other)?;
        cable::is_cable(&device)
    }

    fn muted(&self, id: &str) -> io::Result<bool> {
        unsafe { volume(self, id)?.GetMute() }
            .map(|v| v.as_bool())
            .map_err(io::Error::other)
    }

    fn mute(&self, id: &str, on: bool) -> io::Result<()> {
        unsafe { volume(self, id)?.SetMute(on, std::ptr::null()) }.map_err(io::Error::other)
    }
}

// Keep trying the other roles when a headset has been unplugged or the
// communications role is unavailable. Never overwrite a new manual choice.
fn restore_defaults(
    audio: &impl AudioPolicy,
    flow: EDataFlow,
    before: &Defaults,
    target: Option<&str>,
) -> io::Result<()> {
    let mut result = Ok(());
    for (old, role) in before.iter().zip(ROLES) {
        let Some(old) = old else { continue };
        let restore = || -> io::Result<()> {
            // A missing current endpoint is not evidence that the user chose
            // a different one. Windows Audio may still be republishing devices.
            let now = audio.current(flow, role)?.ok_or_else(changed)?;
            if now != *old && target.is_none_or(|id| now == id) && audio.virtual_device(&now)? {
                audio.select(flow, old, role)?;
            }
            Ok(())
        };
        result = result.and(restore());
    }
    result
}

#[derive(Serialize, Deserialize)]
struct SetupDefaults {
    playback: Defaults,
    recording: Defaults,
}

impl SetupDefaults {
    fn restore(&self) -> io::Result<()> {
        let _com = Apartment::init()?;
        let audio = enumerator()?;
        restore_defaults(&audio, eRender, &self.playback, None).and(restore_defaults(
            &audio,
            eCapture,
            &self.recording,
            None,
        ))
    }
}

pub struct AudioInstallGuard {
    before: SetupDefaults,
    restored: std::cell::Cell<bool>,
}

impl AudioInstallGuard {
    pub fn begin() -> io::Result<Self> {
        let _com = Apartment::init()?;
        let audio = enumerator()?;
        Ok(Self {
            before: SetupDefaults {
                playback: audio.snapshot(eRender)?,
                recording: audio.snapshot(eCapture)?,
            },
            restored: std::cell::Cell::new(false),
        })
    }

    pub fn restore(&self) -> io::Result<()> {
        if !self.restored.get() {
            self.before.restore()?;
            self.restored.set(true);
        }
        Ok(())
    }

    pub fn defer_after_reboot(&self) -> io::Result<()> {
        recovery::defer(&self.before)
    }
}

impl Drop for AudioInstallGuard {
    fn drop(&mut self) {
        let _ = self.restore();
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
enum Change {
    Input { target: String, before: Defaults },
    Output { id: String, was_muted: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Direction {
    Input,
    Output,
}

fn changed() -> io::Error {
    io::Error::other("默认设备或静音状态已更改，已停止临时音频切换")
}

fn check_permission(authorized: &impl Fn() -> bool) -> io::Result<()> {
    if authorized() {
        Ok(())
    } else {
        Err(io::ErrorKind::PermissionDenied.into())
    }
}

impl Change {
    fn prepare(audio: &impl AudioPolicy, direction: Direction, id: &str) -> io::Result<Self> {
        match direction {
            Direction::Input => {
                if !audio.virtual_device(id)? {
                    return Err(changed());
                }
                let before = audio.snapshot(eCapture)?;
                Ok(Self::Input {
                    target: id.to_owned(),
                    before,
                })
            }
            Direction::Output => {
                if audio.current(eRender, eConsole)?.as_deref() != Some(id)
                    || audio.virtual_device(id)?
                {
                    return Err(changed());
                }
                Ok(Self::Output {
                    id: id.to_owned(),
                    was_muted: audio.muted(id)?,
                })
            }
        }
    }

    fn direction(&self) -> Direction {
        match self {
            Self::Input { .. } => Direction::Input,
            Self::Output { .. } => Direction::Output,
        }
    }

    fn apply(&self, audio: &impl AudioPolicy, authorized: &impl Fn() -> bool) -> io::Result<()> {
        match self {
            Self::Input { target, before } => {
                for (old, role) in before.iter().zip(ROLES) {
                    let now = audio.current(eCapture, role)?;
                    if now.as_ref() == Some(target) {
                        continue;
                    }
                    // Do not take over roles for which no default can be restored.
                    if now != *old || old.is_none() {
                        return Err(changed());
                    }
                    check_permission(authorized)?;
                    audio.select(eCapture, target, role)?;
                }
            }
            Self::Output { id, was_muted } => {
                if !was_muted {
                    if audio.current(eRender, eConsole)?.as_ref() != Some(id) || audio.muted(id)? {
                        return Err(changed());
                    }
                    check_permission(authorized)?;
                    audio.mute(id, true)?;
                }
                // A failure before this point does not own a mute. The caller
                // rechecks authorization and the new state after taking ownership.
                return Ok(());
            }
        }
        check_permission(authorized)?;
        self.check(audio)
    }

    fn check(&self, audio: &impl AudioPolicy) -> io::Result<()> {
        match self {
            Self::Input { target, .. } => {
                for role in ROLES {
                    if audio.current(eCapture, role)?.as_ref() != Some(target) {
                        return Err(changed());
                    }
                }
            }
            Self::Output { id, .. } => {
                if audio.current(eRender, eConsole)?.as_ref() != Some(id) || !audio.muted(id)? {
                    return Err(changed());
                }
            }
        }
        Ok(())
    }

    fn restore(&self, audio: &impl AudioPolicy) -> io::Result<()> {
        match self {
            Self::Input { target, before } => {
                restore_defaults(audio, eCapture, before, Some(target))
            }
            Self::Output { id, was_muted } => {
                if !was_muted && audio.muted(id)? {
                    audio.mute(id, false)?;
                }
                Ok(())
            }
        }
    }
}

struct Manager {
    running: bool,
    watch: Option<recovery::Watch>,
    active: [Option<Change>; 2],
}

static MANAGER: Mutex<Manager> = Mutex::new(Manager {
    running: false,
    watch: None,
    active: [None, None],
});

fn manager() -> MutexGuard<'static, Manager> {
    MANAGER.lock().unwrap_or_else(|e| e.into_inner())
}

pub(super) fn volume_write() -> io::Result<impl Drop> {
    let gate = manager();
    if gate.active[Direction::Output as usize].is_some() {
        return Err(io::Error::other("仅在主控端播放时无法调节被控端音量"));
    }
    Ok(gate)
}

impl Manager {
    fn release(&mut self, direction: Direction) {
        if let Some(change) = self.active[direction as usize].take() {
            // If the audio service is restarting, leave the record intact.
            // The watchdog and the next desktop startup can retry it.
            let _ = recovery::undo(&change);
        }
        if self.active.iter().all(Option::is_none) {
            self.watch = None;
        }
    }
}

/// Only created by the interactive workbench after its single-instance claim.
/// Closing the process must also handle detached inbound session threads.
pub struct AudioRouting(());

impl AudioRouting {
    pub fn start() -> Self {
        let mut gate = manager();
        let _ = recovery::recover(true);
        gate.running = true;
        Self(())
    }

    pub fn watch() -> io::Result<()> {
        recovery::watch()
    }
}

impl Drop for AudioRouting {
    fn drop(&mut self) {
        let mut gate = manager();
        gate.running = false;
        gate.release(Direction::Input);
        gate.release(Direction::Output);
    }
}

pub(super) struct Lease(Direction);

impl Lease {
    pub(super) fn microphone(
        audio: &IMMDeviceEnumerator,
        id: &str,
        authorized: impl Fn() -> bool,
    ) -> io::Result<Self> {
        Self::acquire(audio, Direction::Input, id, authorized)
    }

    pub(super) fn mute(
        audio: &IMMDeviceEnumerator,
        id: &str,
        authorized: impl Fn() -> bool,
    ) -> io::Result<Self> {
        Self::acquire(audio, Direction::Output, id, authorized)
    }

    fn acquire(
        audio: &IMMDeviceEnumerator,
        direction: Direction,
        id: &str,
        authorized: impl Fn() -> bool,
    ) -> io::Result<Self> {
        let mut gate = manager();
        check_permission(&authorized)?;
        let slot = direction as usize;
        // A second visitor must not mix microphones, or save the first
        // visitor's temporary selection as the original device.
        if !gate.running || gate.active[slot].is_some() {
            return Err(io::Error::other("音频设备正在使用中"));
        }
        if gate.watch.is_none() {
            gate.watch = Some(recovery::Watch::start()?);
        }
        let result = (|| {
            recovery::retry(direction, Some(id))?;
            let change = Change::prepare(audio, direction, id)?;
            check_permission(&authorized)?;
            recovery::save(&change)?;
            let applied = change.apply(audio, &authorized);
            if applied.is_err() && direction == Direction::Output {
                recovery::clear(&change)?;
                return applied;
            }
            gate.active[slot] = Some(change);
            applied?;
            check_permission(&authorized)?;
            gate.active[slot].as_ref().unwrap().check(audio)
        })();
        if let Err(error) = result {
            gate.release(direction);
            return Err(error);
        }
        Ok(Self(direction))
    }

    pub(super) fn check(&self, audio: &IMMDeviceEnumerator) -> io::Result<()> {
        let mut gate = manager();
        if !gate.watch.as_mut().is_some_and(recovery::Watch::alive) {
            return Err(io::Error::other("音频恢复进程已退出"));
        }
        gate.active[self.0 as usize]
            .as_ref()
            .ok_or_else(changed)?
            .check(audio)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        manager().release(self.0);
    }
}

#[cfg(test)]
mod tests;
