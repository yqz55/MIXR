//! Shared models. No platform, network or UI dependencies.
mod access;
mod devices;
pub use access::*;
pub use devices::*;
use serde::{Deserialize, Deserializer};
pub(crate) fn nullable<'de, D: Deserializer<'de>, T: Deserialize<'de> + Default>(
    de: D,
) -> Result<T, D::Error> {
    Ok(Option::<T>::deserialize(de)?.unwrap_or_default())
}
pub fn fingerprint(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
pub fn valid_address(s: &str) -> bool {
    s.parse::<std::net::Ipv4Addr>().is_ok_and(|ip| {
        ip.is_private() && (2..=254).contains(&ip.octets()[3]) && s == ip.to_string()
    })
}
pub fn same_subnet(a: &str, b: &str) -> bool {
    valid_address(a)
        && valid_address(b)
        && a != b
        && a.rsplit_once('.').unwrap().0 == b.rsplit_once('.').unwrap().0
}
pub fn token() -> anyhow::Result<String> {
    use base64::Engine;
    let mut buf = [0; 32];
    getrandom::fill(&mut buf).map_err(|_| anyhow::anyhow!("系统随机数不可用"))?;
    Ok(base64::engine::general_purpose::STANDARD.encode(buf))
}
