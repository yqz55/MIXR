mod adapter;
use adapter::Adapter;
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use mixr_auth::{AUTHORITY, available, http, valid_ip};
use mixr_network_service::{Node, Route, Settings, sockets::Host};
use rand::{RngCore, rngs::OsRng};
use serde_json::{Value, json};
use std::{
    ffi::OsString,
    fs,
    net::SocketAddr,
    path::{Path, PathBuf},
    ptr,
    sync::Arc,
    time::Duration,
};
use tokio::{
    net::TcpStream,
    time::{interval, sleep, timeout},
};
use tokio_rustls::TlsConnector;
use windows_service::{
    define_windows_service,
    service::*,
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};
use windows_sys::Win32::{Foundation::LocalFree, Security::Cryptography::*};
use zeroize::Zeroize;
const NAME: &str = "MIXRNetwork";

pub fn dispatch() -> windows_service::Result<()> {
    service_dispatcher::start(NAME, entry)
}
define_windows_service!(entry, service_main);

fn service_main(_: Vec<OsString>) {
    let _ = service();
}
fn service() -> Result<()> {
    let (stop, mut stopped) = tokio::sync::watch::channel(false);
    let handler = service_control_handler::register(NAME, move |ev| {
        match ev {
            ServiceControl::Stop | ServiceControl::Shutdown => {
                let _ = stop.send(true);
            }
            ServiceControl::Interrogate => {}
            _ => return ServiceControlHandlerResult::NotImplemented,
        }
        ServiceControlHandlerResult::NoError
    })?;
    let status = |state, failed| {
        handler.set_service_status(ServiceStatus {
            service_type: ServiceType::OWN_PROCESS,
            current_state: state,
            controls_accepted: if state == ServiceState::Running {
                ServiceControlAccept::STOP | ServiceControlAccept::SHUTDOWN
            } else {
                ServiceControlAccept::empty()
            },
            exit_code: if failed {
                ServiceExitCode::ServiceSpecific(1)
            } else {
                ServiceExitCode::Win32(0)
            },
            checkpoint: if state == ServiceState::StartPending {
                1
            } else {
                0
            },
            wait_hint: Duration::from_secs(30),
            process_id: None,
        })
    };
    status(ServiceState::StartPending, false)?;
    let dir = PathBuf::from(std::env::var_os("ProgramData").context("system data directory")?)
        .join("MIXR-System");
    let result = (|| -> Result<()> {
        let raw = fs::read(dir.join("node.json"))?;
        let mut cfg = Settings::parse(&raw, false)?;
        publish(&dir, Some(&cfg), "starting", "正在启动私有网络…", &[])?;
        status(ServiceState::Running, false)?;
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()?;
        let outcome = runtime.block_on(async {
            tokio::select! {
                _=stopped.changed()=>Ok(()),
                r=run(&dir,&mut cfg)=>r
            }
        });
        runtime.shutdown_timeout(Duration::from_secs(8));
        outcome
    })();
    if result.is_err() {
        let _ = publish(
            &dir,
            None,
            "error",
            "MIXR 组网服务无法启动，请检查设备登记和本机网络。",
            &[],
        );
    } else {
        let _ = fs::remove_file(dir.join("status.json"));
    }
    status(ServiceState::Stopped, result.is_err())?;
    result
}
fn publish(
    dir: &Path,
    cfg: Option<&Settings>,
    state: &str,
    message: &str,
    routes: &[Route],
) -> Result<()> {
    let content = serde_json::to_vec(
        &json!({"state":state,"message":message,"address":cfg.and_then(|c|c.local().ok()).map(|ip|ip.to_string()).unwrap_or_default(),"routes":routes}),
    )?;
    let tmp = dir.join(format!(".status-{:016x}.tmp", OsRng.next_u64()));
    let path = dir.join("status.json");
    let mut file = fs::File::create_new(&tmp)?;
    std::io::Write::write_all(&mut file, &content)?;
    drop(file);
    for _ in 0..10 {
        if fs::rename(&tmp, &path).is_ok() {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
    let _ = fs::remove_file(tmp);
    bail!("cannot publish route snapshot")
}

fn authority(cfg: &Settings) -> Result<TlsConnector> {
    let mut blob = STANDARD.decode(&cfg.lease_key)?;
    let input = CRYPT_INTEGER_BLOB {
        cbData: blob.len() as u32,
        pbData: blob.as_mut_ptr(),
    };
    let mut out = CRYPT_INTEGER_BLOB::default();
    let key = unsafe {
        ensure!(
            CryptUnprotectData(
                &input,
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut out
            ) != 0,
            "lease key unavailable"
        );
        ensure!(!out.pbData.is_null(), "empty lease key");
        let bytes = std::slice::from_raw_parts_mut(out.pbData, out.cbData as usize);
        let key = bytes.to_vec();
        bytes.zeroize();
        LocalFree(out.pbData.cast());
        key
    };
    Ok(TlsConnector::from(Arc::new(mixr_auth::client(
        STANDARD.decode(&cfg.lease_cert)?,
        key,
    )?)))
}
#[derive(serde::Deserialize)]
#[serde(rename_all = "PascalCase")]
struct Offer {
    address: String,
    #[serde(default)]
    planner: bool,
    #[serde(default)]
    pending: bool,
}
#[derive(Debug)]
struct Revoked;
impl std::fmt::Display for Revoked {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("lease revoked")
    }
}
impl std::error::Error for Revoked {}
async fn request(client: &TlsConnector, path: &str, data: &Value) -> Result<Offer> {
    timeout(Duration::from_secs(10), async {
        let target: SocketAddr = AUTHORITY.parse()?;
        let socket = TcpStream::connect(target).await?;
        let mut tls = client.connect(target.ip().into(), socket).await?;
        let (code, reply) =
            http::post(&mut tls, AUTHORITY, path, &serde_json::to_vec(data)?, 1024).await?;
        if code == 403 {
            return Err(Revoked.into());
        }
        ensure!(code == 200, "registry unavailable");
        let offer: Offer = serde_json::from_slice(&reply)?;
        ensure!(valid_ip(&offer.address), "invalid lease");
        Ok(offer)
    })
    .await?
}
async fn sync(client: &TlsConnector, applied: &str, issue: &str) -> Result<Option<String>> {
    match request(
        client,
        "/v1/plan-sync",
        &json!({"Applied":applied,"Issue":issue}),
    )
    .await
    {
        Ok(v) if v.pending || !issue.is_empty() => Ok(Some(v.address)),
        Err(e) if e.is::<Revoked>() => Err(e),
        _ => Ok(None),
    }
}
async fn run(dir: &Path, cfg: &mut Settings) -> Result<()> {
    let mut client = None;
    if !cfg.lease_key.is_empty() {
        let tls = authority(cfg)?;
        let data = json!({"Instance":format!("{:016x}{:016x}",OsRng.next_u64(),OsRng.next_u64()),"Planner":true});
        let offer = loop {
            match request(&tls, "/v1/lease", &data).await {
                Ok(v) => break v,
                Err(e) if e.is::<Revoked>() => return Err(e),
                _ => sleep(Duration::from_secs(5)).await,
            }
        };
        cfg.address = format!("{}/24", offer.address);
        if offer.planner {
            client = Some(tls);
        }
    }
    loop {
        let ip = cfg.local()?;
        let [a, b, c, _] = ip.octets();
        let prefix = format!("{a}.{b}.{c}");
        let cidr = format!("{prefix}.0/24");
        publish(
            dir,
            Some(cfg),
            "starting",
            "正在核对私网地址与防火墙范围…",
            &[],
        )?;
        if let Some(ref tls) = client {
            let issue = if !available(&prefix) {
                Some(("overlap", "私网与本机已有网络重叠，请更换网段。"))
            } else if adapter::netsh(&[
                "advfirewall",
                "firewall",
                "set",
                "rule",
                "name=MIXR startup Control",
                "dir=in",
                "new",
                &format!("localip={cidr}"),
                &format!("remoteip={cidr}"),
            ])
            .await
            .is_err()
            {
                Some((
                    "firewall",
                    "无法更新 MIXR 防火墙范围，请运行同版本安装包修复。",
                ))
            } else {
                None
            };
            if let Some((issue, message)) = issue {
                publish(dir, Some(cfg), "blocked", message, &[])?;
                if let Some(next) = sync(tls, "", issue).await? {
                    cfg.address = format!("{next}/24");
                }
                sleep(Duration::from_secs(15)).await;
                continue;
            }
        }
        let mut tun = match Adapter::open(ip).await {
            Ok(t) => t,
            Err(e) => {
                if let Some(ref tls) = client {
                    let _ = sync(tls, "", "adapter").await;
                }
                return Err(e);
            }
        };
        loop {
            let mut node = Node::start(cfg, false, false).await?;
            publish(dir, Some(cfg), "ready", "MIXR 私网已启动。", &[])?;
            let change = drive(dir, cfg, &mut node, &mut tun, client.as_ref()).await;
            node.core.stop().await;
            if let Some(next) = change? {
                cfg.address = format!("{next}/24");
                break;
            }
        }
    }
}
async fn drive(
    dir: &Path,
    cfg: &Settings,
    node: &mut Node,
    tun: &mut Adapter,
    client: Option<&TlsConnector>,
) -> Result<Option<String>> {
    let mut refresh = interval(Duration::from_secs(3));
    let mut poll = interval(Duration::from_secs(15));
    let applied = node.local.to_string();
    let (tx, mut updates) = tokio::sync::mpsc::channel(1);
    let mut request_running = false;
    loop {
        tokio::select! {
            _=node.core.wait()=>bail!("tunnel stopped"),
            pkt=tun.outgoing.recv()=>{let data=pkt.context("adapter closed")?;let _=node.send(&data).await;},
            pkt=node.packets.recv()=>{let _=tun.incoming.try_send(pkt.context("tunnel closed")?);},
            _=refresh.tick()=>{
                if let Ok(now)=Host::snapshot(cfg.server,node.local) && now!=*node.host{return Ok(None)}
                let routes=timeout(Duration::from_secs(2),node.routes(cfg)).await.unwrap_or_default();
                publish(dir,Some(cfg),if routes.is_empty(){"ready"}else{"online"},"",&routes)?;
            },
            _=poll.tick(),if !request_running&&client.is_some()=>{
                let tls=client.unwrap().clone();
                let tx=tx.clone();
                let value=applied.clone();
                request_running=true;
                tokio::spawn(async move{let _=tx.send(sync(&tls,&value,"").await).await;});
            },
            Some(out)=updates.recv()=>{
                request_running=false;
                if let Some(next)=out? && next!=applied{return Ok(Some(next))}
            }
        }
    }
}
