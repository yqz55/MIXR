//! Host output endpoint control. Independent of the local "listen" switch.
use super::*;
use crate::Event;
use anyhow::{Result, ensure};

pub(crate) const COMMAND: i32 = 10;
pub(crate) const READ: i32 = -1;

pub(crate) fn allowed(rights: i32, selected: bool) -> bool {
    selected && rights & AUDIO != 0
}

pub(crate) fn request(
    advertised: bool,
    rights: i32,
    selected: bool,
    level: Option<u8>,
) -> Result<Frame> {
    ensure!(advertised, "请先更新被控端 MIXR 以支持系统音量调节。");
    ensure!(allowed(rights, selected), "当前会话没有被控端声音权限。");
    ensure!(level.is_none_or(|n| n <= 100), "音量应在 0–100 之间。");
    Ok(Frame::control(
        Op::Command,
        COMMAND,
        level.map_or(READ, i32::from),
    ))
}

// A negative reply preserves the scalar while muted, including muted zero.
fn reply(level: u8, muted: bool) -> Frame {
    let n = i32::from(level);
    Frame::control(Op::Command, COMMAND, if muted { -1 - n } else { n })
}

pub(crate) fn status(code: i32) -> Result<Event> {
    ensure!((-101..=100).contains(&code), "无效被控端音量");
    Ok(Event::OutputVolume {
        level: if code < 0 { -1 - code } else { code } as u8,
        muted: code < 0,
    })
}

fn notice(text: &str) -> Frame {
    Frame::new(Op::Notice, 0, 0, text.as_bytes().to_vec())
}

impl Channels {
    pub(crate) fn volume_permission(&self, rights: i32, selected: bool) {
        if let Some(worker) = &self.volume {
            // Changing the mode cancels any queued or in-flight slider drag.
            worker.port.configure(if !allowed(rights, selected) {
                0
            } else if self.listen_id != 0 {
                2
            } else {
                1
            });
        }
    }

    pub(crate) fn request_volume(&self, value: i32, rights: i32, selected: bool) -> Option<Frame> {
        if !allowed(rights, selected) {
            return Some(notice("当前会话没有被控端声音权限。"));
        }
        if !(READ..=100).contains(&value) {
            return Some(notice("音量应在 0–100 之间。"));
        }
        if value != READ && self.listen_id != 0 {
            return Some(notice("请先关闭“仅在主控端播放”，再调节被控端音量。"));
        }
        let Some(worker) = self.volume.as_ref().filter(|w| w.thread.is_some()) else {
            return Some(notice("被控端音量服务不可用。"));
        };
        let port = &worker.port;
        let mut state = port.lock();
        if state.mode == 0 || state.closed {
            return Some(notice("会话已停止音量控制。"));
        }
        // A later read must not erase a pending slider adjustment. The setter
        // itself returns the resulting device state.
        if value != READ || state.incoming.is_empty() {
            port.push(
                &mut state.incoming,
                Frame::control(Op::Command, COMMAND, value),
            );
            port.wake.notify_one();
        }
        None
    }

    pub(crate) fn volume_reply(&self) -> Option<Frame> {
        self.volume.as_ref()?.port.take()
    }
}

pub(super) fn output(port: &Port, epoch: u64, _: u32) {
    loop {
        let f = match port.next(epoch, Duration::from_secs(10)) {
            Next::Stop => return,
            Next::Tick => continue,
            Next::Packet(f) => f,
        };
        let level = (f.b != READ).then_some(f.b as u8);
        let answer = match mixr_media::output_volume(level, || port.current(epoch)) {
            Ok((n, muted)) => reply(n, muted),
            Err(_) => notice("无法读取或调节被控端音量，请检查默认播放设备。"),
        };
        port.send(epoch, answer);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_sides_gate_access_before_using_an_endpoint() {
        let host = Channels::new(true);
        for n in [None, Some(0), Some(100)] {
            assert!(request(false, AUDIO, true, n).is_err());
            let frame = request(true, AUDIO, true, n).unwrap();
            assert_eq!(frame.b, n.map_or(READ, i32::from));
            for (rights, selected) in [(0, true), (AUDIO, false), (CLIPBOARD, true)] {
                assert!(request(true, rights, selected, n).is_err());
                assert_eq!(
                    host.request_volume(frame.b, rights, selected).unwrap().op,
                    Op::Notice
                );
            }
        }
        assert!(request(true, AUDIO, true, Some(101)).is_err());
        for n in [i32::MIN, -2, 101, i32::MAX] {
            assert_eq!(host.request_volume(n, AUDIO, true).unwrap().op, Op::Notice);
        }
        assert!(host.volume_reply().is_none());
    }

    #[test]
    fn muted_scalar_and_boundaries_round_trip() {
        for n in 0..=100 {
            for muted in [false, true] {
                let Event::OutputVolume {
                    level,
                    muted: state,
                } = status(reply(n, muted).b).unwrap()
                else {
                    panic!("unexpected event")
                };
                assert_eq!((level, state), (n, muted));
            }
        }
        for code in [i32::MIN, -102, 101, i32::MAX] {
            assert!(status(code).is_err());
        }
    }
}
