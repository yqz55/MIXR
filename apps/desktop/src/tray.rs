//! The hidden owner lives on the winit thread and is destroyed with the app.
use anyhow::{Result, ensure};
use eframe::egui::{Context, ViewportCommand};
use std::{
    ptr::{null, null_mut},
    sync::mpsc,
};
use wgpu::rwh::{HasWindowHandle, RawWindowHandle};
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
const CHILD_FRAMES: usize = 1;
struct State {
    root: HWND,
    tx: mpsc::Sender<Action>,
    data: NOTIFYICONDATAW,
    restart: u32,
}
impl State {
    fn menu_command(&self, id: i32) {
        self.emit(match id {
            1 => Action::Open,
            2 => Action::Capture,
            3 => Action::Maintain,
            4 => Action::Exit,
            _ => return,
        });
    }
    fn emit(&self, a: Action) {
        if self.tx.send(a).is_ok() {
            self.wake_root();
        }
    }
    fn wake_root(&self) {
        // winit's request_redraw uses RDW_INTERNALPAINT, which Windows skips
        // for hidden windows. Queue a root frame after the tray callback
        // returns, even when the workbench is hidden or a child has focus.
        unsafe {
            PostMessageW(self.root, WM_PAINT, 0, 0);
        }
    }
}
pub struct Tray {
    rx: mpsc::Receiver<Action>,
    state: Box<State>,
    child_timer: bool,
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
            // A normal WM_CLOSE only hides the workbench. Setup needs the
            // tray's actual Exit path to release sessions and display leases.
            if msg == SETUP_EXIT && w == GetCurrentProcessId() as usize {
                s.emit(Action::Exit);
                return 0;
            }
            if msg == WM_TIMER && w == CHILD_FRAMES {
                s.wake_root();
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
                        AppendMenuW(menu, MF_STRING, 1, w!("显示主界面"));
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
                        s.menu_command(a);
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
    pub fn new(cc: &eframe::CreationContext<'_>) -> Result<Self> {
        let RawWindowHandle::Win32(window) = cc.window_handle()?.as_raw() else {
            anyhow::bail!("无法获取主窗口句柄");
        };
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
                root: window.hwnd.get() as HWND,
                tx,
                data,
                restart: RegisterWindowMessageW(w!("TaskbarCreated")),
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, std::ptr::from_ref(&*state) as isize);
            let tray = Self {
                state,
                rx,
                child_timer: false,
            };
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
    pub fn hide_root(&mut self, ctx: &Context, children_open: bool) {
        // Immediate video and file viewports render inside the root's update.
        // Keep those frames flowing only while a child still needs them.
        if children_open {
            self.child_timer = unsafe {
                SetTimer(self.state.data.hWnd, CHILD_FRAMES, USER_TIMER_MINIMUM, None) != 0
            };
            if !self.child_timer {
                ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                return;
            }
        }
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
    }
    pub fn stop_child_timer(&mut self) {
        if self.child_timer {
            unsafe {
                KillTimer(self.state.data.hWnd, CHILD_FRAMES);
            }
            self.child_timer = false;
        }
    }
    pub fn close_root(&self, ctx: &Context) {
        ctx.send_viewport_cmd(ViewportCommand::Close);
        // eframe turns Close into a close request on the following frame.
        // The root must stay hidden through both frames to avoid a flash.
        self.state.wake_root();
    }
}
impl Drop for Tray {
    fn drop(&mut self) {
        self.stop_child_timer();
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
const SETUP_EXIT: u32 = WM_APP + 53;
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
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

#[cfg(test)]
#[test]
fn hidden_workbench_receives_actions_and_a_final_close_frame() {
    use eframe::egui::ViewportId;

    // A private, never-shown window. No shell icon or live workbench needed.
    let root = unsafe {
        CreateWindowExW(
            WS_EX_TOOLWINDOW,
            w!("STATIC"),
            null(),
            WS_POPUP,
            0,
            0,
            1,
            1,
            null_mut(),
            null_mut(),
            null_mut(),
            null(),
        )
    };
    assert!(!root.is_null());
    let (tx, rx) = mpsc::channel();
    let mut tray = Tray {
        rx,
        state: Box::new(State {
            root,
            tx,
            data: NOTIFYICONDATAW {
                hWnd: root,
                ..Default::default()
            },
            restart: 0,
        }),
        child_timer: false,
    };
    let frame_pending =
        || unsafe { PeekMessageW(&mut MSG::default(), root, WM_PAINT, WM_PAINT, PM_REMOVE) != 0 };
    let ctx = Context::default();
    let _ = ctx.run(Default::default(), |ctx| tray.hide_root(ctx, true));
    assert!(tray.child_timer);
    tray.stop_child_timer();
    assert!(!tray.child_timer);
    assert!(!frame_pending());
    tray.state.menu_command(0);
    assert!(tray.poll().is_none());
    assert!(!frame_pending());
    tray.state.menu_command(1);
    assert!(frame_pending());
    assert!(matches!(tray.poll(), Some(Action::Open)));
    tray.state.menu_command(2);
    assert!(frame_pending());
    assert!(matches!(tray.poll(), Some(Action::Capture)));
    tray.state.menu_command(3);
    assert!(frame_pending());
    assert!(matches!(tray.poll(), Some(Action::Maintain)));
    tray.state.menu_command(4);
    assert!(frame_pending());
    assert!(matches!(tray.poll(), Some(Action::Exit)));
    unsafe {
        SetWindowLongPtrW(
            root,
            GWLP_USERDATA,
            std::ptr::from_ref(&*tray.state) as isize,
        );
        handler(root, SETUP_EXIT, 0, 0);
        assert!(tray.poll().is_none());
        handler(root, SETUP_EXIT, GetCurrentProcessId() as usize, 0);
    }
    assert!(frame_pending());
    assert!(matches!(tray.poll(), Some(Action::Exit)));
    let output = ctx.run(Default::default(), |ctx| tray.close_root(ctx));
    assert!(
        output.viewport_output[&ViewportId::ROOT]
            .commands
            .contains(&ViewportCommand::Close)
    );
    assert!(frame_pending());
    assert_eq!(unsafe { IsWindowVisible(root) }, 0);
}
