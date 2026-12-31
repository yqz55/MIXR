//! The capture, codec and presentation contexts never migrate between threads.
//! The control loop can deliver key-up events even during encoder initialization.
use super::*;
use mixr_media::{Area, Presenter};
use std::sync::{
    atomic::Ordering::Release,
    mpsc::{self, SyncSender, TryRecvError, TrySendError},
};

pub(super) type Image = Arc<Mutex<Option<Picture>>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Format {
    width: i32,
    height: i32,
    fps: i32,
    kbps: i32,
    channels: i32,
    adaptive: bool,
    hdr: bool,
    full: bool,
}
impl Format {
    pub fn from_open(o: &Open) -> Self {
        Self {
            // Older v2 clients supply a size limit. Always acknowledge
            // native size, including after a failed quality change.
            width: 0,
            height: 0,
            fps: o.fps,
            kbps: o.kbps,
            channels: o.channels,
            adaptive: false, // Retained on the v2 wire for compatibility.
            hdr: o.hdr,
            full: o.full,
        }
    }
    pub fn configure(self, o: &mut Open) -> Result<Self> {
        let mut next = Open {
            width: self.width,
            height: self.height,
            fps: self.fps,
            kbps: self.kbps,
            channels: self.channels,
            adaptive_bitrate: false,
            hdr: self.hdr,
            full: self.full,
            ..o.clone()
        };
        ensure!(next.check()? == Kind::Playback, "无效串流格式");
        next.width = 0;
        next.height = 0;
        *o = next;
        Ok(Self::from_open(o))
    }
    pub fn frame(self, sequence: i32) -> Result<Frame> {
        Ok(Frame::new(
            Op::Encoding,
            sequence,
            0,
            serde_json::to_vec(&self)?,
        ))
    }
    pub fn write_device(self, device: &mut Device) {
        device.fps = self.fps;
        device.bitrate = self.kbps;
        device.audio = match self.channels {
            6 => "5.1",
            8 => "7.1",
            _ => "stereo",
        }
        .into();
        device.hdr = self.hdr;
        device.yuv444 = self.full;
    }
    fn config(self, remote: bool) -> VideoConfig {
        VideoConfig {
            fps: self.fps as u32,
            kbps: self.kbps as u32,
            hdr: self.hdr,
            full: self.full,
            remote_pointer: remote,
        }
    }
}

pub(super) enum Change {
    Configure(Format, i32),
    Pointer(bool),
    Display(usize),
    Datagram(Frame),
    Refresh,
}

pub(super) struct Source {
    control: SyncSender<Change>,
    frames: Option<Receiver<Result<Frame>>>,
    area: Arc<Mutex<Area>>,
    paused: Arc<AtomicBool>,
    stop: Arc<AtomicBool>,
    task: Option<thread::JoinHandle<()>>,
    pub pinned: bool,
}
impl Source {
    pub fn new(
        o: &Open,
        wire: &mut Link,
        stop: Arc<AtomicBool>,
        target: crate::runtime::CaptureTarget,
    ) -> Result<Self> {
        let local_pin = mixr_display::capture_gdi()?;
        let pin = if target.extension.is_some() {
            ensure!(local_pin.is_none(), "主机已固定采集显示器");
            Some(
                target
                    .gdi
                    .lock()
                    .unwrap()
                    .clone()
                    .context("扩展显示器已断开")?,
            )
        } else {
            local_pin.clone()
        };
        let pinned = pin.is_some();
        let mut udp = None;
        if let Ok((sender, offer)) = GameSender::offer(wire.local, wire.remote) {
            wire.send(&offer)?;
            udp = Some(sender);
        }
        let (control, changes) = mpsc::sync_channel(64);
        let (tx, frames) = mpsc::sync_channel(1);
        let area = Arc::new(Mutex::new(Area::default()));
        let paused = target.paused.clone();
        let (position, closing, initial) = (area.clone(), stop.clone(), Format::from_open(o));
        let mut remote = o.remote_pointer;
        let task = thread::Builder::new()
            .name("mixr-encode".into())
            .spawn(move || {
                let run = || -> Result<()> {
                    let mut capture = match pin {
                        Some(name) => Capture::new_pinned(initial.config(remote), name)?,
                        None => Capture::new(initial.config(remote))?,
                    };
                    let mut verify = Instant::now();
                    let mut screen = None;
                    let mut current = initial;
                    let mut confirmed = initial;
                    let mut pending: Option<i32> = None;
                    let mut resume = false;
                    while !closing.load(Acquire) {
                        capture.set_strict(target.strict.load(Acquire));
                        while let Ok(c) = changes.try_recv() {
                            match c {
                                Change::Configure(next, sequence) => {
                                    current = next;
                                    pending = Some(sequence);
                                }
                                Change::Pointer(v) => remote = v,
                                Change::Display(id) => capture.select(id),
                                Change::Refresh => capture.force_keyframe(),
                                Change::Datagram(f) => {
                                    if udp.as_mut().is_some_and(|u| u.signal(&f).is_err()) {
                                        udp = None;
                                        tx.send(Ok(Frame::control(Op::Reliable, 0, 0)))
                                            .map_err(|_| anyhow::anyhow!("连接已关闭"))?;
                                        capture.force_keyframe();
                                    }
                                }
                            }
                        }
                        if pinned && verify.elapsed() >= Duration::from_millis(500) {
                            let name = mixr_display::capture_gdi()?;
                            ensure!(name == local_pin, "固定采集显示器已变化，请重新连接");
                            verify = Instant::now();
                        }
                        if target.paused.load(Acquire) {
                            *position.lock().unwrap() = Area::default();
                            resume = true;
                            thread::sleep(Duration::from_millis(10));
                            continue;
                        }
                        if resume {
                            capture.force_keyframe();
                            resume = false;
                        }
                        capture.update(current.config(remote));
                        if udp.as_mut().is_some_and(GameSender::needs_keyframe) {
                            capture.force_keyframe();
                        }
                        let result = capture.next_frame();
                        *position.lock().unwrap() = capture.area();
                        let mut output = target.gdi.lock().unwrap();
                        if output.as_deref() != capture.current_gdi() {
                            *output = capture.current_gdi().map(str::to_owned);
                        }
                        drop(output);
                        if closing.load(Acquire) {
                            break;
                        }
                        if target.paused.load(Acquire) {
                            continue;
                        }
                        let f = match result {
                            Ok(Some(f)) => f,
                            Ok(None) => {
                                thread::sleep(PAUSE);
                                continue;
                            }
                            Err(e) if pending.is_some() => {
                                let sequence = pending.take().unwrap();
                                current = confirmed;
                                let mut reply = confirmed.frame(sequence)?;
                                reply.b = -1;
                                if tx.send(Ok(reply)).is_err() {
                                    break;
                                }
                                let msg = format!("画质切换失败，已保留上一次生效的设置。{e}");
                                if tx
                                    .send(Ok(Frame::new(Op::Notice, 0, 0, msg.into_bytes())))
                                    .is_err()
                                {
                                    break;
                                }
                                continue;
                            }
                            Err(e) => return Err(e.into()),
                        };
                        // The RTP envelope has no monitor index. Report changes
                        // on the control link for both UDP and reliable transport.
                        if screen != Some(f.b) {
                            screen = Some(f.b);
                            let index = (f.b & 255) - 1;
                            if tx
                                .send(Ok(Frame::control(Op::Display, index, f.b >> 8)))
                                .is_err()
                            {
                                break;
                            }
                        }
                        if let Some(sequence) = pending.take() {
                            // Commit only after the new encoder has produced a frame.
                            confirmed = current;
                            if tx.send(Ok(confirmed.frame(sequence)?)).is_err() {
                                break;
                            }
                        }
                        if closing.load(Acquire) {
                            break;
                        }
                        if let Some(u) = udp.as_mut() {
                            match u.send(&f) {
                                Ok(true) => continue,
                                Ok(false) => {}
                                Err(_) => {
                                    udp = None;
                                    capture.force_keyframe();
                                    if tx.send(Ok(Frame::control(Op::Reliable, 0, 0))).is_err() {
                                        break;
                                    }
                                    continue;
                                }
                            }
                        }
                        // A congested reliable fallback throttles only the producer.
                        // Never discard a reference frame on its way to the wire.
                        if tx.send(Ok(f)).is_err() {
                            break;
                        }
                    }
                    Ok(())
                };
                if let Err(e) = run() {
                    let _ = tx.send(Err(e));
                }
            })?;
        Ok(Self {
            control,
            frames: Some(frames),
            area,
            paused,
            stop,
            task: Some(task),
            pinned,
        })
    }
    pub fn paused(&self) -> bool {
        self.paused.load(Acquire)
    }
    pub fn area(&self) -> Area {
        if self.paused() {
            return Area::default();
        }
        *self.area.lock().unwrap()
    }
    pub fn change(&self, c: Change) -> Result<()> {
        self.control
            .try_send(c)
            .map_err(|_| anyhow::anyhow!("视频采集线程未响应"))
    }
    pub fn poll(&self) -> Result<Option<Frame>> {
        match self.frames.as_ref().unwrap().try_recv() {
            Ok(f) => f.map(Some),
            Err(TryRecvError::Empty) => Ok(None),
            Err(TryRecvError::Disconnected) => bail!("视频采集已停止"),
        }
    }
}
impl Drop for Source {
    fn drop(&mut self) {
        self.stop.store(true, Release);
        self.frames.take();
        if let Some(t) = self.task.take() {
            let _ = t.join();
        }
    }
}

// Time complete intervals, excluding startup and the first decode. The end
// of each sample also serves as the first presentation of the next sample.
#[derive(Default)]
struct FrameClock {
    start: Option<Instant>,
    intervals: u32,
}
impl FrameClock {
    const SAMPLE: Duration = Duration::from_millis(500);
    // The negotiated minimum is one frame per second. Do not discard
    // a genuine slow-frame observation while waiting for the next one.
    const IDLE: Duration = Duration::from_millis(1500);

    fn presented(&mut self, now: Instant) -> Option<Event> {
        let Some(first) = self.start else {
            self.start = Some(now);
            return None;
        };
        self.intervals += 1;
        let elapsed = now.duration_since(first);
        if elapsed < Self::SAMPLE {
            return None;
        }
        self.start = Some(now);
        let intervals = std::mem::take(&mut self.intervals) as f64;
        let seconds = elapsed.as_secs_f64();
        Some(Event::FrameRate {
            fps: (intervals / seconds).round() as u32,
            frame_ms: Some((1000. * seconds / intervals).round() as u32),
        })
    }
    fn idle(&mut self) -> Option<Event> {
        self.start.take()?;
        self.intervals = 0;
        Some(Event::FrameRate {
            fps: 0,
            frame_ms: None,
        })
    }
}

pub(super) struct Player {
    queue: Option<SyncSender<Frame>>,
    task: Option<thread::JoinHandle<()>>,
    reset: Arc<AtomicBool>,
    waiting_key: bool,
    stop: Arc<AtomicBool>,
    failure: Receiver<String>,
}
impl Player {
    pub fn new(image: Image, target: Presentation, events: Sender<Event>) -> Result<Self> {
        let (queue, rx) = mpsc::sync_channel::<Frame>(3);
        let (error, failure) = mpsc::channel();
        let reset = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (refresh, closing) = (reset.clone(), stop.clone());
        let task = thread::Builder::new()
            .name("mixr-decode".into())
            .spawn(move || {
                let mut decoder = Decoder::new();
                let mut presenter = Presenter::new(target);
                let mut first = true;
                let mut damaged = false;
                let mut failures = 0;
                let mut clock = FrameClock::default();
                loop {
                    let f = match rx.recv_timeout(FrameClock::IDLE) {
                        Ok(f) => f,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        Err(mpsc::RecvTimeoutError::Timeout) => {
                            if let Some(event) = clock.idle()
                                && events.send(event).is_err()
                            {
                                break;
                            }
                            continue;
                        }
                    };
                    if closing.load(Acquire) {
                        break;
                    }
                    let key = f.a & (1 << 18) != 0;
                    if damaged && !key {
                        continue;
                    }
                    if damaged {
                        damaged = false;
                    }
                    match decoder.decode(&f) {
                        Ok(Some(pic)) => {
                            failures = 0;
                            presenter.present(&pic);
                            if let Some(event) = clock.presented(Instant::now())
                                && events.send(event).is_err()
                            {
                                break;
                            }
                            *image.lock().unwrap() = Some(pic);
                            if first {
                                if events.send(Event::Ready).is_err() {
                                    break;
                                }
                                first = false;
                            }
                        }
                        Ok(None) => {}
                        Err(e) => {
                            failures += 1;
                            if failures >= 5 {
                                let _ = error.send(format!("无法解码串流画面。{e}"));
                                break;
                            }
                            damaged = true;
                            refresh.store(true, Release);
                        }
                    }
                }
            })?;
        Ok(Self {
            queue: Some(queue),
            task: Some(task),
            reset,
            waiting_key: false,
            stop,
            failure,
        })
    }
    pub fn push(&mut self, f: Frame) -> Result<()> {
        if self.waiting_key && f.a & (1 << 18) == 0 {
            return Ok(());
        }
        match self.queue.as_ref().unwrap().try_send(f) {
            Ok(()) => self.waiting_key = false,
            Err(TrySendError::Full(_)) => {
                // A missing compressed reference poisons its successors. Skip
                // the rest of the GOP and ask the source for a fresh IDR.
                self.waiting_key = true;
                self.reset.store(true, Release);
            }
            Err(TrySendError::Disconnected(_)) => bail!("视频解码线程已退出"),
        }
        Ok(())
    }
    pub fn refresh(&self) -> Result<bool> {
        if let Ok(e) = self.failure.try_recv() {
            bail!(e);
        }
        Ok(self.reset.swap(false, std::sync::atomic::Ordering::AcqRel))
    }
}
impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Release);
        self.queue.take();
        if let Some(t) = self.task.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frame_interval_excludes_startup_and_does_not_stick_during_idle() {
        let mut clock = FrameClock::default();
        let start = Instant::now();
        assert!(clock.idle().is_none());
        for i in 0..30 {
            let instant = start + Duration::from_secs_f64(i as f64 / 60.);
            assert!(clock.presented(instant).is_none());
        }
        assert!(matches!(
            clock.presented(start + Duration::from_millis(500)),
            Some(Event::FrameRate {
                fps: 60,
                frame_ms: Some(17)
            })
        ));
        assert!(
            clock
                .presented(start + Duration::from_millis(750))
                .is_none()
        );
        assert!(matches!(
            clock.presented(start + Duration::from_secs(1)),
            Some(Event::FrameRate {
                fps: 4,
                frame_ms: Some(250)
            })
        ));
        assert!(matches!(
            clock.idle(),
            Some(Event::FrameRate {
                fps: 0,
                frame_ms: None
            })
        ));
        assert!(clock.idle().is_none());
        assert!(clock.presented(start + Duration::from_secs(90)).is_none());
        assert!(matches!(
            clock.presented(start + Duration::from_secs(91)),
            Some(Event::FrameRate {
                fps: 1,
                frame_ms: Some(1000)
            })
        ));
    }

    #[test]
    fn bitrate_survives_negotiation_encoding_and_acknowledgement() -> Result<()> {
        let mut open = Open::new(Kind::Playback, mixr_core::token()?, &Device::default())?;
        let mut saved = Device::default();
        for kbps in [500, 12_345, 500_000] {
            let requested = Format {
                kbps,
                adaptive: true,
                ..Format::from_open(&open)
            };
            let packet = requested.frame(1)?;
            let received: Format = serde_json::from_slice(&packet.data)?;
            let applied = received.configure(&mut open)?;
            assert!(!applied.adaptive && !open.adaptive_bitrate);
            assert_eq!(applied.config(false).kbps, kbps as u32);
            applied.write_device(&mut saved);
            assert_eq!(saved.bitrate, kbps);
        }
        for kbps in [499, 500_001] {
            let previous = Format::from_open(&open);
            assert!(Format { kbps, ..previous }.configure(&mut open).is_err());
            assert_eq!(Format::from_open(&open), previous);
        }
        Ok(())
    }

    #[test]
    fn legacy_size_caps_do_not_return_on_connect_or_reconfigure() -> Result<()> {
        let mut open = Open::new(Kind::Playback, mixr_core::token()?, &Device::default())?;
        open.width = 1920;
        open.height = 1080;
        let initial = Format::from_open(&open);
        assert_eq!((initial.width, initial.height), (0, 0));

        let legacy = Format {
            width: 1280,
            height: 720,
            kbps: 35_000,
            ..initial
        };
        let applied = legacy.configure(&mut open)?;
        assert_eq!((open.width, open.height, open.kbps), (0, 0, 35_000));
        let reply: Format = serde_json::from_slice(&applied.frame(1)?.data)?;
        assert_eq!((reply.width, reply.height, reply.kbps), (0, 0, 35_000));

        let invalid = Format {
            height: 0,
            ..legacy
        };
        assert!(invalid.configure(&mut open).is_err());
        assert_eq!(Format::from_open(&open), applied);
        Ok(())
    }
}
