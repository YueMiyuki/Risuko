mod association;

use std::collections::HashSet;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Mutex, PoisonError};

use tokio::io::AsyncReadExt;
use tokio::net::{TcpStream, UdpSocket};
use tokio_util::sync::{CancellationToken, DropGuard};

use crate::dial::{unbracket, Dialer};
use crate::error::{Error, Result};
use crate::no_proxy::NoProxy;
use crate::proxy::{socks5, Proxy, ProxyScheme};

pub use association::ProxyAssociation;

// Reserved bytes and the fragment number in front of the address
const FRAME_PREFIX: usize = 3;
const MAX_HEADER: usize = FRAME_PREFIX + socks5::MAX_ADDRESS;
const STACK_PAYLOAD: usize = 2048;
const SOCKET_BUFFER_BYTES: usize = 4 * 1024 * 1024;
const MAX_DIRECT_TARGETS: usize = 4096;
const CONTROL_KEEPALIVE: std::time::Duration = std::time::Duration::from_secs(60);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProxyDatagramSource {
    Ip(SocketAddr),
    Host(String, u16),
}

pub fn datagram_source_matches(source: &ProxyDatagramSource, target: SocketAddr) -> bool {
    match source {
        ProxyDatagramSource::Ip(source) => *source == target,
        ProxyDatagramSource::Host(host, port) => host
            .parse::<IpAddr>()
            .is_ok_and(|ip| SocketAddr::new(ip, *port) == target),
    }
}

enum Route {
    Direct,
    Relayed {
        relay: SocketAddr,
        resolve_locally: bool,
        // Cancelled when the TCP connection that keeps the relay alive closes
        closed: CancellationToken,
        _control: DropGuard,
    },
    Blocked(Error),
}

pub struct ProxyDatagram {
    dialer: Dialer,
    pub(crate) sockets: Sockets,
    route: Route,
    direct_targets: Mutex<HashSet<SocketAddr>>,
    scratch: Mutex<Vec<u8>>,
}

impl std::fmt::Debug for ProxyDatagram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyDatagram")
            .field("local_addr", &self.local_addr().ok())
            .finish_non_exhaustive()
    }
}

impl ProxyDatagram {
    fn new(dialer: Dialer, sockets: Sockets, route: Route) -> Self {
        Self {
            dialer,
            sockets,
            route,
            direct_targets: Mutex::default(),
            scratch: Mutex::default(),
        }
    }

    pub(crate) async fn bind(dialer: Dialer) -> Result<Self> {
        let Some(proxy) = dialer.proxy.clone() else {
            let sockets = Sockets::bind(false).await?;
            return Ok(Self::new(dialer, sockets, Route::Direct));
        };
        let ProxyScheme::Socks5 { resolve_locally } = proxy.scheme() else {
            return Err(Error::Socks5Required);
        };
        let (control, relay) = associate(&dialer, &proxy).await?;
        let sockets = Sockets::bind(relay.is_ipv6()).await?;
        sockets.enlarge_buffers();
        let closed = CancellationToken::new();
        let route = Route::Relayed {
            relay,
            resolve_locally,
            _control: hold(control, closed.clone()),
            closed,
        };
        Ok(Self::new(dialer, sockets, route))
    }

    pub(crate) async fn blocked(dialer: Dialer, error: Error) -> Result<Self> {
        let sockets = Sockets::bind(false).await?;
        Ok(Self::new(dialer, sockets, Route::Blocked(error)))
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        Ok(self.sockets.primary.local_addr()?)
    }

    fn no_proxy(&self) -> &NoProxy {
        &self.dialer.no_proxy
    }

    fn is_blocked(&self) -> bool {
        matches!(self.route, Route::Blocked(_))
    }

    pub async fn send_to(&self, payload: &[u8], target: SocketAddr) -> Result<usize> {
        match &self.route {
            Route::Direct => self.sockets.send_to(payload, target).await,
            _ if self.no_proxy().matches_ip(target.ip(), Some(target.port())) => {
                self.send_around(payload, target).await
            }
            Route::Relayed { relay, closed, .. } => {
                let target = socks5::Target::Ip(target);
                self.send_via(*relay, closed, payload, target).await
            }
            Route::Blocked(error) => Err(error.duplicate()),
        }
    }

    pub async fn send_to_host(&self, payload: &[u8], host: &str, port: u16) -> Result<usize> {
        let host = unbracket(host);
        match &self.route {
            Route::Direct => {
                let target = self.dialer.resolve_one(host, port).await?;
                self.sockets.send_to(payload, target).await
            }
            _ if self.no_proxy().matches_host_port(host, Some(port)) => {
                let target = self.dialer.resolve_one(host, port).await?;
                self.send_around(payload, target).await
            }
            Route::Relayed {
                relay,
                resolve_locally,
                closed,
                ..
            } => {
                let target = match socks5::Target::new(host, port) {
                    socks5::Target::Host(..) if *resolve_locally => {
                        socks5::Target::Ip(self.dialer.resolve_one(host, port).await?)
                    }
                    target => target,
                };
                self.send_via(*relay, closed, payload, target).await
            }
            Route::Blocked(error) => Err(error.duplicate()),
        }
    }

    // A bypassed peer: its replies are remembered as ones that may skip the proxy
    async fn send_around(&self, payload: &[u8], target: SocketAddr) -> Result<usize> {
        let sent = self.sockets.send_to(payload, target).await?;
        let mut targets = self
            .direct_targets
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if targets.len() >= MAX_DIRECT_TARGETS {
            targets.clear();
        }
        targets.insert(target);
        Ok(sent)
    }

    async fn send_via(
        &self,
        relay: SocketAddr,
        closed: &CancellationToken,
        payload: &[u8],
        target: socks5::Target<'_>,
    ) -> Result<usize> {
        if closed.is_cancelled() {
            return Err(Error::AssociationClosed);
        }
        let mut address = [0u8; socks5::MAX_ADDRESS];
        let address_len = socks5::write_address(target, &mut address)?;
        let start = FRAME_PREFIX + address_len;
        let length = start + payload.len();
        let mut stack = [0u8; STACK_PAYLOAD + MAX_HEADER];
        let mut heap;
        let frame = if payload.len() <= STACK_PAYLOAD {
            &mut stack[..length]
        } else {
            heap = vec![0u8; length];
            &mut heap[..]
        };
        frame[FRAME_PREFIX..start].copy_from_slice(&address[..address_len]);
        frame[start..].copy_from_slice(payload);
        if self.sockets.primary.send_to(frame, relay).await? != length {
            return Err(Error::ProxyProtocol("short SOCKS5 UDP write".into()));
        }
        Ok(payload.len())
    }

    pub async fn recv_from_target(
        &self,
        buffer: &mut [u8],
    ) -> Result<(usize, ProxyDatagramSource)> {
        match &self.route {
            Route::Direct => {
                let (n, from) = self.sockets.recv_from(buffer).await?;
                Ok((n, ProxyDatagramSource::Ip(from)))
            }
            Route::Blocked(_) => loop {
                let (n, from) = self.sockets.recv_from(buffer).await?;
                if self.may_skip_proxy(from) {
                    return Ok((n, ProxyDatagramSource::Ip(from)));
                }
            },
            Route::Relayed { relay, closed, .. } => {
                let mut scratch = Scratch::take(&self.scratch, buffer.len() + MAX_HEADER);
                loop {
                    let (n, from) = tokio::select! {
                        received = self.sockets.recv_from(&mut scratch.buf) => received?,
                        () = closed.cancelled() => return Err(Error::AssociationClosed),
                    };
                    if let Some(found) =
                        self.unwrap_datagram(&scratch.buf[..n], from, *relay, buffer)
                    {
                        return Ok(found);
                    }
                }
            }
        }
    }

    fn may_skip_proxy(&self, source: SocketAddr) -> bool {
        self.no_proxy().matches_ip(source.ip(), Some(source.port()))
            || self
                .direct_targets
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&source)
    }

    fn unwrap_datagram(
        &self,
        packet: &[u8],
        from: SocketAddr,
        relay: SocketAddr,
        buffer: &mut [u8],
    ) -> Option<(usize, ProxyDatagramSource)> {
        if from != relay {
            if !self.may_skip_proxy(from) {
                return None;
            }
            let n = packet.len().min(buffer.len());
            buffer[..n].copy_from_slice(&packet[..n]);
            return Some((n, ProxyDatagramSource::Ip(from)));
        }
        let [0, 0, 0, rest @ ..] = packet else {
            tracing::trace!("dropping SOCKS5 UDP datagram with a bad header");
            return None;
        };
        let (source, used) = socks5::read_address(rest)
            .inspect_err(|error| tracing::trace!("dropping SOCKS5 UDP datagram: {error}"))
            .ok()?;
        let payload = &rest[used..];
        buffer.get_mut(..payload.len())?.copy_from_slice(payload);
        Some((payload.len(), source))
    }
}

async fn associate(dialer: &Dialer, proxy: &Proxy) -> Result<(TcpStream, SocketAddr)> {
    let mut stream = dialer.dial_proxy(proxy).await?;
    dialer.tune(&stream, dialer.keepalive.or(Some(CONTROL_KEEPALIVE)));
    let peer = stream
        .peer_addr()
        .map_err(|error| Error::Connect(format!("proxy peer address: {error}")))?;
    let handshake = async {
        socks5::negotiate(&mut stream, proxy).await?;
        let anywhere = socks5::Target::Ip((std::net::Ipv4Addr::UNSPECIFIED, 0).into());
        match socks5::request(&mut stream, socks5::UDP_ASSOCIATE, anywhere).await? {
            ProxyDatagramSource::Ip(relay) => Ok(relay),
            ProxyDatagramSource::Host(host, port) => dialer.resolve_one(&host, port).await,
        }
    };
    let mut relay = dialer
        .within(
            || Error::ProxyTimeout("SOCKS5 UDP associate".into()),
            handshake,
        )
        .await?;
    if relay.ip().is_unspecified() {
        relay.set_ip(peer.ip());
    }
    Ok((stream, relay))
}

// The relay lives as long as its TCP connection; dropping the guard closes it
fn hold(mut control: TcpStream, closed: CancellationToken) -> DropGuard {
    let stop = CancellationToken::new();
    let stopped = stop.clone();
    tokio::spawn(async move {
        let mut buf = [0u8; 64];
        let drained = async { while matches!(control.read(&mut buf).await, Ok(n) if n > 0) {} };
        if stopped.run_until_cancelled(drained).await.is_some() {
            closed.cancel();
        }
    });
    stop.drop_guard()
}

// One socket per address family, so a bypassed peer can be reached over either
pub(crate) struct Sockets {
    pub(crate) primary: UdpSocket,
    pub(crate) other: Option<UdpSocket>,
    primary_is_ipv6: bool,
}

impl Sockets {
    async fn bind(primary_is_ipv6: bool) -> Result<Self> {
        let (primary, other) = if primary_is_ipv6 {
            ("[::]:0", "0.0.0.0:0")
        } else {
            ("0.0.0.0:0", "[::]:0")
        };
        let primary = UdpSocket::bind(primary).await?;
        let other = UdpSocket::bind(other)
            .await
            .inspect_err(|error| tracing::debug!("opposite-family UDP socket unavailable: {error}"))
            .ok();
        Ok(Self {
            primary,
            other,
            primary_is_ipv6,
        })
    }

    fn enlarge_buffers(&self) {
        for socket in std::iter::once(&self.primary).chain(&self.other) {
            let socket = socket2::SockRef::from(socket);
            if let Err(error) = socket.set_recv_buffer_size(SOCKET_BUFFER_BYTES) {
                tracing::debug!("SOCKS5 UDP: set SO_RCVBUF failed: {error}");
            }
            if let Err(error) = socket.set_send_buffer_size(SOCKET_BUFFER_BYTES) {
                tracing::debug!("SOCKS5 UDP: set SO_SNDBUF failed: {error}");
            }
        }
    }

    async fn send_to(&self, payload: &[u8], target: SocketAddr) -> Result<usize> {
        let socket = match &self.other {
            Some(other) if target.is_ipv6() != self.primary_is_ipv6 => other,
            _ => &self.primary,
        };
        Ok(socket.send_to(payload, target).await?)
    }

    async fn recv_from(&self, buf: &mut [u8]) -> io::Result<(usize, SocketAddr)> {
        loop {
            let received = match &self.other {
                None => self.primary.recv_from(buf).await,
                Some(other) => {
                    let ready = tokio::select! {
                        ready = self.primary.readable() => ready.map(|()| &self.primary),
                        ready = other.readable() => ready.map(|()| other),
                    };
                    ready.and_then(|socket| socket.try_recv_from(buf))
                }
            };
            match received {
                Err(error) if is_transient(&error) => continue,
                received => return received,
            }
        }
    }
}

// ICMP answers and oversized datagrams on Windows (10040) say nothing about the socket
fn is_transient(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::Interrupted
    ) || error.raw_os_error() == Some(10040)
}

// Reuses one receive buffer, also when a receive is cancelled
struct Scratch<'a> {
    pool: &'a Mutex<Vec<u8>>,
    buf: Vec<u8>,
}

impl<'a> Scratch<'a> {
    fn take(pool: &'a Mutex<Vec<u8>>, needed: usize) -> Self {
        let mut buf = std::mem::take(&mut *pool.lock().unwrap_or_else(PoisonError::into_inner));
        buf.resize(needed, 0);
        Self { pool, buf }
    }
}

impl Drop for Scratch<'_> {
    fn drop(&mut self) {
        let mut slot = self.pool.lock().unwrap_or_else(PoisonError::into_inner);
        if self.buf.capacity() > slot.capacity() {
            *slot = std::mem::take(&mut self.buf);
        }
    }
}
