use anyhow::{Context, Result, bail, ensure};
use mixr_auth::{http, valid_prefix};
use mixr_network_service::{Node, Settings};
use serde_json::json;
use std::{fs, path::Path, time::Duration};
use tokio::{
    net::UnixStream,
    signal::unix::{SignalKind, signal},
    time::{interval, sleep, timeout},
};

async fn desired(path: &Path, active: &str) -> Result<String> {
    timeout(Duration::from_secs(4), async {
        let mut socket = UnixStream::connect(path).await?;
        let body = serde_json::to_vec(&json!({"Active":active}))?;
        let (code, bytes) = http::post(&mut socket, "localhost", "/relay", &body, 256).await?;
        ensure!(code == 200, "registry unavailable");
        let parsed: serde_json::Value = serde_json::from_slice(&bytes)?;
        let prefix = parsed["Target"].as_str().context("missing target")?;
        ensure!(valid_prefix(prefix), "invalid target");
        Ok(prefix.to_owned())
    })
    .await?
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
pub async fn run(path: &Path) -> Result<()> {
    let mut cfg = Settings::parse(&fs::read(path)?, true)?;
    let plan = std::env::var_os("MIXR_PLAN_SOCKET").map(std::path::PathBuf::from);
    let mut term = signal(SignalKind::terminate())?;
    let mut interrupt = signal(SignalKind::interrupt())?;
    loop {
        let mut active = String::new();
        if let Some(ref path) = plan {
            loop {
                tokio::select! {
                    _=term.recv()=>return Ok(()),
                    _=interrupt.recv()=>return Ok(()),
                    response=desired(path,"")=>if let Ok(prefix)=response{
                        cfg.address=format!("{prefix}.1/24");
                        active=prefix;break
                    }
                }
                sleep(Duration::from_secs(2)).await;
            }
        }
        let mut node = Node::start(&cfg, true, false).await?;
        ensure!(
            node.core.is_ready() && !node.core.running_listeners().is_empty(),
            "no relay listeners"
        );
        println!("{}", json!({"state":"ready","routes":[]}));
        let mut tick = interval(Duration::from_secs(2));
        let restart = loop {
            tokio::select! {
                _=term.recv()=>break false,
                _=interrupt.recv()=>break false,
                _=node.core.wait()=>bail!("relay stopped"),
                pkt=node.packets.recv()=>{ensure!(pkt.is_some(),"relay egress closed")},
                _=tick.tick()=>if let Some(ref path)=plan{
                    if let Ok(next)=desired(path,&active).await && next!=active {break true}
                },
            }
        };
        node.core.stop().await;
        if !restart {
            return Ok(());
        }
    }
}
