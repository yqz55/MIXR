use crate::vault;
use anyhow::{Context, Result, bail, ensure};
use base64::prelude::*;
use mixr_auth::digest;
pub use mixr_auth::{AUTHORITY, LEGACY_RELAY, RELAY};
use mixr_core::{Membership, Peer, Profile, valid_address};
use rsa::{
    RsaPrivateKey,
    pkcs1v15::{Signature, SigningKey},
    pkcs8::EncodePrivateKey,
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
    der::Encode,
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
        i.authority()?;
        Ok(i)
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
pub fn enroll(ticket: &str, mut p: Profile) -> Result<Profile> {
    let dir = vault::home()?;
    let f = dir.join("identity.v2");
    ensure!(
        f.exists() || !dir.join("membership.v1").exists(),
        "设备身份缺失"
    );
    p.validate()?;
    let device = Identity::get_or_create(&f)?;
    let lease = Identity::get_or_create(&dir.join("network-identity.v1"))?;
    let reply:Registration=device.request("join",Some(json!({"Name":p.local_name,"Ticket":ticket.trim(),"LeaseKey":lease.fingerprint(),"Planner":true})))?;
    reply.validate()?;
    vault::save(
        &dir.join("membership.v1"),
        &json!({"Fingerprint":device.fingerprint(),"Registration":reply}),
    )?;
    p.local_address = reply.address;
    p.membership = Some(reply.membership);
    p.validate()?;
    vault::save(&dir.join("profile.v1"), &p)?;
    Ok(p)
}
pub fn network_config(p: &Profile) -> Result<Value> {
    let lease = Identity::read(&vault::home()?.join("network-identity.v1"))?;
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
pub use crate::legacy::import_legacy;
impl Identity {
    pub(crate) fn from_der(cert: &[u8], key: &[u8]) -> Result<Self> {
        let id = Self {
            certificate: BASE64_STANDARD.encode(cert),
            key: BASE64_STANDARD.encode(key),
        };
        id.authority()?;
        Ok(id)
    }
}
