//! Device enrollment and address changes are serialized across the CLI and
//! HTTPS service. The data file is published only after successful validation.
use super::plan::Plan;
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use mixr_auth::{digest, valid_ip, valid_prefix};
use rand::{RngCore, rngs::OsRng, seq::SliceRandom};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, OpenOptions},
    io::{self, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};
pub const PLAN: &str = "network-plan:v1";
pub const DEFAULT_PREFIX: &str = "10.77.84";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("invalid request")]
    Invalid,
    #[error("unknown endpoint")]
    NotFound,
    #[error("not authorized")]
    Denied,
    #[error("address reserved, active or out of date")]
    Conflict,
    #[error("clients, relay or new address range not ready")]
    NotPrepared,
    #[error("registry storage unavailable")]
    Storage,
}
pub type Result<T> = std::result::Result<T, Error>;
use Error::*;
impl From<io::Error> for Error {
    fn from(_: io::Error) -> Self {
        Storage
    }
}
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}
pub fn hex(value: &str, len: usize) -> bool {
    value.len() == len && value.bytes().all(|v| v.is_ascii_hexdigit())
}
pub fn authorized(cond: bool) -> Result<()> {
    if cond { Ok(()) } else { Err(Denied) }
}
pub fn require(cond: bool) -> Result<()> {
    if cond { Ok(()) } else { Err(Invalid) }
}
pub fn check(cond: bool) -> Result<()> {
    if cond { Ok(()) } else { Err(Conflict) }
}

#[derive(Default, Debug, Serialize, Deserialize, Clone)]
#[serde(default, rename_all = "PascalCase")]
pub struct Slot {
    pub address: String,
    pub name: String,
    pub fingerprint: String,
    pub previous_address: String,
    pub managed: bool,
    pub plan: Option<Plan>,
    pub plan_change: bool,
    pub planner: bool,
    pub applied: String,
    pub apply_issue: String,
    pub ticket_hash: String,
    pub deadline: i64,
    // Go's package grants require an explicit Permanent flag. A zero or
    // missing deadline on its own must never authorize a new device.
    pub permanent: bool,
    pub lease_key: String,
    pub last_request: String,
    pub fixed_address: bool,
    pub keep_next: bool,
    pub last_change: String,
    pub until_ack: bool,
    pub held_by: String,
    // Preserve legacy optional peer fields and unknown metadata on writes.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}
impl Slot {
    pub fn mode(&self) -> &'static str {
        if self.fixed_address { "static" } else { "auto" }
    }
}
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "PascalCase", deny_unknown_fields)]
pub struct AddressRequest {
    expected: String,
    expected_mode: String,
    expected_change: String,
    mode: String,
    address: String,
    change: String,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Registry(pub BTreeMap<String, Slot>);
pub fn transaction<T>(
    dir: &Path,
    write: bool,
    override_plan: bool,
    f: impl FnOnce(&mut Registry, i64) -> Result<T>,
) -> Result<T> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let lock = options.open(dir.join("slots.lock"))?;
    lock.lock()?;
    let path = dir.join("slots.json");
    let old = match fs::read(&path) {
        Ok(buf) => buf,
        Err(e) if e.kind() == io::ErrorKind::NotFound => b"{}".to_vec(),
        Err(_) => return Err(Storage),
    };
    let mut reg: Registry = serde_json::from_slice(&old).map_err(|_| Storage)?;
    reg.verify()?;
    let at = now();
    check(!write || override_plan || !reg.migrating(at))?;
    let result = f(&mut reg, at)?;
    if write {
        reg.verify()?;
        let bytes = serde_json::to_vec(&reg).map_err(|_| Storage)?;
        if old != bytes {
            let mut temp = tempfile::NamedTempFile::new_in(dir)?;
            temp.write_all(&bytes)?;
            temp.as_file().sync_all()?;
            temp.persist(&path).map_err(|_| Storage)?;
            #[cfg(unix)]
            fs::File::open(dir)?.sync_all()?;
        }
    }
    Ok(result)
}
impl Registry {
    pub fn plan(&self) -> Plan {
        self.0
            .get(PLAN)
            .and_then(|s| s.plan.clone())
            .unwrap_or_default()
    }
    pub fn set_plan(&mut self, p: Plan) {
        self.0.insert(
            PLAN.into(),
            Slot {
                plan: Some(p),
                ..Default::default()
            },
        );
    }
    pub fn owns(&self, ip: &str) -> bool {
        valid_ip(ip) && ip.rsplit_once('.').is_some_and(|(p, _)| p == self.prefix())
    }
    pub fn prefix(&self) -> &str {
        self.0
            .get(PLAN)
            .and_then(|s| s.plan.as_ref())
            .map_or(DEFAULT_PREFIX, |p| &p.prefix)
    }
    pub fn migrating(&self, at: i64) -> bool {
        self.plan().pending.is_some_and(|p| p.until > at)
    }
    pub fn verify(&self) -> Result<()> {
        if !valid_prefix(self.prefix()) || self.plan().revision < 0 {
            return Err(Storage);
        }
        let mut identities = BTreeSet::new();
        for (ip, s) in &self.0 {
            if s.address.is_empty() && s.fingerprint.is_empty() {
                continue;
            }
            if !self.owns(ip) || s.address != *ip {
                return Err(Storage);
            }
            for id in [&s.fingerprint, &s.lease_key] {
                if !id.is_empty() && (!hex(id, 64) || !identities.insert(id)) {
                    return Err(Storage);
                }
            }
        }
        Ok(())
    }
    pub fn held(&self, ip: &str, except: &str) -> bool {
        self.0.values().any(|s| {
            !s.fingerprint.is_empty()
                && s.fingerprint != except
                && s.plan_change
                && s.address != ip
                && (s.applied == ip
                    || self
                        .0
                        .get(ip)
                        .is_some_and(|old| old.until_ack && old.held_by == s.fingerprint))
        })
    }
    pub fn blocked(&self, id: &str) -> bool {
        id.is_empty() || self.0.contains_key(&format!("revoked:{id}"))
    }
    pub fn member(&self, id: &str) -> Result<Slot> {
        authorized(!self.blocked(id))?;
        self.0
            .values()
            .find(|s| s.fingerprint == id && !s.lease_key.is_empty())
            .cloned()
            .ok_or(Denied)
    }
    fn free(&self, at: i64) -> Result<String> {
        let free: Vec<_> = (2..=254)
            .map(|n| format!("{}.{n}", self.prefix()))
            .filter(|ip| {
                self.0
                    .get(ip)
                    .is_none_or(|s| s.fingerprint.is_empty() && s.deadline <= at)
                    && !self.held(ip, "")
            })
            .collect();
        free.choose(&mut OsRng).cloned().ok_or(Conflict)
    }
    pub fn issue(&mut self, address: Option<&str>, days: i64, at: i64) -> Result<(String, i64)> {
        require((1..=30).contains(&days))?;
        let mut raw = [0; 32];
        OsRng.fill_bytes(&mut raw);
        let ticket = URL_SAFE_NO_PAD.encode(raw);
        let hash = digest(ticket.as_bytes());
        let deadline = at + 86400 * days;
        if let Some(ip) = address {
            require(self.prefix() == DEFAULT_PREFIX && self.owns(ip))?;
            check(
                !self.held(ip, "")
                    && self
                        .0
                        .get(ip)
                        .is_none_or(|s| s.fingerprint.is_empty() && s.deadline <= at),
            )?;
            self.0.insert(
                ip.into(),
                Slot {
                    address: ip.into(),
                    ticket_hash: hash,
                    deadline,
                    ..Default::default()
                },
            );
        } else {
            self.0.insert(
                format!("package:{hash}"),
                Slot {
                    deadline,
                    ..Default::default()
                },
            );
        }
        Ok((ticket, deadline))
    }
    pub fn revoke(&mut self, ip: &str) -> Result<()> {
        require(self.owns(ip))?;
        let s = self.0.remove(ip).ok_or(Invalid)?;
        let mut plan = self.plan();
        plan.pending = None;
        if !s.fingerprint.is_empty() {
            if plan.operator == s.fingerprint {
                plan.operator.clear()
            }
            self.0
                .insert(format!("revoked:{}", s.fingerprint), Slot::default());
        }
        self.set_plan(plan);
        Ok(())
    }
    pub fn join(
        &mut self,
        id: &str,
        name: &str,
        ticket: &str,
        lease: Option<&str>,
        at: i64,
    ) -> Result<String> {
        authorized(
            !self.blocked(id)
                && !name.trim().is_empty()
                && name.chars().count() <= 63
                && !name.chars().any(char::is_control),
        )?;
        let hash = digest(ticket.as_bytes());
        let mut s = if let Some(key) = lease {
            authorized(
                hex(key, 64) && key == key.to_ascii_uppercase() && key != id && !self.blocked(key),
            )?;
            authorized(!self.0.values().any(|s| {
                s.fingerprint == key
                    || s.lease_key == id
                    || s.lease_key == key && s.fingerprint != id
            }))?;
            let mut s = if let Some(existing) = self.0.values().find(|s| s.fingerprint == id) {
                existing.clone()
            } else {
                authorized(
                    ticket.len() == 43
                        && self.0.get(&format!("package:{hash}")).is_some_and(|s| {
                            if s.permanent {
                                s.deadline == 0
                            } else {
                                s.deadline > 0 && s.deadline > at
                            }
                        }),
                )?;
                Slot {
                    address: self.free(at)?,
                    fingerprint: id.into(),
                    ..Default::default()
                }
            };
            if s.lease_key != key {
                s.planner = false
            }
            s.lease_key = key.into();
            s.last_request.clear();
            s
        } else {
            authorized(
                self.prefix() == DEFAULT_PREFIX
                    && ticket.len() == 43
                    && !self.0.values().any(|s| {
                        (s.fingerprint == id && s.ticket_hash != hash) || s.lease_key == id
                    }),
            )?;
            let mut s = self
                .0
                .values()
                .find(|s| s.ticket_hash == hash)
                .cloned()
                .ok_or(Denied)?;
            authorized(s.fingerprint == id || (s.fingerprint.is_empty() && s.deadline > at))?;
            s.fingerprint = id.into();
            s
        };
        s.name = name.into();
        let addr = s.address.clone();
        self.0.insert(addr.clone(), s);
        Ok(addr)
    }
    pub fn lease_member(&self, key: &str) -> Result<Slot> {
        authorized(!key.is_empty())?;
        let s = self.0.values().find(|s| s.lease_key == key).ok_or(Denied)?;
        authorized(!self.blocked(&s.fingerprint))?;
        Ok(s.clone())
    }
    pub fn lease(&mut self, key: &str, request: &str, planner: bool, at: i64) -> Result<String> {
        authorized(hex(request, 32) && (planner || self.prefix() == DEFAULT_PREFIX))?;
        let mut s = self.lease_member(key)?;
        if request != s.last_request {
            if !s.fixed_address && !s.keep_next && !s.plan_change {
                let next = self.free(at)?;
                s.previous_address = std::mem::replace(&mut s.address, next);
                self.0.insert(
                    s.previous_address.clone(),
                    Slot {
                        deadline: at + 120,
                        ..Default::default()
                    },
                );
            }
            s.keep_next = false;
            s.last_request = request.into();
        }
        s.planner = planner;
        let addr = s.address.clone();
        self.0.insert(addr.clone(), s);
        Ok(addr)
    }
    pub fn roster(&self, id: &str) -> Result<Value> {
        authorized(!self.blocked(id) && self.0.values().any(|s| s.fingerprint == id))?;
        let mut rows = vec![];
        for s in self.0.values().filter(|s| !s.fingerprint.is_empty()) {
            let mut v = json!({"Address":s.address,"Name":s.name,"Fingerprint":s.fingerprint,"Managed":s.managed});
            if !s.previous_address.is_empty() {
                v["PreviousAddress"] = json!(s.previous_address)
            }
            if s.fingerprint == id && !s.lease_key.is_empty() {
                v["AddressMode"] = json!(s.mode());
                v["AddressChange"] = json!(s.last_change);
            }
            rows.push(v);
        }
        Ok(Value::Array(rows))
    }
    pub fn set_address(&mut self, id: &str, req: AddressRequest, at: i64) -> Result<Value> {
        require(
            hex(&req.change, 32)
                && self.owns(&req.expected)
                && matches!(req.mode.as_str(), "auto" | "static")
                && matches!(req.expected_mode.as_str(), "auto" | "static")
                && ((req.address.is_empty() && req.mode == "auto") || self.owns(&req.address)),
        )?;
        let mut s = self.member(id)?;
        check(!s.managed && !s.plan_change)?;
        if s.last_change == req.change {
            check(s.mode() == req.mode && (req.address.is_empty() || s.address == req.address))?;
        } else {
            check(
                s.address == req.expected
                    && s.mode() == req.expected_mode
                    && s.last_change == req.expected_change,
            )?;
            let next = if req.address.is_empty() {
                self.free(at)?
            } else {
                req.address.clone()
            };
            if next != s.address {
                let old = self.0.get(&next).cloned().unwrap_or_default();
                check(
                    !self.held(&next, id)
                        && old.fingerprint.is_empty()
                        && (old.deadline <= at || old.held_by == id),
                )?;
                if req.mode == "auto" && !req.address.is_empty() {
                    check(old.held_by == id && next == s.previous_address)?;
                }
                s.previous_address = std::mem::replace(&mut s.address, next);
                self.0.insert(
                    s.previous_address.clone(),
                    Slot {
                        deadline: at + 120,
                        held_by: id.into(),
                        ..Default::default()
                    },
                );
            }
            s.fixed_address = req.mode == "static";
            s.keep_next = !s.fixed_address;
            s.last_change = req.change;
            s.last_request.clear();
            self.0.insert(s.address.clone(), s.clone());
        }
        Ok(json!({"Address":s.address,"Mode":s.mode(),"Change":s.last_change}))
    }
}
