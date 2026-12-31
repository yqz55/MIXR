//! Resolve user identities without writing, stopping services, or contacting
//! the registry. The installer repeats this check under its machine mutex.
use super::{backup, existing_profile, matches_owner, os, regular, transaction::Transaction};
use anyhow::{Context, Result, bail, ensure};
use mixr_core::{Membership, Profile};
use mixr_display::require_protected;
use mixr_runtime::{
    identity::{self, Identity},
    vault,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};
use tempfile::TempDir;
use zeroize::Zeroizing;

const DEVICE: &str = "identity.v2";
const LEGACY_DEVICE: &str = "identity.v1";
const LEASE: &str = "network-identity.v1";
const RECEIPT: &str = "membership.v1";
const PROFILE: &str = "profile.v1";
const USER_FILES: [&str; 4] = [DEVICE, LEASE, PROFILE, RECEIPT];
const SETTINGS: [&str; 3] = ["applications.json", "capture-display", "super-output.v3"];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Route {
    Fresh,
    Existing,
    NewAfterLoss,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EnrollmentPlan {
    route: Route,
    stamp: [u8; 32],
    running_identity: Option<[u8; 32]>,
    approved: bool,
}
impl EnrollmentPlan {
    pub fn requires_confirmation(&self) -> bool {
        self.route == Route::NewAfterLoss
    }
    pub fn confirmed(self) -> Self {
        Self {
            approved: self.requires_confirmation(),
            ..self
        }
    }
    pub fn unconfirmed(self) -> Self {
        Self {
            approved: false,
            ..self
        }
    }
    #[cfg(debug_assertions)]
    pub fn preview(missing: bool) -> Self {
        Self {
            route: if missing {
                Route::NewAfterLoss
            } else {
                Route::Fresh
            },
            stamp: [0; 32],
            running_identity: None,
            approved: false,
        }
    }
    pub(super) fn registered(self) -> bool {
        self.route == Route::Existing
    }
    // A running workbench refreshes its device roster and writes profile.v1.
    // Accept a refreshed profile only during handover of the same registered
    // identity. Backup, pending registration and publication remain byte-exact.
    pub(super) fn handover(self, current: Self) -> Result<Self> {
        if self.registered()
            && current.registered()
            && self.running_identity.is_some()
            && self.running_identity == current.running_identity
        {
            return Ok(current);
        }
        self.authorize(current)?;
        Ok(self)
    }
    pub(super) fn authorize(self, current: Self) -> Result<()> {
        ensure!(
            self.unconfirmed() == current.unconfirmed(),
            "本机设备资料自检查后发生变化，请返回选项重新检查。"
        );
        ensure!(
            !current.requires_confirmation() || self.approved,
            "请先确认是否作为新设备登记，原安装未更改。"
        );
        Ok(())
    }
}

pub(super) struct Prepared {
    pub plan: EnrollmentPlan,
    pub profile: Profile,
    pair: Option<(Identity, Identity)>,
    import_settings: bool,
}

fn small_file(path: &Path) -> Result<Zeroizing<Vec<u8>>> {
    ensure!(fs::metadata(path)?.len() <= 4 << 20, "本机登记资料过大。");
    Ok(Zeroizing::new(fs::read(path)?))
}
fn field<'a>(v: &'a Value, pascal: &str, camel: &str) -> Option<&'a str> {
    v.get(pascal)
        .or_else(|| v.get(camel))
        .and_then(Value::as_str)
}
fn machine_membership(node: &Value) -> Result<Membership> {
    let m = Membership {
        network: field(node, "Network", "network")
            .context("旧版组网名称缺失")?
            .into(),
        secret: field(node, "Secret", "secret")
            .context("旧版组网资料不完整")?
            .into(),
        server: field(node, "Server", "server")
            .context("旧版中继地址缺失")?
            .into(),
    };
    m.validate()?;
    Ok(m)
}
fn machine_lease(node: &Value, rust: bool) -> Result<Identity> {
    identity::read_service_lease(
        field(node, "LeaseCert", "leaseCert")
            .context("组网租约证书缺失，请恢复原本机组网资料。")?,
        field(node, "LeaseKey", "leaseKey")
            .context("组网租约资料不完整，请恢复原本机组网资料。")?,
        rust,
    )
}

pub(super) fn inspect(
    home: &Path,
    sys: &Path,
    record: Option<&Value>,
    sid: &str,
) -> Result<Prepared> {
    let path = sys.join("node.json");
    let node = if regular(&path)? {
        require_protected(&path)?;
        ensure!(
            record.is_some(),
            "发现未绑定安装记录的组网文件，请先恢复原本机登记记录。"
        );
        let raw = small_file(&path)?;
        Some(
            serde_json::from_slice::<Value>(raw.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&raw))
                .context("本机网络配置无法读取，未更改原安装。")?,
        )
    } else {
        None
    };
    resolve(home, record, node.as_ref(), sid)
}

// Callers have already checked the directory ACLs and the service command.
// Keep a digest of the exact inputs, never their secrets, in the UI state.
fn resolve(
    home: &Path,
    record: Option<&Value>,
    node: Option<&Value>,
    sid: &str,
) -> Result<Prepared> {
    let old = home.with_file_name("MIXR");
    os::plain(home)?;
    os::plain(&old)?;
    let mut h = Sha256::new();
    h.update(sid.as_bytes());
    h.update(identity::AUTHORITY);
    for doc in [record, node] {
        let bytes = Zeroizing::new(serde_json::to_vec(&doc)?);
        h.update(Sha256::digest(&*bytes));
    }
    if let Some(r) = record {
        ensure!(r["owner"] == sid, "系统服务已绑定其他 Windows 用户。");
        ensure!(
            r["fingerprint"].as_str().is_some_and(|s| !s.is_empty())
                && r["application"]
                    .as_str()
                    .is_some_and(|s| Path::new(s).is_absolute()),
            "本机服务的归属记录不完整，未修改已有服务。"
        );
    }
    let mut binding = h.clone();
    let mut files = [[false; 4]; 2];
    for (i, root) in [home, old.as_path()].into_iter().enumerate() {
        for (j, name) in USER_FILES.iter().enumerate() {
            let path = root.join(if i == 1 && j == 0 {
                LEGACY_DEVICE
            } else {
                *name
            });
            let exists = regular(&path)?;
            files[i][j] = exists;
            h.update([exists as u8]);
            binding.update([exists as u8]);
            if exists {
                let digest = Sha256::digest(&*small_file(&path)?);
                h.update(digest);
                if *name != PROFILE {
                    binding.update(digest);
                }
            }
        }
    }
    let stamp: [u8; 32] = h.finalize().into();
    let plan = |route| EnrollmentPlan {
        route,
        stamp,
        running_identity: None,
        approved: false,
    };
    let [current, legacy] = files;
    let rust_record = record.is_some_and(|r| r["rustVersion"].is_string());

    // A machine lease is not a device certificate. Without either desktop
    // identity, never reuse the lease or silently register over a previous PC.
    if !current[0] && !legacy[0] {
        let prior = record.is_some() || current[3] || legacy[3] || current[1] || legacy[1];
        return Ok(Prepared {
            plan: plan(if prior {
                Route::NewAfterLoss
            } else {
                Route::Fresh
            }),
            profile: if prior {
                Profile::default()
            } else {
                existing_profile(home)?
            },
            pair: None,
            import_settings: false,
        });
    }
    let device = if current[0] {
        Identity::read(&home.join(DEVICE))
            .context("当前设备证书无法验证。请使用原 Windows 账户恢复资料。")?
    } else {
        identity::read_legacy_device(&old.join(LEGACY_DEVICE))
            .context("旧版设备证书无法验证。请使用原 Windows 账户恢复资料。")?
    };
    let fp = device.fingerprint();
    let mut p = existing_profile(home)?;
    let mut receipt = false;
    // Prefer the Rust receipt. An unrelated legacy folder can remain after
    // re-registration and is never a source for a complete Rust installation.
    let source = if current[3] {
        Some(home)
    } else if legacy[3] && (!rust_record || !current[0]) {
        Some(old.as_path())
    } else {
        None
    };
    if let Some(root) = source {
        let saved: Value = vault::load(&root.join(RECEIPT))
            .context("本机登记回执无法解密，请使用原 Windows 账户。")?;
        ensure!(
            saved["Fingerprint"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(&fp)),
            "登记回执与本机证书不符，未修改已有服务。"
        );
        let reply: identity::Registration =
            serde_json::from_value(saved["Registration"].clone()).context("本机登记回执无效")?;
        reply.membership.validate()?;
        ensure!(
            mixr_core::valid_address(&reply.address)
                && matches!(
                    reply.membership.server.as_str(),
                    identity::RELAY | identity::LEGACY_RELAY
                ),
            "本机登记回执的网络地址不匹配。"
        );
        if !current[2] && !legacy[2] {
            p.local_address = reply.address;
        }
        p.membership = Some(reply.membership);
        receipt = true;
    }
    if let Some(r) = record {
        // C# rollback may leave the DPAPI certificate but no receipt/profile.
        // In that case verify its binding against the protected service data.
        if !matches_owner(r, &fp, &p)
            && !rust_record
            && let Some(node) = node
        {
            let mut proof = Profile {
                membership: Some(machine_membership(node)?),
                ..Profile::default()
            };
            if let Some(ip) = field(node, "Address", "address")
                .and_then(|v| v.strip_suffix("/24"))
                .filter(|s| mixr_core::valid_address(s))
            {
                proof.local_address = ip.into();
            }
            ensure!(
                matches_owner(r, &fp, &proof),
                "设备证书与现有安装不匹配，未修改已有服务。"
            );
            p.membership = proof.membership;
            if !current[2] && !legacy[2] {
                p.local_address = proof.local_address
            }
        } else {
            ensure!(
                matches_owner(r, &fp, &p),
                "设备证书与现有安装不匹配，未修改已有服务。"
            );
        }
    }
    if let Some(m) = p.membership.as_mut()
        && m.server == identity::LEGACY_RELAY
    {
        m.server = identity::RELAY.into();
    }
    p.validate()?;
    let lease = if current[1] {
        Identity::read(&home.join(LEASE)).context("本机组网租约无法验证。")?
    } else if legacy[1] && (!rust_record || !current[0]) {
        Identity::read(&old.join(LEASE)).context("旧版组网租约无法验证。")?
    } else if let (Some(_), Some(node)) = (record, node) {
        machine_lease(node, rust_record)?
    } else {
        bail!("当前设备缺少组网租约。请从原 Windows 账户恢复 network-identity.v1，原服务未更改。")
    };
    ensure!(fp != lease.fingerprint(), "设备证书不能与组网租约共用。");
    if record.is_some()
        && let Some(cert) = node.and_then(|n| field(n, "LeaseCert", "leaseCert"))
    {
        use base64::{Engine, engine::general_purpose::STANDARD};
        let expected = format!("{:X}", Sha256::digest(STANDARD.decode(cert)?));
        ensure!(
            lease.fingerprint() == expected,
            "用户组网租约与已安装服务不符，未修改原服务。"
        );
    }
    let plan = if record.is_some() || receipt {
        let fixed = Zeroizing::new(serde_json::to_vec(&(
            &p.local_address,
            &p.membership,
            &p.local_name,
            p.english,
            p.block_incoming,
        ))?);
        binding.update(&*fixed);
        EnrollmentPlan {
            running_identity: Some(binding.finalize().into()),
            ..plan(Route::Existing)
        }
    } else {
        plan(Route::Fresh)
    };
    Ok(Prepared {
        plan,
        profile: p,
        pair: Some((device, lease)),
        import_settings: !current[0],
    })
}

pub(super) struct Stage {
    folder: TempDir,
    pending: Option<PathBuf>,
    import_settings: bool,
}
fn pending_pair(
    path: &Path,
    seal: impl FnOnce(&Path) -> Result<()>,
) -> Result<(Identity, Identity)> {
    // Persist the pair atomically before the first request. If the server
    // accepts it but the reply is lost, retry must use this exact same pair.
    if !regular(path)? {
        let pair = (Identity::create()?, Identity::create()?);
        vault::save(path, &pair)?;
        seal(path)?;
    }
    vault::load(path).context("无法读取上次未完成的登记，请使用原 Windows 账户重试。")
}
impl Prepared {
    pub fn stage(self, sys: &Path, home: &Path, approved: EnrollmentPlan) -> Result<Stage> {
        self.stage_with(
            sys,
            approved,
            |stamp| backup::preserve(sys, home, stamp).map(drop),
            |dir| os::mkdir(dir, None),
            |p| os::lock_file(p, None),
            require_protected,
        )
    }
    fn stage_with(
        self,
        sys: &Path,
        approved: EnrollmentPlan,
        backup: impl FnOnce(&[u8; 32]) -> Result<()>,
        private_dir: impl FnOnce(&Path) -> Result<()>,
        seal: impl FnOnce(&Path) -> Result<()>,
        check: impl Fn(&Path) -> Result<()>,
    ) -> Result<Stage> {
        approved.authorize(self.plan)?;
        if self.plan.requires_confirmation() {
            backup(&self.plan.stamp)?;
        }
        let pending = if self.pair.is_none() {
            let dir = sys.join("Pending");
            private_dir(&dir)?;
            let file = dir.join(format!("{}.dpapi", hex(&self.plan.stamp)));
            if regular(&file)? {
                check(&file)?;
            }
            Some(file)
        } else {
            None
        };
        let pair = match self.pair {
            Some(p) => p,
            None => pending_pair(pending.as_ref().context("缺少登记工作目录")?, seal)?,
        };
        if let Some(path) = &pending {
            check(path)?;
        }
        Stage::prepare(sys, pair, pending, self.import_settings)
    }
}
fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}
impl Stage {
    fn prepare(
        sys: &Path,
        pair: (Identity, Identity),
        pending: Option<PathBuf>,
        import_settings: bool,
    ) -> Result<Self> {
        let folder = tempfile::Builder::new()
            .prefix(".enroll-")
            .tempdir_in(sys)?;
        vault::save(&folder.path().join(DEVICE), &pair.0)?;
        vault::save(&folder.path().join(LEASE), &pair.1)?;
        Ok(Self {
            folder,
            pending,
            import_settings,
        })
    }
    pub fn path(&self) -> &Path {
        self.folder.path()
    }
    pub fn publish(&self, tx: &mut Transaction, home: &Path) -> Result<()> {
        // Only commit a complete validated response; publish the receipt last.
        for name in USER_FILES {
            ensure!(
                regular(&self.path().join(name))?,
                "新登记未完成，旧资料未改动。"
            );
        }
        let id = Identity::read(&self.path().join(DEVICE))?;
        let lease = Identity::read(&self.path().join(LEASE))?;
        let receipt: Value = vault::load(&self.path().join(RECEIPT))?;
        ensure!(
            id.fingerprint() != lease.fingerprint() && receipt["Fingerprint"] == id.fingerprint(),
            "设备登记回执不匹配。"
        );
        let p: Profile = vault::load(&self.path().join(PROFILE))?;
        p.validate()?;
        ensure!(
            p.membership.is_some() && receipt["Registration"]["Address"] == p.local_address,
            "登记地址不匹配。"
        );
        if self.import_settings {
            for name in SETTINGS {
                let src = home.with_file_name("MIXR").join(name);
                let dest = home.join(name);
                if regular(&src)? && !regular(&dest)? && src.metadata()?.len() <= 256 * 1024 {
                    tx.displace(&dest)?;
                    vault::atomic(&dest, &small_file(&src)?)?;
                }
            }
        }
        for name in USER_FILES {
            let dest = home.join(name);
            let data = small_file(&self.path().join(name))?;
            tx.displace(&dest)?;
            vault::atomic(&dest, &data)?;
        }
        Ok(())
    }
    pub fn finish(self) {
        if let Some(path) = self.pending {
            // Remove only the successfully activated attempt, never its backup.
            if fs::remove_file(&path).is_ok()
                && let Some(parent) = path.parent()
            {
                let _ = fs::remove_dir(parent);
            }
        }
    }
}

#[cfg(test)]
#[path = "enrollment_tests.rs"]
mod tests;
