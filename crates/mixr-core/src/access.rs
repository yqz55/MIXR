use super::*;
use anyhow::{Result, ensure};
use serde::Serialize;
use std::{
    collections::HashMap,
    io::{Read, Write},
    time::{Duration, Instant},
};
pub fn valid_app(s: &str) -> bool {
    !s.trim().is_empty() && s.encode_utf16().count() <= 128 && !s.chars().any(char::is_control)
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(i32)]
pub enum Kind {
    #[default]
    Desktop = 1,
    Playback = 2,
    Files = 3,
}
impl Kind {
    pub fn action(self) -> &'static str {
        match self {
            Self::Desktop => "mixr-desktop",
            Self::Files => "mixr-files",
            Self::Playback => "mixr-playback",
        }
    }
    pub fn from_action(a: &str) -> Option<Self> {
        [Self::Desktop, Self::Files, Self::Playback]
            .into_iter()
            .find(|k| k.action() == a)
    }
}
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default, rename_all = "PascalCase")]
pub struct Open {
    pub version: i32,
    pub rights: i32,
    pub token: String,
    pub kind: i32,
    #[serde(deserialize_with = "nullable")]
    pub application: String,
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    pub kbps: i32,
    pub channels: i32,
    pub quality: i32,
    pub hdr: bool,
    pub full: bool,
    pub remote_pointer: bool,
}
impl Open {
    pub fn new(kind: Kind, token: String, d: &Device) -> Result<Self> {
        let mut o = Self {
            kind: kind as i32,
            version: 1,
            token,
            ..Default::default()
        };
        if kind != Kind::Files {
            o.channels = 2;
            o.rights = 7;
            o.remote_pointer = d.remote_pointer;
            o.quality = d.quality()
        }
        if kind == Kind::Playback {
            let (w, h) = d
                .resolution
                .split_once('x')
                .ok_or_else(|| anyhow::anyhow!("分辨率无效"))?;
            o.width = w.parse()?;
            o.height = h.parse()?;
            o.rights = 5;
            o.application = d.app.clone();
            o.quality = 0;
            o.fps = d.fps;
            o.kbps = d.bitrate;
            o.channels = match d.audio.as_str() {
                "5.1" => 6,
                "7.1" => 8,
                _ => 2,
            };
            o.hdr = d.hdr;
            o.full = d.yuv444;
        }
        o.check()?;
        Ok(o)
    }
    pub fn check(&self) -> Result<Kind> {
        ensure!(
            self.version == 1 && self.token.len() == 44 && (0..=7).contains(&self.rights),
            "会话参数无效"
        );
        ensure!(
            self.kind == 2 || self.application.is_empty(),
            "当前会话不能启动应用"
        );
        if self.kind == 3 {
            ensure!(self.rights == 0, "文件通道不能请求输入权限");
            return Ok(Kind::Files);
        }
        ensure!(matches!(self.channels, 2 | 6 | 8), "声道无效");
        if self.kind == 1 {
            ensure!(!self.hdr && valid_quality(self.quality), "远控画质无效");
            return Ok(Kind::Desktop);
        }
        ensure!(
            self.kind == 2
                && self.rights & 2 == 0
                && valid_app(&self.application)
                && (160..=16384).contains(&self.width)
                && (120..=16384).contains(&self.height)
                && self.width * self.height <= 8192 * 4320
                && (1..=240).contains(&self.fps)
                && (500..=500000).contains(&self.kbps),
            "串流参数无效"
        );
        Ok(Kind::Playback)
    }
}
pub fn valid_quality(q: i32) -> bool {
    matches!(q & 127, 1..=4) && matches!(q >> 8, 30 | 60 | 90 | 120)
}
pub struct Ticket {
    peer: Peer,
    kind: Kind,
    until: Instant,
}
#[derive(Default)]
pub struct Grants(HashMap<String, Ticket>);
impl Grants {
    pub fn issue(&mut self, p: &Peer, kind: Kind, now: Instant) -> Result<String> {
        self.0.retain(|_, v| v.until > now);
        ensure!(self.0.len() < 128, "待连接会话已满");
        let t = token()?;
        self.0.insert(
            t.clone(),
            Ticket {
                peer: p.clone(),
                kind,
                until: now + Duration::from_secs(60),
            },
        );
        Ok(t)
    }
    pub fn consume(&mut self, t: &str, p: &Peer, k: Kind, now: Instant) -> Result<()> {
        ensure!(
            self.0.get(t).is_some_and(|v| v.until > now
                && v.kind == k
                && v.peer.matches(&p.address, &p.fingerprint)),
            "会话授权已过期或身份不匹配"
        );
        self.0.remove(t);
        Ok(())
    }
    pub fn clear(&mut self) {
        self.0.clear()
    }
    pub fn prune(&mut self, dir: &Directory) {
        self.0.retain(|_, v| {
            dir.find(&v.peer.address)
                .is_some_and(|p| p.matches(&v.peer.address, &v.peer.fingerprint))
        })
    }
}
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "PascalCase")]
pub struct Versions {
    pub min: i32,
    pub max: i32,
}
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(rename_all = "PascalCase")]
pub struct Control {
    pub action: String,
    pub versions: Versions,
    pub data: Option<String>,
    pub error: Option<String>,
}
impl Control {
    pub fn new(action: &str, data: Option<String>) -> Self {
        Self {
            action: action.into(),
            versions: Versions { min: 1, max: 1 },
            data,
            error: None,
        }
    }
    pub fn write(&self, w: &mut impl Write) -> Result<()> {
        let b = serde_json::to_vec(self)?;
        ensure!(b.len() <= 65536, "控制消息过长");
        w.write_all(&(b.len() as u32).to_be_bytes())?;
        w.write_all(&b)?;
        w.flush()?;
        Ok(())
    }
    pub fn read(r: &mut impl Read) -> Result<Self> {
        let mut header = [0; 4];
        r.read_exact(&mut header)?;
        let n = u32::from_be_bytes(header);
        ensure!((1..=65536).contains(&n), "控制消息长度无效");
        let mut b = vec![0; n as usize];
        r.read_exact(&mut b)?;
        let m: Self = serde_json::from_slice(&b)?;
        ensure!(
            !m.action.is_empty() && m.versions.min == 1 && m.versions.max >= 1,
            "设备控制协议版本不兼容"
        );
        Ok(m)
    }
    pub fn response(self, action: &str) -> Result<String> {
        ensure!(
            self.action == action && self.versions.max == 1,
            "响应与请求不匹配"
        );
        if let Some(error) = self.error.filter(|s| !s.is_empty()) {
            anyhow::bail!("{error}")
        }
        Ok(self.data.unwrap_or_default())
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn p(i: u8, c: char) -> Peer {
        Peer {
            address: format!("10.77.84.{i}"),
            fingerprint: c.to_string().repeat(64),
            name: format!("host-{c}"),
            ..Default::default()
        }
    }
    #[test]
    fn private_ranges() {
        for a in ["10.0.0.2", "172.31.255.254", "192.168.70.200"] {
            assert!(valid_address(a))
        }
        for a in [
            "127.0.0.1",
            "01.2.3.4",
            "10.0.0.1",
            "10.0.0.255",
            "172.32.0.4",
            "::1",
        ] {
            assert!(!valid_address(a))
        }
    }
    #[test]
    fn grants_bind_purpose_address_key_and_expiry() {
        let mut g = Grants::default();
        let now = Instant::now();
        let a = p(2, 'A');
        let t = g.issue(&a, Kind::Files, now).unwrap();
        for b in [p(2, 'B'), p(3, 'A')] {
            assert!(g.consume(&t, &b, Kind::Files, now).is_err())
        }
        assert!(g.consume(&t, &a, Kind::Desktop, now).is_err());
        g.consume(&t, &a, Kind::Files, now).unwrap();
        assert!(g.consume(&t, &a, Kind::Files, now).is_err());
        let t = g.issue(&a, Kind::Desktop, now).unwrap();
        assert!(
            g.consume(&t, &a, Kind::Desktop, now + Duration::from_secs(60))
                .is_err()
        );
    }
    #[test]
    fn alias_follows_identity_and_hidden_host_can_still_authenticate() {
        let mut d = Directory::default();
        let now = Instant::now();
        let mut profile = Profile::default();
        let me = p(2, 'A');
        let mut roster = vec![me.clone(), p(3, 'B'), p(4, 'C')];
        d.replace(&me.address, &me.fingerprint, roster.clone(), now)
            .unwrap();
        d.merge(&mut profile, &[]);
        profile.devices[0].name = "别名".into();
        profile.devices[0].automatic_name = false;
        profile.remove("10.77.84.4").unwrap();
        roster[1] = p(4, 'B');
        roster[2] = p(3, 'C');
        d.replace(&me.address, &me.fingerprint, roster.clone(), now)
            .unwrap();
        d.merge(&mut profile, &[]);
        assert_eq!(profile.devices.len(), 1);
        assert_eq!(profile.devices[0].address, "10.77.84.4");
        assert_eq!(profile.devices[0].name, "别名");
        assert!(d.find("10.77.84.3").is_some());
        assert!(d.members(now + Duration::from_secs(60)).is_empty());
        roster.push(p(5, 'c'));
        assert!(
            d.replace(&me.address, &me.fingerprint, roster, now)
                .is_err()
        );
        assert!(d.members(now).is_empty())
    }
    #[test]
    fn rejects_invalid_control_and_cross_channel_rights() {
        let mut c = Control::new("mixr-status", None);
        let mut b = vec![];
        c.write(&mut b).unwrap();
        Control::read(&mut b.as_slice())
            .unwrap()
            .response("mixr-status")
            .unwrap();
        c.versions.min = 2;
        b.clear();
        c.write(&mut b).unwrap();
        assert!(Control::read(&mut b.as_slice()).is_err());
        assert!(Control::read(&mut &[0, 1, 0, 1][..]).is_err());
        let mut o = Open::new(Kind::Files, token().unwrap(), &Device::default()).unwrap();
        o.rights = 1;
        assert!(o.check().is_err());
        o.rights = 0;
        o.application = "Desktop".into();
        assert!(o.check().is_err())
    }
}
