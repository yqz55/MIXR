//! Certificate policy shared by enrollment and the network service.
//! TLS always verifies handshake signatures with the RustCrypto provider.
//! The authority is pinned by DER fingerprint; registration identity is a
//! self-signed device certificate whose permissions are read per request.
pub mod http;
use anyhow::{Result, ensure};
use rsa::{Pkcs1v15Sign, RsaPublicKey, pkcs8::DecodePublicKey, traits::PublicKeyParts};
use rustls::{
    ClientConfig, DigitallySignedStruct, DistinguishedName, Error, ServerConfig, SignatureScheme,
    client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
    crypto,
    pki_types::{CertificateDer, PrivateKeyDer, ServerName, UnixTime},
    server::danger::{ClientCertVerified, ClientCertVerifier},
};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use x509_parser::prelude::*;

pub const AUTHORITY: &str = env!("MIXR_AUTHORITY");
pub const RELAY: &str = env!("MIXR_RELAY");
/// Accepted only when migrating an existing local record, never for a new join.
pub const LEGACY_RELAY: &str = env!("MIXR_LEGACY_RELAY");
const PIN: &str = env!("MIXR_PIN");

pub fn digest(bytes: &[u8]) -> String {
    format!("{:X}", Sha256::digest(bytes))
}
fn parse<'a>(der: &'a [u8], now: UnixTime) -> Result<X509Certificate<'a>> {
    let (tail, x) = parse_x509_certificate(der).map_err(|_| anyhow::anyhow!("invalid X.509"))?;
    let time = now.as_secs() as i64;
    ensure!(
        tail.is_empty()
            && time >= x.validity.not_before.timestamp()
            && time < x.validity.not_after.timestamp(),
        "invalid certificate lifetime"
    );
    Ok(x)
}
fn device(der: &[u8], now: UnixTime) -> Result<()> {
    let cert = parse(der, now)?;
    ensure!(
        cert.issuer == cert.subject
            && cert.signature == cert.signature_algorithm
            && cert.signature_algorithm.algorithm.to_id_string() == "1.2.840.113549.1.1.11",
        "RSA SHA-256 self-signature required"
    );
    ensure!(
        !cert.basic_constraints()?.is_some_and(|v| v.value.ca)
            && cert
                .key_usage()?
                .is_some_and(|v| v.value.digital_signature())
            && cert
                .extended_key_usage()?
                .is_some_and(|v| v.value.client_auth && v.value.server_auth),
        "device usage required"
    );
    let key = RsaPublicKey::from_public_key_der(cert.public_key().raw)?;
    ensure!(key.n().bits() >= 2048, "invalid device identity");
    key.verify(
        Pkcs1v15Sign::new::<Sha256>(),
        &Sha256::digest(cert.tbs_certificate.as_ref()),
        &cert.signature_value.data,
    )?;
    Ok(())
}

#[derive(Debug)]
struct Trust(Option<String>);
fn rejected() -> Error {
    Error::InvalidCertificate(rustls::CertificateError::ApplicationVerificationFailure)
}
macro_rules! verify_handshake {
    () => {
        fn verify_tls12_signature(
            &self,
            m: &[u8],
            c: &CertificateDer<'_>,
            s: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            crypto::verify_tls12_signature(
                m,
                c,
                s,
                &rustls_rustcrypto::provider().signature_verification_algorithms,
            )
        }
        fn verify_tls13_signature(
            &self,
            m: &[u8],
            c: &CertificateDer<'_>,
            s: &DigitallySignedStruct,
        ) -> Result<HandshakeSignatureValid, Error> {
            crypto::verify_tls13_signature(
                m,
                c,
                s,
                &rustls_rustcrypto::provider().signature_verification_algorithms,
            )
        }
        fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
            rustls_rustcrypto::provider()
                .signature_verification_algorithms
                .supported_schemes()
        }
    };
}
impl ClientCertVerifier for Trust {
    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }
    fn verify_client_cert(
        &self,
        leaf: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        now: UnixTime,
    ) -> Result<ClientCertVerified, Error> {
        if !chain.is_empty() || device(leaf, now).is_err() {
            return Err(rejected());
        }
        Ok(ClientCertVerified::assertion())
    }
    verify_handshake!();
}
impl ServerCertVerifier for Trust {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        chain: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if let Some(expected) = &self.0 {
            if !chain.is_empty()
                || !digest(leaf).eq_ignore_ascii_case(expected)
                || device(leaf, now).is_err()
            {
                return Err(rejected());
            }
        } else if digest(leaf) != PIN || parse(leaf, now).is_err() {
            return Err(rejected());
        }
        Ok(ServerCertVerified::assertion())
    }
    verify_handshake!();
}
pub fn server(
    chain: Vec<CertificateDer<'static>>,
    key: PrivateKeyDer<'static>,
) -> Result<ServerConfig> {
    let mut cfg = ServerConfig::builder_with_provider(Arc::new(rustls_rustcrypto::provider()))
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(Arc::new(Trust(None)))
        .with_single_cert(chain, key)?;
    cfg.session_storage = Arc::new(rustls::server::NoServerSessionStorage {});
    cfg.send_tls13_tickets = 0;
    Ok(cfg)
}
pub fn client(leaf: Vec<u8>, key: Vec<u8>) -> Result<ClientConfig> {
    client_for(leaf, key, None)
}
pub fn peer_client(leaf: Vec<u8>, key: Vec<u8>, fingerprint: String) -> Result<ClientConfig> {
    ensure!(
        fingerprint.len() == 64 && fingerprint.bytes().all(|b| b.is_ascii_hexdigit()),
        "invalid certificate fingerprint"
    );
    client_for(leaf, key, Some(fingerprint))
}
fn client_for(leaf: Vec<u8>, key: Vec<u8>, expected: Option<String>) -> Result<ClientConfig> {
    device(&leaf, UnixTime::now())?;
    let mut cfg = ClientConfig::builder_with_provider(Arc::new(rustls_rustcrypto::provider()))
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(Trust(expected)))
        .with_client_auth_cert(vec![leaf.into()], PrivateKeyDer::Pkcs8(key.into()))?;
    cfg.resumption = rustls::client::Resumption::disabled();
    Ok(cfg)
}
pub fn valid_ip(ip: &str) -> bool {
    ip.parse::<std::net::Ipv4Addr>()
        .is_ok_and(|ip| ip.is_private() && (2..=254).contains(&ip.octets()[3]))
}
pub fn valid_prefix(prefix: &str) -> bool {
    format!("{prefix}.0")
        .parse::<std::net::Ipv4Addr>()
        .is_ok_and(|ip| ip.is_private())
}
pub fn available(prefix: &str) -> bool {
    use std::net::Ipv4Addr;
    let Ok(ip) = format!("{prefix}.0").parse::<Ipv4Addr>() else {
        return false;
    };
    let Ok(interfaces) = if_addrs::get_if_addrs() else {
        return false;
    };
    ip.is_private()
        && interfaces
            .into_iter()
            .filter(|a| a.is_oper_up() && !a.is_loopback())
            .all(|a| {
                let if_addrs::IfAddr::V4(v) = a.addr else {
                    return true;
                };
                let mask = u32::from(v.netmask) & 0xffffff00;
                u32::from(ip) & mask != u32::from(v.ip) & mask
            })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn invalid_identity() {
        assert!(device(&[0; 128], UnixTime::now()).is_err());
        assert!(client(vec![], vec![]).is_err());
        assert!(valid_prefix("192.168.2"));
        assert!(!valid_prefix("127.0.0"));
        assert!(!valid_ip("10.1.1.1"));
        assert!(valid_ip("10.1.1.2"));
    }
}
