//! Foreground raw movement and ordinary Win32 buttons share one thread and
//! one session queue. Do not register a second mouse or replay egui deltas.
use super::{INBOX, Message, Pressed, Tap, video_window};
use eframe::egui::Rect;
use mixr_media::Input;
use mixr_runtime::{Command, Session};
use std::{
    ptr::null,
    rc::{Rc, Weak},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::Gdi::ClientToScreen,
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::{KeyboardAndMouse::GetFocus, *},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

// winit owns the mouse registration on its thread message window, not the
// video HWND. Observe only that registration without touching other devices.
fn raw_target() -> Option<HWND> {
    let mut devices = [RAWINPUTDEVICE::default(); 32];
    let mut count = devices.len() as u32;
    unsafe {
        let n = GetRegisteredRawInputDevices(
            devices.as_mut_ptr(),
            &mut count,
            size_of::<RAWINPUTDEVICE>() as u32,
        );
        let target = devices
            .get(..n as usize)?
            .iter()
            .find(|d| d.usUsagePage == 1 && d.usUsage == 2)?
            .hwndTarget;
        let mut pid = 0;
        (!target.is_null()
            && GetWindowThreadProcessId(target, &mut pid) == GetCurrentThreadId()
            && pid == std::process::id())
        .then_some(target)
    }
}

unsafe extern "system" fn raw_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    if msg == WM_INPUT && (w & 0xff) == RIM_INPUT as usize {
        let _ = INBOX.try_with(|cell| {
            if let Ok(mut inbox) = cell.try_borrow_mut()
                && inbox.id == id
                && let Some(game) = &mut inbox.game
                && game.target == hwnd
                && !game.stopped
            {
                let mut data = RAWINPUT::default();
                let mut len = size_of::<RAWINPUT>() as u32;
                let header = size_of::<RAWINPUTHEADER>() as u32;
                let got = unsafe {
                    GetRawInputData(
                        l as HRAWINPUT,
                        RID_INPUT,
                        (&raw mut data).cast(),
                        &mut len,
                        header,
                    )
                };
                if got != u32::MAX
                    && got >= header + size_of::<RAWMOUSE>() as u32
                    && data.header.dwType == RIM_TYPEMOUSE
                {
                    game.motion(unsafe { data.data.mouse });
                }
            }
        });
    }
    // winit still receives the packet and performs foreground WM_INPUT cleanup.
    unsafe { DefSubclassProc(hwnd, msg, w, l) }
}

fn motion(mouse: RAWMOUSE, mut send: impl FnMut(Input)) {
    // Tablets can report absolute coordinates in the same RAWMOUSE union.
    if mouse.usFlags & MOUSE_MOVE_ABSOLUTE != 0 {
        return;
    }
    let (mut x, mut y) = (mouse.lLastX, mouse.lLastY);
    if x.unsigned_abs().max(y.unsigned_abs()) > 65535 {
        return;
    }
    while x != 0 || y != 0 {
        let (dx, dy) = (x.clamp(-10000, 10000), y.clamp(-10000, 10000));
        send(Input::Relative(dx as i16, dy as i16));
        x -= dx;
        y -= dy;
    }
}

fn locked_event(event: &Message, pressed: &mut Pressed, mut send: impl FnMut(Input)) {
    match *event {
        Message::Button(_, n, down) if pressed.button(n, down) => send(Input::Button(n, down)),
        Message::Key(vk, ext, down) => pressed.key(vk, ext, down, &mut send),
        Message::Wheel(delta, horizontal) => send(Input::Wheel(delta, horizontal)),
        Message::CaptureLost => pressed.release_buttons(&mut send),
        _ => {}
    }
}

fn desktop() -> RECT {
    unsafe {
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        RECT {
            left,
            top,
            right: left + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: top + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        }
    }
}

fn same(a: RECT, b: RECT) -> bool {
    (a.left, a.top, a.right, a.bottom) == (b.left, b.top, b.right, b.bottom)
}

fn clip() -> Option<RECT> {
    let mut r = RECT::default();
    (unsafe { GetClipCursor(&mut r) } != 0).then_some(r)
}

fn center(visible: Rect, scale: f32, origin: POINT, bounds: RECT) -> Option<RECT> {
    let x = |v: f32| origin.x + (v * scale).round() as i32;
    let y = |v: f32| origin.y + (v * scale).round() as i32;
    let (left, right) = (
        x(visible.left()).max(bounds.left),
        x(visible.right()).min(bounds.right),
    );
    let (top, bottom) = (
        y(visible.top()).max(bounds.top),
        y(visible.bottom()).min(bounds.bottom),
    );
    if right - left < 16 || bottom - top < 16 {
        return None;
    }
    let (x, y) = (left + (right - left) / 2, top + (bottom - top) / 2);
    Some(RECT {
        left: x - 2,
        top: y - 2,
        right: x + 3,
        bottom: y + 3,
    })
}

fn region(hwnd: HWND, visible: Rect, scale: f32) -> Option<RECT> {
    let mut origin = POINT::default();
    unsafe {
        if ClientToScreen(hwnd, &mut origin) == 0 {
            return None;
        }
        let r = center(visible, scale, origin, desktop())?;
        let p = POINT {
            x: r.left + 2,
            y: r.top + 2,
        };
        (GetAncestor(WindowFromPoint(p), GA_ROOT) == hwnd).then_some(r)
    }
}

pub(super) struct GameMouse {
    hwnd: HWND,
    target: HWND,
    id: usize,
    session: Weak<Session>,
    pub(super) pressed: Pressed,
    pub(super) follow: bool,
    before: POINT,
    restriction: Option<RECT>,
    serviced: Instant,
    stopped: bool,
}

impl GameMouse {
    pub(super) fn start(
        tap: &Tap,
        session: &Rc<Session>,
        visible: Rect,
        scale: f32,
        follow: bool,
    ) -> Option<Self> {
        let hwnd = tap.hwnd as HWND;
        let mut before = POINT::default();
        let target = raw_target()?;
        let rect = region(hwnd, visible, scale)?;
        if video_window()? != hwnd
            || !same(clip()?, desktop())
            || unsafe { GetCursorPos(&mut before) } == 0
            || unsafe { SetWindowSubclass(target, Some(raw_proc), tap.id, 0) } == 0
        {
            return None;
        }
        let mut game = Self {
            hwnd,
            target,
            id: tap.id,
            session: Rc::downgrade(session),
            pressed: Pressed::default(),
            follow,
            before,
            restriction: None,
            serviced: Instant::now(),
            stopped: false,
        };
        if !game.apply(rect) || video_window()? != hwnd {
            return None;
        }
        unsafe {
            SetCursor(std::ptr::null_mut());
        }
        Some(game)
    }

    fn apply(&mut self, rect: RECT) -> bool {
        if unsafe { ClipCursor(&rect) } == 0 {
            return false;
        }
        self.restriction = Some(rect);
        clip().is_some_and(|active| same(active, rect))
    }

    // winit can clear its clip on cursor-enter or a cursor-icon change.
    // Reassert only on an unrestricted desktop, never over another owner's clip.
    fn verify(&mut self) -> bool {
        if self.stopped || unsafe { GetForegroundWindow() != self.hwnd || GetFocus() != self.hwnd }
        {
            return false;
        }
        match (self.restriction, clip()) {
            (Some(ours), Some(current)) => {
                same(current, ours) || (same(current, desktop()) && self.apply(ours))
            }
            _ => false,
        }
    }

    pub(super) fn refresh(&mut self, visible: Rect, scale: f32) -> bool {
        if !self.verify() || raw_target() != Some(self.target) {
            return false;
        }
        self.serviced = Instant::now();
        let Some(next) = region(self.hwnd, visible, scale) else {
            return false;
        };
        self.restriction.is_some_and(|r| same(next, r)) || self.apply(next)
    }

    fn sender(&mut self) -> Option<Rc<Session>> {
        if self.serviced.elapsed() < Duration::from_millis(500)
            && self.verify()
            && let Some(s) = self.session.upgrade()
        {
            return Some(s);
        }
        self.cancel();
        None
    }

    fn motion(&mut self, mouse: RAWMOUSE) {
        if let Some(session) = self.sender() {
            motion(mouse, |e| session.send(Command::Input(e)));
        }
    }

    pub(super) fn dispatch(&mut self, event: &Message) -> bool {
        if self.stopped {
            return false;
        }
        match event {
            Message::Toggle => {
                self.release(true);
                return false;
            }
            Message::Cancel => {
                self.cancel();
                return false;
            }
            Message::Move(_) => return true,
            _ => {}
        }
        if let Some(session) = self.sender() {
            locked_event(event, &mut self.pressed, |e| {
                session.send(Command::Input(e))
            });
        }
        true
    }

    pub(super) fn release(&mut self, restore: bool) {
        self.stopped = true;
        if let Some(rect) = self.restriction.take()
            && clip().is_some_and(|current| same(current, rect))
        {
            unsafe {
                if ClipCursor(null()) != 0
                    && restore
                    && super::foreground(self.hwnd)
                    && GetAncestor(WindowFromPoint(self.before), GA_ROOT) == self.hwnd
                {
                    SetCursorPos(self.before.x, self.before.y);
                }
            }
        }
    }

    pub(super) fn cancel(&mut self) {
        self.release(false);
        if let Some(session) = self.session.upgrade() {
            self.pressed
                .release(&mut |e| session.send(Command::Input(e)));
        }
    }
}
impl Drop for GameMouse {
    fn drop(&mut self) {
        self.cancel();
        unsafe {
            RemoveWindowSubclass(self.target, Some(raw_proc), self.id);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{Pos2, pos2};
    fn raw(x: i32, y: i32) -> RAWMOUSE {
        RAWMOUSE {
            lLastX: x,
            lLastY: y,
            ..Default::default()
        }
    }

    #[test]
    fn attach_to_existing_foreground_mouse_registration_without_replacing_it() {
        use std::ptr::null_mut;
        use windows_sys::core::w;

        // A message-only window in this test process stands in for winit.
        // Never focus it, move the cursor, or register for background input.
        let mut count = 0;
        let size = size_of::<RAWINPUTDEVICE>() as u32;
        unsafe {
            assert_eq!(
                GetRegisteredRawInputDevices(null_mut(), &mut count, size),
                0
            );
            assert_eq!(count, 0, "this test requires an isolated test process");
            let target = CreateWindowExW(
                0,
                w!("STATIC"),
                w!(""),
                0,
                0,
                0,
                0,
                0,
                HWND_MESSAGE,
                null_mut(),
                null_mut(),
                null_mut(),
            );
            assert!(!target.is_null());
            struct Registration(HWND);
            impl Drop for Registration {
                fn drop(&mut self) {
                    let remove = RAWINPUTDEVICE {
                        usUsagePage: 1,
                        usUsage: 2,
                        dwFlags: RIDEV_REMOVE,
                        hwndTarget: null_mut(),
                    };
                    unsafe {
                        RegisterRawInputDevices(&remove, 1, size_of::<RAWINPUTDEVICE>() as u32);
                        DestroyWindow(self.0);
                    }
                }
            }
            let _registration = Registration(target);
            let mouse = RAWINPUTDEVICE {
                usUsagePage: 1,
                usUsage: 2,
                dwFlags: RIDEV_DEVNOTIFY,
                hwndTarget: target,
            };
            assert_ne!(RegisterRawInputDevices(&mouse, 1, size), 0);
            assert_eq!(raw_target(), Some(target));
            assert!(
                std::thread::spawn(|| raw_target().is_none())
                    .join()
                    .unwrap()
            );
            assert_ne!(SetWindowSubclass(target, Some(raw_proc), 7, 0), 0);
            assert_ne!(RemoveWindowSubclass(target, Some(raw_proc), 7), 0);
            assert_eq!(raw_target(), Some(target));
        }
    }

    #[test]
    fn locked_mouse_keeps_motion_click_order_without_an_absolute_move() {
        let mut events = Vec::new();
        let mut pressed = Pressed::default();
        let mut send = |e| events.push(e);
        motion(raw(20, 0), &mut send);
        locked_event(&Message::Move(Pos2::ZERO), &mut pressed, &mut send);
        locked_event(
            &Message::Button(Pos2::ZERO, 1, true),
            &mut pressed,
            &mut send,
        );
        motion(raw(-5, 0), &mut send);
        locked_event(&Message::Wheel(120, true), &mut pressed, &mut send);
        locked_event(&Message::CaptureLost, &mut pressed, &mut send);
        locked_event(
            &Message::Button(Pos2::ZERO, 1, false),
            &mut pressed,
            &mut send,
        );
        assert_eq!(
            events,
            [
                Input::Relative(20, 0),
                Input::Button(1, true),
                Input::Relative(-5, 0),
                Input::Wheel(120, true),
                Input::Button(1, false)
            ]
        );
    }

    #[test]
    fn raw_input_does_not_merge_reverse_motion_or_accept_tablet_positions() {
        let mut events = Vec::new();
        let mut send = |e| events.push(e);
        for _ in 0..1000 {
            motion(raw(8, -4), &mut send);
            motion(raw(-8, 4), &mut send);
        }
        motion(
            RAWMOUSE {
                usFlags: MOUSE_MOVE_ABSOLUTE,
                ..raw(22, 12)
            },
            &mut send,
        );
        motion(raw(i32::MIN, 0), &mut send);
        motion(raw(65536, 0), &mut send);
        motion(raw(0, 0), &mut send);
        motion(raw(20001, -10001), &mut send);
        assert_eq!(events.len(), 2003);
        assert_eq!(
            &events[2000..],
            &[
                Input::Relative(10000, -10000),
                Input::Relative(10000, -1),
                Input::Relative(1, 0)
            ]
        );
    }

    #[test]
    fn five_pixel_clip_uses_visible_video_and_physical_coordinates() {
        let bounds = RECT {
            left: -1920,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        let origin = POINT { x: -1920, y: 0 };
        let visible = Rect::from_min_max(pos2(20., 42.), pos2(820., 642.));
        let r = center(visible, 1.5, origin, bounds).unwrap();
        assert_eq!((r.left, r.top, r.right, r.bottom), (-1292, 511, -1287, 516));
        let origin = POINT { x: 1500, y: 0 };
        let r = center(visible, 1., origin, bounds).unwrap();
        assert_eq!((r.left, r.right), (1718, 1723));
        assert!(center(visible, 1., POINT { x: 1889, y: 0 }, bounds).is_none());
    }
}
