//! Privileged installation only. The service never invokes this path.
use super::{Registration, consent, device, text, wide};
use anyhow::{Context, Result, bail, ensure};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    ptr::null_mut,
};
use windows_service::{service::*, service_manager::*};
use windows_sys::Win32::{
    Foundation::{
        ERROR_ACCESS_DENIED, ERROR_LOCK_VIOLATION, ERROR_SHARING_VIOLATION, ERROR_USER_MAPPED_FILE,
    },
    Security::{Authorization::*, *},
    System::{Com::CoTaskMemFree, Services::SetServiceObjectSecurity},
    UI::Shell::*,
};

pub(super) const NAME: &str = "MIXRDisplayLease";
const BROKER: &str = "MIXR.DisplayLease.exe";

pub(super) fn folder(id: &windows_sys::core::GUID) -> Result<PathBuf> {
    let mut ptr = null_mut();
    unsafe {
        ensure!(SHGetKnownFolderPath(id, 0, null_mut(), &mut ptr) >= 0 && !ptr.is_null());
        let value = (0..32768)
            .find(|&n| *ptr.add(n) == 0)
            .map(|n| text(std::slice::from_raw_parts(ptr, n)));
        CoTaskMemFree(ptr.cast());
        Ok(PathBuf::from(value.context("系统目录无效")?))
    }
}
pub(super) fn image() -> Result<PathBuf> {
    Ok(folder(&FOLDERID_ProgramFiles)?
        .join("MIXR Network")
        .join(BROKER))
}
pub(super) fn descriptor(sddl: &str) -> Result<consent::Local> {
    let mut d = null_mut();
    ensure!(
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide(sddl).as_ptr(),
                SDDL_REVISION_1,
                &mut d,
                null_mut(),
            )
        } != 0,
        "无法创建权限描述符"
    );
    Ok(consent::Local(d))
}

fn lookup(manager: &ServiceManager, access: ServiceAccess) -> Result<Option<Service>> {
    let service = match manager.open_service(NAME, access) {
        Ok(s) => s,
        Err(windows_service::Error::Winapi(e)) if e.raw_os_error() == Some(1060) => {
            return Ok(None);
        }
        Err(e) => return Err(e.into()),
    };
    let cfg = service.query_config()?;
    let expected = format!("\"{}\"", image()?.display());
    ensure!(
        cfg.service_type == ServiceType::OWN_PROCESS
            && cfg.start_type == ServiceStartType::OnDemand
            && cfg
                .executable_path
                .to_string_lossy()
                .eq_ignore_ascii_case(&expected)
            && cfg
                .account_name
                .as_ref()
                .is_some_and(|s| s.to_string_lossy().eq_ignore_ascii_case("LocalSystem")),
        "同名显示服务不是当前 MIXR 安装"
    );
    Ok(Some(service))
}

// The on-demand broker can remain idle for 25 seconds after the desktop
// releases a lease. Let the device detach, then stop the verified idle service
// instead of treating that idle interval as an active lease.
fn stop_idle(service: &Service, image: &Path) -> Result<()> {
    use std::{
        os::windows::fs::OpenOptionsExt,
        time::{Duration, Instant},
    };
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut requested = false;
    loop {
        match service.query_status()?.current_state {
            ServiceState::Stopped => {
                // SCM can report Stopped just before Windows releases the
                // executable mapping. Check without writing to the image.
                match fs::File::options()
                    .read(true)
                    .write(true)
                    .share_mode(0)
                    .open(image)
                {
                    Ok(_) => return Ok(()),
                    Err(e)
                        if matches!(
                            e.raw_os_error().map(|code| code as u32),
                            Some(
                                ERROR_ACCESS_DENIED
                                    | ERROR_SHARING_VIOLATION
                                    | ERROR_LOCK_VIOLATION
                                    | ERROR_USER_MAPPED_FILE
                            )
                        ) => {}
                    Err(e) => return Err(e.into()),
                }
            }
            ServiceState::StopPending | ServiceState::StartPending => {}
            _ if !requested && super::service::free()? => match service.stop() {
                Ok(_) => requested = true,
                Err(windows_service::Error::Winapi(e))
                    if matches!(e.raw_os_error(), Some(1061 | 1062)) => {}
                Err(e) => return Err(e.into()),
            },
            _ => {}
        }
        if Instant::now() >= deadline {
            bail!("等待 MIXR 显示服务释放设备超时。");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
pub(super) fn broker_idle() -> Result<bool> {
    let scm = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let Some(s) = lookup(
        &scm,
        ServiceAccess::QUERY_CONFIG | ServiceAccess::QUERY_STATUS,
    )?
    else {
        return Ok(true);
    };
    Ok(s.query_status()?.current_state == ServiceState::Stopped)
}
pub(super) fn client() -> Result<Service> {
    let scm = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    lookup(
        &scm,
        ServiceAccess::QUERY_CONFIG | ServiceAccess::QUERY_STATUS | ServiceAccess::START,
    )?
    .context("尚未安装按需显示服务")
}

fn write_protected(path: &Path, bytes: &[u8], sid: Option<&str>) -> Result<()> {
    let parent = path.parent().context("安装路径无效")?;
    consent::protected(parent)?;
    if path.try_exists()? {
        consent::protected(path)?;
    }
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    let mut acl = "O:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)".to_owned();
    if let Some(owner) = sid {
        acl.push_str(&format!("(A;;0x1200a9;;;{owner})"));
    }
    let acl = descriptor(&acl)?;
    let name = wide(file.path().to_str().context("无效文件名")?);
    ensure!(
        unsafe {
            SetFileSecurityW(
                name.as_ptr(),
                OWNER_SECURITY_INFORMATION
                    | DACL_SECURITY_INFORMATION
                    | PROTECTED_DACL_SECURITY_INFORMATION,
                acl.0,
            )
        } != 0,
        "无法保护服务文件"
    );
    consent::protected(file.path())?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    Ok(())
}

fn physical_key(state: &super::Layout, selected: &str) -> Option<String> {
    if state.paths.len() != state.outputs.len() || state.paths.is_empty() {
        return None;
    }
    let candidate = if selected.is_empty() {
        if state.paths.len() != 1 {
            return None;
        }
        state.outputs.iter().find(|o| o.primary() && !o.indirect)?
    } else {
        if selected.len() != 64 || !selected.bytes().all(|v| v.is_ascii_hexdigit()) {
            return None;
        }
        let mut matches = state.outputs.iter().filter(|o| o.id == selected);
        let chosen = matches.next()?;
        if matches.next().is_some() {
            return None;
        }
        chosen
    };
    if candidate.path.trim().is_empty()
        || candidate.id == super::demand_key()
        || candidate.id != super::digest(candidate.path.to_uppercase())
    {
        return None;
    }
    Some(candidate.id.clone())
}
fn capture_selection() -> Option<String> {
    let selected = super::preference("super-output.v3").ok()?;
    physical_key(&super::Layout::read().ok()?, &selected)
}

pub fn install(driver_dir: &Path, broker: &Path, broker_sha256: &str) -> Result<()> {
    let mut r = Registration::read()?;
    // Registration::read verifies the protected machine record. The broker
    // source follows that desktop path, but the service image stays fixed.
    let app = PathBuf::from(&r.application);
    ensure!(
        super::dpi::local()
            && !r.display_revoked
            && r.owner == super::user_sid()?
            && app.is_absolute()
            && broker == app.join("modules/Display").join(BROKER)
            && driver_dir == app.join("modules/Display/Driver"),
        "显示服务与本机登记不符"
    );
    for p in [
        &app,
        &app.join("modules"),
        &app.join("modules/Display"),
        &r.app(),
    ] {
        consent::protected(p)?;
    }
    let destination = image()?;
    consent::protected(destination.parent().context("服务目录不存在")?)?;
    consent::protected(broker)?;
    ensure!(consent::plain(broker)?.len() <= 64 * 1024 * 1024);
    let bytes = fs::read(broker)?;
    ensure!(
        super::digest(&bytes).eq_ignore_ascii_case(broker_sha256),
        "显示服务文件摘要不匹配"
    );
    let manager = ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )?;
    let mut installed = lookup(&manager, ServiceAccess::ALL_ACCESS)?;
    let fresh = installed.is_none();
    let backup = if let Some(s) = installed.as_ref() {
        consent::protected(&destination)?;
        ensure!(consent::plain(&destination)?.len() <= 64 * 1024 * 1024);
        stop_idle(s, &destination)?;
        Some(fs::read(&destination)?)
    } else {
        ensure!(!destination.try_exists()?, "服务目标文件已存在，拒绝覆盖");
        None
    };
    let physical = capture_selection();
    device::stage(driver_dir)?;
    let hash = consent::hash(&r.app())?;
    let scope = r.scope(&hash);
    let file = consent::record()?;
    let original = fs::read(&file)?;
    write_protected(&destination, &bytes, None)?;
    let result = (|| -> Result<()> {
        if fresh {
            let info = ServiceInfo {
                name: NAME.into(),
                display_name: "MIXR Display Lease".into(),
                service_type: ServiceType::OWN_PROCESS,
                start_type: ServiceStartType::OnDemand,
                error_control: ServiceErrorControl::Normal,
                executable_path: destination.clone(),
                launch_arguments: vec![],
                dependencies: vec![],
                account_name: None,
                account_password: None,
            };
            let service = manager.create_service(&info, ServiceAccess::ALL_ACCESS)?;
            installed = Some(service);
        }
        let s = installed.as_ref().context("创建系统服务失败")?;
        let acl = descriptor(&format!(
            "D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x15;;;{})",
            r.owner
        ))?;
        ensure!(
            unsafe { SetServiceObjectSecurity(s.raw_handle(), DACL_SECURITY_INFORMATION, acl.0) }
                != 0
        );
        ensure!(
            super::dpi::local()
                && fs::read(&file)? == original
                && consent::hash(&r.app())? == hash
                && consent::hash(&destination)?.eq_ignore_ascii_case(broker_sha256),
            "准备过程中安装内容已变化"
        );
        // Local setup grants only the exact physical output seen both before
        // and after staging. Unavailable or changed layouts keep SWD only.
        r.native_screen = physical
            .filter(|key| capture_selection().as_ref() == Some(key))
            .map(|key| Registration::native(&scope, &key));
        r.super_screen = Some(scope);
        write_protected(&file, &serde_json::to_vec(&r)?, Some(&r.owner))
    })();
    if let Err(err) = result {
        if let Some(previous) = backup {
            write_protected(&destination, &previous, None).context("无法恢复旧显示服务")?;
        } else {
            if let Some(s) = installed {
                s.delete()?;
            }
            fs::remove_file(&destination)?;
        }
        return Err(err);
    }
    Ok(())
}

/// The signed package can be used by other adapters. Remove only our service.
pub fn uninstall() -> Result<()> {
    let manager = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)?;
    let Some(service) = lookup(
        &manager,
        ServiceAccess::QUERY_CONFIG
            | ServiceAccess::QUERY_STATUS
            | ServiceAccess::STOP
            | ServiceAccess::DELETE,
    )?
    else {
        return Ok(());
    };
    let destination = image()?;
    consent::protected(destination.parent().context("服务目录无效")?)?;
    consent::protected(&destination)?;
    stop_idle(&service, &destination)?;
    service.delete()?;
    drop(service);
    fs::remove_file(destination)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn output(path: &str, indirect: bool) -> super::super::layout::Output {
        super::super::layout::Output {
            id: super::super::digest(path.to_uppercase()),
            name: "Panel".into(),
            gdi: r"\\.\DISPLAY1".into(),
            path: path.into(),
            indirect,
            w: 1920,
            h: 1080,
            rate: 60,
            position: (0, 0),
            route: Default::default(),
        }
    }
    #[test]
    fn native_consent_requires_stable_identity() {
        let mut state = super::super::Layout::default();
        assert_eq!(physical_key(&state, ""), None);
        state.paths.push(Default::default());
        state.outputs.push(output("First", false));
        let expected = state.outputs[0].id.clone();
        assert_eq!(physical_key(&state, ""), Some(expected.clone()));
        state.outputs[0].indirect = true;
        assert_eq!(physical_key(&state, ""), None);
        state.outputs[0].indirect = false;
        state.paths.push(Default::default());
        state.outputs.push(output("Second", false));
        assert_eq!(physical_key(&state, ""), None);
        assert_eq!(physical_key(&state, &expected), Some(expected.clone()));
        state.outputs[0].path = "Changed".into();
        assert_eq!(physical_key(&state, &expected), None);
        state.outputs[0] = output("First", false);
        state.outputs[1] = output("First", false);
        assert_eq!(physical_key(&state, &expected), None);
        state.paths.pop();
        assert_eq!(physical_key(&state, &expected), None);
    }
}
