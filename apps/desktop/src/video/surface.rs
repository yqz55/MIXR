//! An input-transparent child window beneath the egui HUD and floating button. All Win32 layout and
//! lifecycle changes happen on the viewport thread. The decoder can keep
//! presenting even when the workbench isn't polling its UI.
use eframe::egui::{Context, Rect};
use mixr_media::Presentation;
use std::{
    cell::Cell,
    ptr::{null, null_mut},
    sync::OnceLock,
};
use windows_sys::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, WPARAM},
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
        UI::WindowsAndMessaging::*,
    },
    core::w,
};

unsafe extern "system" fn window(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_NCHITTEST => return HTTRANSPARENT as isize,
            WM_MOUSEACTIVATE => return MA_NOACTIVATE as isize,
            WM_ERASEBKGND => return 1,
            WM_NCDESTROY => {
                RemovePropW(hwnd, w!("MIXR.Stream.Generation"));
            }
            Presentation::RETIRE => {
                if wparam != 0 && GetPropW(hwnd, w!("MIXR.Stream.Generation")) as usize == wparam {
                    DestroyWindow(hwnd);
                }
                return 0;
            }
            _ => {}
        }
        DefWindowProcW(hwnd, msg, wparam, lparam)
    }
}

// Immediate viewports share one UI thread. Resolve each stable, unique title
// once per pass and restore the caller's HWND even across nested viewports.
thread_local! {
    static VIEWPORT: Cell<Option<HWND>> = const { Cell::new(None) };
}

pub(super) fn with_title<R>(title: &str, show: impl FnOnce() -> R) -> R {
    struct Restore(Option<HWND>);
    impl Drop for Restore {
        fn drop(&mut self) {
            VIEWPORT.set(self.0);
        }
    }
    // A missing window must never fall back to another viewport's handle.
    let _restore = Restore(VIEWPORT.replace(Some(lookup(title))));
    show()
}

pub(super) fn parent() -> Option<HWND> {
    let hwnd = VIEWPORT
        .get()
        .unwrap_or_else(|| lookup(super::SESSION_TITLE));
    (!hwnd.is_null()).then_some(hwnd)
}

fn lookup(title: &str) -> HWND {
    struct Search {
        title: Vec<u16>,
        name: Vec<u16>,
        hwnd: HWND,
    }
    unsafe extern "system" fn find(hwnd: HWND, output: LPARAM) -> i32 {
        let mut pid = 0;
        unsafe {
            let search = &mut *(output as *mut Search);
            GetWindowThreadProcessId(hwnd, &mut pid);
            let n = GetWindowTextW(hwnd, search.name.as_mut_ptr(), search.name.len() as i32);
            if pid == std::process::id() && n > 0 && search.name[..n as usize] == search.title {
                search.hwnd = hwnd;
                return 0;
            }
        }
        1
    }
    let title: Vec<u16> = title.encode_utf16().collect();
    let mut search = Search {
        // Read one extra character so a longer title sharing the prefix fails.
        name: vec![0; title.len() + 2],
        title,
        hwnd: null_mut(),
    };
    unsafe {
        EnumThreadWindows(GetCurrentThreadId(), Some(find), (&raw mut search) as isize);
    }
    search.hwnd
}

#[derive(PartialEq, Eq, Clone, Copy)]
struct Layout {
    image: [i32; 4],
    clip: [i32; 4],
    holes: [Option<([i32; 4], i32)>; 2],
}
impl Layout {
    fn calculate(
        ctx: &Context,
        image: Rect,
        area: Rect,
        overlays: [Option<Rect>; 2],
    ) -> Option<Self> {
        let scale = ctx.pixels_per_point();
        let rect =
            |r: Rect| [r.min.x, r.min.y, r.max.x, r.max.y].map(|v| (v * scale).round() as i32);
        let [x, y, r, b] = rect(image);
        // Win32 size notifications carry 16-bit dimensions. Larger surfaces
        // must use the existing fallback texture.
        if !image.is_finite()
            || !image.is_positive()
            || r.saturating_sub(x) > 32767
            || b.saturating_sub(y) > 32767
        {
            return None;
        }
        let visible = image.intersect(area);
        if !visible.is_positive() {
            return None;
        }
        let relative = |v: Rect| {
            let [l, t, r, b] = rect(v);
            [l - x, t - y, r - x, b - y]
        };
        let clip = relative(visible);
        if clip[0] >= clip[2] || clip[1] >= clip[3] {
            return None;
        }
        let [hud, control] = overlays;
        // CreateRoundRectRgn takes ellipse diameters in physical pixels.
        let hole = |overlay: Option<Rect>, radius: f32| {
            overlay
                .filter(|v| v.intersects(visible))
                .map(|v| (relative(v), (scale * radius * 2.).round() as i32))
        };
        Some(Self {
            image: [x, y, r, b],
            clip,
            holes: [
                hole(hud, super::metrics::CORNER as f32),
                hole(control, super::floating::CORNER as f32),
            ],
        })
    }

    fn apply(self, hwnd: HWND, previous: Option<Self>) -> bool {
        let [x, y, r, b] = self.image;
        let [left, top, right, bottom] = self.clip;
        unsafe {
            // Moving the launcher alone only changes the clip. Avoid
            // invalidating or resizing the whole video with each mouse move.
            if previous.is_none_or(|old| old.image != self.image)
                && SetWindowPos(
                    hwnd,
                    HWND_TOP,
                    x,
                    y,
                    r - x,
                    b - y,
                    SWP_NOACTIVATE | SWP_NOOWNERZORDER | SWP_NOCOPYBITS,
                ) == 0
            {
                return false;
            }
            let region = CreateRectRgn(left, top, right, bottom);
            if region.is_null() {
                return false;
            }
            for ([l, t, r, b], diameter) in self.holes.into_iter().flatten() {
                let hole = CreateRoundRectRgn(l, t, r + 1, b + 1, diameter, diameter);
                let ok = !hole.is_null() && CombineRgn(region, region, hole, RGN_DIFF) != RGN_ERROR;
                if !hole.is_null() {
                    DeleteObject(hole);
                }
                if !ok {
                    DeleteObject(region);
                    return false;
                }
            }
            // SetWindowRgn takes ownership only on success.
            if SetWindowRgn(hwnd, region, 1) == 0 {
                DeleteObject(region);
                return false;
            }
        }
        true
    }
}

struct Child {
    handle: isize,
    target: Presentation,
    layout: Option<Layout>,
    shown: bool,
}
impl Child {
    fn new(parent: HWND, target: &Presentation) -> Option<Self> {
        static REGISTERED: OnceLock<bool> = OnceLock::new();
        let instance = unsafe { GetModuleHandleW(null()) };
        let class = w!("MIXR.Stream.Surface");
        if !*REGISTERED.get_or_init(|| unsafe {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(window),
                hInstance: instance,
                lpszClassName: class,
                ..Default::default()
            }) != 0
        }) {
            return None;
        }
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_NOPARENTNOTIFY,
                class,
                null(),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                1,
                1,
                parent,
                null_mut(),
                instance,
                null(),
            )
        };
        if hwnd.is_null() {
            return None;
        }
        if !target.attach(hwnd as isize) {
            unsafe {
                DestroyWindow(hwnd);
            }
            return None;
        }
        Some(Self {
            handle: hwnd as isize,
            target: target.clone(),
            layout: None,
            shown: false,
        })
    }
    fn show(&mut self, on: bool) {
        if on != self.shown && self.target.owns(self.handle) {
            self.shown = on;
            unsafe {
                ShowWindow(
                    self.handle as HWND,
                    if on { SW_SHOWNOACTIVATE } else { SW_HIDE },
                );
            }
        }
    }
}
impl Drop for Child {
    fn drop(&mut self) {
        self.show(false);
        // Once DXGI is done, the generation-checked RETIRE message destroys
        // this exact window on its owner thread, even during a tab reconnect.
        self.target.detach(self.handle);
    }
}

#[derive(Default)]
pub(super) struct Surface(Option<Child>);
impl Surface {
    pub(super) fn update(
        &mut self,
        ctx: &Context,
        target: &Presentation,
        image: Rect,
        area: Rect,
        overlays: [Option<Rect>; 2],
    ) -> bool {
        let Some(layout) = Layout::calculate(ctx, image, area, overlays) else {
            self.hide();
            return false;
        };
        let Some(parent) = parent() else {
            self.0 = None;
            return false;
        };
        // A moved tab keeps its decoder but needs a fresh child attached to
        // the destination HWND. Retire the old swap chain before attaching.
        if self.0.as_ref().is_some_and(|c| {
            !target.owns(c.handle) || unsafe { GetParent(c.handle as HWND) } != parent
        }) {
            self.0 = None;
        }
        if self.0.is_none() {
            self.0 = Child::new(parent, target);
        }
        let Some(child) = &mut self.0 else {
            return false;
        };
        if child.layout != Some(layout) {
            if !layout.apply(child.handle as HWND, child.layout) {
                child.layout = None;
                self.hide();
                return false;
            }
            child.layout = Some(layout);
        }
        target.pause(false);
        child.show(target.active());
        child.shown
    }
    pub(super) fn hide(&mut self) {
        if let Some(child) = &mut self.0 {
            child.target.pause(true);
            child.show(false);
        }
    }
}

// A hidden top-level window on the test's UI thread. Does not claim focus.
#[cfg(test)]
pub(super) struct TestWindow(pub HWND);
#[cfg(test)]
impl TestWindow {
    pub fn new(title: &str) -> Self {
        let title: Vec<u16> = title.encode_utf16().chain([0]).collect();
        let hwnd = unsafe {
            CreateWindowExW(
                0,
                w!("STATIC"),
                title.as_ptr(),
                WS_POPUP,
                0,
                0,
                600,
                440,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
            )
        };
        assert!(!hwnd.is_null());
        Self(hwnd)
    }
}
#[cfg(test)]
impl Drop for TestWindow {
    fn drop(&mut self) {
        unsafe {
            DestroyWindow(self.0);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rect;
    use eframe::egui::{RawInput, ViewportId};

    #[test]
    fn moving_a_tab_reattaches_the_same_decoder_to_the_scoped_window() {
        let first = TestWindow::new(super::super::SESSION_TITLE);
        let title = format!("{} · 2", super::super::SESSION_TITLE);
        let second = TestWindow::new(&title);
        let ctx = Context::default();
        let target = Presentation::default();
        let mut surface = Surface::default();
        let image = rect(0., 0., 600., 440.);
        let mut attach = |expected| {
            assert_eq!(parent(), Some(expected));
            surface.update(&ctx, &target, image, image, [None, None]);
            let handle = surface.0.as_ref().unwrap().handle;
            assert!(target.owns(handle));
            assert_eq!(unsafe { GetParent(handle as HWND) }, expected);
            handle
        };
        let initial = attach(first.0);
        with_title(&title, || {
            with_title("MIXR", || assert!(parent().is_none()));
            let second_handle = attach(second.0);
            assert!(!target.owns(initial));
            assert_eq!(attach(second.0), second_handle);
        });
        attach(first.0);
    }

    #[test]
    fn hud_and_launcher_clip_independently_at_high_dpi() {
        let ctx = Context::default();
        let mut input = RawInput::default();
        input
            .viewports
            .get_mut(&ViewportId::ROOT)
            .unwrap()
            .native_pixels_per_point = Some(1.5);
        let _ = ctx.run(input, |ctx| {
            let area = rect(0., 0., 800., 480.);
            let image = rect(-100., 0., 1000., 480.);
            let hud = rect(650., 275., 120., 170.);
            let button = rect(740., 16., 44., 44.);
            let layout = Layout::calculate(ctx, image, area, [Some(hud), Some(button)]).unwrap();
            assert_eq!(layout.clip, [150, 0, 1350, 720]);
            assert_eq!(layout.holes[0], Some(([1125, 413, 1305, 668], 9)));
            assert_eq!(layout.holes[1], Some(([1260, 24, 1326, 90], 36)));
            let narrow = rect(300., 0., 400., 480.);
            let layout = Layout::calculate(ctx, narrow, area, [Some(hud), Some(button)]).unwrap();
            assert!(layout.holes[0].is_some());
            assert!(layout.holes[1].is_none());
        });
    }
}
