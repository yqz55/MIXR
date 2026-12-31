//! A signed request ID keeps delayed acknowledgements from enabling a new
//! tab or undoing a quick cancellation. Negative IDs release that request.
use super::*;

pub(crate) const COMMAND: i32 = 12;
const TIMEOUT: Duration = Duration::from_secs(8);
const DISABLED: &str = "请先选中会话，取得声音权限并开启“在本机播放远端声音”。";

fn control(id: i32) -> Frame {
    Frame::control(Op::Command, COMMAND, id)
}

fn notice(id: i32, message: &str) -> Frame {
    let text: String = message.chars().take(450).collect();
    Frame::new(Op::Notice, COMMAND, id, text.into_bytes())
}

#[derive(Default)]
pub(crate) struct Client {
    sequence: i32,
    id: i32,
    pending: Option<Instant>,
}

impl Client {
    pub(crate) fn request(
        &mut self,
        on: bool,
        advertised: bool,
        allowed: bool,
    ) -> Result<Option<Frame>, &'static str> {
        if on {
            if !advertised {
                return Err("请先更新被控端 MIXR 以支持“仅在主控端播放”。");
            }
            if !allowed {
                return Err(DISABLED);
            }
            if self.id > 0 {
                return Ok(None);
            }
            self.sequence = self.sequence.checked_add(1).unwrap_or(1);
            self.id = self.sequence;
        } else if self.id > 0 {
            self.id = -self.id;
        } else {
            return Ok(None);
        }
        self.pending = Some(Instant::now());
        Ok(Some(control(self.id)))
    }

    pub(crate) fn cancel(&mut self) -> bool {
        self.pending = None;
        std::mem::take(&mut self.id) != 0
    }

    pub(crate) fn reply(&mut self, frame: Frame) -> Option<Result<bool, String>> {
        // The host may revoke access between two rights notifications.
        if self.id > 0 && frame.b == -self.id && frame.op == Op::Command {
            self.cancel();
            return Some(Ok(false));
        }
        if self.id == 0 || self.id != frame.b {
            return None;
        }
        if frame.op == Op::Notice {
            self.cancel();
            return Some(Err(String::from_utf8_lossy(&frame.data).into_owned()));
        }
        self.pending.take()?;
        let on = self.id > 0;
        if !on {
            self.cancel();
        }
        Some(Ok(on))
    }

    pub(crate) fn timeout(&mut self) -> Option<Frame> {
        if self.pending?.elapsed() < TIMEOUT {
            return None;
        }
        let release = control(-self.id.abs());
        self.cancel();
        Some(release)
    }
}

impl Channels {
    pub(crate) fn accept_listen(
        &mut self,
        id: i32,
        rights: i32,
        enabled: i32,
        selected: bool,
    ) -> Option<Frame> {
        if id < 0 {
            if id == self.listen_id || id == -self.listen_id {
                self.listen_id = id;
                return None;
            }
            return Some(control(id));
        }
        if !self.host || id == 0 || !volume::allowed(rights & enabled, selected) {
            return Some(notice(id, DISABLED));
        }
        if self.listen_id > 0 {
            return (id != self.listen_id).then(|| notice(id, "此会话已请求仅在主控端播放。"));
        }
        self.listen_id = id;
        self.volume_permission(rights, selected);
        None
    }

    /// Called after update() has applied selection, rights and layout changes.
    pub(crate) fn poll_listen(&mut self) -> Option<Frame> {
        let id = self.listen_id;
        if id == 0 {
            return None;
        }
        let mut state = self.audio.port.lock();
        let stopped = self
            .audio
            .thread
            .as_ref()
            .is_none_or(JoinHandle::is_finished);
        if id < 0 {
            if !stopped && state.running_only {
                return None;
            }
            self.listen_id = 0;
            return Some(control(id));
        }
        let result = if stopped {
            Err(std::io::Error::other("无法启动音频线程"))
        } else {
            state.endpoint.take()?
        };
        match result {
            Ok(()) => Some(control(id)),
            Err(e) => {
                let channels = state.mode;
                drop(state);
                self.listen_id = 0;
                self.audio.port.configure(channels);
                Some(notice(id, &format!("已关闭“仅在主控端播放”。{e}")))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // A parked worker lets the test supply open/close completion explicitly.
    // No test in this module opens a real endpoint or changes system volume.
    fn parked() -> Worker {
        let port = Arc::new(Port::new(1));
        let queue = port.clone();
        let thread = std::thread::spawn(move || {
            let mut state = queue.lock();
            while !state.closed {
                state = queue.wake.wait(state).unwrap();
            }
        });
        Worker {
            port,
            thread: Some(thread),
        }
    }

    fn host() -> Channels {
        Channels {
            host: true,
            listen_id: 0,
            audio: parked(),
            volume: Some(parked()),
            clipboard: parked(),
        }
    }

    #[test]
    fn both_ends_require_consent_and_old_hosts_are_never_probed() {
        let mut client = Client::default();
        assert!(
            client
                .request(true, false, true)
                .unwrap_err()
                .contains("更新")
        );
        assert!(client.request(true, true, false).is_err());
        assert_eq!(client.request(false, false, true), Ok(None));
        assert!(client.reply(control(1)).is_none());
        let mut host = host();
        host.update(AUDIO, 2);
        for (rights, enabled, selected) in
            [(0, AUDIO, true), (AUDIO, 0, true), (AUDIO, AUDIO, false)]
        {
            let denied = host.accept_listen(1, rights, enabled, selected).unwrap();
            assert_eq!(denied.op, Op::Notice);
        }
        assert_eq!(host.listen_id, 0);
        assert!(!host.audio.port.lock().listen_only);
    }

    #[test]
    fn volume_writes_stop_before_mute_and_resume_after_release() {
        let mut client = Client::default();
        let mut host = host();
        host.update(AUDIO, 2);
        host.volume_permission(AUDIO, true);
        assert!(host.request_volume(75, AUDIO, true).is_none());
        let volume = host.volume.as_ref().unwrap().port.clone();
        let old = volume.lock().epoch;
        let start = client.request(true, true, true).unwrap().unwrap();
        assert!(host.accept_listen(start.b, AUDIO, AUDIO, true).is_none());
        assert!(!volume.current(old));
        assert!(volume.lock().incoming.is_empty());
        assert!(host.request_volume(75, AUDIO, true).is_some());
        assert!(host.request_volume(volume::READ, AUDIO, true).is_none());
        host.update(AUDIO, 2);
        assert!(host.poll_listen().is_none());
        let port = host.audio.port.clone();
        let epoch = port.lock().epoch;
        port.lock().running_only = true;
        opened(&port, epoch);
        assert_eq!(client.reply(host.poll_listen().unwrap()), Some(Ok(true)));
        let release = client.request(false, true, true).unwrap().unwrap();
        assert!(host.accept_listen(release.b, AUDIO, AUDIO, true).is_none());
        host.update(AUDIO, 2);
        assert!(!port.current(epoch));
        assert!(host.poll_listen().is_none());
        assert!(host.request_volume(75, AUDIO, true).is_some());
        port.lock().running_only = false;
        assert_eq!(client.reply(host.poll_listen().unwrap()), Some(Ok(false)));
        host.volume_permission(AUDIO, true);
        assert!(host.request_volume(75, AUDIO, true).is_none());
    }

    #[test]
    fn failure_after_ack_resumes_normal_capture_once_even_during_layout_change() {
        let mut client = Client::default();
        let mut host = host();
        let start = client.request(true, true, true).unwrap().unwrap();
        assert!(host.accept_listen(start.b, AUDIO, AUDIO, true).is_none());
        host.update(AUDIO, 2);
        let port = host.audio.port.clone();
        let epoch = port.lock().epoch;
        opened(&port, epoch);
        assert_eq!(client.reply(host.poll_listen().unwrap()), Some(Ok(true)));
        port.lock().endpoint = Some(Err(std::io::Error::other("设备切换")));
        host.update(AUDIO, 6);
        let failure = host.poll_listen().unwrap();
        assert!(
            client
                .reply(failure.clone())
                .unwrap()
                .unwrap_err()
                .contains("设备切换")
        );
        assert!(client.reply(failure).is_none());
        assert!(!port.current(epoch));
        host.update(AUDIO, 6);
        assert_eq!(port.lock().mode, 6);
        assert!(!port.lock().listen_only);
        assert!(host.poll_listen().is_none());
    }

    #[test]
    fn disabling_audio_cancels_even_if_reselected_between_worker_ticks() {
        let mut host = host();
        assert!(host.accept_listen(1, AUDIO, AUDIO, true).is_none());
        host.update(AUDIO, 2);
        let old = host.audio.port.lock().epoch;
        host.update(0, 2);
        host.update(AUDIO, 2);
        opened(&host.audio.port, old);
        assert!(!host.audio.port.lock().listen_only);
        assert_eq!(host.poll_listen(), Some(control(-1)));
        assert_eq!(host.listen_id, 0);
    }

    #[test]
    fn stale_replies_and_late_release_cannot_affect_a_new_request() {
        let mut client = Client::default();
        let old = client.request(true, true, true).unwrap().unwrap();
        let stop = client.request(false, true, false).unwrap().unwrap();
        assert!(client.reply(old.clone()).is_none());
        let current = client.request(true, true, true).unwrap().unwrap();
        assert_ne!(old.b, current.b);
        assert!(client.reply(stop.clone()).is_none());
        assert!(client.reply(notice(old.b, "x")).is_none());
        let mut host = host();
        assert!(host.accept_listen(current.b, AUDIO, AUDIO, true).is_none());
        assert_eq!(host.accept_listen(stop.b, AUDIO, AUDIO, true), Some(stop));
        assert_eq!(host.listen_id, current.b);
        client.pending = Some(Instant::now() - TIMEOUT);
        assert_eq!(client.timeout(), Some(control(-current.b)));
        assert!(client.reply(current).is_none());
        assert!(!client.cancel());
    }
}
