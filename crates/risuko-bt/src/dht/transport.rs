use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use risuko_http::{ProxyAssociation, ProxyConnector, ProxyDatagramSource};
use risuko_util::sync::Mutex;
use tokio::net::UdpSocket;
use tokio::sync::oneshot;

use super::krpc::{note_reported_ip, random_transaction_id};
use super::limiter::{malformed_query_reply, InboundLimiter};
use super::query::proxy_host_allowed;
use super::server::{build_query_response, InboundDhtState};
use super::{Dht, DhtTarget};
use crate::bencode::{decode_all_external, DecodeLimits, Value};
use crate::external_ip::ExternalIp;

#[cfg(test)]
mod tests;

const V6_RETRY_AFTER: Duration = Duration::from_secs(120);
const MAX_KRPC_DATAGRAM: usize = 16 * 1024;
const KRPC_DECODE_LIMITS: DecodeLimits = DecodeLimits::new(MAX_KRPC_DATAGRAM, 16, 1024);
const MAX_RECV_PAUSE: Duration = Duration::from_secs(1);

pub(super) enum Link {
    Direct {
        v4: Arc<UdpSocket>,
        v6: Option<Arc<UdpSocket>>,
    },
    Proxied(Arc<ProxyAssociation>),
}

impl Link {
    pub(super) async fn open(
        proxy: Option<ProxyConnector>,
        port: Option<u16>,
    ) -> std::io::Result<Self> {
        let Some(connector) = proxy else {
            let (v4, v6) = bind_direct_sockets(port).await?;
            return Ok(Self::Direct { v4, v6 });
        };
        let has_bypass = connector
            .udp_no_proxy()
            .is_some_and(|matcher| !matcher.is_empty());
        let datagram = if has_bypass {
            connector.bind_udp_with_bypass().await
        } else {
            connector.bind_udp().await
        }
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::Unsupported, error.to_string()))?;
        Ok(Self::Proxied(Arc::new(ProxyAssociation::new(
            connector, has_bypass, datagram,
        ))))
    }

    pub(super) fn is_proxied(&self) -> bool {
        matches!(self, Self::Proxied(_))
    }

    pub(super) fn socket(&self, v6: bool) -> Option<&Arc<UdpSocket>> {
        match self {
            Self::Direct { v4, .. } if !v6 => Some(v4),
            Self::Direct { v6, .. } => v6.as_ref(),
            Self::Proxied(_) => None,
        }
    }
}

async fn bind_direct_sockets(
    port: Option<u16>,
) -> std::io::Result<(Arc<UdpSocket>, Option<Arc<UdpSocket>>)> {
    let wanted = port.filter(|port| *port != 0);
    let ports = match wanted {
        Some(port) => vec![port, 0],
        None => vec![0],
    };
    let v4 = crate::net::bind_first_available("dht: udp", &ports, |port| {
        UdpSocket::bind((Ipv4Addr::UNSPECIFIED, port))
    })
    .await?;
    let v6 = crate::net::bind_first_available("dht: udp6", &ports, |port| async move {
        crate::net::bind_udp_v6_only(port)
    })
    .await
    .map(Arc::new)
    .inspect_err(|error| tracing::debug!("dht: no ipv6 socket: {error}"))
    .ok();
    Ok((Arc::new(v4), v6))
}

pub(super) struct PendingEntry {
    tx: oneshot::Sender<KrpcResponse>,
    target: DhtTarget,
    resolved_addrs: Option<Vec<SocketAddr>>,
}

impl PendingEntry {
    fn is_answered_by(&self, from: SocketAddr) -> bool {
        match &self.resolved_addrs {
            Some(addresses) => addresses.contains(&from),
            None => dht_targets_match(&self.target, &DhtTarget::Addr(from)),
        }
    }
}

#[derive(Clone, Default)]
pub(super) struct Pending(Arc<Mutex<HashMap<Vec<u8>, PendingEntry>>>);

impl Pending {
    pub(super) fn register(
        &self,
        target: DhtTarget,
        resolved_addrs: Option<Vec<SocketAddr>>,
    ) -> (Vec<u8>, oneshot::Receiver<KrpcResponse>, PendingGuard) {
        let (tx, rx) = oneshot::channel();
        let mut entries = self.0.lock();
        let mut txn = random_transaction_id().to_vec();
        while entries.contains_key(&txn) {
            txn = random_transaction_id().to_vec();
        }
        entries.insert(
            txn.clone(),
            PendingEntry {
                tx,
                target,
                resolved_addrs,
            },
        );
        let guard = PendingGuard {
            pending: self.clone(),
            txn: txn.clone(),
        };
        (txn, rx, guard)
    }

    fn take_if(
        &self,
        txn: &[u8],
        is_match: impl FnOnce(&PendingEntry) -> bool,
    ) -> Option<PendingEntry> {
        let mut entries = self.0.lock();
        if !entries.get(txn).is_some_and(is_match) {
            return None;
        }
        entries.remove(txn)
    }
}

pub(super) struct PendingGuard {
    pending: Pending,
    txn: Vec<u8>,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        self.pending.0.lock().remove(&self.txn);
    }
}

pub(super) struct KrpcResponse {
    pub(super) from: DhtTarget,
    pub(super) body: Value,
}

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

impl Dht {
    pub(super) async fn send_target(
        &self,
        packet: &[u8],
        target: &DhtTarget,
    ) -> std::io::Result<()> {
        use std::io::{Error, ErrorKind};
        if !self.is_running() {
            return Err(Error::new(
                ErrorKind::BrokenPipe,
                "DHT runtime was reconfigured",
            ));
        }
        match (&self.link, target) {
            (Link::Proxied(proxy), DhtTarget::Addr(addr)) => {
                proxy.send_to(packet, *addr).await.map_err(Error::other)?;
            }
            (Link::Proxied(proxy), DhtTarget::Host(host, port)) => {
                if !proxy_host_allowed(host) {
                    return Err(Error::new(
                        ErrorKind::PermissionDenied,
                        format!("host {host} is not a public DHT router"),
                    ));
                }
                proxy
                    .send_to_host(packet, host, *port)
                    .await
                    .map_err(Error::other)?;
            }
            (Link::Direct { v4, .. }, DhtTarget::Addr(addr @ SocketAddr::V4(_))) => {
                v4.send_to(packet, addr).await?;
            }
            (Link::Direct { v6: Some(v6), .. }, DhtTarget::Addr(addr)) => {
                let sent = v6.send_to(packet, addr).await;
                self.note_v6_send(&sent);
                sent?;
            }
            (Link::Direct { .. }, _) => {
                return Err(Error::new(
                    ErrorKind::AddrNotAvailable,
                    "no DHT socket for this target",
                ));
            }
        }
        Ok(())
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
        match &self.link {
            Link::Proxied(_) => true,
            Link::Direct { v6: None, .. } => false,
            Link::Direct { .. } => self
                .v6_unreachable_since
                .lock()
                .is_none_or(|since| since.elapsed() >= V6_RETRY_AFTER),
        }
    }
}

// Windows reports ICMP port-unreachable as recv errors, none of which end the socket
async fn pause_after_errors(errors: u32) {
    if errors > 8 {
        let pause = Duration::from_millis(10) * (1 << (errors - 9).min(7));
        tokio::time::sleep(pause.min(MAX_RECV_PAUSE)).await;
    }
}

struct Reply<'a> {
    txn: &'a [u8],
    is_response: bool,
}

fn as_reply(msg: &Value) -> Option<Reply<'_>> {
    let kind = msg.get(b"y")?.as_bytes()?;
    if kind != b"r" && kind != b"e" {
        return None;
    }
    Some(Reply {
        txn: msg.get(b"t")?.as_bytes()?,
        is_response: kind == b"r",
    })
}

pub(super) async fn reader_loop(
    sock: Arc<UdpSocket>,
    pending: Pending,
    server: Arc<InboundDhtState>,
    external: ExternalIp,
) {
    let mut buf = vec![0u8; MAX_KRPC_DATAGRAM];
    let mut limiter = InboundLimiter::new(Instant::now());
    let mut errors = 0u32;
    loop {
        let (n, from) = match sock.recv_from(&mut buf).await {
            Ok(received) => {
                errors = 0;
                received
            }
            Err(error) => {
                tracing::trace!("dht recv error: {error}");
                errors = errors.saturating_add(1);
                pause_after_errors(errors).await;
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
        if msg.get(b"y").and_then(Value::as_bytes) == Some(b"q") {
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
        deliver_reply(&pending, &external, msg, from);
    }
}

fn deliver_reply(pending: &Pending, external: &ExternalIp, msg: Value, from: SocketAddr) -> bool {
    let Some(reply) = as_reply(&msg) else {
        return false;
    };
    let is_response = reply.is_response;
    let Some(entry) = pending.take_if(reply.txn, |entry| entry.is_answered_by(from)) else {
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

pub(super) async fn proxy_reader_loop(sock: Arc<ProxyAssociation>, pending: Pending) {
    let mut buf = vec![0u8; MAX_KRPC_DATAGRAM];
    let mut errors = 0u32;
    loop {
        let (n, source) = match sock.recv_from_target(&mut buf).await {
            Ok(received) => {
                errors = 0;
                received
            }
            Err(error) => {
                tracing::debug!("dht proxy recv error: {error}");
                errors = errors.saturating_add(1);
                pause_after_errors(errors).await;
                continue;
            }
        };
        let Ok(msg) = decode_all_external(&buf[..n], KRPC_DECODE_LIMITS) else {
            continue;
        };
        let Some(reply) = as_reply(&msg) else {
            continue;
        };
        let from = match &source {
            ProxyDatagramSource::Ip(address) => DhtTarget::Addr(*address),
            ProxyDatagramSource::Host(host, port) => DhtTarget::Host(host.clone(), *port),
        };
        let entry = pending.take_if(reply.txn, |entry| match (&entry.target, &source) {
            (DhtTarget::Addr(target), ProxyDatagramSource::Host(..)) => {
                risuko_http::datagram_source_matches(&source, *target)
            }
            (expected, _) => dht_targets_match(expected, &from),
        });
        if let Some(entry) = entry {
            let _ = entry.tx.send(KrpcResponse { from, body: msg });
        }
    }
}
