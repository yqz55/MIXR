mod outbox;
use crate::identity::Identity;
use anyhow::{Context, Result, bail, ensure};
use mixr_core::{Control, Peer, same_subnet};
use mixr_media::{Frame, Op};
use rustls::{ClientConnection, Connection, ServerConnection};
use socket2::{Domain, Socket, Type};
use std::{
    io::{self, ErrorKind, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream, UdpSocket},
    sync::Arc,
    time::{Duration, Instant},
};
pub const PORT: u16 = 21119;

pub fn owned(local: &str, peer: &str) -> bool {
    if !same_subnet(local, peer) {
        return false;
    }
    use windows_sys::{
        Win32::NetworkManagement::{IpHelper::*, Ndis::NET_LUID_LH},
        core::GUID,
    };
    let Ok(addr) = peer.parse::<Ipv4Addr>() else {
        return false;
    };
    let mut i = 0;
    let mut luid = NET_LUID_LH::default();
    let mut g = GUID::default();
    let id = GUID::from_u128(0xb26187a691654079820890ae9343fe82);
    unsafe {
        if GetBestInterface(u32::from_ne_bytes(addr.octets()), &mut i) != 0
            || ConvertInterfaceIndexToLuid(i, &mut luid) != 0
            || ConvertInterfaceLuidToGuid(&luid, &mut g) != 0
            || (g.data1, g.data2, g.data3, g.data4) != (id.data1, id.data2, id.data3, id.data4)
        {
            return false;
        }
    }
    UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))
        .and_then(|s| {
            s.connect((addr, PORT))?;
            s.local_addr()
        })
        .is_ok_and(|a| a.ip().to_string() == local)
}
pub struct Link {
    socket: TcpStream,
    tls: Connection,
    outbox: Option<outbox::Outbox>,
    buffer: Vec<u8>,
    start: Instant,
    last_read: Instant,
    last_ping: Instant,
    pub local: SocketAddr,
    pub remote: SocketAddr,
    pub latency: Option<u32>,
}
impl Link {
    pub fn dial(local: &str, p: &Peer, id: &Identity) -> Result<Self> {
        ensure!(owned(local, &p.address), "MIXR 私网路由未就绪");
        let socket = Socket::new(Domain::IPV4, Type::STREAM, None)?;
        socket.bind(&SocketAddr::from((local.parse::<Ipv4Addr>()?, 0)).into())?;
        let addr = SocketAddr::from((p.address.parse::<Ipv4Addr>()?, PORT));
        socket.connect_timeout(&addr.into(), Duration::from_secs(4))?;
        Self::connect(socket.into(), p, id, false)
    }
    pub fn connect(mut socket: TcpStream, p: &Peer, id: &Identity, server: bool) -> Result<Self> {
        socket.set_nonblocking(false)?;
        socket.set_nodelay(true)?;
        socket.set_read_timeout(Some(Duration::from_secs(10)))?;
        socket.set_write_timeout(Some(Duration::from_secs(6)))?;
        let local = socket.local_addr()?;
        let remote = socket.peer_addr()?;
        let mut tls = if server {
            Connection::Server(ServerConnection::new(Arc::new(id.server()?))?)
        } else {
            Connection::Client(ClientConnection::new(
                Arc::new(id.client(p)?),
                remote.ip().into(),
            )?)
        };
        tls.complete_io(&mut socket)?;
        let cert = tls
            .peer_certificates()
            .and_then(|c| c.first())
            .context("缺少客户端证书")?;
        ensure!(
            p.fingerprint.eq_ignore_ascii_case(&mixr_auth::digest(cert)),
            "设备指纹不匹配"
        );
        let now = Instant::now();
        Ok(Self {
            socket,
            tls,
            outbox: None,
            buffer: vec![],
            start: now,
            last_read: now,
            last_ping: now,
            local,
            remote,
            latency: None,
        })
    }
    pub fn send_control(&mut self, c: &Control) -> Result<()> {
        let mut b = vec![];
        c.write(&mut b)?;
        self.write(&b)
    }
    pub fn display_timeout(&self) -> Result<()> {
        // On-demand driver activation can take longer than the normal
        // control timeout. The 30s total handshake deadline still applies.
        self.socket
            .set_read_timeout(Some(Duration::from_secs(25)))?;
        Ok(())
    }
    pub fn receive_control(&mut self) -> Result<Control> {
        let mut header = [0; 4];
        self.fill(&mut header)?;
        let size = u32::from_be_bytes(header) as usize;
        ensure!((1..=65536).contains(&size), "控制消息长度错误");
        let mut body = vec![0; size + 4];
        body[..4].copy_from_slice(&header);
        self.fill(&mut body[4..])?;
        Control::read(&mut body.as_slice())
    }
    fn fill(&mut self, mut b: &mut [u8]) -> Result<()> {
        while !b.is_empty() {
            ensure!(self.start.elapsed() < Duration::from_secs(30), "握手超时");
            match self.tls.reader().read(b) {
                Ok(0) => bail!("会话已关闭"),
                Ok(n) => b = &mut b[n..],
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    self.tls.complete_io(&mut self.socket)?;
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(())
    }
    fn write(&mut self, mut b: &[u8]) -> Result<()> {
        while !b.is_empty() {
            let n = self.tls.writer().write(b)?;
            ensure!(n > 0, "TLS 缓冲区已满");
            b = &b[n..];
            while self.tls.wants_write() {
                ensure!(self.tls.write_tls(&mut self.socket)? > 0, "写入中断")
            }
        }
        Ok(())
    }
    /// Switch only admitted video sessions. Handshakes, control RPCs and
    /// file transfers retain their original blocking write semantics.
    pub fn begin_stream(&mut self) -> Result<()> {
        ensure!(
            self.outbox.is_none() && !self.tls.is_handshaking(),
            "串流状态无效"
        );
        self.socket.set_nonblocking(true)?;
        self.outbox = Some(outbox::Outbox::default());
        Ok(())
    }
    pub fn allow_bulk(&self) -> bool {
        self.outbox
            .as_ref()
            .is_none_or(|out| out.empty() && !self.tls.wants_write())
    }
    pub fn send_owned(&mut self, frame: Frame) -> Result<()> {
        if let Some(out) = &mut self.outbox {
            let idle = out.empty() && !self.tls.wants_write();
            out.push(frame)?;
            if idle {
                out.flush(&mut self.tls, &mut self.socket)?;
            }
            return Ok(());
        }
        self.write_frame(&frame)
    }
    pub fn send(&mut self, f: &Frame) -> Result<()> {
        if self.outbox.is_some() {
            return self.send_owned(f.clone());
        }
        self.write_frame(f)
    }
    fn write_frame(&mut self, f: &Frame) -> Result<()> {
        let mut b = Vec::with_capacity(f.data.len() + 16);
        f.write(&mut b)?;
        self.write(&b)
    }
    fn micros(&self) -> i32 {
        self.start.elapsed().as_micros() as i32
    }
    fn complete(&mut self) -> Result<Option<Frame>> {
        if self.buffer.len() < 16 {
            return Ok(None);
        }
        let op = Op::try_from(self.buffer[0])?;
        let len = u32::from_le_bytes(self.buffer[12..16].try_into().unwrap()) as usize;
        ensure!(len <= op.max_len(), "数据帧长度无效");
        if self.buffer.len() < 16 + len {
            return Ok(None);
        }
        let f = Frame::read(&mut self.buffer.as_slice())?;
        self.buffer.drain(..16 + len);
        self.last_read = Instant::now();
        Ok(Some(f))
    }
    // Preserve partial reads between UI/capture ticks, including fragmented headers.
    fn pull(&mut self) -> Result<Option<Frame>> {
        if let Some(f) = self.complete()? {
            return Ok(Some(f));
        }
        let mut chunk = [0u8; 16384];
        for _ in 0..256 {
            match self.tls.reader().read(&mut chunk) {
                Ok(0) => bail!("对端已关闭连接"),
                Ok(n) => {
                    self.buffer.extend_from_slice(&chunk[..n]);
                    if let Some(f) = self.complete()? {
                        return Ok(Some(f));
                    }
                }
                Err(e) if e.kind() == ErrorKind::WouldBlock => {
                    if self.outbox.is_none() {
                        self.socket.set_nonblocking(true)?;
                    }
                    let r = self.tls.read_tls(&mut self.socket);
                    if self.outbox.is_none() {
                        self.socket.set_nonblocking(false)?;
                    }
                    match r {
                        Ok(0) => bail!("连接中断"),
                        Ok(_) => {
                            self.tls.process_new_packets()?;
                        }
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                        Err(e) => return Err(e.into()),
                    }
                }
                Err(e) => return Err(e.into()),
            }
        }
        Ok(None)
    }
    pub fn poll(&mut self) -> Result<Option<Frame>> {
        if let Some(out) = &mut self.outbox {
            out.flush(&mut self.tls, &mut self.socket)?;
        }
        ensure!(
            self.last_read.elapsed() < Duration::from_secs(15),
            "会话超时"
        );
        if self.last_ping.elapsed() >= Duration::from_secs(1) {
            self.send(&Frame::control(Op::Ping, self.micros(), 0))?;
            self.last_ping = Instant::now()
        }
        for _ in 0..16 {
            let Some(f) = self.pull()? else { break };
            match f.op {
                Op::Ping => self.send(&Frame::control(Op::Pong, f.a, 0))?,
                Op::Pong => {
                    let t = self.micros().wrapping_sub(f.a);
                    if (0..60_000_000).contains(&t) {
                        self.latency = Some(t as u32 / 1000)
                    }
                }
                Op::Failure => bail!("{}", String::from_utf8_lossy(&f.data)),
                _ => return Ok(Some(f)),
            }
        }
        Ok(None)
    }
}
impl Drop for Link {
    fn drop(&mut self) {
        if let Some(out) = &mut self.outbox {
            // Give final release/lock commands a short drain window. Never
            // strand the session's cleanup thread behind a stalled peer.
            let deadline = Instant::now() + Duration::from_millis(60);
            while !out.empty() || self.tls.wants_write() {
                if Instant::now() >= deadline || out.flush(&mut self.tls, &mut self.socket).is_err()
                {
                    return;
                }
                if !out.empty() || self.tls.wants_write() {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
        self.tls.send_close_notify();
        let _ = self.tls.write_tls(&mut self.socket);
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn authenticated_control_and_transfer() -> Result<()> {
        let a = Identity::create()?;
        let b = Identity::create()?;
        let pa = Peer {
            fingerprint: a.fingerprint(),
            ..Default::default()
        };
        let pb = Peer {
            fingerprint: b.fingerprint(),
            ..Default::default()
        };
        use mixr_core::{Device, Grants, Kind, Open};
        use mixr_transfer::{Client, Host, Notice, Request};
        let l = std::net::TcpListener::bind("127.0.0.1:0")?;
        let addr = l.local_addr()?;
        let temp = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR"))?;
        let src = temp.path().join("source.bin");
        let dst = temp.path().join("received.bin");
        let data = (0..270123_u32).map(|i| (i % 251) as u8).collect::<Vec<_>>();
        std::fs::write(&src, &data)?;
        let t = std::thread::spawn(move || -> Result<()> {
            let mut c = Link::connect(l.accept()?.0, &pa, &b, true)?;
            let m = c.receive_control()?;
            assert_eq!(m.action, "mixr-files");
            let mut grants = Grants::default();
            let token = grants.issue(&pa, Kind::Files, Instant::now())?;
            c.send_control(&Control::new(&m.action, Some(token)))?;
            drop(c);
            let mut c = Link::connect(l.accept()?.0, &pa, &b, true)?;
            let m = c.receive_control()?;
            assert_eq!(m.action, "mixr-session-v2");
            let open: Open = serde_json::from_str(m.data.as_deref().unwrap())?;
            let kind = open.check()?;
            assert_eq!(kind, Kind::Files);
            grants.consume(&open.token, &pa, kind, Instant::now())?;
            assert!(
                grants
                    .consume(&open.token, &pa, kind, Instant::now())
                    .is_err()
            );
            let mut host = Host::default();
            loop {
                if let Some(f) = c.poll()? {
                    let finish = f.op == Op::Finish;
                    host.receive(f)?;
                    while let Some(r) = host.next_frame()? {
                        c.send(&r)?;
                    }
                    if finish {
                        break;
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(1))
                }
            }
            Ok(())
        });
        let mut c = Link::connect(TcpStream::connect(addr)?, &pb, &a, false)?;
        c.send_control(&Control::new("mixr-files", None))?;
        let token = c.receive_control()?.response("mixr-files")?;
        drop(c);
        let open = Open::new(Kind::Files, token, &Device::default())?;
        let mut c = Link::connect(TcpStream::connect(addr)?, &pb, &a, false)?;
        c.send_control(&Control::new(
            "mixr-session-v2",
            Some(serde_json::to_string(&open)?),
        ))?;
        let mut files = Client::default();
        c.send(
            &files
                .start(Request::Upload {
                    local: src.to_string_lossy().into_owned(),
                    remote: dst.to_string_lossy().into_owned(),
                    replace: false,
                })?
                .unwrap(),
        )?;
        while files.busy() {
            if let Some(f) = c.poll()? {
                files.receive(f)?
            }
            if let Some(f) = files.next_frame()? {
                c.send(&f)?
            } else {
                std::thread::sleep(Duration::from_millis(1))
            }
        }
        let mut done = false;
        while let Some(n) = files.notice() {
            done |= matches!(n, Notice::Done)
        }
        ensure!(done, "missing completion receipt");
        t.join().unwrap()?;
        assert_eq!(std::fs::read(dst)?, data);
        Ok(())
    }
}
