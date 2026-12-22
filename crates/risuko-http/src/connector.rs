use std::collections::HashSet;
use std::fmt;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::{Arc, OnceLock};
use std::task::{Context, Poll};
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt};

use http::Uri;
use hyper::rt::ReadBufCursor;
use hyper_util::client::legacy::connect::{Connected, Connection};
use hyper_util::rt::TokioIo;
use rustls::pki_types::ServerName;
use rustls::ClientConfig;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf};
use tokio::net::{TcpStream, UdpSocket};
use tokio::sync::Mutex;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_util::sync::CancellationToken;
use tower_service::Service;

use crate::client::build_tls;
use crate::error::{Error, Result as HttpResult};
use crate::proxy::{percent_decode_str, NoProxy, Proxy, ProxyScheme};
use crate::resolver::{GlobalResolver, SharedResolver};

pub(crate) const DEFAULT_KEEPALIVE: Duration = Duration::from_secs(60);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const KEEPALIVE_RETRIES: u32 = 4;

#[derive(Clone)]
pub(crate) struct Connector {
    pub(crate) tls: Arc<OnceLock<Arc<ClientConfig>>>,
    pub(crate) accept_invalid_certs: bool,
    pub(crate) http1_only: bool,
    pub(crate) resolver: SharedResolver,
    pub(crate) proxy: Option<Arc<Proxy>>,
    pub(crate) no_proxy: Option<Arc<NoProxy>>,
    pub(crate) connect_timeout: Option<Duration>,
    pub(crate) tcp_nodelay: bool,
    pub(crate) tcp_keepalive: Option<Duration>,
    pub(crate) local_addr: Option<SocketAddr>,
    pub(crate) direct_address_filter: Option<Arc<dyn Fn(IpAddr) -> bool + Send + Sync>>,
}

impl Connector {
    fn tls_connector(&self) -> TlsConnector {
        let config = self
            .tls
            .get_or_init(|| build_tls(self.accept_invalid_certs, self.http1_only));
        TlsConnector::from(config.clone())
    }
}

#[derive(Clone)]
pub struct ProxyConnector {
    inner: Connector,
    udp_inner: Option<Connector>,
}

impl fmt::Debug for ProxyConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ProxyConnector")
            .field(
                "proxy",
                &self.inner.proxy.as_deref().map(redacted_proxy_url),
            )
            .field("no_proxy", &self.inner.no_proxy.as_deref())
            .field(
                "udp_proxy",
                &self.udp_inner().proxy.as_deref().map(redacted_proxy_url),
            )
            .field("udp_no_proxy", &self.udp_inner().no_proxy.as_deref())
            .finish()
    }
}

fn redacted_proxy_url(proxy: &Proxy) -> String {
    proxy.redacted_url()
}

impl ProxyConnector {
    pub fn new(proxy: Option<Proxy>) -> Self {
        let no_proxy = proxy
            .as_ref()
            .and_then(|proxy| proxy.no_proxy.as_deref().cloned())
            .unwrap_or_default();
        Self {
            inner: Connector {
                tls: Arc::new(OnceLock::from(Arc::new(empty_tls_config()))),
                accept_invalid_certs: false,
                http1_only: false,
                resolver: Arc::new(GlobalResolver),
                proxy: proxy.map(Arc::new),
                no_proxy: Some(Arc::new(no_proxy)),
                connect_timeout: None,
                tcp_nodelay: true,
                tcp_keepalive: None,
                local_addr: None,
                direct_address_filter: None,
            },
            udp_inner: None,
        }
    }

    pub fn direct() -> Self {
        Self::new(None)
    }

    pub fn from_proxy(proxy: Proxy) -> Self {
        Self::new(Some(proxy))
    }

    pub fn proxy(&self) -> Option<Proxy> {
        self.inner.proxy.as_deref().cloned()
    }

    pub fn udp_proxy(&self) -> Option<Proxy> {
        self.udp_inner().proxy.as_deref().cloned()
    }

    pub fn has_proxy(&self) -> bool {
        self.inner.proxy.is_some() || self.udp_inner().proxy.is_some()
    }

    pub fn supports_udp(&self) -> bool {
        self.udp_inner()
            .proxy
            .as_deref()
            .is_none_or(|proxy| !matches!(proxy.scheme(), ProxyScheme::Http))
    }

    pub fn no_proxy(&self) -> Option<NoProxy> {
        self.inner.no_proxy.as_deref().cloned()
    }

    pub fn udp_no_proxy(&self) -> Option<NoProxy> {
        self.udp_inner().no_proxy.as_deref().cloned()
    }

    pub fn with_no_proxy(mut self, no_proxy: NoProxy) -> Self {
        let no_proxy = Arc::new(no_proxy);
        self.inner.no_proxy = Some(no_proxy.clone());
        if let Some(udp_inner) = self.udp_inner.as_mut() {
            udp_inner.no_proxy = Some(no_proxy);
        }
        self
    }

    pub fn with_udp_proxy(mut self, udp: Option<ProxyConnector>) -> Self {
        self.udp_inner = udp.map(|connector| connector.udp_inner.unwrap_or(connector.inner));
        self
    }

    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.inner.connect_timeout = Some(timeout);
        if let Some(udp_inner) = self.udp_inner.as_mut() {
            udp_inner.connect_timeout = Some(timeout);
        }
        self
    }

    #[cfg(test)]
    pub(crate) fn resolver<R>(mut self, resolver: R) -> Self
    where
        R: crate::resolver::Resolve + 'static,
    {
        let resolver = Arc::new(resolver);
        self.inner.resolver = resolver.clone();
        if let Some(udp_inner) = self.udp_inner.as_mut() {
            udp_inner.resolver = resolver;
        }
        self
    }

    #[cfg(test)]
    pub(crate) fn resolver_arc(mut self, resolver: SharedResolver) -> Self {
        self.inner.resolver = resolver.clone();
        if let Some(udp_inner) = self.udp_inner.as_mut() {
            udp_inner.resolver = resolver;
        }
        self
    }

    fn udp_inner(&self) -> &Connector {
        self.udp_inner.as_ref().unwrap_or(&self.inner)
    }

    pub async fn connect_tcp(&self, host: &str, port: u16) -> HttpResult<BoxedIo> {
        let operation = self.connect_tcp_inner(host, port);
        match self.inner.connect_timeout {
            Some(timeout) => tokio::time::timeout(timeout, operation)
                .await
                .map_err(|_| Error::ProxyTimeout(format!("TCP connection to {host}:{port}")))?,
            None => operation.await,
        }
    }

    async fn connect_tcp_inner(&self, host: &str, port: u16) -> HttpResult<BoxedIo> {
        let host = normalize_target_host(host);
        let bypass = self
            .inner
            .no_proxy
            .as_deref()
            .is_some_and(|matcher| matcher.matches_host_port(host, Some(port)));

        let Some(proxy) = self.inner.proxy.as_deref() else {
            return Ok(BoxedIo::new(self.inner.direct(host, port).await?));
        };
        if bypass {
            return Ok(BoxedIo::new(self.inner.direct(host, port).await?));
        }

        self.inner.via_proxy(proxy, host, port, true).await
    }

    pub async fn bind_udp(&self) -> HttpResult<ProxyDatagram> {
        let connector = self.udp_inner().clone();
        let timeout = connector.connect_timeout;
        let operation = Self::bind_udp_inner(connector);
        match timeout {
            Some(timeout) => tokio::time::timeout(timeout, operation)
                .await
                .map_err(|_| Error::ProxyTimeout("UDP association".into()))?,
            None => operation.await,
        }
    }

    pub async fn bind_udp_with_bypass(&self) -> HttpResult<ProxyDatagram> {
        match self.bind_udp().await {
            Ok(datagram) => Ok(datagram),
            Err(error)
                if self.udp_inner().proxy.is_some()
                    && self
                        .udp_inner()
                        .no_proxy
                        .as_deref()
                        .is_some_and(|no_proxy| !no_proxy.is_empty()) =>
            {
                let no_proxy = self
                    .udp_inner()
                    .no_proxy
                    .as_deref()
                    .cloned()
                    .unwrap_or_default();
                ProxyDatagram::blocked(self.udp_inner().clone(), no_proxy, error).await
            }
            Err(error) => Err(error),
        }
    }

    async fn bind_udp_inner(connector: Connector) -> HttpResult<ProxyDatagram> {
        match connector.proxy.as_deref() {
            None => ProxyDatagram::direct(connector).await,
            Some(proxy) if matches!(proxy.scheme(), ProxyScheme::Http) => {
                Err(Error::Socks5Required)
            }
            Some(proxy) => {
                ProxyDatagram::socks5(
                    connector.clone(),
                    proxy.clone(),
                    connector.no_proxy.as_deref().cloned().unwrap_or_default(),
                )
                .await
            }
        }
    }
}

impl Default for ProxyConnector {
    fn default() -> Self {
        Self::direct()
    }
}

fn empty_tls_config() -> ClientConfig {
    ClientConfig::builder()
        .with_root_certificates(rustls::RootCertStore::empty())
        .with_no_client_auth()
}

fn normalize_target_host(host: &str) -> &str {
    host.trim().trim_start_matches('[').trim_end_matches(']')
}

pub struct ProxyDatagram {
    primary_is_ipv6: bool,
    socket: Arc<UdpSocket>,
    secondary_socket: Option<Arc<UdpSocket>>,
    route: DatagramRoute,
    direct_targets: Arc<std::sync::Mutex<HashSet<SocketAddr>>>,
    recv_scratch: std::sync::Mutex<Vec<u8>>,
}

const SOCKS5_UDP_MAX_ADDRESS_OVERHEAD: usize = 3 + 1 + 1 + 255 + 2;
const SOCKS5_UDP_STACK_PAYLOAD_LIMIT: usize = 2048;
const SOCKS5_UDP_BUFFER_BYTES: usize = 4 * 1024 * 1024;

struct RecvScratchGuard<'a> {
    pool: &'a std::sync::Mutex<Vec<u8>>,
    buf: Vec<u8>,
}

impl<'a> RecvScratchGuard<'a> {
    fn acquire(pool: &'a std::sync::Mutex<Vec<u8>>, needed: usize) -> Self {
        let mut buf = pool
            .lock()
            .map(|mut slot| std::mem::take(&mut *slot))
            .unwrap_or_default();
        if buf.len() < needed {
            buf.resize(needed, 0);
        }
        Self { pool, buf }
    }
}

impl Drop for RecvScratchGuard<'_> {
    fn drop(&mut self) {
        if let Ok(mut slot) = self.pool.lock() {
            if self.buf.capacity() > slot.capacity() {
                *slot = std::mem::take(&mut self.buf);
            }
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProxyDatagramSource {
    Ip(SocketAddr),
    Host(String, u16),
}

pub fn datagram_source_matches(source: &ProxyDatagramSource, target: SocketAddr) -> bool {
    match source {
        ProxyDatagramSource::Ip(source) => *source == target,
        ProxyDatagramSource::Host(host, port) => {
            if *port != target.port() {
                return false;
            }
            host.parse::<IpAddr>()
                .is_ok_and(|ip| SocketAddr::new(ip, *port) == target)
        }
    }
}

fn direct_datagram_source_allowed(no_proxy: &NoProxy, source: SocketAddr) -> bool {
    no_proxy.matches_ip(source.ip(), Some(source.port()))
}

pub(crate) fn clone_route_error(error: &Error) -> Error {
    match error {
        Error::Url(message) => Error::Url(message.clone()),
        Error::Builder(message) => Error::Builder(message.clone()),
        Error::Connect(message) => Error::Connect(message.clone()),
        Error::Socks5Required => Error::Socks5Required,
        Error::ProxyAuthentication(message) => Error::ProxyAuthentication(message.clone()),
        Error::ProxyProtocol(message) => Error::ProxyProtocol(message.clone()),
        Error::ProxyTimeout(message) => Error::ProxyTimeout(message.clone()),
        Error::Request(message) => Error::Request(message.clone()),
        Error::Redirect(message) => Error::Redirect(message.clone()),
        Error::Body(message) => Error::Body(message.clone()),
        Error::Decode(message) => Error::Decode(message.clone()),
        Error::Encode(message) => Error::Encode(message.clone()),
        Error::NoRecords => Error::NoRecords,
        Error::Timeout => Error::Timeout,
        Error::Status(status) => Error::Status(*status),
        Error::Io(error) => match error.raw_os_error() {
            Some(code) => Error::Io(std::io::Error::from_raw_os_error(code)),
            None => Error::Io(std::io::Error::new(error.kind(), error.to_string())),
        },
        Error::Tls(message) => Error::Tls(message.clone()),
    }
}

enum DatagramRoute {
    Direct {
        connector: Connector,
    },
    Socks5 {
        connector: Connector,
        relay: SocketAddr,
        no_proxy: NoProxy,
        resolve_locally: bool,
        control: ControlGuard,
    },
    Blocked {
        connector: Connector,
        no_proxy: NoProxy,
        error: Arc<Error>,
    },
}

struct ControlGuard {
    closed: CancellationToken,
    task: tokio::task::AbortHandle,
}

impl ControlGuard {
    fn spawn(mut control: BoxedIo) -> Self {
        let closed = CancellationToken::new();
        let token = closed.clone();
        let task = tokio::spawn(async move {
            let mut buf = [0u8; 64];
            while matches!(control.read(&mut buf).await, Ok(n) if n > 0) {}
            token.cancel();
        });
        Self {
            closed,
            task: task.abort_handle(),
        }
    }
}

impl Drop for ControlGuard {
    fn drop(&mut self) {
        self.task.abort();
    }
}

const ASSOCIATION_CLOSED: &str = "SOCKS5 UDP association closed";

fn association_closed() -> Error {
    Error::ProxyProtocol(ASSOCIATION_CLOSED.into())
}

impl Error {
    pub fn is_udp_association_closed(&self) -> bool {
        matches!(self, Error::ProxyProtocol(message) if message == ASSOCIATION_CLOSED)
    }
}

const REBIND_INITIAL_DELAY: Duration = Duration::from_millis(500);
const REBIND_MAX_DELAY: Duration = Duration::from_secs(30);

pub struct ProxyAssociation {
    connector: ProxyConnector,
    with_bypass: bool,
    current: std::sync::RwLock<Arc<ProxyDatagram>>,
}

impl ProxyAssociation {
    pub fn new(connector: ProxyConnector, with_bypass: bool, datagram: ProxyDatagram) -> Self {
        Self {
            connector,
            with_bypass,
            current: std::sync::RwLock::new(Arc::new(datagram)),
        }
    }

    pub fn current(&self) -> Arc<ProxyDatagram> {
        self.current
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn local_addr(&self) -> HttpResult<SocketAddr> {
        self.current().local_addr()
    }

    pub async fn send_to(&self, payload: &[u8], target: SocketAddr) -> HttpResult<usize> {
        self.current().send_to(payload, target).await
    }

    pub async fn send_to_host(&self, payload: &[u8], host: &str, port: u16) -> HttpResult<usize> {
        self.current().send_to_host(payload, host, port).await
    }

    pub async fn recv_from_target(
        &self,
        buffer: &mut [u8],
    ) -> HttpResult<(usize, ProxyDatagramSource)> {
        loop {
            let datagram = self.current();
            match datagram.recv_from_target(buffer).await {
                Err(error) if error.is_udp_association_closed() => {
                    tracing::warn!("SOCKS5 UDP association closed; rebinding");
                    self.rebind(&datagram).await;
                }
                other => return other,
            }
        }
    }

    async fn rebind(&self, stale: &Arc<ProxyDatagram>) {
        let mut delay = REBIND_INITIAL_DELAY;
        loop {
            tokio::time::sleep(delay).await;
            if !Arc::ptr_eq(&self.current(), stale) {
                return;
            }
            let bound = if self.with_bypass {
                self.connector.bind_udp_with_bypass().await
            } else {
                self.connector.bind_udp().await
            };
            match bound {
                Ok(datagram) => {
                    let mut current = self
                        .current
                        .write()
                        .unwrap_or_else(|poisoned| poisoned.into_inner());
                    if Arc::ptr_eq(&current, stale) {
                        *current = Arc::new(datagram);
                    }
                    return;
                }
                Err(error) => {
                    tracing::debug!("SOCKS5 UDP rebind failed: {error}");
                    delay = (delay * 2).min(REBIND_MAX_DELAY);
                }
            }
        }
    }
}

fn is_transient_udp_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionReset
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::ConnectionAborted
            | io::ErrorKind::Interrupted
    ) || error.raw_os_error() == Some(10040)
}

impl ProxyDatagram {
    async fn direct(connector: Connector) -> HttpResult<Self> {
        let (socket, secondary_socket) = bind_udp_socket_pair(false).await?;
        Ok(Self {
            primary_is_ipv6: false,
            socket,
            secondary_socket,
            route: DatagramRoute::Direct { connector },
            direct_targets: Arc::new(std::sync::Mutex::new(HashSet::new())),
            recv_scratch: std::sync::Mutex::new(Vec::new()),
        })
    }

    async fn blocked(connector: Connector, no_proxy: NoProxy, error: Error) -> HttpResult<Self> {
        let (socket, secondary_socket) = bind_udp_socket_pair(false).await?;
        Ok(Self {
            primary_is_ipv6: false,
            socket,
            secondary_socket,
            route: DatagramRoute::Blocked {
                connector,
                no_proxy,
                error: Arc::new(error),
            },
            direct_targets: Arc::new(std::sync::Mutex::new(HashSet::new())),
            recv_scratch: std::sync::Mutex::new(Vec::new()),
        })
    }

    async fn socks5(connector: Connector, proxy: Proxy, no_proxy: NoProxy) -> HttpResult<Self> {
        let (control, relay, resolve_locally) = socks5_udp_associate(&connector, &proxy).await?;
        let (socket, secondary_socket) = bind_udp_socket_pair(relay.is_ipv6()).await?;
        for udp in std::iter::once(&socket).chain(&secondary_socket) {
            let sock = socket2::SockRef::from(&**udp);
            if let Err(e) = sock.set_recv_buffer_size(SOCKS5_UDP_BUFFER_BYTES) {
                tracing::debug!("SOCKS5 UDP: set SO_RCVBUF failed: {e}");
            }
            if let Err(e) = sock.set_send_buffer_size(SOCKS5_UDP_BUFFER_BYTES) {
                tracing::debug!("SOCKS5 UDP: set SO_SNDBUF failed: {e}");
            }
        }
        Ok(Self {
            primary_is_ipv6: relay.is_ipv6(),
            socket,
            secondary_socket,
            route: DatagramRoute::Socks5 {
                connector,
                relay,
                no_proxy,
                resolve_locally,
                control: ControlGuard::spawn(control),
            },
            direct_targets: Arc::new(std::sync::Mutex::new(HashSet::new())),
            recv_scratch: std::sync::Mutex::new(Vec::new()),
        })
    }

    fn socket_for_target(&self, target: SocketAddr) -> &UdpSocket {
        if target.is_ipv6() == self.primary_is_ipv6 {
            &self.socket
        } else {
            self.secondary_socket.as_deref().unwrap_or(&self.socket)
        }
    }

    async fn recv_into(&self, buf: &mut [u8]) -> std::io::Result<(usize, SocketAddr)> {
        let Some(secondary_socket) = &self.secondary_socket else {
            return self.socket.recv_from(buf).await;
        };

        loop {
            tokio::select! {
                ready = self.socket.readable() => {
                    ready?;
                    match self.socket.try_recv_from(buf) {
                        Ok(res) => return Ok(res),
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                        Err(error) => return Err(error),
                    }
                }
                ready = secondary_socket.readable() => {
                    ready?;
                    match secondary_socket.try_recv_from(buf) {
                        Ok(res) => return Ok(res),
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => continue,
                        Err(error) => return Err(error),
                    }
                }
            }
        }
    }

    fn remember_direct_target(&self, target: SocketAddr) {
        const MAX_DIRECT_TARGETS: usize = 4096;
        let Ok(mut targets) = self.direct_targets.lock() else {
            return;
        };
        if targets.len() >= MAX_DIRECT_TARGETS {
            targets.clear();
        }
        targets.insert(target);
    }

    fn allows_direct_source(&self, no_proxy: &NoProxy, source: SocketAddr) -> bool {
        direct_datagram_source_allowed(no_proxy, source)
            || self
                .direct_targets
                .lock()
                .is_ok_and(|targets| targets.contains(&source))
    }

    pub fn local_addr(&self) -> HttpResult<SocketAddr> {
        self.socket.local_addr().map_err(Error::Io)
    }

    async fn send_direct(&self, payload: &[u8], target: SocketAddr) -> HttpResult<usize> {
        let sent = self
            .socket_for_target(target)
            .send_to(payload, target)
            .await
            .map_err(Error::Io)?;
        self.remember_direct_target(target);
        Ok(sent)
    }

    async fn send_via_relay(
        &self,
        control: &ControlGuard,
        relay: SocketAddr,
        payload: &[u8],
        target: ProxyTargetRef<'_>,
    ) -> HttpResult<usize> {
        if control.closed.is_cancelled() {
            return Err(association_closed());
        }
        if payload.len() <= SOCKS5_UDP_STACK_PAYLOAD_LIMIT {
            let mut stack = [0u8; SOCKS5_UDP_STACK_PAYLOAD_LIMIT + SOCKS5_UDP_MAX_ADDRESS_OVERHEAD];
            let frame_len = write_socks5_udp_frame(&mut stack, payload, target)?;
            let n = self
                .socket
                .send_to(&stack[..frame_len], relay)
                .await
                .map_err(Error::Io)?;
            return if n == frame_len {
                Ok(payload.len())
            } else {
                Err(Error::ProxyProtocol("short SOCKS5 UDP write".into()))
            };
        }
        let frame = socks5_udp_frame(payload, target)?;
        let n = self
            .socket
            .send_to(&frame, relay)
            .await
            .map_err(Error::Io)?;
        if n == frame.len() {
            Ok(payload.len())
        } else {
            Err(Error::ProxyProtocol("short SOCKS5 UDP write".into()))
        }
    }

    pub async fn send_to(&self, payload: &[u8], target: SocketAddr) -> HttpResult<usize> {
        match &self.route {
            DatagramRoute::Direct { .. } => self
                .socket_for_target(target)
                .send_to(payload, target)
                .await
                .map_err(Error::Io),
            DatagramRoute::Socks5 {
                relay,
                no_proxy,
                control,
                ..
            } => {
                if no_proxy.matches_ip(target.ip(), Some(target.port())) {
                    return self.send_direct(payload, target).await;
                }
                self.send_via_relay(control, *relay, payload, ProxyTargetRef::Ip(target))
                    .await
            }
            DatagramRoute::Blocked {
                connector: _,
                no_proxy,
                error,
            } => {
                if no_proxy.matches_ip(target.ip(), Some(target.port())) {
                    self.send_direct(payload, target).await
                } else {
                    Err(clone_route_error(error))
                }
            }
        }
    }

    pub async fn send_to_host(&self, payload: &[u8], host: &str, port: u16) -> HttpResult<usize> {
        let host = normalize_target_host(host);
        match &self.route {
            DatagramRoute::Direct { connector } => {
                let target = resolve_first(connector, host, port).await?;
                self.socket_for_target(target)
                    .send_to(payload, target)
                    .await
                    .map_err(Error::Io)
            }
            DatagramRoute::Socks5 {
                connector,
                relay,
                no_proxy,
                resolve_locally,
                control,
            } => {
                if no_proxy.matches_host_port(host, Some(port)) {
                    let target = resolve_first(connector, host, port).await?;
                    return self.send_direct(payload, target).await;
                }
                let target = if let Ok(ip) = host.parse::<IpAddr>() {
                    ProxyTargetRef::Ip(SocketAddr::new(ip, port))
                } else if *resolve_locally {
                    ProxyTargetRef::Ip(resolve_first(connector, host, port).await?)
                } else {
                    ProxyTargetRef::Host(host, port)
                };
                self.send_via_relay(control, *relay, payload, target).await
            }
            DatagramRoute::Blocked {
                connector,
                no_proxy,
                error,
            } => {
                if !no_proxy.matches_host_port(host, Some(port)) {
                    return Err(clone_route_error(error));
                }
                let target = resolve_first(connector, host, port).await?;
                self.send_direct(payload, target).await
            }
        }
    }

    #[cfg(test)]
    pub(crate) async fn recv_from(&self, buffer: &mut [u8]) -> HttpResult<(usize, SocketAddr)> {
        let (n, source) = self.recv_from_target(buffer).await?;
        let source = match source {
            ProxyDatagramSource::Ip(addr) => addr,
            ProxyDatagramSource::Host(_, port) => {
                SocketAddr::new(IpAddr::V4(std::net::Ipv4Addr::UNSPECIFIED), port)
            }
        };
        Ok((n, source))
    }

    pub async fn recv_from_target(
        &self,
        buffer: &mut [u8],
    ) -> HttpResult<(usize, ProxyDatagramSource)> {
        match &self.route {
            DatagramRoute::Direct { .. } => loop {
                match self.recv_into(buffer).await {
                    Ok((n, from)) => return Ok((n, ProxyDatagramSource::Ip(from))),
                    Err(error) if is_transient_udp_error(&error) => continue,
                    Err(error) => return Err(Error::Io(error)),
                }
            },
            DatagramRoute::Blocked { no_proxy, .. } => loop {
                let (n, from) = match self.recv_into(buffer).await {
                    Ok(received) => received,
                    Err(error) if is_transient_udp_error(&error) => continue,
                    Err(error) => return Err(Error::Io(error)),
                };
                if !self.allows_direct_source(no_proxy, from) {
                    continue;
                }
                return Ok((n, ProxyDatagramSource::Ip(from)));
            },
            DatagramRoute::Socks5 {
                relay,
                no_proxy,
                control,
                ..
            } => {
                let needed = buffer.len().saturating_add(SOCKS5_UDP_MAX_ADDRESS_OVERHEAD);
                let mut scratch = RecvScratchGuard::acquire(&self.recv_scratch, needed);
                let packet = &mut scratch.buf[..needed];
                loop {
                    let received = tokio::select! {
                        result = self.recv_into(packet) => result,
                        _ = control.closed.cancelled() => return Err(association_closed()),
                    };
                    let (n, from) = match received {
                        Ok(received) => received,
                        Err(error) if is_transient_udp_error(&error) => continue,
                        Err(error) => return Err(Error::Io(error)),
                    };
                    let received = &packet[..n];
                    if from != *relay {
                        if !self.allows_direct_source(no_proxy, from) {
                            continue;
                        }
                        let copy_len = n.min(buffer.len());
                        buffer[..copy_len].copy_from_slice(&received[..copy_len]);
                        return Ok((copy_len, ProxyDatagramSource::Ip(from)));
                    }
                    let (offset, target) = match parse_socks5_udp_packet(received) {
                        Ok(parsed) => parsed,
                        Err(error) => {
                            tracing::trace!("dropping SOCKS5 UDP datagram: {error}");
                            continue;
                        }
                    };
                    let payload = &received[offset..];
                    if payload.len() > buffer.len() {
                        tracing::trace!("dropping oversized SOCKS5 UDP payload");
                        continue;
                    }
                    buffer[..payload.len()].copy_from_slice(payload);
                    return Ok((payload.len(), target));
                }
            }
        }
    }
}

async fn bind_udp_socket_pair(
    primary_ipv6: bool,
) -> HttpResult<(Arc<UdpSocket>, Option<Arc<UdpSocket>>)> {
    let primary_addr = if primary_ipv6 { "[::]:0" } else { "0.0.0.0:0" };
    let secondary_addr = if primary_ipv6 { "0.0.0.0:0" } else { "[::]:0" };
    let primary = Arc::new(UdpSocket::bind(primary_addr).await.map_err(Error::Io)?);
    let secondary = match UdpSocket::bind(secondary_addr).await {
        Ok(socket) => Some(Arc::new(socket)),
        Err(error) => {
            tracing::debug!(
                address = secondary_addr,
                "opposite-family UDP socket unavailable: {error}"
            );
            None
        }
    };
    Ok((primary, secondary))
}

impl std::fmt::Debug for ProxyDatagram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ProxyDatagram")
            .field("local_addr", &self.local_addr().ok())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Debug)]
enum ProxyTarget {
    Ip(SocketAddr),
    Host(String, u16),
}

#[derive(Clone, Copy, Debug)]
enum ProxyTargetRef<'a> {
    Ip(SocketAddr),
    Host(&'a str, u16),
}

async fn socks5_udp_associate(
    connector: &Connector,
    proxy: &Proxy,
) -> HttpResult<(BoxedIo, SocketAddr, bool)> {
    let phost = normalize_target_host(
        proxy
            .url()
            .host_str()
            .ok_or_else(|| Error::Url("proxy missing host".into()))?,
    );
    let pport = proxy.url().port().unwrap_or(1080);
    let stream = connector.direct(phost, pport).await?;
    let control_connector = Connector {
        tcp_keepalive: connector.tcp_keepalive.or(Some(DEFAULT_KEEPALIVE)),
        ..connector.clone()
    };
    control_connector.tune(&stream)?;
    let peer = stream
        .peer_addr()
        .map_err(|error| Error::Connect(format!("proxy peer address: {error}")))?;
    let resolve_locally = matches!(
        proxy.scheme(),
        ProxyScheme::Socks5 {
            resolve_locally: true
        }
    );
    let future = socks5_udp_associate_inner(
        stream,
        proxy,
        peer,
        &connector.resolver,
        connector.connect_timeout,
    );
    let (stream, relay) = match connector.connect_timeout {
        Some(timeout) => tokio::time::timeout(timeout, future)
            .await
            .map_err(|_| Error::ProxyTimeout("SOCKS5 UDP associate".into()))??,
        None => future.await?,
    };
    Ok((stream, relay, resolve_locally))
}

async fn socks5_udp_associate_inner(
    mut stream: TcpStream,
    proxy: &Proxy,
    proxy_peer: SocketAddr,
    resolver: &SharedResolver,
    resolve_timeout: Option<Duration>,
) -> HttpResult<(BoxedIo, SocketAddr)> {
    socks5_negotiate(&mut stream, proxy).await?;

    stream
        .write_all(&[5, 3, 0, 1, 0, 0, 0, 0, 0, 0])
        .await
        .map_err(|error| Error::ProxyProtocol(format!("UDP ASSOCIATE write: {error}")))?;

    let mut header = [0u8; 4];
    stream
        .read_exact(&mut header)
        .await
        .map_err(|error| Error::ProxyProtocol(format!("UDP ASSOCIATE response: {error}")))?;
    if header[0] != 5 {
        return Err(Error::ProxyProtocol("invalid SOCKS5 version".into()));
    }
    if header[1] != 0 {
        return Err(Error::ProxyProtocol(format!(
            "UDP ASSOCIATE rejected (reply {})",
            header[1]
        )));
    }
    if header[2] != 0 {
        return Err(Error::ProxyProtocol("invalid SOCKS5 reserved byte".into()));
    }
    let mut relay = read_socks_address(&mut stream, header[3], resolver, resolve_timeout).await?;
    if relay.ip().is_unspecified() {
        relay.set_ip(proxy_peer.ip());
    }
    Ok((BoxedIo::new(stream), relay))
}

async fn socks5_negotiate(stream: &mut TcpStream, proxy: &Proxy) -> HttpResult<()> {
    let user = percent_decode_str(proxy.url().username());
    let pass = percent_decode_str(proxy.url().password().unwrap_or_default());
    socks5_negotiate_auth(
        stream,
        (!user.is_empty()).then_some((user.as_str(), pass.as_str())),
    )
    .await
}

async fn socks5_negotiate_auth(
    stream: &mut TcpStream,
    auth: Option<(&str, &str)>,
) -> HttpResult<()> {
    let has_credentials = auth.is_some();
    let methods: &[u8] = if has_credentials { &[0, 2] } else { &[0] };
    let method_count = u8::try_from(methods.len())
        .map_err(|_| Error::ProxyProtocol("too many SOCKS5 auth methods".into()))?;
    stream
        .write_all(&[5, method_count])
        .await
        .map_err(|error| Error::ProxyProtocol(format!("SOCKS5 greeting: {error}")))?;
    stream
        .write_all(methods)
        .await
        .map_err(|error| Error::ProxyProtocol(format!("SOCKS5 greeting: {error}")))?;

    let mut selected = [0u8; 2];
    stream
        .read_exact(&mut selected)
        .await
        .map_err(|error| Error::ProxyProtocol(format!("SOCKS5 greeting response: {error}")))?;
    if selected[0] != 5 {
        return Err(Error::ProxyProtocol("invalid SOCKS5 version".into()));
    }
    match selected[1] {
        0 => Ok(()),
        2 if has_credentials => {
            let (user, pass) = auth.expect("checked has_credentials");
            let username = user.as_bytes();
            let password = pass.as_bytes();
            let username_len = u8::try_from(username.len())
                .map_err(|_| Error::ProxyAuthentication("username exceeds 255 bytes".into()))?;
            let password_len = u8::try_from(password.len())
                .map_err(|_| Error::ProxyAuthentication("password exceeds 255 bytes".into()))?;
            let mut request = Vec::with_capacity(3 + username.len() + password.len());
            request.extend_from_slice(&[1, username_len]);
            request.extend_from_slice(username);
            request.push(password_len);
            request.extend_from_slice(password);
            stream
                .write_all(&request)
                .await
                .map_err(|error| Error::ProxyAuthentication(error.to_string()))?;
            let mut response = [0u8; 2];
            stream
                .read_exact(&mut response)
                .await
                .map_err(|error| Error::ProxyAuthentication(error.to_string()))?;
            if response[1] == 0 {
                Ok(())
            } else {
                Err(Error::ProxyAuthentication(format!(
                    "proxy rejected credentials (status {})",
                    response[1]
                )))
            }
        }
        2 => Err(Error::ProxyAuthentication(
            "proxy requires username/password authentication".into(),
        )),
        0xff => Err(Error::ProxyAuthentication(
            "proxy offered no supported authentication method".into(),
        )),
        method => Err(Error::ProxyProtocol(format!(
            "unsupported SOCKS5 authentication method {method}"
        ))),
    }
}

fn write_socks5_udp_frame(
    out: &mut [u8],
    payload: &[u8],
    target: ProxyTargetRef<'_>,
) -> HttpResult<usize> {
    out[0] = 0;
    out[1] = 0;
    out[2] = 0;
    let mut pos = 3;
    match target {
        ProxyTargetRef::Ip(SocketAddr::V4(addr)) => {
            out[pos] = 1;
            pos += 1;
            out[pos..pos + 4].copy_from_slice(&addr.ip().octets());
            pos += 4;
            out[pos..pos + 2].copy_from_slice(&addr.port().to_be_bytes());
            pos += 2;
        }
        ProxyTargetRef::Ip(SocketAddr::V6(addr)) => {
            out[pos] = 4;
            pos += 1;
            out[pos..pos + 16].copy_from_slice(&addr.ip().octets());
            pos += 16;
            out[pos..pos + 2].copy_from_slice(&addr.port().to_be_bytes());
            pos += 2;
        }
        ProxyTargetRef::Host(host, port) => {
            let host = normalize_target_host(host);
            let bytes = host.as_bytes();
            let len = u8::try_from(bytes.len())
                .map_err(|_| Error::ProxyProtocol("SOCKS5 hostname exceeds 255 bytes".into()))?;
            if bytes.is_empty() {
                return Err(Error::ProxyProtocol(
                    "empty SOCKS5 destination hostname".into(),
                ));
            }
            out[pos] = 3;
            pos += 1;
            out[pos] = len;
            pos += 1;
            out[pos..pos + bytes.len()].copy_from_slice(bytes);
            pos += bytes.len();
            out[pos..pos + 2].copy_from_slice(&port.to_be_bytes());
            pos += 2;
        }
    }
    out[pos..pos + payload.len()].copy_from_slice(payload);
    Ok(pos + payload.len())
}

fn socks5_udp_frame(payload: &[u8], target: ProxyTargetRef<'_>) -> HttpResult<Vec<u8>> {
    let mut frame = Vec::with_capacity(payload.len() + 32);
    frame.extend_from_slice(&[0, 0, 0]);
    append_socks_address(&mut frame, target)?;
    frame.extend_from_slice(payload);
    Ok(frame)
}

fn parse_socks5_udp_packet(packet: &[u8]) -> HttpResult<(usize, ProxyDatagramSource)> {
    if packet.len() < 4 || packet[0] != 0 || packet[1] != 0 || packet[2] != 0 {
        return Err(Error::ProxyProtocol("invalid SOCKS5 UDP header".into()));
    }
    let mut cursor = 3;
    let (target, next) = parse_socks_address(packet, cursor)?;
    cursor = next;
    if cursor > packet.len() {
        return Err(Error::ProxyProtocol("truncated SOCKS5 UDP payload".into()));
    }
    let source = match target {
        ProxyTarget::Ip(addr) => ProxyDatagramSource::Ip(addr),
        ProxyTarget::Host(host, port) => ProxyDatagramSource::Host(host, port),
    };
    Ok((cursor, source))
}

fn parse_socks_address(packet: &[u8], mut cursor: usize) -> HttpResult<(ProxyTarget, usize)> {
    let atyp = *packet
        .get(cursor)
        .ok_or_else(|| Error::ProxyProtocol("missing SOCKS5 address type".into()))?;
    cursor += 1;
    let target = match atyp {
        1 => {
            let bytes = packet
                .get(cursor..cursor + 4)
                .ok_or_else(|| Error::ProxyProtocol("truncated SOCKS5 IPv4 address".into()))?;
            cursor += 4;
            let ip = std::net::Ipv4Addr::new(bytes[0], bytes[1], bytes[2], bytes[3]);
            let port = read_be_port(packet, &mut cursor)?;
            ProxyTarget::Ip(SocketAddr::new(IpAddr::V4(ip), port))
        }
        3 => {
            let len =
                usize::from(*packet.get(cursor).ok_or_else(|| {
                    Error::ProxyProtocol("missing SOCKS5 hostname length".into())
                })?);
            cursor += 1;
            let bytes = packet
                .get(cursor..cursor + len)
                .ok_or_else(|| Error::ProxyProtocol("truncated SOCKS5 hostname".into()))?;
            cursor += len;
            let host = std::str::from_utf8(bytes)
                .map_err(|error| Error::ProxyProtocol(format!("invalid SOCKS5 hostname: {error}")))?
                .to_string();
            let port = read_be_port(packet, &mut cursor)?;
            ProxyTarget::Host(host, port)
        }
        4 => {
            let bytes = packet
                .get(cursor..cursor + 16)
                .ok_or_else(|| Error::ProxyProtocol("truncated SOCKS5 IPv6 address".into()))?;
            cursor += 16;
            let mut octets = [0u8; 16];
            octets.copy_from_slice(bytes);
            let ip = std::net::Ipv6Addr::from(octets);
            let port = read_be_port(packet, &mut cursor)?;
            ProxyTarget::Ip(SocketAddr::new(IpAddr::V6(ip), port))
        }
        atyp => {
            return Err(Error::ProxyProtocol(format!(
                "unsupported SOCKS5 UDP address type {atyp}"
            )))
        }
    };
    Ok((target, cursor))
}

fn read_be_port(packet: &[u8], cursor: &mut usize) -> HttpResult<u16> {
    let bytes = packet
        .get(*cursor..*cursor + 2)
        .ok_or_else(|| Error::ProxyProtocol("truncated SOCKS5 port".into()))?;
    *cursor += 2;
    Ok(u16::from_be_bytes([bytes[0], bytes[1]]))
}

async fn read_socks_target<R: AsyncRead + Unpin>(
    reader: &mut R,
    atyp: u8,
) -> HttpResult<ProxyTarget> {
    match atyp {
        1 => {
            let mut bytes = [0u8; 4];
            reader
                .read_exact(&mut bytes)
                .await
                .map_err(|error| Error::ProxyProtocol(error.to_string()))?;
            let mut port = [0u8; 2];
            reader
                .read_exact(&mut port)
                .await
                .map_err(|error| Error::ProxyProtocol(error.to_string()))?;
            Ok(ProxyTarget::Ip(SocketAddr::new(
                IpAddr::V4(std::net::Ipv4Addr::from(bytes)),
                u16::from_be_bytes(port),
            )))
        }
        3 => {
            let mut len = [0u8; 1];
            reader
                .read_exact(&mut len)
                .await
                .map_err(|error| Error::ProxyProtocol(error.to_string()))?;
            let mut bytes = vec![0u8; usize::from(len[0])];
            reader
                .read_exact(&mut bytes)
                .await
                .map_err(|error| Error::ProxyProtocol(error.to_string()))?;
            let host = String::from_utf8(bytes).map_err(|error| {
                Error::ProxyProtocol(format!("invalid relay hostname: {error}"))
            })?;
            let mut port = [0u8; 2];
            reader
                .read_exact(&mut port)
                .await
                .map_err(|error| Error::ProxyProtocol(error.to_string()))?;
            let port = u16::from_be_bytes(port);
            Ok(ProxyTarget::Host(host, port))
        }
        4 => {
            let mut bytes = [0u8; 16];
            reader
                .read_exact(&mut bytes)
                .await
                .map_err(|error| Error::ProxyProtocol(error.to_string()))?;
            let mut port = [0u8; 2];
            reader
                .read_exact(&mut port)
                .await
                .map_err(|error| Error::ProxyProtocol(error.to_string()))?;
            Ok(ProxyTarget::Ip(SocketAddr::new(
                IpAddr::V6(std::net::Ipv6Addr::from(bytes)),
                u16::from_be_bytes(port),
            )))
        }
        other => Err(Error::ProxyProtocol(format!(
            "unsupported SOCKS5 relay address type {other}"
        ))),
    }
}

async fn read_socks_address<R: AsyncRead + Unpin>(
    reader: &mut R,
    atyp: u8,
    resolver: &SharedResolver,
    resolve_timeout: Option<Duration>,
) -> HttpResult<SocketAddr> {
    match read_socks_target(reader, atyp).await? {
        ProxyTarget::Ip(addr) => Ok(addr),
        ProxyTarget::Host(host, port) => {
            let resolving = resolver.resolve(&host);
            let mut addrs = match resolve_timeout {
                Some(timeout) => tokio::time::timeout(timeout, resolving)
                    .await
                    .map_err(|_| Error::ProxyTimeout(format!("DNS resolution for {host}")))??,
                None => resolving.await?,
            };
            addrs
                .next()
                .map(|addr| SocketAddr::new(addr.ip(), port))
                .ok_or_else(|| Error::Connect(format!("no addresses for relay {host}")))
        }
    }
}

async fn resolve_first(connector: &Connector, host: &str, port: u16) -> HttpResult<SocketAddr> {
    connector
        .resolve_addrs(host)
        .await?
        .into_iter()
        .next()
        .map(|addr| SocketAddr::new(addr.ip(), port))
        .ok_or_else(|| Error::Connect(format!("no addresses for {host}")))
}

pub(crate) enum MaybeTls {
    Plain(BoxedIo),
    Tls(Box<TlsStream<BoxedIo>>),
}

pub struct BoxedIo {
    inner: Box<dyn AsyncReadWrite + Send + Unpin>,
}

trait AsyncReadWrite: AsyncRead + AsyncWrite {}
impl<T: AsyncRead + AsyncWrite> AsyncReadWrite for T {}

impl BoxedIo {
    pub fn new<T: AsyncRead + AsyncWrite + Send + Unpin + 'static>(t: T) -> Self {
        Self { inner: Box::new(t) }
    }
}

struct PrefixedIo<T> {
    prefix: io::Cursor<Vec<u8>>,
    inner: T,
}

impl<T> PrefixedIo<T> {
    fn new(prefix: Vec<u8>, inner: T) -> Self {
        Self {
            prefix: io::Cursor::new(prefix),
            inner,
        }
    }
}

impl<T: AsyncRead + Unpin> AsyncRead for PrefixedIo<T> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        if self.prefix.position() < self.prefix.get_ref().len() as u64 {
            let position = self.prefix.position();
            let remaining = &self.prefix.get_ref()[position as usize..];
            let n = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..n]);
            self.prefix.set_position(position + n as u64);
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl<T: AsyncWrite + Unpin> AsyncWrite for PrefixedIo<T> {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

impl AsyncRead for BoxedIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.inner).poll_read(cx, buf)
    }
}

impl AsyncWrite for BoxedIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<Result<usize, io::Error>> {
        Pin::new(&mut self.inner).poll_write(cx, buf)
    }
    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<Result<usize, io::Error>> {
        Pin::new(&mut self.inner).poll_write_vectored(cx, bufs)
    }
    fn is_write_vectored(&self) -> bool {
        self.inner.is_write_vectored()
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), io::Error>> {
        Pin::new(&mut self.inner).poll_flush(cx)
    }
    fn poll_shutdown(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Result<(), io::Error>> {
        Pin::new(&mut self.inner).poll_shutdown(cx)
    }
}

pub struct ConnIo {
    io: TokioIo<MaybeTls>,
    negotiated_h2: bool,
    proxied: bool,
}

impl Connection for ConnIo {
    fn connected(&self) -> Connected {
        let connected = Connected::new().proxy(self.proxied);
        if self.negotiated_h2 {
            connected.negotiated_h2()
        } else {
            connected
        }
    }
}

impl hyper::rt::Read for ConnIo {
    fn poll_read(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: ReadBufCursor<'_>,
    ) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_read(cx, buf)
    }
}

impl hyper::rt::Write for ConnIo {
    fn poll_write(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write(cx, buf)
    }
    fn poll_write_vectored(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.io).poll_write_vectored(cx, bufs)
    }
    fn is_write_vectored(&self) -> bool {
        hyper::rt::Write::is_write_vectored(&self.io)
    }
    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_flush(cx)
    }
    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.io).poll_shutdown(cx)
    }
}

impl AsyncRead for MaybeTls {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        match self.get_mut() {
            MaybeTls::Plain(s) => Pin::new(s).poll_read(cx, buf),
            MaybeTls::Tls(s) => Pin::new(s.as_mut()).poll_read(cx, buf),
        }
    }
}

impl AsyncWrite for MaybeTls {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            MaybeTls::Plain(s) => Pin::new(s).poll_write(cx, buf),
            MaybeTls::Tls(s) => Pin::new(s.as_mut()).poll_write(cx, buf),
        }
    }
    fn poll_write_vectored(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        bufs: &[io::IoSlice<'_>],
    ) -> Poll<io::Result<usize>> {
        match self.get_mut() {
            MaybeTls::Plain(s) => Pin::new(s).poll_write_vectored(cx, bufs),
            MaybeTls::Tls(s) => Pin::new(s.as_mut()).poll_write_vectored(cx, bufs),
        }
    }
    fn is_write_vectored(&self) -> bool {
        match self {
            MaybeTls::Plain(s) => s.is_write_vectored(),
            MaybeTls::Tls(s) => s.is_write_vectored(),
        }
    }
    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            MaybeTls::Plain(s) => Pin::new(s).poll_flush(cx),
            MaybeTls::Tls(s) => Pin::new(s.as_mut()).poll_flush(cx),
        }
    }
    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        match self.get_mut() {
            MaybeTls::Plain(s) => Pin::new(s).poll_shutdown(cx),
            MaybeTls::Tls(s) => Pin::new(s.as_mut()).poll_shutdown(cx),
        }
    }
}

impl Service<Uri> for Connector {
    type Response = ConnIo;
    type Error = Error;
    type Future = Pin<Box<dyn Future<Output = Result<ConnIo, Error>> + Send>>;

    fn poll_ready(&mut self, _cx: &mut Context<'_>) -> Poll<Result<(), Self::Error>> {
        Poll::Ready(Ok(()))
    }

    fn call(&mut self, dst: Uri) -> Self::Future {
        let this = self.clone();
        Box::pin(async move { this.connect(dst).await })
    }
}

impl Connector {
    async fn connect(self, dst: Uri) -> Result<ConnIo, Error> {
        let scheme = dst.scheme_str().unwrap_or("http").to_string();
        let host = dst
            .host()
            .ok_or_else(|| Error::Url("missing host".into()))?;
        let host = host
            .strip_prefix('[')
            .and_then(|h| h.strip_suffix(']'))
            .unwrap_or(host)
            .to_string();
        let port = dst.port_u16().unwrap_or(match scheme.as_str() {
            "https" => 443,
            _ => 80,
        });
        let is_https = scheme == "https";
        // Loading the roots can take long, so no dialled peer should wait on it
        let tls = is_https.then(|| self.tls_connector());

        let bypass = self
            .no_proxy
            .as_deref()
            .is_some_and(|matcher| matcher.matches_host_port(&host, Some(port)));
        let proxied = !bypass
            && !is_https
            && self
                .proxy
                .as_deref()
                .is_some_and(|proxy| matches!(proxy.scheme(), ProxyScheme::Http));
        let stream = match (self.proxy.as_deref(), bypass) {
            (Some(p), false) => self.via_proxy(p, &host, port, is_https).await?,
            (None, _) | (Some(_), true) => {
                let tcp = if self.direct_address_filter.is_some() {
                    let addrs = self.resolve_addrs(&host).await?;
                    self.validate_addrs(&host, &addrs)?;
                    self.direct_to_addrs(&host, port, addrs).await?
                } else {
                    self.direct(&host, port).await?
                };
                BoxedIo::new(tcp)
            }
        };

        let (final_io, negotiated_h2) = if let Some(tls) = tls {
            let server_name = ServerName::try_from(host.clone())
                .map_err(|e| Error::Tls(format!("invalid server name: {e}")))?;
            let handshake = tls.connect(server_name, stream);
            let tls = match self.connect_timeout {
                Some(d) => tokio::time::timeout(d, handshake)
                    .await
                    .map_err(|_| Error::Tls("TLS handshake timeout".into()))?
                    .map_err(|e| Error::Tls(e.to_string()))?,
                None => handshake.await.map_err(|e| Error::Tls(e.to_string()))?,
            };
            let negotiated_h2 = tls.get_ref().1.alpn_protocol() == Some(b"h2".as_slice());
            (MaybeTls::Tls(Box::new(tls)), negotiated_h2)
        } else {
            (MaybeTls::Plain(stream), false)
        };

        Ok(ConnIo {
            io: TokioIo::new(final_io),
            negotiated_h2,
            proxied,
        })
    }

    async fn resolve_addrs(&self, host: &str) -> Result<Vec<SocketAddr>, Error> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(vec![SocketAddr::new(ip, 0)]);
        }
        let resolving = self.resolver.resolve(host);
        let addrs = match self.connect_timeout {
            Some(timeout) => tokio::time::timeout(timeout, resolving)
                .await
                .map_err(|_| Error::ProxyTimeout(format!("DNS resolution for {host}")))??,
            None => resolving.await?,
        };
        Ok(addrs.collect())
    }

    fn validate_addrs(&self, host: &str, addrs: &[SocketAddr]) -> Result<(), Error> {
        let blocked = |addr: &SocketAddr| {
            self.direct_address_filter
                .as_ref()
                .is_some_and(|allowed| !allowed(addr.ip()))
        };
        if addrs.is_empty() || addrs.iter().any(blocked) {
            return Err(Error::Connect(format!(
                "destination {host} resolved to a blocked address"
            )));
        }
        Ok(())
    }

    async fn direct(&self, host: &str, port: u16) -> Result<TcpStream, Error> {
        let addrs = self.resolve_addrs(host).await?;
        self.direct_to_addrs(host, port, addrs).await
    }

    async fn direct_to_addrs(
        &self,
        host: &str,
        port: u16,
        addrs: Vec<SocketAddr>,
    ) -> Result<TcpStream, Error> {
        let addrs = addrs
            .into_iter()
            .filter(|addr| {
                self.direct_address_filter
                    .as_ref()
                    .is_none_or(|filter| filter(addr.ip()))
            })
            .collect::<Vec<_>>();
        let ordered =
            interleave_by_family(addrs.into_iter().map(|a| SocketAddr::new(a.ip(), port)));
        if ordered.is_empty() {
            return Err(Error::Connect(format!("no addresses for {host}")));
        }
        let local_addr = self.local_addr;
        let ordered: Vec<_> = ordered
            .into_iter()
            .filter(|target| local_addr.is_none_or(|source| source.is_ipv4() == target.is_ipv4()))
            .collect();
        if ordered.is_empty() {
            return Err(Error::Connect(format!(
                "no addresses for {host} match the configured local address"
            )));
        }
        let connecting = self.happy_eyeballs(host, ordered, local_addr);
        match self.connect_timeout {
            Some(timeout) => tokio::time::timeout(timeout, connecting)
                .await
                .map_err(|_| Error::ProxyTimeout(format!("TCP connection to {host}:{port}")))?,
            None => connecting.await,
        }
    }

    async fn happy_eyeballs(
        &self,
        host: &str,
        addrs: Vec<SocketAddr>,
        local_addr: Option<SocketAddr>,
    ) -> Result<TcpStream, Error> {
        const ATTEMPT_DELAY: Duration = Duration::from_millis(300);

        let timeout = self.connect_timeout;
        let bind_lock = local_addr
            .filter(|addr| addr.port() != 0)
            .map(|_| Arc::new(Mutex::new(())));
        let mut in_flight = FuturesUnordered::new();
        let mut remaining = addrs.into_iter();
        let mut last: Option<io::Error> = None;

        if let Some(addr) = remaining.next() {
            in_flight.push(connect_one(addr, timeout, local_addr, bind_lock.clone()));
        }

        let stagger = tokio::time::sleep(ATTEMPT_DELAY);
        tokio::pin!(stagger);

        loop {
            tokio::select! {
                biased;
                finished = in_flight.next(), if !in_flight.is_empty() => {
                    match finished {
                        Some(Ok((stream, addr))) => {
                            self.tune(&stream)?;
                            tracing::debug!(
                                "connected host={host} peer={addr} family={}",
                                if addr.is_ipv6() { "v6" } else { "v4" },
                            );
                            return Ok(stream);
                        }
                        Some(Err(e)) => {
                            last = Some(e);
                            if in_flight.is_empty() {
                                if let Some(addr) = remaining.next() {
                                    in_flight.push(connect_one(addr, timeout, local_addr, bind_lock.clone()));
                                } else {
                                    break;
                                }
                            }
                        }
                        None => {
                            if let Some(addr) = remaining.next() {
                                in_flight.push(connect_one(addr, timeout, local_addr, bind_lock.clone()));
                            } else {
                                break;
                            }
                        }
                    }
                }
                _ = &mut stagger => {
                    if let Some(addr) = remaining.next() {
                        in_flight.push(connect_one(addr, timeout, local_addr, bind_lock.clone()));
                    } else if in_flight.is_empty() {
                        break;
                    }
                    stagger.as_mut().reset(tokio::time::Instant::now() + ATTEMPT_DELAY);
                }
            }
        }

        Err(Error::Connect(
            last.map(|e| e.to_string())
                .unwrap_or_else(|| format!("no addresses for {host}")),
        ))
    }

    fn tune(&self, s: &TcpStream) -> Result<(), Error> {
        if self.tcp_nodelay {
            let _ = s.set_nodelay(true);
        }
        if let Some(d) = self.tcp_keepalive {
            let sock = socket2::SockRef::from(s);
            let ka = socket2::TcpKeepalive::new()
                .with_time(d)
                .with_interval(KEEPALIVE_INTERVAL)
                .with_retries(KEEPALIVE_RETRIES);
            let _ = sock.set_tcp_keepalive(&ka);
        }
        Ok(())
    }

    async fn via_proxy(
        &self,
        proxy: &Proxy,
        host: &str,
        port: u16,
        is_https: bool,
    ) -> Result<BoxedIo, Error> {
        match proxy.scheme() {
            ProxyScheme::Http => {
                let phost = normalize_target_host(
                    proxy
                        .url()
                        .host_str()
                        .ok_or_else(|| Error::Url("proxy missing host".into()))?,
                );
                let pport = proxy.url().port().unwrap_or(80);
                let stream = self.direct_proxy_connection(phost, pport).await?;
                if is_https {
                    http_connect(stream, host, port, proxy, self.connect_timeout).await
                } else {
                    Ok(BoxedIo::new(stream))
                }
            }
            ProxyScheme::Socks5 { resolve_locally } => {
                let target = if *resolve_locally && self.direct_address_filter.is_some() {
                    let addrs = self.resolve_addrs(host).await?;
                    self.validate_addrs(host, &addrs)?;
                    addrs[0].ip().to_string()
                } else {
                    host.to_string()
                };
                let phost = normalize_target_host(
                    proxy
                        .url()
                        .host_str()
                        .ok_or_else(|| Error::Url("proxy missing host".into()))?,
                );
                let pport = proxy.url().port().unwrap_or(1080);
                let user_raw = proxy.url().username();
                let pass_raw = proxy.url().password().unwrap_or("");
                let user = percent_decode_str(user_raw);
                let pass = percent_decode_str(pass_raw);
                let auth = (!user.is_empty()).then_some((user.as_str(), pass.as_str()));
                let proxy_stream = self.direct_proxy_connection(phost, pport).await?;
                self.tune(&proxy_stream)?;
                let stream = match self.connect_timeout {
                    Some(d) => tokio::time::timeout(
                        d,
                        socks5_connect(
                            proxy_stream,
                            &target,
                            port,
                            *resolve_locally,
                            auth,
                            &self.resolver,
                            self.connect_timeout,
                        ),
                    )
                    .await
                    .map_err(|_| Error::ProxyTimeout("SOCKS5 connect".into()))??,
                    None => {
                        socks5_connect(
                            proxy_stream,
                            &target,
                            port,
                            *resolve_locally,
                            auth,
                            &self.resolver,
                            self.connect_timeout,
                        )
                        .await?
                    }
                };
                Ok(BoxedIo::new(stream))
            }
        }
    }

    async fn direct_proxy_connection(&self, host: &str, port: u16) -> Result<TcpStream, Error> {
        let mut connector = self.clone();
        connector.local_addr = None;
        connector.direct_address_filter = None;
        connector.direct(host, port).await
    }
}

async fn http_connect(
    stream: TcpStream,
    host: &str,
    port: u16,
    proxy: &Proxy,
    timeout: Option<Duration>,
) -> Result<BoxedIo, Error> {
    let fut = http_connect_inner(stream, host, port, proxy);
    match timeout {
        Some(d) => tokio::time::timeout(d, fut)
            .await
            .map_err(|_| Error::ProxyTimeout("proxy CONNECT".into()))?,
        None => fut.await,
    }
}

async fn http_connect_inner(
    mut stream: TcpStream,
    host: &str,
    port: u16,
    proxy: &Proxy,
) -> Result<BoxedIo, Error> {
    let authority = format_socket_endpoint(host, port);
    let mut req = format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n");
    if let Some(auth) = proxy.http_basic_authorization() {
        req.push_str(&format!("Proxy-Authorization: {auth}\r\n"));
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .await
        .map_err(|e| Error::ProxyProtocol(format!("CONNECT write: {e}")))?;

    let mut buf = Vec::with_capacity(1024);
    loop {
        let mut chunk = [0u8; 1024];
        let n = stream
            .read(&mut chunk)
            .await
            .map_err(|e| Error::ProxyProtocol(format!("CONNECT read: {e}")))?;
        if n == 0 {
            return Err(Error::ProxyProtocol("proxy closed during CONNECT".into()));
        }
        buf.extend_from_slice(&chunk[..n]);
        let header_end = find_header_end(&buf);
        if header_end.is_some() {
            break;
        }
        if buf.len() > 16 * 1024 {
            return Err(Error::ProxyProtocol("CONNECT response too large".into()));
        }
    }
    let header_end = find_header_end(&buf)
        .ok_or_else(|| Error::ProxyProtocol("CONNECT response missing header terminator".into()))?;
    let leftover = buf.split_off(header_end);
    let head = std::str::from_utf8(&buf)
        .map_err(|e| Error::ProxyProtocol(format!("invalid CONNECT response: {e}")))?;
    let status_line = head.lines().next().unwrap_or("");
    let mut parts = status_line.split_whitespace();
    let version = parts.next().unwrap_or("");
    let code = parts.next().unwrap_or("");
    let status = code.parse::<u16>().ok();
    if !version.starts_with("HTTP/") || status.is_none() {
        return Err(Error::ProxyProtocol(format!(
            "invalid CONNECT status line: {status_line}"
        )));
    }
    let status = status.expect("checked above");
    if !(200..300).contains(&status) {
        if status == 407 {
            return Err(Error::ProxyAuthentication(format!(
                "HTTP proxy rejected CONNECT credentials (status {status})"
            )));
        }
        return Err(Error::ProxyProtocol(format!(
            "CONNECT failed: {status_line}"
        )));
    }
    Ok(BoxedIo::new(PrefixedIo::new(leftover, stream)))
}

fn find_header_end(buf: &[u8]) -> Option<usize> {
    buf.windows(4)
        .position(|w| w == b"\r\n\r\n")
        .map(|pos| pos + 4)
}

async fn connect_one(
    addr: SocketAddr,
    timeout: Option<Duration>,
    local_addr: Option<SocketAddr>,
    bind_lock: Option<Arc<Mutex<()>>>,
) -> Result<(TcpStream, SocketAddr), io::Error> {
    let fut = async move {
        if let Some(local_addr) = local_addr {
            let _guard = match bind_lock.as_ref() {
                Some(lock) => Some(lock.lock().await),
                None => None,
            };
            let socket = if addr.is_ipv4() {
                tokio::net::TcpSocket::new_v4()?
            } else {
                tokio::net::TcpSocket::new_v6()?
            };
            socket.bind(local_addr)?;
            socket.connect(addr).await
        } else {
            TcpStream::connect(addr).await
        }
    };
    let stream = match timeout {
        Some(d) => tokio::time::timeout(d, fut)
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "connect timeout"))??,
        None => fut.await?,
    };
    Ok((stream, addr))
}

fn interleave_by_family(addrs: impl Iterator<Item = SocketAddr>) -> Vec<SocketAddr> {
    let mut v6: std::collections::VecDeque<SocketAddr> = std::collections::VecDeque::new();
    let mut v4: std::collections::VecDeque<SocketAddr> = std::collections::VecDeque::new();
    let mut first_is_v6 = None;
    for a in addrs {
        first_is_v6.get_or_insert(a.is_ipv6());
        if a.is_ipv6() {
            v6.push_back(a);
        } else {
            v4.push_back(a);
        }
    }
    let (first, second) = if first_is_v6.unwrap_or(true) {
        (&mut v6, &mut v4)
    } else {
        (&mut v4, &mut v6)
    };
    let mut out = Vec::with_capacity(first.len() + second.len());
    while !first.is_empty() || !second.is_empty() {
        out.extend(first.pop_front());
        out.extend(second.pop_front());
    }
    out
}

fn format_socket_endpoint(host: &str, port: u16) -> String {
    let host = host.trim_matches(['[', ']']);
    if host.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

async fn socks5_connect(
    mut stream: TcpStream,
    host: &str,
    port: u16,
    resolve_locally: bool,
    auth: Option<(&str, &str)>,
    resolver: &SharedResolver,
    resolve_timeout: Option<Duration>,
) -> Result<TcpStream, Error> {
    socks5_negotiate_auth(&mut stream, auth).await?;

    let normalized_host = normalize_target_host(host);
    let target = if let Ok(ip) = normalized_host.parse::<IpAddr>() {
        ProxyTargetRef::Ip(SocketAddr::new(ip, port))
    } else if resolve_locally {
        let resolving = resolver.resolve(host);
        let mut addrs = match resolve_timeout {
            Some(timeout) => tokio::time::timeout(timeout, resolving)
                .await
                .map_err(|_| Error::ProxyTimeout(format!("DNS resolution for {host}")))??,
            None => resolving.await?,
        };
        let target_ip = addrs
            .next()
            .ok_or_else(|| Error::Connect(format!("no addrs for {host}")))?
            .ip();
        ProxyTargetRef::Ip(SocketAddr::new(target_ip, port))
    } else {
        if normalized_host.is_empty() {
            return Err(Error::ProxyProtocol(
                "empty SOCKS5 destination hostname".into(),
            ));
        }
        ProxyTargetRef::Host(normalized_host, port)
    };

    let mut request = Vec::with_capacity(7 + host.len());
    request.extend_from_slice(&[5, 1, 0]);
    append_socks_address(&mut request, target)?;
    stream
        .write_all(&request)
        .await
        .map_err(|error| Error::ProxyProtocol(format!("SOCKS5 CONNECT write: {error}")))?;

    let mut response = [0u8; 4];
    stream
        .read_exact(&mut response)
        .await
        .map_err(|error| Error::ProxyProtocol(format!("SOCKS5 CONNECT response: {error}")))?;
    if response[0] != 5 {
        return Err(Error::ProxyProtocol("invalid SOCKS5 version".into()));
    }
    if response[2] != 0 {
        return Err(Error::ProxyProtocol("invalid SOCKS5 reserved byte".into()));
    }
    if response[1] != 0 {
        return Err(socks5_reply_error(response[1]));
    }
    let _bound = read_socks_target(&mut stream, response[3]).await?;
    Ok(stream)
}

fn append_socks_address(frame: &mut Vec<u8>, target: ProxyTargetRef<'_>) -> HttpResult<()> {
    match target {
        ProxyTargetRef::Ip(addr) => match addr.ip() {
            IpAddr::V4(ip) => {
                frame.push(1);
                frame.extend_from_slice(&ip.octets());
            }
            IpAddr::V6(ip) => {
                frame.push(4);
                frame.extend_from_slice(&ip.octets());
            }
        },
        ProxyTargetRef::Host(host, _) => {
            let host = normalize_target_host(host);
            let bytes = host.as_bytes();
            let len = u8::try_from(bytes.len())
                .map_err(|_| Error::ProxyProtocol("SOCKS5 hostname exceeds 255 bytes".into()))?;
            if bytes.is_empty() {
                return Err(Error::ProxyProtocol(
                    "empty SOCKS5 destination hostname".into(),
                ));
            }
            frame.push(3);
            frame.push(len);
            frame.extend_from_slice(bytes);
        }
    }
    let port = match target {
        ProxyTargetRef::Ip(addr) => addr.port(),
        ProxyTargetRef::Host(_, port) => port,
    };
    frame.extend_from_slice(&port.to_be_bytes());
    Ok(())
}

fn socks5_reply_error(reply: u8) -> Error {
    let description = match reply {
        1 => "general SOCKS server failure",
        2 => "connection not allowed by ruleset",
        3 => "network unreachable",
        4 => "host unreachable",
        5 => "connection refused",
        6 => "TTL expired",
        7 => "command not supported",
        8 => "address type not supported",
        _ => "unknown SOCKS5 reply",
    };
    Error::ProxyProtocol(format!("SOCKS5 CONNECT failed ({reply}): {description}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Resolve;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::sync::Arc;
    use tokio::net::TcpListener;

    fn v4(n: u8) -> SocketAddr {
        SocketAddr::new(std::net::IpAddr::V4(Ipv4Addr::new(10, 0, 0, n)), 443)
    }
    fn v6(n: u16) -> SocketAddr {
        SocketAddr::new(
            std::net::IpAddr::V6(Ipv6Addr::new(0x2606, 0, 0, 0, 0, 0, 0, n)),
            443,
        )
    }

    #[test]
    fn interleave_starts_with_first_resolved_family() {
        let input = vec![v6(1), v4(1), v6(2), v4(2)];
        let out = interleave_by_family(input.into_iter());
        assert_eq!(out, vec![v6(1), v4(1), v6(2), v4(2)]);

        let input = vec![v4(1), v4(2), v6(1), v6(2)];
        let out = interleave_by_family(input.into_iter());
        assert_eq!(out, vec![v4(1), v6(1), v4(2), v6(2)]);
    }

    #[test]
    fn interleave_v4_only_preserves_order() {
        let input = vec![v4(1), v4(2), v4(3)];
        let out = interleave_by_family(input.into_iter());
        assert_eq!(out, vec![v4(1), v4(2), v4(3)]);
    }

    #[test]
    fn interleave_v6_only_preserves_order() {
        let input = vec![v6(1), v6(2)];
        let out = interleave_by_family(input.into_iter());
        assert_eq!(out, vec![v6(1), v6(2)]);
    }

    #[test]
    fn interleave_uneven_drains_remainder() {
        let input = vec![v6(1), v6(2), v6(3), v4(1)];
        let out = interleave_by_family(input.into_iter());
        assert_eq!(out, vec![v6(1), v4(1), v6(2), v6(3)]);
    }

    #[test]
    fn socks_proxy_endpoint_brackets_ipv6_hosts() {
        assert_eq!(format_socket_endpoint("::1", 1080), "[::1]:1080");
        assert_eq!(format_socket_endpoint("[::1]", 1080), "[::1]:1080");
        assert_eq!(
            format_socket_endpoint("proxy.example", 1080),
            "proxy.example:1080"
        );
    }

    fn test_connector() -> Connector {
        let roots = rustls::RootCertStore::empty();
        let tls = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
        Connector {
            tls: Arc::new(OnceLock::from(Arc::new(tls))),
            accept_invalid_certs: false,
            http1_only: false,
            resolver: Arc::new(crate::resolver::GaiResolver),
            proxy: None,
            no_proxy: None,
            connect_timeout: Some(Duration::from_secs(2)),
            tcp_nodelay: true,
            tcp_keepalive: None,
            local_addr: None,
            direct_address_filter: None,
        }
    }

    #[tokio::test]
    async fn tls_is_set_up_only_for_https_before_dialling_and_shared_by_clones() {
        let mut connector = test_connector();
        connector.tls = Arc::default();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let plain: Uri = format!("http://127.0.0.1:{port}/").parse().unwrap();
        assert!(connector.clone().connect(plain).await.is_ok());
        assert!(connector.tls.get().is_none());

        drop(listener);
        let secure: Uri = format!("https://127.0.0.1:{port}/").parse().unwrap();
        assert!(connector.clone().connect(secure.clone()).await.is_err());
        let first = connector.tls.get().cloned().unwrap();
        assert!(connector.clone().connect(secure).await.is_err());
        assert!(Arc::ptr_eq(&first, connector.tls.get().unwrap()));
    }

    #[test]
    fn conn_io_reports_negotiated_h2() {
        let (client, _server) = tokio::io::duplex(64);
        let conn = ConnIo {
            io: TokioIo::new(MaybeTls::Plain(BoxedIo::new(client))),
            negotiated_h2: true,
            proxied: false,
        };
        assert!(conn.connected().is_negotiated_h2());
    }

    #[test]
    fn conn_io_reports_plain_http_proxy_state() {
        let (client, _server) = tokio::io::duplex(64);
        let conn = ConnIo {
            io: TokioIo::new(MaybeTls::Plain(BoxedIo::new(client))),
            negotiated_h2: false,
            proxied: true,
        };
        assert!(conn.connected().is_proxied());
    }

    #[tokio::test]
    async fn happy_eyeballs_connects_to_listener() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let c = test_connector();
        let stream = c
            .happy_eyeballs("localhost", vec![addr], None)
            .await
            .unwrap();
        assert_eq!(stream.peer_addr().unwrap(), addr);
    }

    #[tokio::test]
    async fn happy_eyeballs_fails_over_to_second_address() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live = listener.local_addr().unwrap();
        let dead: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let c = test_connector();
        let stream = c
            .happy_eyeballs("localhost", vec![dead, live], None)
            .await
            .unwrap();
        assert_eq!(stream.peer_addr().unwrap(), live);
    }

    #[tokio::test]
    async fn happy_eyeballs_all_fail_returns_error() {
        let dead1: SocketAddr = "127.0.0.1:1".parse().unwrap();
        let dead2: SocketAddr = "127.0.0.1:2".parse().unwrap();
        let c = test_connector();
        let res = c
            .happy_eyeballs("localhost", vec![dead1, dead2], None)
            .await;
        assert!(res.is_err());
    }

    #[tokio::test]
    async fn http_connect_preserves_bytes_read_after_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut req = [0u8; 256];
            let n = socket.read(&mut req).await.unwrap();
            assert!(std::str::from_utf8(&req[..n])
                .unwrap()
                .starts_with("CONNECT example.com:443 HTTP/1.1"));
            socket
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\nhello")
                .await
                .unwrap();
        });

        let stream = TcpStream::connect(addr).await.unwrap();
        let proxy = Proxy::all("http://127.0.0.1:8080").unwrap();
        let mut tunneled = http_connect(stream, "example.com", 443, &proxy, None)
            .await
            .unwrap();
        let mut out = [0u8; 5];
        tunneled.read_exact(&mut out).await.unwrap();

        assert_eq!(&out, b"hello");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn proxy_connector_http_uses_connect_for_plain_tcp() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            loop {
                let n = socket.read(&mut chunk).await.unwrap();
                request.extend_from_slice(&chunk[..n]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            let text = std::str::from_utf8(&request).unwrap();
            assert!(text.starts_with("CONNECT peer.example:6881 HTTP/1.1"));
            socket
                .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
                .await
                .unwrap();
            let mut payload = [0u8; 4];
            socket.read_exact(&mut payload).await.unwrap();
            assert_eq!(&payload, b"ping");
            socket.write_all(b"pong").await.unwrap();
        });

        let connector =
            ProxyConnector::from_proxy(Proxy::all(format!("http://{proxy_addr}")).unwrap())
                .connect_timeout(Duration::from_secs(2));
        let mut stream = connector.connect_tcp("peer.example", 6881).await.unwrap();
        stream.write_all(b"ping").await.unwrap();
        let mut response = [0u8; 4];
        stream.read_exact(&mut response).await.unwrap();
        assert_eq!(&response, b"pong");
        server.await.unwrap();
    }

    #[test]
    fn proxy_connector_can_split_tcp_and_udp_routes() {
        let tcp = ProxyConnector::from_proxy(
            Proxy::all("http://tcp-proxy.example:8080")
                .unwrap()
                .with_bypass("tcp.example"),
        );
        let udp = ProxyConnector::from_proxy(
            Proxy::all("socks5h://udp-proxy.example:1080")
                .unwrap()
                .with_bypass("udp.example"),
        );
        let connector = tcp.with_udp_proxy(Some(udp));

        assert_eq!(connector.proxy().unwrap().url().scheme(), "http");
        assert_eq!(connector.udp_proxy().unwrap().url().scheme(), "socks5h");
        assert!(connector
            .no_proxy()
            .unwrap()
            .matches_host_port("tcp.example", Some(80)));
        assert!(connector
            .udp_no_proxy()
            .unwrap()
            .matches_host_port("udp.example", Some(80)));
        assert!(connector.supports_udp());
    }

    #[test]
    fn proxy_connector_with_no_proxy_updates_both_routes() {
        let tcp = ProxyConnector::from_proxy(Proxy::all("http://tcp-proxy.example:8080").unwrap());
        let udp =
            ProxyConnector::from_proxy(Proxy::all("socks5://udp-proxy.example:1080").unwrap());
        let connector = tcp
            .with_udp_proxy(Some(udp))
            .with_no_proxy(NoProxy::parse("bypass.example"));

        assert!(connector
            .no_proxy()
            .unwrap()
            .matches_host_port("bypass.example", Some(80)));
        assert!(connector
            .udp_no_proxy()
            .unwrap()
            .matches_host_port("bypass.example", Some(80)));
    }

    #[tokio::test]
    async fn proxy_connector_socks5_tcp_supports_password_authentication() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 2];
            socket.read_exact(&mut greeting).await.unwrap();
            assert_eq!(greeting[0], 5);
            let mut methods = vec![0u8; usize::from(greeting[1])];
            socket.read_exact(&mut methods).await.unwrap();
            assert!(methods.contains(&2));
            socket.write_all(&[5, 2]).await.unwrap();

            let mut auth_head = [0u8; 2];
            socket.read_exact(&mut auth_head).await.unwrap();
            assert_eq!(auth_head[0], 1);
            let mut user = vec![0u8; usize::from(auth_head[1])];
            socket.read_exact(&mut user).await.unwrap();
            let mut pass_len = [0u8; 1];
            socket.read_exact(&mut pass_len).await.unwrap();
            let mut pass = vec![0u8; usize::from(pass_len[0])];
            socket.read_exact(&mut pass).await.unwrap();
            assert_eq!(&user, b"user");
            assert_eq!(&pass, b"pass");
            socket.write_all(&[1, 0]).await.unwrap();

            let mut request = [0u8; 4];
            socket.read_exact(&mut request).await.unwrap();
            assert_eq!(&request[..4], &[5, 1, 0, 3]);
            let mut target_len = [0u8; 1];
            socket.read_exact(&mut target_len).await.unwrap();
            let mut target = vec![0u8; usize::from(target_len[0]) + 2];
            socket.read_exact(&mut target).await.unwrap();
            assert_eq!(&target[..usize::from(target_len[0])], b"peer.invalid");
            socket
                .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
            let mut payload = [0u8; 4];
            socket.read_exact(&mut payload).await.unwrap();
            socket.write_all(&payload).await.unwrap();
        });

        let connector = ProxyConnector::from_proxy(
            Proxy::all(format!("socks5h://user:pass@{proxy_addr}")).unwrap(),
        )
        .connect_timeout(Duration::from_secs(2));
        let mut stream = connector.connect_tcp("peer.invalid", 6881).await.unwrap();
        stream.write_all(b"data").await.unwrap();
        let mut response = [0u8; 4];
        stream.read_exact(&mut response).await.unwrap();
        assert_eq!(&response, b"data");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn proxy_connector_socks5h_udp_associate_wraps_frames() {
        let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let relay_addr = relay.local_addr().unwrap();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut control, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 2];
            control.read_exact(&mut greeting).await.unwrap();
            let mut methods = vec![0u8; usize::from(greeting[1])];
            control.read_exact(&mut methods).await.unwrap();
            control.write_all(&[5, 0]).await.unwrap();
            let mut associate = [0u8; 10];
            control.read_exact(&mut associate).await.unwrap();
            assert_eq!(&associate[..4], &[5, 3, 0, 1]);
            let relay_port = relay_addr.port().to_be_bytes();
            control
                .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, relay_port[0], relay_port[1]])
                .await
                .unwrap();

            let mut frame = [0u8; 512];
            let (n, source) = relay.recv_from(&mut frame).await.unwrap();
            assert_eq!(&frame[..3], &[0, 0, 0]);
            assert_eq!(frame[3], 3);
            let host_len = usize::from(frame[4]);
            assert_eq!(&frame[5..5 + host_len], b"peer.invalid");
            let payload_start = 7 + host_len;
            assert_eq!(&frame[payload_start..n], b"ping");
            let mut response = vec![0, 0, 0, 1, 203, 0, 113, 7, 0x1a, 0x39];
            response.extend_from_slice(b"pong");
            relay.send_to(&response, source).await.unwrap();

            let mut one = [0u8; 1];
            let _ = control.read(&mut one).await;
        });

        let connector =
            ProxyConnector::from_proxy(Proxy::all(format!("socks5h://{proxy_addr}")).unwrap())
                .connect_timeout(Duration::from_secs(2));
        let datagram = connector.bind_udp().await.unwrap();
        datagram
            .send_to_host(b"ping", "peer.invalid", 6969)
            .await
            .unwrap();
        let mut buffer = [0u8; 16];
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), datagram.recv_from(&mut buffer))
            .await
            .expect("SOCKS5 UDP response timed out")
            .unwrap();
        assert_eq!(&buffer[..n], b"pong");
        drop(datagram);
        server.await.unwrap();
    }

    #[test]
    fn socks5_udp_frame_accepts_maximum_domain_length() {
        let host = "a".repeat(255);
        let payload = vec![0x5a; 32];
        let frame = socks5_udp_frame(&payload, ProxyTargetRef::Host(&host, 65535)).unwrap();
        assert_eq!(frame.len(), payload.len() + SOCKS5_UDP_MAX_ADDRESS_OVERHEAD);

        let (offset, source) = parse_socks5_udp_packet(&frame).unwrap();
        assert_eq!(&frame[offset..], payload.as_slice());
        assert_eq!(source, ProxyDatagramSource::Host(host, 65535));
    }

    #[test]
    fn write_socks5_udp_frame_rejects_empty_and_oversized_hostnames() {
        let mut stack = [0u8; SOCKS5_UDP_STACK_PAYLOAD_LIMIT + SOCKS5_UDP_MAX_ADDRESS_OVERHEAD];
        for empty in ["", "   ", "[]"] {
            let err =
                write_socks5_udp_frame(&mut stack, b"ping", ProxyTargetRef::Host(empty, 6969))
                    .unwrap_err();
            assert!(
                matches!(err, Error::ProxyProtocol(ref msg) if msg.contains("empty SOCKS5 destination hostname")),
                "expected empty hostname error for {empty:?}, got {err:?}"
            );
        }

        let too_long = "a".repeat(256);
        let err =
            write_socks5_udp_frame(&mut stack, b"ping", ProxyTargetRef::Host(&too_long, 6969))
                .unwrap_err();
        assert!(matches!(err, Error::ProxyProtocol(_)));

        let max_host = "a".repeat(255);
        let len =
            write_socks5_udp_frame(&mut stack, b"ping", ProxyTargetRef::Host(&max_host, 65535))
                .unwrap();
        let expected = socks5_udp_frame(b"ping", ProxyTargetRef::Host(&max_host, 65535)).unwrap();
        assert_eq!(&stack[..len], expected.as_slice());
    }

    #[test]
    fn normalize_target_host_borrows_trimmed_slice_without_allocating() {
        let raw = "  [peer.example]  ";
        let normalized = normalize_target_host(raw);
        assert_eq!(normalized, "peer.example");
        let raw_start = raw.as_ptr() as usize;
        let raw_end = raw_start + raw.len();
        let norm_start = normalized.as_ptr() as usize;
        assert!(norm_start >= raw_start && norm_start + normalized.len() <= raw_end);

        let mut stack = [0u8; SOCKS5_UDP_STACK_PAYLOAD_LIMIT + SOCKS5_UDP_MAX_ADDRESS_OVERHEAD];
        let len =
            write_socks5_udp_frame(&mut stack, b"ping", ProxyTargetRef::Host(raw, 6969)).unwrap();
        let expected =
            socks5_udp_frame(b"ping", ProxyTargetRef::Host("peer.example", 6969)).unwrap();
        assert_eq!(&stack[..len], expected.as_slice());
    }

    #[tokio::test]
    async fn http_connect_timeout_is_typed_as_proxy_timeout() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (_socket, _) = listener.accept().await.unwrap();
            tokio::time::sleep(Duration::from_secs(60)).await;
        });

        let stream = TcpStream::connect(addr).await.unwrap();
        let proxy = Proxy::all("http://proxy.example:8080").unwrap();
        let error = match http_connect(
            stream,
            "target.example",
            443,
            &proxy,
            Some(Duration::from_millis(20)),
        )
        .await
        {
            Ok(_) => panic!("CONNECT unexpectedly succeeded"),
            Err(error) => error,
        };
        assert!(matches!(error, Error::ProxyTimeout(message) if message.contains("CONNECT")));
        server.abort();
    }

    #[tokio::test]
    async fn http_proxy_udp_returns_socks5_required_without_direct_fallback() {
        let connector = ProxyConnector::from_proxy(Proxy::all("http://127.0.0.1:1").unwrap());
        let error = connector.bind_udp().await.unwrap_err();
        assert!(matches!(error, Error::Socks5Required));
        assert!(!connector.supports_udp());
    }

    #[tokio::test]
    async fn udp_bypass_survives_unreachable_socks5_proxy() {
        let receiver = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let target = receiver.local_addr().unwrap();
        let connector = ProxyConnector::from_proxy(
            Proxy::all("socks5://127.0.0.1:1")
                .unwrap()
                .with_bypass("127.0.0.1"),
        );
        let datagram = connector.bind_udp_with_bypass().await.unwrap();
        datagram
            .send_to_host(b"direct", "127.0.0.1", target.port())
            .await
            .unwrap();
        let mut buffer = [0u8; 16];
        let (length, _) =
            tokio::time::timeout(Duration::from_secs(1), receiver.recv_from(&mut buffer))
                .await
                .unwrap()
                .unwrap();
        assert_eq!(&buffer[..length], b"direct");
        let error = datagram
            .send_to_host(b"proxied", "192.0.2.1", target.port())
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Io(_) | Error::Connect(_)));
    }

    struct HangingResolver;

    impl Resolve for HangingResolver {
        fn resolve(&self, _host: &str) -> crate::resolver::Resolving {
            Box::pin(async {
                tokio::time::sleep(Duration::from_secs(60)).await;
                Ok(Box::new(std::iter::empty()) as crate::resolver::Addrs)
            })
        }
    }

    struct ProxyOnlyResolver(SocketAddr);

    impl Resolve for ProxyOnlyResolver {
        fn resolve(&self, host: &str) -> crate::resolver::Resolving {
            let result = if host == "proxy.invalid" {
                Ok(Box::new(std::iter::once(self.0)) as crate::resolver::Addrs)
            } else {
                Err(Error::Connect(format!("unexpected DNS lookup for {host}")))
            };
            Box::pin(async move { result })
        }
    }

    struct TargetResolver(SocketAddr);

    impl Resolve for TargetResolver {
        fn resolve(&self, host: &str) -> crate::resolver::Resolving {
            let result = if host == "tracker.example" {
                Ok(Box::new(std::iter::once(self.0)) as crate::resolver::Addrs)
            } else {
                Err(Error::Connect(format!("unexpected DNS lookup for {host}")))
            };
            Box::pin(async move { result })
        }
    }

    #[tokio::test]
    async fn socks5_connect_does_not_resolve_domain_form_bound_metadata() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 2];
            socket.read_exact(&mut greeting).await.unwrap();
            let mut methods = vec![0u8; usize::from(greeting[1])];
            socket.read_exact(&mut methods).await.unwrap();
            socket.write_all(&[5, 0]).await.unwrap();

            let mut request = [0u8; 4];
            socket.read_exact(&mut request).await.unwrap();
            assert_eq!(&request, &[5, 1, 0, 3]);
            let mut host_len = [0u8; 1];
            socket.read_exact(&mut host_len).await.unwrap();
            let mut host_and_port = vec![0u8; usize::from(host_len[0]) + 2];
            socket.read_exact(&mut host_and_port).await.unwrap();
            assert_eq!(
                &host_and_port[..usize::from(host_len[0])],
                b"target.invalid"
            );

            let bound_host = b"bound.invalid";
            let mut response = vec![5, 0, 0, 3, bound_host.len() as u8];
            response.extend_from_slice(bound_host);
            response.extend_from_slice(&443u16.to_be_bytes());
            socket.write_all(&response).await.unwrap();
        });

        let connector = ProxyConnector::from_proxy(
            Proxy::all(format!("socks5h://proxy.invalid:{}", proxy_addr.port())).unwrap(),
        )
        .resolver(ProxyOnlyResolver(proxy_addr))
        .connect_timeout(Duration::from_secs(2));
        let _stream = connector.connect_tcp("target.invalid", 443).await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn proxy_connector_timeout_covers_dns_resolution() {
        let connector = ProxyConnector::direct()
            .resolver_arc(Arc::new(HangingResolver))
            .connect_timeout(Duration::from_millis(20));
        let error = match connector.connect_tcp("dns.example", 443).await {
            Ok(_) => panic!("DNS resolution unexpectedly succeeded"),
            Err(error) => error,
        };
        assert!(
            matches!(error, Error::ProxyTimeout(message) if message.contains("DNS resolution"))
        );
    }

    #[tokio::test]
    async fn http_connect_authentication_failure_is_typed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 512];
            loop {
                let n = socket.read(&mut chunk).await.unwrap();
                request.extend_from_slice(&chunk[..n]);
                if request.windows(4).any(|window| window == b"\r\n\r\n") {
                    break;
                }
            }
            socket
                .write_all(b"HTTP/1.1 407 Proxy Authentication Required\r\n\r\n")
                .await
                .unwrap();
        });

        let stream = TcpStream::connect(addr).await.unwrap();
        let proxy = Proxy::all("http://user:pass@proxy.example").unwrap();
        let error = match http_connect(stream, "target.example", 443, &proxy, None).await {
            Ok(_) => panic!("CONNECT unexpectedly succeeded"),
            Err(error) => error,
        };
        assert!(matches!(error, Error::ProxyAuthentication(_)));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn socks5_authentication_failure_is_typed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 2];
            socket.read_exact(&mut greeting).await.unwrap();
            let mut methods = vec![0u8; usize::from(greeting[1])];
            socket.read_exact(&mut methods).await.unwrap();
            socket.write_all(&[5, 2]).await.unwrap();
            let mut auth_head = [0u8; 2];
            socket.read_exact(&mut auth_head).await.unwrap();
            let mut auth = vec![0u8; usize::from(auth_head[1]) + 1];
            socket.read_exact(&mut auth).await.unwrap();
            socket.write_all(&[1, 1]).await.unwrap();
        });

        let connector =
            ProxyConnector::from_proxy(Proxy::all(format!("socks5://user:pass@{addr}")).unwrap())
                .connect_timeout(Duration::from_secs(2));
        let error = match connector.connect_tcp("target.invalid", 443).await {
            Ok(_) => panic!("SOCKS5 authentication unexpectedly succeeded"),
            Err(error) => error,
        };
        assert!(matches!(error, Error::ProxyAuthentication(_)));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn socks5_reply_failure_is_typed() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 2];
            socket.read_exact(&mut greeting).await.unwrap();
            let mut methods = vec![0u8; usize::from(greeting[1])];
            socket.read_exact(&mut methods).await.unwrap();
            socket.write_all(&[5, 0]).await.unwrap();
            let mut request = [0u8; 4];
            socket.read_exact(&mut request).await.unwrap();
            assert_eq!(&request, &[5, 1, 0, 1]);
            let mut target = [0u8; 6];
            socket.read_exact(&mut target).await.unwrap();
            assert_eq!(&target[..4], &[198, 51, 100, 7]);
            socket
                .write_all(&[5, 5, 0, 1, 0, 0, 0, 0, 0, 0])
                .await
                .unwrap();
        });

        let connector = ProxyConnector::from_proxy(Proxy::all(format!("socks5://{addr}")).unwrap())
            .connect_timeout(Duration::from_secs(2));
        let error = match connector.connect_tcp("198.51.100.7", 443).await {
            Ok(_) => panic!("SOCKS5 connection unexpectedly succeeded"),
            Err(error) => error,
        };
        assert!(
            matches!(error, Error::ProxyProtocol(message) if message.contains("connection refused"))
        );
        server.await.unwrap();
    }

    #[test]
    fn socks5_udp_domain_source_is_not_locally_resolved() {
        let mut packet = vec![0, 0, 0, 3, 10];
        packet.extend_from_slice(b"relay.test");
        packet.extend_from_slice(&6881u16.to_be_bytes());
        packet.extend_from_slice(b"payload");

        let (offset, source) = parse_socks5_udp_packet(&packet).unwrap();
        assert_eq!(&packet[offset..], b"payload");
        assert_eq!(
            source,
            ProxyDatagramSource::Host("relay.test".to_string(), 6881)
        );
    }

    #[test]
    fn domain_datagram_source_never_triggers_local_resolution() {
        let target: SocketAddr = "127.0.0.1:6881".parse().unwrap();
        assert!(!datagram_source_matches(
            &ProxyDatagramSource::Host("localhost".to_string(), 6881),
            target,
        ));
        assert!(datagram_source_matches(
            &ProxyDatagramSource::Host("127.0.0.1".to_string(), 6881),
            target,
        ));
    }

    #[test]
    fn proxied_udp_direct_sources_must_match_bypass() {
        let bypass = NoProxy::parse("198.51.100.7:6881");
        assert!(direct_datagram_source_allowed(
            &bypass,
            "198.51.100.7:6881".parse().unwrap()
        ));
        assert!(!direct_datagram_source_allowed(
            &bypass,
            "198.51.100.8:6881".parse().unwrap()
        ));
        assert!(!direct_datagram_source_allowed(
            &bypass,
            "127.0.0.1:6881".parse().unwrap()
        ));
        let explicit = NoProxy::parse("127.0.0.1");
        assert!(direct_datagram_source_allowed(
            &explicit,
            "127.0.0.1:6881".parse().unwrap()
        ));
    }

    #[tokio::test]
    async fn socks5h_ip_literals_use_native_socks_address_types() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 2];
            socket.read_exact(&mut greeting).await.unwrap();
            let mut methods = vec![0u8; usize::from(greeting[1])];
            socket.read_exact(&mut methods).await.unwrap();
            socket.write_all(&[5, 0]).await.unwrap();

            let mut request = [0u8; 4];
            socket.read_exact(&mut request).await.unwrap();
            assert_eq!(&request, &[5, 1, 0, 4]);
            let mut target = [0u8; 18];
            socket.read_exact(&mut target).await.unwrap();
            assert_eq!(
                &target[..16],
                &"2001:db8::7"
                    .parse::<std::net::Ipv6Addr>()
                    .unwrap()
                    .octets()
            );
            assert_eq!(u16::from_be_bytes([target[16], target[17]]), 6881);
            socket
                .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, 0, 0])
                .await
                .unwrap();
        });

        let connector =
            ProxyConnector::from_proxy(Proxy::all(format!("socks5h://{proxy_addr}")).unwrap())
                .connect_timeout(Duration::from_secs(2));
        let _stream = connector.connect_tcp("2001:db8::7", 6881).await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn http_proxy_udp_allows_only_explicit_bypass_destinations() {
        let destination = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let destination_addr = destination.local_addr().unwrap();
        let proxy = Proxy::all("http://127.0.0.1:1")
            .unwrap()
            .with_no_proxy(NoProxy::parse("127.0.0.1"));
        let connector = ProxyConnector::from_proxy(proxy);
        let datagram = connector.bind_udp_with_bypass().await.unwrap();

        datagram.send_to(b"ping", destination_addr).await.unwrap();
        let mut received = [0u8; 8];
        let (n, _) = destination.recv_from(&mut received).await.unwrap();
        assert_eq!(&received[..n], b"ping");

        let error = datagram
            .send_to(b"blocked", "198.51.100.7:6881".parse().unwrap())
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Socks5Required));
    }

    #[tokio::test]
    async fn http_proxy_udp_ipv6_bypass_uses_opposite_family_socket() {
        let Ok(destination) = UdpSocket::bind("[::1]:0").await else {
            return;
        };
        let destination_addr = destination.local_addr().unwrap();
        let proxy = Proxy::all("http://127.0.0.1:1")
            .unwrap()
            .with_no_proxy(NoProxy::parse("::1"));
        let connector = ProxyConnector::from_proxy(proxy);
        let datagram = connector.bind_udp_with_bypass().await.unwrap();

        datagram.send_to(b"ping", destination_addr).await.unwrap();
        let mut received = [0u8; 8];
        let (n, _) = destination.recv_from(&mut received).await.unwrap();
        assert_eq!(&received[..n], b"ping");
    }

    #[tokio::test]
    async fn http_proxy_udp_hostname_bypass_accepts_resolved_replies() {
        let destination = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let destination_addr = destination.local_addr().unwrap();
        let proxy = Proxy::all("http://127.0.0.1:1")
            .unwrap()
            .with_no_proxy(NoProxy::parse("tracker.example"));
        let connector =
            ProxyConnector::from_proxy(proxy).resolver(TargetResolver(destination_addr));
        let datagram = connector.bind_udp_with_bypass().await.unwrap();

        datagram
            .send_to_host(b"ping", "tracker.example", destination_addr.port())
            .await
            .unwrap();
        let mut received = [0u8; 8];
        let (n, source) = destination.recv_from(&mut received).await.unwrap();
        assert_eq!(&received[..n], b"ping");
        destination.send_to(b"pong", source).await.unwrap();

        let mut response = [0u8; 8];
        let (n, _) = tokio::time::timeout(
            Duration::from_secs(2),
            datagram.recv_from_target(&mut response),
        )
        .await
        .expect("hostname bypass response timed out")
        .unwrap();
        assert_eq!(&response[..n], b"pong");
    }

    async fn mock_udp_proxy() -> (SocketAddr, tokio::task::JoinHandle<(UdpSocket, TcpStream)>) {
        let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let relay_port = relay.local_addr().unwrap().port().to_be_bytes();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut control, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 3];
            control.read_exact(&mut greeting).await.unwrap();
            control.write_all(&[5, 0]).await.unwrap();
            let mut associate = [0u8; 10];
            control.read_exact(&mut associate).await.unwrap();
            control
                .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, relay_port[0], relay_port[1]])
                .await
                .unwrap();
            (relay, control)
        });
        (proxy_addr, task)
    }

    #[tokio::test]
    async fn socks5_udp_sockets_get_larger_buffers() {
        let (proxy_addr, server) = mock_udp_proxy().await;
        let connector =
            ProxyConnector::from_proxy(Proxy::all(format!("socks5h://{proxy_addr}")).unwrap());
        let datagram = connector.bind_udp().await.unwrap();
        let plain = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let plain = socket2::SockRef::from(&plain);
        for socket in std::iter::once(&datagram.socket).chain(&datagram.secondary_socket) {
            let sock = socket2::SockRef::from(&**socket);
            assert!(sock.recv_buffer_size().unwrap() > plain.recv_buffer_size().unwrap());
            assert!(sock.send_buffer_size().unwrap() > plain.send_buffer_size().unwrap());
        }
        drop(datagram);
        server.await.unwrap();
    }

    #[tokio::test]
    async fn socks5_udp_drops_bad_relay_datagrams_instead_of_failing() {
        let (proxy_addr, server) = mock_udp_proxy().await;
        let connector =
            ProxyConnector::from_proxy(Proxy::all(format!("socks5h://{proxy_addr}")).unwrap())
                .connect_timeout(Duration::from_secs(2));
        let datagram = connector.bind_udp().await.unwrap();
        datagram.send_to(b"hi", v4(1)).await.unwrap();
        let (relay, _control) = server.await.unwrap();
        let mut scratch = [0u8; 64];
        let (_, client) = relay.recv_from(&mut scratch).await.unwrap();

        relay
            .send_to(&[0, 0, 1, 1, 1, 2, 3, 4, 0, 80, b'x'], client)
            .await
            .unwrap();
        relay.send_to(&[9, 9], client).await.unwrap();
        let mut oversized = vec![0, 0, 0, 1, 1, 2, 3, 4, 0, 80];
        oversized.extend_from_slice(&[7u8; 40]);
        relay.send_to(&oversized, client).await.unwrap();
        let mut good = vec![0, 0, 0, 1, 1, 2, 3, 4, 0, 80];
        good.extend_from_slice(b"fine");
        relay.send_to(&good, client).await.unwrap();

        let mut buffer = [0u8; 16];
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), datagram.recv_from(&mut buffer))
            .await
            .expect("receive stalled")
            .unwrap();
        assert_eq!(&buffer[..n], b"fine");
    }

    #[tokio::test]
    async fn socks5_udp_reports_closed_association() {
        let (proxy_addr, server) = mock_udp_proxy().await;
        let connector =
            ProxyConnector::from_proxy(Proxy::all(format!("socks5h://{proxy_addr}")).unwrap())
                .connect_timeout(Duration::from_secs(2));
        let datagram = connector.bind_udp().await.unwrap();
        let (_relay, control) = server.await.unwrap();
        drop(control);

        let mut buffer = [0u8; 16];
        let error = tokio::time::timeout(Duration::from_secs(2), datagram.recv_from(&mut buffer))
            .await
            .expect("receive did not observe the closed association")
            .unwrap_err();
        assert!(error.to_string().contains("association closed"), "{error}");
        let error = datagram.send_to(b"x", v4(1)).await.unwrap_err();
        assert!(error.to_string().contains("association closed"), "{error}");
    }

    #[tokio::test]
    async fn association_rebinds_after_the_proxy_closes_it() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_addr = listener.local_addr().unwrap();
        let (assoc_tx, mut assoc_rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            loop {
                let (mut control, _) = listener.accept().await.unwrap();
                let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
                let relay_port = relay.local_addr().unwrap().port().to_be_bytes();
                let mut greeting = [0u8; 3];
                control.read_exact(&mut greeting).await.unwrap();
                control.write_all(&[5, 0]).await.unwrap();
                let mut associate = [0u8; 10];
                control.read_exact(&mut associate).await.unwrap();
                control
                    .write_all(&[5, 0, 0, 1, 127, 0, 0, 1, relay_port[0], relay_port[1]])
                    .await
                    .unwrap();
                let _ = assoc_tx.send((relay, control));
            }
        });
        let connector =
            ProxyConnector::from_proxy(Proxy::all(format!("socks5h://{proxy_addr}")).unwrap())
                .connect_timeout(Duration::from_secs(2));
        let datagram = connector.bind_udp().await.unwrap();
        let association = Arc::new(ProxyAssociation::new(connector, false, datagram));
        let (_first_relay, first_control) = assoc_rx.recv().await.unwrap();

        let reader = {
            let association = association.clone();
            tokio::spawn(async move {
                let mut buffer = [0u8; 16];
                let (n, _) = association.recv_from_target(&mut buffer).await.unwrap();
                buffer[..n].to_vec()
            })
        };
        drop(first_control);

        let (second_relay, _second_control) =
            tokio::time::timeout(Duration::from_secs(5), assoc_rx.recv())
                .await
                .expect("association was not rebuilt")
                .unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            while association.send_to(b"hi", v4(1)).await.is_err() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("send never recovered");
        let mut scratch = [0u8; 64];
        let (_, client) = second_relay.recv_from(&mut scratch).await.unwrap();
        let mut good = vec![0, 0, 0, 1, 1, 2, 3, 4, 0, 80];
        good.extend_from_slice(b"back");
        second_relay.send_to(&good, client).await.unwrap();
        let received = tokio::time::timeout(Duration::from_secs(2), reader)
            .await
            .expect("reader stalled")
            .unwrap();
        assert_eq!(received, b"back");
    }
}
