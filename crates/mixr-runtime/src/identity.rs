use crate::vault;
use anyhow::{Context, Result, bail, ensure};
use base64::prelude::*;
use mixr_auth::digest;
pub use mixr_auth::{AUTHORITY, LEGACY_RELAY, RELAY};
use mixr_core::{Membership, Peer, Profile, valid_address};
use rsa::{
    RsaPrivateKey,
    pkcs1v15::{Signature, SigningKey},
    pkcs8::{DecodePrivateKey, EncodePrivateKey},
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::SocketAddr,
    path::Path,
    sync::Arc,
    time::Duration,
};
use x509_cert::{
    builder::{Builder, CertificateBuilder, Profile as Purpose},
    der::{Decode, Encode},
    ext::pkix::ExtendedKeyUsage,
    name::Name,
    spki::SubjectPublicKeyInfoOwned,
    time::Validity,
};
use zeroize::{Zeroize, Zeroizing};
#[derive(Serialize, Deserialize, Clone)]
#[serde(rename_all = "PascalCase")]
pub struct Identity {
    certificate: String,
    key: String,
}
impl Drop for Identity {
    fn drop(&mut self) {
        self.key.zeroize()
    }
}
impl Identity {
    pub fn create() -> Result<Self> {
        let private = RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048)?;
        let pubkey = SubjectPublicKeyInfoOwned::from_key(private.to_public_key())?;
        let key = BASE64_STANDARD.encode(private.to_pkcs8_der()?.as_bytes());
        let signer = SigningKey::<sha2::Sha256>::new(private);
        let serial = rand::random::<u64>().max(1);
        let subject: Name = format!("CN=MIXR-{serial:016X}").parse()?;
        let usage = Purpose::Leaf {
            issuer: subject.clone(),
            enable_key_agreement: false,
            enable_key_encipherment: true,
        };
        let mut builder = CertificateBuilder::new(
            usage,
            serial.into(),
            Validity::from_now(Duration::from_secs(3650 * 86400))?,
            subject,
            pubkey,
            &signer,
        )?;
        builder.add_extension(&ExtendedKeyUsage(vec![
            "1.3.6.1.5.5.7.3.1".parse()?,
            "1.3.6.1.5.5.7.3.2".parse()?,
        ]))?;
        let cert = builder.build::<Signature>()?.to_der()?;
        Ok(Self {
            certificate: BASE64_STANDARD.encode(cert),
            key,
        })
    }
    pub fn read(path: &Path) -> Result<Self> {
        let i: Self = vault::load(path)?;
        i.validate_pair()?;
        Ok(i)
    }
    fn validate_pair(&self) -> Result<()> {
        // The TLS provider can return Unknown for its key consistency check.
        // Check the public key ourselves before accepting a recovered identity.
        let leaf = x509_cert::Certificate::from_der(&self.der()?)?;
        let key = Zeroizing::new(self.key()?);
        let private = RsaPrivateKey::from_pkcs8_der(&key)?;
        let public = SubjectPublicKeyInfoOwned::from_key(private.to_public_key())?;
        let cert_key = leaf.tbs_certificate.subject_public_key_info;
        ensure!(
            cert_key.algorithm.oid == public.algorithm.oid
                && cert_key.subject_public_key == public.subject_public_key,
            "证书与私钥不匹配"
        );
        self.authority()?;
        Ok(())
    }
    pub fn get_or_create(path: &Path) -> Result<Self> {
        if path.try_exists()? {
            return Self::read(path);
        }
        let id = Self::create()?;
        id.authority()?;
        vault::save(path, &id)?;
        Ok(id)
    }
    pub fn fingerprint(&self) -> String {
        digest(&self.der().expect("validated identity"))
    }
    pub(crate) fn der(&self) -> Result<Vec<u8>> {
        Ok(BASE64_STANDARD.decode(&self.certificate)?)
    }
    pub(crate) fn key(&self) -> Result<Vec<u8>> {
        Ok(BASE64_STANDARD.decode(&self.key)?)
    }
    fn authority(&self) -> Result<rustls::ClientConfig> {
        mixr_auth::client(self.der()?, self.key()?)
    }
    pub fn server(&self) -> Result<rustls::ServerConfig> {
        mixr_auth::server(
            vec![self.der()?.into()],
            rustls::pki_types::PrivateKeyDer::Pkcs8(self.key()?.into()),
        )
    }
    pub fn client(&self, peer: &Peer) -> Result<rustls::ClientConfig> {
        mixr_auth::peer_client(self.der()?, self.key()?, peer.fingerprint.clone())
    }
    pub fn roster(&self) -> Result<Vec<Peer>> {
        let rows: Vec<Peer> = self.request("roster", None)?;
        ensure!(
            rows.len() <= 253
                && rows.iter().all(|p| !p.name.trim().is_empty()
                    && p.name.encode_utf16().count() <= 63
                    && !p.name.chars().any(char::is_control)),
            "名册无效"
        );
        Ok(rows)
    }
    pub fn address(&self, p: &Peer, address: Option<String>) -> Result<String> {
        let mode = if address.is_some() { "static" } else { "auto" };
        let ip = address.unwrap_or_default();
        ensure!(ip.is_empty() || valid_address(&ip), "地址无效");
        let change = format!("{:032x}", rand::random::<u128>());
        let reply:Value=self.request("address",Some(json!({"Expected":p.address,"ExpectedMode":p.address_mode,"ExpectedChange":p.address_change,"Mode":mode,"Address":ip,"Change":change})))?;
        let assigned = reply["Address"].as_str().context("未分配地址")?;
        ensure!(
            reply["Change"] == change
                && reply["Mode"] == mode
                && valid_address(assigned)
                && (ip.is_empty() || assigned == ip),
            "登记服务响应不匹配"
        );
        Ok(assigned.into())
    }
    pub fn request<T: DeserializeOwned>(&self, api: &str, body: Option<Value>) -> Result<T> {
        ensure!(
            matches!(api, "join" | "roster" | "address" | "plan" | "plan-sync"),
            "不支持的登记请求"
        );
        let addr: SocketAddr = AUTHORITY.parse()?;
        let socket = std::net::TcpStream::connect_timeout(&addr, Duration::from_secs(5))?;
        socket.set_read_timeout(Some(Duration::from_secs(10)))?;
        socket.set_write_timeout(Some(Duration::from_secs(10)))?;
        let tls = rustls::ClientConnection::new(Arc::new(self.authority()?), addr.ip().into())?;
        let mut stream = rustls::StreamOwned::new(tls, socket);
        let method = if body.is_some() { "POST" } else { "GET" };
        let b = body.map(|v| v.to_string()).unwrap_or_default();
        write!(
            stream,
            "{method} /v1/{api} HTTP/1.1\r\nHost: {AUTHORITY}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{b}",
            b.len()
        )?;
        stream.flush()?;
        read_http(&mut stream)
    }
}
fn line(r: &mut impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut b = vec![];
    while b.len() < limit {
        let mut byte = [0];
        r.read_exact(&mut byte)?;
        b.push(byte[0]);
        if b.ends_with(b"\r\n") {
            return Ok(b);
        }
    }
    bail!("响应行过长")
}
fn read_http<T: DeserializeOwned>(r: &mut impl Read) -> Result<T> {
    let mut buf = vec![];
    loop {
        let v = line(r, 8192 - buf.len())?;
        buf.extend(&v);
        if v.len() == 2 {
            break;
        }
    }
    let mut fields = [httparse::EMPTY_HEADER; 48];
    let mut head = httparse::Response::new(&mut fields);
    ensure!(head.parse(&buf)?.is_complete(), "响应头无效");
    match head.code {
        Some(200) => {}
        Some(403) => bail!("登记服务拒绝了此设备"),
        Some(409) => bail!("地址冲突，需重新同步名册"),
        _ => bail!("登记未成功，状态码 {:?}", head.code),
    }
    let mut len = None;
    let mut chunked = false;
    for h in head.headers {
        if h.name.eq_ignore_ascii_case("content-length") {
            ensure!(len.is_none(), "重复的响应长度");
            len = Some(std::str::from_utf8(h.value)?.parse::<usize>()?)
        }
        if h.name.eq_ignore_ascii_case("transfer-encoding") {
            ensure!(
                !chunked && h.value.eq_ignore_ascii_case(b"chunked"),
                "无效传输格式"
            );
            chunked = true
        }
    }
    const MAX: usize = 1024 * 1024;
    let mut body = Zeroizing::new(vec![]);
    ensure!(chunked != len.is_some(), "无法确认响应长度");
    if let Some(n) = len {
        ensure!(n <= MAX, "响应过大");
        body.resize(n, 0);
        r.read_exact(&mut body)?
    } else {
        loop {
            let n = usize::from_str_radix(std::str::from_utf8(&line(r, 16)?)?.trim(), 16)?;
            ensure!(n <= MAX - body.len(), "响应过大");
            let at = body.len();
            body.resize(at + n, 0);
            r.read_exact(&mut body[at..])?;
            ensure!(line(r, 2)? == b"\r\n", "无效分块");
            if n == 0 {
                break;
            }
        }
    }
    Ok(serde_json::from_slice(&body)?)
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Registration {
    pub address: String,
    pub membership: Membership,
}
impl Registration {
    pub(crate) fn validate(&self) -> Result<()> {
        self.membership.validate()?;
        ensure!(
            valid_address(&self.address) && self.membership.server == RELAY,
            "登记地址或网络不匹配"
        );
        Ok(())
    }
}
/// Read the lease from an already verified system record. The format is
/// determined by the installed version, never by trying alternate decoders.
pub fn read_service_lease(cert: &str, key: &str, machine_protected: bool) -> Result<Identity> {
    ensure!(
        (1..=65536).contains(&cert.len()) && (1..=65536).contains(&key.len()),
        "组网租约文件无效"
    );
    let cert = BASE64_STANDARD.decode(cert)?;
    let key = Zeroizing::new(BASE64_STANDARD.decode(key)?);
    let key = if machine_protected {
        vault::protect(&key, true, true).context("无法解密本机组网租约")?
    } else {
        key
    };
    Identity::from_der(&cert, &key).context("组网租约证书或私钥无效")
}

pub fn enroll(ticket: &str, p: Profile) -> Result<Profile> {
    let dir = vault::home()?;
    let f = dir.join("identity.v2");
    ensure!(
        f.try_exists()? || !dir.join("membership.v1").try_exists()?,
        "设备身份缺失"
    );
    p.validate()?;
    Identity::get_or_create(&f)?;
    Identity::get_or_create(&dir.join("network-identity.v1"))?;
    enroll_at(&dir, ticket, p)
}

/// Enroll with the exact pair already staged in this directory. No key
/// generation on retries, even when a file has disappeared since preflight.
pub fn enroll_at(dir: &Path, ticket: &str, p: Profile) -> Result<Profile> {
    p.validate()?;
    let device = Identity::read(&dir.join("identity.v2")).context("无法读取已准备的设备证书")?;
    let lease =
        Identity::read(&dir.join("network-identity.v1")).context("无法读取已准备的组网租约")?;
    let fp = device.fingerprint();
    ensure!(
        fp != lease.fingerprint(),
        "设备证书与组网租约不能使用相同身份"
    );
    let reply: Registration = device.request(
        "join",
        Some(json!({
            "Name": p.local_name, "Ticket": ticket.trim(),
            "LeaseKey": lease.fingerprint(), "Planner": true
        })),
    )?;
    save_reply(dir, &fp, p, reply)
}

fn save_reply(dir: &Path, fp: &str, mut p: Profile, reply: Registration) -> Result<Profile> {
    reply.validate()?;
    ensure!(
        !p.devices.iter().any(|d| d.address == reply.address),
        "登记服务分配的地址 {} 与已有设备冲突，未覆盖本机资料。",
        reply.address
    );
    p.local_address = reply.address;
    p.membership = Some(reply.membership);
    p.validate()?;
    vault::save(&dir.join("profile.v1"), &p)?;
    vault::save(
        &dir.join("membership.v1"),
        &json!({"Fingerprint":fp,"Registration":{"Address":p.local_address,"Membership":p.membership}}),
    )?;
    Ok(p)
}
pub fn network_config(p: &Profile) -> Result<Value> {
    network_config_at(&vault::home()?, p)
}
pub fn network_config_at(dir: &Path, p: &Profile) -> Result<Value> {
    let lease = Identity::read(&dir.join("network-identity.v1"))?;
    let m = p.membership.as_ref().context("尚未登记")?;
    ensure!(m.server == RELAY, "组网配置需要重新登记");
    let key = Zeroizing::new(lease.key()?);
    Ok(
        json!({"Address":format!("{}/24",p.local_address),"Network":m.network,"Secret":m.secret,"Server":m.server,"Hostname":p.local_name,"LeaseCert":lease.certificate,"LeaseKey":BASE64_STANDARD.encode(vault::protect(&key,false,true)?.as_slice())}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    fn registration() -> Registration {
        Registration {
            address: "10.77.84.3".into(),
            membership: Membership {
                network: "test".into(),
                secret: "s".repeat(32),
                server: RELAY.into(),
            },
        }
    }
    #[test]
    fn staged_keys_and_service_lease_formats() -> Result<()> {
        let tmp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let home = tmp.path();
        let path = home.join("identity.v2");
        let lease_path = home.join("network-identity.v1");
        let device = Identity::create()?;
        let lease = Identity::create()?;
        assert!(enroll_at(home, "", Profile::default()).is_err());
        assert!(!path.exists());
        vault::save(&path, &device)?;
        assert!(enroll_at(home, "", Profile::default()).is_err());
        assert!(!lease_path.exists());
        vault::save(&lease_path, &device)?;
        assert!(enroll_at(home, "", Profile::default()).is_err());
        assert!(!home.join("membership.v1").exists());
        assert!(!home.join("profile.v1").exists());

        let old = read_service_lease(&lease.certificate, &lease.key, false)?;
        assert_eq!(old.fingerprint(), lease.fingerprint());
        assert!(read_service_lease(&lease.certificate, &lease.key, true).is_err());
        assert!(read_service_lease(&lease.certificate, &device.key, false).is_err());
        vault::save(&lease_path, &lease)?;
        let p = save_reply(
            home,
            &device.fingerprint(),
            Profile::default(),
            registration(),
        )?;
        let receipt: Value = vault::load(&home.join("membership.v1"))?;
        assert_eq!(receipt["Fingerprint"], device.fingerprint());
        assert_eq!(receipt["Registration"]["Address"], p.local_address);
        let cfg = network_config_at(home, &p)?;
        let cert = cfg["LeaseCert"].as_str().unwrap();
        let key = cfg["LeaseKey"].as_str().unwrap();
        assert!(read_service_lease(cert, key, false).is_err());
        assert!(read_service_lease(&device.certificate, key, true).is_err());
        assert_eq!(
            read_service_lease(cert, key, true)?.fingerprint(),
            lease.fingerprint()
        );
        Ok(())
    }
    #[test]
    fn conflicting_address_preserves_files() -> Result<()> {
        let tmp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let home = tmp.path();
        let reply = registration();
        let mut p = Profile::default();
        p.devices.push(mixr_core::Device {
            address: reply.address.clone(),
            name: "Saved PC".into(),
            ..Default::default()
        });
        p.validate()?;
        let profile = home.join("profile.v1");
        let receipt = home.join("membership.v1");
        vault::save(&profile, &p)?;
        vault::save(&receipt, &json!({"original":true}))?;
        let old_profile = std::fs::read(&profile)?;
        let old_receipt = std::fs::read(&receipt)?;
        let err = save_reply(home, &"A".repeat(64), p, reply).err().unwrap();
        assert!(err.to_string().contains("冲突"));
        assert_eq!(std::fs::read(&profile)?, old_profile);
        assert_eq!(std::fs::read(&receipt)?, old_receipt);
        Ok(())
    }
    #[test]
    fn join_requires_the_current_relay() -> Result<()> {
        let mut reply: Registration = serde_json::from_value(json!({
            "Address":"10.77.84.2",
            "Membership":{"network":"test","secret":"x".repeat(32),"server":RELAY}
        }))?;
        reply.validate()?;
        for endpoint in [LEGACY_RELAY, AUTHORITY, "127.0.0.1:13131"] {
            reply.membership.server = endpoint.into();
            assert!(reply.validate().is_err());
        }
        Ok(())
    }
    #[test]
    fn bounded_reply() -> Result<()> {
        for msg in [
            "HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\n[]",
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n2\r\n[]\r\n0\r\n\r\n",
        ] {
            let a: Vec<Peer> = read_http(&mut msg.as_bytes())?;
            assert!(a.is_empty())
        }
        assert!(
            read_http::<Value>(
                &mut b"HTTP/1.1 200 OK\r\nContent-Length: 99999999\r\n\r\n".as_slice()
            )
            .is_err()
        );
        Ok(())
    }
}
pub use crate::legacy::{import_legacy, read_legacy_device};
impl Identity {
    pub(crate) fn from_der(cert: &[u8], key: &[u8]) -> Result<Self> {
        let id = Self {
            certificate: BASE64_STANDARD.encode(cert),
            key: BASE64_STANDARD.encode(key),
        };
        id.validate_pair()?;
        Ok(id)
    }
}
