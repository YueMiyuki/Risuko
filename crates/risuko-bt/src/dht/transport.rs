use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use risuko_http::{ProxyAssociation, ProxyDatagramSource};
use risuko_util::sync::Mutex;
use tokio::net::{lookup_host, UdpSocket};
use tokio::sync::oneshot;

use super::krpc::{note_reported_ip, random_transaction_id};
use super::lookup::proxy_host_allowed;
use super::server::{build_query_response, malformed_query_reply, InboundDhtState, InboundLimiter};
use super::table::public_dht_endpoint;
use super::{Dht, DhtTarget};
use crate::bencode::{decode_all_external, DecodeLimits, Value};
use crate::external_ip::ExternalIp;

#[cfg(test)]
mod tests;

const V6_RETRY_AFTER: Duration = Duration::from_secs(120);
const MAX_KRPC_DATAGRAM: usize = 16 * 1024;
const KRPC_DECODE_LIMITS: DecodeLimits = DecodeLimits::new(MAX_KRPC_DATAGRAM, 16, 1024);

fn dht_targets_match(expected: &DhtTarget, actual: &DhtTarget) -> bool {
    match (expected, actual) {
        (DhtTarget::Addr(expected), DhtTarget::Addr(actual)) => expected == actual,
        (
            DhtTarget::Host(expected_host, expected_port),
            DhtTarget::Host(actual_host, actual_port),
        ) => expected_port == actual_port && expected_host.eq_ignore_ascii_case(actual_host),
        (DhtTarget::Host(..), DhtTarget::Addr(..)) => true,
        _ => false,
    }
}

pub(super) type PendingMap = std::collections::HashMap<Vec<u8>, PendingEntry>;

#[derive(Clone)]
struct PendingToken(Arc<()>);

impl PendingToken {
    fn new() -> Self {
        Self(Arc::new(()))
    }

    fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

pub(super) struct PendingEntry {
    tx: oneshot::Sender<KrpcResponse>,
    target: DhtTarget,
    resolved_addrs: Option<Vec<SocketAddr>>,
    token: PendingToken,
}

pub(super) struct PendingGuard {
    pending: Arc<Mutex<PendingMap>>,
    txn: Vec<u8>,
    token: PendingToken,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        let mut pending = self.pending.lock();
        let should_remove = pending
            .get(&self.txn)
            .is_some_and(|entry| entry.token.matches(&self.token));
        if should_remove {
            pending.remove(&self.txn);
        }
    }
}

pub(super) struct KrpcResponse {
    pub(super) from: DhtTarget,
    pub(super) body: Value,
}

impl Dht {
    async fn send_packet(&self, packet: &[u8], target: SocketAddr) -> std::io::Result<usize> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "DHT runtime was reconfigured",
            ));
        }
        if let Some(proxy) = &self.proxy_datagram {
            return proxy
                .send_to(packet, target)
                .await
                .map_err(|error| std::io::Error::other(error.to_string()));
        }
        self.send_direct(packet, target).await
    }

    async fn send_direct(&self, packet: &[u8], target: SocketAddr) -> std::io::Result<usize> {
        match target {
            SocketAddr::V4(_) => {
                self.sock
                    .as_ref()
                    .ok_or_else(|| std::io::Error::other("DHT IPv4 socket unavailable"))?
                    .send_to(packet, target)
                    .await
            }
            SocketAddr::V6(_) => match &self.sock6 {
                Some(socket) => {
                    let result = socket.send_to(packet, target).await;
                    self.note_v6_send(&result);
                    result
                }
                None => Err(std::io::Error::new(
                    std::io::ErrorKind::AddrNotAvailable,
                    "IPv6 DHT socket unavailable",
                )),
            },
        }
    }

    fn note_v6_send(&self, result: &std::io::Result<usize>) {
        use std::io::ErrorKind::{AddrNotAvailable, HostUnreachable, NetworkUnreachable};
        match result {
            Ok(_) => *self.v6_unreachable_since.lock() = None,
            Err(e)
                if matches!(
                    e.kind(),
                    NetworkUnreachable | HostUnreachable | AddrNotAvailable
                ) =>
            {
                *self.v6_unreachable_since.lock() = Some(Instant::now());
            }
            Err(_) => {}
        }
    }

    pub(super) fn ipv6_usable(&self) -> bool {
        if self.proxy_datagram.is_some() {
            return true;
        }
        if self.sock6.is_none() {
            return false;
        }
        match *self.v6_unreachable_since.lock() {
            Some(since) => since.elapsed() >= V6_RETRY_AFTER,
            None => true,
        }
    }

    async fn send_packet_host(
        &self,
        packet: &[u8],
        host: &str,
        port: u16,
    ) -> std::io::Result<usize> {
        if self.shutdown.load(Ordering::Acquire) {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "DHT runtime was reconfigured",
            ));
        }
        if let Some(proxy) = &self.proxy_datagram {
            if !proxy_host_allowed(host) {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::PermissionDenied,
                    format!("host {host} is not a public DHT router"),
                ));
            }
            return proxy
                .send_to_host(packet, host, port)
                .await
                .map_err(|error| std::io::Error::other(error.to_string()));
        }
        let targets = lookup_host((host, port))
            .await?
            .filter(|target| public_dht_endpoint(*target))
            .collect::<Vec<_>>();
        if targets.is_empty() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("no public addresses for {host}"),
            ));
        }

        let mut last_error = None;
        for target in targets {
            match self.send_direct(packet, target).await {
                Ok(n) => return Ok(n),
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("no addresses for {host}"),
            )
        }))
    }

    pub(super) async fn send_target(
        &self,
        packet: &[u8],
        target: &DhtTarget,
    ) -> std::io::Result<usize> {
        match target {
            DhtTarget::Addr(addr) => self.send_packet(packet, *addr).await,
            DhtTarget::Host(host, port) => self.send_packet_host(packet, host, *port).await,
        }
    }

    pub(super) fn register_transaction(
        &self,
        target: DhtTarget,
        resolved_addrs: Option<Vec<SocketAddr>>,
    ) -> (Vec<u8>, oneshot::Receiver<KrpcResponse>, PendingGuard) {
        let (tx, rx) = oneshot::channel();
        let mut map = self.pending.lock();
        let mut txn = random_transaction_id().to_vec();
        while map.contains_key(&txn) {
            txn = random_transaction_id().to_vec();
        }
        let token = PendingToken::new();
        map.insert(
            txn.clone(),
            PendingEntry {
                tx,
                target,
                resolved_addrs,
                token: token.clone(),
            },
        );
        let guard = PendingGuard {
            pending: self.pending.clone(),
            txn: txn.clone(),
            token,
        };
        (txn, rx, guard)
    }
}

pub(super) async fn bind_direct_sockets(
    port: Option<u16>,
) -> std::io::Result<(Arc<UdpSocket>, Option<Arc<UdpSocket>>)> {
    let wanted = port.filter(|port| *port != 0);
    let sock = match wanted {
        Some(port) => match UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port)).await {
            Ok(sock) => sock,
            Err(error) => {
                tracing::warn!("dht: udp/{port} unavailable ({error}); using a random port");
                UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?
            }
        },
        None => UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?,
    };
    let ports: &[u16] = match wanted {
        Some(port) => &[port, 0],
        None => &[0],
    };
    let sock6 = match crate::net::bind_first_available("dht: udp6", ports, |port| async move {
        crate::net::bind_udp_v6_only(port)
    })
    .await
    {
        Ok(sock6) => Some(Arc::new(sock6)),
        Err(error) => {
            tracing::debug!("dht: no ipv6 socket: {error}");
            None
        }
    };
    Ok((Arc::new(sock), sock6))
}

pub(super) async fn reader_loop(
    sock: Arc<UdpSocket>,
    pending: Arc<Mutex<PendingMap>>,
    server: Arc<InboundDhtState>,
    external: ExternalIp,
) {
    let mut buf = vec![0u8; MAX_KRPC_DATAGRAM];
    let mut limiter = InboundLimiter::new(Instant::now());
    let mut errors = 0u32;
    loop {
        let (n, from) = match sock.recv_from(&mut buf).await {
            Ok(x) => {
                errors = 0;
                x
            }
            Err(e) => {
                // Windows reports ICMP port-unreachable as recv errors, none of which end the socket
                tracing::trace!("dht recv error: {e}");
                errors += 1;
                if errors > 8 {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                continue;
            }
        };
        let Ok(msg) = decode_all_external(&buf[..n], KRPC_DECODE_LIMITS) else {
            if let Some(reply) =
                malformed_query_reply(&buf[..n], from.ip(), &mut limiter, Instant::now())
            {
                let _ = sock.send_to(&reply, from).await;
            }
            continue;
        };
        let Some(ty) = msg.get(b"y").and_then(|v| v.as_bytes()) else {
            continue;
        };
        if ty == b"q" {
            if !limiter.allow(from.ip(), Instant::now()) {
                continue;
            }
            if let Some(reply) = build_query_response(&msg, from, &server) {
                if limiter.take_reply_budget(reply.len(), Instant::now()) {
                    let _ = sock.send_to(&reply, from).await;
                }
            }
            continue;
        }
        if ty != b"r" && ty != b"e" {
            continue;
        }
        let Some(tid) = msg.get(b"t").and_then(|v| v.as_bytes()) else {
            continue;
        };
        let is_response = ty == b"r";
        let txn = tid.to_vec();
        deliver_reply(&pending, &external, &txn, is_response, msg, from);
    }
}

fn deliver_reply(
    pending: &Mutex<PendingMap>,
    external: &ExternalIp,
    txn: &[u8],
    is_response: bool,
    msg: Value,
    from: SocketAddr,
) -> bool {
    let answered = {
        let mut guard = pending.lock();
        let matches = guard.get(txn).is_some_and(|entry| {
            entry
                .resolved_addrs
                .as_ref()
                .is_some_and(|addresses| addresses.contains(&from))
                || (entry.resolved_addrs.is_none()
                    && dht_targets_match(&entry.target, &DhtTarget::Addr(from)))
        });
        if matches {
            guard.remove(txn)
        } else {
            None
        }
    };
    let Some(entry) = answered else {
        return false;
    };
    if is_response {
        note_reported_ip(external, &msg, from);
    }
    let _ = entry.tx.send(KrpcResponse {
        from: DhtTarget::Addr(from),
        body: msg,
    });
    true
}

pub(super) async fn proxy_reader_loop(
    sock: Arc<ProxyAssociation>,
    pending: Arc<Mutex<PendingMap>>,
) {
    let mut buf = vec![0u8; MAX_KRPC_DATAGRAM];
    loop {
        let (n, source) = match sock.recv_from_target(&mut buf).await {
            Ok(x) => x,
            Err(error) => {
                tracing::debug!("dht proxy reader stopped: {error}");
                return;
            }
        };
        let from = match &source {
            ProxyDatagramSource::Ip(address) => DhtTarget::Addr(*address),
            ProxyDatagramSource::Host(host, port) => DhtTarget::Host(host.clone(), *port),
        };
        let Ok(msg) = decode_all_external(&buf[..n], KRPC_DECODE_LIMITS) else {
            continue;
        };
        let Some(ty) = msg.get(b"y").and_then(|v| v.as_bytes()) else {
            continue;
        };
        if ty != b"r" && ty != b"e" {
            continue;
        }
        let Some(tid) = msg.get(b"t").and_then(|v| v.as_bytes()) else {
            continue;
        };
        let txn = tid.to_vec();
        let expected = pending.lock().get(&txn).map(|entry| entry.target.clone());
        let matches = match (&expected, &source) {
            (Some(DhtTarget::Addr(target)), ProxyDatagramSource::Host(..)) => {
                risuko_http::datagram_source_matches(&source, *target)
            }
            (Some(expected), _) => dht_targets_match(expected, &from),
            (None, _) => false,
        };
        if matches {
            let mut guard = pending.lock();
            if let Some(entry) = guard.get(&txn) {
                if expected
                    .as_ref()
                    .is_some_and(|target| target == &entry.target)
                {
                    if let Some(entry) = guard.remove(&txn) {
                        let _ = entry.tx.send(KrpcResponse { from, body: msg });
                    }
                }
            }
        }
    }
}
