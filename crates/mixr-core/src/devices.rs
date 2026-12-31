use super::*;
use anyhow::{Result, ensure};
use serde::Serialize;
use std::{
    collections::HashSet,
    net::SocketAddrV4,
    time::{Duration, Instant},
};
#[derive(Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Membership {
    pub network: String,
    pub secret: String,
    pub server: String,
}
impl Membership {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            !self.network.trim().is_empty()
                && self.network.len() <= 128
                && (32..=128).contains(&self.secret.len())
                && !self.secret.trim().is_empty(),
            "私网名称或密钥无效"
        );
        ensure!(
            self.server.parse::<SocketAddrV4>()?.port() != 0,
            "云入口端口无效"
        );
        Ok(())
    }
}
#[derive(Clone, Serialize, Deserialize, PartialEq, Debug)]
#[serde(default, rename_all = "PascalCase")]
pub struct Device {
    pub name: String,
    pub address: String,
    #[serde(deserialize_with = "nullable")]
    pub fingerprint: String,
    pub automatic_name: bool,
    pub fps: i32,
    pub bitrate: i32,
    #[serde(deserialize_with = "audio_layout")]
    pub audio: String,
    pub hdr: bool,
    pub yuv444: bool,
    pub keyboard_enabled: bool,
    pub clipboard_enabled: bool,
    pub audio_enabled: bool,
    pub gamepad_enabled: bool,
    pub remote_pointer: bool,
    pub hide_metrics: bool,
    pub last_used: Option<String>,
}
fn audio_layout<'de, D: Deserializer<'de>>(d: D) -> Result<String, D::Error> {
    let value = String::deserialize(d)?;
    Ok(match value.as_str() {
        "5.1-surround" => "5.1".into(),
        "7.1-surround" => "7.1".into(),
        _ => value,
    })
}
impl Default for Device {
    fn default() -> Self {
        Self {
            name: String::new(),
            address: String::new(),
            fingerprint: String::new(),
            automatic_name: false,
            fps: 60,
            bitrate: 20000,
            audio: "stereo".into(),
            hdr: false,
            yuv444: false,
            keyboard_enabled: true,
            clipboard_enabled: true,
            audio_enabled: true,
            gamepad_enabled: true,
            remote_pointer: false,
            hide_metrics: false,
            last_used: None,
        }
    }
}
impl Device {
    /// Initial client switches. The host can independently revoke any capability.
    pub fn enabled(&self) -> i32 {
        rights::DISPLAY
            | (i32::from(self.keyboard_enabled) * rights::KEYBOARD)
            | (i32::from(self.clipboard_enabled) * rights::CLIPBOARD)
            | (i32::from(self.audio_enabled) * rights::AUDIO)
            | (i32::from(self.gamepad_enabled) * rights::GAMEPAD)
    }
}
#[derive(Clone, Default, Serialize, Deserialize, PartialEq, Debug)]
#[serde(rename_all = "PascalCase", default)]
pub struct RemovedDevice {
    pub address: String,
    #[serde(deserialize_with = "nullable")]
    pub fingerprint: String,
}
#[derive(Clone, Serialize, Deserialize, PartialEq)]
#[serde(default, rename_all = "PascalCase")]
pub struct Profile {
    pub local_address: String,
    pub local_name: String,
    pub membership: Option<Membership>,
    pub block_incoming: bool,
    pub dark_mode: bool,
    pub english: bool,
    pub lock_on_leave: bool,
    pub devices: Vec<Device>,
    pub removed_devices: Vec<RemovedDevice>,
}
impl Default for Profile {
    fn default() -> Self {
        Self {
            local_address: "10.77.84.2".into(),
            local_name: std::env::var("COMPUTERNAME").unwrap_or("MIXR".into()),
            membership: None,
            block_incoming: false,
            dark_mode: false,
            english: false,
            lock_on_leave: false,
            devices: vec![],
            removed_devices: vec![],
        }
    }
}
impl Profile {
    pub fn validate(&self) -> Result<()> {
        ensure!(
            valid_address(&self.local_address)
                && !self.local_name.trim().is_empty()
                && self.local_name.encode_utf16().count() <= 63,
            "本机名称或地址无效"
        );
        if let Some(m) = &self.membership {
            m.validate()?
        }
        ensure!(
            self.devices.len() <= 253 && self.removed_devices.len() <= 4096,
            "设备数量超出限制"
        );
        let mut seen = HashSet::from([&self.local_address]);
        for d in &self.devices {
            ensure!(
                valid_address(&d.address)
                    && seen.insert(&d.address)
                    && !d.name.trim().is_empty()
                    && d.name.encode_utf16().count() <= 64
                    && (d.fingerprint.is_empty() || fingerprint(&d.fingerprint)),
                "设备记录无效"
            );
        }
        let mut keys = HashSet::new();
        for d in &self.removed_devices {
            ensure!(
                valid_address(&d.address)
                    && if d.fingerprint.is_empty() {
                        keys.insert(d.address.clone())
                    } else {
                        fingerprint(&d.fingerprint)
                            && keys.insert(d.fingerprint.to_ascii_uppercase())
                    },
                "删除记录无效"
            );
        }
        Ok(())
    }
    pub fn remove(&mut self, addr: &str) -> Result<()> {
        let i = self
            .devices
            .iter()
            .position(|d| d.address == addr && d.address != self.local_address)
            .ok_or_else(|| anyhow::anyhow!("设备已变更"))?;
        ensure!(self.removed_devices.len() < 4096, "已删除列表已满");
        let d = self.devices.remove(i);
        self.removed_devices.push(RemovedDevice {
            address: d.address,
            fingerprint: d.fingerprint,
        });
        Ok(())
    }
}
#[derive(Clone, Serialize, Deserialize, Default, Debug, PartialEq)]
#[serde(default, rename_all = "PascalCase")]
pub struct Peer {
    pub address: String,
    pub fingerprint: String,
    #[serde(deserialize_with = "nullable")]
    pub name: String,
    #[serde(deserialize_with = "nullable")]
    pub previous_address: String,
    #[serde(deserialize_with = "nullable")]
    pub address_mode: String,
    #[serde(deserialize_with = "nullable")]
    pub address_change: String,
    pub managed: bool,
}
impl Peer {
    pub fn matches(&self, a: &str, f: &str) -> bool {
        self.address == a && !f.is_empty() && self.fingerprint.eq_ignore_ascii_case(f)
    }
}
#[derive(Clone, Serialize, Deserialize, Default, Debug)]
#[serde(default, rename_all = "camelCase")]
pub struct Route {
    pub address: String,
    #[serde(deserialize_with = "nullable")]
    pub hostname: String,
    pub path: String,
    pub latency_ms: Option<f64>,
    pub loss: Option<f64>,
    #[serde(deserialize_with = "nullable")]
    pub next_hop: String,
    pub hops: i32,
    pub first_hop_ms: Option<f64>,
}
#[derive(Clone, Serialize, Deserialize, Default, Debug)]
#[serde(default)]
pub struct Status {
    pub address: String,
    pub state: String,
    #[serde(deserialize_with = "nullable")]
    pub message: String,
    #[serde(deserialize_with = "nullable")]
    pub routes: Vec<Route>,
}
impl Status {
    pub fn ready(&self) -> bool {
        matches!(self.state.as_str(), "ready" | "online")
            && self.message.is_empty()
            && valid_address(&self.address)
    }
}
#[derive(Default)]
pub struct Directory {
    peers: Vec<Peer>,
    expires: Option<Instant>,
    local: String,
}
fn clean(raw: &str, a: &str) -> String {
    let name: String = raw.chars().filter(|c| !c.is_control()).take(63).collect();
    if name.trim().is_empty() {
        a.into()
    } else {
        name.trim().into()
    }
}
impl Directory {
    pub fn clear(&mut self) {
        *self = Self::default()
    }
    pub fn replace(
        &mut self,
        local: &str,
        id: &str,
        mut peers: Vec<Peer>,
        now: Instant,
    ) -> Result<()> {
        self.clear();
        let mut addresses = HashSet::new();
        let mut ids = HashSet::new();
        ensure!(
            peers.len() <= 253 && peers.iter().any(|p| p.matches(local, id)),
            "名册缺少本机身份"
        );
        for p in &mut peers {
            p.fingerprint.make_ascii_uppercase();
            ensure!(
                valid_address(&p.address)
                    && fingerprint(&p.fingerprint)
                    && addresses.insert(p.address.clone())
                    && ids.insert(p.fingerprint.clone()),
                "名册地址或证书重复或无效"
            );
        }
        self.local = local.into();
        self.peers = peers;
        self.expires = Some(now + Duration::from_secs(60));
        Ok(())
    }
    pub fn members(&self, now: Instant) -> &[Peer] {
        if self.expires.is_some_and(|t| now < t) {
            &self.peers
        } else {
            &[]
        }
    }
    pub fn find(&self, addr: &str) -> Option<&Peer> {
        self.members(Instant::now())
            .iter()
            .find(|p| p.address == addr && p.address != self.local)
    }
    pub fn merge(&self, profile: &mut Profile, routes: &[Route]) -> bool {
        let members = self.members(Instant::now());
        if members.is_empty() {
            return false;
        }
        let mut old = profile.devices.clone();
        let mut next = vec![];
        let mut changed = profile.local_address != self.local;
        let mut used = HashSet::from([self.local.clone()]);
        let skip: HashSet<_> = profile
            .removed_devices
            .iter()
            .map(|r| r.address.clone())
            .collect();
        for p in members.iter().filter(|p| p.address != self.local) {
            used.insert(p.address.clone());
            if let Some(r) = profile
                .removed_devices
                .iter_mut()
                .find(|r| r.fingerprint.eq_ignore_ascii_case(&p.fingerprint))
            {
                changed |= r.address != p.address;
                r.address = p.address.clone();
                continue;
            }
            let i = old
                .iter()
                .position(|d| d.fingerprint.eq_ignore_ascii_case(&p.fingerprint))
                .or_else(|| {
                    old.iter()
                        .position(|d| d.fingerprint.is_empty() && d.address == p.previous_address)
                })
                .or_else(|| {
                    old.iter()
                        .position(|d| d.fingerprint.is_empty() && d.address == p.address)
                });
            let mut d = i.map(|i| old.remove(i)).unwrap_or(Device {
                automatic_name: true,
                ..Default::default()
            });
            d.address = p.address.clone();
            d.fingerprint = p.fingerprint.clone();
            if d.automatic_name {
                d.name = clean(&p.name, &p.address)
            }
            next.push(d)
        }
        for r in routes {
            if next.len() >= 253
                || !valid_address(&r.address)
                || skip.contains(&r.address)
                || members.iter().any(|p| p.previous_address == r.address)
                || !used.insert(r.address.clone())
            {
                continue;
            }
            next.push(
                old.iter()
                    .find(|d| d.fingerprint.is_empty() && d.address == r.address)
                    .cloned()
                    .unwrap_or_else(|| Device {
                        name: clean(&r.hostname, &r.address),
                        address: r.address.clone(),
                        automatic_name: true,
                        ..Default::default()
                    }),
            );
        }
        for d in old {
            if next.len() < 253
                && !d.automatic_name
                && d.fingerprint.is_empty()
                && !skip.contains(&d.address)
                && used.insert(d.address.clone())
            {
                next.push(d)
            }
        }
        changed |= next != profile.devices;
        profile.local_address = self.local.clone();
        profile.devices = next;
        changed
    }
    pub fn mesh(&self, s: &Status, age_ms: u64) -> Result<String> {
        use base64::Engine;
        use serde_json::json;
        use sha2::{Digest, Sha256};
        let all = self.members(Instant::now());
        ensure!(
            age_ms <= 12000 && s.ready() && s.address == self.local && !all.is_empty(),
            "网络信息过期"
        );
        let mut ids = all
            .iter()
            .map(|p| format!("{}:{}", p.address, p.fingerprint))
            .collect::<Vec<_>>();
        ids.sort();
        let stamp =
            base64::engine::general_purpose::STANDARD.encode(Sha256::digest(ids.join("\n")));
        let gateway = format!("{}.1", self.local.rsplit_once('.').unwrap().0);
        let allowed =
            |ip: &str| ip == gateway || (same_subnet(&self.local, ip) && self.find(ip).is_some());
        let mut seen = HashSet::new();
        let mut arcs = vec![];
        for r in &s.routes {
            if !allowed(&r.address) || !seen.insert(&r.address) {
                continue;
            }
            let direct = r.path == "direct"
                && r.hops == 1
                && (r.next_hop.is_empty() || r.next_hop == r.address);
            let relay = r.path == "relay" && (2..=253).contains(&r.hops) && r.address != r.next_hop;
            let via = (relay && allowed(&r.next_hop)).then_some(&r.next_hop);
            let ms = if direct {
                r.latency_ms
            } else {
                r.first_hop_ms.filter(|_| via.is_some())
            };
            let us = ms
                .filter(|x| *x > 0. && *x <= 60000.)
                .map_or(0, |x| (x * 1000.).round().max(1.) as i32);
            let loss = r
                .loss
                .filter(|x| direct && (0.0..=1.0).contains(x))
                .map_or(-1, |x| (x * 1e6).round() as i32);
            arcs.push(json!({"To":r.address,"Via":via,"Hops":if direct{1}else if relay{r.hops}else{0},"Us":us,"LossPpm":loss}));
        }
        Ok(json!({"From":self.local,"Roster":stamp,"AgeMs":age_ms,"Arcs":arcs}).to_string())
    }
}
