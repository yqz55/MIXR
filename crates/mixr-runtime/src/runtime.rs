use crate::{
    apps::Apps,
    identity::Identity,
    link::{self, Link},
    *,
};
use anyhow::{Context, Result, bail, ensure};
use mixr_core::*;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    net::TcpListener,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicUsize, Ordering::*},
        mpsc,
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
pub(crate) struct Visit {
    pub row: Visitor,
    pub since: Instant,
    pub peer: Peer,
}
pub(crate) struct Data {
    pub profile: Profile,
    pub status: Status,
    pub stamp: Option<SystemTime>,
    pub directory: Directory,
    pub grants: Grants,
    pub visitors: HashMap<u64, Visit>,
    pub message: String,
    pub apps: Apps,
    pub display: mixr_display::Server,
}
impl Data {
    fn age(&self) -> u64 {
        self.stamp
            .and_then(|t| t.elapsed().ok())
            .map_or(u64::MAX, |d| d.as_millis() as u64)
    }
    pub fn trusted(&self, peer: &Peer) -> bool {
        self.status.ready()
            && self.status.address == self.profile.local_address
            && self.age() <= 12000
            && self
                .directory
                .find(&peer.address)
                .is_some_and(|p| p.matches(&peer.address, &peer.fingerprint))
    }
    fn can_control(&self, peer: &Peer) -> bool {
        let mut video = self.visitors.values().filter(|v| v.row.kind != Kind::Files);
        let single = video.next().is_some_and(|v| {
            v.peer.matches(&peer.address, &peer.fingerprint) && v.row.rights & 1 != 0
        });
        single && video.next().is_none()
    }
    fn revoke(&mut self) {
        self.grants.clear();
        self.visitors.clear();
        if self.display.busy() {
            if let Err(e) = self.display.release() {
                self.message = e.to_string()
            }
        }
    }
    fn control(&mut self, peer: &Peer, action: &str, data: &str) -> Result<String> {
        ensure!(self.trusted(peer), "设备授权已过期");
        if action == "mesh-view-v1" {
            return self.directory.mesh(&self.status, self.age());
        }
        ensure!(!self.profile.block_incoming, "此电脑已暂停远程访问");
        if action.starts_with("super-") {
            let can = self.can_control(peer);
            return self
                .display
                .handle(&peer.address, &peer.fingerprint, action, data, can);
        }
        ensure!(data.is_empty(), "不接受额外参数");
        match action {
            "mixr-status" => Ok("11".into()),
            "mixr-applications" => Ok(serde_json::to_string(&self.apps.names())?),
            "mixr-stop-application" => {
                ensure!(
                    !self.visitors.values().any(|v| v.row.kind == Kind::Playback),
                    "请先断开串流"
                );
                self.apps.quit()?;
                Ok("ok".into())
            }
            _ => {
                let k = Kind::from_action(action).context("未知操作")?;
                let token = self.grants.issue(peer, k, Instant::now())?;
                let mut grant = json!({"Token":token});
                if k == Kind::Playback {
                    grant["Current"] = json!(self.apps.current());
                    grant["Apps"] = json!(self.apps.names())
                }
                Ok(grant.to_string())
            }
        }
    }
}
pub(crate) struct Shared {
    pub state: Mutex<Data>,
    pub id: Option<Identity>,
    pub stop: AtomicBool,
    refresh: AtomicBool,
    control_slots: AtomicUsize,
    streams: AtomicUsize,
}
impl Shared {
    pub fn data(&self) -> MutexGuard<'_, Data> {
        self.state.lock().unwrap()
    }
    pub fn identity(&self) -> Result<&Identity> {
        self.id.as_ref().context("本机尚未登记，请运行安装向导")
    }
    pub fn dial(&self, p: &Peer) -> Result<Link> {
        let local = {
            let s = self.data();
            ensure!(s.trusted(p), "名册或路由已变化");
            s.profile.local_address.clone()
        };
        let c = Link::dial(&local, p, self.identity()?)?;
        ensure!(self.data().trusted(p), "设备授权已变化");
        Ok(c)
    }
    pub fn request(&self, p: &Peer, action: &str, data: Option<String>) -> Result<String> {
        let mut link = self.dial(p)?;
        link.send_control(&Control::new(action, data))?;
        let response = link.receive_control()?;
        ensure!(self.data().trusted(p), "设备已被撤销");
        response.response(action)
    }
    fn update(&self) -> Result<()> {
        let path = vault::system()?.join("status.json");
        let file = std::fs::File::open(path).context("尚未连接 MIXR 组网服务")?;
        let meta = file.metadata()?;
        ensure!(meta.len() <= 1024 * 1024, "状态文件异常");
        let stamp = meta.modified()?;
        let status: Status = serde_json::from_reader(file)?;
        let mut d = self.data();
        if status.address != d.status.address {
            d.directory.clear();
            d.revoke();
            self.refresh.store(true, Release)
        }
        d.status = status;
        d.stamp = Some(stamp);
        if !d.status.ready() || d.age() > 12000 {
            d.directory.clear();
            d.revoke();
            bail!("组网状态不可用或已过期")
        }
        Ok(())
    }
    fn roster(&self) -> Result<()> {
        let id = self.identity()?;
        let list = id.roster()?;
        let mut d = self.data();
        let d = &mut *d;
        d.directory
            .replace(&d.status.address, &id.fingerprint(), list, Instant::now())?;
        d.grants.prune(&d.directory);
        let mut p = d.profile.clone();
        if d.directory.merge(&mut p, &d.status.routes) {
            p.validate()?;
            vault::save(&vault::home()?.join("profile.v1"), &p)?;
            d.profile = p
        }
        d.message.clear();
        Ok(())
    }
    fn monitor(self: Arc<Self>) {
        let mut listener: Option<TcpListener> = None;
        let mut last = None;
        let mut next = Instant::now();
        let mut roster = None::<thread::JoinHandle<Result<()>>>;
        while !self.stop.load(Acquire) {
            if roster.as_ref().is_some_and(|t| t.is_finished()) {
                if let Err(e) = roster
                    .take()
                    .unwrap()
                    .join()
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("名册服务异常")))
                {
                    let mut d = self.data();
                    d.message = e.to_string();
                    if d.message.contains("拒绝") {
                        d.directory.clear();
                        d.revoke()
                    }
                }
            }
            if Instant::now() >= next {
                next = Instant::now() + Duration::from_millis(750);
                if let Err(e) = self.update() {
                    let mut d = self.data();
                    d.message = e.to_string();
                    d.stamp = None;
                    d.status.routes.clear();
                    d.directory.clear();
                    d.revoke();
                    listener = None
                } else {
                    if roster.is_none()
                        && (self.refresh.swap(false, AcqRel)
                            || last.is_none_or(|t: Instant| t.elapsed() >= Duration::from_secs(20)))
                    {
                        last = Some(Instant::now());
                        let s = self.clone();
                        roster = Some(thread::spawn(move || s.roster()));
                    }
                    let mut d = self.data();
                    if d.directory.members(Instant::now()).is_empty() {
                        d.revoke();
                        listener = None
                    } else {
                        let local = d.status.address.clone();
                        if listener
                            .as_ref()
                            .and_then(|l| l.local_addr().ok())
                            .is_none_or(|a| a.ip().to_string() != local)
                        {
                            listener = TcpListener::bind((local.as_str(), link::PORT))
                                .and_then(|l| {
                                    l.set_nonblocking(true)?;
                                    Ok(l)
                                })
                                .map_err(|e| d.message = e.to_string())
                                .ok();
                        }
                        let active = d.display.owner().is_some_and(|(a, f)| {
                            d.visitors
                                .values()
                                .any(|v| v.peer.matches(a, f) && v.row.rights & 1 != 0)
                        });
                        d.display.observe_media(active);
                        d.display.tick()
                    }
                }
            }
            if let Some(ref l) = listener {
                if let Ok((socket, addr)) = l.accept() {
                    if let Some(slot) = Slot::acquire(self.clone(), false) {
                        let s = self.clone();
                        thread::spawn(move || {
                            let _ = s.accept(socket, addr.ip().to_string(), slot);
                        });
                    }
                }
            }
            thread::sleep(Duration::from_millis(20))
        }
        self.data().revoke()
    }
    fn accept(self: Arc<Self>, socket: std::net::TcpStream, ip: String, slot: Slot) -> Result<()> {
        let local = socket.local_addr()?.ip().to_string();
        ensure!(link::owned(&local, &ip), "私网地址不匹配");
        let peer = self.data().directory.find(&ip).context("未登记")?.clone();
        let mut wire = Link::connect(socket, &peer, self.identity()?, true)?;
        let c = wire.receive_control()?;
        let data = c.data.as_deref().unwrap_or("");
        if c.action != "mixr-session-v1" {
            let outcome = self.data().control(&peer, &c.action, data);
            let mut reply = Control::new(&c.action, None);
            match outcome {
                Ok(v) => reply.data = Some(v),
                Err(e) => reply.error = Some(e.to_string()),
            }
            ensure!(self.data().trusted(&peer), "名册已变更");
            return wire.send_control(&reply);
        }
        ensure!(data.len() <= 2048, "请求过长");
        let open: Open = serde_json::from_str(data)?;
        let kind = open.check()?;
        let _stream = Slot::acquire(self.clone(), true).context("会话已满")?;
        drop(slot);
        let id = rand::random::<u64>();
        {
            let mut d = self.data();
            ensure!(
                !self.stop.load(Acquire) && !d.profile.block_incoming && d.trusted(&peer),
                "禁止来访"
            );
            d.grants.consume(&open.token, &peer, kind, Instant::now())?;
            if kind == Kind::Playback {
                ensure!(!d.visitors.values().any(|v| v.row.kind == kind), "已有串流");
                d.apps.launch(&open.application)?
            }
            let row = Visitor {
                id,
                address: ip,
                name: peer.name.clone(),
                kind,
                rights: open.rights,
                caps: open.rights,
                seconds: 0,
            };
            d.visitors.insert(
                id,
                Visit {
                    row,
                    since: Instant::now(),
                    peer: peer.clone(),
                },
            );
        }
        let result = crate::stream::serve(&self, &peer, id, open, &mut wire);
        self.data().visitors.remove(&id);
        if result.is_err() {
            let _ = wire.send(&mixr_media::Frame::new(
                mixr_media::Op::Failure,
                0,
                0,
                "会话已结束，请检查主机权限与设备状态。".as_bytes().to_vec(),
            ));
        }
        result
    }
}
struct Slot(Arc<Shared>, bool);
impl Slot {
    fn acquire(s: Arc<Shared>, media: bool) -> Option<Self> {
        let (n, max) = if media {
            (&s.streams, 12)
        } else {
            (&s.control_slots, 6)
        };
        n.fetch_update(AcqRel, Acquire, |v| (v < max).then_some(v + 1))
            .ok()?;
        Some(Self(s, media))
    }
}
impl Drop for Slot {
    fn drop(&mut self) {
        if self.1 {
            &self.0.streams
        } else {
            &self.0.control_slots
        }
        .fetch_sub(1, AcqRel);
    }
}
#[derive(Clone)]
pub struct Runtime {
    shared: Arc<Shared>,
    _shutdown: Arc<Shutdown>,
}
struct Shutdown(Arc<Shared>, Option<thread::JoinHandle<()>>);
impl Runtime {
    pub fn start() -> Result<Self> {
        let root = vault::home()?;
        let p = root.join("profile.v1");
        let profile: Profile = if p.try_exists()? {
            vault::load(&p)?
        } else {
            Profile::default()
        };
        profile.validate()?;
        let id = if root.join("membership.v1").is_file() {
            let id = Identity::read(&root.join("identity.v2"))?;
            let receipt: Value = vault::load(&root.join("membership.v1"))?;
            ensure!(
                receipt["Fingerprint"] == id.fingerprint(),
                "登记凭据与本机身份不匹配"
            );
            Some(id)
        } else {
            None
        };
        let message = if id.is_none() {
            "本机尚未登记，请运行安装向导。"
        } else {
            "正在连接私网…"
        }
        .into();
        let state = Mutex::new(Data {
            profile,
            status: Status::default(),
            stamp: None,
            directory: Directory::default(),
            grants: Grants::default(),
            visitors: HashMap::new(),
            message,
            apps: Apps::load()?,
            display: mixr_display::Server::default(),
        });
        let s = Arc::new(Shared {
            state,
            id,
            stop: false.into(),
            refresh: true.into(),
            control_slots: 0.into(),
            streams: 0.into(),
        });
        let worker = s.id.as_ref().map(|_| {
            let a = s.clone();
            thread::spawn(move || a.monitor())
        });
        Ok(Self {
            shared: s.clone(),
            _shutdown: Arc::new(Shutdown(s, worker)),
        })
    }
    pub fn snapshot(&self) -> Snapshot {
        let d = self.shared.data();
        Snapshot {
            profile: d.profile.clone(),
            status: d.status.clone(),
            peers: d.directory.members(Instant::now()).to_vec(),
            visitors: d
                .visitors
                .values()
                .map(|v| Visitor {
                    seconds: v.since.elapsed().as_secs(),
                    ..v.row.clone()
                })
                .collect(),
            message: d.message.clone(),
            applications: d.apps.names(),
        }
    }
    pub fn refresh(&self) {
        self.shared.refresh.store(true, Release)
    }
    pub fn save(&self, mut p: Profile) -> Result<()> {
        let mut d = self.shared.data();
        ensure!(
            p.local_address == d.profile.local_address,
            "本机地址已更新，请刷新后重试"
        );
        p.membership = d.profile.membership.clone();
        p.validate()?;
        vault::save(&vault::home()?.join("profile.v1"), &p)?;
        d.profile = p;
        if d.profile.block_incoming {
            d.revoke()
        }
        self.refresh();
        Ok(())
    }
    pub fn visitor(&self, id: u64, rights: Option<i32>) {
        let mut d = self.shared.data();
        if let Some(rights) = rights {
            if let Some(v) = d.visitors.get_mut(&id) {
                v.row.rights = rights & v.row.caps
            }
        } else {
            d.visitors.remove(&id);
        }
    }
    pub fn register(&self, name: String, path: String) -> Result<()> {
        self.shared.data().apps.register(name, path)
    }
    pub fn set_address(&self, address: Option<String>) {
        let s = self.shared.clone();
        thread::spawn(move || {
            let result = (|| -> Result<String> {
                let p = {
                    let d = s.data();
                    ensure!(
                        d.visitors.is_empty() && !d.display.busy(),
                        "请先断开活动会话"
                    );
                    d.directory
                        .members(Instant::now())
                        .iter()
                        .find(|p| p.address == d.profile.local_address)
                        .cloned()
                        .context("尚未取得最新名册")?
                };
                let assigned = s.identity()?.address(&p, address)?;
                Ok(format!(
                    "已分配 {assigned}，请从托盘的「本机维护」重启组网服务。"
                ))
            })();
            s.data().message = result.unwrap_or_else(|e| e.to_string());
            s.refresh.store(true, Release);
        });
    }
    pub fn connect(&self, d: Device, k: Kind) -> Session {
        let (tx, commands) = mpsc::sync_channel(256);
        let (events, rx) = mpsc::channel();
        let image = Arc::new(Mutex::new(None));
        let closed = Arc::new(AtomicBool::new(false));
        let session = Session {
            tx,
            rx,
            image: image.clone(),
            closed: closed.clone(),
        };
        let s = self.shared.clone();
        thread::spawn(move || {
            if let Err(e) = crate::stream::client(&s, d, k, commands, &events, &image, &closed) {
                let _ = events.send(Event::Error(e.to_string()));
            }
            let _ = events.send(Event::Closed);
        });
        session
    }
}
impl Drop for Shutdown {
    fn drop(&mut self) {
        self.0.stop.store(true, Release);
        if let Some(t) = self.1.take() {
            let _ = t.join();
        }
    }
}

impl Runtime {
    pub fn plan(&self, body: Option<Value>) -> Result<Value> {
        self.shared.identity()?.request("plan", body)
    }
    pub fn request(&self, d: &Device, action: &str, data: Option<String>) -> Result<String> {
        ensure!(
            matches!(
                action,
                "mixr-status" | "mixr-applications" | "mixr-stop-application" | "mesh-view-v1"
            ) || action.starts_with("super-"),
            "未知设备操作"
        );
        let peer = self
            .shared
            .data()
            .directory
            .find(&d.address)
            .context("设备未登记")?
            .clone();
        ensure!(peer.matches(&d.address, &d.fingerprint), "设备已变更");
        self.shared.request(&peer, action, data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn setup() -> Result<(Data, Peer)> {
        let me = Peer {
            address: "10.77.84.2".into(),
            fingerprint: "A".repeat(64),
            ..Peer::default()
        };
        let p = Peer {
            address: "10.77.84.3".into(),
            fingerprint: "B".repeat(64),
            ..Peer::default()
        };
        let mut directory = Directory::default();
        directory.replace(
            &me.address,
            &me.fingerprint,
            vec![me.clone(), p.clone()],
            Instant::now(),
        )?;
        let status = Status {
            state: "online".into(),
            address: me.address,
            ..Default::default()
        };
        Ok((
            Data {
                profile: Profile::default(),
                status,
                stamp: Some(SystemTime::now()),
                directory,
                grants: Grants::default(),
                visitors: HashMap::new(),
                message: String::new(),
                apps: Apps::default(),
                display: mixr_display::Server::default(),
            },
            p,
        ))
    }
    #[test]
    fn blocking_inbound_cancels_existing_grants_but_preserves_identity() -> Result<()> {
        let (mut d, p) = setup()?;
        let grant: Value = serde_json::from_str(&d.control(&p, "mixr-files", "")?)?;
        let token = grant["Token"].as_str().unwrap();
        assert_eq!(token.len(), 44);
        assert!(d.control(&p, "mixr-playback", "path").is_err());
        d.profile.block_incoming = true;
        d.revoke();
        assert!(d.trusted(&p));
        assert!(d.control(&p, "mixr-files", "").is_err());
        assert!(
            d.grants
                .consume(token, &p, Kind::Files, Instant::now())
                .is_err()
        );
        let mesh = d.control(&p, "mesh-view-v1", "")?;
        assert!(!mesh.contains(&p.fingerprint));
        d.stamp = Some(SystemTime::now() - Duration::from_secs(13));
        assert!(!d.trusted(&p));
        assert!(d.control(&p, "mesh-view-v1", "").is_err());
        Ok(())
    }
    #[test]
    fn display_requires_exclusive_authorized_video() -> Result<()> {
        let (mut d, p) = setup()?;
        let visitor = |id, kind| Visit {
            row: Visitor {
                id,
                kind,
                rights: if kind == Kind::Files { 0 } else { 1 },
                caps: 1,
                seconds: 0,
                address: p.address.clone(),
                name: "other".into(),
            },
            since: Instant::now(),
            peer: p.clone(),
        };
        d.visitors.insert(1, visitor(1, Kind::Files));
        assert!(!d.can_control(&p));
        d.visitors.insert(2, visitor(2, Kind::Desktop));
        assert!(d.can_control(&p));
        d.visitors.insert(3, visitor(3, Kind::Playback));
        assert!(!d.can_control(&p));
        d.visitors.remove(&2);
        d.visitors.get_mut(&3).unwrap().row.rights = 0;
        assert!(!d.can_control(&p));
        Ok(())
    }
}
