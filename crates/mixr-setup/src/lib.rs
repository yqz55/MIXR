//! Windows installer back end. No installation, enrollment or service calls
//! are made by either the package builder or the local inspection path.
mod location;
mod network_image;
mod os;
mod package;
mod transaction;
use anyhow::{Context, Result, bail, ensure};
use location::Destination;
pub use location::{directory, installed_directory, validate_directory};
use mixr_core::Profile;
pub use mixr_display::{Platform, platform};
use mixr_display::{require_protected, user_sid};
pub use mixr_runtime::identity::AUTHORITY;
use mixr_runtime::{
    identity::{self, Identity},
    vault,
};
pub use os::launch;
use package::{BROKER, DRIVERS, NETWORK, Payload, TUN, digest};
use serde_json::{Value, json};
use std::{
    fs,
    io::Write,
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use transaction::{Transaction, regular};
use zeroize::Zeroizing;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const SETUP: &str = "MIXR-Setup.exe";

pub struct Info {
    pub previous: Option<String>,
    pub registered: bool,
    pub bytes: u64,
    pub expires: Option<i64>,
    pub name: String,
}
fn credentials(home: &Path, legacy: bool) -> Result<bool> {
    for name in [
        if legacy { "identity.v1" } else { "identity.v2" },
        "membership.v1",
        "network-identity.v1",
    ] {
        if !regular(&home.join(name))? {
            return Ok(false);
        }
    }
    Ok(true)
}
fn profile(home: &Path) -> Result<Profile> {
    let file = home.join("profile.v1");
    if !regular(&file)? {
        return Ok(Profile::default());
    }
    let p: Profile = vault::load(&file)?;
    p.validate()?;
    Ok(p)
}
pub fn previous() -> Result<Option<String>> {
    if let Some(v) = os::version()? {
        return Ok(Some(v));
    }
    Ok(winreg::RegKey::predef(winreg::enums::HKEY_CURRENT_USER)
        .open_subkey(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\MIXR")
        .and_then(|k| k.get_value("DisplayVersion"))
        .ok())
}
fn existing_profile(home: &Path) -> Result<Profile> {
    if regular(&home.join("profile.v1"))? {
        profile(home)
    } else {
        profile(&home.with_file_name("MIXR"))
    }
}
pub fn preferred_english() -> bool {
    vault::home()
        .and_then(|home| existing_profile(&home))
        .is_ok_and(|p| p.english)
}

pub fn display_revoked() -> bool {
    location::registration()
        .ok()
        .flatten()
        .is_some_and(|r| r["displayRevoked"] == true)
}

fn initial_display(record: Option<&Value>, env: Platform) -> bool {
    match record {
        Some(r) => r["displayRevoked"] != true && r["displayEnabled"] != false,
        None => !env.server && !env.remote && env.local_display,
    }
}

// Skipping a component is reversible. Only explicit maintenance revocation
// (including legacy records) must block a subsequent local grant.
fn display_choice(record: Option<&Value>, requested: bool) -> (bool, bool) {
    let revoked = record.is_some_and(|r| r["displayRevoked"] == true);
    (requested && !revoked, revoked)
}

/// Initial form values only. The worker rechecks ownership and display consent.
pub fn preferences() -> (String, bool, bool, bool) {
    let p = vault::home()
        .and_then(|home| existing_profile(&home))
        .unwrap_or_default();
    let (shortcut, display) = match location::registration() {
        Ok(Some(record)) => {
            let shortcut = os::link().is_ok_and(|link| {
                regular(&link).unwrap_or(false)
                    && record["application"].as_str().is_some_and(|dir| {
                        os::shortcut_for(&link, Path::new(dir))
                            .unwrap_or(record["desktopShortcut"] != false)
                    })
            });
            (shortcut, initial_display(Some(&record), platform()))
        }
        _ => (true, initial_display(None, platform())),
    };
    (p.local_name, p.block_incoming, shortcut, display)
}
pub fn busy() -> bool {
    location::registration().ok().flatten().is_some_and(|r| {
        r["application"]
            .as_str()
            .is_some_and(|app| idle(Path::new(app)).is_err())
    })
}
pub fn network_online() -> bool {
    os::state().is_ok_and(|dir| {
        let path = dir.join("status.json");
        require_protected(&dir).is_ok()
            && require_protected(&path).is_ok()
            && live_status(&path).unwrap_or(false)
    })
}
fn live_status(path: &Path) -> Result<bool> {
    let file = fs::File::open(path)?;
    let meta = file.metadata()?;
    ensure!(meta.len() <= 1024 * 1024, "组网状态异常");
    Ok(meta.modified()?.elapsed()?.as_millis() <= 12_000
        && serde_json::from_reader::<_, mixr_core::Status>(file)?.ready())
}
/// Read-only checks before the consent step. Repeated under the installation
/// lock before any service or registration can be changed.
pub fn check_services() -> Result<()> {
    let existing = location::registration()?;
    installation_service(existing.as_ref())?;
    Ok(())
}

fn installation_service(
    record: Option<&Value>,
) -> Result<(
    Option<windows_service::service::Service>,
    network_image::NetworkImage,
)> {
    let (service, image) = os::network(record)?;
    let dir = os::bin()?;
    if dir.try_exists()? {
        require_protected(&dir)?;
        if service.is_none() {
            for candidate in network_image::NetworkImage::ALL {
                ensure!(
                    !candidate.path(&dir).try_exists()?,
                    "已有服务文件缺少对应的登记记录。"
                );
            }
        } else if regular(&image.path(&dir))? {
            require_protected(&image.path(&dir))?;
        }
    }
    Ok((service, image))
}
pub fn inspect() -> Result<Info> {
    let payload = Payload::read()?;
    let home = vault::home()?;
    let legacy = home.with_file_name("MIXR");
    let registered = credentials(&home, false)? || credentials(&legacy, true)?;
    payload.validate(registered)?;
    let name = existing_profile(&home)?.local_name;
    Ok(Info {
        previous: previous()?,
        registered,
        name,
        bytes: payload.files.values().map(|v| v.len() as u64).sum(),
        expires: payload.expires,
    })
}
fn idle(app: &Path) -> Result<()> {
    let file = app.join("MIXR.exe");
    if regular(&file)? {
        let _handle = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .share_mode(0)
            .open(file)
            .context("请结束活动会话并退出 MIXR 后重试。")?;
    }
    Ok(())
}
fn ownership(path: &Path, owner: &str) -> Result<Option<Value>> {
    if !regular(path)? {
        return Ok(None);
    }
    require_protected(path)?;
    ensure!(path.metadata()?.len() <= 32768, "登记文件异常");
    let data = fs::read_to_string(path)?;
    let existing: Value = serde_json::from_str(data.trim_start_matches('\u{feff}'))?;
    ensure!(
        existing["owner"] == owner,
        "系统服务已绑定其他 Windows 用户。"
    );
    Ok(Some(existing))
}
fn version(s: &str) -> [u32; 4] {
    let mut fields = [0; 4];
    for (out, n) in fields.iter_mut().zip(s.split('.')) {
        *out = n.parse().unwrap_or_default()
    }
    fields
}
fn protected_file(
    tx: &mut Transaction,
    path: &Path,
    data: &[u8],
    user: Option<&str>,
) -> Result<()> {
    let parent = path.parent().context("安装文件位置无效")?;
    require_protected(parent)?;
    if regular(path)? {
        require_protected(path)?;
    }
    let mut tmp = tempfile::NamedTempFile::new_in(parent)?;
    os::lock_file(tmp.path(), user)?;
    tmp.write_all(data)?;
    tmp.as_file().sync_all()?;
    tx.displace(path)?;
    tmp.persist(path)?;
    require_protected(path)
}
fn protected_directory(root: &Path, path: &Path, sid: &str) -> Result<()> {
    let mut dir = root.to_owned();
    for part in path.strip_prefix(root)?.components() {
        dir.push(part);
        os::mkdir(&dir, Some(sid))?;
    }
    Ok(())
}
fn old_address(sys: &Path) -> Result<Option<String>> {
    let path = sys.join("node.json");
    if !regular(&path)? {
        return Ok(None);
    }
    require_protected(&path)?;
    let raw = fs::read_to_string(path)?;
    let old: Value = serde_json::from_str(raw.trim_start_matches('\u{feff}'))?;
    Ok(old
        .get("Address")
        .unwrap_or(&old["address"])
        .as_str()
        .and_then(|s| s.strip_suffix("/24"))
        .filter(|s| mixr_core::valid_address(s))
        .map(str::to_owned))
}
pub fn install(
    app: PathBuf,
    name: String,
    english: bool,
    block_incoming: bool,
    shortcut: bool,
    display: bool,
    progress: impl Fn(u32, String),
) -> Result<()> {
    let _guard = os::lock()?;
    progress(3, "正在核对安装文件…".into());
    let payload = Payload::read()?;
    progress(8, "正在检查安装环境…".into());
    let sid = user_sid()?;
    let home = vault::home()?;
    let mut destination = Destination::open(&app)?;
    let (app, bin, sys) = (destination.path.clone(), os::bin()?, os::state()?);
    for path in [&sys, &bin] {
        if path.try_exists()? {
            require_protected(path)?;
        }
    }
    idle(&app)?;
    if let Some(ref old) = previous()? {
        ensure!(version(old) <= version(VERSION), "不允许降级安装。")
    }
    let previous = os::version()?;
    let record = sys.join("registration.json");
    let old_record = ownership(&record, &sid)?;
    let (mut network, image) = installation_service(old_record.as_ref())?;
    let upgrading = network.is_some();
    let fresh_sys = !sys.try_exists()?;
    let fresh_bin = !bin.try_exists()?;
    let old_ip = old_address(&sys)?;
    let prior_app = old_record
        .as_ref()
        .and_then(|v| v["application"].as_str())
        .map(Path::new);
    if let Some(prior) = prior_app
        && prior != app
    {
        idle(prior)?;
    }
    let link = os::link()?;
    let has_link = regular(&link)?;
    let owned_link =
        has_link && prior_app.is_some_and(|dir| os::shortcut_for(&link, dir).unwrap_or(false));
    ensure!(
        !shortcut || !has_link || owned_link,
        "已有同名桌面快捷方式，取消创建快捷方式后可重试。"
    );
    let old_start = os::startup_value()?;
    if let Some(entry) = &old_start {
        ensure!(
            entry.eq_ignore_ascii_case(&os::tray(&app))
                || prior_app.is_some_and(|p| entry.eq_ignore_ascii_case(&os::tray(p))),
            "已有不同的 MIXR 登录启动项。"
        );
    }
    os::plain(&home)?;
    os::plain(&home.with_file_name("MIXR"))?;
    if !credentials(&home, false)? {
        identity::import_legacy()?;
    }
    let registered = credentials(&home, false)?;
    payload.validate(registered)?;
    let mut p = profile(&home)?;
    p.local_name = name.trim().to_owned();
    ensure!(
        !p.local_name.chars().any(char::is_control),
        "设备名称包含无效字符"
    );
    p.block_incoming = block_incoming;
    p.english = english;
    p.validate()?;
    if let Some(ref old) = old_record {
        ensure!(registered, "未找到已有设备证书，无法接管已安装的服务。");
        let current = Identity::read(&home.join("identity.v2"))?.fingerprint();
        ensure!(
            matches_owner(old, &current, &p),
            "设备证书与现有安装不匹配。"
        );
    }
    fs::create_dir_all(&home)?;
    let mut tx = Transaction::new();
    let (mut running, mut started, mut created, mut rules, mut catalog) =
        (false, false, false, false, false);
    let result = (|| -> Result<()> {
        // Confirm the disk and ACLs before attempting a remote enrollment.
        destination.prepare(&sid)?;
        if registered {
            tx.capture(&home.join("profile.v1"))?;
            tx.capture(&home.join("membership.v1"))?;
        }
        progress(12, "正在登记并核对设备身份…".into());
        // Keep freshly issued credentials for a retry after a lost response.
        // A local installation rollback cannot revoke an accepted cloud grant.
        p = identity::enroll(if registered { "" } else { &payload.ticket }, p.clone())?;
        let fp = Identity::read(&home.join("identity.v2"))?.fingerprint();
        let config = Zeroizing::new(serde_json::to_vec(&identity::network_config(&p)?)?);
        progress(35, "正在准备受保护的程序目录…".into());
        os::mkdir(&bin, None)?;
        os::mkdir(&sys, Some(&sid))?;
        if let Some(s) = &network {
            running = os::stop(s, image)?;
        }
        for (name, bytes) in &payload.files {
            let dest = app.join(name).components().collect::<PathBuf>();
            protected_directory(&app, dest.parent().unwrap(), &sid)?;
            protected_file(&mut tx, &dest, bytes, Some(&sid))?;
        }
        protected_file(&mut tx, &app.join(SETUP), &payload.maintenance, Some(&sid))?;
        protected_file(&mut tx, &image.path(&bin), &payload.files[NETWORK], None)?;
        protected_file(&mut tx, &bin.join("wintun.dll"), &payload.files[TUN], None)?;
        protected_file(&mut tx, &sys.join("node.json"), &config, None)?;
        let (display, revoked) = display_choice(old_record.as_ref(), display);
        let data = json!({"owner":sid,"application":app,"fingerprint":fp,
            "displayRevoked":revoked, "displayEnabled":display,
            "rustVersion":VERSION, "networkImage":image.name(),"desktopShortcut":shortcut,"payload":payload.files.keys().collect::<Vec<_>>()});
        protected_file(&mut tx, &record, &serde_json::to_vec(&data)?, Some(&sid))?;
        progress(60, "正在设置网络服务和私网范围…".into());
        rules = true;
        if let Some(prior) = prior_app
            && prior != app
        {
            os::firewall(prior, None, image)?;
        }
        os::firewall(&app, Some(&p.local_address), image)?;
        if !upgrading {
            network = Some(os::create(image)?);
            created = true;
        }
        started = true;
        os::start(network.as_ref().unwrap(), image)?;
        let status = sys.join("status.json");
        require_protected(&status)?;
        let live: Value = serde_json::from_slice(&fs::read(status)?)?;
        ensure!(
            matches!(
                live["state"].as_str(),
                Some("starting" | "online" | "ready")
            ),
            "网络服务未能启动。"
        );
        progress(77, "正在登记程序和快捷方式…".into());
        if shortcut || owned_link {
            if regular(&link)? {
                ensure!(
                    prior_app.is_some_and(|dir| os::shortcut_for(&link, dir).unwrap_or(false)),
                    "桌面快捷方式已被其他程序更改。"
                );
            }
            tx.displace(&link)?;
            if shortcut {
                os::shortcut(&link, &app)?;
            }
        }
        catalog = true;
        os::record(&app, Some(VERSION))?;
        os::startup(Some(&os::tray(&app)))?;
        progress(90, "正在处理按需显示许可…".into());
        // The display installer owns its own rollback. It is the final operation.
        if display {
            mixr_display::install(
                &app.join(DRIVERS).components().collect::<PathBuf>(),
                &app.join(BROKER).components().collect::<PathBuf>(),
                &digest(&payload.files[BROKER]),
            )?;
        } else if bin.join("MIXR.DisplayLease.exe").try_exists()? {
            mixr_display::uninstall()?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        progress(95, "安装未完成，正在恢复原有文件和服务…".into());
        let mut warnings = Vec::new();
        let mut recover = |task: Result<()>| {
            if let Err(e) = task {
                warnings.push(format!("{e:#}"));
            }
        };
        if let Some(s) = &network {
            if started {
                recover(os::stop(s, image).map(|_| ()));
            }
            if created {
                recover(s.delete().map_err(Into::into));
            }
        }
        recover(tx.rollback());
        if catalog {
            recover(os::record(&app, previous.as_deref()));
            recover(os::startup(old_start.as_deref()));
        }
        if rules {
            recover(os::firewall(&app, None, image));
            if old_ip.is_some() {
                recover(os::firewall(
                    prior_app.unwrap_or(&app),
                    old_ip.as_deref(),
                    image,
                ));
            }
        }
        if running && let Some(s) = &network {
            recover(os::start(s, image));
        }
        destination.rollback();
        if fresh_sys {
            let _ = fs::remove_dir(&sys);
        }
        if fresh_bin {
            let _ = fs::remove_dir(&bin);
        }
        if warnings.is_empty() {
            return Err(error);
        }
        bail!("{error:#}。恢复时遇到问题 {}", warnings.join("，"));
    }
    progress(100, "安装完成。".into());
    Ok(())
}

pub fn uninstall() -> Result<()> {
    let _guard = os::lock()?;
    let destination = Destination::installed()?;
    let (app, sys, bin) = (destination.path.clone(), os::state()?, os::bin()?);
    for dir in [&app, &sys, &bin] {
        require_protected(dir)?;
    }
    let record = sys.join("registration.json");
    let existing = ownership(&record, &user_sid()?)?.context("找不到本机安装记录")?;
    ensure!(
        existing["application"] == app.to_string_lossy().as_ref()
            && existing["rustVersion"].is_string(),
        "此卸载程序与当前安装不匹配。"
    );
    idle(&app)?;
    let (service, image) = os::network(Some(&existing))?;
    if bin.join("MIXR.DisplayLease.exe").try_exists()? {
        mixr_display::uninstall()?;
    }
    if let Some(s) = service {
        os::stop(&s, image)?;
        s.delete()?;
    }
    os::firewall(&app, None, image)?;
    if existing["desktopShortcut"] == true {
        let link = os::link()?;
        if regular(&link)? && os::shortcut_for(&link, &app).unwrap_or(false) {
            fs::remove_file(link)?;
        }
    }
    let mut files = vec![
        sys.join("status.json"),
        sys.join("node.json"),
        image.path(&bin),
        bin.join("wintun.dll"),
    ];
    for name in package::FILES {
        files.push(app.join(name));
    }
    for file in files {
        if regular(&file)? {
            let mut parent = file.parent();
            while let Some(p) = parent {
                require_protected(p)?;
                if p == app || p == bin || p == sys {
                    break;
                }
                parent = p.parent();
            }
            require_protected(&file)?;
            fs::remove_file(&file)?;
        }
    }
    if os::startup_value()?
        .as_ref()
        .is_some_and(|v| v.eq_ignore_ascii_case(&os::tray(&app)))
    {
        os::startup(None)?;
    }
    os::record(&app, None)?;
    fs::remove_file(record)?;
    remove_folders(&app);
    let setup = app.join(SETUP);
    if regular(&setup)? {
        require_protected(&setup)?;
        if setup
            .to_string_lossy()
            .eq_ignore_ascii_case(&std::env::current_exe()?.to_string_lossy())
        {
            os::remove_on_reboot(&setup)?;
        } else {
            fs::remove_file(setup)?;
        }
    }
    destination.remove_empty_app();
    for dir in [&sys, &bin] {
        let _ = fs::remove_dir(dir);
    }
    Ok(())
}
#[cfg(test)]
pub fn test_dir() -> Result<tempfile::TempDir> {
    let base = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/tests");
    fs::create_dir_all(&base)?;
    Ok(tempfile::tempdir_in(base)?)
}

/// Legacy BootNetwork used a membership-bound identifier in registration.json.
/// Always check the protected SID and local certificate before changing a service.
fn matches_owner(existing: &Value, fp: &str, p: &Profile) -> bool {
    use base64::{Engine, engine::general_purpose::STANDARD};
    use sha2::{Digest, Sha256};
    let Some(hash) = existing["fingerprint"].as_str() else {
        return false;
    };
    if existing["rustVersion"].is_string() {
        return hash.eq_ignore_ascii_case(fp);
    }
    let Some(m) = p.membership.as_ref() else {
        return false;
    };
    // Existing v1 records may still bind the retired relay. A new join always
    // uses the current endpoint, and the v2 record binds only the certificate.
    matches!(m.server.as_str(), identity::RELAY | identity::LEGACY_RELAY)
        && [identity::RELAY, identity::LEGACY_RELAY]
            .into_iter()
            .any(|server| {
                [fp, p.local_address.as_str()].into_iter().any(|value| {
                    let canonical =
                        Zeroizing::new([m.network.as_str(), &m.secret, server, value].join("\0"));
                    STANDARD.encode(Sha256::digest(canonical.as_bytes())) == hash
                })
            })
}
fn maintenance() -> Result<(std::path::PathBuf, Value, String)> {
    let destination = Destination::installed()?;
    let app = destination.path.clone();
    let sys = os::state()?;
    let bin = os::bin()?;
    let setup = app.join(SETUP);
    ensure!(
        std::env::current_exe()?
            .to_string_lossy()
            .eq_ignore_ascii_case(&setup.to_string_lossy()),
        "请从已安装的工作台执行维护。"
    );
    for path in [&app, &sys, &bin, &setup, &app.join("MIXR.exe")] {
        require_protected(path)?;
    }
    let sid = user_sid()?;
    let record = sys.join("registration.json");
    let data = ownership(&record, &sid)?.context("缺少本机登记记录")?;
    let home = vault::home()?;
    os::plain(&home)?;
    let fp = Identity::read(&home.join("identity.v2"))?.fingerprint();
    ensure!(
        data["application"] == app.to_string_lossy().as_ref()
            && data["rustVersion"].is_string()
            && data["fingerprint"] == fp,
        "设备证书或安装路径不匹配。"
    );
    Ok((record, data, sid))
}

pub fn legacy_available() -> bool {
    maintenance().is_ok() && mixr_display::legacy_available()
}
/// Only the local maintenance wizard can request removal. Revalidate the same
/// installation and the device preview before changing any persistent state.
pub fn remove_legacy() -> Result<()> {
    revoke(true)
}
pub fn revoke_display() -> Result<()> {
    revoke(false)
}
fn revoke(legacy: bool) -> Result<()> {
    let _guard = os::lock()?;
    let (record, mut data, sid) = maintenance()?;
    if legacy {
        mixr_display::remove_legacy()?;
    }
    data["displayRevoked"] = json!(true);
    data["displayEnabled"] = json!(false);
    data["superScreen"] = Value::Null;
    data["nativeScreen"] = Value::Null;
    let mut tx = Transaction::new();
    if let Err(e) = protected_file(&mut tx, &record, &serde_json::to_vec(&data)?, Some(&sid)) {
        tx.rollback()?;
        return Err(e);
    }
    // Keep refusal durable even if the lease service must finish an active lease.
    mixr_display::uninstall().context("已撤销显示许可，显示服务尚未移除")
}
pub fn restart_network() -> Result<()> {
    let _guard = os::lock()?;
    let (_, record, _) = maintenance()?;
    let (service, image) = os::network(Some(&record))?;
    let bin = os::bin()?;
    for path in [
        image.path(&bin),
        bin.join("wintun.dll"),
        os::state()?.join("node.json"),
    ] {
        require_protected(&path)?;
    }
    let service = service.context("尚未安装 MIXR 组网服务")?;
    os::stop(&service, image)?;
    os::start(&service, image)
}
fn remove_folders(app: &Path) {
    for dir in [
        "modules/Display/Driver/Win32",
        "modules/Display/Driver/x64",
        DRIVERS,
        "modules/Display",
        "modules/Network",
        "modules",
        "Notices",
    ] {
        let _ = fs::remove_dir(app.join(dir));
    }
}
#[cfg(test)]
mod ownership_tests {
    use super::*;
    #[test]
    fn detects_windows_build_without_starting_a_service() {
        let info = platform();
        eprintln!("Windows platform {info:?}");
        assert_ne!(info.build, 0);
        assert!(!info.remote || !info.local_display);
    }
    #[test]
    fn server_install_can_skip_display_then_opt_in_locally() {
        let desktop = Platform {
            server: false,
            remote: false,
            local_display: true,
            build: 26100,
        };
        let server = Platform {
            server: true,
            ..desktop
        };
        assert!(initial_display(None, desktop));
        assert!(!initial_display(None, server));
        assert!(!initial_display(
            None,
            Platform {
                remote: true,
                ..desktop
            }
        ));
        assert!(!initial_display(
            None,
            Platform {
                local_display: false,
                ..desktop
            }
        ));
        let (enabled, revoked) = display_choice(None, initial_display(None, server));
        assert!(!enabled && !revoked);
        let skipped = json!({"displayEnabled":enabled, "displayRevoked":revoked});
        assert!(!initial_display(Some(&skipped), server));
        assert_eq!(display_choice(Some(&skipped), true), (true, false));
        let explicit = json!({"displayRevoked":true});
        assert!(!initial_display(Some(&explicit), desktop));
        assert_eq!(display_choice(Some(&explicit), true), (false, true));
        assert!(initial_display(
            Some(&json!({"displayRevoked":false})),
            server
        ));
    }
    #[test]
    fn status_must_be_ready_valid_and_fresh() -> Result<()> {
        let temp = test_dir()?;
        let file = temp.path().join("status.json");
        for (state, ip, ready) in [
            ("online", "127.0.0.1", false),
            ("starting", "10.77.84.2", false),
            ("ready", "10.77.84.2", true),
            ("online", "10.77.84.2", true),
        ] {
            fs::write(&file, json!({"address":ip,"state":state}).to_string())?;
            assert_eq!(live_status(&file)?, ready);
        }
        fs::File::options()
            .write(true)
            .open(&file)?
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(30))?;
        assert!(!live_status(&file)?);
        Ok(())
    }
    #[test]
    fn legacy_membership_proof_and_current_device() {
        let mut p = Profile::default();
        p.membership = Some(mixr_core::Membership {
            network: "MIXR-test".into(),
            secret: "x".repeat(32),
            server: identity::RELAY.into(),
        });
        let fingerprint = "A".repeat(64);
        // The v1 identifier includes the deployment's relay, unlike the v2 record.
        let proof = |server: &str, owner: &str| {
            use base64::{Engine, engine::general_purpose::STANDARD};
            use sha2::{Digest, Sha256};
            let data = format!("MIXR-test\0{}\0{server}\0{owner}", "x".repeat(32));
            json!({"fingerprint": STANDARD.encode(Sha256::digest(data.as_bytes()))})
        };
        for server in [identity::RELAY, identity::LEGACY_RELAY] {
            for owner in [&fingerprint, &p.local_address] {
                assert!(matches_owner(&proof(server, owner), &fingerprint, &p));
            }
        }
        let legacy = proof(identity::LEGACY_RELAY, &fingerprint);
        assert!(!matches_owner(&legacy, &"B".repeat(64), &p));
        p.membership.as_mut().unwrap().secret = "different".repeat(4);
        assert!(!matches_owner(&legacy, &fingerprint, &p));
        let current = json!({"rustVersion":VERSION,"fingerprint":fingerprint});
        assert!(matches_owner(&current, &fingerprint, &p));
        assert!(!matches_owner(&current, &"B".repeat(64), &p));
    }
    #[test]
    fn incomplete_identity_is_not_registered() -> Result<()> {
        let tmp = test_dir()?;
        for file in ["membership.v1", "identity.v1"] {
            fs::write(tmp.path().join(file), b"data")?;
        }
        assert!(!credentials(tmp.path(), true)?);
        fs::write(tmp.path().join("network-identity.v1"), b"data")?;
        assert!(credentials(tmp.path(), true)?);
        assert!(!credentials(tmp.path(), false)?);
        fs::write(tmp.path().join("identity.v2"), b"data")?;
        assert!(credentials(tmp.path(), false)?);
        Ok(())
    }
}
