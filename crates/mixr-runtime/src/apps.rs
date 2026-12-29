use super::vault;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    path::Path,
    process::{Child, Command},
};
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "PascalCase")]
struct App {
    name: String,
    path: String,
}
impl App {
    fn check(&self) -> Result<()> {
        let file = Path::new(&self.path);
        ensure!(
            mixr_core::valid_app(&self.name)
                && !self.name.eq_ignore_ascii_case("Desktop")
                && self.path.as_bytes().get(1) == Some(&b':')
                && file.is_absolute()
                && file.is_file()
                && file
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("exe")),
            "请选择本机可执行文件并填写有效名称"
        );
        Ok(())
    }
}
#[derive(Default)]
pub struct Apps {
    items: Vec<App>,
    current: Option<(String, Option<Child>)>,
}
impl Apps {
    pub fn load() -> Result<Self> {
        let f = vault::home()?.join("applications.json");
        let mut app = Self::default();
        if f.try_exists()? {
            ensure!(f.metadata()?.len() < 256 * 1024, "应用配置过大");
            app.items = serde_json::from_slice(&std::fs::read(f)?)?;
            ensure!(app.items.len() <= 64, "应用过多");
            app.items.retain(|a| a.check().is_ok())
        }
        Ok(app)
    }
    pub fn names(&self) -> Vec<String> {
        std::iter::once("Desktop".to_owned())
            .chain(self.items.iter().map(|a| a.name.clone()))
            .collect()
    }
    pub fn register(&mut self, name: String, path: String) -> Result<()> {
        let app = App { name, path };
        app.check()?;
        let mut next = self.items.clone();
        next.retain(|a| !a.name.eq_ignore_ascii_case(&app.name));
        ensure!(next.len() < 64, "本机应用已满");
        next.push(app);
        vault::atomic(
            &vault::home()?.join("applications.json"),
            &serde_json::to_vec(&next)?,
        )?;
        self.items = next;
        Ok(())
    }
    pub fn current(&mut self) -> Option<String> {
        if self.current.as_mut().is_some_and(|(_, p)| {
            p.as_mut()
                .is_some_and(|c| matches!(c.try_wait(), Ok(Some(_))))
        }) {
            self.current = None
        }
        self.current.as_ref().map(|a| a.0.clone())
    }
    pub fn launch(&mut self, name: &str) -> Result<()> {
        if let Some(s) = self.current() {
            ensure!(s.eq_ignore_ascii_case(name), "主机已有运行中的应用");
            return Ok(());
        }
        let child = if name.eq_ignore_ascii_case("Desktop") {
            None
        } else {
            let app = self
                .items
                .iter()
                .find(|a| a.name.eq_ignore_ascii_case(name))
                .context("应用尚未在主机登记")?;
            app.check()?;
            Some(
                Command::new(&app.path)
                    .current_dir(Path::new(&app.path).parent().context("应用路径")?)
                    .spawn()?,
            )
        };
        self.current = Some((name.into(), child));
        Ok(())
    }
    pub fn quit(&mut self) -> Result<()> {
        if self.current().is_none() {
            return Ok(());
        }
        if let Some((_, Some(child))) = &self.current {
            use windows_sys::Win32::Foundation::{HWND, LPARAM};
            use windows_sys::Win32::UI::WindowsAndMessaging::*;
            unsafe extern "system" fn visit(hwnd: HWND, params: LPARAM) -> i32 {
                let state = unsafe { &mut *(params as *mut (u32, bool)) };
                let mut pid = 0;
                unsafe {
                    GetWindowThreadProcessId(hwnd, &mut pid);
                    if pid == state.0
                        && IsWindowVisible(hwnd) != 0
                        && GetWindow(hwnd, GW_OWNER).is_null()
                    {
                        state.1 = PostMessageW(hwnd, WM_CLOSE, 0, 0) != 0;
                        return 0;
                    }
                }
                1
            }
            let mut state = (child.id(), false);
            unsafe {
                EnumWindows(Some(visit), std::ptr::from_mut(&mut state) as isize);
            }
            ensure!(state.1, "请在主机中关闭此应用");
        } else {
            self.current = None
        }
        Ok(())
    }
}
