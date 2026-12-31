//! One controller per host, with an independent video stream per granted display.
mod cursor;
mod video;
use super::{
    Command, Event,
    channels::{
        Channels, listen,
        microphone::{self, Microphone},
        volume,
    },
    link::{Link, owned},
    runtime::Shared,
};
use anyhow::{Context, Result, bail, ensure};
use cursor::Cursor;
use mixr_core::{Control, Device, Kind, Open, Peer, rights::*};
use mixr_media::{
    Capture, Controller, Decoder, Frame, GameReceiver, GameSender, InputReceiver, Op, Picture,
    Presentation, VideoConfig,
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
use video::{Change, Format, Image, Player, Source};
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
        let visit = d.visitors.get(&id).context("来访已关闭")?;
        ensure!(!visit.stop.load(Acquire), "显示器已断开");
        Ok(visit.row.rights)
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

    let mut o = o;
    wire.begin_stream()?;
    let (stop, target) = {
        let d = s.data();
        let v = d.visitors.get(&id).context("来访已关闭")?;
        (v.stop.clone(), v.capture.clone())
    };
    wire.send_owned(cursor::offer())?;
    let source = Source::new(&o, wire, stop, target)?;
    let mut input = InputReceiver::new();
    let mut cursor = Cursor::default();
    let mut channels = Channels::new(true);
    let mut mic = Microphone::default();
    // Focus gates key/mouse injection only. Moving onto a toolbar must not
    // interrupt sound, discard the controller, or reset clipboard history.
    let mut focus = false;
    let mut foreground = false;
    let mut selected = false;
    let mut previous = 0;
    loop {
        pair_ok(s, peer, wire, &mut check)?;
        let now = permissions()?;
        if now != rights {
            rights = now;
            wire.send(&Frame::control(Op::Rights, rights, 0))?;
        }
        let mut worked = false;
        for _ in 0..64 {
            let active = effective(
                rights,
                o.enabled,
                selected,
                foreground && !source.paused(),
                focus,
            );
            if previous & KEYBOARD != 0 && active & KEYBOARD == 0 {
                input.release_keyboard();
            }
            if previous & GAMEPAD != 0 && active & GAMEPAD == 0 {
                input.release_gamepad();
            }
            previous = active;
            channels.volume_permission(rights, selected);
            channels.update(active, o.channels as u32);
            let Some(f) = wire.poll()? else { break };
            worked = true;
            match f.op {
                Op::Input | Op::Gamepad => {
                    let flag = if f.op == Op::Gamepad {
                        GAMEPAD
                    } else {
                        KEYBOARD
                    };
                    if let Some(feedback) =
                        input.apply(&f, source.area(), active & permissions()? & flag != 0)?
                    {
                        wire.send(&feedback)?;
                    }
                }
                Op::ReleaseInput => {
                    focus = false;
                    input.release_keyboard();
                }
                Op::Clipboard => {
                    if active & permissions()? & CLIPBOARD != 0 {
                        channels.receive(f);
                    }
                }
                Op::Audio => mic.receive(f, volume::allowed(permissions()?, selected)),
                Op::Encoding => {
                    let format: Format = serde_json::from_slice(&f.data)?;
                    let format = format.configure(&mut o.clone())?;
                    source.change(Change::Configure(format, f.a))?;
                }
                Op::Display => {
                    if !source.pinned
                        && permissions()? & DISPLAY != 0
                        && (0..128).contains(&f.a)
                        && s.display.try_lock().is_ok_and(|display| !display.busy())
                    {
                        source.change(Change::Display(f.a as usize))?;
                    } else {
                        wire.send(&Frame::new(
                            Op::Notice,
                            0,
                            0,
                            "当前显示器已固定、正在使用超级屏或没有切屏权限。"
                                .as_bytes()
                                .to_vec(),
                        ))?;
                    }
                }
                Op::Command => match f.a {
                    1 => focus = f.b == 1,
                    2 => foreground = f.b == 1,
                    3 if f.b & !o.rights == 0 => o.enabled = f.b,
                    4 => {
                        o.remote_pointer = f.b == 1;
                        source.change(Change::Pointer(o.remote_pointer))?;
                    }
                    5 => {
                        selected = f.b == 1;
                        if !selected {
                            mic.stop();
                        }
                    }
                    7 if permissions()? & KEYBOARD != 0 && o.enabled & KEYBOARD != 0 => {
                        // Delay locking until teardown confirms no sibling tab remains.
                        if let Some(visit) = s.data().visitors.get_mut(&id) {
                            visit.lock_on_leave = true;
                        }
                    }
                    7 => {}
                    8 => source.change(Change::Refresh)?,
                    cursor::ACCEPT_IMAGES if f.b == 1 => cursor.enable_images(),
                    volume::COMMAND => {
                        if let Some(error) = channels.request_volume(f.b, permissions()?, selected)
                        {
                            wire.send_owned(error)?;
                        }
                    }
                    microphone::COMMAND => {
                        if let Some(error) =
                            mic.accept(f.b, volume::allowed(permissions()?, selected))
                        {
                            wire.send_owned(error)?;
                        }
                    }
                    listen::COMMAND => {
                        if let Some(reply) =
                            channels.accept_listen(f.b, permissions()?, o.enabled, selected)
                        {
                            wire.send_owned(reply)?;
                        }
                    }
                    _ => bail!("未知会话指令"),
                },
                Op::DatagramControl => source.change(Change::Datagram(f))?,
                _ => bail!("数据与会话类型不匹配"),
            }
        }
        let current = permissions()?;
        let active = effective(
            current,
            o.enabled,
            selected,
            foreground && !source.paused(),
            focus,
        );
        if let Some(reply) = mic.poll_host(volume::allowed(current, selected)) {
            wire.send_owned(reply)?;
        }
        channels.update(active, o.channels as u32);
        let listen_reply = channels.poll_listen();
        channels.volume_permission(current, selected);
        if let Some(reply) = listen_reply {
            wire.send_owned(reply)?;
            if volume::allowed(current, selected)
                && let Some(error) = channels.request_volume(volume::READ, current, selected)
            {
                wire.send_owned(error)?;
            }
        }
        if let Some(reply) = channels.volume_reply() {
            wire.send_owned(reply)?;
        }
        cursor.set_input_allowed(active & KEYBOARD != 0);
        let area = source.area();
        if area.width > 1
            && area.height > 1
            && let Some(f) = cursor.poll(area, !o.remote_pointer, wire.allow_bulk())
        {
            wire.send_owned(f)?;
        }
        for _ in 0..4 {
            if !wire.allow_bulk() {
                break;
            }
            let Some(f) = channels.poll() else {
                break;
            };
            wire.send_owned(f)?;
        }
        if wire.allow_bulk()
            && let Some(f) = source.poll()?
        {
            permissions()?;
            if f.op == Op::Encoding {
                let applied: Format = serde_json::from_slice(&f.data)?;
                applied.configure(&mut o)?;
            }
            wire.send_owned(f)?;
            worked = true;
        }
        if !worked {
            thread::sleep(PAUSE);
        }
    }
}

fn effective(rights: i32, enabled: i32, selected: bool, foreground: bool, focus: bool) -> i32 {
    let mut mask = rights & enabled;
    if !selected {
        mask &= !(AUDIO | CLIPBOARD | GAMEPAD | KEYBOARD);
    }
    if !foreground {
        mask &= !(GAMEPAD | KEYBOARD);
    }
    if !focus {
        mask &= !KEYBOARD;
    }
    mask
}

fn forward_notices(files: &mut Client, events: &Sender<Event>) -> Result<()> {
    while let Some(n) = files.notice() {
        publish(
            events,
            match n {
                Notice::Files(path, entries, places) => Event::Files(path, entries, places),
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
fn send_request(c: Command, files: &mut Client, file_edits: bool) -> Result<Option<Frame>> {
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
        Command::Rename { .. } | Command::Delete { .. } if !file_edits => {
            bail!("被控端不支持重命名和删除，请先更新被控端 MIXR。")
        }
        Command::Rename {
            path,
            new_name,
            folder,
        } => Request::Rename {
            path,
            new_name,
            folder,
        },
        Command::Delete { path, folder } => Request::Delete { path, folder },
        Command::Cancel => return Ok(files.cancel()),
        _ => return Ok(None),
    })
}

#[test]
fn file_edits_require_an_advertised_capability() -> Result<()> {
    let mut client = Client::default();
    for command in [
        Command::Rename {
            path: "one".into(),
            new_name: "two".into(),
            folder: false,
        },
        Command::Delete {
            path: "two".into(),
            folder: false,
        },
    ] {
        let error = send_request(command, &mut client, false).unwrap_err();
        assert!(error.to_string().contains("更新被控端"));
        assert!(!client.busy());
    }
    let request = send_request(Command::List(String::new()), &mut client, false)?;
    assert_eq!(request.unwrap().op, Op::List);
    Ok(())
}

fn transfer(
    s: &Shared,
    p: &Peer,
    wire: &mut Link,
    cmd: Receiver<Command>,
    events: &Sender<Event>,
    closed: &AtomicBool,
    file_edits: bool,
) -> Result<()> {
    let mut files = Client::default();
    let mut last = None;
    publish(events, Event::Ready)?;
    while !closed.load(Acquire) {
        pair_ok(s, p, wire, &mut last)?;
        let mut worked = false;
        for _ in 0..16 {
            let Some(f) = wire.poll()? else { break };
            worked = true;
            if let Err(e) = files.receive(f) {
                if let Some(cancel) = files.cancel() {
                    wire.send(&cancel)?;
                }
                publish(events, Event::Error(e.to_string()))?;
            }
        }
        while let Ok(c) = cmd.try_recv() {
            match send_request(c, &mut files, file_edits) {
                Ok(Some(f)) => wire.send(&f)?,
                Err(e) => publish(events, Event::Error(e.to_string()))?,
                _ => {}
            }
        }
        match files.next_frame() {
            Ok(Some(f)) => {
                wire.send(&f)?;
                worked = true;
            }
            Err(e) => {
                if let Some(cancel) = files.cancel() {
                    wire.send(&cancel)?;
                }
                publish(events, Event::Error(e.to_string()))?;
            }
            _ => {}
        }
        forward_notices(&mut files, events)?;
        if !worked {
            thread::sleep(PAUSE);
        }
    }
    Ok(())
}

pub fn client(
    s: &Arc<Shared>,
    d: Device,
    k: Kind,
    extension: Option<String>,
    cmd: Receiver<Command>,
    events: &Sender<Event>,
    image: Image,
    presentation: Presentation,
    state: &crate::SessionState,
) -> Result<()> {
    let closed = &state.closed;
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
    // Unadvertised v2 commands disconnect older hosts. Do not probe them.
    let volume_available = grant["Volume"].as_bool() == Some(true);
    let microphone_available = grant["MicrophoneCable"].as_bool() == Some(true);
    let listen_available = grant["ListenOnly"].as_bool() == Some(true);
    let display_tabs = grant["DisplayTabs"].as_bool() == Some(true);
    state
        .display_tabs
        .store(display_tabs, std::sync::atomic::Ordering::Release);
    ensure!(
        extension.is_none() || display_tabs,
        "请先更新被控端 MIXR 以支持多显示器"
    );
    let mut open = Open::new(
        k,
        grant["Token"].as_str().context("未收到会话票据")?.into(),
        &d,
    )?;
    open.extension = extension;
    open.check()?;
    ensure!(!closed.load(Acquire), "已取消");
    let mut wire = s.dial(&p)?;
    wire.send_control(&Control::new(
        "mixr-session-v2",
        Some(serde_json::to_string(&open)?),
    ))?;

    let mut last = None;
    let mut rights = loop {
        ensure!(!closed.load(Acquire), "已取消");
        pair_ok(s, &p, &wire, &mut last)?;
        if let Some(f) = wire.poll()? {
            ensure!(
                f.op == Op::Rights && f.b == 1 && f.a & !open.rights == 0,
                "会话未获准"
            );
            break f.a;
        }
        thread::sleep(PAUSE);
    };
    publish(events, Event::Rights(rights))?;
    if k == Kind::Files {
        let file_edits = grant["FileEdits"].as_bool() == Some(true);
        return transfer(s, &p, &mut wire, cmd, events, closed, file_edits);
    }
    let mut focus = false;
    let mut foreground = false;
    let mut selected = false;
    wire.begin_stream()?;
    let mut cursor = cursor::Receiver::default();
    let mut sequence = 0i32;
    let mut payload_bytes = 0u64;
    let mut sample = Instant::now();
    let mut channels = Channels::new(false);
    let mut listen = listen::Client::default();
    let mut player = Player::new(image, presentation, events.clone())?;
    let mut controller = Controller::new();
    let mut udp = None;
    let mut controls = Vec::<thread::JoinHandle<()>>::new();
    // Drop capture before waiting on video/decoder teardown on any error path.
    let mut mic = Microphone::default();
    while !closed.load(Acquire) {
        pair_ok(s, &p, &wire, &mut last)?;
        let mut worked = false;
        for _ in 0..128 {
            let Ok(c) = cmd.try_recv() else { break };
            worked = true;
            let f = match c {
                Command::Release | Command::Focus(false) => {
                    focus = false;
                    Some(Frame::control(Op::ReleaseInput, 0, 0))
                }
                Command::Focus(true) => {
                    focus = true;
                    Some(Frame::control(Op::Command, 1, 1))
                }
                Command::Selected(on) => {
                    selected = on;
                    if !on && listen.cancel() {
                        publish(events, Event::ListenOnly(false))?;
                    }
                    if !on && mic.stop() {
                        publish(events, Event::Microphone(false))?;
                    }
                    wire.send(&Frame::control(Op::Command, 5, on as i32))?;
                    volume::request(volume_available, rights, selected, None).ok()
                }
                Command::Microphone(on) => {
                    let permission = volume::allowed(rights, selected);
                    if !on {
                        publish(events, Event::Microphone(false))?;
                    }
                    match mic.request(on, microphone_available, permission) {
                        Ok(f) => f,
                        Err(error) => {
                            publish(events, Event::Microphone(false))?;
                            publish(events, Event::Error(error.into()))?;
                            None
                        }
                    }
                }
                Command::ListenOnly(on) => {
                    let allowed = volume::allowed(rights & open.enabled, selected);
                    match listen.request(on, listen_available, allowed) {
                        Ok(None) => {
                            if !on {
                                publish(events, Event::ListenOnly(false))?;
                            }
                            None
                        }
                        Ok(frame) => frame,
                        Err(error) => {
                            publish(events, Event::ListenOnly(false))?;
                            publish(events, Event::Error(error.into()))?;
                            None
                        }
                    }
                }
                Command::OutputVolume(value) => {
                    match volume::request(volume_available, rights, selected, value) {
                        Ok(request) => Some(request),
                        Err(e) => {
                            publish(events, Event::Error(e.to_string()))?;
                            None
                        }
                    }
                }
                Command::Foreground(on) => {
                    foreground = on;
                    Some(Frame::control(Op::Command, 2, on as i32))
                }
                Command::Enabled(mask) if mask & !open.rights == 0 => {
                    open.enabled = mask;
                    if mask & AUDIO == 0 && listen.cancel() {
                        publish(events, Event::ListenOnly(false))?;
                    }
                    Some(Frame::control(Op::Command, 3, mask))
                }
                Command::Pointer(on) => {
                    open.remote_pointer = on;
                    Some(Frame::control(Op::Command, 4, on as i32))
                }
                Command::Input(i)
                    if effective(rights, open.enabled, selected, foreground, focus) & KEYBOARD
                        != 0 =>
                {
                    i.frame().ok()
                }
                Command::Quality(device) => {
                    match Open::new(Kind::Playback, open.token.clone(), &device) {
                        Ok(updated) => {
                            let format = Format::from_open(&updated);
                            sequence = sequence.wrapping_add(1);
                            Some(format.frame(sequence)?)
                        }
                        Err(e) => {
                            publish(events, Event::Error(e.to_string()))?;
                            None
                        }
                    }
                }
                Command::Display(i) if rights & DISPLAY != 0 => {
                    Some(Frame::control(Op::Display, i, 0))
                }
                Command::Control(action, _) if action == "super-extend" && !display_tabs => {
                    publish(
                        events,
                        Event::Reply(
                            format!("{action}:error"),
                            "请先更新被控端 MIXR 以支持多显示器。".into(),
                        ),
                    )?;
                    None
                }
                Command::Control(action, data) if action.starts_with("super-") => {
                    controls.retain(|t| !t.is_finished());
                    if controls.len() < 4 {
                        let (s, p, e) = (s.clone(), p.clone(), events.clone());
                        controls.push(thread::spawn(move || {
                            let _ = e.send(match s.request(&p, &action, Some(data)) {
                                Ok(v) => Event::Reply(action, v),
                                Err(err) => {
                                    Event::Reply(format!("{action}:error"), err.to_string())
                                }
                            });
                        }));
                    } else {
                        publish(
                            events,
                            Event::Reply(format!("{action}:error"), "显示请求正在处理中".into()),
                        )?;
                    }
                    None
                }
                _ => None,
            };
            if let Some(f) = f {
                wire.send(&f)?;
            }
        }
        for _ in 0..16 {
            let Some(f) = wire.poll()? else { break };
            worked = true;
            let mask = effective(rights, open.enabled, selected, foreground, focus);
            channels.update(mask, open.channels as u32);
            match f.op {
                Op::Rights => {
                    ensure!(f.a & !open.rights == 0, "无效会话权限");
                    let gained_audio = rights & AUDIO == 0 && f.a & AUDIO != 0;
                    rights = f.a;
                    if rights & AUDIO == 0 && listen.cancel() {
                        publish(events, Event::ListenOnly(false))?;
                    }
                    if rights & AUDIO == 0 && mic.stop() {
                        publish(events, Event::Microphone(false))?;
                    }
                    publish(events, Event::Rights(rights))?;
                    if gained_audio
                        && let Ok(request) =
                            volume::request(volume_available, rights, selected, None)
                    {
                        wire.send_owned(request)?;
                    }
                }
                Op::Command if f.a == volume::COMMAND && volume_available => {
                    if volume::allowed(rights, selected) {
                        publish(events, volume::status(f.b)?)?;
                    }
                }
                Op::Command if f.a == microphone::COMMAND && microphone_available => {
                    mic.acknowledge(f.b, volume::allowed(rights, selected));
                }
                Op::Command | Op::Notice if f.a == listen::COMMAND && listen_available => {
                    if let Some(result) = listen.reply(f) {
                        publish(events, Event::ListenOnly(matches!(result, Ok(true))))?;
                        if let Err(error) = result {
                            publish(events, Event::Error(error))?;
                        }
                    }
                }
                Op::Notice if f.a == microphone::COMMAND => {
                    if mic.reject(f.b) {
                        publish(events, Event::Microphone(false))?;
                        publish(
                            events,
                            Event::Error(String::from_utf8_lossy(&f.data).into_owned()),
                        )?;
                    }
                }
                Op::Video => {
                    if !udp.as_ref().is_some_and(GameReceiver::live) {
                        payload_bytes += f.data.len() as u64;
                        player.push(f)?;
                    }
                }
                Op::Audio | Op::Clipboard => channels.receive(f),
                Op::Cursor => {
                    let (record, reply) = cursor.receive(&f)?;
                    if let Some(reply) = reply {
                        wire.send_owned(reply)?;
                    }
                    publish(events, Event::Cursor(record))?;
                }
                Op::Display if (0..128).contains(&f.a) => publish(events, Event::Display(f.a))?,
                Op::Feedback => {
                    if mask & GAMEPAD != 0 {
                        controller.feedback(f.a);
                    }
                }
                Op::Encoding => {
                    let applied: Format = serde_json::from_slice(&f.data)?;
                    applied.configure(&mut open)?;
                    if f.a == sequence {
                        let mut latest = Box::new(d.clone());
                        applied.write_device(&mut latest);
                        publish(events, Event::Configured(latest))?;
                    }
                }
                Op::Notice => publish(
                    events,
                    Event::Error(String::from_utf8_lossy(&f.data).into_owned()),
                )?,
                Op::DatagramOffer => match GameReceiver::accept(wire.local, wire.remote, &f) {
                    Ok((r, signal)) => {
                        udp = Some(r);
                        wire.send(&signal)?;
                    }
                    Err(_) => wire.send(&Frame::control(Op::DatagramControl, 4, 0))?,
                },
                Op::Reliable => udp = None,
                _ => bail!("意外的串流操作"),
            }
        }
        let active = effective(rights, open.enabled, selected, foreground, focus);
        channels.update(active, open.channels as u32);
        if let Some(release) = listen.timeout() {
            wire.send_owned(release)?;
            publish(events, Event::ListenOnly(false))?;
            publish(events, Event::Error("等待被控端切换声音超时。".into()))?;
        }
        if let Some(event) = mic.poll_client(volume::allowed(rights, selected)) {
            if matches!(event, Event::Error(_)) {
                wire.send(&Frame::control(Op::Command, microphone::COMMAND, 0))?;
                publish(events, Event::Microphone(false))?;
            }
            publish(events, event)?;
        }
        if wire.allow_bulk()
            && let Some(packet) = mic.packet()
        {
            wire.send_owned(packet)?;
        }
        if let Some(f) = controller.poll(active & GAMEPAD != 0) {
            wire.send(&f)?;
        }
        if wire.allow_bulk()
            && let Some(f) = channels.poll()
        {
            wire.send_owned(f)?;
        }
        if let Some(r) = udp.as_mut() {
            match r.poll() {
                Ok(Some(f)) => {
                    worked = true;
                    if f.op == Op::Video {
                        payload_bytes += f.data.len() as u64;
                        player.push(f)?;
                    } else {
                        wire.send(&f)?;
                    }
                }
                Err(_) => {
                    udp = None;
                    wire.send(&Frame::control(Op::DatagramControl, 4, 0))?;
                }
                Ok(None) => {}
            }
        }
        if player.refresh()? {
            wire.send(&Frame::control(Op::Command, 8, 0))?;
        }
        if sample.elapsed() >= Duration::from_secs(1) {
            let rate = payload_bytes as f64 * 8.0 / sample.elapsed().as_secs_f64() / 1_000_000.;
            let datagram = udp.as_ref().is_some_and(GameReceiver::live);
            publish(
                events,
                Event::Bitrate {
                    mbps: rate,
                    datagram,
                    loss: udp.as_mut().and_then(GameReceiver::sample_loss),
                },
            )?;
            sample = Instant::now();
            payload_bytes = 0;
        }
        if let Some(ms) = wire.latency.take() {
            publish(events, Event::Latency(ms))?;
        }
        if !worked {
            thread::sleep(PAUSE);
        }
    }
    if let Ok(Some(release)) = listen.request(false, listen_available, false) {
        let _ = wire.send_owned(release);
    }
    if mic.stop() {
        let _ = wire.send(&Frame::control(Op::Command, microphone::COMMAND, 0));
    }
    if s.data().profile.lock_on_leave && rights & open.enabled & KEYBOARD != 0 {
        wire.send(&Frame::control(Op::Command, 7, 0))?;
    }
    let _ = wire.send(&Frame::control(Op::ReleaseInput, 0, 0));
    let _ = wire.send(&Frame::control(Op::Command, 2, 0));
    Ok(())
}
