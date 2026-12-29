use super::{
    Command, Event,
    link::{Link, owned},
    runtime::Shared,
};
use anyhow::{Context, Result, bail, ensure};
use mixr_clipboard::{Clipboard, Cursor};
use mixr_core::{Control, Device, Kind, Open, Peer, valid_quality};
use mixr_media::{
    AudioCapture, AudioPlayer, Capture, Controller, Decoder, Frame, GameReceiver, GameSender,
    InputReceiver, Op, Picture, VideoConfig,
};
use mixr_transfer::{Client, Host, Notice, Request};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Acquire},
        mpsc::{Receiver, Sender},
    },
    thread,
    time::{Duration, Instant},
};
const PAUSE: Duration = Duration::from_millis(1);
fn pair_ok(s: &Shared, peer: &Peer, wire: &Link, last: &mut Option<Instant>) -> Result<()> {
    ensure!(
        !s.stop.load(Acquire) && s.data().trusted(peer),
        "设备授权已变化"
    );
    if last.is_none_or(|t| t.elapsed() >= Duration::from_millis(750)) {
        ensure!(
            owned(&wire.local.ip().to_string(), &peer.address),
            "设备路由已变化"
        );
        *last = Some(Instant::now())
    }
    Ok(())
}
pub fn serve(s: &Shared, peer: &Peer, id: u64, o: Open, wire: &mut Link) -> Result<()> {
    let kind = o.check()?;
    let mut check = None;
    let permissions = || -> Result<i32> {
        let d = s.data();
        ensure!(!d.profile.block_incoming && d.trusted(peer), "已停止来访");
        Ok(d.visitors.get(&id).context("来访已关闭")?.row.rights)
    };
    let mut rights = permissions()?;
    wire.send(&Frame::control(Op::Rights, rights, 1))?;
    if kind == Kind::Files {
        let mut files = Host::default();
        loop {
            pair_ok(s, peer, wire, &mut check)?;
            permissions()?;
            if let Some(f) = wire.poll()? {
                files.receive(f)?
            }
            if let Some(f) = files.next_frame()? {
                wire.send(&f)?
            } else {
                thread::sleep(PAUSE)
            }
        }
    }
    let game = kind == Kind::Playback;
    let mut config = VideoConfig {
        width: o.width as u32,
        height: o.height as u32,
        fps: o.fps as u32,
        kbps: o.kbps as u32,
        quality: if game { 0 } else { o.quality },
        hdr: o.hdr,
        full: o.full,
        remote_pointer: o.remote_pointer,
    };
    let mut capture = Capture::new(config)?;
    let mut pinned = None;
    if game {
        pinned = mixr_display::capture_gdi()?;
        if let Some(ref name) = pinned {
            let displays = mixr_media::monitors()?;
            let index = displays
                .iter()
                .position(|m| m.name.eq_ignore_ascii_case(name))
                .context("已选择的采集显示器不可用")?;
            capture.select(index);
        }
    }
    let mut input = InputReceiver::new();
    let mut clip = Clipboard::default();
    let mut cursor = Cursor::default();
    let mut audio = None::<AudioCapture>;
    let mut retry = Instant::now();
    let (mut active, mut sound, mut copy) = (false, true, true);
    let mut udp = None;
    if game && let Ok((sender, offer)) = GameSender::offer(wire.local, wire.remote) {
        wire.send(&offer)?;
        udp = Some(sender)
    }
    loop {
        pair_ok(s, peer, wire, &mut check)?;
        let allowed = permissions()?;
        if allowed != rights {
            rights = allowed;
            if rights & 1 == 0 {
                input.release()
            }
            wire.send(&Frame::control(Op::Rights, rights, 0))?
        }
        for _ in 0..32 {
            let Some(f) = wire.poll()? else { break };
            match f.op {
                Op::Input | Op::Gamepad if f.op != Op::Gamepad || game => {
                    if let Some(out) =
                        input.apply(&f, capture.area(), active && permissions()? & 1 != 0)?
                    {
                        wire.send(&out)?
                    }
                }
                Op::ReleaseInput => {
                    input.release();
                    active = false
                }
                Op::Clipboard if !game => {
                    if active && copy && permissions()? & 2 != 0 {
                        clip.apply(&f)?
                    }
                }
                Op::Encoding if !game && valid_quality(f.a) => {
                    config.quality = f.a;
                    capture.update(config)
                }
                Op::Display
                    if pinned.is_none()
                        && rights & 1 != 0
                        && f.a >= 0
                        && !s.data().display.busy() =>
                {
                    capture.select(f.a as usize)
                }
                Op::Command => match f.a {
                    1 => {
                        active = true;
                        config.remote_pointer = f.b == 2;
                        capture.update(config)
                    }
                    4 => sound = f.b == 1,
                    5 => copy = f.b == 1,
                    7 => {
                        if active && permissions()? & 1 != 0 && mixr_media::desktop_active() {
                            unsafe {
                                windows_sys::Win32::System::Shutdown::LockWorkStation();
                            }
                        }
                    }
                    _ => bail!("未知会话指令"),
                },
                Op::DatagramControl if game => {
                    if let Some(sender) = udp.as_mut() {
                        if sender.signal(&f).is_err() {
                            udp = None;
                            wire.send(&Frame::control(Op::Reliable, 0, 0))?;
                            capture.force_keyframe()
                        }
                    }
                }
                _ => bail!("数据与会话类型不匹配"),
            }
        }
        if let Some(f) = clip.poll(active && copy && rights & 2 != 0) {
            wire.send(&f)?
        }
        cursor.set_input_allowed(active && rights & 1 != 0);
        if let Some(f) = cursor.poll(capture.area()) {
            wire.send(&f)?
        }
        if active && sound && rights & 4 != 0 {
            if audio.is_none() && Instant::now() >= retry {
                audio = AudioCapture::new(o.channels as u32).ok();
                retry = Instant::now() + Duration::from_secs(3)
            }
            if let Some(a) = audio.as_mut() {
                match a.next_frame() {
                    Ok(Some(f)) => wire.send(&f)?,
                    Ok(None) => {}
                    Err(_) => audio = None,
                }
            }
        } else {
            audio = None
        }
        if udp.as_mut().is_some_and(|v| v.needs_keyframe()) {
            capture.force_keyframe()
        }
        if let Some(f) = capture.next_frame()? {
            permissions()?;
            let start = Instant::now();
            let sent = if let Some(sender) = udp.as_mut() {
                match sender.send(&f) {
                    Ok(sent) => sent,
                    Err(_) => {
                        udp = None;
                        capture.force_keyframe();
                        wire.send(&Frame::control(Op::Reliable, 0, 0))?;
                        continue;
                    }
                }
            } else {
                false
            };
            if !sent {
                wire.send(&f)?
            }
            capture.sent_in(start.elapsed())
        } else {
            thread::sleep(PAUSE)
        }
    }
}
fn forward_notices(files: &mut Client, events: &Sender<Event>) -> Result<()> {
    while let Some(n) = files.notice() {
        publish(
            events,
            match n {
                Notice::Files(path, entries) => Event::Files(path, entries),
                Notice::Progress(now, total) => Event::Progress(now, total),
                Notice::Done => Event::Done,
                Notice::Conflict(path) => Event::Conflict(path),
            },
        )?
    }
    Ok(())
}
fn publish(tx: &Sender<Event>, e: Event) -> Result<()> {
    tx.send(e).map_err(|_| anyhow::anyhow!("窗口已关闭"))
}
fn send_request(c: Command, files: &mut Client) -> Result<Option<Frame>> {
    files.start(match c {
        Command::Upload {
            local,
            remote,
            replace,
        } => Request::Upload {
            local,
            remote,
            replace,
        },
        Command::Download {
            local,
            remote,
            bytes,
            replace,
        } => Request::Download {
            local,
            remote,
            bytes,
            replace,
        },
        Command::List(p) => Request::List(p),
        Command::Mkdir(p) => Request::Mkdir(p),
        Command::Cancel => return Ok(files.cancel()),
        _ => return Ok(None),
    })
}
fn picture(
    decoder: &mut Decoder,
    f: &Frame,
    image: &Mutex<Option<Picture>>,
    first: &mut bool,
    events: &Sender<Event>,
) -> Result<()> {
    if let Some(p) = decoder.decode(f)? {
        *image.lock().unwrap() = Some(p);
        if !*first {
            *first = true;
            publish(events, Event::Ready)?
        }
    }
    Ok(())
}
pub fn client(
    s: &Arc<Shared>,
    d: Device,
    k: Kind,
    cmd: Receiver<Command>,
    events: &Sender<Event>,
    image: &Mutex<Option<Picture>>,
    closed: &AtomicBool,
) -> Result<()> {
    let p = {
        let data = s.data();
        let p = data
            .directory
            .find(&d.address)
            .context("此设备未登记或离线")?;
        ensure!(p.matches(&d.address, &d.fingerprint), "设备身份已变化");
        p.clone()
    };
    let result = s.request(&p, k.action(), None)?;
    let grant: serde_json::Value = serde_json::from_str(&result)?;
    let open = Open::new(
        k,
        grant["Token"].as_str().context("未收到会话票据")?.into(),
        &d,
    )?;
    ensure!(!closed.load(Acquire), "已取消");
    let mut wire = s.dial(&p)?;
    wire.send_control(&Control::new(
        "mixr-session-v1",
        Some(serde_json::to_string(&open)?),
    ))?;
    let mut remote_pointer = d.remote_pointer;
    let mut active = true;
    let mut rights = 0;
    let mut admitted = false;
    let mut first = false;
    let mut payload_bytes = 0_u64;
    let mut sample = Instant::now();
    let mut audio = None::<AudioPlayer>;
    let mut sound = true;
    let mut copy = true;
    let mut clip = Clipboard::default();
    let mut files = Client::default();
    let mut decoder = Decoder::new();
    let mut controller = Controller::new();
    let game = k == Kind::Playback;
    let file = k == Kind::Files;
    let mut udp = None;
    let mut last = None;
    let mut controls = Vec::<thread::JoinHandle<()>>::new();
    while !closed.load(Acquire) {
        pair_ok(s, &p, &wire, &mut last)?;
        let mut worked = false;
        for _ in 0..16 {
            let Some(f) = wire.poll()? else { break };
            worked = true;
            match f.op {
                Op::Rights => {
                    ensure!(f.a >= 0 && f.a & !open.rights == 0, "无效会话权限");
                    rights = f.a;
                    publish(events, Event::Rights(rights))?;
                    if !admitted {
                        ensure!(f.b == 1, "会话未获准");
                        admitted = true;
                        if file {
                            publish(events, Event::Ready)?
                        } else {
                            wire.send(&Frame::control(
                                Op::Command,
                                1,
                                if remote_pointer { 2 } else { 1 },
                            ))?
                        }
                    }
                }
                _ if !admitted => bail!("会话未授权"),
                _ if file => {
                    if let Err(e) = files.receive(f) {
                        if let Some(cancel) = files.cancel() {
                            wire.send(&cancel)?
                        }
                        publish(events, Event::Error(e.to_string()))?
                    }
                }
                Op::Video => {
                    if !udp.as_ref().is_some_and(GameReceiver::live) {
                        payload_bytes += f.data.len() as u64;
                        picture(&mut decoder, &f, image, &mut first, events)?
                    }
                }
                Op::Audio => {
                    if rights & 4 != 0 && active && sound {
                        if audio.is_none() {
                            audio = AudioPlayer::new(open.channels as u32).ok()
                        }
                        if let Some(a) = audio.as_mut() {
                            if a.play(&f).is_err() {
                                audio = None
                            }
                        }
                    }
                }
                Op::Cursor => publish(events, Event::Cursor(mixr_clipboard::decode_cursor(&f)?))?,
                Op::Encoding | Op::Display => {}
                Op::Feedback if game => controller.feedback(f.a),
                Op::Clipboard if !game => {
                    if rights & 2 != 0 && active && copy {
                        clip.apply(&f)?
                    }
                }
                Op::DatagramOffer if game => {
                    match GameReceiver::accept(wire.local, wire.remote, &f) {
                        Ok((r, signal)) => {
                            udp = Some(r);
                            wire.send(&signal)?
                        }
                        Err(_) => wire.send(&Frame::control(Op::DatagramControl, 4, 0))?,
                    }
                }
                Op::Reliable if game => {
                    udp = None;
                    decoder = Decoder::new()
                }
                _ => bail!("意外的会话操作"),
            }
        }
        if !file && sample.elapsed() >= Duration::from_secs(1) {
            let rate = payload_bytes as f64 * 8.0 / sample.elapsed().as_secs_f64() / 1_000_000.;
            publish(events, Event::Bitrate(rate))?;
            sample = Instant::now();
            payload_bytes = 0;
        }
        if let Some(ms) = wire.latency.take() {
            publish(events, Event::Latency(ms))?
        }
        if !admitted {
            thread::sleep(PAUSE);
            continue;
        }
        if let Some(r) = udp.as_mut() {
            match r.poll() {
                Ok(Some(f)) => {
                    if f.op == Op::Video {
                        payload_bytes += f.data.len() as u64;
                        if picture(&mut decoder, &f, image, &mut first, events).is_err() {
                            decoder = Decoder::new();
                            wire.send(&Frame::control(Op::DatagramControl, 3, 0))?
                        }
                    } else {
                        wire.send(&f)?
                    }
                }
                Err(_) => {
                    udp = None;
                    wire.send(&Frame::control(Op::DatagramControl, 4, 0))?;
                    decoder = Decoder::new()
                }
                Ok(None) => {}
            }
        }
        for _ in 0..32 {
            let Ok(c) = cmd.try_recv() else { break };
            if file {
                match send_request(c, &mut files) {
                    Ok(Some(f)) => wire.send(&f)?,
                    Err(e) => publish(events, Event::Error(e.to_string()))?,
                    _ => {}
                }
                continue;
            }
            let f = match c {
                Command::Release | Command::Focus(false) => {
                    active = false;
                    Some(Frame::control(Op::ReleaseInput, 0, 0))
                }
                Command::Pointer(v) => {
                    remote_pointer = v;
                    active.then_some(Frame::control(Op::Command, 1, if v { 2 } else { 1 }))
                }
                Command::Focus(true) => {
                    active = true;
                    Some(Frame::control(
                        Op::Command,
                        1,
                        if remote_pointer { 2 } else { 1 },
                    ))
                }
                Command::Audio(v) => {
                    sound = v;
                    Some(Frame::control(Op::Command, 4, v as i32))
                }
                Command::Clipboard(v) if !game => {
                    copy = v;
                    Some(Frame::control(Op::Command, 5, v as i32))
                }
                Command::Input(i) if active && rights & 1 != 0 => i.frame().ok(),
                Command::Quality(q) if !game && valid_quality(q) => {
                    Some(Frame::control(Op::Encoding, q, 0))
                }
                Command::Display(i) if rights & 1 != 0 => Some(Frame::control(Op::Display, i, 0)),
                Command::Control(action, data)
                    if action.starts_with("super-")
                        || matches!(
                            action.as_str(),
                            "mixr-applications" | "mixr-stop-application"
                        ) =>
                {
                    controls.retain(|t| !t.is_finished());
                    if controls.len() < 4 {
                        let s = s.clone();
                        let p = p.clone();
                        let e = events.clone();
                        controls.push(thread::spawn(move || {
                            let _ = e.send(match s.request(&p, &action, Some(data)) {
                                Ok(v) => Event::Reply(action, v),
                                Err(err) => Event::Error(err.to_string()),
                            });
                        }));
                    }
                    None
                }
                _ => None,
            };
            if let Some(f) = f {
                wire.send(&f)?
            }
        }
        if file {
            match files.next_frame() {
                Ok(Some(f)) => {
                    wire.send(&f)?;
                    worked = true
                }
                Err(e) => {
                    if let Some(cancel) = files.cancel() {
                        wire.send(&cancel)?
                    }
                    publish(events, Event::Error(e.to_string()))?
                }
                _ => {}
            }
            forward_notices(&mut files, events)?;
        } else {
            if game && let Some(f) = controller.poll(active && rights & 1 != 0) {
                wire.send(&f)?
            }
            if let Some(f) = clip.poll(active && copy && rights & 2 != 0) {
                wire.send(&f)?
            }
            if !sound || !active || rights & 4 == 0 {
                audio = None
            }
        }
        if !worked {
            thread::sleep(PAUSE)
        }
    }
    if !file {
        if s.data().profile.lock_on_leave && rights & 1 != 0 {
            wire.send(&Frame::control(Op::Command, 7, 0))?
        }
        let _ = wire.send(&Frame::control(Op::ReleaseInput, 0, 0));
    }
    Ok(())
}
