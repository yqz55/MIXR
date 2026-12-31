//! Only the workbench writes session records. A second, hidden invocation
//! of the same binary owns the read end of a pipe. Windows closes the write
//! end even on TerminateProcess, when Rust destructors cannot run.
use super::*;
use std::{
    fs::{self, File},
    io::{Read, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::{Child, Command, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use windows::Win32::System::{SystemInformation::GetTickCount64, Threading::CREATE_NO_WINDOW};
use winreg::{RegKey, enums::HKEY_CURRENT_USER};

const KEY: &str = r"Software\MIXR\Audio";
const INSTALL: &str = "SetupDefaults";
const SWITCH: [&str; 2] = ["TemporaryInput", "TemporaryMute"];

fn store(name: &str, record: &impl Serialize) -> io::Result<()> {
    let data = serde_json::to_string(record)?;
    if data.len() > 64 * 1024 {
        return Err(io::ErrorKind::InvalidData.into());
    }
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(KEY)?;
    key.set_value(name, &data)
}

fn read<T: serde::de::DeserializeOwned>(name: &str) -> io::Result<Option<T>> {
    let raw = RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(KEY)
        .and_then(|k| k.get_value::<String, _>(name));
    match raw {
        Ok(s) if s.len() <= 64 * 1024 => Ok(Some(serde_json::from_str(&s)?)),
        Ok(_) => Err(io::ErrorKind::InvalidData.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn remove(name: &str) -> io::Result<()> {
    let (key, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(KEY)?;
    key.delete_value(name)
}

fn now_ms() -> io::Result<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(io::Error::other)?
        .as_millis() as u64)
}

pub(super) fn defer(snapshot: &SetupDefaults) -> io::Result<()> {
    store(INSTALL, &(now_ms()?, snapshot))
}

// The wizard may launch the workbench immediately, before a pending driver
// has had a chance to load. Only consume its snapshot on a later boot.
fn rebooted(saved: u64, now: u64, uptime: u64) -> bool {
    now.saturating_sub(uptime) > saved
}

fn pending(direction: Direction) -> io::Result<Vec<Change>> {
    let items = read::<Vec<Change>>(SWITCH[direction as usize])?.unwrap_or_default();
    if items.iter().any(|item| item.direction() != direction) {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(items)
}

fn persist(direction: Direction, items: &[Change]) -> io::Result<()> {
    let key = SWITCH[direction as usize];
    if items.is_empty() {
        remove(key)
    } else {
        store(key, &items)
    }
}

pub(super) fn save(change: &Change) -> io::Result<()> {
    let mut items = pending(change.direction())?;
    items.push(change.clone());
    persist(change.direction(), &items)
}

pub(super) fn clear(change: &Change) -> io::Result<()> {
    let mut items = pending(change.direction())?;
    items.retain(|other| {
        matches!((change, other),
        (Change::Output { id: a, .. }, Change::Output { id: b, .. }) if a != b)
    });
    persist(change.direction(), &items)
}

pub(super) fn undo(change: &Change) -> io::Result<()> {
    let _com = Apartment::init()?;
    change.restore(&enumerator()?)?;
    clear(change)
}

// A USB headset unplugged while muted may come back later. Preserve its
// record without blocking temporary mute on the new default speaker.
fn retry_pending(
    items: &mut Vec<Change>,
    requested: Option<&str>,
    mut restore: impl FnMut(&Change) -> io::Result<()>,
) -> io::Result<()> {
    let mut result = Ok(());
    items.retain(|item| {
        let Err(error) = restore(item) else {
            return false;
        };
        if !matches!(item, Change::Output { id, .. } if requested.is_some_and(|v| id != v)) {
            result = Err(error);
        }
        true
    });
    result
}

pub(super) fn retry(direction: Direction, requested: Option<&str>) -> io::Result<()> {
    let mut items = pending(direction)?;
    if items.is_empty() {
        return Ok(());
    }
    let count = items.len();
    let _com = Apartment::init()?;
    let audio = enumerator()?;
    let result = retry_pending(&mut items, requested, |item| item.restore(&audio));
    if items.len() != count {
        persist(direction, &items)?;
    }
    result
}

// Serializes the watchdog, a newly started workbench and another interactive
// Windows session of the same user. A crash releases the file lock in the OS.
fn exclusive() -> io::Result<File> {
    let home = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(io::ErrorKind::NotFound)?)
        .join("MIXR-Rust");
    fs::create_dir_all(&home)?;
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(home.join("audio.lock"))?;
    file.try_lock()?;
    Ok(file)
}

pub(super) fn recover(startup: bool) -> io::Result<()> {
    let _exclusive = exclusive()?;
    let streams = retry(Direction::Input, None).and(retry(Direction::Output, None));
    if startup
        && let Some((saved, snapshot)) = read::<(u64, SetupDefaults)>(INSTALL)?
        && rebooted(saved, now_ms()?, unsafe { GetTickCount64() })
    {
        snapshot.restore()?;
        remove(INSTALL)?;
    }
    streams
}

pub(super) struct Watch {
    _exclusive: File,
    child: Child,
}

impl Watch {
    pub(super) fn start() -> io::Result<Self> {
        let lock = exclusive()?;
        let mut child = Command::new(std::env::current_exe()?)
            .arg("--audio-watch")
            .creation_flags(CREATE_NO_WINDOW.0)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()?;
        let mut out = child.stdout.take().unwrap();
        let (ready, ack) = mpsc::channel();
        thread::Builder::new()
            .name("mixr-audio-watch".into())
            .spawn(move || {
                let mut byte = [0];
                if out.read_exact(&mut byte).is_ok() && byte == [1] {
                    let _ = ready.send(());
                }
            })?;
        // Fail before touching audio when the helper cannot be loaded.
        if ack.recv_timeout(Duration::from_secs(3)).is_err() || child.try_wait()?.is_some() {
            return Err(io::Error::other("音频恢复进程启动失败"));
        }
        Ok(Self {
            _exclusive: lock,
            child,
        })
    }

    pub(super) fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        // No recovery on an ordinary close. In particular a rapid off/on
        // must not race a previous helper for the same user's lock.
        if SWITCH
            .iter()
            .all(|name| matches!(read::<Vec<Change>>(name), Ok(None)))
            && let Some(pipe) = self.child.stdin.as_mut()
        {
            let _ = pipe.write_all(&[1]);
        }
    }
}

pub(super) fn watch() -> io::Result<()> {
    let mut out = io::stdout().lock();
    out.write_all(&[1])?;
    out.flush()?;
    drop(out);
    // A byte disarms the helper. EOF signals a crash or unfinished cleanup.
    // Neither endpoint IDs nor audio samples are sent over this pipe.
    if io::stdin().read(&mut [0]).is_ok_and(|n| n > 0) {
        return Ok(());
    }
    for _ in 0..10 {
        if recover(false).is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(120));
    }
    recover(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opening_workbench_before_reboot_does_not_consume_the_snapshot() {
        assert!(!rebooted(8000, 9000, 4000));
        assert!(!rebooted(8000, 8000, 3000));
        assert!(rebooted(8000, 15000, 3000));
        assert!(!rebooted(8000, 2000, 4000));
    }

    #[test]
    fn missing_headset_keeps_its_own_recovery_without_blocking_other_outputs() {
        let muted = |id: &str| Change::Output {
            id: id.into(),
            was_muted: false,
        };
        let mut items = vec![muted("headset"), muted("speaker")];
        let restore = |item: &Change| {
            if matches!(item, Change::Output {id, ..} if id == "headset") {
                Err(io::ErrorKind::NotFound.into())
            } else {
                Ok(())
            }
        };
        retry_pending(&mut items, Some("speaker"), restore).unwrap();
        assert_eq!(items.len(), 1);
        assert!(retry_pending(&mut items, Some("headset"), restore).is_err());
        assert!(retry_pending(&mut items, None, restore).is_err());
        retry_pending(&mut items, None, |_| Ok(())).unwrap();
        assert!(items.is_empty());
    }
}
