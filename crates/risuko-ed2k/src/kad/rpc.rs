use std::net::{SocketAddr, SocketAddrV4};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use risuko_http::{ProxyAssociation, ProxyConnector, ProxyDatagramSource};
use risuko_util::sync::Mutex;
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

use super::answer::{self, ReplyBudget};
use super::obfuscation::{self, Crypt};
use super::routing::{is_public_ipv4, KadId, RoutingTable};
use super::wire::*;
use super::{KadError, Timing};

const MORE_PACKETS_WAIT: Duration = Duration::from_millis(250);

pub(super) enum Socket {
    Direct(UdpSocket),
    Proxied(Box<ProxyAssociation>),
}

fn proxy_error(error: impl std::fmt::Display) -> std::io::Error {
    std::io::Error::other(error.to_string())
}

impl Socket {
    pub async fn bind(proxy: Option<ProxyConnector>, addr: SocketAddrV4) -> std::io::Result<Self> {
        let Some(proxy) = proxy else {
            return UdpSocket::bind(addr).await.map(Self::Direct);
        };
        let has_bypass = proxy.udp_no_proxy().is_some_and(|m| !m.is_empty());
        let with_bypass = proxy.supports_udp() || has_bypass;
        let datagram = if with_bypass {
            proxy.bind_udp_with_bypass().await
        } else {
            proxy.bind_udp().await
        }
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::Unsupported, e.to_string()))?;
        Ok(Self::Proxied(Box::new(ProxyAssociation::new(
            proxy,
            with_bypass,
            datagram,
        ))))
    }

    // a proxied socket has no port of its own to tell anybody
    pub fn bound_port(&self) -> Option<std::io::Result<u16>> {
        match self {
            Self::Direct(socket) => Some(socket.local_addr().map(|a| a.port())),
            Self::Proxied(_) => None,
        }
    }

    async fn send_to(&self, payload: &[u8], target: SocketAddrV4) -> std::io::Result<usize> {
        let target = SocketAddr::V4(target);
        match self {
            Self::Direct(socket) => socket.send_to(payload, target).await,
            Self::Proxied(socket) => socket.send_to(payload, target).await.map_err(proxy_error),
        }
    }

    async fn recv_from(&self, buffer: &mut [u8]) -> std::io::Result<(usize, ProxyDatagramSource)> {
        match self {
            Self::Direct(socket) => socket
                .recv_from(buffer)
                .await
                .map(|(length, source)| (length, ProxyDatagramSource::Ip(source))),
            Self::Proxied(socket) => socket.recv_from_target(buffer).await.map_err(proxy_error),
        }
    }
}

// the reply a request waits for
#[derive(Clone, Copy)]
pub(super) enum Expect {
    Bootstrap,
    Hello,
    Routing { target: KadId, max_contacts: usize },
    Sources(KadId),
    Published(KadId),
    Pong,
}

impl Expect {
    pub fn matches(self, packet: &KadPacket) -> bool {
        let payload = &packet.payload;
        match self {
            Self::Bootstrap => packet.opcode == OP_BOOTSTRAP_RES,
            Self::Hello => packet.opcode == OP_HELLO_RES,
            Self::Pong => packet.opcode == OP_PONG && parse_pong(payload).is_ok(),
            Self::Routing {
                target,
                max_contacts,
            } => {
                packet.opcode == OP_ROUTING_RES
                    && parse_routing_response(payload, max_contacts)
                        .is_ok_and(|(id, _)| id == target)
            }
            Self::Sources(target) => {
                packet.opcode == OP_SEARCH_RES
                    && parse_source_search_response(payload).is_ok_and(|(id, _)| id == target)
            }
            Self::Published(target) => {
                packet.opcode == OP_PUBLISH_RES
                    && parse_publish_response(payload).is_ok_and(|id| id == target)
            }
        }
    }
}

struct Pending {
    id: u64,
    target: SocketAddr,
    expect: Expect,
    replies: mpsc::Sender<KadPacket>,
}

// takes a request off the list when its caller is done with it or dropped
struct Registration<'a> {
    rpc: &'a Rpc,
    id: u64,
}

impl Drop for Registration<'_> {
    fn drop(&mut self) {
        self.rpc.pending.lock().retain(|entry| entry.id != self.id);
    }
}

// what the node needs to answer others
pub(super) struct Answers {
    pub me: answer::Me,
    pub routing: Weak<Mutex<RoutingTable>>,
    pub allow_private: bool,
}

pub(super) struct Rpc {
    socket: Mutex<Option<Arc<Socket>>>,
    pub crypt: Crypt,
    pending: Mutex<Vec<Pending>>,
    next_id: AtomicU64,
    pub shutdown: CancellationToken,
    pub timing: Timing,
}

impl Rpc {
    pub fn new(socket: Arc<Socket>, crypt: Crypt, timing: Timing) -> Arc<Self> {
        Arc::new(Self {
            socket: Mutex::new(Some(socket)),
            crypt,
            pending: Mutex::new(Vec::new()),
            next_id: AtomicU64::new(1),
            shutdown: CancellationToken::new(),
            timing,
        })
    }

    fn socket(&self) -> Result<Arc<Socket>, KadError> {
        self.socket.lock().clone().ok_or(KadError::Cancelled)
    }

    #[cfg(test)]
    pub fn pending_count(&self) -> usize {
        self.pending.lock().len()
    }

    pub fn close(&self) {
        self.socket.lock().take();
    }

    pub fn is_cancelled(&self, cancel: &CancellationToken) -> bool {
        cancel.is_cancelled() || self.shutdown.is_cancelled()
    }

    // sends without waiting for anything, sealed for a node that reads that
    pub async fn send_sealed(&self, target: SocketAddrV4, packet: &KadPacket) {
        let Some(sealed) = self.crypt.seal_request(target, &packet.encode()) else {
            return;
        };
        if let Ok(socket) = self.socket() {
            let _ = socket.send_to(&sealed, target).await;
        }
    }

    pub async fn request(
        &self,
        target: SocketAddrV4,
        packet: KadPacket,
        expect: Expect,
        cancel: &CancellationToken,
        deadline: Instant,
    ) -> Result<KadPacket, KadError> {
        let mut replies = self
            .collect(target, &packet, expect, 1, cancel, deadline)
            .await?;
        Ok(replies.swap_remove(0))
    }

    // up to `max` reply datagrams, at least one
    pub async fn collect(
        &self,
        target: SocketAddrV4,
        packet: &KadPacket,
        expect: Expect,
        max: usize,
        cancel: &CancellationToken,
        deadline: Instant,
    ) -> Result<Vec<KadPacket>, KadError> {
        let encoded = packet.encode();
        let mut failure = KadError::timed_out("Kad lookup deadline exceeded");
        for attempt in 0..=self.timing.retries {
            if Instant::now() >= deadline {
                break;
            }
            if self.is_cancelled(cancel) {
                return Err(KadError::Cancelled);
            }
            // only the first try is obfuscated, so a node that cannot read it is still reached
            let sealed = match attempt {
                0 => self.crypt.seal_request(target, &encoded),
                _ => None,
            };
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            let (replies, mut receiver) = mpsc::channel(max);
            self.pending.lock().push(Pending {
                id,
                target: SocketAddr::V4(target),
                expect,
                replies,
            });
            let _registration = Registration { rpc: self, id };
            self.socket()?
                .send_to(sealed.as_deref().unwrap_or(&encoded), target)
                .await
                .map_err(KadError::Io)?;

            let mut packets = Vec::new();
            while packets.len() < max {
                let remaining = deadline.saturating_duration_since(Instant::now());
                let wait = match packets.is_empty() {
                    true => self.timing.request_timeout,
                    false => MORE_PACKETS_WAIT,
                }
                .min(remaining);
                if wait.is_zero() {
                    break;
                }
                let reply = tokio::select! {
                    _ = cancel.cancelled() => return Err(KadError::Cancelled),
                    _ = self.shutdown.cancelled() => return Err(KadError::Cancelled),
                    reply = timeout(wait, receiver.recv()) => reply,
                };
                match reply {
                    Ok(Some(packet)) => packets.push(packet),
                    Ok(None) | Err(_) => break,
                }
            }
            if self.is_cancelled(cancel) {
                return Err(KadError::Cancelled);
            }
            if !packets.is_empty() {
                return Ok(packets);
            }
            if sealed.is_some() {
                self.crypt.went_unanswered(target);
            }
            failure = KadError::timed_out("Kad request timed out");
        }
        Err(failure)
    }

    fn deliver(&self, data: &[u8], source: &ProxyDatagramSource) {
        let from_source =
            |entry: &Pending| risuko_http::datagram_source_matches(source, entry.target);
        // a stranger must not make us inflate packets
        if !self.pending.lock().iter().any(from_source) {
            return;
        }
        let Ok(packet) = KadPacket::decode(data) else {
            return;
        };
        for entry in self.pending.lock().iter() {
            if from_source(entry) && entry.expect.matches(&packet) {
                let _ = entry.replies.try_send(packet.clone());
            }
        }
    }

    // reads the socket until shutdown: replies go to their requests, requests are answered
    pub async fn dispatch(self: Arc<Self>, answers: Answers) {
        let Ok(socket) = self.socket() else {
            return;
        };
        let mut buffer = vec![0u8; MAX_DATAGRAM_SIZE];
        let mut consecutive_errors = 0u32;
        let mut budget = ReplyBudget::new(Instant::now());
        loop {
            let received = tokio::select! {
                _ = self.shutdown.cancelled() => break,
                result = socket.recv_from(&mut buffer) => result,
            };
            let (length, source) = match received {
                Ok(received) => received,
                Err(error) => {
                    // transient errors, like a refused port showing up as a reset, must not end Kad
                    tracing::debug!("[ed2k-kad] recv_from failed: {error}");
                    consecutive_errors += 1;
                    if consecutive_errors > 8 {
                        tokio::select! {
                            _ = self.shutdown.cancelled() => break,
                            _ = sleep(Duration::from_millis(100)) => {}
                        }
                    }
                    continue;
                }
            };
            consecutive_errors = 0;
            let from = match source {
                ProxyDatagramSource::Ip(SocketAddr::V4(from)) => Some(from),
                _ => None,
            };
            let datagram = &buffer[..length];
            let opened = match obfuscation::is_plain(datagram) {
                true => None,
                false => match from.and_then(|from| self.crypt.open(datagram, from)) {
                    Some(opened) => Some(opened),
                    None => continue,
                },
            };
            let data = opened.as_ref().map_or(datagram, |o| &o.payload[..]);
            if !data
                .get(1)
                .is_some_and(|&opcode| answer::is_request(opcode))
            {
                self.deliver(data, &source);
                continue;
            }
            let (Some(asker), Ok(packet)) = (from, KadPacket::decode(data)) else {
                continue;
            };
            let may_answer = answers.allow_private || is_public_ipv4(*asker.ip());
            let bootstrap = packet.opcode == OP_BOOTSTRAP_REQ;
            if asker.port() == 0
                || !may_answer
                || !budget.allow(*asker.ip(), bootstrap, Instant::now())
            {
                continue;
            }
            let Some(routing) = answers.routing.upgrade() else {
                continue;
            };
            let reply = answer::answer(&packet, asker, &answers.me, &routing.lock());
            if let Some(reply) = reply {
                let plain = reply.encode();
                let wire = match opened.map(|o| o.sender_key) {
                    Some(key) if key != 0 => self.crypt.seal_reply(asker, &plain, key),
                    _ => plain,
                };
                let _ = socket.send_to(&wire, asker).await;
            }
        }
        self.pending.lock().clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::Ipv4Addr;

    #[test]
    fn an_oversized_routing_reply_does_not_answer_a_lookup() {
        let target = [1; 16];
        let contact = KadWireContact {
            id: [2; 16],
            ip: Ipv4Addr::new(8, 8, 8, 8),
            udp_port: 4672,
            tcp_port: 4662,
            version: 8,
        };
        let reply = build_routing_response(&target, &vec![contact; 3]);
        let expect = |max_contacts| Expect::Routing {
            target,
            max_contacts,
        };
        assert!(!expect(2).matches(&reply));
        assert!(expect(32).matches(&reply));
    }
}
