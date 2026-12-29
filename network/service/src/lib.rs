//! MIXR native tunnel host shared by the desktop service and relay.
pub mod sockets;
use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use mixr_tunnel::{
    config::toml::TomlConfig,
    host::packet::HostPacket,
    instance::{CoreHostAdapters, CoreInstance},
    process_runtime::CoreProcessRuntime,
};
use rand::rngs::OsRng;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sockets::{Host, on_overlay};
use std::{
    collections::HashMap,
    net::{Ipv4Addr, SocketAddr},
    sync::Arc,
};
use tokio::sync::mpsc;
use x25519_dalek::{PublicKey, StaticSecret};

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase")]
pub struct Settings {
    #[serde(alias = "address")]
    pub address: String,
    #[serde(alias = "network")]
    network: String,
    #[serde(alias = "secret")]
    secret: String,
    #[serde(alias = "server")]
    pub server: SocketAddr,
    #[serde(alias = "hostname")]
    hostname: String,
    #[serde(default, alias = "leaseCert")]
    pub lease_cert: String,
    #[serde(default, alias = "leaseKey")]
    pub lease_key: String,
}
impl Settings {
    pub fn parse(raw: &[u8], relay: bool) -> Result<Self> {
        ensure!(raw.len() <= 16384, "configuration too large");
        let mut cfg: Self = serde_json::from_slice(raw)?;
        // Older Windows installs may still have a protected node.json. Migrate
        // only the retired public peer, never a relay bind or custom endpoint.
        if !relay && cfg.server == mixr_auth::LEGACY_RELAY.parse::<SocketAddr>()? {
            cfg.server = mixr_auth::RELAY.parse()?;
        }
        let ip = cfg.local()?;
        let n = ip.octets()[3];
        ensure!(
            ip.is_private() && (1..=254).contains(&n) && (n == 1) == relay,
            "invalid overlay address"
        );
        let addr = cfg.server;
        ensure!(
            addr.port() != 0
                && !addr.ip().is_multicast()
                && (relay || (!addr.ip().is_unspecified() && !on_overlay(addr.ip(), ip))),
            "invalid physical endpoint"
        );
        for s in [&cfg.network, &cfg.secret, &cfg.hostname] {
            ensure!(
                (1..=256).contains(&s.len()) && !s.chars().any(char::is_control),
                "invalid network identity"
            );
        }
        ensure!(
            cfg.secret.len() >= 32 && cfg.lease_key.is_empty() == cfg.lease_cert.is_empty(),
            "invalid credentials"
        );
        Ok(cfg)
    }
    pub fn local(&self) -> Result<Ipv4Addr> {
        Ok(self
            .address
            .strip_suffix("/24")
            .context("private /24 required")?
            .parse()?)
    }
    fn config(&self, relay: bool, force: bool) -> Result<TomlConfig> {
        let mut listeners = vec![];
        let mut peers = String::new();
        for scheme in ["udp", "tcp"] {
            let endpoint = format!("{scheme}://{}", self.server);
            if relay {
                listeners.push(endpoint);
            } else {
                if self.server.ip().is_loopback() {
                    listeners.push(format!(
                        "{scheme}://{}",
                        SocketAddr::new(self.server.ip(), 0)
                    ));
                } else {
                    listeners.push(format!("{scheme}://0.0.0.0:0"));
                    listeners.push(format!("{scheme}://[::]:0"));
                }
                peers.push_str(&format!("[[peer]]\nuri = {}\n", json!(endpoint)));
            }
        }
        let mut v4 = vec![];
        let mut v6 = vec![];
        if !relay && !force {
            if self.server.is_ipv4() {
                v4.push(self.server.to_string());
            } else {
                v6.push(self.server.to_string());
            }
        }
        let key = StaticSecret::random_from_rng(OsRng);
        let doc = format!(
            r#"
hostname = {}
ipv4 = "{}"
listeners = {}
tcp_stun_servers = []
stun_servers = {}
stun_servers_v6 = {}
[network_identity]
network_name = {}
network_secret = {}
{}
[flags]
private_mode = true
relay_network_whitelist = ""
enable_encryption = true
disable_p2p = {}
[secure_mode]
enabled = true
local_private_key = "{}"
local_public_key = "{}"
"#,
            json!(&self.hostname),
            self.address,
            json!(listeners),
            json!(v4),
            json!(v6),
            json!(&self.network),
            json!(&self.secret),
            peers,
            force,
            STANDARD.encode(key.to_bytes()),
            STANDARD.encode(PublicKey::from(&key).to_bytes())
        );
        TomlConfig::new_from_str(&doc)
            .map_err(|_| anyhow::anyhow!("invalid private network configuration"))
    }
    pub fn redact(&self, s: &str) -> String {
        [&self.secret, &self.lease_key, &self.lease_cert]
            .into_iter()
            .filter(|v| !v.is_empty())
            .fold(s.to_owned(), |s, v| s.replace(v, "[redacted]"))
    }
}

#[derive(Serialize, Debug)]
#[serde(rename_all = "camelCase")]
pub struct Route {
    pub address: Ipv4Addr,
    pub hostname: String,
    pub path: &'static str,
    pub hops: i32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub first_hop_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_hop: Option<Ipv4Addr>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub latency_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub loss: Option<f32>,
}

pub struct Node {
    pub core: Arc<CoreInstance<Host>>,
    pub host: Arc<Host>,
    pub packets: mpsc::Receiver<Vec<u8>>,
    pub local: Ipv4Addr,
}
impl Node {
    pub async fn start(cfg: &Settings, relay: bool, force: bool) -> Result<Self> {
        let local = cfg.local()?;
        let host = Arc::new(Host::snapshot(cfg.server, local)?);
        let (tx, packets) = mpsc::channel(512);
        let mut adapters = CoreHostAdapters::new(
            host.clone(),
            host.clone(),
            Arc::new(tx),
            CoreProcessRuntime::new(),
        );
        let cap = &mut adapters.config;
        cap.gateway_enabled = false;
        cap.proxy_enabled = false;
        cap.vpn_portal_enabled = false;
        cap.magic_dns_enabled = false;
        cap.kcp_enabled = false;
        cap.quic_enabled = false;
        cap.udp_broadcast_enabled = false;
        cap.upnp_enabled = false;
        cap.ignore_unsupported_config = true;
        cap.endpoint_protocols = vec!["tcp".to_owned(), "udp".to_owned()];
        let core = CoreInstance::from_toml(cfg.config(relay, force)?, adapters)?;
        if let Err(err) = core.start().await {
            core.stop().await;
            return Err(err);
        }
        Ok(Self {
            core,
            packets,
            local,
            host,
        })
    }
    pub async fn send(&self, pkt: &[u8]) -> Result<()> {
        ensure!(allowed(pkt, self.local, true), "invalid outbound IPv4");
        self.core
            .packet_plane()
            .send_local_ip_packet(HostPacket::copy_from_payload(pkt))
            .await
    }
    pub async fn routes(&self, cfg: &Settings) -> Vec<Route> {
        let routes = self.core.route_snapshots().await;
        let addresses: HashMap<_, _> = routes
            .iter()
            .filter_map(|r| {
                let addr = Ipv4Addr::from(r.ipv4_addr.as_ref()?.address.as_ref()?.addr);
                (addr != self.local && on_overlay(addr.into(), self.local))
                    .then_some((r.peer_id, addr))
            })
            .collect();
        let mut metrics = HashMap::new();
        for peer in self.core.peer_snapshots().await {
            let fastest = peer
                .conns
                .iter()
                .filter_map(|c| {
                    let us = c.stats.as_ref()?.latency_us;
                    (!c.is_closed && us > 0).then_some((us, c.loss_rate))
                })
                .min_by_key(|p| p.0);
            if let Some((us, loss)) = fastest {
                metrics.insert(peer.peer_id, (us as f64 / 1000., loss));
            }
        }
        let mut result = Vec::new();
        for r in routes {
            let Some(&address) = addresses.get(&r.peer_id) else {
                continue;
            };
            let next = r.next_hop_peer_id;
            let metric = metrics.get(&next);
            let direct = next == r.peer_id && r.cost == 1;
            let relay = next != r.peer_id && r.cost > 1;
            result.push(Route {
                address,
                hostname: cfg.redact(&r.hostname),
                path: if direct {
                    "direct"
                } else if relay {
                    "relay"
                } else {
                    "unknown"
                },
                hops: r.cost,
                next_hop: addresses.get(&next).copied(),
                first_hop_ms: metric.filter(|_| relay).map(|m| m.0),
                latency_ms: metric.filter(|_| direct).map(|m| m.0),
                loss: metric.filter(|_| direct).map(|m| m.1),
            });
        }
        result.sort_by_key(|r| r.address);
        result
    }
}

pub fn allowed(packet: &[u8], local: Ipv4Addr, outgoing: bool) -> bool {
    if packet.len() < 20
        || packet[0] >> 4 != 4
        || (packet[0] & 15) < 5
        || packet.len() < usize::from(packet[0] & 15) * 4
        || usize::from(u16::from_be_bytes([packet[2], packet[3]])) != packet.len()
    {
        return false;
    }
    let (me, other) = if outgoing { (12, 16) } else { (16, 12) };
    packet[me..me + 4] == local.octets() && packet[other..other + 3] == local.octets()[..3]
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::time::{Duration, sleep, timeout};
    fn cfg(n: u8, port: u16) -> Settings {
        Settings::parse(&serde_json::to_vec(&json!({"Network":"loopback","Secret":"test-test-test-test-test-test-test-test","Server":format!("127.0.0.1:{port}"),"Hostname":format!("test-{n}"),"Address":format!("10.77.84.{n}/24")})).unwrap(),n==1).unwrap()
    }
    fn packet(from: u8, to: u8) -> Vec<u8> {
        let mut data = vec![
            0x45, 0, 0, 32, 0, 0, 0, 0, 64, 17, 0, 0, 10, 77, 84, from, 10, 77, 84, to, 1, 2, 3, 4,
            0, 12, 0, 0, 10, 20, 30, 40,
        ];
        let mut sum: u32 = data[..20]
            .chunks_exact(2)
            .map(|b| u16::from_be_bytes([b[0], b[1]]) as u32)
            .sum();
        while sum > 65535 {
            sum = (sum >> 16) + (sum & 65535);
        }
        data[10..12].copy_from_slice(&(!(sum as u16)).to_be_bytes());
        data
    }
    #[test]
    fn legacy_config_names() {
        let raw=serde_json::to_vec(&json!({"address":"10.77.84.10/24","network":"personal","secret":"a".repeat(32),"hostname":"work",
            "server":"127.0.0.1:13131","leaseCert":"test-cert","leaseKey":"test-key"})).unwrap();
        let cfg = Settings::parse(&raw, false).unwrap();
        assert_eq!(cfg.lease_cert, "test-cert");
        assert_eq!(cfg.lease_key, "test-key");
        assert_eq!(cfg.redact("test-key: test-cert"), "[redacted]: [redacted]");
    }
    #[test]
    fn migrate_only_the_retired_windows_peer() -> Result<()> {
        for (relay, server, expected) in [
            (false, mixr_auth::LEGACY_RELAY, mixr_auth::RELAY),
            (false, mixr_auth::RELAY, mixr_auth::RELAY),
            (false, "127.0.0.1:11010", "127.0.0.1:11010"),
            (true, mixr_auth::LEGACY_RELAY, mixr_auth::LEGACY_RELAY),
        ] {
            let raw = serde_json::to_vec(&json!({
                "Address": if relay { "10.77.84.1/24" } else { "10.77.84.2/24" },
                "Network":"test", "Secret":"a".repeat(32), "Hostname":"work", "Server":server
            }))?;
            assert_eq!(Settings::parse(&raw, relay)?.server.to_string(), expected);
        }
        Ok(())
    }
    #[test]
    fn packet_boundaries() {
        let me = Ipv4Addr::new(10, 77, 84, 2);
        assert!(allowed(&packet(2, 3), me, true));
        assert!(allowed(&packet(3, 2), me, false));
        assert!(!allowed(&packet(3, 2), me, true));
        let mut p = packet(2, 3);
        p[16] = 127;
        assert!(!allowed(&p, me, true));
        assert!(!allowed(&p[..19], me, true));
        assert!(Settings::parse(b"{}", false).is_err());
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn relay_round_trip() -> Result<()> {
        // Windows can reserve different port ranges for TCP and UDP.
        let mut common = None;
        for _ in 0..32 {
            let candidate = 25000 + rand::random::<u16>() % 20000;
            let Ok(udp) = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, candidate)) else {
                continue;
            };
            let addr = udp.local_addr()?;
            if std::net::TcpListener::bind(addr).is_ok() {
                common = Some(addr.port());
                break;
            }
        }
        let port = common.context("no common TCP/UDP loopback port")?;
        let relay = Node::start(&cfg(1, port), true, false).await?;
        ensure!(relay.core.is_ready() && !relay.core.running_listeners().is_empty());
        let a = cfg(2, port);
        let mut left = Node::start(&a, false, true).await?;
        let mut right = Node::start(&cfg(3, port), false, true).await?;
        timeout(Duration::from_secs(35), async {
            loop {
                let routes = left.routes(&a).await;
                if routes.iter().any(|r| {
                    r.address == right.local && r.path == "relay" && r.next_hop == Some(relay.local)
                }) {
                    break;
                }
                sleep(Duration::from_millis(250)).await;
            }
            let p = packet(2, 3);
            left.send(&p).await?;
            ensure!(right.packets.recv().await == Some(p));
            let p = packet(3, 2);
            right.send(&p).await?;
            ensure!(left.packets.recv().await == Some(p));
            Ok::<_, anyhow::Error>(())
        })
        .await??;
        left.core.stop().await;
        right.core.stop().await;
        relay.core.stop().await;
        Ok(())
    }
}
