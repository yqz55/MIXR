//! Only position the currently focused MIXR video window. Never change the
//! system's display topology. Preserve maximized and restored window bounds.
use windows_sys::Win32::{Foundation::HWND, UI::WindowsAndMessaging::*};

pub(super) fn available() -> bool {
    unsafe { GetSystemMetrics(SM_CMONITORS) > 1 }
}
fn owns(hwnd: HWND) -> bool {
    let mut pid = 0;
    let mut name = [0u16; 128];
    if hwnd.is_null() {
        return false;
    }
    unsafe {
        GetWindowThreadProcessId(hwnd, &mut pid);
        let n = GetWindowTextW(hwnd, name.as_mut_ptr(), name.len() as i32);
        pid == std::process::id()
            && n > 0
            && String::from_utf16_lossy(&name[..n as usize]) == "MIXR · 远程会话"
    }
}
pub(super) struct Span {
    handle: usize,
    placement: WINDOWPLACEMENT,
}
impl Span {
    pub(super) fn enter() -> Option<Self> {
        unsafe {
            let hwnd = GetForegroundWindow();
            if !available() || !owns(hwnd) {
                return None;
            }
            let mut placement = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as _,
                ..Default::default()
            };
            if GetWindowPlacement(hwnd, &mut placement) == 0 {
                return None;
            }
            let (left, top) = (
                GetSystemMetrics(SM_XVIRTUALSCREEN),
                GetSystemMetrics(SM_YVIRTUALSCREEN),
            );
            let (width, height) = (
                GetSystemMetrics(SM_CXVIRTUALSCREEN),
                GetSystemMetrics(SM_CYVIRTUALSCREEN),
            );
            if width <= 0 || height <= 0 {
                return None;
            }
            let saved = Self {
                handle: hwnd as usize,
                placement,
            };
            if IsZoomed(hwnd) != 0 {
                ShowWindow(hwnd, SW_RESTORE);
            }
            if SetWindowPos(hwnd, HWND_TOP, left, top, width, height, SWP_NOACTIVATE) == 0 {
                return None;
            }
            Some(saved)
        }
    }
}
impl Drop for Span {
    fn drop(&mut self) {
        let hwnd = self.handle as HWND;
        if owns(hwnd) {
            unsafe {
                SetWindowPlacement(hwnd, &self.placement);
            }
        }
    }
}
