//! Match the resizable session window to the decoded picture. Keep all drag
//! calculations in physical pixels, including the custom title and OS frame.
use super::{SESSION_MIN, TITLE_HEIGHT, surface};
use eframe::egui::{Context, Rect, Vec2};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    sync::atomic::{AtomicUsize, Ordering},
};
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM},
    Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromWindow},
    UI::{
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

/// Fullscreen and maximized bounds belong to Windows. Fit the complete frame
/// there too. In a sized window either axis may be the rounded companion axis.
pub(super) fn picture(area: Rect, video: Vec2, scale: f32) -> Rect {
    if video.x <= 0. || video.y <= 0. || !area.is_positive() {
        return area;
    }
    let px = |v: f32| (v * scale).round();
    let w = px(area.right()) - px(area.left());
    let h = px(area.bottom()) - px(area.top());
    if (w * video.y - h * video.x).abs() <= video.x.max(video.y) {
        return area;
    }
    let factor = (area.width() / video.x).min(area.height() / video.y);
    Rect::from_center_size(area.center(), video * factor)
}

fn size(r: RECT) -> [i32; 2] {
    [r.right - r.left, r.bottom - r.top]
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Shape {
    video: [i32; 2],
    title: i32,
    minimum: [i32; 2],
}

impl Shape {
    fn new(video: Vec2, scale: f32) -> Self {
        Self {
            video: [video.x as i32, video.y as i32],
            title: (TITLE_HEIGHT * scale).round() as i32,
            minimum: SESSION_MIN.map(|v| (v * scale).ceil() as i32),
        }
    }

    fn constrain(self, r: &mut RECT, edge: u32, start: [i32; 2], border: [i32; 2], work: [i32; 2]) {
        let [vw, vh] = self.video;
        let [dx, dy] = [border[0], border[1] + self.title];
        let [rw, rh] = size(*r);
        let corner = matches!(
            edge,
            WMSZ_TOPLEFT | WMSZ_TOPRIGHT | WMSZ_BOTTOMLEFT | WMSZ_BOTTOMRIGHT
        );
        let by_height = matches!(edge, WMSZ_TOP | WMSZ_BOTTOM)
            || (corner
                && i64::from((rh - start[1]).abs()) * i64::from(vw)
                    > i64::from((rw - start[0]).abs()) * i64::from(vh));
        let project = |v: i32, num: i32, den: i32| {
            ((i64::from(v) * i64::from(num) + i64::from(den / 2)) / i64::from(den)).max(1) as i32
        };
        let [min_w, min_h] = [self.minimum[0], self.minimum[1] - self.title];
        let [max_w, max_h] = [(work[0] - dx).max(1), (work[1] - dy).max(1)];
        let mut w = (rw - dx).max(min_w);
        let mut h = (rh - dy).max(min_h);
        if by_height {
            w = project(h, vw, vh);
        } else {
            h = project(w, vh, vw);
        }
        // After clamping a dimension, derive its counterpart again. Clamping
        // the two independently would distort portrait and ultrawide screens.
        if w < min_w {
            w = min_w;
            h = project(w, vh, vw);
        }
        if h < min_h {
            h = min_h;
            w = project(h, vw, vh);
        }
        if w > max_w {
            w = max_w;
            h = project(w, vh, vw);
        }
        if h > max_h {
            h = max_h;
            w = project(h, vw, vh);
        }
        if matches!(edge, WMSZ_LEFT | WMSZ_TOPLEFT | WMSZ_BOTTOMLEFT) {
            r.left = r.right - w - dx;
        } else {
            r.right = r.left + w + dx;
        }
        if matches!(edge, WMSZ_TOP | WMSZ_TOPLEFT | WMSZ_TOPRIGHT) {
            r.top = r.bottom - h - dy;
        } else {
            r.bottom = r.top + h + dy;
        }
    }
}

struct Bounds {
    outer: RECT,
    work: RECT,
    border: [i32; 2],
}
impl Bounds {
    fn read(hwnd: HWND) -> Option<Self> {
        let (mut outer, mut inner) = (RECT::default(), RECT::default());
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        unsafe {
            if GetWindowRect(hwnd, &mut outer) == 0
                || GetClientRect(hwnd, &mut inner) == 0
                || GetMonitorInfoW(MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST), &mut info)
                    == 0
            {
                return None;
            }
        }
        let [w, h] = size(outer);
        let [cw, ch] = size(inner);
        Some(Self {
            outer,
            work: info.rcWork,
            border: [(w - cw).max(0), (h - ch).max(0)],
        })
    }
}

// Keep each viewport's shape across Windows' nested sizing loop. An
// independent subclass cookie prevents a late drop from removing the shape
// of a new window that happens to reuse an already destroyed HWND.
#[derive(Clone, Copy)]
struct State {
    hwnd: usize,
    shape: Shape,
    start: Option<[i32; 2]>,
    pending: bool,
}
thread_local! {
    static STATES: RefCell<BTreeMap<usize, State>> = const { RefCell::new(BTreeMap::new()) };
}

// Win32 calls can synchronously dispatch another message. Never hold a borrow
// of the table across them.
fn state(id: usize) -> Option<State> {
    STATES.with_borrow(|states| states.get(&id).copied())
}

fn update(id: usize, edit: impl FnOnce(&mut State)) {
    STATES.with_borrow_mut(|states| {
        if let Some(state) = states.get_mut(&id) {
            edit(state);
        }
    });
}

unsafe extern "system" fn sizing(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    _: usize,
) -> LRESULT {
    unsafe {
        if let Some(state) = state(id).filter(|s| s.hwnd == hwnd as usize) {
            match msg {
                WM_ENTERSIZEMOVE => {
                    let start = Bounds::read(hwnd).map(|b| size(b.outer));
                    update(id, |s| s.start = start);
                }
                WM_EXITSIZEMOVE => {
                    update(id, |s| s.start = None);
                }
                WM_GETMINMAXINFO if l != 0 => {
                    // A portrait stream on a high-DPI laptop may need a
                    // narrower minimum than the standard session caption.
                    let result = DefSubclassProc(hwnd, msg, w, l);
                    if let Some(b) = Bounds::read(hwnd) {
                        let limits = &mut *(l as *mut MINMAXINFO);
                        let mut min = RECT {
                            right: state.shape.minimum[0] + b.border[0],
                            bottom: state.shape.minimum[1] + b.border[1],
                            ..Default::default()
                        };
                        state
                            .shape
                            .constrain(&mut min, 0, size(b.outer), b.border, size(b.work));
                        limits.ptMinTrackSize.x = limits.ptMinTrackSize.x.min(min.right);
                        limits.ptMinTrackSize.y = limits.ptMinTrackSize.y.min(min.bottom);
                    }
                    return result;
                }
                WM_SIZING if l != 0 && IsZoomed(hwnd) == 0 => {
                    if let Some(b) = Bounds::read(hwnd) {
                        let start = state.start.unwrap_or_else(|| size(b.outer));
                        state.shape.constrain(
                            &mut *(l as *mut RECT),
                            w as u32,
                            start,
                            b.border,
                            size(b.work),
                        );
                        return 1;
                    }
                }
                WM_NCDESTROY => {
                    STATES.with_borrow_mut(|states| states.remove(&id));
                    RemoveWindowSubclass(hwnd, Some(sizing), id);
                }
                _ => {}
            }
        }
        DefSubclassProc(hwnd, msg, w, l)
    }
}

#[derive(Default)]
pub(super) struct Binding(usize);
impl Binding {
    pub(super) fn sync(&mut self, ctx: &Context, video: Vec2, windowed: bool) {
        if !windowed
            || !video.is_finite()
            || video.x < 1.
            || video.y < 1.
            || ctx.input(|i| {
                i.viewport().maximized.unwrap_or(false) || i.viewport().minimized.unwrap_or(false)
            })
        {
            *self = Self::default();
            return;
        }
        let Some(hwnd) = surface::parent() else {
            *self = Self::default();
            return;
        };
        let shape = Shape::new(video, ctx.pixels_per_point());
        if state(self.0).is_none_or(|s| s.hwnd != hwnd as usize) {
            *self = Self::default();
            static NEXT: AtomicUsize = AtomicUsize::new(1);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            if id == 0 || unsafe { SetWindowSubclass(hwnd, Some(sizing), id, 0) } == 0 {
                return;
            }
            self.0 = id;
            let initial = State {
                hwnd: hwnd as usize,
                shape,
                start: None,
                pending: true,
            };
            STATES.with_borrow_mut(|states| states.insert(id, initial));
        }
        let fit = STATES.with_borrow_mut(|states| {
            let current = states.get_mut(&self.0).unwrap();
            if current.shape != shape {
                current.shape = shape;
                current.pending = true;
            }
            current.pending && current.start.is_none()
        });
        if !fit {
            return;
        }
        if unsafe { IsZoomed(hwnd) != 0 || IsIconic(hwnd) != 0 } {
            return;
        }
        let Some(b) = Bounds::read(hwnd) else {
            return;
        };
        update(self.0, |s| s.pending = false);

        // Refit only on the first frame, a new source or DPI, and after a
        // fixed-size mode. Never send a second resize in response to WM_SIZE.
        let mut target = b.outer;
        shape.constrain(&mut target, 0, size(b.outer), b.border, size(b.work));
        let [w, h] = size(target);
        if [w, h] == size(b.outer) {
            return;
        }
        let x = target
            .left
            .clamp(b.work.left, (b.work.right - w).max(b.work.left));
        let y = target
            .top
            .clamp(b.work.top, (b.work.bottom - h).max(b.work.top));
        unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                x,
                y,
                w,
                h,
                SWP_NOZORDER | SWP_NOACTIVATE | SWP_NOOWNERZORDER,
            );
        }
        ctx.request_repaint();
    }
}

impl Drop for Binding {
    fn drop(&mut self) {
        if self.0 != 0
            && let Ok(Some(state)) = STATES.try_with(|slot| slot.borrow_mut().remove(&self.0))
        {
            unsafe {
                RemoveWindowSubclass(state.hwnd as HWND, Some(sizing), self.0);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use eframe::egui::{pos2, vec2};

    fn bounds(w: i32, h: i32) -> RECT {
        RECT {
            left: -1800,
            top: 120,
            right: -1800 + w,
            bottom: 120 + h,
        }
    }

    #[test]
    fn all_eight_edges_keep_the_opposite_side_and_exclude_chrome() {
        let shape = Shape::new(vec2(1920., 1080.), 1.);
        let border = [14, 16];
        let original = [960 + border[0], 540 + shape.title + border[1]];
        for edge in WMSZ_LEFT..=WMSZ_BOTTOMRIGHT {
            for by_width in [true, false] {
                if (matches!(edge, WMSZ_TOP | WMSZ_BOTTOM) && by_width)
                    || (matches!(edge, WMSZ_LEFT | WMSZ_RIGHT) && !by_width)
                {
                    continue;
                }
                let [w, h] = if by_width { [1280, 560] } else { [980, 720] };
                let mut r = bounds(w + border[0], h + shape.title + border[1]);
                let before = r;
                shape.constrain(&mut r, edge, original, border, [1920, 1040]);
                assert_eq!(
                    size(r),
                    [1280 + border[0], 720 + shape.title + border[1]],
                    "edge {edge}"
                );
                if matches!(edge, WMSZ_LEFT | WMSZ_TOPLEFT | WMSZ_BOTTOMLEFT) {
                    assert_eq!(r.right, before.right);
                } else {
                    assert_eq!(r.left, before.left);
                }
                if matches!(edge, WMSZ_TOP | WMSZ_TOPLEFT | WMSZ_TOPRIGHT) {
                    assert_eq!(r.bottom, before.bottom);
                } else {
                    assert_eq!(r.top, before.top);
                }
            }
        }
    }

    #[test]
    fn portrait_and_ultrawide_follow_the_work_area_and_minimum() {
        let wide = Shape::new(vec2(3440., 1440.), 1.);
        let mut r = bounds(210, 180);
        wide.constrain(&mut r, WMSZ_LEFT, [960, 582], [0, 0], [1920, 1040]);
        let width = ((270. - TITLE_HEIGHT) * 3440. / 1440.).round() as i32;
        assert_eq!(size(r), [width, 270]);
        let portrait = Shape::new(vec2(1080., 1920.), 1.5);
        let mut r = bounds(1680, 1080);
        portrait.constrain(&mut r, 0, [1680, 1080], [0, 0], [1920, 1080]);
        let width = ((1080. - TITLE_HEIGHT * 1.5) * 1080. / 1920.).round() as i32;
        assert_eq!(size(r), [width, 1080]);
    }

    #[test]
    fn physical_rounding_does_not_introduce_a_one_pixel_strip() {
        let video = vec2(2560., 1440.);
        for scale in [1., 1.25, 1.5, 1.75, 2.] {
            let shape = Shape::new(video, scale);
            let mut r = bounds(1113, 800);
            shape.constrain(&mut r, WMSZ_RIGHT, [1024, 800], [0, 0], [3840, 2160]);
            let [w, h] = size(r);
            assert_eq!([w, h - shape.title], [1113, 626]);
            let area = Rect::from_min_max(
                pos2(0., TITLE_HEIGHT),
                pos2(w as f32 / scale, h as f32 / scale),
            );
            assert_eq!(picture(area, video, scale), area);
        }
    }

    #[test]
    fn fixed_surfaces_keep_the_complete_picture_and_never_crop() {
        let area = Rect::from_min_size(pos2(0., 0.), vec2(1024., 768.));
        assert_eq!(picture(area, Vec2::ZERO, 1.), area);
        assert_eq!(
            picture(area, vec2(1280., 720.), 1.),
            Rect::from_min_max(pos2(0., 96.), pos2(1024., 672.))
        );
        assert_eq!(
            picture(area, vec2(1080., 1920.), 1.),
            Rect::from_min_max(pos2(296., 0.), pos2(728., 768.))
        );
    }

    #[test]
    fn native_session_refits_on_first_frame_source_change_and_fullscreen_exit() {
        let window = surface::TestWindow::new(super::super::SESSION_TITLE);
        let ctx = Context::default();
        let mut binding = Binding::default();
        let mut sync = |source: Vec2, windowed| {
            let _ = ctx.run(Default::default(), |ctx| {
                binding.sync(ctx, source, windowed)
            });
            let [w, h] = size(Bounds::read(window.0).unwrap().outer);
            if windowed {
                assert_eq!(state(binding.0).unwrap().hwnd, window.0 as usize);
                assert!((w as f32 * source.y / source.x - (h as f32 - TITLE_HEIGHT)).abs() <= 2.);
            } else {
                assert_eq!(binding.0, 0);
            }
        };
        sync(vec2(1280., 720.), true);
        sync(vec2(1024., 768.), true);
        sync(vec2(1024., 768.), false);
        sync(vec2(1280., 720.), true);
        let mut proposed = bounds(640, 480);
        unsafe {
            SendMessageW(window.0, WM_ENTERSIZEMOVE, 0, 0);
            let handled = SendMessageW(
                window.0,
                WM_SIZING,
                WMSZ_RIGHT as usize,
                (&raw mut proposed) as isize,
            );
            SendMessageW(window.0, WM_EXITSIZEMOVE, 0, 0);
            assert_eq!(handled, 1);
        }
        let [w, h] = size(proposed);
        assert!((w as f32 * 9. / 16. - (h as f32 - TITLE_HEIGHT)).abs() <= 1.);
    }

    #[test]
    fn detached_viewports_keep_independent_native_sizing_callbacks() {
        let a = surface::TestWindow::new("MIXR 1");
        let b = surface::TestWindow::new("MIXR 10");
        let ctx = Context::default();
        let mut first = Binding::default();
        let mut second = Binding::default();
        let _ = ctx.run(Default::default(), |ctx| {
            surface::with_title("MIXR 1", || first.sync(ctx, vec2(1920., 1080.), true));
            surface::with_title("MIXR 10", || second.sync(ctx, vec2(1024., 768.), true));
        });
        let height = |hwnd| {
            let mut r = bounds(600, 440);
            let handled = unsafe {
                SendMessageW(hwnd, WM_SIZING, WMSZ_RIGHT as usize, (&raw mut r) as isize)
            };
            assert_eq!(handled, 1);
            size(r)[1] - TITLE_HEIGHT as i32
        };
        assert_eq!(height(a.0), 338);
        assert_eq!(height(b.0), 450);
        drop(first);
        assert_eq!(height(b.0), 450);
        drop(b);
        assert!(state(second.0).is_none());
    }
}
