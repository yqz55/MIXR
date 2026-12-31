//! A reverse Opus stream is opt-in for exactly one selected playback session.
//! A host cannot open capture by sending an unsolicited or stale acknowledgement.
use super::*;
use crate::Event;
use std::io;

pub(crate) const COMMAND: i32 = 11;
const TIMEOUT: Duration = Duration::from_secs(8);
const NO_PERMISSION: &str = "当前会话没有麦克风转发权限。";

#[derive(Default, Debug, PartialEq, Eq)]
enum Phase {
    #[default]
    Off,
    Requested(Instant),
    Opening(Instant),
    Active,
}

#[derive(Default)]
pub(crate) struct Microphone {
    worker: Option<Worker>,
    token: i32,
    phase: Phase,
}

fn control(token: i32) -> Frame {
    Frame::control(Op::Command, COMMAND, token)
}

fn notice(token: i32, message: &str) -> Frame {
    let text: String = message.chars().take(450).collect();
    Frame::new(Op::Notice, COMMAND, token, text.into_bytes())
}

impl Microphone {
    fn enabled(&self) -> bool {
        self.phase != Phase::Off
    }

    pub(crate) fn stop(&mut self) -> bool {
        if !self.enabled() {
            return false;
        }
        self.phase = Phase::Off;
        if let Some(worker) = &self.worker {
            worker.port.configure(0);
        }
        true
    }

    fn open(&mut self, host: bool) {
        self.phase = Phase::Opening(Instant::now());
        let worker = self.worker.get_or_insert_with(|| {
            Worker::new("mixr-microphone", 3, if host { cable } else { microphone })
        });
        worker.port.configure(self.token as u32);
    }

    // Called only by the local UI command loop.
    pub(crate) fn request(
        &mut self,
        enabled: bool,
        advertised: bool,
        allowed: bool,
    ) -> Result<Option<Frame>, &'static str> {
        if !enabled {
            return Ok(self.stop().then(|| control(0)));
        }
        if !advertised {
            return Err("请先更新被控端 MIXR 以支持麦克风转发。");
        }
        if !allowed {
            return Err(NO_PERMISSION);
        }
        if self.enabled() {
            return Ok(None);
        }
        self.token = self.token.checked_add(1).unwrap_or(1);
        self.phase = Phase::Requested(Instant::now());
        Ok(Some(control(self.token)))
    }

    // Host only. The peer may request a virtual-cable sink, never a local mic.
    pub(crate) fn accept(&mut self, token: i32, allowed: bool) -> Option<Frame> {
        self.stop();
        if token == 0 {
            return None;
        }
        if !allowed || token < 0 {
            return Some(notice(token, NO_PERMISSION));
        }
        self.token = token;
        self.open(true);
        None
    }

    // Client only. Do not open a microphone until BOTH sides consent.
    pub(crate) fn acknowledge(&mut self, token: i32, allowed: bool) {
        if allowed && token == self.token && matches!(self.phase, Phase::Requested(_)) {
            self.open(false);
        }
    }

    pub(crate) fn reject(&mut self, token: i32) -> bool {
        token == self.token && self.stop()
    }

    fn progress(&mut self) -> Option<io::Result<()>> {
        match self.phase {
            Phase::Off => return None,
            Phase::Requested(since) | Phase::Opening(since) if since.elapsed() > TIMEOUT => {
                return Some(Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "等待音频设备超时",
                )));
            }
            Phase::Requested(_) => return None,
            _ => {}
        }
        let worker = self.worker.as_ref()?;
        if worker.thread.as_ref().is_none_or(JoinHandle::is_finished) {
            return Some(Err(io::Error::other("无法启动音频线程")));
        }
        let result = worker.port.lock().endpoint.take()?;
        if result.is_ok() {
            self.phase = Phase::Active;
        }
        Some(result)
    }

    pub(crate) fn poll_host(&mut self, allowed: bool) -> Option<Frame> {
        if !allowed {
            return self.stop().then(|| notice(self.token, NO_PERMISSION));
        }
        match self.progress()? {
            Ok(()) => Some(control(self.token)),
            Err(e) => {
                self.stop();
                let text = if e.kind() == io::ErrorKind::NotFound {
                    "被控端的 Mixr 虚拟设备不可用。请重启被控端，若仍不可用，请在被控端重新运行 MIXR 安装包进行修复。".to_owned()
                } else {
                    format!("被控端虚拟麦克风不可用。{e}")
                };
                Some(notice(self.token, &text))
            }
        }
    }

    pub(crate) fn poll_client(&mut self, allowed: bool) -> Option<Event> {
        if !allowed {
            return self.stop().then_some(Event::Microphone(false));
        }
        match self.progress()? {
            Ok(()) => Some(Event::Microphone(true)),
            Err(e) => {
                self.stop();
                Some(Event::Error(format!(
                    "无法使用本机麦克风，请检查设备与 Windows 麦克风权限。{e}"
                )))
            }
        }
    }

    pub(crate) fn packet(&self) -> Option<Frame> {
        if self.phase != Phase::Active {
            return None;
        }
        self.worker.as_ref()?.port.take()
    }

    pub(crate) fn receive(&self, mut packet: Frame, allowed: bool) {
        if !allowed
            || self.phase != Phase::Active
            || packet.op != Op::Audio
            || packet.a != 2
            || packet.b != self.token
            || packet.data.is_empty()
            || packet.data.len() > Op::Audio.max_len()
        {
            return;
        }
        if let Some(worker) = &self.worker {
            let port = &worker.port;
            packet.b = 0;
            port.push(&mut port.lock().incoming, packet);
            port.wake.notify_one();
        }
    }
}

fn microphone(port: &Port, epoch: u64, token: u32) {
    let capture = || -> io::Result<()> {
        if !port.current(epoch) {
            return Ok(());
        }
        let mut source = AudioCapture::microphone()?;
        opened(port, epoch);
        while port.current(epoch) {
            match source.next_frame()? {
                Some(mut packet) => {
                    packet.b = token as i32;
                    port.send(epoch, packet);
                }
                None => {
                    if let Next::Stop = port.next(epoch, Duration::from_millis(2)) {
                        break;
                    }
                }
            }
        }
        Ok(())
    };
    if let Err(e) = capture() {
        failed(port, epoch, e);
    }
}

fn cable(port: &Port, epoch: u64, _: u32) {
    let play = || -> io::Result<()> {
        if !port.current(epoch) {
            return Ok(());
        }
        let mut sink = AudioPlayer::virtual_microphone(|| port.current(epoch))?;
        opened(port, epoch);
        loop {
            match port.next(epoch, Duration::from_secs(1)) {
                Next::Packet(packet) if port.current(epoch) => sink.play(&packet)?,
                Next::Tick => sink.check()?,
                _ => return Ok(()),
            }
        }
    };
    if let Err(e) = play() {
        failed(port, epoch, e);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn simulated() -> Microphone {
        // This worker only waits for the session to change, never opens WASAPI.
        let worker = Worker::new("mock-mic", 3, |port, epoch, _| {
            let mut state = port.lock();
            while !state.closed && state.epoch == epoch {
                state = port.wake.wait(state).unwrap();
            }
        });
        Microphone {
            worker: Some(worker),
            ..Microphone::default()
        }
    }

    #[test]
    fn reverse_opus_requires_both_endpoints_and_purges_audio_at_revocation() {
        let mut client = simulated();
        let mut host = simulated();
        let request = client.request(true, true, true).unwrap().unwrap();
        assert_eq!(request.op, Op::Command);
        assert!(host.accept(request.b, true).is_none());
        let cable = host.worker.as_ref().unwrap().port.clone();
        let source = client.worker.as_ref().unwrap().port.clone();
        let cable_epoch = cable.lock().epoch;
        assert_eq!(source.lock().mode, 0);
        opened(&cable, cable_epoch);
        let ack = host.poll_host(true).unwrap();
        assert_eq!(ack, request);
        client.acknowledge(ack.b, true);
        let source_epoch = source.lock().epoch;
        assert!(source.current(source_epoch));
        let mut packet = mixr_media::OpusSource::new(2)
            .unwrap()
            .encode(&[0.; 960])
            .unwrap();
        packet.b = ack.b;
        source.send(source_epoch, packet.clone());
        assert!(client.packet().is_none());
        opened(&source, source_epoch);
        assert!(matches!(
            client.poll_client(true),
            Some(Event::Microphone(true))
        ));
        let mut stale = packet.clone();
        stale.b = 0;
        host.receive(stale, true);
        host.receive(packet.clone(), false);
        assert!(cable.lock().incoming.is_empty());
        host.receive(client.packet().unwrap(), true);
        let received = cable.lock().incoming.pop_front().unwrap();
        assert_eq!(received.b, 0);
        assert_eq!(
            mixr_media::OpusSink::new(2)
                .unwrap()
                .decode(&received)
                .unwrap()
                .len(),
            960
        );
        for _ in 0..10 {
            host.receive(packet.clone(), true);
            source.send(source_epoch, packet.clone());
        }
        assert_eq!(cable.lock().incoming.len(), 3);
        assert_eq!(source.lock().outgoing.len(), 3);
        assert!(matches!(
            client.poll_client(false),
            Some(Event::Microphone(false))
        ));
        assert_eq!(host.poll_host(false).unwrap().op, Op::Notice);
        source.send(source_epoch, packet);
        assert!(client.packet().is_none());
        assert!(source.lock().outgoing.is_empty());
        assert!(cable.lock().incoming.is_empty());
    }

    #[test]
    fn missing_cable_stops_before_client_capture() {
        let mut host = simulated();
        let mut client = simulated();
        let request = client.request(true, true, true).unwrap().unwrap();
        assert!(host.accept(request.b, true).is_none());
        host.worker.as_ref().unwrap().port.lock().endpoint =
            Some(Err(io::ErrorKind::NotFound.into()));
        let denied = host.poll_host(true).unwrap();
        assert_eq!(denied.op, Op::Notice);
        let message = String::from_utf8(denied.data).unwrap();
        assert!(message.contains("Mixr 虚拟设备") && message.contains("MIXR 安装包"));
        assert!(client.reject(denied.b));
        assert_eq!(client.worker.as_ref().unwrap().port.lock().mode, 0);
    }

    #[test]
    fn remote_ack_never_opens_a_device_without_current_local_consent() {
        let mut mic = Microphone::default();
        mic.acknowledge(0, true);
        assert!(mic.request(true, false, true).is_err());
        assert!(mic.request(true, true, false).is_err());
        let old = mic.request(true, true, true).unwrap().unwrap().b;
        mic.acknowledge(old, false);
        assert!(mic.worker.is_none());
        assert_eq!(mic.request(false, true, true).unwrap(), Some(control(0)));
        mic.acknowledge(old, true);
        let new = mic.request(true, true, true).unwrap().unwrap().b;
        assert_ne!(old, new);
        mic.acknowledge(old, true);
        assert!(!mic.reject(old));
        assert!(mic.reject(new));
        assert!(mic.worker.is_none());
    }

    #[test]
    fn endpoint_errors_and_timeouts_fail_closed_without_any_hardware() {
        let mut mic = Microphone::default();
        assert_eq!(mic.accept(1, false).unwrap().op, Op::Notice);
        assert!(mic.worker.is_none());
        mic.request(true, true, true).unwrap();
        mic.phase = Phase::Requested(Instant::now() - TIMEOUT);
        assert!(matches!(mic.poll_client(true), Some(Event::Error(_))));
        assert!(!mic.enabled());
        mic.request(true, true, true).unwrap();
        assert!(matches!(
            mic.poll_client(false),
            Some(Event::Microphone(false))
        ));
        assert!(mic.worker.is_none());
    }
}
