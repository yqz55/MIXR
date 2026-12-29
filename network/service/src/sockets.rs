//! Tokio is the native host for the tunnel. Only explicit IP endpoints are accepted.
use anyhow::{Result, bail, ensure};
use async_trait::async_trait;
use mixr_routing::peer_rpc::GetIpListResponse;
use mixr_tunnel::{
    connectivity::{
        direct::DirectConnectorHost,
        manual::{ManualConnectorHost, ManualInterfaceAddrs},
    },
    host::dns::{DnsQuery, DnsRecordResolver, DnsResolver, DnsSrvRecord},
    socket::{IpVersion, SocketContext, tcp::*, udp::*},
};
use socket2::{Domain, Socket, Type};
use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
};
use tokio::{
    io::{AsyncRead, AsyncWrite, ReadBuf},
    net::{TcpListener, TcpSocket, TcpStream, UdpSocket},
};
use url::Url;

#[derive(Debug, Clone, PartialEq)]
pub struct Host {
    addresses: Vec<(IpAddr, u32)>,
    source: Option<IpAddr>,
    overlay: Ipv4Addr,
    loopback: bool,
}
impl Host {
    pub fn snapshot(server: SocketAddr, overlay: Ipv4Addr) -> Result<Self> {
        let loopback = server.ip().is_loopback();
        let mut addresses: Vec<_> = if loopback {
            vec![(server.ip(), 0)]
        } else {
            if_addrs::get_if_addrs()?
                .into_iter()
                .filter(|a| {
                    a.is_oper_up()
                        && !a.is_loopback()
                        && !a.is_link_local()
                        && !a.ip().is_unspecified()
                        && !a.ip().is_multicast()
                        && !on_overlay(a.ip(), overlay)
                })
                .map(|a| (a.ip(), a.index.unwrap_or_default()))
                .collect()
        };
        addresses.sort();
        let source = (!server.ip().is_unspecified())
            .then(|| source_for(server).ok().map(|s| s.ip()))
            .flatten();
        Ok(Self {
            addresses,
            source,
            overlay,
            loopback,
        })
    }
    fn remote(&self, addr: SocketAddr) -> io::Result<()> {
        if on_overlay(addr.ip(), self.overlay)
            || addr.ip().is_multicast()
            || addr.ip().is_unspecified()
            || self.loopback != addr.ip().is_loopback()
        {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "invalid physical endpoint",
            ));
        }
        Ok(())
    }
    fn bind_address(&self, local: Option<SocketAddr>, version: IpVersion) -> Result<SocketAddr> {
        let v6 = version == IpVersion::V6;
        let mut addr = local.unwrap_or_else(|| wildcard(v6));
        if self.loopback && addr.ip().is_unspecified() {
            addr.set_ip(if addr.is_ipv6() {
                Ipv6Addr::LOCALHOST.into()
            } else {
                Ipv4Addr::LOCALHOST.into()
            });
        }
        ensure!(
            !on_overlay(addr.ip(), self.overlay) && (!self.loopback || addr.ip().is_loopback()),
            "invalid local tunnel binding"
        );
        Ok(addr)
    }
}
fn wildcard(v6: bool) -> SocketAddr {
    if v6 {
        (Ipv6Addr::UNSPECIFIED, 0).into()
    } else {
        (Ipv4Addr::UNSPECIFIED, 0).into()
    }
}
fn source_for(addr: SocketAddr) -> io::Result<SocketAddr> {
    let socket = std::net::UdpSocket::bind(wildcard(addr.is_ipv6()))?;
    socket.connect(addr)?;
    Ok(SocketAddr::new(socket.local_addr()?.ip(), 0))
}
pub fn on_overlay(ip: IpAddr, overlay: Ipv4Addr) -> bool {
    matches!(ip.to_canonical(),IpAddr::V4(v) if v.octets()[..3]==overlay.octets()[..3])
}
fn socket(
    addr: SocketAddr,
    ty: Type,
    only_v6: bool,
    reuse: bool,
    port: bool,
) -> io::Result<Socket> {
    let sock = Socket::new(Domain::for_address(addr), ty, None)?;
    sock.set_nonblocking(true)?;
    if addr.is_ipv6() {
        sock.set_only_v6(only_v6)?;
    }
    if reuse {
        sock.set_reuse_address(true)?;
    }
    #[cfg(unix)]
    if port {
        sock.set_reuse_port(true)?;
    }
    #[cfg(windows)]
    let _ = port;
    Ok(sock)
}
pub struct Stream(TcpStream);
impl AsyncRead for Stream {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_read(cx, buf)
    }
}
impl AsyncWrite for Stream {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().0).poll_write(cx, buf)
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_flush(cx)
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().0).poll_shutdown(cx)
    }
}
impl VirtualTcpSocket for Stream {
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }
    fn peer_addr(&self) -> io::Result<SocketAddr> {
        self.0.peer_addr()
    }
    fn into_split(self) -> VirtualTcpSplit {
        let (rx, tx) = self.0.into_split();
        (Box::new(rx), Box::new(tx))
    }
}
pub struct Listener(TcpListener, Host);
#[async_trait]
impl VirtualTcpListener for Listener {
    type Socket = Stream;
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }
    async fn accept(&self) -> io::Result<(Stream, SocketAddr)> {
        loop {
            let (s, peer) = self.0.accept().await?;
            if self.1.remote(peer).is_ok() {
                s.set_nodelay(true)?;
                return Ok((Stream(s), peer));
            }
        }
    }
}
#[async_trait]
impl VirtualTcpListenerFactory for Host {
    type Listener = Listener;
    async fn bind_tcp(&self, opts: TcpListenOptions) -> Result<Arc<Listener>> {
        let b = opts.bind;
        let addr = self.bind_address(b.local_addr, b.context.ip_version)?;
        let socket = socket(
            addr,
            Type::STREAM,
            b.only_v6,
            b.reuse_addr.unwrap_or(cfg!(unix)),
            b.reuse_port,
        )?;
        socket.bind(&addr.into())?;
        socket.listen(128)?;
        Ok(Arc::new(Listener(
            TcpListener::from_std(socket.into())?,
            self.clone(),
        )))
    }
}
#[async_trait]
impl VirtualTcpSocketFactory for Host {
    type Socket = Stream;
    async fn connect_tcp(&self, opts: TcpConnectOptions) -> Result<Stream> {
        self.remote(opts.remote_addr)?;
        let b = opts.bind;
        let socket = socket(
            opts.remote_addr,
            Type::STREAM,
            b.only_v6,
            b.reuse_addr.unwrap_or(false),
            b.reuse_port,
        )?;
        if let Some(addr) = b.local_addr {
            socket.bind(&self.bind_address(Some(addr), b.context.ip_version)?.into())?;
        }
        let stream = TcpSocket::from_std_stream(socket.into())
            .connect(opts.remote_addr)
            .await?;
        stream.set_nodelay(true)?;
        Ok(Stream(stream))
    }
}
pub struct Datagram(UdpSocket, Host, SocketContext);
#[async_trait]
impl VirtualUdpSocket for Datagram {
    fn local_addr(&self) -> io::Result<SocketAddr> {
        self.0.local_addr()
    }
    fn socket_context(&self) -> SocketContext {
        self.2.clone()
    }
    async fn send_to(&self, data: &[u8], addr: SocketAddr) -> io::Result<usize> {
        self.1.remote(addr)?;
        self.0.send_to(data, addr).await
    }
    async fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        loop {
            let (n, addr) = self.0.recv_from(buf).await?;
            if self.1.remote(addr).is_ok() {
                return Ok((n, addr));
            }
        }
    }
}
#[async_trait]
impl VirtualUdpSocketFactory for Host {
    type Socket = Datagram;
    async fn bind_udp(&self, b: UdpBindOptions) -> Result<Arc<Datagram>> {
        let addr = self.bind_address(b.local_addr, b.context.ip_version)?;
        let socket = socket(addr, Type::DGRAM, b.only_v6, b.reuse_addr, b.reuse_port)?;
        socket.bind(&addr.into())?;
        Ok(Arc::new(Datagram(
            UdpSocket::from_std(socket.into())?,
            self.clone(),
            b.context,
        )))
    }
}
#[async_trait]
impl ManualConnectorHost for Host {
    async fn local_addr_for_remote(
        &self,
        remote: SocketAddr,
        _: SocketContext,
    ) -> Result<SocketAddr> {
        self.remote(remote)?;
        Ok(source_for(remote)?)
    }
    async fn interface_addrs(&self) -> Result<ManualInterfaceAddrs> {
        let mut out = ManualInterfaceAddrs {
            interface_ipv4s: vec![],
            interface_ipv6s: vec![],
            public_ipv6: None,
        };
        for (ip, _) in &self.addresses {
            match ip {
                IpAddr::V4(v) => out.interface_ipv4s.push(*v),
                IpAddr::V6(v) => out.interface_ipv6s.push(*v),
            }
        }
        Ok(out)
    }
}
#[async_trait]
impl DirectConnectorHost for Host {
    async fn collect_ip_addrs(&self, _: &SocketContext) -> GetIpListResponse {
        let mut list = GetIpListResponse::default();
        for (ip, _) in &self.addresses {
            match ip {
                IpAddr::V4(v) => list.interface_ipv4s.push((*v).into()),
                IpAddr::V6(v) => list.interface_ipv6s.push((*v).into()),
            }
        }
        list
    }
    fn mapped_listeners(&self) -> Vec<Url> {
        vec![]
    }
    fn is_local_ip(&self, ip: &IpAddr) -> bool {
        self.addresses.iter().any(|(addr, _)| addr == ip)
    }
    async fn preferred_ipv6_source(
        &self,
        dest: Ipv6Addr,
        _: SocketContext,
    ) -> Option<PreferredIpv6Source> {
        let addr = source_for((dest, 1).into()).ok()?.ip();
        self.addresses.iter().find_map(|(ip, idx)| match ip {
            IpAddr::V6(v) if *ip == addr => Some(PreferredIpv6Source {
                ip: *v,
                ifindex: *idx,
            }),
            _ => None,
        })
    }
}
#[async_trait]
impl DnsResolver for Host {
    async fn resolve(&self, q: DnsQuery) -> Result<Vec<IpAddr>> {
        Ok(vec![q.host.parse()?])
    }
}
#[async_trait]
impl DnsRecordResolver for Host {
    async fn resolve_txt(&self, _: DnsQuery) -> Result<String> {
        bail!("MIXR requires an explicit relay address")
    }
    async fn resolve_srv(&self, _: DnsQuery) -> Result<Vec<DnsSrvRecord>> {
        Ok(vec![])
    }
}
