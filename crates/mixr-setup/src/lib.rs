//! Windows installer back end. No installation, enrollment or service calls
//! are made by either the package builder or the local inspection path.
mod backup;
mod cable;
pub use cable::AudioSetup;
#[path = "../../../build-support/cable.rs"]
mod cable_package;
mod enrollment;
pub use enrollment::EnrollmentPlan;
mod location;
mod network_image;
mod os;
mod package;
mod transaction;
mod workbench;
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
    path::{Path, PathBuf},
};
use transaction::{Transaction, regular};
use zeroize::Zeroizing;

const VERSION: &str = env!("CARGO_PKG_VERSION");
const SETUP: &str = "MIXR-Setup.exe";

pub struct Info {
    // Reuse exactly the bytes checked before consent, including for a retry.
    // The private grant remains in a Zeroizing buffer, never in wizard text.
    payload: Payload,
    pub enrollment: EnrollmentPlan,
    pub previous: Option<String>,
    pub registered: bool,
    pub bytes: u64,
    pub expires: Option<i64>,
    pub name: String,
}
pub fn cable_license() -> String {
    include_str!("../../../licenses/VB-CABLE.txt").to_owned()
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
        Some(r) => {
            r["displayRevoked"] != true
                && r["displayEnabled"]
                    .as_bool()
                    .unwrap_or_else(|| !env.server || r["superScreen"].is_string())
        }
        None => !env.server && !env.remote && env.local_display,
    }
}

// Skipping a component is reversible. Only explicit maintenance revocation
// (including legacy records) must block a subsequent local grant.
fn display_choice(record: Option<&Value>, requested: bool) -> (bool, bool) {
    let revoked = record.is_some_and(|r| r["displayRevoked"] == true);
    (requested && !revoked, revoked)
}

// Prior versions reused third-party cables too. Neither the package on disk
// nor the presence of a working adapter proves who installed it.
fn managed_audio(record: Option<&Value>) -> bool {
    record.is_some_and(|r| r["rustVersion"].is_string() && r["audioManaged"] == true)
}

/// Initial form values only. The worker rechecks ownership and display consent.
pub fn preferences() -> (String, bool, bool, bool) {
    let p = vault::home()
        .and_then(|home| existing_profile(&home))
        .unwrap_or_default();
    let (shortcut, display) = match location::registration() {
        Ok(Some(record)) => {
            let shortcut = os::link().is_ok_and(|link| {
                let link = link_name(&link, link_index(Some(&record)));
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
    let staging = cable::check(&payload.files[cable_package::ARCHIVE])?;
    let home = vault::home()?;
    let record = location::registration()?;
    let prepared = enrollment::inspect(&home, &os::state()?, record.as_ref(), &user_sid()?)?;
    let registered = prepared.plan.registered();
    payload.validate(registered).with_context(|| {
        if prepared.plan.requires_confirmation() {
            "原设备证书缺失。请恢复原用户资料，或使用有效的个人安装包，确认后作为新设备登记。"
        } else {
            "请检查安装包登记授权。"
        }
    })?;
    let name = prepared.profile.local_name;
    Ok(Info {
        enrollment: prepared.plan,
        previous: previous()?,
        registered,
        name,
        bytes: payload.files.values().map(|v| v.len() as u64).sum::<u64>() + staging,
        expires: payload.expires,
        payload,
    })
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
// Remember only a number. A registration can never redirect elevated
// shortcut writes to an arbitrary name or directory.
fn link_index(record: Option<&Value>) -> u64 {
    record
        .and_then(|v| v["shortcutIndex"].as_u64())
        .unwrap_or(1)
}
fn link_name(base: &Path, index: u64) -> PathBuf {
    if index > 1 {
        base.with_file_name(format!("MIXR ({index}).lnk"))
    } else {
        base.to_owned()
    }
}
struct Shortcut {
    path: PathBuf,
    index: u64,
    owned: bool,
}
fn choose_shortcut(base: &Path, previous: Option<&Value>, wanted: bool) -> Result<Shortcut> {
    let index = link_index(previous);
    let path = link_name(base, index);
    let prior = previous.and_then(|r| r["application"].as_str());
    let owned = regular(&path).unwrap_or(false)
        && prior.is_some_and(|dir| os::shortcut_for(&path, Path::new(dir)).unwrap_or(false));
    if !wanted || owned {
        return Ok(Shortcut { path, index, owned });
    }
    // Preserve a user's unrelated file, link, or folder. Prefer our previous
    // name on repair, even if a lower-numbered name has become available.
    for index in std::iter::once(index).chain(1..=1000) {
        let path = link_name(base, index);
        match path.symlink_metadata() {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                return Ok(Shortcut {
                    path,
                    index,
                    owned: false,
                });
            }
            Err(e) => return Err(e).context("无法检查桌面快捷方式。"),
            Ok(_) => {}
        }
    }
    bail!("桌面没有可用的 MIXR 快捷方式名称，请取消创建快捷方式后重试。")
}
/// A running desktop is expected during preflight. Only the confirmed
/// worker asks it to exit, under the machine-wide installation lock.
fn targets(
    app: &Path,
    previous: Option<&Value>,
    shortcut: bool,
) -> Result<(Shortcut, Option<String>)> {
    let prior_app = previous
        .and_then(|r| r["application"].as_str())
        .map(Path::new);
    let link = choose_shortcut(&os::link()?, previous, shortcut)?;
    let old_start = os::startup_value()?;
    if let Some(entry) = &old_start {
        ensure!(
            entry.eq_ignore_ascii_case(&os::tray(app))
                || prior_app.is_some_and(|p| entry.eq_ignore_ascii_case(&os::tray(p))),
            "已有不同的 MIXR 登录启动项。"
        );
    }

    Ok((link, old_start))
}
pub fn check_target(app: &Path, shortcut: bool, display: bool) -> Result<()> {
    let old = location::registration()?;
    installation_service(old.as_ref())?;
    targets(app, old.as_ref(), shortcut)?;
    if display {
        ensure!(
            platform().local_display && !display_revoked(),
            "当前会话无法授予超级屏许可，请返回安装选项取消显示组件。"
        );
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
/// Returns any audio driver notices for the completion page.
pub fn install(
    app: PathBuf,
    name: String,
    english: bool,
    block_incoming: bool,
    shortcut: bool,
    display: bool,
    approved: EnrollmentPlan,
    info: &Info,
    progress: impl Fn(u32, String),
) -> Result<AudioSetup> {
    let _guard = os::lock()?;
    progress(3, "正在核对安装授权…".into());
    approved.authorize(info.enrollment)?;
    let payload = &info.payload;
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
    let (desktop, old_start) = targets(&app, old_record.as_ref(), shortcut)?;
    let checked = enrollment::inspect(&home, &sys, old_record.as_ref(), &sid)?;
    let approved = approved.handover(checked.plan)?;
    let registered = approved.registered();
    payload.validate(registered)?;
    if display {
        ensure!(
            platform().local_display && !display_revoked(),
            "显示许可已改变，请返回安装选项重新检查。"
        );
    }
    progress(9, "正在关闭 MIXR 并释放占用的文件…".into());
    let _workbench = workbench::close(old_record.as_ref(), &sid)?;
    let current = ownership(&record, &sid)?;
    let prepared = enrollment::inspect(&home, &sys, current.as_ref(), &sid)?;
    let approved = approved.handover(prepared.plan)?;
    let mut p = prepared.profile.clone();
    p.local_name = name.trim().to_owned();
    ensure!(
        !p.local_name.chars().any(char::is_control),
        "设备名称包含无效字符"
    );
    p.block_incoming = block_incoming;
    p.english = english;
    p.validate()?;
    fs::create_dir_all(&home)?;
    let mut tx = Transaction::new();
    let mut audio = AudioSetup::default();
    let (mut running, mut started, mut created, mut rules, mut catalog) =
        (false, false, false, false, false);
    let result = (|| -> Result<()> {
        // Confirm the disk and ACLs before attempting a remote enrollment.
        destination.prepare(&sid)?;
        os::mkdir(&sys, Some(&sid))?;
        if approved.requires_confirmation() {
            progress(10, "正在加密备份旧版登记资料…".into());
        }
        let stage = prepared.stage(&sys, &home, approved)?;
        // No ticket for an existing device. A replacement must be a distinct
        // device/lease pair authorized by the actual enrollment service.
        progress(12, "正在登记并核对设备身份…".into());
        let p = identity::enroll_at(
            stage.path(),
            if registered { "" } else { &payload.ticket },
            p,
        )?;
        let fp = Identity::read(&stage.path().join("identity.v2"))?.fingerprint();
        let config = Zeroizing::new(serde_json::to_vec(&identity::network_config_at(
            stage.path(),
            &p,
        )?)?);
        progress(35, "正在准备受保护的程序目录…".into());
        os::mkdir(&bin, None)?;
        // No service stop or publication if the local inputs changed during registration.
        let current = ownership(&record, &sid)?;
        approved.authorize(enrollment::inspect(&home, &sys, current.as_ref(), &sid)?.plan)?;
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
        let mut audio_managed = managed_audio(old_record.as_ref());
        let mut data = json!({"owner":sid,"application":app,"fingerprint":fp,
            "displayRevoked":revoked, "displayEnabled":display,
            "audioManaged":audio_managed,
            "rustVersion":VERSION, "networkImage":image.name(),"desktopShortcut":shortcut,
            "shortcutIndex":desktop.index,"payload":payload.files.keys().collect::<Vec<_>>()});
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
        stage.publish(&mut tx, &home)?;
        progress(77, "正在登记程序和快捷方式…".into());
        if shortcut || desktop.owned {
            let link = desktop.path;
            if regular(&link)? {
                ensure!(
                    desktop.owned
                        && prior_app
                            .is_some_and(|dir| os::shortcut_for(&link, dir).unwrap_or(false)),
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
        progress(85, "正在配置 Mixr 虚拟设备（VB-CABLE）…".into());
        // Shared drivers outlive an app rollback or uninstall. Never remove
        // a device that might be used by other applications.
        let (status, installed) = cable::ensure_ready(&bin, &payload.files[cable_package::ARCHIVE])
            .context("未能配置 Mixr 虚拟设备（VB-CABLE）")?;
        audio = status;
        if installed && !audio_managed {
            audio_managed = true;
            data["audioManaged"] = json!(true);
            protected_file(&mut tx, &record, &serde_json::to_vec(&data)?, Some(&sid))?;
        }
        progress(90, "正在处理按需显示许可…".into());
        // The display installer owns its own rollback. It is the last fallible step.
        if display {
            mixr_display::install(
                &app.join(DRIVERS).components().collect::<PathBuf>(),
                &app.join(BROKER).components().collect::<PathBuf>(),
                &digest(&payload.files[BROKER]),
            )?;
        } else if bin.join("MIXR.DisplayLease.exe").try_exists()? {
            mixr_display::uninstall()?;
        }
        stage.finish();
        audio.localize(audio_managed, || {
            mixr_media::localize_virtual_audio(english)
        });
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
    Ok(audio)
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
    let (service, image) = os::network(Some(&existing))?;
    let _workbench = workbench::close(Some(&existing), &user_sid()?)?;
    if bin.join("MIXR.DisplayLease.exe").try_exists()? {
        mixr_display::uninstall()?;
    }
    if let Some(s) = service {
        os::stop(&s, image)?;
        s.delete()?;
    }
    os::firewall(&app, None, image)?;
    if existing["desktopShortcut"] == true {
        let link = link_name(&os::link()?, link_index(Some(&existing)));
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
            transaction::release(|| fs::remove_file(&file))?;
        }
    }
    if os::startup_value()?
        .as_ref()
        .is_some_and(|v| v.eq_ignore_ascii_case(&os::tray(&app)))
    {
        os::startup(None)?;
    }
    os::record(&app, None)?;
    // Leave the shared driver in place. The media layer only resets labels
    // which still match one of MIXR's names, preserving user renames.
    if managed_audio(Some(&existing)) {
        let _ = mixr_media::reset_virtual_audio_names();
    }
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
        "modules/Audio",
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
    fn only_explicit_rust_installation_records_own_the_audio_names() {
        assert!(!managed_audio(None));
        for record in [
            json!({"rustVersion":"0.6.4","payload":[cable_package::ARCHIVE]}),
            json!({"rustVersion":"0.6.4","audioManaged":"true"}),
            json!({"rustVersion":"0.6.4","audioManaged":false}),
            json!({"audioManaged":true}),
        ] {
            assert!(!managed_audio(Some(&record)));
        }
        assert!(managed_audio(Some(
            &json!({"rustVersion":"0.6.4","audioManaged":true})
        )));
    }
    #[test]
    fn unrelated_desktop_items_survive_install_and_repair() -> Result<()> {
        let dir = test_dir()?;
        let base = dir.path().join("MIXR.lnk");
        fs::write(&base, b"keep")?;
        fs::create_dir(link_name(&base, 2))?;
        let selected = choose_shortcut(&base, None, true)?;
        assert_eq!(selected.index, 3);
        assert_eq!(selected.path, dir.path().join("MIXR (3).lnk"));
        assert!(!selected.owned);
        assert_eq!(fs::read(&base)?, b"keep");
        assert!(!choose_shortcut(&base, None, false)?.owned);
        let record = json!({"shortcutIndex": selected.index});
        fs::remove_file(&base)?;
        assert_eq!(
            choose_shortcut(&base, Some(&record), true)?.path,
            selected.path
        );
        assert_eq!(link_index(Some(&json!({"shortcutIndex":"../other"}))), 1);
        Ok(())
    }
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
        // C# registrations may have no displayEnabled field at all.
        assert!(!initial_display(
            Some(&json!({"displayRevoked":false})),
            server
        ));
        assert!(initial_display(
            Some(&json!({"displayRevoked":false,"superScreen":"prior-grant"})),
            server
        ));
        assert!(initial_display(
            Some(&json!({"displayEnabled":true})),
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
}
