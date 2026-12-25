use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::Ordering;
use std::sync::Arc;

use tokio::net::TcpListener;
use tokio::sync::mpsc;

use super::Session;
use crate::api::TorrentIdOrHash;
use crate::peer::{KnownInfoHash, PeerCommand, PeerEvent, PeerHandle};
use crate::torrent::TorrentCommand;
use crate::utp::UtpSocket;

impl Session {
    pub(super) fn start_listeners(self: &Arc<Self>, listener: TcpListener, listen_v6: bool) {
        let limits = HandshakeLimits::new();
        let mut tasks = self.tasks.lock();
        let weak = || Arc::downgrade(self);
        tasks.spawn(run_accept_loop(listener, weak(), limits.clone()));
        if let Some(utp) = self.utp.clone() {
            if let Some(utp6) = utp.v6_socket() {
                tasks.spawn(run_utp_accept_loop(utp6, weak(), limits.clone()));
            }
            tasks.spawn(run_utp_accept_loop(utp, weak(), limits.clone()));
        }
        if !listen_v6 {
            return;
        }
        let addr: SocketAddr = (std::net::Ipv6Addr::UNSPECIFIED, self.listen_port).into();
        match bind_v6_listener(addr).and_then(TcpListener::from_std) {
            Ok(listener) => {
                tracing::info!("session v6 listening on port {}", self.listen_port);
                tasks.spawn(run_accept_loop(listener, weak(), limits));
                self.v6_listening.store(true, Ordering::Relaxed);
            }
            Err(e) => tracing::warn!("session v6 bind failed: {e}"),
        }
    }

    pub(super) async fn utp_for_route(
        &self,
        proxy: Option<risuko_http::ProxyConnector>,
        task_override: bool,
    ) -> Option<Arc<crate::utp::UtpSocket>> {
        if !task_override {
            return self.utp_socket();
        }
        match crate::utp::UtpSocket::bind_with_proxy(SocketAddr::from(([0, 0, 0, 0], 0)), proxy)
            .await
        {
            Ok(socket) => {
                socket.refuse_inbound();
                Some(socket)
            }
            Err(error) => {
                tracing::warn!("task µTP route unavailable: {error}");
                None
            }
        }
    }

    pub(super) fn admits_inbound(&self, ip: IpAddr) -> bool {
        !self.blocklist.read().contains(ip) && !self.conn_budget.is_full()
    }

    async fn route_inbound_peer(
        self: &Arc<Self>,
        addr: SocketAddr,
        mut handle: PeerHandle,
        mut event_rx: mpsc::Receiver<PeerEvent>,
    ) {
        let Some(bind) = handle.bind.take() else {
            handle.io_abort.abort();
            return;
        };
        let Some(first) = event_rx.recv().await else {
            return;
        };
        let (info_hash, reserved, peer_id, encrypted, utp) = match &first {
            PeerEvent::Handshook {
                info_hash,
                reserved,
                peer_id,
                encrypted,
                utp,
            } => (*info_hash, *reserved, *peer_id, *encrypted, *utp),
            _ => return,
        };
        let torrent = self
            .admits_inbound(addr.ip())
            .then(|| self.get(TorrentIdOrHash::Hash(info_hash)))
            .flatten();
        let Some(t) = torrent else {
            handle.io_abort.abort();
            let _ = handle.tx.try_send(PeerCommand::Disconnect);
            return;
        };
        handle.gate.set(t.limits.down.clone());
        let _ = t
            .cmd_tx()
            .send(TorrentCommand::AddInboundPeer(
                crate::torrent::InboundPeer {
                    addr,
                    cmd_tx: handle.tx,
                    piece_tx: handle.piece_tx,
                    bind,
                    reserved,
                    peer_id,
                    io_abort: handle.io_abort,
                    encrypted,
                    utp,
                },
            ))
            .await;
    }
}

pub(super) async fn bind_utp(
    local_port: u16,
    listen_v6: bool,
    proxy: Option<risuko_http::ProxyConnector>,
) -> Option<Arc<UtpSocket>> {
    let utp4 = bind_utp_v4(local_port, proxy.clone()).await;
    let utp4_port = utp4.as_ref().map(|socket| socket.local_addr().port());
    let utp6 = if listen_v6 {
        bind_utp_v6(local_port, utp4_port, proxy).await
    } else {
        None
    };
    match (utp4, utp6) {
        (Some(v4), Some(v6)) => {
            v4.attach_v6(v6);
            Some(v4)
        }
        (v4, v6) => v4.or(v6),
    }
}

async fn bind_utp_v4(
    local_port: u16,
    proxy: Option<risuko_http::ProxyConnector>,
) -> Option<Arc<UtpSocket>> {
    for port in [local_port, 0] {
        let addr = SocketAddr::from(([0, 0, 0, 0], port));
        match UtpSocket::bind_with_proxy(addr, proxy.clone()).await {
            Ok(socket) => {
                tracing::info!("µTP listening on udp/{}", socket.local_addr().port());
                return Some(socket);
            }
            Err(e) if port != 0 => {
                tracing::warn!("µTP: bind udp/{port} failed ({e}); trying ephemeral")
            }
            Err(e) => tracing::warn!("µTP: disabled (bind failed: {e})"),
        }
    }
    None
}

pub(super) async fn bind_utp_v6(
    local_port: u16,
    utp4_port: Option<u16>,
    proxy: Option<risuko_http::ProxyConnector>,
) -> Option<Arc<crate::utp::UtpSocket>> {
    let mut ports = vec![local_port];
    ports.extend(utp4_port.filter(|port| *port != local_port));
    ports.push(0);
    let bound = match crate::net::bind_first_available("µTP v6: udp6", &ports, |port| {
        crate::utp::UtpSocket::bind_v6_only_with_proxy(port, proxy.clone())
    })
    .await
    {
        Ok(socket) => socket,
        Err(e) => {
            tracing::debug!("µTP v6: disabled (bind failed: {e})");
            return None;
        }
    };
    tracing::info!("µTP listening on udp6/{}", bound.local_addr().port());
    Some(bound)
}

fn bind_v6_listener(addr: SocketAddr) -> std::io::Result<std::net::TcpListener> {
    use socket2::{Domain, Protocol, Socket, Type};
    let sock = Socket::new(Domain::IPV6, Type::STREAM, Some(Protocol::TCP))?;
    sock.set_only_v6(true)?;
    // SO_REUSEADDR on Windows permits port hijacking, so skip it
    #[cfg(not(target_os = "windows"))]
    sock.set_reuse_address(true)?;
    sock.set_nonblocking(true)?;
    sock.bind(&addr.into())?;
    sock.listen(128)?;
    Ok(sock.into())
}

fn known_infohashes(s: &Session) -> Vec<KnownInfoHash> {
    s.inner
        .lock()
        .torrents
        .values()
        .flat_map(|handle| {
            let meta = handle.metadata.load();
            let advertise_dht = meta.as_ref().is_none_or(|meta| !meta.info.private);
            let mut hashes = vec![handle.info_hash];
            if let Some(meta) = meta.as_ref() {
                for hash in meta.announce_infohashes() {
                    if !hashes.contains(&hash) {
                        hashes.push(hash);
                    }
                }
            }
            let serves_v2 = handle.advertise_v2.load(Ordering::Relaxed);
            let v1_hash = meta.as_ref().and_then(|meta| meta.info_hashes().v1);
            hashes.into_iter().map(move |info_hash| KnownInfoHash {
                info_hash,
                advertise_v2: serves_v2 && Some(info_hash) != v1_hash,
                advertise_dht,
                ext_handshake_builder: Some(handle.ext_handshake_builder.clone()),
            })
        })
        .collect()
}

const MAX_INBOUND_HANDSHAKES: usize = 256;
pub(super) const MAX_INBOUND_HANDSHAKES_PER_IP: usize = 8;
const INBOUND_HANDSHAKE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

#[derive(Clone)]
pub(super) struct HandshakeLimits {
    pub(super) slots: Arc<crate::utp::slots::IpSlots>,
    pub(super) timeout: std::time::Duration,
}

impl HandshakeLimits {
    pub(super) fn new() -> Self {
        Self {
            slots: crate::utp::slots::IpSlots::new(
                MAX_INBOUND_HANDSHAKES,
                MAX_INBOUND_HANDSHAKES_PER_IP,
            ),
            timeout: INBOUND_HANDSHAKE_TIMEOUT,
        }
    }
}

pub(super) async fn within_handshake_deadline<T>(
    timeout: std::time::Duration,
    handshake: impl std::future::Future<Output = std::io::Result<T>>,
) -> std::io::Result<T> {
    tokio::time::timeout(timeout, handshake)
        .await
        .unwrap_or_else(|_| {
            Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "inbound handshake deadline",
            ))
        })
}

pub(super) async fn run_accept_loop(
    listener: TcpListener,
    weak: std::sync::Weak<Session>,
    limits: HandshakeLimits,
) {
    loop {
        match listener.accept().await {
            Ok((stream, addr)) => {
                let _ = stream.set_nodelay(true);
                let Some(s) = weak.upgrade() else {
                    return;
                };
                if !s.admits_inbound(addr.ip()) {
                    continue;
                }
                let Some(slot) = limits.slots.try_acquire(addr.ip()) else {
                    continue;
                };
                let deadline = limits.timeout;
                tokio::spawn(async move {
                    let allowed = known_infohashes(&s);
                    let policy = s.opts.encryption;
                    let res = within_handshake_deadline(
                        deadline,
                        crate::peer::accept_deferred(stream, s.peer_id, allowed, deadline, policy),
                    )
                    .await;
                    drop(slot);
                    match res {
                        Ok((handle, rx)) => {
                            s.route_inbound_peer(addr, handle, rx).await;
                        }
                        Err(e) => {
                            tracing::debug!("inbound peer handshake failed: {e}")
                        }
                    }
                });
            }
            Err(e) => {
                if crate::conn_budget::is_fd_exhaustion(&e) {
                    tracing::warn!("accept backing off, out of file descriptors: {e}");
                } else {
                    tracing::debug!("accept failed: {e}");
                }
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
    }
}

pub(super) async fn run_utp_accept_loop(
    utp: Arc<crate::utp::UtpSocket>,
    weak: std::sync::Weak<Session>,
    limits: HandshakeLimits,
) {
    loop {
        let stream = match utp.accept().await {
            Ok(s) => s,
            Err(_) => return,
        };
        let Some(s) = weak.upgrade() else {
            stream.abort();
            return;
        };
        let addr = stream.peer_addr();
        if !s.admits_inbound(addr.ip()) {
            stream.abort();
            continue;
        }
        let Some(slot) = limits.slots.try_acquire(addr.ip()) else {
            stream.abort();
            continue;
        };
        let allowed = known_infohashes(&s);
        if allowed.is_empty() {
            stream.abort();
            continue;
        }
        let deadline = limits.timeout;
        let abort_arm = stream.arm_abort_on_drop();
        tokio::spawn(async move {
            let res = within_handshake_deadline(
                deadline,
                crate::peer::accept_utp_deferred(
                    stream,
                    s.peer_id,
                    allowed,
                    deadline,
                    s.opts.encryption,
                ),
            )
            .await;
            drop(slot);
            match res {
                Ok((handle, rx)) => {
                    abort_arm.disarm();
                    s.route_inbound_peer(addr, handle, rx).await;
                }
                Err(e) => {
                    tracing::debug!("inbound µTP peer handshake failed: {e}");
                }
            }
        });
    }
}
