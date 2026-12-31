//! Game video uses only the addresses of the established, authenticated TCP
//! connection. No endpoint is accepted from a protocol record.
use crate::{
    Frame, Op, invalid,
    rtp::{BYTES, Packetizer, Reassembler},
};
use socket2::SockRef;
use std::{
    io,
    net::{SocketAddr, UdpSocket},
    time::{Duration, Instant},
};

fn socket(local: SocketAddr, remote: SocketAddr) -> io::Result<UdpSocket> {
    if !local.is_ipv4()
        || !remote.is_ipv4()
        || local.port() == 0
        || remote.port() == 0
        || local.ip().is_unspecified()
        || remote.ip().is_unspecified()
        || remote.ip().is_multicast()
    {
        return Err(invalid("invalid game endpoints"));
    }
    let s = UdpSocket::bind(local)?;
    let settings = SockRef::from(&s);
    settings.set_recv_buffer_size(4 * 1024 * 1024)?;
    settings.set_send_buffer_size(1024 * 1024)?;
    s.set_write_timeout(Some(Duration::from_millis(250)))?;
    s.connect(remote)?;
    if s.local_addr()? != local {
        return Err(invalid("game video route changed"));
    }
    Ok(s)
}
fn challenge(data: &[u8]) -> [u8; 20] {
    let mut result = [0; 20];
    result[..16].copy_from_slice(&data[32..]);
    result[19] = 1;
    result
}

pub struct GameSender {
    socket: UdpSocket,
    packetizer: Packetizer,
    cookie: [u8; 20],
    created: Instant,
    probe: Option<Instant>,
    ready: Option<Instant>,
    fallback: bool,
    refresh: bool,
    last_refresh: Option<Instant>,
}
impl GameSender {
    pub fn offer(local: SocketAddr, remote: SocketAddr) -> io::Result<(Self, Frame)> {
        let socket = socket(local, remote)?;
        let mut data = vec![0u8; 48];
        getrandom::fill(&mut data)
            .map_err(|_| io::Error::other("failed to generate session key"))?;
        let packetizer = Packetizer::new(data[..32].try_into().unwrap());
        let cookie = challenge(&data);
        Ok((
            Self {
                socket,
                packetizer,
                cookie,
                created: Instant::now(),
                probe: None,
                ready: None,
                fallback: false,
                refresh: false,
                last_refresh: None,
            },
            Frame::new(Op::DatagramOffer, 0, 0, data),
        ))
    }
    pub fn signal(&mut self, frame: &Frame) -> io::Result<()> {
        if frame.op != Op::DatagramControl || !frame.data.is_empty() {
            return Err(invalid("invalid video control"));
        }
        match frame.a {
            1 if self.probe.is_none() => {
                self.probe = Some(Instant::now());
                self.socket.send(&self.cookie)?;
            }
            2 if self.probe.is_some() && self.ready.is_none() => {
                self.ready = Some(Instant::now());
                self.refresh = true;
            }
            1 | 2 => {}
            3 => self.refresh = true,
            4 => self.fallback = true,
            _ => return Err(invalid("unknown video control")),
        }
        Ok(())
    }
    pub fn needs_keyframe(&mut self) -> bool {
        if self.refresh
            && self
                .last_refresh
                .is_none_or(|t| t.elapsed() >= Duration::from_millis(250))
        {
            self.last_refresh = Some(Instant::now());
            self.refresh = false;
            return true;
        }
        false
    }
    /// Ok(false) means continue using TLS during negotiation. On any error
    /// discard the sender, signal Reliable over TLS and restart at an IDR.
    pub fn send(&mut self, frame: &Frame) -> io::Result<bool> {
        if self.fallback {
            return Err(io::Error::other("peer requested reliable video"));
        }
        let Some(ready) = self.ready else {
            if self.created.elapsed() > Duration::from_secs(5) {
                return Err(io::ErrorKind::TimedOut.into());
            }
            if self
                .probe
                .is_some_and(|t| t.elapsed() >= Duration::from_millis(150))
            {
                self.socket.send(&self.cookie)?;
                self.probe = Some(Instant::now());
            }
            return Ok(false);
        };
        let timestamp = ready.elapsed().as_millis().wrapping_mul(90) as u32;
        for packet in self.packetizer.split(frame, timestamp)? {
            if self.socket.send(&packet)? != packet.len() {
                return Err(io::ErrorKind::WriteZero.into());
            }
        }
        Ok(true)
    }
}

pub struct GameReceiver {
    socket: UdpSocket,
    assembler: Reassembler,
    cookie: [u8; 20],
    ready: bool,
    live: bool,
    last: Instant,
    last_request: Option<Instant>,
    recoveries: u8,
}
impl GameReceiver {
    pub fn accept(
        local: SocketAddr,
        remote: SocketAddr,
        offer: &Frame,
    ) -> io::Result<(Self, Frame)> {
        if offer.op != Op::DatagramOffer || offer.data.len() != 48 {
            return Err(invalid("invalid datagram offer"));
        }
        let socket = socket(local, remote)?;
        socket.set_nonblocking(true)?;
        socket.send(&[0])?;
        let cookie = challenge(&offer.data);
        let assembler = Reassembler::new(offer.data[..32].try_into().unwrap());
        Ok((
            Self {
                socket,
                assembler,
                cookie,
                ready: false,
                live: false,
                last: Instant::now(),
                last_request: None,
                recoveries: 0,
            },
            Frame::control(Op::DatagramControl, 1, 0),
        ))
    }
    pub fn live(&self) -> bool {
        self.live
    }
    pub fn sample_loss(&mut self) -> Option<f64> {
        self.assembler.sample_loss()
    }
    /// Video is consumed by the local decoder. DatagramControl must go back
    /// over TLS. On error drop this receiver and send DatagramControl(4).
    pub fn poll(&mut self) -> io::Result<Option<Frame>> {
        if self.last.elapsed() > Duration::from_secs(3) {
            return Err(io::ErrorKind::TimedOut.into());
        }
        let mut buf = [0; BYTES + 1];
        for _ in 0..960 {
            let n = match self.socket.recv(&mut buf) {
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => return Err(e),
            };
            if !self.ready {
                if n == self.cookie.len()
                    && self
                        .cookie
                        .iter()
                        .zip(&buf)
                        .fold(0u8, |acc, (&a, &b)| acc | (a ^ b))
                        == 0
                {
                    self.ready = true;
                    self.last = Instant::now();
                    return Ok(Some(Frame::control(Op::DatagramControl, 2, 0)));
                }
            } else if self.assembler.feed(&buf[..n])
                && let Some(frame) = self.pop()?
            {
                return Ok(Some(frame));
            }
        }
        self.pop()
    }
    fn pop(&mut self) -> io::Result<Option<Frame>> {
        let Some(frame) = self.assembler.pop()? else {
            return Ok(None);
        };
        if frame.op == Op::Video {
            self.last = Instant::now();
            self.live = true;
            self.recoveries = 0;
        } else {
            if self
                .last_request
                .is_some_and(|t| t.elapsed() < Duration::from_millis(250))
            {
                return Ok(None);
            }
            self.last_request = Some(Instant::now());
            self.recoveries += 1;
            if self.recoveries > 5 {
                return Err(io::Error::other("excessive video loss"));
            }
        }
        Ok(Some(frame))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authenticated_loopback_and_reliable_fallback() {
        // Windows can reserve different port ranges for TCP and UDP. Test
        // only the UDP path with two actual free UDP endpoints.
        let a = UdpSocket::bind("127.0.0.1:0").unwrap();
        let b = UdpSocket::bind("127.0.0.1:0").unwrap();
        let (host, peer) = (a.local_addr().unwrap(), b.local_addr().unwrap());
        drop((a, b));
        let (mut sender, offer) = GameSender::offer(host, peer).unwrap();
        let (mut receiver, probe) = GameReceiver::accept(peer, host, &offer).unwrap();
        let frame = Frame::new(Op::Video, 0x0104_0000, 0, vec![7; 12943]);
        assert!(!sender.send(&frame).unwrap());
        sender.signal(&probe).unwrap();
        let mut wait = || loop {
            if let Some(msg) = receiver.poll().unwrap() {
                break msg;
            }
            std::thread::yield_now();
        };
        sender.signal(&wait()).unwrap();
        assert!(sender.needs_keyframe());
        assert!(sender.send(&frame).unwrap());
        assert_eq!(wait(), frame);
        sender
            .signal(&Frame::control(Op::DatagramControl, 4, 0))
            .unwrap();
        assert!(sender.send(&frame).is_err());
    }
}
