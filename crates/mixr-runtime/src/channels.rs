//! Per-session audio and clipboard workers. Only the session loop touches the wire.
pub(crate) mod listen;
pub(crate) mod microphone;
pub(crate) mod volume;
use mixr_clipboard::Clipboard;
use mixr_core::rights::{AUDIO, CLIPBOARD};
use mixr_media::{AudioCapture, AudioPlayer, Frame, Op};
use std::{
    collections::VecDeque,
    sync::{Arc, Condvar, Mutex, MutexGuard},
    thread::{Builder, JoinHandle},
    time::{Duration, Instant},
};

pub(super) struct Channels {
    host: bool,
    // Positive for a pending/active request, negative while releasing it.
    listen_id: i32,
    audio: Worker,
    volume: Option<Worker>,
    clipboard: Worker,
}

impl Channels {
    pub fn new(host: bool) -> Self {
        Self {
            host,
            listen_id: 0,
            // Three 10 ms packets per direction. Keep only the latest clipboard change.
            audio: Worker::new("mixr-audio", 3, if host { capture } else { playback }),
            // A drag only needs its most recent requested level. Endpoint calls
            // stay off the session and loopback capture threads.
            volume: host.then(|| Worker::new("mixr-output", 1, volume::output)),
            clipboard: Worker::new("mixr-clipboard", 1, clipboard),
        }
    }

    /// The session supplies the intersection of permissions and active switches.
    pub fn update(&mut self, enabled: i32, channels: u32) {
        let sound = enabled & AUDIO != 0 && matches!(channels, 2 | 6 | 8);
        if !sound && self.listen_id > 0 {
            self.listen_id = -self.listen_id;
        }
        self.audio
            .port
            .configure_audio(if sound { channels } else { 0 }, self.listen_id > 0);
        self.clipboard
            .port
            .configure(u32::from(enabled & CLIPBOARD != 0));
    }

    pub fn receive(&self, f: Frame) {
        let port = match f.op {
            Op::Audio if !self.host => &self.audio.port,
            Op::Clipboard => &self.clipboard.port,
            _ => return,
        };
        if f.data.is_empty() || f.data.len() > f.op.max_len() {
            return;
        }
        let mut state = port.lock();
        if state.mode == 0 || (f.op == Op::Audio && f.a != state.mode as i32) {
            return;
        }
        port.push(&mut state.incoming, f);
        port.wake.notify_one();
    }

    pub fn poll(&self) -> Option<Frame> {
        self.audio
            .port
            .take()
            .or_else(|| self.clipboard.port.take())
    }
}

impl Drop for Channels {
    fn drop(&mut self) {
        for worker in [&self.audio, &self.clipboard]
            .into_iter()
            .chain(&self.volume)
        {
            worker.close();
        }
    }
}

struct Worker {
    port: Arc<Port>,
    thread: Option<JoinHandle<()>>,
}

impl Worker {
    fn close(&self) {
        let mut state = self.port.lock();
        if !state.closed {
            state.closed = true;
            state.incoming.clear();
            state.outgoing.clear();
            self.port.wake.notify_one();
        }
    }

    fn new(name: &str, limit: usize, run: fn(&Port, u64, u32)) -> Self {
        let port = Arc::new(Port::new(limit));
        let queue = port.clone();
        let thread = Builder::new()
            .name(name.into())
            .spawn(move || {
                loop {
                    let mut state = queue.lock();
                    // The previous endpoint, including any mute guard, has dropped.
                    state.running_only = false;
                    while !state.closed && state.mode == 0 {
                        state = queue.wake.wait(state).unwrap();
                    }
                    if state.closed {
                        return;
                    }
                    let (epoch, mode) = (state.epoch, state.mode);
                    state.running_only = state.listen_only;
                    drop(state);
                    run(&queue, epoch, mode);
                }
            })
            .ok();
        Self { port, thread }
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        // Stop even standalone workers, and complete device calls on their
        // owning thread before releasing the session.
        self.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

// Keep all OS calls, image processing, codecs and socket I/O outside this lock.
struct Port {
    state: Mutex<State>,
    wake: Condvar,
    limit: usize,
}

#[derive(Default)]
struct State {
    mode: u32,
    listen_only: bool,
    running_only: bool,
    epoch: u64,
    closed: bool,
    incoming: VecDeque<Frame>,
    outgoing: VecDeque<Frame>,
    endpoint: Option<std::io::Result<()>>,
}

enum Next {
    Packet(Frame),
    Tick,
    Stop,
}

impl Port {
    fn new(limit: usize) -> Self {
        Self {
            state: Mutex::default(),
            wake: Condvar::new(),
            limit,
        }
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn configure(&self, mode: u32) {
        self.configure_audio(mode, false);
    }

    fn configure_audio(&self, mode: u32, listen_only: bool) {
        let mut state = self.lock();
        // A concurrent layout change must not discard an exclusive capture
        // failure and reacquire mute before the session observes the error.
        if state.listen_only && listen_only && matches!(state.endpoint, Some(Err(_))) {
            return;
        }
        if state.mode != mode || state.listen_only != listen_only {
            state.mode = mode;
            state.listen_only = listen_only;
            // Even a disable/enable pair between two worker ticks invalidates
            // the old device, clipboard sequence and any in-flight results.
            state.epoch = state.epoch.wrapping_add(1);
            state.endpoint = None;
            state.incoming.clear();
            state.outgoing.clear();
            self.wake.notify_one();
        }
    }

    fn push(&self, queue: &mut VecDeque<Frame>, packet: Frame) {
        if queue.len() == self.limit {
            queue.pop_front();
        }
        queue.push_back(packet);
    }

    fn take(&self) -> Option<Frame> {
        self.lock().outgoing.pop_front()
    }

    fn current(&self, epoch: u64) -> bool {
        let state = self.lock();
        !state.closed && state.epoch == epoch && state.mode != 0
    }

    fn send(&self, epoch: u64, frame: Frame) {
        let mut state = self.lock();
        if !state.closed && state.epoch == epoch && state.mode != 0 {
            self.push(&mut state.outgoing, frame);
        }
    }

    fn next(&self, epoch: u64, delay: Duration) -> Next {
        let (mut state, _) = self
            .wake
            .wait_timeout_while(self.lock(), delay, |s| {
                !s.closed && s.epoch == epoch && s.incoming.is_empty()
            })
            .unwrap();
        if state.closed || state.epoch != epoch {
            Next::Stop
        } else {
            state.incoming.pop_front().map_or(Next::Tick, Next::Packet)
        }
    }
}

fn opened(port: &Port, epoch: u64) {
    let mut state = port.lock();
    if state.epoch == epoch && !state.closed {
        state.endpoint = Some(Ok(()));
    }
}

fn failed(port: &Port, epoch: u64, error: std::io::Error) {
    let mut state = port.lock();
    if state.epoch != epoch || state.closed {
        return;
    }
    state.incoming.clear();
    state.outgoing.clear();
    state.endpoint = Some(Err(error));
    // An opt-in endpoint must not reopen until its owner handles the failure.
    while !state.closed && state.epoch == epoch {
        state = port.wake.wait(state).unwrap();
    }
}

fn capture(port: &Port, epoch: u64, channels: u32) {
    let listen_only = port.lock().running_only;
    while port.current(epoch) {
        let run = || -> std::io::Result<()> {
            let mut device = if listen_only {
                let device = AudioCapture::listen_only(channels, || port.current(epoch))?;
                opened(port, epoch);
                device
            } else {
                AudioCapture::new(channels)?
            };
            while port.current(epoch) {
                if let Some(f) = device.next_frame()? {
                    port.send(epoch, f);
                } else if let Next::Stop = port.next(epoch, Duration::from_millis(2)) {
                    break;
                }
            }
            Ok(())
        };
        // Release the endpoint before notifying the session. Only ordinary
        // loopback retries automatically after a device failure.
        match run() {
            Ok(()) => return,
            Err(e) if listen_only => {
                failed(port, epoch, e);
                return;
            }
            // Rebind promptly after a user selects a different output.
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => {}
        }
        if let Next::Stop = port.next(epoch, Duration::from_secs(3)) {
            return;
        }
    }
}

fn playback(port: &Port, epoch: u64, channels: u32) {
    let mut device = None;
    let mut retry = Instant::now();
    loop {
        let frame = match port.next(epoch, Duration::from_secs(1)) {
            Next::Stop => return,
            Next::Tick => continue,
            Next::Packet(f) => f,
        };
        if device.is_none() && Instant::now() >= retry {
            device = AudioPlayer::new(channels).ok();
            retry = Instant::now() + Duration::from_secs(1);
        }
        if let Some(player) = &mut device
            && port.current(epoch)
            && player.play(&frame).is_err()
        {
            device = None;
        }
    }
}

fn clipboard(port: &Port, epoch: u64, _: u32) {
    // A fresh Clipboard snapshots the sequence before reading any contents.
    let mut clipboard = Clipboard::default();
    while port.current(epoch) {
        if let Some(frame) = clipboard.poll(true) {
            port.send(epoch, frame);
        }
        match port.next(epoch, Duration::from_millis(200)) {
            Next::Stop => return,
            Next::Tick => {}
            Next::Packet(frame) => {
                if port.current(epoch) {
                    let _ = clipboard.apply(&frame);
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn revocation_discards_both_directions_and_delayed_results() {
        let port = Port::new(1);
        port.configure(1);
        let old = port.lock().epoch;
        let change = || Frame::new(Op::Clipboard, 0, 0, vec![1]);
        port.lock().incoming.push_back(change());
        port.send(old, change());
        port.configure(0);
        port.configure(1);
        port.send(old, change());
        assert!(port.take().is_none());
        assert!(port.lock().incoming.is_empty());
        assert!(matches!(port.next(old, Duration::ZERO), Next::Stop));
    }

    #[test]
    fn audio_keeps_recent_frames_and_flushes_on_layout_change() {
        let port = Port::new(3);
        port.configure(2);
        let epoch = port.lock().epoch;
        for i in 0..5 {
            port.send(epoch, Frame::new(Op::Audio, 2, 0, vec![i]));
        }
        port.configure(2);
        assert_eq!(port.take().unwrap().data, [2]);
        port.configure(6);
        assert!(port.take().is_none());
    }
}
