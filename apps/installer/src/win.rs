//! Thin Win32 host. Controls are created once. Only their visibility changes.
//! WM_COMMAND is posted back to the message loop so Rust never holds a mutable
//! reference to wizard state across a re-entrant window callback.
use anyhow::{Context, Result, ensure};
use std::{
    io,
    ptr::{null, null_mut},
};
use windows_sys::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::{LibraryLoader::GetModuleHandleW, SystemServices::*},
        UI::{
            Controls::*,
            Input::KeyboardAndMouse::{EnableWindow, IsWindowEnabled, SetFocus},
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};
pub type Id = i32;
pub const NEXT: Id = IDOK;
pub const CANCEL: Id = IDCANCEL;
pub const BACK: Id = 3;
pub const TITLE: Id = 10;
pub const SUB: Id = 11;
const ICON: Id = 12;
pub const NOTE: Id = 15;
pub const INFO: Id = 20;
pub const LABEL: Id = 21;
pub const LANG: Id = 22;
pub const DEST: Id = 23;
pub const BROWSE: Id = 24;
pub const NAME: Id = 25;
pub const SHORTCUT: Id = 26;
pub const ACCESS: Id = 27;
pub const DISPLAY: Id = 28;
pub const TIP: Id = 29;
pub const SUMMARY: Id = 30;
pub const BAR: Id = 31;
pub const REPORT: Id = 32;
pub const LAUNCH: Id = 33;
pub const RESTART: Id = 34;
pub const REVOKE: Id = 35;
pub const REMOVE_OLD: Id = 36;
pub const UP: Id = 37;
pub const SELECT: Id = 38;
pub const FOLDERS: Id = 39;
pub const CURRENT: Id = 40;
pub const INTRO: Id = 41;
pub const HELP: Id = 42;
pub const ERROR_TEXT: Id = 43;
pub const NEW_DEVICE: Id = 44;
pub const NOTICE: Id = 45;
pub const SECTION: Id = 46;
const COMMAND: u32 = WM_APP + 2;
pub enum Event {
    Command(Id, u32),
    Tick,
    Exit,
}

pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
const WIDTH: i32 = 580;
const HEIGHT: i32 = 412;
const HEADER: i32 = 75;
const FOOT: i32 = 353;
const STYLE: u32 = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;

unsafe extern "system" fn window_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND => {
                PostMessageW(h, COMMAND, wp, lp);
                0
            }
            WM_CLOSE => {
                PostMessageW(h, COMMAND, CANCEL as usize, 0);
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            DM_GETDEFID => ((DC_HASDEFID << 16) | NEXT as u32) as isize,
            WM_ERASEBKGND => {
                let dc = wp as HDC;
                let mut r = RECT::default();
                GetClientRect(h, &mut r);
                FillRect(dc, &r, GetSysColorBrush(COLOR_BTNFACE));
                r.bottom = GetWindowLongPtrW(h, GWLP_USERDATA) as i32;
                FillRect(dc, &r, GetSysColorBrush(COLOR_WINDOW));
                1
            }
            WM_CTLCOLORSTATIC => {
                let id = GetDlgCtrlID(lp as HWND);
                if matches!(id, TITLE | SUB | ICON) {
                    SetBkColor(wp as HDC, GetSysColor(COLOR_WINDOW));
                    SetTextColor(wp as HDC, GetSysColor(COLOR_WINDOWTEXT));
                    return GetSysColorBrush(COLOR_WINDOW) as isize;
                }
                if id == ERROR_TEXT {
                    SetBkColor(wp as HDC, GetSysColor(COLOR_BTNFACE));
                    SetTextColor(wp as HDC, 0x002321aa);
                    return GetSysColorBrush(COLOR_BTNFACE) as isize;
                }
                DefWindowProcW(h, msg, wp, lp)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
}
fn scale_factor(work: RECT, dpi: i32, frame: [i32; 2]) -> f64 {
    (dpi.max(96) as f64 / 96.)
        .min((work.right - work.left - frame[0] - 12) as f64 / WIDTH as f64)
        .min((work.bottom - work.top - frame[1] - 12) as f64 / HEIGHT as f64)
        .clamp(0.7, 4.)
}
// Sizes are logical pixels at 96 DPI. Keep English unchanged. Chinese text
// uses the Windows UI face instead of the system-dependent Segoe fallback.
fn font_sizes(english: bool) -> (i32, i32) {
    if english { (14, 19) } else { (13, 18) }
}
struct Fonts {
    normal: HFONT,
    heading: HFONT,
}
impl Fonts {
    fn new(scale: f64, english: bool) -> Self {
        let family = if english {
            w!("Segoe UI")
        } else {
            w!("Microsoft YaHei UI")
        };
        let make = |size: i32, weight| unsafe {
            CreateFontW(
                -((size as f64 * scale).round() as i32),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET as _,
                0,
                0,
                0,
                0,
                family,
            )
        };
        let (body, title) = font_sizes(english);
        Self {
            normal: make(body, 400),
            heading: make(title, 600),
        }
    }
}
impl Drop for Fonts {
    fn drop(&mut self) {
        unsafe {
            DeleteObject(self.normal);
            DeleteObject(self.heading);
        }
    }
}

pub struct Ui {
    pub hwnd: HWND,
    instance: HINSTANCE,
    scale: f64,
    zh: Fonts,
    en: Fonts,
    english: Option<bool>,
}
impl Drop for Ui {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(self.hwnd) != 0 {
                DestroyWindow(self.hwnd);
            }
        }
    }
}
pub fn message(text: &str) {
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(text).as_ptr(),
            w!("MIXR Setup"),
            MB_OK | MB_ICONERROR | MB_SETFOREGROUND,
        );
    }
}
impl Ui {
    pub fn new() -> Result<Self> {
        unsafe {
            SetProcessDPIAware();
            let init = INITCOMMONCONTROLSEX {
                dwSize: size_of::<INITCOMMONCONTROLSEX>() as _,
                dwICC: ICC_PROGRESS_CLASS | ICC_STANDARD_CLASSES,
            };
            ensure!(
                InitCommonControlsEx(&init) != 0,
                "InitCommonControlsEx: {}",
                io::Error::last_os_error()
            );
            let instance = GetModuleHandleW(null());
            let icon = LoadIconW(instance, 1usize as PCWSTR);
            let class = WNDCLASSW {
                lpfnWndProc: Some(window_proc),
                hInstance: instance,
                hIcon: icon,
                hCursor: LoadCursorW(null_mut(), IDC_ARROW),
                hbrBackground: GetSysColorBrush(COLOR_BTNFACE),
                lpszClassName: w!("MIXR.Native.Setup"),
                ..Default::default()
            };
            if RegisterClassW(&class) == 0 {
                return Err(io::Error::last_os_error()).context("RegisterClassW");
            }
            let mut work = RECT::default();
            if SystemParametersInfoW(SPI_GETWORKAREA, 0, (&raw mut work).cast(), 0) == 0 {
                work.right = GetSystemMetrics(SM_CXSCREEN);
                work.bottom = GetSystemMetrics(SM_CYSCREEN);
            }
            let dc = GetDC(null_mut());
            let dpi = GetDeviceCaps(dc, LOGPIXELSY as i32);
            ReleaseDC(null_mut(), dc);
            let mut r = RECT::default();
            AdjustWindowRectEx(&mut r, STYLE, 0, WS_EX_CONTROLPARENT);
            let (fw, fh) = (r.right - r.left, r.bottom - r.top);
            let scale = scale_factor(work, dpi, [fw, fh]);
            let px = |a: i32| (a as f64 * scale).round() as i32;
            let (width, height) = (px(WIDTH) + fw, px(HEIGHT) + fh);
            let hwnd = CreateWindowExW(
                WS_EX_CONTROLPARENT,
                class.lpszClassName,
                w!("MIXR Setup"),
                STYLE,
                work.left + (work.right - work.left - width) / 2,
                work.top + (work.bottom - work.top - height) / 2,
                width,
                height,
                null_mut(),
                null_mut(),
                instance,
                null(),
            );
            if hwnd.is_null() {
                return Err(io::Error::last_os_error()).context("CreateWindowExW");
            }
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, px(HEADER) as isize);
            let ui = Self {
                hwnd,
                instance,
                scale,
                zh: Fonts::new(scale, false),
                en: Fonts::new(scale, true),
                english: None,
            };
            ui.controls()?;
            let size = px(42);
            let big = LoadImageW(
                instance,
                1usize as PCWSTR,
                IMAGE_ICON,
                size,
                size,
                LR_SHARED,
            );
            ui.send(
                ICON,
                STM_SETICON,
                if big.is_null() {
                    icon as usize
                } else {
                    big as usize
                },
                0,
            );
            ensure!(
                SetTimer(hwnd, 1, 75, None) != 0,
                "SetTimer: {}",
                io::Error::last_os_error()
            );
            Ok(ui)
        }
    }
    fn add(&self, id: Id, kind: PCWSTR, style: u32, area: [i32; 4]) -> Result<()> {
        let [x, y, width, height] = area.map(|a| (a as f64 * self.scale).round() as i32);
        let border = if matches!(id, DEST | NAME | SUMMARY | FOLDERS | REPORT) {
            WS_EX_CLIENTEDGE
        } else {
            0
        };
        unsafe {
            let ctrl = CreateWindowExW(
                border,
                kind,
                w!(""),
                WS_CHILD | style,
                x,
                y,
                width,
                height,
                self.hwnd,
                id as usize as HMENU,
                self.instance,
                null(),
            );
            if ctrl.is_null() {
                return Err(io::Error::last_os_error())
                    .with_context(|| format!("CreateWindowExW control {id}"));
            }
        }
        Ok(())
    }
    pub fn language(&mut self, english: bool) {
        if self.english == Some(english) {
            return;
        }
        self.english = Some(english);
        let face = if english { &self.en } else { &self.zh };
        for id in [TITLE, SUB, NOTE, NEXT, BACK, CANCEL]
            .into_iter()
            .chain(INFO..=SECTION)
        {
            let font = match id {
                TITLE => face.heading,
                NOTE => self.en.normal,
                _ => face.normal,
            };
            self.send(id, WM_SETFONT, font as usize, 1);
        }
    }
    fn controls(&self) -> Result<()> {
        let normal = WS_TABSTOP;
        let check = normal | BS_AUTOCHECKBOX as u32;
        let entry = normal | ES_AUTOHSCROLL as u32;
        let memo = normal | WS_VSCROLL | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32;
        let text = SS_NOPREFIX;
        self.add(TITLE, w!("STATIC"), text, [25, 12, 480, 29])?;
        self.add(SUB, w!("STATIC"), text, [26, 42, 477, 28])?;
        self.add(
            ICON,
            w!("STATIC"),
            SS_ICON | SS_REALSIZEIMAGE,
            [514, 15, 46, 46],
        )?;
        self.add(13, w!("STATIC"), SS_ETCHEDHORZ, [0, HEADER, WIDTH, 2])?;
        self.add(14, w!("STATIC"), SS_ETCHEDHORZ, [0, FOOT, WIDTH, 2])?;
        self.add(NOTE, w!("STATIC"), text, [18, 374, 218, 24])?;
        self.add(INTRO, w!("STATIC"), text, [28, 100, 524, 65])?;
        self.add(LABEL, w!("STATIC"), 0, [28, 166, 524, 23])?;
        self.add(
            LANG,
            w!("COMBOBOX"),
            normal | CBS_DROPDOWNLIST as u32 | WS_VSCROLL,
            [28, 199, 320, 160],
        )?;
        self.add(HELP, w!("STATIC"), text, [28, 245, 524, 70])?;
        self.add(INFO, w!("STATIC"), text, [28, 98, 524, 27])?;
        self.add(DEST, w!("EDIT"), entry, [28, 148, 414, 28])?;
        self.add(BROWSE, w!("BUTTON"), normal, [452, 147, 100, 30])?;
        self.add(NAME, w!("EDIT"), entry, [28, 126, 524, 28])?;
        self.add(SHORTCUT, w!("BUTTON"), check, [28, 170, 524, 25])?;
        self.add(ACCESS, w!("BUTTON"), check, [28, 201, 524, 25])?;
        self.add(DISPLAY, w!("BUTTON"), check, [28, 232, 524, 25])?;
        self.add(TIP, w!("STATIC"), text, [28, 265, 524, 53])?;
        self.add(
            SECTION,
            w!("COMBOBOX"),
            normal | CBS_DROPDOWNLIST as u32 | WS_VSCROLL,
            [28, 90, 524, 160],
        )?;
        self.add(SUMMARY, w!("EDIT"), memo, [28, 120, 524, 193])?;
        self.add(BAR, PROGRESS_CLASSW, 0, [28, 148, 524, 21])?;
        self.add(REPORT, w!("EDIT"), memo, [28, 184, 524, 128])?;
        self.add(LAUNCH, w!("BUTTON"), check, [28, 218, 524, 26])?;
        for (id, y) in [(RESTART, 155), (REVOKE, 199), (REMOVE_OLD, 243)] {
            self.add(id, w!("BUTTON"), normal, [28, y, 350, 34])?;
        }
        self.add(
            CURRENT,
            w!("STATIC"),
            text | SS_PATHELLIPSIS,
            [28, 96, 410, 26],
        )?;
        self.add(UP, w!("BUTTON"), normal, [444, 89, 108, 29])?;
        self.add(
            FOLDERS,
            w!("LISTBOX"),
            normal | WS_VSCROLL | WS_HSCROLL | (LBS_NOTIFY | LBS_NOINTEGRALHEIGHT) as u32,
            [28, 126, 524, 157],
        )?;
        self.add(SELECT, w!("BUTTON"), normal, [28, 289, 230, 29])?;
        self.add(ERROR_TEXT, w!("STATIC"), text, [28, 318, 524, 34])?;
        self.add(NOTICE, w!("STATIC"), text, [28, 166, 524, 52])?;
        self.add(NEW_DEVICE, w!("BUTTON"), check, [28, 224, 524, 28])?;
        self.add(BACK, w!("BUTTON"), normal, [244, 369, 98, 29])?;
        self.add(
            NEXT,
            w!("BUTTON"),
            normal | BS_DEFPUSHBUTTON as u32,
            [344, 369, 108, 29],
        )?;
        self.add(CANCEL, w!("BUTTON"), normal, [466, 369, 96, 29])?;
        self.send(NAME, EM_SETLIMITTEXT, 63, 0);
        self.send(DEST, EM_SETLIMITTEXT, 190, 0);
        for s in ["跟随系统 / System default", "简体中文", "English"] {
            self.add_string(LANG, CB_ADDSTRING, s);
        }
        Ok(())
    }
    pub fn show(&self) {
        unsafe {
            ShowWindow(self.hwnd, SW_SHOWNORMAL);
            if IsWindowVisible(self.hwnd) == 0 {
                ShowWindow(self.hwnd, SW_SHOW);
            }
            UpdateWindow(self.hwnd);
        }
    }
    pub fn control(&self, id: Id) -> HWND {
        unsafe { GetDlgItem(self.hwnd, id) }
    }
    pub fn send(&self, id: Id, msg: u32, wp: usize, lp: isize) -> isize {
        unsafe { SendMessageW(self.control(id), msg, wp, lp) }
    }
    pub fn add_string(&self, id: Id, msg: u32, value: &str) -> isize {
        self.send(id, msg, 0, wide(value).as_ptr() as _)
    }
    pub fn text(&self, id: Id, value: &str) {
        unsafe {
            SetWindowTextW(
                if id == 0 { self.hwnd } else { self.control(id) },
                wide(value).as_ptr(),
            );
        }
    }
    pub fn read(&self, id: Id) -> String {
        unsafe {
            let h = self.control(id);
            let mut s = vec![0u16; GetWindowTextLengthW(h) as usize + 1];
            let len = GetWindowTextW(h, s.as_mut_ptr(), s.len() as i32);
            String::from_utf16_lossy(&s[..len as usize])
        }
    }
    pub fn checked(&self, id: Id) -> bool {
        self.send(id, BM_GETCHECK, 0, 0) == BST_CHECKED as isize
    }
    pub fn check(&self, id: Id, state: bool) {
        self.send(id, BM_SETCHECK, state as usize, 0);
    }
    pub fn enable(&self, id: Id, yes: bool) {
        unsafe {
            EnableWindow(self.control(id), yes as i32);
        }
    }
    pub fn visible(&self, id: Id, yes: bool) {
        unsafe {
            ShowWindow(self.control(id), if yes { SW_SHOWNA } else { SW_HIDE });
        }
    }
    pub fn enabled(&self, id: Id) -> bool {
        unsafe { IsWindowEnabled(self.control(id)) != 0 && IsWindowVisible(self.control(id)) != 0 }
    }
    pub fn focus(&self, id: Id) {
        unsafe {
            SetFocus(self.control(id));
        }
    }
    pub fn page(&self, ids: &[Id], can_close: bool) {
        self.text(ERROR_TEXT, "");
        for id in TITLE..=NOTE {
            self.visible(id, true);
        }
        for id in INFO..=SECTION {
            self.visible(id, id == ERROR_TEXT || ids.contains(&id));
        }
        self.visible(BACK, true);
        self.visible(NEXT, true);
        self.visible(CANCEL, true);
        self.enable(CANCEL, can_close);
        unsafe {
            EnableMenuItem(
                GetSystemMenu(self.hwnd, 0),
                SC_CLOSE,
                MF_BYCOMMAND | if can_close { MF_ENABLED } else { MF_GRAYED },
            );
        }
    }
    pub fn event(&self) -> Result<Event> {
        let mut msg = MSG::default();
        unsafe {
            loop {
                let result = GetMessageW(&mut msg, null_mut(), 0, 0);
                if result < 0 {
                    return Err(io::Error::last_os_error()).context("GetMessageW");
                }
                if result == 0 {
                    return Ok(Event::Exit);
                }
                if msg.hwnd == self.hwnd {
                    if msg.message == COMMAND {
                        return Ok(Event::Command(
                            (msg.wParam & 65535) as _,
                            (msg.wParam >> 16) as _,
                        ));
                    }
                    if msg.message == WM_TIMER {
                        return Ok(Event::Tick);
                    }
                }
                if IsDialogMessageW(self.hwnd, &msg) == 0 {
                    TranslateMessage(&msg);
                    DispatchMessageW(&msg);
                }
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chinese_text_one_step_smaller_at_all_common_dpis() {
        let zh = font_sizes(false);
        let en = font_sizes(true);
        assert_eq!(en, (14, 19));
        assert_eq!(zh, (en.0 - 1, en.1 - 1));
        for dpi in [96, 120, 144, 168, 192] {
            let px = |s: i32| (s * dpi + 48) / 96;
            assert!(px(zh.0) < px(en.0) && px(zh.1) < px(en.1));
        }
    }
    #[test]
    fn small_console_fits() {
        for (w, h, dpi) in [(800, 600, 96), (1024, 720, 144), (1920, 1040, 192)] {
            let zoom = scale_factor(
                RECT {
                    right: w,
                    bottom: h,
                    ..Default::default()
                },
                dpi,
                [16, 40],
            );
            assert!(zoom * WIDTH as f64 + 16. <= w as f64 && zoom * HEIGHT as f64 + 40. <= h as f64)
        }
    }
}
