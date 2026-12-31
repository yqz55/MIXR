//! Foreground video input only. Winit owns the raw mouse registration and
//! SetCapture/ReleaseCapture. The video HWND's subclass preserves Windows
//! button positions, VKs (including Ctrl+C/X/V) and horizontal wheel signs.
mod game;
use eframe::egui::{Context, Event, Key, MouseWheelUnit, PointerButton, Pos2, Rect, pos2};
use game::GameMouse;
use mixr_media::Input;
use mixr_runtime::{Command, Session};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::Rc,
    sync::atomic::{AtomicUsize, Ordering},
    time::{Duration, Instant},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, WPARAM},
    System::Threading::GetCurrentThreadId,
    UI::{
        Input::KeyboardAndMouse::{
            GetCapture, GetFocus, GetKeyState, IsWindowEnabled, VK_CONTROL, VK_F8, VK_MENU,
            VK_SHIFT,
        },
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

const CLICK: Duration = Duration::from_millis(1800);
const SIGNAL: Duration = Duration::from_secs(2);
const MAX_MESSAGES: usize = 160;

enum Message {
    Move(Pos2),
    Button(Pos2, u8, bool),
    Key(u8, bool, bool),
    Wheel(i16, bool),
    Toggle,
    CaptureLost,
    Cancel,
}

#[derive(Default)]
struct Inbox {
    id: usize,
    scale: f32,
    pending: Vec<Message>,
    shortcut_z: bool,
    game: Option<GameMouse>,
}

// Only one tab per UI thread can receive input. A scalar cookie identifies
// this registration so tab moves and window destruction never leave a dangling
// pointer in comctl32. All messages are also passed through to winit.
thread_local! {
    static INBOX: RefCell<Inbox> = RefCell::new(Inbox::default());
}

unsafe extern "system" fn dispatch(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    let _ = INBOX.try_with(|cell| {
        let Ok(mut inbox) = cell.try_borrow_mut() else {
            return;
        };
        if inbox.id != id {
            return;
        }
        let pos = || pos2(l as i16 as f32, (l >> 16) as i16 as f32) / inbox.scale;
        let event = match msg {
            WM_NCDESTROY => {
                *inbox = Inbox::default();
                return;
            }
            WM_SHOWWINDOW | WM_ENABLE | WM_ACTIVATEAPP if w == 0 => Message::Cancel,
            WM_KILLFOCUS | WM_CANCELMODE | WM_ENTERSIZEMOVE | WM_ENTERMENULOOP => Message::Cancel,
            WM_CAPTURECHANGED if l as HWND != hwnd => Message::CaptureLost,
            _ if unsafe { GetForegroundWindow() != hwnd || GetFocus() != hwnd } => return,
            WM_MOUSEMOVE => Message::Move(pos()),
            WM_LBUTTONDOWN | WM_LBUTTONUP | WM_LBUTTONDBLCLK => {
                Message::Button(pos(), 1, msg != WM_LBUTTONUP)
            }
            WM_MBUTTONDOWN | WM_MBUTTONUP | WM_MBUTTONDBLCLK => {
                Message::Button(pos(), 2, msg != WM_MBUTTONUP)
            }
            WM_RBUTTONDOWN | WM_RBUTTONUP | WM_RBUTTONDBLCLK => {
                Message::Button(pos(), 3, msg != WM_RBUTTONUP)
            }
            WM_XBUTTONDOWN | WM_XBUTTONUP | WM_XBUTTONDBLCLK if matches!(w >> 16, 1 | 2) => {
                Message::Button(pos(), 3 + (w >> 16) as u8, msg != WM_XBUTTONUP)
            }
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                Message::Wheel((w >> 16) as i16, msg == WM_MOUSEHWHEEL)
            }
            WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP if (8..=254).contains(&w) => {
                let down = matches!(msg, WM_KEYDOWN | WM_SYSKEYDOWN);
                let repeated = l & (1 << 30) != 0;
                let chord = w == b'Z' as usize && (inbox.shortcut_z || (down && game_chord()));
                if chord {
                    inbox.shortcut_z = down;
                }
                if w == VK_F8 as usize || chord {
                    if !down || repeated {
                        return;
                    }
                    Message::Toggle
                } else {
                    Message::Key(w as u8, l & (1 << 24) != 0, down)
                }
            }
            _ => return,
        };
        // The raw target and this HWND are dispatched on the same UI thread.
        // Send locked clicks/keys here so no UI frame can reorder them past motion.
        if let Some(game) = &mut inbox.game
            && game.dispatch(&event)
        {
            return;
        }
        let Inbox {
            pending: q, game, ..
        } = &mut *inbox;
        if matches!(event, Message::Move(_)) && matches!(q.last(), Some(Message::Move(_))) {
            q.pop();
        }
        if q.len() >= MAX_MESSAGES || matches!(event, Message::Cancel) {
            if let Some(game) = game {
                game.cancel();
            }
            q.clear();
            q.push(Message::Cancel);
        } else if !matches!(q.first(), Some(Message::Cancel)) {
            q.push(event);
        }
    });
    unsafe { DefSubclassProc(hwnd, msg, w, l) }
}

fn game_chord() -> bool {
    [VK_CONTROL, VK_MENU, VK_SHIFT]
        .into_iter()
        .all(|key| unsafe { GetKeyState(key as i32) < 0 })
}

struct Tap {
    hwnd: usize,
    id: usize,
}
impl Tap {
    fn attach(hwnd: HWND, scale: f32) -> Option<Self> {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        if unsafe { SetWindowSubclass(hwnd, Some(dispatch), id, 0) } == 0 {
            return None;
        }
        INBOX.with(|cell| {
            cell.replace(Inbox {
                id,
                scale,
                ..Default::default()
            })
        });
        Some(Self {
            hwnd: hwnd as usize,
            id,
        })
    }

    fn take(&self, hwnd: HWND, scale: f32) -> Option<(Vec<Message>, Option<GameMouse>)> {
        INBOX.with(|cell| {
            let mut inbox = cell.borrow_mut();
            if self.hwnd != hwnd as usize || inbox.id != self.id {
                return None;
            }
            inbox.scale = scale;
            Some((std::mem::take(&mut inbox.pending), inbox.game.take()))
        })
    }
    fn arm(&self, game: GameMouse) -> bool {
        INBOX.with(|cell| {
            let mut inbox = cell.borrow_mut();
            if inbox.id != self.id || matches!(inbox.pending.first(), Some(Message::Cancel)) {
                return false;
            }
            inbox.game = Some(game);
            true
        })
    }
}
impl Drop for Tap {
    fn drop(&mut self) {
        unsafe {
            RemoveWindowSubclass(self.hwnd as HWND, Some(dispatch), self.id);
        }
        let _ = INBOX.try_with(|cell| {
            if let Ok(mut inbox) = cell.try_borrow_mut()
                && inbox.id == self.id
            {
                *inbox = Inbox::default();
            }
        });
    }
}

pub(super) fn video_window() -> Option<HWND> {
    super::surface::parent().filter(|&hwnd| foreground(hwnd))
}

// Raw mouse callbacks can run between egui passes. In that case check the
// HWND captured at game lock acquisition, independent of the current scope.
fn foreground(hwnd: HWND) -> bool {
    unsafe {
        let mut pid = 0;
        !hwnd.is_null()
            && GetForegroundWindow() == hwnd
            && GetWindowThreadProcessId(hwnd, &mut pid) == GetCurrentThreadId()
            && pid == std::process::id()
            && GetFocus() == hwnd
            && IsIconic(hwnd) == 0
            && IsWindowVisible(hwnd) != 0
            && IsWindowEnabled(hwnd) != 0
    }
}

// Match Layout::calculate's separately rounded physical edges, including a
// fractional-DPI title height. The host decodes by integer division (floor),
// so round upwards here to hit the same pixel on a 1:1 video surface.
fn absolute_axis(v: f32, min: f32, max: f32, scale: f32) -> i16 {
    let first = (min * scale).round() as i64;
    let extent = ((max * scale).round() as i64 - first - 1).max(1);
    let px = ((v * scale).round() as i64 - first).clamp(0, extent);
    (px as u64 * 32767).div_ceil(extent as u64) as i16
}

#[derive(Default)]
struct Pressed {
    keys: BTreeMap<u8, bool>,
    buttons: u8,
}
impl Pressed {
    fn button(&mut self, n: u8, down: bool) -> bool {
        let mask = 1 << n;
        if down {
            self.buttons |= mask;
        } else if self.buttons & mask == 0 {
            return false;
        } else {
            self.buttons &= !mask;
        }
        true
    }
    fn key(&mut self, vk: u8, ext: bool, down: bool, send: &mut impl FnMut(Input)) {
        if down {
            self.keys.insert(vk, ext);
        } else if self.keys.remove(&vk).is_none() {
            return;
        }
        send(Input::Key(vk, ext, down));
    }
    fn release_buttons(&mut self, send: &mut impl FnMut(Input)) {
        for n in 1..=5 {
            if self.button(n, false) {
                send(Input::Button(n, false));
            }
        }
    }
    fn release(&mut self, send: &mut impl FnMut(Input)) {
        self.release_buttons(send);
        for (vk, ext) in std::mem::take(&mut self.keys) {
            send(Input::Key(vk, ext, false));
        }
    }
}

#[derive(Default)]
pub(super) struct NativeInput {
    tap: Option<Tap>,
    pressed: Pressed,
    signal_at: Option<Instant>,
    clicked: Option<Instant>,
    escaped: bool,
    requested: Option<Instant>,
}
impl NativeInput {
    pub(super) fn signal(&mut self, locked: bool) {
        self.signal_at = locked.then(Instant::now);
        if !locked {
            self.escaped = false;
        }
    }
    pub(super) fn reset(&mut self) {
        *self = Self::default();
    }
    pub(super) fn dragging(&self) -> bool {
        self.pressed.buttons != 0
    }

    // A click and the first move outside can both arrive between two paints.
    pub(super) fn engaged(&self, ctx: &Context, image: Rect, area: Rect) -> bool {
        self.dragging() || ctx.input(|i| i.events.iter().any(|e| {
            matches!(e, Event::PointerButton {pos, pressed:true, ..} if area.contains(*pos) && image.contains(*pos))
        }))
    }

    pub(super) fn request_lock(&mut self) {
        self.requested = Some(Instant::now());
    }
    pub(super) fn lock_requested(&self) -> bool {
        self.requested
            .is_some_and(|at| at.elapsed() < Duration::from_millis(550))
    }

    pub(super) fn process(
        &mut self,
        ctx: &Context,
        image: Rect,
        area: Rect,
        session: &Rc<Session>,
    ) -> Result<bool, ()> {
        let mut send = |event| session.send(Command::Input(event));
        let visible = image.intersect(area);
        let Some(hwnd) =
            video_window().filter(|_| ctx.input(|i| i.focused) && visible.is_positive())
        else {
            self.pressed.release(&mut send);
            self.reset();
            return Ok(false);
        };
        let scale = ctx.pixels_per_point();
        let signal = self.signal_at.is_some_and(|t| t.elapsed() < SIGNAL);
        if !signal {
            self.escaped = false;
        }
        let (pending, mut game) = self
            .tap
            .as_ref()
            .and_then(|t| t.take(hwnd, scale))
            .unwrap_or_else(|| {
                self.tap = Tap::attach(hwnd, scale);
                (self.initial_events(ctx), None)
            });
        // There is one owner of the pressed set, including keys held across F8.
        if let Some(locked) = &mut game {
            self.pressed = std::mem::take(&mut locked.pressed);
        }
        let mut lock = self.lock_requested();
        self.requested = None;
        let position = |p: Pos2| {
            Input::Absolute(
                absolute_axis(p.x, image.left(), image.right(), scale),
                absolute_axis(p.y, image.top(), image.bottom(), scale),
            )
        };
        for event in pending {
            match event {
                Message::Move(pos)
                    if game.is_none() && (visible.contains(pos) || self.dragging()) =>
                {
                    send(position(pos))
                }
                Message::Button(pos, n, down) => {
                    if down && !visible.contains(pos) && game.is_none() {
                        continue;
                    }
                    if !self.pressed.button(n, down) {
                        continue;
                    }
                    if game.is_none() {
                        if down && (n == 1 || n == 3) {
                            self.clicked = Some(Instant::now());
                        }
                        send(position(pos));
                    }
                    send(Input::Button(n, down));
                }
                Message::CaptureLost => self.pressed.release_buttons(&mut send),
                Message::Cancel => {
                    self.pressed.release(&mut send);
                    self.reset();
                    return Ok(false);
                }
                Message::Wheel(delta, horizontal) => send(Input::Wheel(delta, horizontal)),
                Message::Toggle => {
                    self.clicked = None;
                    if let Some(mut current) = game.take() {
                        current.release(true);
                        self.escaped = signal;
                    } else {
                        lock = !lock;
                    }
                }
                Message::Key(vk, ext, down) => self.pressed.key(vk, ext, down, &mut send),
                _ => {}
            }
        }
        if self.dragging() && unsafe { GetCapture() } != hwnd {
            self.pressed.release_buttons(&mut send);
        }
        if let Some(current) = &mut game {
            current.follow |= signal;
            if current.follow && !signal {
                current.release(true);
                return Ok(false);
            }
            if !current.refresh(visible, scale) {
                self.pressed.release(&mut send);
                return Err(());
            }
        } else if lock
            || (signal
                && !self.escaped
                && self.clicked.is_some_and(|t| t.elapsed() < CLICK)
                && ctx.input(|i| i.pointer.hover_pos().is_some_and(|v| visible.contains(v))))
        {
            self.clicked = None;
            self.escaped = false;
            let tap = self.tap.as_ref().ok_or(())?;
            game = Some(GameMouse::start(tap, session, visible, scale, signal).ok_or(())?);
        }
        if let Some(mut locked) = game {
            let tap = self.tap.as_ref().ok_or(())?;
            locked.pressed = std::mem::take(&mut self.pressed);
            if !tap.arm(locked) {
                return Err(());
            }
            ctx.request_repaint_after(Duration::from_millis(24));
            Ok(true)
        } else {
            Ok(false)
        }
    }

    // The press that first brought the pointer into the image precedes
    // installation of the subclass. Preserve it and any held modifiers.
    fn initial_events(&self, ctx: &Context) -> Vec<Message> {
        ctx.input(|i| {
            let mut result = Vec::new();
            for (code, down) in [
                (17, i.modifiers.ctrl),
                (16, i.modifiers.shift),
                (18, i.modifiers.alt),
            ] {
                if self.pressed.keys.contains_key(&code) != down {
                    result.push(Message::Key(code, false, down));
                }
            }
            for e in &i.events {
                let event = match e {
                    Event::PointerMoved(p) => Message::Move(*p),
                    Event::PointerButton {
                        pos,
                        button,
                        pressed,
                        ..
                    } => Message::Button(
                        *pos,
                        match button {
                            PointerButton::Primary => 1,
                            PointerButton::Middle => 2,
                            PointerButton::Secondary => 3,
                            PointerButton::Extra1 => 4,
                            PointerButton::Extra2 => 5,
                        },
                        *pressed,
                    ),
                    Event::MouseWheel { delta, unit, .. } => {
                        let horizontal = delta.x.abs() > delta.y.abs();
                        let value = if horizontal { -delta.x } else { delta.y };
                        let factor = if *unit == MouseWheelUnit::Point {
                            3.
                        } else {
                            120.
                        };
                        Message::Wheel((value * factor) as i16, horizontal)
                    }
                    Event::Key {
                        key,
                        physical_key,
                        pressed,
                        repeat,
                        ..
                    } => {
                        let Some(vk) = virtual_key(physical_key.unwrap_or(*key)) else {
                            continue;
                        };
                        if vk == VK_F8 as u8
                            || (vk == b'Z'
                                && i.modifiers.ctrl
                                && i.modifiers.alt
                                && i.modifiers.shift)
                        {
                            if !*pressed || *repeat {
                                continue;
                            }
                            Message::Toggle
                        } else {
                            Message::Key(vk, matches!(vk, 33..=46), *pressed)
                        }
                    }
                    Event::Copy | Event::Cut | Event::Paste(_) if i.modifiers.ctrl => {
                        let vk = match e {
                            Event::Copy => b'C',
                            Event::Cut => b'X',
                            _ => b'V',
                        };
                        result.push(Message::Key(vk, false, true));
                        Message::Key(vk, false, false)
                    }
                    _ => continue,
                };
                result.push(event);
            }
            result
        })
    }
}

fn virtual_key(k: Key) -> Option<u8> {
    use Key::*;
    Some(match k {
        Backspace => 8,
        Tab => 9,
        Enter => 13,
        Escape => 27,
        Space => 32,
        PageUp => 33,
        PageDown => 34,
        End => 35,
        Home => 36,
        ArrowLeft => 37,
        ArrowUp => 38,
        ArrowRight => 39,
        ArrowDown => 40,
        Insert => 45,
        Delete => 46,
        Semicolon => 186,
        Plus | Equals => 187,
        Comma => 188,
        Minus => 189,
        Period => 190,
        Slash => 191,
        Backtick => 192,
        OpenBracket => 219,
        Backslash => 220,
        CloseBracket => 221,
        Quote => 222,
        _ => {
            let name = format!("{k:?}");
            if name.len() == 1 && name.as_bytes()[0].is_ascii_uppercase() {
                name.as_bytes()[0]
            } else if let Some(n) = name.strip_prefix("Num") {
                48 + n.parse::<u8>().ok()?
            } else if let Some(n) = name.strip_prefix('F') {
                111 + n.parse::<u8>().ok()?
            } else {
                return None;
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_focus_between_tabs_cannot_forward_messages_from_a_stale_tap() {
        use super::super::surface::{TestWindow, with_title};
        let a = TestWindow::new("MIXR 1");
        let b = TestWindow::new("MIXR 2");
        let old = Tap::attach(a.0, 1.).unwrap();
        let current = Tap::attach(b.0, 1.5).unwrap();
        assert!(old.take(a.0, 1.).is_none());
        assert!(current.take(a.0, 1.).is_none());
        with_title("MIXR 2", || assert!(video_window().is_none()));
        unsafe {
            SendMessageW(a.0, WM_CANCELMODE, 0, 0);
        }
        drop(old);
        assert!(current.take(b.0, 1.5).unwrap().0.is_empty());
        unsafe {
            SendMessageW(b.0, WM_CANCELMODE, 0, 0);
        }
        assert!(matches!(
            current.take(b.0, 1.5).unwrap().0.as_slice(),
            [Message::Cancel]
        ));
    }

    #[test]
    fn hotspot_coordinates_survive_fractional_dpi_and_wire_rounding() {
        for scale in [1.0_f32, 1.25, 1.5, 1.75, 2.] {
            for pixels in [1080, 1440, 2160, 3440] {
                let min = super::super::TITLE_HEIGHT;
                let first = (min * scale).round();
                let max = (first + pixels as f32) / scale;
                for px in 0..pixels {
                    let v = (first + px as f32) / scale;
                    let wire = absolute_axis(v, min, max, scale);
                    let host = i32::from(wire) * (pixels - 1) / 32767;
                    assert_eq!(host, px, "scale {scale}, height {pixels}");
                }
                assert_eq!(absolute_axis(min - 2., min, max, scale), 0);
                assert_eq!(absolute_axis(max + 2., min, max, scale), 32767);
            }
        }
    }
}
