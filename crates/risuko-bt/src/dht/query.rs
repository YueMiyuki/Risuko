use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::net::lookup_host;

use super::address::{public_dht_endpoint, public_ip};
use super::krpc::{build_get_peers, build_ping, parse_get_peers_response, want_families, GetPeers};
use super::{Dht, DhtTarget, CROSS_FAMILY_MIN_NODES};
use crate::bencode::Value;
use crate::core::Id20;

const QUERY_TIMEOUT: Duration = Duration::from_secs(4);
const PORT_PING_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_PORT_PINGED: usize = 1024;
const MAX_ROUTER_ADDRS: usize = 256;

impl Dht {
    // Without a proxy a router name is resolved here, and only public addresses are used
    async fn resolve_router(&self, host: &str, port: u16) -> Option<Vec<SocketAddr>> {
        let addresses: Vec<SocketAddr> =
            tokio::time::timeout(QUERY_TIMEOUT, lookup_host((host, port)))
                .await
                .ok()?
                .ok()?
                .filter(|address| public_dht_endpoint(*address))
                .filter(|address| match address {
                    SocketAddr::V4(_) => true,
                    SocketAddr::V6(_) => self.ipv6_usable(),
                })
                .collect();
        if addresses.is_empty() {
            return None;
        }
        let mut routers = self.router_addrs.lock();
        if routers.len() + addresses.len() <= MAX_ROUTER_ADDRS {
            routers.extend(addresses.iter().copied());
        }
        Some(addresses)
    }

    pub(super) async fn query_get_peers(
        self: Arc<Self>,
        target: DhtTarget,
        info_hash: Id20,
    ) -> Option<(DhtTarget, GetPeers)> {
        let via_host = matches!(target, DhtTarget::Host(..));
        let (target, resolved) = match target {
            DhtTarget::Host(host, port) if self.link.is_proxied() => {
                if !proxy_host_allowed(&host) {
                    return None;
                }
                (DhtTarget::Host(host, port), None)
            }
            DhtTarget::Host(host, port) => {
                let addresses = self.resolve_router(&host, port).await?;
                (DhtTarget::Addr(addresses[0]), Some(addresses))
            }
            target => (target, None),
        };
        let (txn, rx, _guard) = self.pending.register(target.clone(), resolved);
        let families = want_families(
            match &target {
                DhtTarget::Addr(addr) => Some(addr.is_ipv6()),
                DhtTarget::Host(..) => None,
            },
            self.ipv6_usable(),
            self.table(false)
                .lock()
                .live_len_up_to(CROSS_FAMILY_MIN_NODES),
            self.table(true)
                .lock()
                .live_len_up_to(CROSS_FAMILY_MIN_NODES),
        );
        let packet = build_get_peers(
            &txn,
            &self.node_id(target.is_v6()),
            &info_hash,
            families,
            self.link.is_proxied(),
        );
        if self.server.is_private(&info_hash) {
            return None;
        }
        self.send_target(&packet, &target).await.ok()?;
        let response = match tokio::time::timeout(QUERY_TIMEOUT, rx).await {
            Ok(response) => response.ok()?,
            Err(_) => {
                if let DhtTarget::Addr(addr) = target {
                    self.record_failure(addr);
                }
                return None;
            }
        };
        if let (true, DhtTarget::Addr(addr)) = (via_host, &response.from) {
            let mut routers = self.router_addrs.lock();
            if routers.len() < MAX_ROUTER_ADDRS {
                routers.insert(*addr);
            }
        }
        let reply = parse_get_peers_response(&response.body)?;
        Some((response.from, reply))
    }

    pub(super) async fn ping_node(
        self: &Arc<Self>,
        target: SocketAddr,
        expected_id: Option<Id20>,
    ) -> bool {
        if self.link.is_proxied() {
            return false;
        }
        let kind = DhtTarget::Addr(target);
        let (txn, rx, _guard) = self.pending.register(kind.clone(), Some(vec![target]));
        let packet = build_ping(&txn, &self.node_id(target.is_ipv6()));
        if self.send_target(&packet, &kind).await.is_err() {
            return false;
        }
        let response = match tokio::time::timeout(QUERY_TIMEOUT, rx).await {
            Ok(Ok(response)) => response,
            Ok(Err(_)) => return false,
            Err(_) => {
                self.record_failure(target);
                return false;
            }
        };
        let id = response
            .body
            .get(b"r")
            .and_then(|value| value.get(b"id"))
            .and_then(Value::as_bytes)
            .and_then(|bytes| Id20::from_slice(bytes).ok());
        let Some(id) = id else {
            return false;
        };
        self.add_routing(id, target);
        expected_id.is_none_or(|expected| expected == id)
    }

    pub fn add_node(self: &Arc<Self>, addr: SocketAddr) {
        if self.link.is_proxied() || !self.is_running() || !public_dht_endpoint(addr) {
            return;
        }
        {
            let now = Instant::now();
            let is_recent = |at: &Instant| now.duration_since(*at) < PORT_PING_TTL;
            let mut pinged = self.port_pinged.lock();
            if pinged.len() >= MAX_PORT_PINGED {
                pinged.retain(|_, at| is_recent(at));
                if pinged.len() >= MAX_PORT_PINGED {
                    return;
                }
            }
            if pinged.get(&addr).is_some_and(is_recent) {
                return;
            }
            pinged.insert(addr, now);
        }
        let this = self.clone();
        tokio::spawn(async move {
            this.ping_node(addr, None).await;
        });
    }
}

pub(super) fn proxy_host_allowed(host: &str) -> bool {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if let Ok(ip) = host.trim_matches(['[', ']']).parse::<IpAddr>() {
        return public_ip(ip);
    }
    if !host.bytes().all(|byte| {
        byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'-' | b'.')
    }) {
        return false;
    }
    let mut labels = host.rsplit('.');
    let tld = labels.next().unwrap_or_default();
    if tld.is_empty()
        || tld.starts_with("0x")
        || tld.bytes().all(|byte| byte.is_ascii_digit())
        || !host.contains('.')
        || labels.any(str::is_empty)
    {
        return false;
    }
    !crate::webseed::has_internal_suffix(&host)
}
