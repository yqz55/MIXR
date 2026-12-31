use super::*;
use anyhow::{Result, ensure};
use serde::Serialize;
use std::{
    collections::HashMap,
    io::{Read, Write},
    time::{Duration, Instant},
};
pub const BITRATE_KBPS: std::ops::RangeInclusive<i32> = 500..=500_000;

pub mod rights {
    pub const KEYBOARD: i32 = 1; // Includes mouse input.
    pub const CLIPBOARD: i32 = 2;
    pub const AUDIO: i32 = 4;
    pub const GAMEPAD: i32 = 8;
    pub const DISPLAY: i32 = 16;
    pub const ALL: i32 = KEYBOARD | CLIPBOARD | AUDIO | GAMEPAD | DISPLAY;
}
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
#[repr(i32)]
pub enum Kind {
    // Wire value 1 is retired. Never reinterpret a v1 desktop ticket.
    #[default]
    Playback = 2,
    Files = 3,
}
impl Kind {
    pub fn action(self) -> &'static str {
        match self {
            Self::Files => "mixr-files",
            Self::Playback => "mixr-stream-v2",
        }
    }
    pub fn from_action(a: &str) -> Option<Self> {
        [Self::Files, Self::Playback]
            .into_iter()
            .find(|k| k.action() == a)
    }
}
#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(deny_unknown_fields, rename_all = "PascalCase")]
pub struct Open {
    pub version: i32,
    /// Capabilities requested from the host, before applying client switches.
    pub rights: i32,
    pub enabled: i32,
    pub token: String,
    /// An independent display grant, in addition to the one-use session ticket.
    /// Omit the field entirely on ordinary v2 sessions for older hosts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub extension: Option<String>,
    pub kind: i32,
    /// v2 retains these fields for older peers. New requests use 0 × 0
    /// to encode the selected display at its current size.
    pub width: i32,
    pub height: i32,
    pub fps: i32,
    pub kbps: i32,
    pub adaptive_bitrate: bool,
    pub channels: i32,
    pub hdr: bool,
    pub full: bool,
    pub remote_pointer: bool,
}
impl Open {
    pub fn new(kind: Kind, token: String, d: &Device) -> Result<Self> {
        let mut o = Self {
            kind: kind as i32,
            version: 2,
            token,
            ..Default::default()
        };
        if kind == Kind::Playback {
            o.rights = rights::ALL;
            o.enabled = d.enabled();
            o.remote_pointer = d.remote_pointer;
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
        ensure!(self.version == 2 && self.token.len() == 44, "会话参数无效");
        ensure!(
            self.rights & !rights::ALL == 0 && self.enabled & !self.rights == 0,
            "会话权限无效"
        );
        if self.kind == Kind::Files as i32 {
            ensure!(
                self.rights == 0
                    && self.extension.is_none()
                    && self.width == 0
                    && self.height == 0
                    && self.fps == 0
                    && self.kbps == 0
                    && !self.adaptive_bitrate
                    && self.channels == 0
                    && !self.hdr
                    && !self.full
                    && !self.remote_pointer,
                "文件通道不能请求串流功能"
            );
            return Ok(Kind::Files);
        }
        ensure!(matches!(self.channels, 2 | 6 | 8), "声道无效");
        if let Some(token) = &self.extension {
            ensure!(
                token.len() == 44 && self.rights & rights::DISPLAY != 0,
                "扩展显示器授权无效"
            );
        }
        ensure!(
            self.kind == Kind::Playback as i32
                && ((self.width == 0 && self.height == 0)
                    || ((160..=16384).contains(&self.width)
                        && (120..=16384).contains(&self.height)
                        && self.width * self.height <= 8192 * 4320))
                && (1..=240).contains(&self.fps)
                && BITRATE_KBPS.contains(&self.kbps),
            "串流参数无效"
        );
        Ok(Kind::Playback)
    }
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
        assert!(g.consume(&t, &a, Kind::Playback, now).is_err());
        g.consume(&t, &a, Kind::Files, now).unwrap();
        assert!(g.consume(&t, &a, Kind::Files, now).is_err());
        let t = g.issue(&a, Kind::Playback, now).unwrap();
        assert!(
            g.consume(&t, &a, Kind::Playback, now + Duration::from_secs(60))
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
        assert_eq!((o.rights, o.enabled), (0, 0));
        o.rights = 1;
        assert!(o.check().is_err());
        o.rights = 0;
        o.enabled = rights::AUDIO;
        assert!(o.check().is_err());
        o.enabled = 0;
        o.fps = 60;
        assert!(o.check().is_err())
    }
    #[test]
    fn display_grants_are_optional_and_only_valid_for_authorized_video() -> Result<()> {
        let mut open = Open::new(Kind::Playback, token()?, &Device::default())?;
        let ordinary = serde_json::to_value(&open)?;
        assert!(ordinary.get("Extension").is_none());
        assert!(
            serde_json::from_value::<Open>(ordinary)?
                .extension
                .is_none()
        );
        open.extension = Some("bad".into());
        assert!(open.check().is_err());
        open.extension = Some(token()?);
        assert_eq!(open.check()?, Kind::Playback);
        open.rights &= !rights::DISPLAY;
        open.enabled &= open.rights;
        assert!(open.check().is_err());
        let mut file = Open::new(Kind::Files, token()?, &Device::default())?;
        file.extension = Some(token()?);
        assert!(file.check().is_err());
        Ok(())
    }
    #[test]
    fn stream_settings_and_switches_survive_profile_upgrade() -> Result<()> {
        let mut d: Device = serde_json::from_str(
            r#"{"Resolution":"2560x1440","Fps":120,"Bitrate":35000,"Hdr":true,"Yuv444":true,
                "Audio":"7.1-surround","RemotePointer":true,"RemoteFps":30,"App":"Old"}"#,
        )?;
        let open = Open::new(Kind::default(), token()?, &d)?;
        assert_eq!(open.check()?, Kind::Playback);
        assert_eq!((open.version, open.rights, open.enabled), (2, 31, 31));
        assert_eq!((open.width, open.height), (0, 0));
        assert_eq!((open.fps, open.kbps, open.channels), (120, 35000, 8));
        assert!(open.hdr && open.full && open.remote_pointer);
        assert_eq!(d.audio, "7.1");
        d.audio_enabled = false;
        d.keyboard_enabled = false;
        let saved = serde_json::to_value(&d)?;
        assert!(saved.get("Resolution").is_none());
        assert!(saved.get("App").is_none() && saved.get("RemoteFps").is_none());
        let mut d: Device = serde_json::from_value(saved)?;
        let open = Open::new(Kind::Playback, token()?, &d)?;
        assert_eq!(open.rights, rights::ALL);
        assert_eq!(
            open.enabled,
            rights::DISPLAY | rights::CLIPBOARD | rights::GAMEPAD
        );
        d.gamepad_enabled = false;
        d.clipboard_enabled = false;
        assert_eq!(d.enabled(), rights::DISPLAY);
        Ok(())
    }
    #[test]
    fn native_resolution_must_use_zero_for_both_dimensions() -> Result<()> {
        let d = Device::default();
        let mut open = Open::new(Kind::Playback, token()?, &d)?;
        assert_eq!((open.width, open.height), (0, 0));
        open.width = 1920;
        assert!(open.check().is_err());
        open.width = 0;
        open.height = 1080;
        assert!(open.check().is_err());
        // Older v2 clients can still present a valid, now ignored, size.
        open.width = 1920;
        assert_eq!(open.check()?, Kind::Playback);
        Ok(())
    }
    #[test]
    fn session_open_rejects_retired_kinds_and_ungranted_switches() -> Result<()> {
        assert_eq!(Kind::from_action("mixr-stream-v2"), Some(Kind::Playback));
        assert_eq!(Kind::from_action("mixr-files"), Some(Kind::Files));
        let mut o = Open::new(Kind::Playback, token()?, &Device::default())?;
        let mut wire = serde_json::to_value(&o)?;
        wire["Application"] = serde_json::json!("Old");
        assert!(serde_json::from_value::<Open>(wire).is_err());
        o.version = 1;
        assert!(o.check().is_err());
        o.version = 2;
        o.kind = 1;
        assert!(o.check().is_err());
        o.kind = Kind::Playback as i32;
        o.rights = 32;
        o.enabled = 0;
        assert!(o.check().is_err());
        o.rights = rights::KEYBOARD;
        o.enabled = rights::GAMEPAD;
        assert!(o.check().is_err());
        Ok(())
    }
}
