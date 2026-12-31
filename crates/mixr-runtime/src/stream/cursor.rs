//! Cursor observations and game lock are independent of clipboard access.
use mixr_media::{Area, CURSOR_COUNT, Frame, Op, cursor_bitmap, desktop_active, stock_cursor};
use mixr_transfer::records::{CursorImage, CursorPosition};
use prost::Message;
use std::{
    io,
    ptr::null_mut,
    time::{Duration, Instant},
};

fn invalid(msg: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}
use windows_sys::Win32::{
    Foundation::RECT, Graphics::Gdi::MapWindowPoints, UI::WindowsAndMessaging::*,
};

// v2 clients prior to the bitmap extension accept only 64-byte cursor records
// and ignore the header's a field. Never send pixels before the peer opts in.
const OFFER_IMAGES: i32 = 1;
pub(super) const ACCEPT_IMAGES: i32 = 9;

// An empty protobuf is a valid hidden CursorPosition, including on older
// clients. Negotiate while the capture worker opens the monitor and encoder.
pub(super) fn offer() -> Frame {
    Frame::control(Op::Cursor, OFFER_IMAGES, 0)
}

fn decode_cursor(frame: &Frame) -> io::Result<CursorPosition> {
    if frame.op != Op::Cursor || frame.data.len() > Op::Cursor.max_len() {
        return Err(invalid("invalid cursor frame"));
    }
    let p = CursorPosition::decode(frame.data.as_slice())
        .map_err(|_| invalid("invalid cursor record"))?;
    if p.mixr_shape as usize >= CURSOR_COUNT
        || !(0..=32767).contains(&p.x)
        || !(0..=32767).contains(&p.y)
    {
        return Err(invalid("invalid cursor position"));
    }
    if let Some(image) = &p.mixr_image
        && (!p.mixr_custom || !image.valid())
    {
        return Err(invalid("invalid cursor image"));
    }
    Ok(p)
}

#[derive(Default)]
pub(super) struct Receiver {
    requested: bool,
    cached: bool,
}
impl Receiver {
    pub fn receive(&mut self, frame: &Frame) -> io::Result<(CursorPosition, Option<Frame>)> {
        let record = decode_cursor(frame)?;
        if record.mixr_custom && (!self.requested || (!self.cached && record.mixr_image.is_none()))
        {
            return Err(invalid("unexpected cursor image reference"));
        }
        self.cached |= record.mixr_image.is_some();
        let accept = !self.requested && frame.a == OFFER_IMAGES;
        self.requested |= accept;
        let reply = accept.then(|| Frame::control(Op::Command, ACCEPT_IMAGES, OFFER_IMAGES));
        Ok((record, reply))
    }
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
    target: Option<(Area, bool)>,
    input: bool,
    handles: Option<[usize; CURSOR_COUNT]>,
    images: bool,
    sampled: Option<(usize, Instant)>,
    cached: Option<CursorImage>,
    next_image: Option<Instant>,
    retry_image: bool,
    image_queued: bool,
}
impl Cursor {
    pub fn enable_images(&mut self) {
        if !self.images {
            self.images = true;
            self.checked = None;
        }
    }
    pub fn set_input_allowed(&mut self, allowed: bool) {
        self.input = allowed;
    }
    fn select_target(&mut self, area: Area, local_pointer: bool) {
        if self.target != Some((area, local_pointer)) {
            self.target = Some((area, local_pointer));
            self.checked = None;
            self.previous = None;
            // Re-read even an unchanged HCURSOR after a monitor/DPI change or
            // when returning from video composition. Keep the last good image
            // available until the new snapshot is on the reliable link.
            self.sampled = None;
            self.retry_image = false;
        }
    }
    // The cursor shape is usually unchanged for many thousands of movements.
    // Refresh occasionally even for a stable HCURSOR (in-place theme changes).
    fn add_image(&mut self, record: &mut CursorPosition, handle: usize, idle: bool) {
        self.retry_image = false;
        if !self.images || !record.mixr_visible {
            return;
        }
        record.mixr_custom = self.cached.is_some();
        let same = self.sampled.filter(|(last, _)| *last == handle);
        if same.is_some_and(|(_, time)| time.elapsed() < Duration::from_millis(250)) {
            return;
        }
        let now = Instant::now();
        // Reserve at most one bitmap behind a busy writer. Busy video should
        // never prevent the first real pointer from reaching the viewer.
        if (!idle && self.image_queued) || self.next_image.is_some_and(|at| now < at) {
            self.retry_image = true;
            return;
        }
        let fresh_target = self.sampled.is_none();
        self.sampled = Some((handle, now));
        let Some(bitmap) = cursor_bitmap(handle) else {
            // A transient failure while refreshing the same handle should
            // not replace a known good host image with a local stock cursor.
            if same.is_none() {
                self.cached = None;
                record.mixr_custom = false;
            }
            return;
        };
        let image = CursorImage {
            width: bitmap.width,
            height: bitmap.height,
            hot_x: bitmap.hot_x,
            hot_y: bitmap.hot_y,
            bgra: bitmap.bgra,
            mask: bitmap.mask,
        };
        record.mixr_custom = true;
        if fresh_target || self.cached.as_ref() != Some(&image) {
            // Throttle large custom images independently of positions and
            // button events. The first idle poll releases the queue slot.
            self.next_image = Some(now + Duration::from_micros(2 * image.encoded_len() as u64));
            self.image_queued = true;
            self.cached = Some(image.clone());
            record.mixr_image = Some(image);
        }
    }
    fn due(&self, now: Instant, idle: bool) -> bool {
        (self.retry_image
            && (idle || !self.image_queued)
            && self.next_image.is_none_or(|at| now >= at))
            || self
                .checked
                .is_none_or(|t| now.duration_since(t) >= Duration::from_millis(16))
    }
    pub fn poll(&mut self, area: Area, local_pointer: bool, idle: bool) -> Option<Frame> {
        self.select_target(area, local_pointer);
        if idle {
            self.image_queued = false;
        }
        let now = Instant::now();
        if !self.due(now, idle) {
            return None;
        }
        self.checked = Some(now);
        let mut info = CURSORINFO {
            cbSize: size_of::<CURSORINFO>() as u32,
            ..Default::default()
        };
        let active = desktop_active() && unsafe { GetCursorInfo(&mut info) } != 0;
        let handles = self
            .handles
            .get_or_insert_with(|| std::array::from_fn(|i| stock_cursor(i as u32)));
        let shape = handles
            .iter()
            .position(|&h| h == info.hCursor as usize)
            .unwrap_or(0);
        let position = (active && info.flags == CURSOR_SHOWING)
            .then(|| project(area, info.ptScreenPos.x, info.ptScreenPos.y))
            .flatten();
        let (x, y) = position.unwrap_or_default();
        let mut record = CursorPosition {
            x,
            y,
            mixr_visible: position.is_some(),
            mixr_shape: shape as u32,
            mixr_game_lock: active && self.input && game_lock(&info),
            ..Default::default()
        };
        if local_pointer {
            self.add_image(&mut record, info.hCursor as usize, idle);
        } else {
            self.retry_image = false;
        }
        self.frame(record)
    }

    fn frame(&mut self, mut record: CursorPosition) -> Option<Frame> {
        if self.previous.as_ref().is_some_and(|(time, last)| {
            *last == record && time.elapsed() < Duration::from_millis(256)
        }) {
            return None;
        }
        let data = record.encode_to_vec();
        record.mixr_image = None;
        self.previous = Some((Instant::now(), record));
        Some(Frame::new(Op::Cursor, OFFER_IMAGES, 0, data))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn initial_offer_is_legacy_safe_and_ack_enables_immediate_snapshot() {
        let mut bytes = Vec::new();
        offer().write(&mut bytes).unwrap();
        let frame = Frame::read(&mut bytes.as_slice()).unwrap();
        assert_eq!(decode_cursor(&frame).unwrap(), CursorPosition::default());
        let mut receiver = Receiver::default();
        let (_, ack) = receiver.receive(&frame).unwrap();
        assert_eq!(ack, Some(Frame::control(Op::Command, ACCEPT_IMAGES, 1)));
        assert!(receiver.receive(&frame).unwrap().1.is_none());
        let mut sender = Cursor {
            checked: Some(Instant::now()),
            ..Default::default()
        };
        sender.enable_images();
        assert!(sender.due(Instant::now(), false));
    }
    #[test]
    fn busy_video_allows_the_first_host_image_and_defers_further_changes() {
        // A stock id does not imply the two systems have identical themes.
        // Use a readable static handle so the test works without an .ani theme.
        let handle = stock_cursor(0);
        for shape in [2, 12] {
            let mut sender = Cursor::default();
            sender.enable_images();
            let mut record = CursorPosition {
                mixr_visible: true,
                mixr_shape: shape,
                ..Default::default()
            };
            sender.add_image(&mut record, handle, false);
            let image = record.mixr_image.take().unwrap();
            assert!(record.mixr_custom);
            let source = cursor_bitmap(handle).unwrap();
            assert_eq!(
                (image.width, image.height, image.hot_x, image.hot_y),
                (source.width, source.height, source.hot_x, source.hot_y)
            );
            assert_eq!(image.bgra, source.bgra);
            assert_eq!(image.mask, source.mask);
            // Simulate a pointer change while the first bitmap is still
            // queued. Movement stays inexpensive and refers to the last image.
            sender.next_image = None;
            let now = Instant::now();
            sender.checked = Some(now);
            let next = stock_cursor(1);
            let mut record = CursorPosition {
                mixr_visible: true,
                mixr_shape: 1,
                ..Default::default()
            };
            sender.add_image(&mut record, next, false);
            assert!(record.mixr_custom);
            assert!(record.mixr_image.is_none());
            assert!(!sender.due(now, false));
            assert!(sender.due(now, true));
            sender.add_image(&mut record, next, true);
            assert!(!sender.retry_image);
            assert_eq!(sender.sampled.unwrap().0, next);
        }
    }
    #[test]
    fn switching_display_or_returning_from_video_rechecks_unchanged_handles() {
        let primary = Area {
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
        };
        let other = Area {
            x: -1920,
            ..primary
        };
        let mut sender = Cursor::default();
        sender.enable_images();
        for area in [primary, other, other] {
            sender.select_target(area, true);
            assert!(sender.checked.is_none());
            let mut record = CursorPosition {
                mixr_visible: true,
                ..Default::default()
            };
            sender.add_image(&mut record, stock_cursor(0), true);
            assert!(record.mixr_image.take().is_some());
            sender.checked = Some(Instant::now());
            sender.select_target(area, true);
            assert!(sender.checked.is_some());
            sender.add_image(&mut record, stock_cursor(0), true);
            assert!(record.mixr_custom && record.mixr_image.is_none());
            sender.next_image = None;
            if area == other {
                sender.select_target(area, false);
            }
        }
    }
    #[test]
    fn image_handshake_change_and_legacy_positions() {
        let mut sender = Cursor::default();
        let mut receiver = Receiver::default();
        let handle = unsafe { LoadCursorW(null_mut(), IDC_ARROW) as usize };
        let mut position = CursorPosition {
            mixr_visible: true,
            ..Default::default()
        };
        sender.add_image(&mut position, handle, true);
        let offer = sender.frame(position.clone()).unwrap();
        assert!(offer.data.len() <= 64);
        let mut legacy = offer.clone();
        legacy.a = 0;
        assert_eq!(receiver.receive(&legacy).unwrap(), (position.clone(), None));
        let (record, reply) = receiver.receive(&offer).unwrap();
        assert_eq!(record, position);
        assert_eq!(reply, Some(Frame::control(Op::Command, ACCEPT_IMAGES, 1)));
        sender.enable_images();
        sender.add_image(&mut position, handle, true);
        assert!(position.mixr_custom && position.mixr_image.is_some());
        let image_frame = sender.frame(position.clone()).unwrap();
        assert!(image_frame.data.len() > 64);
        assert_eq!(
            receiver.receive(&image_frame).unwrap(),
            (position.clone(), None)
        );

        position.mixr_image = None;
        sender.add_image(&mut position, handle, true);
        assert!(sender.frame(position.clone()).is_none());
        position.x = 123;
        let movement = sender.frame(position.clone()).unwrap();
        assert!(movement.data.len() <= 64);
        assert_eq!(receiver.receive(&movement).unwrap(), (position, None));
        assert!(Receiver::default().receive(&movement).is_err());
    }

    #[test]
    fn image_bounds_and_malformed_planes() {
        let edge = mixr_media::MAX_CURSOR_EDGE as u32;
        let pixels = (edge * edge) as usize;
        let mut image = CursorImage {
            width: edge,
            height: edge,
            hot_x: edge - 1,
            hot_y: edge - 1,
            bgra: vec![0; pixels * 4],
            mask: vec![255; pixels],
        };
        let frame = |image: &CursorImage| {
            let p = CursorPosition {
                x: 32767,
                y: 32767,
                mixr_visible: true,
                mixr_shape: 13,
                mixr_custom: true,
                mixr_image: Some(image.clone()),
                ..Default::default()
            };
            Frame::new(Op::Cursor, OFFER_IMAGES, 0, p.encode_to_vec())
        };
        assert!(decode_cursor(&frame(&image)).is_ok());
        image.width = u32::MAX;
        assert!(decode_cursor(&frame(&image)).is_err());
        image.width = edge;
        image.hot_y = edge;
        assert!(decode_cursor(&frame(&image)).is_err());
        image.hot_y = 0;
        image.mask[0] = 1;
        assert!(decode_cursor(&frame(&image)).is_err());
        image.mask.clear();
        assert!(decode_cursor(&frame(&image)).is_ok());
        image.bgra.pop();
        assert!(decode_cursor(&frame(&image)).is_err());
    }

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
