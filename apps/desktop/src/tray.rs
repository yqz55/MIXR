//! The hidden owner lives on the winit thread and is destroyed with the app.
use anyhow::{Result, ensure};
use std::{
    ptr::{null, null_mut},
    sync::mpsc,
};
use windows_sys::{
    Win32::{
        Foundation::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Shell::*, WindowsAndMessaging::*},
    },
    core::w,
};
pub enum Action {
    Open,
    Exit,
    Maintain,
    Capture,
}
const CALLBACK: u32 = WM_APP + 51;
struct State {
    ctx: eframe::egui::Context,
    tx: mpsc::Sender<Action>,
    data: NOTIFYICONDATAW,
    restart: u32,
}
impl State {
    fn emit(&self, a: Action) {
        let _ = self.tx.send(a);
        self.ctx.request_repaint()
    }
}
pub struct Tray {
    rx: mpsc::Receiver<Action>,
    state: Box<State>,
}
unsafe extern "system" fn handler(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    // The state pointer is non-null only between construction and Drop.
    unsafe {
        let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State;
        if let Some(s) = ptr.as_ref() {
            if msg == s.restart && msg != 0 {
                Shell_NotifyIconW(NIM_ADD, &s.data);
                return 0;
            }
            if msg == SHOW {
                s.emit(Action::Open);
                return 0;
            }
            if msg == CALLBACK {
                match l as u32 {
                    WM_LBUTTONUP | WM_LBUTTONDBLCLK => s.emit(Action::Open),
                    WM_RBUTTONUP | WM_CONTEXTMENU => {
                        let menu = CreatePopupMenu();
                        if menu.is_null() {
                            return 0;
                        }
                        let mut p = POINT::default();
                        GetCursorPos(&mut p);
                        AppendMenuW(menu, MF_STRING, 1, w!("打开 MIXR"));
                        AppendMenuW(menu, MF_STRING, 2, w!("采集显示器"));
                        AppendMenuW(menu, MF_STRING, 3, w!("本机维护"));
                        AppendMenuW(menu, MF_SEPARATOR, 0, null());
                        AppendMenuW(menu, MF_STRING, 4, w!("退出 MIXR"));
                        SetForegroundWindow(hwnd);
                        let a = TrackPopupMenu(
                            menu,
                            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                            p.x,
                            p.y,
                            0,
                            hwnd,
                            null(),
                        );
                        DestroyMenu(menu);
                        PostMessageW(hwnd, WM_NULL, 0, 0);
                        match a {
                            1 => s.emit(Action::Open),
                            2 => s.emit(Action::Capture),
                            3 => s.emit(Action::Maintain),
                            4 => s.emit(Action::Exit),
                            _ => {}
                        }
                    }
                    _ => {}
                }
                return 0;
            }
            if msg == WM_CLOSE {
                return 0;
            }
        }
        DefWindowProcW(hwnd, msg, w, l)
    }
}
fn icon() -> Result<HICON> {
    let ico = include_bytes!("../../../assets/MIXR.ico");
    let mut best = None;
    for row in ico[6..]
        .chunks_exact(16)
        .take(u16::from_le_bytes([ico[4], ico[5]]) as usize)
    {
        let size = if row[0] == 0 { 256 } else { row[0] as i32 };
        let n = u32::from_le_bytes(row[8..12].try_into()?) as usize;
        let off = u32::from_le_bytes(row[12..16].try_into()?) as usize;
        if let Some(data) = ico.get(off..off + n) {
            let diff = (size - 32).abs();
            if best.is_none_or(|(d, _)| diff < d) {
                best = Some((diff, data))
            }
        }
    }
    let (_, b) = best.ok_or_else(|| anyhow::anyhow!("托盘图标无效"))?;
    let h = unsafe { CreateIconFromResourceEx(b.as_ptr(), b.len() as u32, 1, 0x30000, 32, 32, 0) };
    ensure!(!h.is_null(), "无法创建托盘图标");
    Ok(h)
}
impl Tray {
    pub fn new(ctx: eframe::egui::Context) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        unsafe {
            let class = w!("MIXR.Rust.Tray.1");
            let instance = GetModuleHandleW(null());
            let wc = WNDCLASSW {
                hInstance: instance,
                lpszClassName: class,
                lpfnWndProc: Some(handler),
                ..Default::default()
            };
            RegisterClassW(&wc);
            let hicon = icon()?;
            let hwnd = CreateWindowExW(
                WS_EX_TOOLWINDOW,
                class,
                w!("MIXR"),
                WS_POPUP,
                0,
                0,
                0,
                0,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if hwnd.is_null() {
                DestroyIcon(hicon);
                return Err(std::io::Error::last_os_error().into());
            }
            let mut data = NOTIFYICONDATAW {
                cbSize: size_of::<NOTIFYICONDATAW>() as _,
                hWnd: hwnd,
                uID: 1,
                hIcon: hicon,
                uFlags: NIF_MESSAGE | NIF_TIP | NIF_ICON,
                uCallbackMessage: CALLBACK,
                ..Default::default()
            };
            for (dst, c) in data.szTip.iter_mut().zip("MIXR".encode_utf16()) {
                *dst = c
            }
            let state = Box::new(State {
                ctx,
                tx,
                data,
                restart: RegisterWindowMessageW(w!("TaskbarCreated")),
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, std::ptr::from_ref(&*state) as isize);
            let tray = Self { state, rx };
            ensure!(
                Shell_NotifyIconW(NIM_ADD, &tray.state.data) != 0,
                "未能添加 MIXR 托盘图标"
            );
            Ok(tray)
        }
    }
    pub fn poll(&self) -> Option<Action> {
        self.rx.try_recv().ok()
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        unsafe {
            let h = self.state.data.hWnd;
            SetWindowLongPtrW(h, GWLP_USERDATA, 0);
            Shell_NotifyIconW(NIM_DELETE, &self.state.data);
            DestroyWindow(h);
            DestroyIcon(self.state.data.hIcon);
        }
    }
}

const SHOW: u32 = WM_APP + 52;
pub struct Instance(HANDLE);
impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
/// Hold a per-user, per-logon session object until the application exits.
/// The second invocation can only request that the existing UI be shown.
pub fn claim() -> Result<Option<Instance>> {
    use windows_sys::Win32::System::Threading::CreateMutexW;
    let name: Vec<_> = format!(r"Local\MIXR.Workbench.{}", mixr_display::user_sid()?)
        .encode_utf16()
        .chain([0])
        .collect();
    unsafe {
        let handle = CreateMutexW(null(), 0, name.as_ptr());
        let error = GetLastError();
        if handle.is_null() {
            return Err(std::io::Error::from_raw_os_error(error as i32).into());
        }
        let instance = Instance(handle);
        if error != ERROR_ALREADY_EXISTS {
            return Ok(Some(instance));
        }
        for _ in 0..10 {
            let window = FindWindowW(w!("MIXR.Rust.Tray.1"), null());
            if !window.is_null() {
                let mut pid = 0;
                GetWindowThreadProcessId(window, &mut pid);
                if pid != 0 {
                    AllowSetForegroundWindow(pid);
                }
                PostMessageW(window, SHOW, 0, 0);
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
        Ok(None)
    }
}
