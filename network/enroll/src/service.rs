use super::{
    plan::Change,
    registry::{
        self, DEFAULT_PREFIX, Error::*, Result as DbResult, authorized, require, transaction,
    },
};
use anyhow::{Context, Result, ensure};
use mixr_auth::{digest, http};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, pem::PemObject};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};
use tokio::{net::TcpListener, sync::Semaphore, time::timeout};
use tokio_rustls::TlsAcceptor;

#[derive(Deserialize, Serialize, Clone)]
pub struct Membership {
    #[serde(alias = "Network")]
    pub network: String,
    #[serde(alias = "Secret")]
    pub secret: String,
    #[serde(default, alias = "Server")]
    pub server: String,
}
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "PascalCase", deny_unknown_fields)]
struct Join {
    ticket: String,
    name: String,
    lease_key: String,
    planner: bool,
}
#[derive(Deserialize, Default)]
#[serde(default, rename_all = "PascalCase", deny_unknown_fields)]
struct Lease {
    instance: String,
    planner: bool,
}

fn parse<T: serde::de::DeserializeOwned>(raw: &[u8], limit: usize) -> DbResult<T> {
    require(raw.len() <= limit)?;
    serde_json::from_slice(raw).map_err(|_| Invalid)
}

pub fn dispatch(
    dir: &Path,
    network: &Membership,
    id: &str,
    method: &str,
    path: &str,
    body: &[u8],
) -> DbResult<Value> {
    match (method, path) {
        ("POST", "/v1/join" | "/v1/redeem") => {
            let input: Join = parse(body, 4096)?;
            transaction(dir, true, false, |r, at| {
                authorized(input.planner || r.prefix() == DEFAULT_PREFIX)?;
                let lease = (path == "/v1/join").then_some(input.lease_key.as_str());
                let ip = r.join(id, &input.name, &input.ticket, lease, at)?;
                Ok(json!({"Membership":network,"Address":ip}))
            })
        }
        ("POST", "/v1/lease") => {
            let lease: Lease = parse(body, 256)?;
            transaction(dir, true, false, |r, at| {
                let addr = r.lease(id, &lease.instance, lease.planner, at)?;
                Ok(json!({"Address":addr,"Planner":lease.planner}))
            })
        }
        ("GET", "/v1/roster") => transaction(dir, false, false, |r, _| r.roster(id)),
        ("POST", "/v1/address") => {
            let request = parse(body, 1024)?;
            transaction(dir, true, false, |r, at| r.set_address(id, request, at))
        }
        ("GET", "/v1/plan") => transaction(dir, false, false, |r, at| {
            r.operator(id)?;
            Ok(r.view(at))
        }),
        ("POST", "/v1/plan") => {
            let request: Change = parse(body, 65536)?;
            transaction(dir, !request.confirm.is_empty(), true, |r, at| {
                r.change(id, request, at)
            })
        }
        ("POST", "/v1/plan-sync") => {
            let request = parse(body, 65536)?;
            transaction(dir, true, false, |r, _| r.sync(id, request))
        }
        _ => Err(registry::Error::NotFound),
    }
}
async fn respond(
    s: &mut (impl tokio::io::AsyncWrite + Unpin),
    answer: DbResult<Value>,
) -> Result<()> {
    let code = match answer {
        Ok(v) => return http::reply(s, 200, &serde_json::to_vec(&v)?).await,
        Err(Invalid) => 400,
        Err(Denied) => 403,
        Err(Conflict) => 409,
        Err(NotPrepared) => 422,
        Err(Storage) => 503,
        Err(NotFound) => 404,
    };
    http::reply(s, code, &[]).await
}
async fn connection(
    socket: tokio::net::TcpStream,
    tls: TlsAcceptor,
    dir: PathBuf,
    network: Arc<Membership>,
) -> Result<()> {
    let mut stream = tls.accept(socket).await?;
    let cert = stream
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|c| c.first())
        .context("client identity required")?;
    let id = digest(cert);
    let Ok((method, path, body)) = http::read(&mut stream, 65536).await else {
        return http::reply(&mut stream, 400, &[]).await;
    };
    let answer =
        tokio::task::spawn_blocking(move || dispatch(&dir, &network, &id, &method, &path, &body))
            .await?;
    respond(&mut stream, answer).await
}

#[cfg(unix)]
async fn watch_relay(dir: PathBuf, socket: PathBuf) -> Result<()> {
    use super::plan::mark_live;
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    if let Ok(old) = fs::symlink_metadata(&socket) {
        ensure!(old.file_type().is_socket(), "plan path is not a socket");
        fs::remove_file(&socket)?;
    }
    let listener = tokio::net::UnixListener::bind(&socket)?;
    fs::set_permissions(&socket, fs::Permissions::from_mode(0o660))?;
    #[derive(Deserialize)]
    #[serde(rename_all = "PascalCase", deny_unknown_fields)]
    struct Tick {
        active: String,
    }
    loop {
        let (mut stream, _) = listener.accept().await?;
        let dir = dir.clone();
        let _ = timeout(Duration::from_secs(4), async {
            let (method, path, body) = http::read(&mut stream, 256).await?;
            let answer = tokio::task::spawn_blocking(move || {
                require(method == "POST" && path == "/relay")?;
                let q: Tick = parse(&body, 256)?;
                require(q.active.is_empty() || mixr_auth::valid_prefix(&q.active))?;
                let (target, at) =
                    transaction(&dir, true, true, |r, at| Ok((r.relay(&q.active, at), at)))?;
                mark_live(q.active, at);
                Ok(json!({"Target":target}))
            })
            .await?;
            respond(&mut stream, answer).await
        })
        .await;
    }
}

#[tokio::main(flavor = "multi_thread", worker_threads = 4)]
pub async fn serve(dir: PathBuf, creds: PathBuf) -> Result<()> {
    let mut network: Membership = serde_json::from_slice(&fs::read(creds.join("network.json"))?)?;
    ensure!(
        network.secret.len() >= 32 && !network.network.is_empty(),
        "invalid enrollment configuration"
    );
    network.server = mixr_auth::RELAY.into();
    let network = Arc::new(network);
    let chain =
        CertificateDer::pem_file_iter(creds.join("cert.pem"))?.collect::<Result<Vec<_>, _>>()?;
    let key = PrivateKeyDer::from_pem_file(creds.join("key.pem"))?;
    let tls = TlsAcceptor::from(Arc::new(mixr_auth::server(chain, key)?));
    transaction(&dir, false, false, |_, _| Ok(()))?;
    let port = mixr_auth::AUTHORITY
        .parse::<std::net::SocketAddrV4>()?
        .port();
    let listener = TcpListener::bind((std::net::Ipv4Addr::UNSPECIFIED, port)).await?;
    #[cfg(unix)]
    let relay = async {
        if let Some(path) = std::env::var_os("MIXR_PLAN_SOCKET") {
            watch_relay(dir.clone(), path.into()).await
        } else {
            std::future::pending::<Result<()>>().await
        }
    };
    #[cfg(not(unix))]
    let relay = std::future::pending::<Result<()>>();
    let accept = async {
        let slots = Arc::new(Semaphore::new(48));
        loop {
            let (client, _) = listener.accept().await?;
            let Ok(permit) = slots.clone().try_acquire_owned() else {
                continue;
            };
            let task = connection(client, tls.clone(), dir.clone(), network.clone());
            tokio::spawn(async move {
                let _permit = permit;
                let _ = timeout(Duration::from_secs(15), task).await;
            });
        }
    };
    tokio::select! {a=relay=>a,b=accept=>b}
}
