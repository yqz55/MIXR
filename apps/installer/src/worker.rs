use super::*;
use anyhow::Context;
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
    Checked(EnrollmentPlan, Option<Arc<mixr_setup::Info>>),
    Complete { online: bool, audio: AudioSetup },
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
fn perform(tx: &Sender<Update>, job: Job, options: Options, preview: bool) -> Result<Update> {
    let en = options.english;
    let progress = |percent, msg: &str| {
        let _ = tx.send(Update::Progress(percent, msg.into()));
    };
    if job == Job::Install {
        ensure!(
            options.enrollment.is_some(),
            "{}",
            tr(
                en,
                "请先返回选项并重新检查设备身份。",
                "Go back to options and check the device identity again."
            )
        );
    }
    #[cfg(debug_assertions)]
    if preview {
        if job == Job::Check {
            std::thread::sleep(std::time::Duration::from_millis(400));
            let missing = std::env::args_os().any(|s| s == "--missing-identity");
            return Ok(Update::Checked(EnrollmentPlan::preview(missing), None));
        }
        let steps: &[(u32, &str)] = match job {
            Job::Install => &[
                (3, "正在核对安装授权…"),
                (9, "正在关闭 MIXR 并释放占用的文件…"),
                (12, "正在核对设备身份…"),
                (35, "正在复制文件…"),
                (60, "正在配置组网服务…"),
                (85, "正在配置 Mixr 虚拟设备（VB-CABLE）…"),
                (90, "正在保存设置…"),
                (100, "安装完成。"),
            ],
            Job::Uninstall => &[(10, "正在关闭 MIXR 并移除程序和服务…")],
            _ => &[(20, "正在维护 MIXR…")],
        };
        for &(p, s) in steps {
            progress(p, s);
            std::thread::sleep(std::time::Duration::from_millis(390));
        }
        return Ok(Update::Complete {
            online: true,
            audio: AudioSetup {
                reboot_required: job == Job::Install
                    && std::env::args_os().any(|s| s == "--reboot-required"),
                audio_unavailable: job == Job::Install
                    && std::env::args_os().any(|s| s == "--audio-unavailable"),
                ..AudioSetup::default()
            },
        });
    }
    ensure!(!preview, "Unexpected preview request in a release build");
    match job {
        Job::Check => {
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
            mixr_setup::check_target(path, options.shortcut, options.display)?;
            return Ok(Update::Checked(info.enrollment, Some(Arc::new(info))));
        }
        Job::Install => {
            let audio = mixr_setup::install(
                options.path.into(),
                options.name,
                en,
                !options.access,
                options.shortcut,
                options.display,
                options
                    .enrollment
                    .context("缺少已确认的设备登记方案，请重新检查。")?,
                options
                    .info
                    .as_deref()
                    .context("请返回选项重新检查安装文件。")?,
                |p, s| progress(p, &s),
            )?;
            return Ok(Update::Complete {
                online: mixr_setup::network_online(),
                audio,
            });
        }
        Job::Uninstall => {
            progress(10, "正在关闭 MIXR 并移除程序和服务…");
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
    Ok(Update::Complete {
        online: false,
        audio: AudioSetup::default(),
    })
}
impl Worker {
    pub fn new(job: Job, options: Options, preview: bool) -> Result<Self> {
        let (tx, rx) = mpsc::channel();
        std::thread::Builder::new()
            .name("MIXR setup".into())
            .spawn(move || {
                let status = match perform(&tx, job, options, preview) {
                    Ok(status) => status,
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
        Job::Check => "Checking installation requirements…",
        Job::Install => match p {
            0..=7 => "Checking installation authorization…",
            8 => "Checking system configuration…",
            9 => "Closing running copies of MIXR…",
            10..=11 => "Backing up previous registration data…",
            12..=34 => "Verifying device registration…",
            35..=59 => "Preparing application files…",
            60..=76 => "Configuring network services…",
            77..=84 => "Registering the application and shortcuts…",
            85..=89 => "Setting up Mixr Virtual Device (VB-CABLE)…",
            90..=94 => "Applying display settings…",
            95..=99 => "Restoring previous files and settings…",
            _ => "Installation complete.",
        },
        Job::Uninstall => "Closing MIXR and removing the app and services…",
        Job::Revoke => "Revoking display permission…",
        Job::Restart => "Restarting the network service…",
        Job::RemoveLegacy => "Removing the legacy display…",
    }
    .into()
}
