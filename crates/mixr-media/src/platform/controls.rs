use super::optional;
use crate::{Area, Frame, Input, Op, invalid};
use std::{
    collections::{BTreeMap, BTreeSet},
    io,
    pin::Pin,
    time::{Duration, Instant},
};
use vigem_client::{Client, TargetId, XGamepad, XRequestNotification, XTarget};
use windows::Win32::{
    Foundation::HANDLE,
    System::{Shutdown::LockWorkStation, StationsAndDesktops::*, Threading::GetCurrentThreadId},
    UI::{
        Input::{KeyboardAndMouse::*, XboxController::*},
        WindowsAndMessaging::*,
    },
};

/// Do not move a remote controller or capture worker to another input desktop.
pub fn desktop_active() -> bool {
    fn name(desk: HDESK) -> Option<Vec<u16>> {
        let mut buf = [0u16; 256];
        unsafe {
            GetUserObjectInformationW(
                HANDLE(desk.0),
                UOI_NAME,
                Some(buf.as_mut_ptr().cast()),
                512,
                None,
            )
            .ok()?;
        }
        let end = buf.iter().position(|&c| c == 0)?;
        (end > 0).then(|| buf[..end].to_vec())
    }
    unsafe {
        let Ok(current) = GetThreadDesktop(GetCurrentThreadId()) else {
            return false;
        };
        let Ok(input) = OpenInputDesktop(DESKTOP_CONTROL_FLAGS(0), false, DESKTOP_READOBJECTS)
        else {
            return false;
        };
        let active = name(input);
        let _ = CloseDesktop(input);
        active.is_some() && active == name(current)
    }
}

fn key(code: u8, extended: bool, down: bool) -> bool {
    let k = KEYBDINPUT {
        wVk: VIRTUAL_KEY(code as u16),
        dwFlags: KEYBD_EVENT_FLAGS(extended as u32 | if down { 0 } else { 2 }),
        ..Default::default()
    };
    unsafe {
        SendInput(
            &[INPUT {
                r#type: INPUT_KEYBOARD,
                Anonymous: INPUT_0 { ki: k },
            }],
            size_of::<INPUT>() as i32,
        ) == 1
    }
}
fn mouse(x: i32, y: i32, data: i32, flags: u32) -> bool {
    let m = MOUSEINPUT {
        dx: x,
        dy: y,
        mouseData: data as u32,
        dwFlags: MOUSE_EVENT_FLAGS(flags),
        ..Default::default()
    };
    unsafe {
        SendInput(
            &[INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 { mi: m },
            }],
            size_of::<INPUT>() as i32,
        ) == 1
    }
}
fn button(id: u8, down: bool) -> bool {
    let flag = [0, 2, 32, 8, 128, 128][id as usize];
    mouse(0, 0, id.saturating_sub(3) as i32, flag << (!down as u32))
}
fn absolute_axis(v: i16, start: i32, n: u32, origin: i64, size: i64) -> Option<i32> {
    let offset = start as i64 - origin;
    if v < 0 || n < 2 || size < 2 || offset < 0 || offset + n as i64 > size {
        return None;
    }
    let pixel = offset + (v as i64 * (n as i64 - 1) + 16383) / 32767;
    // SendInput splits the virtual desktop into 65536 units. Aim at the
    // pixel's center so the first column cannot round into the adjacent tab.
    let normalized = ((2 * pixel + 1) * 32768 + (size - 1) / 2) / size;
    Some(normalized.min(65535) as i32)
}
fn absolute(x: i16, y: i16, area: Area) {
    let metric = |ix| unsafe { GetSystemMetrics(ix) as i64 };
    if let (Some(x), Some(y)) = (
        absolute_axis(
            x,
            area.x,
            area.width,
            metric(SM_XVIRTUALSCREEN),
            metric(SM_CXVIRTUALSCREEN),
        ),
        absolute_axis(
            y,
            area.y,
            area.height,
            metric(SM_YVIRTUALSCREEN),
            metric(SM_CYVIRTUALSCREEN),
        ),
    ) {
        mouse(x, y, 0, 0xc001);
    }
}

const PAD_STATE_BYTES: usize = 12;
const PAD_UNAVAILABLE: i32 = -1;
const STOP_MOTORS: i32 = 0x10000;

#[derive(Default)]
pub struct InputReceiver {
    held: BTreeMap<u8, bool>,
    buttons: BTreeSet<u8>,
    gamepad: Option<Pad>,
    retry: Option<Instant>,
}
impl InputReceiver {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn release(&mut self) {
        self.release_keyboard();
        self.release_gamepad();
    }
    /// Release only this session's keys and mouse buttons.
    pub fn release_keyboard(&mut self) {
        if (!self.held.is_empty() || !self.buttons.is_empty()) && desktop_active() {
            for (&vk, &extended) in &self.held {
                key(vk, extended, false);
            }
            for &id in &self.buttons {
                button(id, false);
            }
        }
        self.held.clear();
        self.buttons.clear();
    }
    pub fn release_gamepad(&mut self) {
        // Dropping Pad cancels its notification and unplugs its ViGEm target.
        self.gamepad = None;
        self.retry = None;
    }
    /// The caller supplies the permission for this frame's input device.
    pub fn apply(&mut self, frame: &Frame, area: Area, allowed: bool) -> io::Result<Option<Frame>> {
        // An unplug has no payload. A neutral but connected controller still
        // sends a full state with all axes and buttons at zero.
        if frame.op == Op::Gamepad && (!allowed || frame.data.is_empty()) {
            self.release_gamepad();
            return Ok(None);
        }
        // During a mode switch or unplug, dropping only the motion event
        // would leave a click on the previously focused monitor.
        let no_target = frame.op == Op::Input && (area.width < 2 || area.height < 2);
        if (!allowed && frame.op != Op::ReleaseInput) || no_target {
            self.release_keyboard();
            return Ok(None);
        }
        if frame.op == Op::ReleaseInput || !desktop_active() {
            self.release();
            return Ok(None);
        }
        match frame.op {
            Op::Input => match Input::parse(&frame.data)? {
                Input::Absolute(x, y) => absolute(x, y, area),
                Input::Relative(x, y) => {
                    mouse(x.into(), y.into(), 0, 1);
                }
                Input::Wheel(n, h) => {
                    mouse(0, 0, n.into(), if h { 0x1000 } else { 0x800 });
                }
                Input::Key(vk, extended, true) => {
                    if key(vk, extended, true) {
                        self.held.insert(vk, extended);
                    }
                }
                Input::Key(vk, _, false) => {
                    if let Some(ext) = self.held.remove(&vk) {
                        key(vk, ext, false);
                    }
                }
                Input::Button(id, true) => {
                    if button(id, true) {
                        self.buttons.insert(id);
                    }
                }
                Input::Button(id, false) => {
                    if self.buttons.remove(&id) {
                        button(id, false);
                    }
                }
            },
            Op::Gamepad if frame.data.len() == PAD_STATE_BYTES => {
                if self.gamepad.is_none() {
                    if self
                        .retry
                        .is_some_and(|last| last.elapsed() < Duration::from_secs(10))
                    {
                        return Ok(None);
                    }
                    self.retry = Some(Instant::now());
                    self.gamepad = Pad::open().ok();
                }
                let feedback = self
                    .gamepad
                    .as_mut()
                    .and_then(|pad| pad.update(&frame.data).ok());
                if feedback.is_none() {
                    self.gamepad = None;
                }
                return Ok(feedback
                    .unwrap_or(Some(PAD_UNAVAILABLE))
                    .map(|v| Frame::control(Op::Feedback, v, 0)));
            }
            Op::Command if frame.a == 7 => {
                unsafe { LockWorkStation() }.map_err(io::Error::other)?
            }
            _ => return Err(invalid("unsupported input command")),
        }
        Ok(None)
    }
}
impl Drop for InputReceiver {
    fn drop(&mut self) {
        self.release();
    }
}

struct Pad {
    notification: Option<Pin<Box<XRequestNotification>>>,
    target: XTarget,
}
impl Pad {
    fn open() -> Result<Self, vigem_client::Error> {
        let mut target = XTarget::new(Client::connect()?, TargetId::XBOX360_WIRED);
        target.plugin()?;
        target.wait_ready()?;
        let mut notification = target.request_notification().ok().map(Box::pin);
        if let Some(request) = notification.as_mut() {
            request.as_mut().request();
        }
        Ok(Self {
            target,
            notification,
        })
    }
    fn update(&mut self, d: &[u8]) -> Result<Option<i32>, vigem_client::Error> {
        let axis = |i| i16::from_le_bytes([d[i], d[i + 1]]);
        self.target.update(&XGamepad {
            buttons: vigem_client::XButtons(axis(0) as u16),
            left_trigger: d[2],
            right_trigger: d[3],
            thumb_lx: axis(4),
            thumb_ly: axis(6),
            thumb_rx: axis(8),
            thumb_ry: axis(10),
        })?;
        if let Some(request) = self.notification.as_mut()
            && let Some(value) = request.as_mut().poll(false)?
        {
            request.as_mut().request();
            return Ok(Some(
                STOP_MOTORS | ((value.large_motor as i32) << 8) | value.small_motor as i32,
            ));
        }
        Ok(None)
    }
}

/// The session enables polling independently of keyboard and mouse permissions.
#[derive(Default)]
pub struct Controller {
    last: Option<(u32, Instant)>,
    vibrating: bool,
}
impl Controller {
    pub fn new() -> Self {
        Self::default()
    }
    pub fn poll(&mut self, enabled: bool) -> Option<Frame> {
        let mut state = XINPUT_STATE::default();
        if !enabled
            || optional::xinput().is_none_or(|pad| unsafe { (pad.read)(0, &mut state) } != 0)
        {
            self.feedback(STOP_MOTORS);
            return self.last.take().map(|_| Frame::control(Op::Gamepad, 0, 0));
        }
        if self.last.is_some_and(|(seq, t)| {
            seq == state.dwPacketNumber && t.elapsed() < Duration::from_millis(40)
        }) {
            return None;
        }
        self.last = Some((state.dwPacketNumber, Instant::now()));
        let p = state.Gamepad;
        let mut bytes = p.wButtons.0.to_le_bytes().to_vec();
        bytes.extend([p.bLeftTrigger, p.bRightTrigger]);
        for n in [p.sThumbLX, p.sThumbLY, p.sThumbRX, p.sThumbRY] {
            bytes.extend(n.to_le_bytes());
        }
        Some(Frame::new(Op::Gamepad, 0, 0, bytes))
    }
    pub fn feedback(&mut self, value: i32) {
        let value = if value == PAD_UNAVAILABLE {
            STOP_MOTORS
        } else {
            value
        };
        if !(STOP_MOTORS..=0x1ffff).contains(&value)
            || (value == STOP_MOTORS && !self.vibrating)
            || (value != STOP_MOTORS && self.last.is_none())
        {
            return;
        }
        let motors = XINPUT_VIBRATION {
            wLeftMotorSpeed: (((value >> 8) & 255) * 257) as u16,
            wRightMotorSpeed: ((value & 255) * 257) as u16,
        };
        self.vibrating = optional::xinput()
            .is_some_and(|pad| unsafe { (pad.write)(0, &motors) } == 0)
            && value != STOP_MOTORS;
    }
}
impl Drop for Controller {
    fn drop(&mut self) {
        self.feedback(STOP_MOTORS);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn adjacent_display_edges_map_inside_their_own_monitor() {
        // Two identical displays and a mixed layout with a negative origin.
        for (origin, widths) in [(0, [1920, 1920, 1920]), (-2560, [2560, 1920, 3840])] {
            let size = widths.iter().map(|&w| i64::from(w)).sum::<i64>();
            let mut start = origin;
            for width in widths {
                for (v, expected) in [(0, start), (32767, start + width as i32 - 1)] {
                    let pos = absolute_axis(v, start, width, origin.into(), size).unwrap();
                    let pixel = i64::from(pos) * size / 65536 + i64::from(origin);
                    assert_eq!(pixel, i64::from(expected));
                }
                start += width as i32;
            }
        }
        assert_eq!(absolute_axis(0, -1920, 1920, 0, 1920), None);
        assert_eq!(absolute_axis(0, 1920, 1920, 0, 1920), None);
        assert_eq!(absolute_axis(0, 0, 0, 0, 1920), None);
    }

    #[test]
    fn denying_keyboard_preserves_controller_retry() {
        let mut input = InputReceiver::new();
        input.retry = Some(Instant::now());
        input
            .apply(&Frame::control(Op::Input, 0, 0), Area::default(), false)
            .unwrap();
        assert!(input.retry.is_some());
        input.release();
        assert!(input.retry.is_none());
    }

    #[test]
    fn disabling_controller_sends_one_unplug_and_clears_retry() {
        let mut controller = Controller::new();
        controller.last = Some((1, Instant::now()));
        let unplug = controller.poll(false).unwrap();
        assert_eq!(unplug.op, Op::Gamepad);
        assert!(unplug.data.is_empty());
        assert!(controller.poll(false).is_none());

        let mut input = InputReceiver::new();
        input.retry = Some(Instant::now());
        input.apply(&unplug, Area::default(), true).unwrap();
        assert!(input.retry.is_none());
    }
}
