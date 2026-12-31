use crate::{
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
    pub stop: Arc<AtomicBool>,
    pub since: Instant,
    pub peer: Peer,
    pub capture: CaptureTarget,
    pub lock_on_leave: bool,
    unverified_since: Option<Instant>,
}
/// Published by the encoder after resolving the actual Windows output.
/// Never accept the remote peer's list of occupied displays.
#[derive(Clone, Default)]
pub(crate) struct CaptureTarget {
    pub gdi: Arc<Mutex<Option<String>>>,
    pub strict: Arc<AtomicBool>,
    pub paused: Arc<AtomicBool>,
    pub extension: Option<String>,
}
impl Visit {
    fn check_output(&mut self, authorized: bool, resolved: Option<&str>, now: Instant) {
        if !authorized {
            self.stop.store(true, Release);
            return;
        }
        if let Some(name) = resolved {
            if self
                .capture
                .gdi
                .lock()
                .unwrap()
                .as_ref()
                .is_some_and(|s| !s.eq_ignore_ascii_case(name))
            {
                self.stop.store(true, Release);
                return;
            }
            self.unverified_since = None;
            self.capture.paused.store(false, Release);
        } else {
            // Windows may briefly report an incomplete topology after removing
            // a neighboring display. Never capture or inject against stale bounds.
            self.capture.paused.store(true, Release);
            let since = self.unverified_since.get_or_insert(now);
            if now.duration_since(*since) >= Duration::from_secs(2) {
                self.stop.store(true, Release);
            }
        }
    }
}
impl Drop for Visit {
    fn drop(&mut self) {
        // A removed visitor may still have an encoding thread in a driver call.
        self.stop.store(true, Release);
    }
}
pub(crate) struct Data {
    pub profile: Profile,
    pub status: Status,
    pub stamp: Option<SystemTime>,
    pub directory: Directory,
    pub grants: Grants,
    pub visitors: HashMap<u64, Visit>,
    pub message: String,
    release_display: bool,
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
    fn video(&self) -> impl Iterator<Item = &Visit> {
        self.visitors
            .values()
            .filter(|v| v.row.kind == Kind::Playback)
    }
    fn can_control(&self, peer: &Peer) -> bool {
        self.video().any(|v| !v.stop.load(Acquire))
            && self.video().all(|v| {
                v.peer.matches(&peer.address, &peer.fingerprint)
                    && v.row.rights & rights::DISPLAY != 0
            })
    }
    fn occupied(&self) -> Result<Vec<String>> {
        let mut streams = self
            .video()
            .filter(|v| !v.stop.load(Acquire))
            .collect::<Vec<_>>();
        streams.sort_by_key(|v| v.since);
        streams
            .into_iter()
            .map(|v| {
                ensure!(
                    !v.capture.paused.load(Acquire),
                    "显示器正在切换，请稍后重试"
                );
                v.capture
                    .gdi
                    .lock()
                    .unwrap()
                    .clone()
                    .context("显示器正在切换，请稍后重试")
            })
            .collect()
    }
    fn freeze_outputs(&self, on: bool) {
        for v in self.video() {
            v.capture.strict.store(on, Release);
        }
    }
    fn revoke(&mut self) {
        self.grants.clear();
        self.visitors.clear();
        self.release_display = true;
    }
    fn control(&mut self, peer: &Peer, action: &str, data: &str) -> Result<String> {
        ensure!(self.trusted(peer), "设备授权已过期");
        if action == "mesh-view-v1" {
            return self.directory.mesh(&self.status, self.age());
        }
        ensure!(!self.profile.block_incoming, "此电脑已暂停远程访问");
        ensure!(data.is_empty(), "不接受额外参数");
        match action {
            "mixr-status" => Ok("11".into()),
            _ => {
                let k = Kind::from_action(action).context("未知操作")?;
                let token = self.grants.issue(peer, k, Instant::now())?;
                let mut grant = json!({"Token":token});
                if k == Kind::Playback {
                    grant["Volume"] = json!(true);
                    grant["MicrophoneCable"] = json!(true);
                    grant["ListenOnly"] = json!(true);
                    grant["DisplayTabs"] = json!(true);
                } else if k == Kind::Files {
                    grant["FileEdits"] = json!(true);
                }
                Ok(grant.to_string())
            }
        }
    }
    fn admit(&mut self, peer: &Peer, open: &Open, output: Option<String>) -> Result<u64> {
        let kind = open.check()?;
        ensure!(
            !self.profile.block_incoming && self.trusted(peer),
            "禁止来访"
        );
        let now = Instant::now();
        self.grants.consume(&open.token, peer, kind, now)?;
        let mut rights = open.rights;
        let mut caps = open.rights;
        if let Some(token) = &open.extension {
            ensure!(self.can_control(peer), "没有同一设备的显示器控制权限");
            let name = output.as_ref().context("扩展显示器授权无效")?;
            for v in self.video().filter(|v| !v.stop.load(Acquire)) {
                ensure!(
                    v.capture.extension.as_ref() != Some(token)
                        && v.capture
                            .gdi
                            .lock()
                            .unwrap()
                            .as_ref()
                            .is_some_and(|s| !s.eq_ignore_ascii_case(name)),
                    "该显示器已在串流或正在切换"
                );
                // Opening another tab cannot regain permissions removed on the host.
                rights &= v.row.rights;
                caps &= v.row.caps;
            }
        } else if kind == Kind::Playback {
            ensure!(self.video().next().is_none(), "已有串流");
        }
        let id = rand::random::<u64>();
        let row = Visitor {
            id,
            address: peer.address.clone(),
            name: peer.name.clone(),
            kind,
            rights,
            caps,
            seconds: 0,
        };
        self.visitors.insert(
            id,
            Visit {
                stop: Arc::new(AtomicBool::new(false)),
                row,
                since: now,
                peer: peer.clone(),
                capture: CaptureTarget {
                    gdi: Arc::new(Mutex::new(output)),
                    extension: open.extension.clone(),
                    ..Default::default()
                },
                lock_on_leave: false,
                unverified_since: None,
            },
        );
        Ok(id)
    }

    fn visitor(&mut self, id: u64, rights: Option<i32>) {
        let Some(visit) = self.visitors.get(&id) else {
            return;
        };
        let video = visit.row.kind == Kind::Playback;
        // A single visitor controls the whole desktop, including every window
        // opened on this connection. File permissions are always independent.
        self.visitors.retain(|&key, v| {
            if key != id && !(video && v.row.kind == Kind::Playback) {
                return true;
            }
            if let Some(rights) = rights {
                v.row.rights = rights & v.row.caps;
                return v.capture.extension.is_none() || v.row.rights & rights::DISPLAY != 0;
            }
            false
        });
        if video && rights.is_none_or(|mask| mask & rights::DISPLAY == 0) {
            self.release_display = true;
        }
    }

    fn finish_video(&mut self, id: u64) -> Option<(Visit, bool)> {
        let stream = self.visitors.remove(&id)?;
        Some((stream, self.video().next().is_none()))
    }
}
pub(crate) struct Shared {
    pub state: Mutex<Data>,
    // Driver operations can take seconds. Never wait on this lock while
    // holding state, which is also needed for every input and media packet.
    pub display: Mutex<mixr_display::Server>,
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
        if action.starts_with("super-") {
            link.display_timeout()?;
        }
        link.send_control(&Control::new(action, data))?;
        let response = link.receive_control()?;
        ensure!(self.data().trusted(p), "设备已被撤销");
        response.response(action)
    }
    fn release_revoked(&self, display: &mut mixr_display::Server) -> Result<()> {
        let release = std::mem::take(&mut self.data().release_display);
        if release {
            display.release()?;
            self.data().freeze_outputs(false);
        }
        Ok(())
    }
    fn control(&self, peer: &Peer, action: &str, data: &str) -> Result<String> {
        if !action.starts_with("super-") {
            return self.data().control(peer, action, data);
        }
        let mut display = self.display.lock().unwrap();
        self.release_revoked(&mut display)?;
        let (can, request) = {
            let d = self.data();
            ensure!(
                d.trusted(peer) && !d.profile.block_incoming,
                "设备授权已过期"
            );
            let can = d.can_control(peer);
            if action == "super-end" {
                for v in d.video() {
                    if v.peer.matches(&peer.address, &peer.fingerprint)
                        && v.capture.extension.as_deref() == Some(data)
                    {
                        v.stop.store(true, Release);
                    }
                }
            }
            let request = if action == "super-extend" {
                ensure!(can, "没有可控制的活动视频会话");
                let mut req: mixr_display::ExtendRequest = serde_json::from_str(data)?;
                req.occupied = d.occupied()?;
                let payload = serde_json::to_string(&req)?;
                d.freeze_outputs(true);
                Some(payload)
            } else {
                None
            };
            (can, request)
        };
        let result = display.handle(
            &peer.address,
            &peer.fingerprint,
            action,
            request.as_deref().unwrap_or(data),
            can,
        );
        // Display setup may have raced a revocation or a host-side disconnect.
        self.release_revoked(&mut display)?;
        let d = self.data();
        d.freeze_outputs(display.has_extensions());
        ensure!(
            action == "super-end" || (d.trusted(peer) && d.can_control(peer)),
            "显示器权限已撤销"
        );
        result
    }
    fn tick_display(&self) -> Result<()> {
        let Ok(mut display) = self.display.try_lock() else {
            return Ok(());
        };
        self.release_revoked(&mut display)?;
        let active = display.owner().is_some_and(|(a, f)| {
            self.data()
                .video()
                .any(|v| v.peer.matches(a, f) && v.row.rights & rights::DISPLAY != 0)
        });
        display.observe_media(active);
        display.tick();
        let extensions = {
            let d = self.data();
            d.freeze_outputs(display.has_extensions());
            d.video()
                .filter_map(|v| Some((v.row.id, v.peer.clone(), v.capture.extension.clone()?)))
                .collect::<Vec<_>>()
        };
        for (id, peer, token) in extensions {
            let current = display
                .extension_gdi(&peer.address, &peer.fingerprint, &token)
                .ok();
            let authorized = display.extension_alive(&peer.address, &peer.fingerprint, &token);
            if let Some(v) = self.data().visitors.get_mut(&id) {
                v.check_output(authorized, current.as_deref(), Instant::now());
            }
        }
        Ok(())
    }
    fn admit(&self, peer: &Peer, open: &Open) -> Result<u64> {
        if open.check()? == Kind::Files {
            return self.data().admit(peer, open, None);
        }
        let mut display = self.display.lock().unwrap();
        self.release_revoked(&mut display)?;
        let output = open
            .extension
            .as_ref()
            .map(|token| display.extension_gdi(&peer.address, &peer.fingerprint, token))
            .transpose()?;
        let mut d = self.data();
        ensure!(!self.stop.load(Acquire) && !d.release_display, "禁止来访");
        d.admit(peer, open, output)
    }
    fn finish(&self, id: u64, kind: Kind) {
        if kind == Kind::Files {
            self.data().visitors.remove(&id);
            return;
        }
        let mut display = self.display.lock().unwrap();
        let Some((visit, last)) = self.data().finish_video(id) else {
            return;
        };
        let result = if last {
            display.release()
        } else if let Some(token) = &visit.capture.extension {
            display.handle(
                &visit.peer.address,
                &visit.peer.fingerprint,
                "super-end",
                token,
                false,
            )
        } else {
            display.release_primary()
        };
        if let Err(e) = result {
            self.data().message = e.to_string();
        }
        self.data().freeze_outputs(display.has_extensions());
        if last
            && visit.lock_on_leave
            && visit.row.rights & rights::KEYBOARD != 0
            && mixr_media::desktop_active()
        {
            unsafe {
                windows_sys::Win32::System::Shutdown::LockWorkStation();
            }
        }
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
                    }
                }
                if let Err(e) = self.tick_display() {
                    self.data().message = e.to_string();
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
        self.data().revoke();
        let _ = self.display.lock().unwrap().release();
    }
    fn accept(self: Arc<Self>, socket: std::net::TcpStream, ip: String, slot: Slot) -> Result<()> {
        let local = socket.local_addr()?.ip().to_string();
        ensure!(link::owned(&local, &ip), "私网地址不匹配");
        let peer = self.data().directory.find(&ip).context("未登记")?.clone();
        let mut wire = Link::connect(socket, &peer, self.identity()?, true)?;
        let c = wire.receive_control()?;
        let data = c.data.as_deref().unwrap_or("");
        if c.action != "mixr-session-v2" {
            let outcome = self.control(&peer, &c.action, data);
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
        let _stream = Slot::acquire(self.clone(), true).context("会话已满")?;
        drop(slot);
        let kind = open.check()?;
        ensure!(!self.stop.load(Acquire), "禁止来访");
        let id = self.admit(&peer, &open);
        let id = match id {
            Ok(id) => id,
            Err(e) => {
                let _ = wire.send(&mixr_media::Frame::new(
                    mixr_media::Op::Failure,
                    0,
                    0,
                    e.to_string().into_bytes(),
                ));
                return Err(e);
            }
        };
        let result = crate::stream::serve(&self, &peer, id, open, &mut wire);
        self.finish(id, kind);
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
            release_display: false,
        });
        let s = Arc::new(Shared {
            state,
            display: Mutex::new(mixr_display::Server::default()),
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
        let primary = d.video().min_by_key(|v| v.since).map(|v| v.row.id);
        Snapshot {
            profile: d.profile.clone(),
            status: d.status.clone(),
            peers: d.directory.members(Instant::now()).to_vec(),
            visitors: d
                .visitors
                .values()
                .filter(|v| v.row.kind != Kind::Playback || Some(v.row.id) == primary)
                .map(|v| Visitor {
                    seconds: v.since.elapsed().as_secs(),
                    ..v.row.clone()
                })
                .collect(),
            message: d.message.clone(),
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
        self.shared.data().visitor(id, rights);
    }
    pub fn set_address(&self, address: Option<String>) {
        let s = self.shared.clone();
        thread::spawn(move || {
            let result = (|| -> Result<String> {
                let p = {
                    let display = s.display.lock().unwrap();
                    let d = s.data();
                    ensure!(d.visitors.is_empty() && !display.busy(), "请先断开活动会话");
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
        self.open(d, k, None)
    }
    /// The host binds the second stream to the granted output before capture begins.
    pub fn connect_extension(&self, d: Device, token: String) -> Session {
        self.open(d, Kind::Playback, Some(token))
    }
    fn open(&self, d: Device, k: Kind, extension: Option<String>) -> Session {
        let (tx, commands) = mpsc::sync_channel(1024);
        let (events, rx) = mpsc::channel();
        let image = Arc::new(Mutex::new(None));
        let state = Arc::new(SessionState::default());
        let presentation = mixr_media::Presentation::default();
        let session = Session {
            presentation: presentation.clone(),
            tx,
            rx,
            image: image.clone(),
            state: state.clone(),
        };
        let s = self.shared.clone();
        thread::spawn(move || {
            if let Err(e) = crate::stream::client(
                &s,
                d,
                k,
                extension,
                commands,
                &events,
                image,
                presentation,
                &state,
            ) {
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
            matches!(action, "mixr-status" | "mesh-view-v1") || action.starts_with("super-"),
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
        let other = Peer {
            address: "10.77.84.4".into(),
            fingerprint: "C".repeat(64),
            ..Peer::default()
        };
        let mut directory = Directory::default();
        directory.replace(
            &me.address,
            &me.fingerprint,
            vec![me.clone(), p.clone(), other],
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
                release_display: false,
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
        assert!(d.control(&p, Kind::Playback.action(), "path").is_err());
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
    fn primary_stream_is_exclusive_and_file_transfers_remain_independent() -> Result<()> {
        let (mut d, p) = setup()?;
        let connect = |d: &mut Data, kind: Kind| -> Result<u64> {
            let grant: Value = serde_json::from_str(&d.control(&p, kind.action(), "")?)?;
            assert_eq!(
                grant["Volume"].as_bool(),
                (kind == Kind::Playback).then_some(true)
            );
            assert_eq!(
                grant["MicrophoneCable"].as_bool(),
                (kind == Kind::Playback).then_some(true)
            );
            assert_eq!(
                grant["ListenOnly"].as_bool(),
                (kind == Kind::Playback).then_some(true)
            );
            assert_eq!(
                grant["DisplayTabs"].as_bool(),
                (kind == Kind::Playback).then_some(true)
            );
            assert_eq!(
                grant["FileEdits"].as_bool(),
                (kind == Kind::Files).then_some(true)
            );
            let token = grant["Token"].as_str().unwrap();
            let open = Open::new(kind, token.to_owned(), &Device::default())?;
            d.admit(&p, &open, None)
        };
        let file = connect(&mut d, Kind::Files)?;
        assert_eq!(d.visitors[&file].row.rights, 0);
        assert!(!d.can_control(&p));
        let stream = connect(&mut d, Kind::Playback)?;
        assert_eq!(d.visitors[&stream].row.rights, rights::ALL);
        assert!(d.can_control(&p));
        assert!(connect(&mut d, Kind::Playback).is_err());
        connect(&mut d, Kind::Files)?;
        d.visitors.get_mut(&stream).unwrap().row.rights = rights::KEYBOARD;
        assert!(!d.can_control(&p));
        d.visitors.get_mut(&stream).unwrap().row.rights = rights::DISPLAY;
        assert!(d.can_control(&p));
        d.visitors.remove(&stream);
        assert!(!d.can_control(&p));
        connect(&mut d, Kind::Playback)?;
        Ok(())
    }

    fn playback(d: &mut Data, p: &Peer, grant: Option<&str>, output: Option<&str>) -> Result<u64> {
        let ticket = d.grants.issue(p, Kind::Playback, Instant::now())?;
        let mut open = Open::new(Kind::Playback, ticket, &Device::default())?;
        open.extension = grant.map(str::to_owned);
        d.admit(p, &open, output.map(str::to_owned))
    }

    #[test]
    fn extensions_require_a_live_owner_a_grant_and_an_unused_output() -> Result<()> {
        let (mut d, peer) = setup()?;
        let second = token()?;
        let third = token()?;
        assert!(playback(&mut d, &peer, Some(&second), Some("screen2")).is_err());
        let first = playback(&mut d, &peer, None, None)?;
        assert!(d.occupied().is_err());
        *d.visitors[&first].capture.gdi.lock().unwrap() = Some("SCREEN1".into());
        assert!(!d.can_control(&Peer {
            fingerprint: "C".repeat(64),
            ..peer.clone()
        }));
        assert!(playback(&mut d, &peer, Some(&second), None).is_err());
        assert!(playback(&mut d, &peer, Some(&second), Some("screen1")).is_err());
        d.visitor(first, Some(rights::DISPLAY | rights::AUDIO));
        let next = playback(&mut d, &peer, Some(&second), Some("screen2"))?;
        assert_eq!(
            d.visitors[&next].row.rights,
            rights::DISPLAY | rights::AUDIO
        );
        assert!(playback(&mut d, &peer, Some(&second), Some("screen3")).is_err());
        let last = playback(&mut d, &peer, Some(&third), Some("screen3"))?;
        let mut occupied = d.occupied()?;
        occupied.sort();
        assert_eq!(occupied, ["SCREEN1", "screen2", "screen3"]);
        d.freeze_outputs(true);
        assert!(d.video().all(|v| v.capture.strict.load(Acquire)));
        assert!(!d.finish_video(first).unwrap().1);
        assert!(d.can_control(&peer));
        assert!(!d.finish_video(next).unwrap().1);
        assert!(d.finish_video(last).unwrap().1);
        assert!(!d.can_control(&peer));
        Ok(())
    }

    #[test]
    fn incomplete_topology_pauses_only_the_affected_stream_and_revocation_is_immediate()
    -> Result<()> {
        let (mut d, peer) = setup()?;
        let main = playback(&mut d, &peer, None, None)?;
        *d.visitors[&main].capture.gdi.lock().unwrap() = Some("main".into());
        let second = playback(&mut d, &peer, Some(&token()?), Some("second"))?;
        let third = playback(&mut d, &peer, Some(&token()?), Some("third"))?;
        let now = Instant::now();
        let v = d.visitors.get_mut(&second).unwrap();
        v.check_output(true, None, now);
        assert!(v.capture.paused.load(Acquire) && !v.stop.load(Acquire));
        assert!(d.occupied().is_err());
        let v = d.visitors.get_mut(&second).unwrap();
        v.check_output(true, Some("SECOND"), now + Duration::from_secs(1));
        assert!(!v.capture.paused.load(Acquire) && !v.stop.load(Acquire));
        v.check_output(true, None, now + Duration::from_secs(2));
        assert!(!v.stop.load(Acquire));
        v.check_output(true, None, now + Duration::from_secs(4));
        assert!(v.stop.load(Acquire));
        let v = d.visitors.get_mut(&third).unwrap();
        v.check_output(false, None, now);
        assert!(v.stop.load(Acquire));
        assert!(!d.visitors[&main].stop.load(Acquire));
        assert!(!d.visitors[&main].capture.paused.load(Acquire));
        Ok(())
    }

    #[test]
    fn ending_a_grant_cannot_stop_a_sibling_or_another_controllers_display() -> Result<()> {
        let (mut d, owner) = setup()?;
        let other = d.directory.find("10.77.84.4").unwrap().clone();
        let main = playback(&mut d, &owner, None, None)?;
        *d.visitors[&main].capture.gdi.lock().unwrap() = Some("main".into());
        let grant = token()?;
        assert!(playback(&mut d, &other, Some(&grant), Some("second")).is_err());
        let second = playback(&mut d, &owner, Some(&grant), Some("second"))?;
        let third = playback(&mut d, &owner, Some(&token()?), Some("third"))?;
        let runtime = Shared {
            state: Mutex::new(d),
            display: Mutex::default(),
            id: None,
            stop: false.into(),
            refresh: false.into(),
            control_slots: 0.into(),
            streams: 0.into(),
        };
        // The peer is registered and has an independent, valid ticket. An
        // arbitrary extension token still cannot bind a secondary capture.
        let ticket = runtime
            .data()
            .grants
            .issue(&owner, Kind::Playback, Instant::now())?;
        let mut open = Open::new(Kind::Playback, ticket, &Device::default())?;
        open.extension = Some(token()?);
        assert!(runtime.admit(&owner, &open).is_err());
        runtime.control(&other, "super-end", &grant)?;
        runtime.control(&owner, "super-end", &token()?)?;
        assert!(runtime.data().video().all(|v| !v.stop.load(Acquire)));
        runtime.control(&owner, "super-end", &grant)?;
        assert!(runtime.data().visitors[&second].stop.load(Acquire));
        runtime.finish(second, Kind::Playback);
        let d = runtime.data();
        assert!(d.can_control(&owner));
        assert!(!d.visitors[&main].stop.load(Acquire));
        assert!(!d.visitors[&third].stop.load(Acquire));
        assert_eq!(
            d.visitors[&main].capture.gdi.lock().unwrap().as_deref(),
            Some("main")
        );
        Ok(())
    }

    #[test]
    fn visitor_permission_changes_and_disconnect_apply_to_all_display_tabs() -> Result<()> {
        let (mut d, peer) = setup()?;
        let first = playback(&mut d, &peer, None, None)?;
        *d.visitors[&first].capture.gdi.lock().unwrap() = Some("screen1".into());
        let second = playback(&mut d, &peer, Some(&token()?), Some("screen2"))?;
        let stopped = d.visitors[&second].stop.clone();
        d.visitor(first, Some(rights::DISPLAY));
        assert!(d.video().all(|v| v.row.rights == rights::DISPLAY));
        d.visitor(first, Some(rights::AUDIO));
        assert!(stopped.load(Acquire) && d.release_display);
        assert_eq!(d.video().count(), 1);
        assert!(playback(&mut d, &peer, Some(&token()?), Some("screen2")).is_err());
        d.visitor(first, Some(rights::ALL));
        playback(&mut d, &peer, Some(&token()?), Some("screen2"))?;
        d.visitor(first, None);
        assert_eq!(d.video().count(), 0);
        Ok(())
    }
}
