use crate::network_image::NetworkImage;
use anyhow::{Context, Result, bail, ensure};
use mixr_display::require_protected;
use std::{
    fs,
    os::windows::{ffi::OsStrExt, fs::MetadataExt, process::CommandExt},
    path::{Path, PathBuf},
    process::Command,
    ptr, thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{System::Com::*, UI::Shell::*},
    core::{GUID, Interface, PCWSTR},
};
use windows_service::{service::*, service_manager::*};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    Storage::FileSystem::*,
    System::{SystemInformation::*, Threading::*},
};
use winreg::{RegKey, enums::*};
const SERVICE: &str = "MIXRNetwork";
const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\MIXR-Rust";

fn utf16(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}
fn folder(id: &GUID) -> Result<PathBuf> {
    unsafe {
        let raw = SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)?;
        let name = raw.to_string();
        CoTaskMemFree(Some(raw.0.cast()));
        Ok(PathBuf::from(name?))
    }
}
pub fn default_app() -> Result<PathBuf> {
    Ok(folder(&FOLDERID_ProgramFiles)?.join("MIXR"))
}
pub fn install_location() -> Result<Option<PathBuf>> {
    match RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(KEY) {
        Ok(key) => Ok(Some(PathBuf::from(
            key.get_value::<String, _>("InstallLocation")?,
        ))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
pub fn bin() -> Result<PathBuf> {
    Ok(folder(&FOLDERID_ProgramFiles)?.join("MIXR Network"))
}
pub fn state() -> Result<PathBuf> {
    let fixed = folder(&FOLDERID_ProgramData)?.join("MIXR-System");
    ensure!(
        fixed == mixr_runtime::vault::system()?,
        "系统数据目录不匹配"
    );
    Ok(fixed)
}
pub fn link() -> Result<PathBuf> {
    Ok(folder(&FOLDERID_Desktop)?.join("MIXR.lnk"))
}
pub struct Guard(HANDLE);
impl Drop for Guard {
    fn drop(&mut self) {
        unsafe {
            CloseHandle(self.0);
        }
    }
}
pub fn lock() -> Result<Guard> {
    let mut admin = [0u64; 16];
    let mut len = size_of_val(&admin) as u32;
    let mut member = 0;
    unsafe {
        ensure!(
            CreateWellKnownSid(
                WinBuiltinAdministratorsSid,
                ptr::null_mut(),
                admin.as_mut_ptr().cast(),
                &mut len
            ) != 0
                && CheckTokenMembership(ptr::null_mut(), admin.as_mut_ptr().cast(), &mut member)
                    != 0
                && member != 0,
            "此操作需要管理员权限。"
        );
    }
    reserve(r"Global\MIXR.Rust.Setup")?.context("已有安装或卸载正在进行。")
}
pub(super) fn reserve(name: &str) -> Result<Option<Guard>> {
    let name = utf16(Path::new(name));
    let h = unsafe { CreateMutexW(ptr::null(), 0, name.as_ptr()) };
    let e = unsafe { GetLastError() };
    if h.is_null() {
        return Err(std::io::Error::from_raw_os_error(e as i32).into());
    }
    let guard = Guard(h);
    Ok((e != ERROR_ALREADY_EXISTS).then_some(guard))
}
struct Descriptor(PSECURITY_DESCRIPTOR);
impl Drop for Descriptor {
    fn drop(&mut self) {
        unsafe {
            LocalFree(self.0);
        }
    }
}
fn descriptor(user: Option<&str>) -> Result<Descriptor> {
    let mut s = String::from("O:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)");
    if let Some(sid) = user {
        s.push_str(&format!("(A;OICI;0x1200a9;;;{sid})"));
    }
    let text = utf16(Path::new(&s));
    let mut ptr = ptr::null_mut();
    ensure!(
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut ptr,
                ptr::null_mut(),
            )
        } != 0,
        "无法创建目录权限"
    );
    Ok(Descriptor(ptr))
}
pub fn mkdir(path: &Path, user: Option<&str>) -> Result<()> {
    if !path.try_exists()? {
        create_directory(path, user)?;
    }
    ensure!(path.is_dir(), "目标路径已被占用");
    require_protected(path)
}
pub fn create_directory(path: &Path, user: Option<&str>) -> Result<()> {
    let desc = descriptor(user)?;
    let attrs = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: desc.0,
        bInheritHandle: 0,
    };
    if unsafe { CreateDirectoryW(utf16(path).as_ptr(), &attrs) } == 0 {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}
pub fn lock_file(path: &Path, user: Option<&str>) -> Result<()> {
    let desc = descriptor(user)?;
    if unsafe {
        SetFileSecurityW(
            utf16(path).as_ptr(),
            OWNER_SECURITY_INFORMATION
                | DACL_SECURITY_INFORMATION
                | PROTECTED_DACL_SECURITY_INFORMATION,
            desc.0,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    require_protected(path)
}
pub fn plain(path: &Path) -> Result<()> {
    if let Ok(m) = fs::symlink_metadata(path) {
        ensure!(
            m.file_attributes() & 0x400 == 0,
            "路径不能包含链接 {}",
            path.display()
        );
    }
    Ok(())
}
pub fn system_path(is_windows: bool) -> Result<PathBuf> {
    let mut buf = vec![0; 32768];
    let n = unsafe {
        if is_windows {
            GetWindowsDirectoryW(buf.as_mut_ptr(), buf.len() as u32)
        } else {
            GetSystemDirectoryW(buf.as_mut_ptr(), buf.len() as u32)
        }
    } as usize;
    ensure!(n > 0 && n < buf.len());
    Ok(PathBuf::from(String::from_utf16(&buf[..n])?))
}
pub fn launch() -> Result<()> {
    let directory = super::location::Destination::installed()?;
    let path = directory.path.join("MIXR.exe");
    require_protected(&path)?;
    // Let the existing desktop shell open the application. Never spawn MIXR
    // directly with this wizard's elevated token.
    Command::new(system_path(true)?.join("explorer.exe"))
        .arg(path)
        .spawn()?;
    Ok(())
}
pub fn shortcut(dest: &Path, app: &Path) -> Result<()> {
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let result = (|| -> Result<()> {
            let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            shell.SetPath(PCWSTR(utf16(&app.join("MIXR.exe")).as_ptr()))?;
            shell.SetWorkingDirectory(PCWSTR(utf16(app).as_ptr()))?;
            let file: IPersistFile = shell.cast()?;
            file.Save(PCWSTR(utf16(dest).as_ptr()), true)?;
            Ok(())
        })();
        CoUninitialize();
        result
    }
}
pub fn version() -> Result<Option<String>> {
    match RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey(KEY) {
        Ok(key) => Ok(Some(key.get_value("DisplayVersion")?)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
pub fn record(dir: &Path, version: Option<&str>) -> Result<()> {
    let root = RegKey::predef(HKEY_LOCAL_MACHINE);
    if let Some(v) = version {
        let (k, _) = root.create_subkey(KEY)?;
        k.set_value("DisplayName", &"MIXR")?;
        k.set_value("InstallLocation", &dir.as_os_str())?;
        k.set_value("DisplayIcon", &dir.join("MIXR.exe").as_os_str())?;
        k.set_value(
            "UninstallString",
            &format!("\"{}\" --uninstall", dir.join("MIXR-Setup.exe").display()),
        )?;
        k.set_value("DisplayVersion", &v)?;
    } else if let Err(e) = root.delete_subkey(KEY)
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e.into());
    }
    Ok(())
}
fn manager() -> Result<ServiceManager> {
    Ok(ServiceManager::local_computer(
        None::<&str>,
        ServiceManagerAccess::CONNECT | ServiceManagerAccess::CREATE_SERVICE,
    )?)
}
const ACCESS: ServiceAccess = ServiceAccess::QUERY_CONFIG
    .union(ServiceAccess::QUERY_STATUS)
    .union(ServiceAccess::STOP)
    .union(ServiceAccess::START)
    .union(ServiceAccess::DELETE);
/// Inspect the existing registration on the same SCM handle we will operate on.
pub fn network(record: Option<&serde_json::Value>) -> Result<(Option<Service>, NetworkImage)> {
    let s = match manager()?.open_service(SERVICE, ACCESS) {
        Ok(s) => s,
        Err(windows_service::Error::Winapi(e)) if e.raw_os_error() == Some(1060) => {
            return Ok((None, NetworkImage::resolve(None, record)?));
        }
        Err(e) => return Err(e.into()),
    };
    let observed = NetworkImage::identify(&bin()?, &s.query_config()?)?;
    Ok((Some(s), NetworkImage::resolve(Some(observed), record)?))
}
fn verify_service(s: &Service, image: NetworkImage) -> Result<()> {
    ensure!(
        NetworkImage::identify(&bin()?, &s.query_config()?)? == image,
        "安装过程中 MIXRNetwork 的程序路径已改变，已停止操作。"
    );
    Ok(())
}
pub fn create(image: NetworkImage) -> Result<Service> {
    Ok(manager()?.create_service(
        &ServiceInfo {
            name: SERVICE.into(),
            display_name: "MIXR Network".into(),
            service_type: ServiceType::OWN_PROCESS,
            start_type: ServiceStartType::AutoStart,
            error_control: ServiceErrorControl::Normal,
            executable_path: image.path(&bin()?),
            launch_arguments: vec!["service".into()],
            dependencies: vec![],
            account_name: None,
            account_password: None,
        },
        ACCESS,
    )?)
}
fn wait(s: &Service, expected: ServiceState) -> Result<()> {
    let until = Instant::now() + Duration::from_secs(25);
    while Instant::now() < until {
        let state = s.query_status()?.current_state;
        if state == expected {
            return Ok(());
        }
        if expected == ServiceState::Running && state == ServiceState::Stopped {
            bail!("网络服务启动失败")
        }
        thread::sleep(Duration::from_millis(200))
    }
    bail!("等待网络服务超时")
}
pub fn stop(s: &Service, image: NetworkImage) -> Result<bool> {
    verify_service(s, image)?;
    let mut state = s.query_status()?.current_state;
    let was_running = !matches!(state, ServiceState::Stopped | ServiceState::StopPending);
    let until = Instant::now() + Duration::from_secs(25);
    let mut requested = false;
    while state != ServiceState::Stopped {
        if !requested
            && !matches!(
                state,
                ServiceState::StartPending | ServiceState::StopPending
            )
        {
            verify_service(s, image)?;
            match s.stop() {
                Ok(_) => requested = true,
                Err(windows_service::Error::Winapi(e))
                    if matches!(e.raw_os_error(), Some(1061 | 1062)) => {}
                Err(e) => return Err(e.into()),
            }
        }
        ensure!(Instant::now() < until, "等待网络服务停止超时");
        thread::sleep(Duration::from_millis(150));
        state = s.query_status()?.current_state;
    }
    Ok(was_running)
}
pub fn start(s: &Service, image: NetworkImage) -> Result<()> {
    verify_service(s, image)?;
    match s.query_status()?.current_state {
        ServiceState::Running => return Ok(()),
        ServiceState::StartPending => return wait(s, ServiceState::Running),
        ServiceState::StopPending => wait(s, ServiceState::Stopped)?,
        _ => {}
    }
    verify_service(s, image)?;
    match s.start::<&str>(&[]) {
        Ok(()) => {}
        Err(windows_service::Error::Winapi(e)) if e.raw_os_error() == Some(1056) => {}
        Err(e) => return Err(e.into()),
    }
    wait(s, ServiceState::Running)
}
fn netsh(args: &[&str], strict: bool) -> Result<()> {
    let mut c = Command::new(system_path(false)?.join("netsh.exe"));
    let out = c
        .creation_flags(0x08000000)
        .args(["advfirewall", "firewall"])
        .args(args)
        .output()?;
    ensure!(!strict || out.status.success(), "配置专用防火墙规则失败");
    Ok(())
}
pub fn firewall(app: &Path, ip: Option<&str>, image: NetworkImage) -> Result<()> {
    let network = format!("program={}", image.path(&bin()?).display());
    let control = format!("program={}", app.join("MIXR.exe").display());
    for (name, exe) in [
        ("MIXR startup Network", &network),
        ("MIXR startup Control", &control),
    ] {
        netsh(
            &["delete", "rule", &format!("name={name}"), exe, "dir=in"],
            false,
        )?;
    }
    if let Some(ip) = ip {
        ensure!(mixr_core::valid_address(ip), "分配的私网地址无效");
        let prefix = ip.rsplit_once('.').context("私网地址")?.0;
        netsh(
            &[
                "add",
                "rule",
                "name=MIXR startup Network",
                &network,
                "dir=in",
                "action=allow",
                "enable=yes",
            ],
            true,
        )?;
        netsh(
            &[
                "add",
                "rule",
                "name=MIXR startup Control",
                &control,
                "dir=in",
                "action=allow",
                "enable=yes",
                "protocol=TCP",
                "localport=21119",
                &format!("localip={prefix}.0/24"),
                &format!("remoteip={prefix}.0/24"),
            ],
            true,
        )?;
    }
    Ok(())
}
pub fn remove_on_reboot(path: &Path) -> Result<()> {
    if unsafe {
        MoveFileExW(
            utf16(path).as_ptr(),
            ptr::null(),
            MOVEFILE_DELAY_UNTIL_REBOOT,
        )
    } == 0
    {
        return Err(std::io::Error::last_os_error().into());
    }
    Ok(())
}

const STARTUP: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
pub fn startup_value() -> Result<Option<String>> {
    match RegKey::predef(HKEY_CURRENT_USER)
        .open_subkey(STARTUP)
        .and_then(|k| k.get_value("MIXR"))
    {
        Ok(value) => Ok(Some(value)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
pub fn startup(value: Option<&str>) -> Result<()> {
    let (k, _) = RegKey::predef(HKEY_CURRENT_USER).create_subkey(STARTUP)?;
    if let Some(v) = value {
        k.set_value("MIXR", &v)?;
    } else if let Err(e) = k.delete_value("MIXR")
        && e.kind() != std::io::ErrorKind::NotFound
    {
        return Err(e.into());
    }
    Ok(())
}
pub fn tray(dir: &Path) -> String {
    format!("\"{}\" --tray", dir.join("MIXR.exe").display())
}
pub fn shortcut_for(link: &Path, app: &Path) -> Result<bool> {
    ensure!(link.metadata()?.len() <= 1024 * 1024, "快捷方式过大");
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok()?;
        let result = (|| -> Result<bool> {
            let shell: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            let file: IPersistFile = shell.cast()?;
            file.Load(PCWSTR(utf16(link).as_ptr()), STGM_READ)?;
            let mut buf = vec![0; 32768];
            shell.GetPath(&mut buf, ptr::null_mut(), SLGP_RAWPATH.0 as u32)?;
            let path = String::from_utf16(buf.split(|n| *n == 0).next().unwrap_or_default())?;
            Ok(path.eq_ignore_ascii_case(&app.join("MIXR.exe").to_string_lossy()))
        })();
        CoUninitialize();
        result
    }
}
