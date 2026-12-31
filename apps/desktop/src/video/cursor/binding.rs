//! The session's top-level HWND owns mouse capture. Its video child is
//! transparent to hit testing, and egui paints the controls in the parent.
use super::super::native_input::video_window;
use windows_sys::Win32::{
    Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
    UI::{
        Input::KeyboardAndMouse::{GetCapture, GetFocus},
        Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass},
        WindowsAndMessaging::*,
    },
};

const ID: usize = 1;
const REAPPLY: u32 = WM_APP + 0x532;

pub(in super::super) struct CursorBinding {
    hwnd: usize,
    cursor: usize,
}

// During capture Windows can omit WM_SETCURSOR and the pointer can be over
// another application. Only the capturing video window owns that drag.
fn owns(
    hwnd: HWND,
    foreground: HWND,
    focus: HWND,
    capture: HWND,
    over_client: impl FnOnce() -> bool,
) -> bool {
    foreground == hwnd && focus == hwnd && (capture == hwnd || (capture.is_null() && over_client()))
}

fn apply(hwnd: HWND, cursor: usize, client_hit: bool) -> bool {
    unsafe {
        if !client_hit && GetCursor() as usize == cursor {
            return false;
        }
        if !owns(
            hwnd,
            GetForegroundWindow(),
            GetFocus(),
            GetCapture(),
            || {
                if client_hit {
                    return true;
                }
                let mut point = POINT::default();
                GetCursorPos(&mut point) != 0
                    && GetAncestor(WindowFromPoint(point), GA_ROOT) == hwnd
            },
        ) {
            return false;
        }
        if GetCursor() as usize != cursor {
            SetCursor(cursor as HCURSOR);
        }
        true
    }
}

unsafe extern "system" fn cursor_proc(
    hwnd: HWND,
    msg: u32,
    w: WPARAM,
    l: LPARAM,
    id: usize,
    cursor: usize,
) -> LRESULT {
    unsafe {
        match msg {
            WM_SETCURSOR if l as u16 as u32 == HTCLIENT && apply(hwnd, cursor, true) => return 1,
            REAPPLY => {
                apply(hwnd, cursor, false);
                return 0;
            }
            WM_NCDESTROY => {
                RemoveWindowSubclass(hwnd, Some(cursor_proc), id);
            }
            WM_MOUSEMOVE if GetCapture() == hwnd => {
                apply(hwnd, cursor, false);
            }
            WM_CAPTURECHANGED => {
                // A nested dispatch may replace the cursor while winit
                // processes this message. Never retain its HCURSOR across it.
                PostMessageW(hwnd, REAPPLY, 0, 0);
            }
            _ => {}
        }
        DefSubclassProc(hwnd, msg, w, l)
    }
}

impl CursorBinding {
    pub(super) fn uses(&self, cursor: usize) -> bool {
        self.cursor == cursor
    }

    pub(in super::super) fn update(binding: &mut Option<Self>, cursor: usize) {
        let Some(hwnd) = video_window() else {
            *binding = None;
            return;
        };
        if binding.as_ref().is_some_and(|b| b.hwnd != hwnd as usize) {
            *binding = None;
        }
        unsafe {
            if binding.as_ref().is_none_or(|b| !b.uses(cursor)) {
                if SetWindowSubclass(hwnd, Some(cursor_proc), ID, cursor) == 0 {
                    *binding = None;
                    return;
                }
                if let Some(current) = binding {
                    current.cursor = cursor;
                } else {
                    *binding = Some(Self {
                        hwnd: hwnd as usize,
                        cursor,
                    });
                }
            }
            // Shape and visibility may change without any mouse messages.
            apply(hwnd, cursor, false);
            // egui-winit can call SetCursor directly after our UI pass,
            // bypassing WM_SETCURSOR. The posted message carries no handle:
            // it always uses the current binding, or is ignored after unbind.
            PostMessageW(hwnd, REAPPLY, 0, 0);
        }
    }
}

impl Drop for CursorBinding {
    fn drop(&mut self) {
        unsafe {
            let hwnd = self.hwnd as HWND;
            if RemoveWindowSubclass(hwnd, Some(cursor_proc), ID) != 0
                && GetForegroundWindow() == hwnd
                && GetCursor() as usize == self.cursor
            {
                SetCursor(super::stock(0) as HCURSOR);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ptr::{null_mut, without_provenance_mut};

    #[test]
    fn captured_drag_outside_keeps_cursor_until_release_or_focus_loss() {
        let video = without_provenance_mut(1);
        let other = without_provenance_mut(2);
        assert!(owns(video, video, video, video, || false));
        assert!(!owns(video, video, video, null_mut(), || false));
        assert!(!owns(video, other, video, video, || true));
        assert!(!owns(video, video, other, video, || true));
    }

    #[test]
    fn stationary_pointer_requires_hit_and_no_foreign_capture() {
        let video = without_provenance_mut(1);
        let other = without_provenance_mut(2);
        assert!(owns(video, video, video, null_mut(), || true));
        assert!(!owns(video, video, video, other, || true));
    }
}
