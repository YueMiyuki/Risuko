use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rand::RngExt;
use risuko_http::{NoProxy, ProxyAssociation, ProxyConnector};
use risuko_util::sync::{Mutex, RwLock};
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, oneshot, Mutex as AsyncMutex};

use super::conn::ConnState;
use super::dontfrag::UdpSender;
use super::driver::{self, DatagramTransport, Driver, Role, Shared};
use super::inbound::{InboundFilter, InboundGate};
use super::registry::{ConnKey, ConnectionToken, Packet, Registration, Registry};
use super::router;
use super::stream::UtpStream;

struct AbandonedDial<'a> {
    socket: &'a UtpSocket,
    shared: &'a Arc<Shared>,
    key: ConnKey,
    token: &'a ConnectionToken,
    armed: bool,
}

impl Drop for AbandonedDial<'_> {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        self.shared.state.lock().force_close();
        self.shared.nudge.notify_one();
        self.socket.registry.remove(self.key, self.token);
    }
}

const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const ACCEPT_BACKLOG: usize = 128;

pub struct UtpSocket {
    sender: Arc<UdpSender>,
    registry: Registry,
    gate: Arc<InboundGate>,
    local_addr: SocketAddr,
    accept_rx: tokio::sync::Mutex<mpsc::Receiver<UtpStream>>,
    router_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    proxy_router_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    outbound: RwLock<OutboundRoute>,
    reconfigure_lock: AsyncMutex<()>,
    reconfigure_generation: AtomicU64,
    v6: OnceLock<Arc<UtpSocket>>,
}

#[derive(Clone)]
enum OutboundRoute {
    Direct,
    Proxy(Arc<ProxyAssociation>),
    Blocked { error: String, bypass: NoProxy },
}

async fn build_outbound_route(proxy: Option<ProxyConnector>) -> OutboundRoute {
    match proxy {
        None => OutboundRoute::Direct,
        Some(connector) if connector.udp_proxy().is_none() => OutboundRoute::Direct,
        Some(connector) => {
            let bypass = connector.udp_no_proxy().unwrap_or_default();
            let with_bypass = !bypass.is_empty();
            let bind = if with_bypass {
                connector.bind_udp_with_bypass().await
            } else {
                connector.bind_udp().await
            };
            match bind {
                Ok(datagram) => OutboundRoute::Proxy(Arc::new(ProxyAssociation::new(
                    connector,
                    with_bypass,
                    datagram,
                ))),
                Err(error) => OutboundRoute::Blocked {
                    error: error.to_string(),
                    bypass,
                },
            }
        }
    }
}

const SOCKET_BUFFER_BYTES: usize = 4 * 1024 * 1024;

fn grow_socket_buffers(udp: &UdpSocket) {
    let sock = socket2::SockRef::from(udp);
    if let Err(e) = sock.set_recv_buffer_size(SOCKET_BUFFER_BYTES) {
        tracing::debug!("uTP: set SO_RCVBUF failed: {e}");
    }
    if let Err(e) = sock.set_send_buffer_size(SOCKET_BUFFER_BYTES) {
        tracing::debug!("uTP: set SO_SNDBUF failed: {e}");
    }
}

fn family_mismatch() -> io::Error {
    io::Error::new(
        io::ErrorKind::AddrNotAvailable,
        "no utp socket for the peer's address family",
    )
}

impl UtpSocket {
    pub async fn bind(addr: SocketAddr) -> io::Result<Arc<Self>> {
        let udp = UdpSocket::bind(addr).await?;
        Ok(Self::with_udp(Arc::new(udp)))
    }

    pub async fn bind_with_proxy(
        addr: SocketAddr,
        proxy: Option<ProxyConnector>,
    ) -> io::Result<Arc<Self>> {
        let udp = Arc::new(UdpSocket::bind(addr).await?);
        let socket = Self::with_udp(udp);
        socket.reconfigure_proxy(proxy).await;
        Ok(socket)
    }

    pub(crate) async fn bind_v6_only_with_proxy(
        port: u16,
        proxy: Option<ProxyConnector>,
    ) -> io::Result<Arc<Self>> {
        let udp = crate::net::bind_udp_v6_only(port)?;
        let socket = Self::with_udp(Arc::new(udp));
        socket.reconfigure_proxy(proxy).await;
        Ok(socket)
    }

    pub(crate) fn attach_v6(&self, sibling: Arc<UtpSocket>) {
        *sibling.gate.filter.write() = self.gate.filter.read().clone();
        let _ = self.v6.set(sibling);
    }

    pub(crate) fn v6_socket(&self) -> Option<Arc<UtpSocket>> {
        self.v6.get().cloned()
    }

    pub(crate) fn v6_local_addr(&self) -> Option<SocketAddr> {
        if self.local_addr.is_ipv6() {
            Some(self.local_addr)
        } else {
            self.v6.get().map(|socket| socket.local_addr)
        }
    }

    fn with_udp(udp: Arc<UdpSocket>) -> Arc<Self> {
        grow_socket_buffers(&udp);
        let local_addr = udp
            .local_addr()
            .unwrap_or_else(|_| SocketAddr::from(([0, 0, 0, 0], 0)));
        let registry = Registry::default();
        let (accept_tx, accept_rx) = mpsc::channel(ACCEPT_BACKLOG);
        let sender = Arc::new(UdpSender::new(udp.clone()));
        let gate = InboundGate::new();
        let router_handle = tokio::spawn(router::route_direct(
            udp,
            sender.clone(),
            registry.clone(),
            gate.clone(),
            accept_tx,
        ));
        Arc::new(Self {
            sender,
            registry,
            gate,
            local_addr,
            accept_rx: tokio::sync::Mutex::new(accept_rx),
            router_handle: Mutex::new(Some(router_handle)),
            proxy_router_handle: Mutex::new(None),
            outbound: RwLock::new(OutboundRoute::Direct),
            reconfigure_lock: AsyncMutex::new(()),
            reconfigure_generation: AtomicU64::new(0),
            v6: OnceLock::new(),
        })
    }

    pub async fn reconfigure_proxy(&self, proxy: Option<ProxyConnector>) {
        match self.v6.get() {
            Some(v6) => {
                tokio::join!(
                    self.reconfigure_route(proxy.clone()),
                    v6.reconfigure_route(proxy)
                );
            }
            None => self.reconfigure_route(proxy).await,
        }
    }

    async fn reconfigure_route(&self, proxy: Option<ProxyConnector>) {
        let generation = self
            .reconfigure_generation
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let route = build_outbound_route(proxy).await;
        let _reconfigure_guard = self.reconfigure_lock.lock().await;
        if self.reconfigure_generation.load(Ordering::Acquire) != generation {
            return;
        }

        self.registry.lock().retain(|_, entry| !entry.is_proxied);
        if let Some(handle) = self.proxy_router_handle.lock().take() {
            handle.abort();
        }

        if let OutboundRoute::Proxy(datagram) = &route {
            let handle = tokio::spawn(router::route_proxied(
                datagram.clone(),
                self.registry.clone(),
            ));
            *self.proxy_router_handle.lock() = Some(handle);
        }
        *self.outbound.write() = route;
    }

    pub fn local_addr(&self) -> SocketAddr {
        self.local_addr
    }

    pub(crate) fn set_inbound_filter(
        &self,
        filter: impl Fn(IpAddr) -> bool + Send + Sync + 'static,
    ) {
        let filter: InboundFilter = Arc::new(filter);
        if let Some(v6) = self.v6.get() {
            *v6.gate.filter.write() = Some(filter.clone());
        }
        *self.gate.filter.write() = Some(filter);
    }

    pub fn refuse_inbound(&self) {
        self.set_inbound_filter(|_| false);
    }

    pub async fn connect(&self, remote: SocketAddr) -> io::Result<UtpStream> {
        self.connect_timeout(remote, DEFAULT_CONNECT_TIMEOUT).await
    }

    pub async fn connect_timeout(
        &self,
        remote: SocketAddr,
        timeout: Duration,
    ) -> io::Result<UtpStream> {
        let remote = crate::net::canonical_addr(remote);
        let proxied = matches!(*self.outbound.read(), OutboundRoute::Proxy(_));
        let socket = match (remote.is_ipv6(), self.local_addr.is_ipv6()) {
            _ if proxied => self,
            (true, false) => self.v6.get().map(Arc::as_ref).ok_or_else(family_mismatch)?,
            (false, true) => return Err(family_mismatch()),
            _ => self,
        };
        socket.dial(remote, timeout).await
    }

    fn register(
        &self,
        remote: SocketAddr,
        is_proxied: bool,
    ) -> io::Result<(ConnKey, ConnectionToken, mpsc::Receiver<Packet>)> {
        let mut entries = self.registry.lock();
        let mut id: u16 = rand::rng().random();
        let mut tries = 0;
        while entries.contains_key(&(remote, id))
            || (is_proxied
                && entries
                    .iter()
                    .any(|(key, entry)| entry.is_proxied && key.1 == id))
        {
            id = id.wrapping_add(1);
            tries += 1;
            if tries > 64 {
                return Err(io::Error::new(
                    io::ErrorKind::AddrInUse,
                    "no free utp connection id for peer",
                ));
            }
        }
        let (registration, incoming) = Registration::new(is_proxied);
        let token = registration.token.clone();
        entries.insert((remote, id), registration);
        Ok(((remote, id), token, incoming))
    }

    async fn dial(&self, remote: SocketAddr, timeout: Duration) -> io::Result<UtpStream> {
        let reconfigure_guard = self.reconfigure_lock.lock().await;
        let route = self.outbound.read().clone();
        let uses_proxy = matches!(route, OutboundRoute::Proxy(_));

        let (key, token, incoming) = self.register(remote, uses_proxy)?;
        let send_id = key.1.wrapping_add(1);

        let transport = match route {
            OutboundRoute::Direct => DatagramTransport::Direct(self.sender.clone()),
            OutboundRoute::Proxy(proxy) => DatagramTransport::Proxy(proxy),
            OutboundRoute::Blocked { error, bypass } => {
                if bypass.matches_host_port(&remote.ip().to_string(), Some(remote.port())) {
                    DatagramTransport::Direct(self.sender.clone())
                } else {
                    self.registry.remove(key, &token);
                    return Err(io::Error::new(io::ErrorKind::Unsupported, error));
                }
            }
        };

        let (done_tx, done_rx) = oneshot::channel();
        let shared = driver::Shared::new(ConnState::initiator(remote, send_id));
        let driver = Driver {
            transport,
            remote,
            registry: self.registry.clone(),
            key,
            token: token.clone(),
        };
        tokio::spawn(driver.run(shared.clone(), incoming, Role::Initiator(done_tx)));
        drop(reconfigure_guard);

        let mut abandon = AbandonedDial {
            socket: self,
            shared: &shared,
            key,
            token: &token,
            armed: true,
        };
        let outcome = tokio::time::timeout(timeout, done_rx).await;
        abandon.armed = outcome.is_err();
        drop(abandon);
        match outcome {
            Ok(Ok(Ok(()))) => Ok(UtpStream::new(shared)),
            Ok(Ok(Err(e))) => Err(e),
            Ok(Err(_)) => Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "utp driver exited before handshake",
            )),
            Err(_) => Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "utp connect timed out",
            )),
        }
    }

    pub async fn accept(&self) -> io::Result<UtpStream> {
        let mut rx = self.accept_rx.lock().await;
        rx.recv()
            .await
            .ok_or_else(|| io::Error::new(io::ErrorKind::BrokenPipe, "utp socket closed"))
    }

    pub fn shutdown(&self) {
        if let Some(v6) = self.v6.get() {
            v6.shutdown();
        }
        if let Some(handle) = self.router_handle.lock().take() {
            handle.abort();
        }
        if let Some(handle) = self.proxy_router_handle.lock().take() {
            handle.abort();
        }
        self.registry.lock().clear();
    }
}

impl Drop for UtpSocket {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests;
