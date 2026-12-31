//! Install only the standard VB-CABLE, never the other VB-Audio devices.
//! The interactive desktop does not download or elevate an installer.
use super::{cable_package, os, package::digest};
use anyhow::{Context, Result, bail, ensure};
use mixr_display::require_protected;
use std::{
    fs::File,
    io::{Cursor, Read, Write},
    os::windows::{fs::OpenOptionsExt, process::CommandExt},
    path::Path,
    process::Command,
    thread,
    time::{Duration, Instant},
};
use windows_service::{
    service::{ServiceAccess, ServiceStartType, ServiceState},
    service_manager::{ServiceManager, ServiceManagerAccess},
};
use windows_sys::{
    Win32::{
        Devices::DeviceAndDriverInstallation::*, Foundation::ERROR_SUCCESS_REBOOT_REQUIRED,
        Storage::FileSystem::FILE_SHARE_READ, System::Threading::CREATE_NO_WINDOW,
    },
    core::w,
};
use zip::ZipArchive;

const SETUP: &str = "VBCABLE_Setup_x64.exe";
const HARDWARE: &str = "VBAudioVACWDM";

#[derive(Clone, Copy, Debug, Default)]
pub struct AudioSetup {
    pub reboot_required: bool,
    pub audio_unavailable: bool,
    pub defaults_warning: bool,
    pub names_pending: bool,
}

impl AudioSetup {
    // Branding is best effort and runs only after the rest of setup commits.
    // The desktop can retry pending names when Windows publishes the endpoints.
    pub(super) fn localize(
        &mut self,
        managed: bool,
        update: impl FnOnce() -> std::io::Result<bool>,
    ) {
        self.names_pending = managed && (self.audio_unavailable || !matches!(update(), Ok(true)));
    }
}

fn archive(bytes: &[u8]) -> Result<ZipArchive<Cursor<&[u8]>>> {
    ensure!(
        digest(bytes) == cable_package::SHA256,
        "VB-CABLE 原厂包校验失败。"
    );
    Ok(ZipArchive::new(Cursor::new(bytes))?)
}

/// Preflight is read-only. No extraction or device access before consent.
pub(super) fn check(bytes: &[u8]) -> Result<u64> {
    let mut zip = archive(bytes)?;
    let mut size = 0;
    for index in 0..zip.len() {
        let entry = zip.by_index(index)?;
        let name = entry.name();
        ensure!(
            entry.is_file()
                && !name.ends_with('.')
                && name
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                && entry.size() <= 2 << 20,
            "VB-CABLE 安装文件无效。"
        );
        size += entry.size();
    }
    zip.by_name(SETUP).context("缺少 VB-CABLE x64 安装程序")?;
    Ok(size)
}

// Never start code from the user's temp directory. Files inherit the private
// staging ACL and stay locked against changes until the vendor process exits.
fn unpack(folder: &Path, bytes: &[u8]) -> Result<Vec<File>> {
    let mut zip = archive(bytes)?;
    let mut guards = Vec::with_capacity(zip.len());
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index)?;
        let path = folder.join(entry.enclosed_name().context("VB-CABLE 文件路径无效")?);
        let mut contents = Vec::with_capacity(entry.size() as usize);
        entry.read_to_end(&mut contents)?;
        File::create_new(&path)?.write_all(&contents)?;
        let mut file = File::options()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&path)?;
        let mut stored = Vec::with_capacity(contents.len());
        file.read_to_end(&mut stored)?;
        ensure!(stored == contents, "VB-CABLE 安装文件已更改。");
        guards.push(file);
    }
    Ok(guards)
}

fn command(folder: &Path) -> Command {
    let mut cmd = Command::new(folder.join(SETUP));
    cmd.current_dir(folder)
        .args(["-i", "-h"])
        .creation_flags(CREATE_NO_WINDOW);
    cmd
}

fn install(bin: &Path, bytes: &[u8]) -> Result<u32> {
    require_protected(bin)?;
    let folder = tempfile::Builder::new()
        .prefix(".vb-cable-")
        .tempdir_in(bin)?;
    os::lock_file(folder.path(), None)?;
    let _guards = unpack(folder.path(), bytes)?;
    run_setup(command(folder.path()), Duration::from_secs(180))
}

fn run_setup(mut cmd: Command, limit: Duration) -> Result<u32> {
    let mut child = cmd.spawn().context("无法启动 VB-CABLE 安装程序")?;
    let start = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.code().context("VB-CABLE 安装程序异常中止")? as u32);
        }
        if start.elapsed() >= limit {
            // Only the specific child launched from the checked archive.
            child
                .kill()
                .context("VB-CABLE 安装超时，无法关闭安装进程")?;
            child.wait()?;
            bail!("VB-CABLE 安装超时。请检查 Windows 驱动安装提示，重启后重试。");
        }
        thread::sleep(Duration::from_millis(200));
    }
}

#[derive(Debug, PartialEq, Eq, Clone, Copy)]
enum Adapter {
    Missing,
    Disabled(u32),
    Present,
    Restart,
}

// A restart notice is not proof that this installation owns the adapter.
// Existing and newly enabled third-party installations retain their names.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Deployment {
    Ready,
    PendingRestart,
    EnabledPendingRestart,
    Installed,
}

fn cm(result: CONFIGRET) -> Result<()> {
    ensure!(
        result == CR_SUCCESS,
        "Windows 设备管理器返回错误 {result:#x}。"
    );
    Ok(())
}

fn matches_id(ids: &[u16]) -> bool {
    ids.split(|&c| c == 0)
        .take_while(|s| !s.is_empty())
        .any(|s| String::from_utf16_lossy(s).eq_ignore_ascii_case(HARDWARE))
}

// Use the MEDIA class and hardware ID from the signed INF. The friendly
// name alone is not sufficient to authorize changing a PnP device.
fn adapter() -> Result<Adapter> {
    let class = w!("{4d36e96c-e325-11ce-bfc1-08002be10318}");
    let flags = CM_GETIDLIST_FILTER_CLASS | CM_GETIDLIST_FILTER_PRESENT;
    let mut ids = Vec::new();
    let mut count = 0;
    unsafe {
        for pass in 0..4 {
            cm(CM_Get_Device_ID_List_SizeW(&mut count, class, flags))?;
            ensure!(
                count > 0 && count <= 1 << 20,
                "Windows 音频设备列表大小无效。"
            );
            ids = vec![0u16; count as usize];
            let rc = CM_Get_Device_ID_ListW(class, ids.as_mut_ptr(), count, flags);
            if rc != CR_BUFFER_SMALL || pass == 3 {
                cm(rc)?;
                break;
            }
        }
        let mut found = Adapter::Missing;
        for id in ids.split_inclusive(|&c| c == 0).take_while(|s| s.len() > 1) {
            let mut dev = 0;
            let rc = CM_Locate_DevNodeW(&mut dev, id.as_ptr(), CM_LOCATE_DEVNODE_NORMAL);
            if rc == CR_NO_SUCH_DEVNODE {
                continue;
            }
            cm(rc)?;
            let mut hardware = [0u16; 4096];
            let mut size = size_of_val(&hardware) as u32;
            let rc = CM_Get_DevNode_Registry_PropertyW(
                dev,
                CM_DRP_HARDWAREID,
                std::ptr::null_mut(),
                hardware.as_mut_ptr().cast(),
                &mut size,
                0,
            );
            if matches!(rc, CR_NO_SUCH_VALUE | CR_NO_SUCH_DEVNODE) {
                continue;
            }
            cm(rc)?;
            if !matches_id(&hardware[..size as usize / 2]) {
                continue;
            }
            ensure!(
                found == Adapter::Missing,
                "发现多组标准版 VB-CABLE，无法确定要启用的设备。"
            );
            let (mut status, mut problem) = (0, 0);
            cm(CM_Get_DevNode_Status(&mut status, &mut problem, dev, 0))?;
            found = match problem {
                _ if status & DN_HAS_PROBLEM == 0 => Adapter::Present,
                CM_PROB_DISABLED => Adapter::Disabled(dev),
                CM_PROB_NEED_RESTART => Adapter::Restart,
                _ => bail!("Windows 无法启动 VB-CABLE，设备管理器错误代码 {problem}。"),
            };
        }
        Ok(found)
    }
}

fn configure(
    audio_running: bool,
    mut detect: impl FnMut() -> Result<Adapter>,
    run: impl FnOnce() -> Result<u32>,
    enable: impl FnOnce(u32) -> CONFIGRET,
    mut endpoints: impl FnMut() -> Result<bool>,
    mut wait: impl FnMut(),
) -> Result<Deployment> {
    let initial = detect()?;
    let installed = initial == Adapter::Missing;
    let ready = if installed {
        Deployment::Installed
    } else {
        Deployment::Ready
    };
    let pending = match initial {
        Adapter::Disabled(_) => Deployment::EnabledPendingRestart,
        Adapter::Missing => Deployment::Installed,
        _ => Deployment::PendingRestart,
    };
    match initial {
        Adapter::Restart => return Ok(pending),
        Adapter::Disabled(dev) => {
            let rc = enable(dev);
            if rc == CR_NEED_RESTART {
                return Ok(pending);
            }
            cm(rc)?;
        }
        Adapter::Missing => {
            // A working older adapter must not be replaced or duplicated.
            if audio_running && endpoints()? {
                return Ok(Deployment::Ready);
            }
            match run()? {
                0 => {}
                ERROR_SUCCESS_REBOOT_REQUIRED => return Ok(pending),
                code => bail!("VB-CABLE 安装程序返回错误代码 {code}。"),
            }
        }
        Adapter::Present => {}
    }
    // PnP and Windows Audio publish the devnode and the two pins separately.
    // Only retry discovery, never run a second installer on an ambiguous result.
    for attempt in 0..=32 {
        if attempt != 0 {
            wait();
        }
        // SetupAPI can expose a devnode with a temporary problem code
        // while Windows finishes binding the driver. Recheck it in place.
        let state = match detect() {
            Ok(state) => state,
            Err(_) if attempt < 32 => continue,
            Err(error) => return Err(error),
        };
        match state {
            Adapter::Restart => return Ok(pending),
            Adapter::Present if !audio_running => return Ok(ready),
            Adapter::Present => match endpoints() {
                Ok(true) => return Ok(ready),
                Err(e) if attempt == 32 => {
                    return Err(e).context("请检查 Windows 音频服务及设备权限");
                }
                Ok(false) if attempt == 32 && installed => return Ok(pending),
                _ => {}
            },
            _ => {}
        }
    }
    bail!("Windows 尚未启用 Mixr 虚拟设备的音频输入和输出。请重启后重试。")
}

// Server may ship with Windows Audio stopped or disabled. Ask SCM to start
// an enabled service, but never change its startup type or override policy.
fn windows_audio() -> Result<bool> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let service = manager.open_service(
        "Audiosrv",
        ServiceAccess::QUERY_STATUS | ServiceAccess::QUERY_CONFIG,
    )?;
    let mut requested = false;
    for _ in 0..25 {
        match service.query_status()?.current_state {
            ServiceState::Running => return Ok(true),
            ServiceState::Stopped if !requested => {
                if service.query_config()?.start_type == ServiceStartType::Disabled {
                    return Ok(false);
                }
                let starter = manager.open_service("Audiosrv", ServiceAccess::START)?;
                match starter.start::<&str>(&[]) {
                    Ok(()) => {}
                    Err(windows_service::Error::Winapi(e)) if e.raw_os_error() == Some(1056) => {}
                    Err(e) => return Err(e.into()),
                }
                requested = true;
            }
            ServiceState::Paused | ServiceState::PausePending => return Ok(false),
            _ => {}
        }
        thread::sleep(Duration::from_millis(200));
    }
    Ok(false)
}

fn finish<G>(
    result: Result<Deployment>,
    guard: Option<&G>,
    defer: impl FnOnce(&G) -> std::io::Result<()>,
    restore: impl FnOnce(&G) -> std::io::Result<()>,
) -> Result<(AudioSetup, bool)> {
    // A failed vendor installer can also change the defaults. Always restore
    // before propagating that failure, even if saving a reboot snapshot failed.
    let pending = matches!(
        result,
        Ok(Deployment::Installed | Deployment::EnabledPendingRestart)
    );
    let save_failed = pending && guard.is_some_and(|g| defer(g).is_err());
    let restore_failed = guard.is_some_and(|g| restore(g).is_err());
    let deployment = if restore_failed {
        result.context("未能恢复 Windows 默认音频设备，请检查声音设置。")?
    } else {
        result?
    };
    Ok((
        AudioSetup {
            reboot_required: deployment != Deployment::Ready,
            audio_unavailable: guard.is_none(),
            defaults_warning: save_failed || restore_failed,
            names_pending: false,
        },
        deployment == Deployment::Installed,
    ))
}

/// The second return value records a new installation, never mere reuse.
pub(super) fn ensure_ready(bin: &Path, bytes: &[u8]) -> Result<(AudioSetup, bool)> {
    // Driver installation is independent of endpoint enumeration. Preserve
    // the server installation and tell the user if audio is unavailable.
    let audio_running = windows_audio().unwrap_or(false);
    let guard = audio_running
        .then(mixr_media::AudioInstallGuard::begin)
        .transpose()
        .context("无法保存 Windows 默认音频设备，未更改虚拟设备。")?;
    let deployment = configure(
        audio_running,
        adapter,
        || install(bin, bytes),
        |dev| unsafe { CM_Enable_DevNode(dev, 0) },
        || Ok(mixr_media::ensure_cable_endpoints()?),
        || thread::sleep(Duration::from_millis(250)),
    );
    finish(
        deployment,
        guard.as_ref(),
        mixr_media::AudioInstallGuard::defer_after_reboot,
        mixr_media::AudioInstallGuard::restore,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn bundled_driver_and_displayed_license_match_without_running_setup() -> Result<()> {
        let bytes = include_bytes!("../../../apps/xtask/drivers/Audio/VBCABLE_Driver_Pack46.zip");
        assert!(check(bytes)? > bytes.len() as u64);
        let temp = crate::test_dir()?;
        let dir = temp.path();
        let mut edited = bytes.to_vec();
        edited[0] ^= 1;
        assert!(check(&edited).is_err());
        assert!(unpack(dir, &edited).is_err());
        assert_eq!(fs::read_dir(dir)?.count(), 0);
        let guards = unpack(dir, bytes)?;
        assert_eq!(guards.len(), 31);
        let cmd = command(dir);
        assert_eq!(cmd.get_current_dir(), Some(dir));
        assert_eq!(cmd.get_program(), dir.join(SETUP));
        assert!(cmd.get_args().eq(["-i", "-h"]));
        assert!(fs::read(dir.join(SETUP))?.starts_with(b"MZ"));
        assert!(File::options().write(true).open(dir.join(SETUP)).is_err());
        let inf = fs::read_to_string(dir.join("vbMmeCable64_win10.inf"))?;
        assert!(inf.contains(&format!("HardwareId=\"{HARDWARE}\"")));
        let raw = fs::read(dir.join("readme.txt"))?;
        let text = String::from_utf8_lossy(&raw);
        let original = text
            .lines()
            .skip_while(|l| !l.starts_with("LICENSE AGREEMENT FOR END-USER"))
            .map(str::trim_end)
            .collect::<Vec<_>>()
            .join("\n");
        assert_eq!(original.trim_end(), crate::cable_license().trim_end());
        drop(guards);
        temp.close()?;
        Ok(())
    }

    #[test]
    fn exact_hardware_ids_only() {
        for (v, expected) in [
            ("VBAudioVACWDM\0\0", true),
            ("other\0vbaudiovacwdm\0\0", true),
            ("VBAudioVACWDM_A\0\0", false),
            ("USB Speakers\0\0VBAudioVACWDM\0", false),
            ("VB-Audio Virtual Cable\0", false),
        ] {
            assert_eq!(matches_id(&v.encode_utf16().collect::<Vec<_>>()), expected);
        }
    }

    #[test]
    fn reuses_active_adapters_and_enables_disabled_ones_without_reinstalling() -> Result<()> {
        for adapter in [Adapter::Present, Adapter::Missing] {
            assert_eq!(
                configure(
                    true,
                    || Ok(adapter),
                    || panic!("already installed"),
                    |_| panic!(),
                    || Ok(true),
                    || panic!(),
                )?,
                Deployment::Ready
            );
        }
        let mut states = [
            Adapter::Disabled(17),
            Adapter::Disabled(17),
            Adapter::Present,
        ]
        .into_iter();
        let mut enabled = None;
        assert_eq!(
            configure(
                true,
                || Ok(states.next().unwrap()),
                || panic!("already installed"),
                |dev| {
                    enabled = Some(dev);
                    CR_SUCCESS
                },
                || Ok(true),
                || {},
            )?,
            Deployment::Ready
        );
        assert_eq!(enabled, Some(17));
        assert!(
            configure(
                true,
                || Ok(Adapter::Disabled(17)),
                || panic!(),
                |_| CR_ACCESS_DENIED,
                || panic!(),
                || panic!(),
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn first_install_waits_for_enumeration_and_reports_reboot() -> Result<()> {
        let mut states = [
            Ok(Adapter::Missing),
            Ok(Adapter::Missing),
            Err(anyhow::anyhow!("driver binding pending")),
            Ok(Adapter::Present),
            Ok(Adapter::Present),
        ]
        .into_iter();
        let mut endpoints = [false, false, true].into_iter();
        assert_eq!(
            configure(
                true,
                || states.next().unwrap(),
                || Ok(0),
                |_| panic!(),
                || Ok(endpoints.next().unwrap()),
                || {},
            )?,
            Deployment::Installed
        );
        assert_eq!(endpoints.len(), 0);
        assert_eq!(
            configure(
                true,
                || Ok(Adapter::Missing),
                || Ok(ERROR_SUCCESS_REBOOT_REQUIRED),
                |_| panic!(),
                || Ok(false),
                || panic!(),
            )?,
            Deployment::Installed
        );
        assert_eq!(
            configure(
                true,
                || Ok(Adapter::Restart),
                || panic!(),
                |_| panic!(),
                || panic!(),
                || panic!(),
            )?,
            Deployment::PendingRestart
        );
        assert_eq!(
            configure(
                true,
                || Ok(Adapter::Disabled(12)),
                || panic!(),
                |_| CR_NEED_RESTART,
                || panic!(),
                || panic!(),
            )?,
            Deployment::EnabledPendingRestart
        );
        Ok(())
    }

    #[test]
    fn disabled_windows_audio_does_not_block_driver_installation() -> Result<()> {
        let mut states = [Adapter::Missing, Adapter::Present].into_iter();
        assert_eq!(
            configure(
                false,
                || Ok(states.next().unwrap()),
                || Ok(0),
                |_| panic!(),
                || panic!("Windows Audio unavailable"),
                || panic!(),
            )?,
            Deployment::Installed
        );
        assert_eq!(
            configure(
                false,
                || Ok(Adapter::Present),
                || panic!("do not reinstall"),
                |_| panic!(),
                || panic!("Windows Audio unavailable"),
                || panic!(),
            )?,
            Deployment::Ready
        );
        let (mut status, managed) =
            finish::<()>(Ok(Deployment::Installed), None, |_| panic!(), |_| panic!())?;
        assert!(managed && status.reboot_required && status.audio_unavailable);
        status.localize(managed, || panic!("Windows Audio is unavailable"));
        assert!(status.names_pending && !status.defaults_warning);
        Ok(())
    }

    #[test]
    fn only_a_new_installation_claims_names_and_only_a_new_change_defers_restore() -> Result<()> {
        for (deployment, new_install, snapshot) in [
            (Deployment::Ready, false, false),
            (Deployment::PendingRestart, false, false),
            (Deployment::EnabledPendingRestart, false, true),
            (Deployment::Installed, true, true),
        ] {
            let actions = std::cell::RefCell::new(Vec::new());
            let (mut status, installed) = finish(
                Ok(deployment),
                Some(&actions),
                |a| {
                    a.borrow_mut().push("defer");
                    Ok(())
                },
                |a| {
                    a.borrow_mut().push("restore");
                    Ok(())
                },
            )?;
            assert_eq!(installed, new_install);
            assert_eq!(status.reboot_required, deployment != Deployment::Ready);
            assert!(!status.defaults_warning && !status.audio_unavailable);
            assert_eq!(
                actions.into_inner(),
                if snapshot {
                    vec!["defer", "restore"]
                } else {
                    vec!["restore"]
                }
            );
            if !installed {
                status.localize(false, || panic!("not a MIXR installation"));
                assert!(!status.names_pending);
            } else {
                status.localize(true, || Ok(false));
                assert!(status.names_pending);
                status.localize(true, || Err(std::io::ErrorKind::PermissionDenied.into()));
                assert!(status.names_pending);
                status.localize(true, || Ok(true));
                assert!(!status.names_pending);
            }
        }
        Ok(())
    }

    #[test]
    fn a_failed_install_or_deferred_snapshot_still_restores_immediately() -> Result<()> {
        let restored = std::cell::Cell::new(false);
        let failure = finish(
            Err(anyhow::anyhow!("install failed")),
            Some(&restored),
            |_| panic!(),
            |seen| {
                seen.set(true);
                Ok(())
            },
        )
        .unwrap_err();
        assert_eq!(failure.to_string(), "install failed");
        assert!(restored.replace(false));
        let (status, _) = finish(
            Ok(Deployment::Installed),
            Some(&restored),
            |_| Err(std::io::ErrorKind::PermissionDenied.into()),
            |seen| {
                seen.set(true);
                Ok(())
            },
        )?;
        assert!(status.defaults_warning && restored.get());
        let (status, _) = finish(
            Ok(Deployment::Ready),
            Some(&()),
            |_| panic!(),
            |_| Err(std::io::ErrorKind::NotFound.into()),
        )?;
        assert!(status.defaults_warning && !status.reboot_required);
        Ok(())
    }

    #[test]
    fn vendor_wait_is_bounded_for_a_stalled_test_child() -> Result<()> {
        const CHILD: &str = "MIXR_STALLED_AUDIO_TEST";
        if std::env::var_os(CHILD).is_some() {
            thread::sleep(Duration::from_secs(5));
            return Ok(());
        }
        let mut cmd = Command::new(std::env::current_exe()?);
        cmd.args([
            "--exact",
            "cable::tests::vendor_wait_is_bounded_for_a_stalled_test_child",
        ])
        .env(CHILD, "1");
        let failure = run_setup(cmd, Duration::from_millis(100)).unwrap_err();
        assert!(failure.to_string().contains("安装超时"));
        Ok(())
    }

    #[test]
    fn failed_installs_and_unverifiable_devices_do_not_report_success() {
        for exit in [0, 1, 5, 1603] {
            assert!(
                configure(
                    true,
                    || Ok(Adapter::Missing),
                    || Ok(exit),
                    |_| panic!(),
                    || Ok(false),
                    || {},
                )
                .is_err()
            );
        }
        assert!(
            configure(
                true,
                || Ok(Adapter::Missing),
                || panic!(),
                |_| panic!(),
                || bail!("ambiguous devices"),
                || panic!(),
            )
            .is_err()
        );
        assert!(
            configure(
                true,
                || Ok(Adapter::Present),
                || panic!(),
                |_| panic!(),
                || Ok(false),
                || {},
            )
            .is_err()
        );
    }
}
