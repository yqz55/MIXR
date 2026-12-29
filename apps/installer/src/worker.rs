use super::*;
use std::{
    os::windows::ffi::OsStrExt,
    path::Path,
    sync::mpsc::{self, Receiver, Sender, TryRecvError},
};
use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Job {
    Check,
    Install,
    Uninstall,
    Restart,
    Revoke,
    RemoveLegacy,
}
pub enum Update {
    Progress(u32, String),
    Complete(bool),
    Failure(String),
}
pub struct Worker {
    pub job: Job,
    rx: Receiver<Update>,
}
fn available(path: &Path) -> Option<u64> {
    let root = path.ancestors().last()?;
    let wide: Vec<_> = root.as_os_str().encode_wide().chain([0]).collect();
    let mut bytes = 0;
    unsafe {
        (GetDiskFreeSpaceExW(
            wide.as_ptr(),
            &mut bytes,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
        ) != 0)
            .then_some(bytes)
    }
}
fn perform(tx: &Sender<Update>, job: Job, options: Options, preview: bool) -> Result<bool> {
    let en = options.english;
    let progress = |percent, msg: &str| {
        let _ = tx.send(Update::Progress(percent, msg.into()));
    };
    if preview {
        let steps: &[(u32, &str)] = if job == Job::Check {
            &[(35, "正在检查安装文件…"), (80, "正在检查安装目录…")]
        } else {
            &[
                (3, "正在核对安装文件…"),
                (12, "正在核对设备身份…"),
                (35, "正在复制文件…"),
                (60, "正在配置组网服务…"),
                (90, "正在保存设置…"),
                (100, "安装完成。"),
            ]
        };
        for &(p, s) in steps {
            progress(p, s);
            std::thread::sleep(std::time::Duration::from_millis(if job == Job::Check {
                160
            } else {
                390
            }));
        }
        return Ok(true);
    }
    match job {
        Job::Check => {
            progress(8, "正在校验安装文件…");
            let info = mixr_setup::inspect()?;
            ensure!(
                !info
                    .previous
                    .as_deref()
                    .is_some_and(|v| version(v) > version(VERSION)),
                "{}",
                tr(
                    en,
                    "已安装更高版本，无法降级。",
                    "A newer version is already installed."
                )
            );
            progress(52, "正在检查安装目录和可用空间…");
            let path = Path::new(&options.path);
            mixr_setup::validate_directory(path)?;
            let bytes = info.bytes + std::env::current_exe()?.metadata()?.len();
            if let Some(free) = available(path) {
                ensure!(
                    free >= bytes,
                    "{} {} MB",
                    tr(
                        en,
                        "磁盘空间不足。安装至少需要",
                        "Insufficient space. Minimum required:"
                    ),
                    bytes.div_ceil(1 << 20)
                );
            }
            progress(80, "正在检查系统服务和已安装的程序…");
            mixr_setup::check_services()?;
            ensure!(
                !mixr_setup::busy(),
                "{}",
                tr(
                    en,
                    "请在系统托盘退出 MIXR 后重试。",
                    "Quit MIXR from the system tray and try again."
                )
            );
            progress(100, "检查完成。");
        }
        Job::Install => {
            mixr_setup::install(
                options.path.into(),
                options.name,
                en,
                !options.access,
                options.shortcut,
                options.display,
                |p, s| progress(p, &s),
            )?;
            return Ok(mixr_setup::network_online());
        }
        Job::Uninstall => {
            progress(10, "正在移除程序和服务…");
            mixr_setup::uninstall()?;
        }
        Job::Restart => {
            progress(20, "正在重启组网服务…");
            mixr_setup::restart_network()?;
        }
        Job::Revoke => {
            progress(20, "正在撤销显示许可…");
            mixr_setup::revoke_display()?;
        }
        Job::RemoveLegacy => {
            progress(20, "正在移除旧版显示设备…");
            mixr_setup::remove_legacy()?;
        }
    }
    Ok(false)
}
impl Worker {
    pub fn new(job: Job, options: Options, preview: bool) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("MIXR setup".into())
            .spawn(move || {
                let status = match perform(&tx, job, options, preview) {
                    Ok(ready) => Update::Complete(ready),
                    Err(e) => Update::Failure(format!("{e:#}")),
                };
                let _ = tx.send(status);
            })?;
        Ok(Self { job, rx })
    }
    pub fn poll(&self) -> Option<Update> {
        match self.rx.try_recv() {
            Ok(v) => Some(v),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Update::Failure(
                "安装工作线程意外中止。 / Setup worker stopped unexpectedly.".into(),
            )),
        }
    }
}
pub fn status(en: bool, job: Job, p: u32, original: &str) -> String {
    if !en {
        return original.to_owned();
    }
    match job {
        Job::Check => match p {
            0..=49 => "Verifying setup files…",
            50..=75 => "Checking destination and disk space…",
            76..=99 => "Checking installed services…",
            _ => "Checks complete.",
        },
        Job::Install => match p {
            0..=7 => "Verifying setup files…",
            8..=11 => "Checking system configuration…",
            12..=34 => "Verifying device registration…",
            35..=59 => "Preparing application files…",
            60..=76 => "Configuring network services…",
            77..=89 => "Registering the application and shortcuts…",
            90..=94 => "Applying display settings…",
            95..=99 => "Restoring previous files and settings…",
            _ => "Installation complete.",
        },
        Job::Uninstall => "Removing application and services…",
        Job::Revoke => "Revoking display permission…",
        Job::Restart => "Restarting the network service…",
        Job::RemoveLegacy => "Removing the legacy display…",
    }
    .into()
}
