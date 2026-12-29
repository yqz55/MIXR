//! Revisioned whole-network plans. A new prefix is committed only after the
//! relay reports healthy listeners on that prefix through the private socket.
use super::registry::*;
use Error::*;
use mixr_auth::{available, digest, valid_ip, valid_prefix};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
};

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields, default)]
pub struct Member {
    #[serde(rename = "ID")]
    id: String,
    host: i32,
    managed: bool,
}
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", deny_unknown_fields, default)]
pub struct Change {
    pub action: String,
    expected: String,
    prefix: String,
    #[serde(deserialize_with = "nullable_members")]
    members: Vec<Member>,
    pub confirm: String,
}
fn nullable_members<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Vec<Member>, D::Error> {
    Ok(Option::<Vec<Member>>::deserialize(d)?.unwrap_or_default())
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Pending {
    request: Change,
    pub until: i64,
    actor: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Saved {
    prefix: String,
    members: Vec<Member>,
    fixed: BTreeMap<String, bool>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "PascalCase", default)]
pub struct Plan {
    pub operator: String,
    pub revision: i64,
    pub prefix: String,
    pub pending: Option<Pending>,
    previous: Option<Saved>,
    receipt: String,
}
impl Default for Plan {
    fn default() -> Self {
        Self {
            operator: String::new(),
            revision: 0,
            prefix: DEFAULT_PREFIX.into(),
            pending: None,
            previous: None,
            receipt: String::new(),
        }
    }
}
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "PascalCase", deny_unknown_fields)]
pub struct Sync {
    applied: String,
    issue: String,
}
#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct Condition<'a> {
    #[serde(rename = "ID")]
    id: &'a str,
    address: &'a str,
    mode: &'a str,
    managed: bool,
    planner: bool,
    deadline: i64,
}
fn hash(v: &impl Serialize) -> String {
    digest(&serde_json::to_vec(v).expect("ASCII plan fields"))
}

static LIVE: Mutex<Option<(String, i64)>> = Mutex::new(None);
fn live(prefix: &str, at: i64) -> bool {
    LIVE.lock()
        .unwrap()
        .as_ref()
        .is_some_and(|(active, seen)| active == prefix && (0..12).contains(&(at - seen)))
}
#[cfg(any(unix, test))]
pub fn mark_live(active: String, at: i64) {
    *LIVE.lock().unwrap() = Some((active, at));
}

impl Registry {
    pub fn operator(&self, id: &str) -> Result<()> {
        authorized(self.plan().operator == id)?;
        self.member(id)?;
        Ok(())
    }
    pub fn set_operator(&mut self, id: &str) -> Result<()> {
        let mut p = self.plan();
        if id == "off" {
            p.operator.clear()
        } else {
            self.member(id)?;
            p.operator = id.into()
        }
        p.pending = None;
        self.set_plan(p);
        Ok(())
    }
    fn members(&self) -> Vec<Member> {
        let mut members: Vec<_> = self
            .0
            .values()
            .filter(|s| !s.fingerprint.is_empty())
            .map(|s| Member {
                id: s.fingerprint.clone(),
                host: s
                    .address
                    .rsplit('.')
                    .next()
                    .unwrap()
                    .parse()
                    .expect("verified member"),
                managed: s.managed,
            })
            .collect();
        members.sort_by_key(|m| m.host);
        members
    }
    fn revision(&self, at: i64) -> String {
        let mut state = BTreeMap::new();
        for (ip, s) in &self.0 {
            if !self.owns(ip) || s.fingerprint.is_empty() && s.deadline <= at {
                continue;
            }
            state.insert(
                ip,
                Condition {
                    id: &s.fingerprint,
                    address: ip,
                    mode: s.mode(),
                    managed: s.managed,
                    planner: s.planner,
                    deadline: s.deadline,
                },
            );
        }
        hash(&(self.plan().revision, self.prefix(), state))
    }
    pub fn view(&self, at: i64) -> Value {
        let p = self.plan();
        let rows: Vec<_> = self
            .members()
            .into_iter()
            .map(|m| {
                let ip = format!("{}.{}", p.prefix, m.host);
                let s = &self.0[&ip];
                json!({"ID":m.id,"Host":m.host,"Managed":m.managed,"Name":s.name,"Current":ip,
            "Applied":s.applied,"Mode":s.mode(),"Planner":s.planner,"Issue":s.apply_issue,
            "Pending":s.plan_change,"Assignable":!s.lease_key.is_empty()})
            })
            .collect();
        let pending = p.pending.as_ref().filter(|q| q.until > at);
        json!({"Prefix":p.prefix,"Expected":self.revision(at),"Receipt":p.receipt,"Revision":p.revision,
            "Members":rows,"CanRollback":p.previous.is_some(),"RelayReady":live(&p.prefix,at),"Preview":null,
            "PendingPrefix":pending.map(|s|s.request.prefix.as_str()).unwrap_or_default(),
            "PendingUntil":pending.map(|s|s.until).unwrap_or_default(),
            "PendingConfirm":pending.map(|s|s.request.confirm.as_str()).unwrap_or_default()})
    }
    fn validate_change(&self, c: &mut Change, at: i64, gate: bool) -> Result<()> {
        let p = self.plan();
        check(c.expected == self.revision(at))?;
        let undo = c.action == "rollback";
        if undo {
            let old = p.previous.as_ref().ok_or(Conflict)?;
            c.prefix = old.prefix.clone();
            c.members = old.members.clone();
        } else {
            require(c.action == "apply")?;
        }
        require(valid_prefix(&c.prefix) && (1..=253).contains(&c.members.len()))?;
        let different = c.prefix != p.prefix;
        if different {
            if gate && (!live(&p.prefix, at) || !available(&c.prefix)) {
                return Err(NotPrepared);
            }
            check(!self.0.iter().any(|(ip, s)| {
                self.owns(ip)
                    && s.fingerprint.is_empty()
                    && !s.ticket_hash.is_empty()
                    && s.deadline > at
            }))?;
        }
        let mut by_id: BTreeMap<_, _> = self
            .0
            .values()
            .filter(|s| !s.fingerprint.is_empty())
            .map(|s| (&s.fingerprint, s))
            .collect();
        check(by_id.len() == c.members.len())?;
        let mut hosts = BTreeSet::new();
        let mut modified = false;
        for m in &mut c.members {
            let s = by_id.remove(&m.id).ok_or(Conflict)?;
            require((2..=254).contains(&m.host))?;
            check(hosts.insert(m.host))?;
            if different && !s.planner {
                return Err(NotPrepared);
            }
            let next = format!("{}.{}", c.prefix, m.host);
            if next != s.address {
                check(
                    !self.held(&next, &m.id)
                        && self.0.get(&next).is_none_or(|other| {
                            other.fingerprint.is_empty()
                                && (other.deadline <= at || other.held_by == m.id)
                        }),
                )?;
                if !undo {
                    m.managed = true;
                }
            }
            if !s.planner && s.lease_key.is_empty() && (next != s.address || s.managed != m.managed)
            {
                return Err(NotPrepared);
            }
            check(undo || !s.managed || m.managed || !s.plan_change)?;
            modified |= next != s.address
                || s.managed != m.managed
                || undo
                    && p.previous
                        .as_ref()
                        .and_then(|v| v.fixed.get(&m.id))
                        .copied()
                        != Some(s.fixed_address);
        }
        require(modified)
    }
    fn activate(&mut self, mut c: Change, at: i64) -> Result<()> {
        check(hex(&c.confirm, 64))?;
        self.validate_change(&mut c, at, false)?;
        let mut p = self.plan();
        let old = Saved {
            prefix: p.prefix.clone(),
            members: self.members(),
            fixed: self
                .0
                .values()
                .filter(|s| !s.fingerprint.is_empty())
                .map(|s| (s.fingerprint.clone(), s.fixed_address))
                .collect(),
        };
        self.0
            .retain(|_, s| !s.fingerprint.is_empty() || s.address.is_empty() || s.deadline > at);
        let index: BTreeMap<_, _> = self
            .0
            .values()
            .filter(|s| !s.fingerprint.is_empty())
            .map(|s| (s.fingerprint.clone(), s.clone()))
            .collect();
        for m in &c.members {
            let mut s = index[&m.id].clone();
            let next = format!("{}.{}", c.prefix, m.host);
            let fixed = if c.action == "rollback" {
                p.previous
                    .as_ref()
                    .and_then(|v| v.fixed.get(&m.id))
                    .copied()
                    .unwrap_or(false)
            } else {
                m.managed || (!s.managed && s.fixed_address)
            };
            if next == s.address && m.managed == s.managed && s.fixed_address == fixed {
                continue;
            }
            s.plan_change = next != s.address;
            if s.plan_change {
                self.0.insert(
                    s.address.clone(),
                    Slot {
                        deadline: at + 120,
                        held_by: m.id.clone(),
                        until_ack: true,
                        ..Default::default()
                    },
                );
                if s.applied.is_empty() && !s.planner {
                    s.applied = s.address.clone()
                }
                s.previous_address = std::mem::replace(&mut s.address, next.clone());
            }
            s.fixed_address = fixed;
            s.managed = m.managed;
            s.keep_next = !fixed;
            s.last_change = c.confirm[..32].into();
            s.last_request.clear();
            s.apply_issue.clear();
            self.0.insert(next, s);
        }
        p.pending = None;
        p.receipt = c.confirm;
        p.prefix = c.prefix;
        p.revision += 1;
        p.previous = Some(old);
        self.set_plan(p);
        self.verify()
    }
    pub fn change(&mut self, id: &str, mut c: Change, at: i64) -> Result<Value> {
        self.operator(id)?;
        let mut p = self.plan();
        if c.action == "cancel" {
            check(
                p.pending.as_ref().is_some_and(|q| {
                    q.actor == id && q.until > at && q.request.confirm == c.confirm
                }),
            )?;
            p.pending = None;
            self.set_plan(p);
            return Ok(self.view(at));
        }
        let supplied = std::mem::take(&mut c.confirm);
        if !supplied.is_empty() {
            check(hash(&("mixr/plan/v1", id, &c)) == supplied)?;
            if p.receipt == supplied
                || p.pending
                    .as_ref()
                    .is_some_and(|q| q.until > at && q.request.confirm == supplied)
            {
                return Ok(self.view(at));
            }
        }
        check(!self.migrating(at))?;
        self.validate_change(&mut c, at, true)?;
        c.confirm = hash(&("mixr/plan/v1", id, &c));
        if supplied.is_empty() {
            let mut v = self.view(at);
            v["Preview"] = json!(c);
            return Ok(v);
        }
        check(supplied == c.confirm)?;
        if c.prefix != p.prefix {
            p.pending = Some(Pending {
                request: c,
                actor: id.into(),
                until: at + 90,
            });
            self.set_plan(p);
        } else {
            self.activate(c, at)?
        }
        Ok(self.view(at))
    }
    pub fn sync(&mut self, key: &str, q: Sync) -> Result<Value> {
        require(
            (q.applied.is_empty() || valid_ip(&q.applied))
                && matches!(q.issue.as_str(), "" | "overlap" | "adapter" | "firewall"),
        )?;
        let mut s = self.lease_member(key)?;
        if s.address == q.applied && q.issue.is_empty() {
            if s.plan_change {
                for old in self.0.values_mut().filter(|v| v.held_by == s.fingerprint) {
                    old.until_ack = false;
                }
            }
            s.applied = q.applied;
            s.plan_change = false;
            s.apply_issue.clear();
        } else if s.plan_change && !q.issue.is_empty() {
            s.apply_issue = q.issue
        }
        let reply = json!({"Address":s.address,"Pending":s.plan_change});
        self.0.insert(s.address.clone(), s);
        Ok(reply)
    }
    #[cfg(any(unix, test))]
    pub fn relay(&mut self, active: &str, at: i64) -> String {
        let mut p = self.plan();
        let Some(staged) = p.pending.take() else {
            return p.prefix;
        };
        let target = staged.request.prefix.clone();
        if staged.until > at
            && self.operator(&staged.actor).is_ok()
            && (active != target || self.activate(staged.request, at).is_ok())
        {
            return target;
        }
        let old = p.prefix.clone();
        self.set_plan(p);
        old
    }
}
