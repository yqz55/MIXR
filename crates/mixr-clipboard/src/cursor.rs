use super::{Duration, Frame, Instant, Message, Op, invalid, io};
use mixr_media::{Area, desktop_active};
use mixr_transfer::records::CursorPosition;
use std::ptr::null_mut;
use windows_sys::Win32::{
    Foundation::RECT, Graphics::Gdi::MapWindowPoints, UI::WindowsAndMessaging::*,
};
const SHAPES: [usize; 14] = [
    32512, 32513, 32514, 32515, 32516, 32642, 32643, 32644, 32645, 32646, 32648, 32649, 32650,
    32651,
];

pub fn decode_cursor(frame: &Frame) -> io::Result<CursorPosition> {
    if frame.op != Op::Cursor || frame.data.len() > Op::Cursor.max_len() {
        return Err(invalid("invalid cursor frame"));
    }
    let p = CursorPosition::decode(frame.data.as_slice())
        .map_err(|_| invalid("invalid cursor record"))?;
    if p.mixr_shape as usize >= SHAPES.len()
        || !(0..=32767).contains(&p.x)
        || !(0..=32767).contains(&p.y)
    {
        return Err(invalid("invalid cursor position"));
    }
    Ok(p)
}

fn constrained(bounds: RECT, clip: RECT, client: RECT) -> bool {
    let contains = |r: RECT| {
        clip.left >= r.left && clip.right <= r.right && clip.top >= r.top && clip.bottom <= r.bottom
    };
    clip.left < clip.right
        && clip.top < clip.bottom
        && contains(bounds)
        && contains(client)
        && (bounds.left, bounds.top, bounds.right, bounds.bottom)
            != (clip.left, clip.top, clip.right, clip.bottom)
}
fn game_lock(info: &CURSORINFO) -> bool {
    unsafe {
        let h = GetForegroundWindow();
        let mut clip = RECT::default();
        let mut client = RECT::default();
        let p = info.ptScreenPos;
        if info.flags != 0
            || h.is_null()
            || IsWindowVisible(h) == 0
            || IsIconic(h) != 0
            || GetClipCursor(&mut clip) == 0
            || p.x < clip.left
            || p.x >= clip.right
            || p.y < clip.top
            || p.y >= clip.bottom
            || GetClientRect(h, &mut client) == 0
        {
            return false;
        }
        MapWindowPoints(h, null_mut(), (&mut client as *mut RECT).cast(), 2);
        let left = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let top = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let bounds = RECT {
            left,
            top,
            right: left + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            bottom: top + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        };
        h == GetForegroundWindow() && constrained(bounds, clip, client)
    }
}
fn project(area: Area, x: i32, y: i32) -> Option<(i32, i32)> {
    let axis = |n: i32, start: i32, len: u32| {
        let d = i64::from(n) - i64::from(start);
        if len < 2 || d < 0 || d >= i64::from(len) {
            return None;
        }
        Some((d * 32767 / (i64::from(len) - 1)) as i32)
    };
    Some((axis(x, area.x, area.width)?, axis(y, area.y, area.height)?))
}

#[derive(Default)]
pub struct Cursor {
    previous: Option<(Instant, CursorPosition)>,
    checked: Option<Instant>,
    input: bool,
    handles: Option<[usize; SHAPES.len()]>,
}
impl Cursor {
    pub fn set_input_allowed(&mut self, allowed: bool) {
        self.input = allowed;
    }
    pub fn poll(&mut self, area: Area) -> Option<Frame> {
        if self
            .checked
            .is_some_and(|t| t.elapsed() < Duration::from_millis(16))
        {
            return None;
        }
        self.checked = Some(Instant::now());
        if !desktop_active() {
            return None;
        }
        let mut info = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        if unsafe { GetCursorInfo(&mut info) } == 0 {
            return None;
        }
        let handles = self.handles.get_or_insert_with(|| {
            SHAPES.map(|id| unsafe { LoadCursorW(null_mut(), id as *const u16) as usize })
        });
        let shape = handles
            .iter()
            .position(|&h| h == info.hCursor as usize)
            .unwrap_or(0);
        let position = (info.flags == CURSOR_SHOWING)
            .then(|| project(area, info.ptScreenPos.x, info.ptScreenPos.y))
            .flatten();
        let (x, y) = position.unwrap_or_default();
        let record = CursorPosition {
            x,
            y,
            mixr_visible: position.is_some(),
            mixr_shape: shape as u32,
            mixr_game_lock: self.input && game_lock(&info),
        };
        if self.previous.is_some_and(|(time, last)| {
            last == record && time.elapsed() < Duration::from_millis(256)
        }) {
            return None;
        }
        self.previous = Some((Instant::now(), record));
        Some(Frame::new(Op::Cursor, 0, 0, record.encode_to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pointer_coordinates_and_shape() {
        let area = Area {
            x: -1920,
            y: -20,
            width: 1920,
            height: 1080,
        };
        assert_eq!(project(area, -1920, -20), Some((0, 0)));
        assert_eq!(project(area, -1, 1059), Some((32767, 32767)));
        assert_eq!(project(area, 0, 1059), None);
        for pos in [
            CursorPosition {
                x: -1,
                ..Default::default()
            },
            CursorPosition {
                mixr_shape: 14,
                ..Default::default()
            },
        ] {
            assert!(decode_cursor(&Frame::new(Op::Cursor, 0, 0, pos.encode_to_vec())).is_err());
        }
    }
    #[test]
    fn full_desktop_clip_is_not_lock() {
        let desktop = RECT {
            left: -800,
            top: -50,
            right: 1920,
            bottom: 1080,
        };
        let game = RECT {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1080,
        };
        assert!(!constrained(desktop, desktop, desktop));
        assert!(constrained(desktop, game, game));
        assert!(!constrained(desktop, RECT::default(), game));
    }
}
