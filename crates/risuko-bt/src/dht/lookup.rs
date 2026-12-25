use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::net::lookup_host;
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use super::krpc::{
    build_announce_peer, build_get_peers_bytes, build_ping_bytes, parse_get_peers_response,
    random_transaction_id, want_families,
};
use super::node_id::node_id_valid;
use super::table::{public_dht_endpoint, public_ip};
use super::{
    target_is_v6, Dht, DhtTarget, CROSS_FAMILY_MIN_NODES, DEFAULT_BOOTSTRAP, K, MAX_ROUND_QUERIES,
};
use crate::bencode::Value;
use crate::core::Id20;

#[cfg(test)]
mod tests;

type GetPeersReply = (
    DhtTarget,
    Option<Id20>,
    Vec<SocketAddr>,
    Vec<(Id20, SocketAddr)>,
    Option<Vec<u8>>,
);

const ALPHA: usize = 3;
const QUERY_TIMEOUT: Duration = Duration::from_secs(4);
const PORT_PING_TTL: Duration = Duration::from_secs(10 * 60);
const MAX_PORT_PINGED: usize = 1024;
const MAX_ROUTER_ADDRS: usize = 256;

fn bootstrap_targets() -> Vec<DhtTarget> {
    DEFAULT_BOOTSTRAP
        .iter()
        .filter_map(|raw| {
            let (host, port) = raw.rsplit_once(':')?;
            let port = port.parse().ok()?;
            Some(DhtTarget::Host(
                host.trim_matches(['[', ']']).to_string(),
                port,
            ))
        })
        .collect()
}

struct LookupCandidate {
    target: DhtTarget,
    verified: bool,
}

fn target_id_verified(id: &Id20, target: &DhtTarget) -> bool {
    matches!(target, DhtTarget::Addr(addr) if node_id_valid(id, addr.ip()))
}

fn next_dispatch(
    shortlist: &BTreeMap<Id20, LookupCandidate>,
    queried: &mut HashSet<DhtTarget>,
) -> Vec<DhtTarget> {
    let (mut window4, mut window6) = (0usize, 0usize);
    let mut window = Vec::new();
    for candidate in shortlist.values() {
        let used = if target_is_v6(&candidate.target) {
            &mut window6
        } else {
            &mut window4
        };
        if *used >= K * 2 {
            continue;
        }
        *used += 1;
        window.push(candidate);
    }
    window.sort_by_key(|candidate| !candidate.verified);
    let mut chosen = Vec::new();
    for candidate in window {
        if queried.insert(candidate.target.clone()) {
            chosen.push(candidate.target.clone());
            if chosen.len() >= ALPHA {
                break;
            }
        }
    }
    chosen
}

#[derive(Clone, Debug)]
struct AnnounceTarget {
    target: DhtTarget,
    token: Vec<u8>,
    verified: bool,
}

type AnnounceTargets = BTreeMap<(Id20, bool), AnnounceTarget>;

fn record_announce_target(
    targets: &mut AnnounceTargets,
    distance: Id20,
    from: DhtTarget,
    token: Vec<u8>,
    verified: bool,
) {
    let v6 = target_is_v6(&from);
    targets.insert(
        (distance, v6),
        AnnounceTarget {
            target: from,
            token,
            verified,
        },
    );
    let same_family: Vec<(Id20, bool)> = targets
        .keys()
        .filter(|(_, family)| *family == v6)
        .copied()
        .collect();
    if same_family.len() > K * 2 {
        if let Some(farthest) = same_family.last() {
            targets.remove(farthest);
        }
    }
}

fn select_announce_targets(targets: AnnounceTargets, allow_v6: bool) -> Vec<(DhtTarget, Vec<u8>)> {
    let (mut v4, mut v6) = (Vec::new(), Vec::new());
    for ((_, is_v6), entry) in targets {
        if !is_v6 {
            v4.push(entry);
        } else if allow_v6 {
            v6.push(entry);
        }
    }
    [v4, v6]
        .into_iter()
        .flat_map(|mut family| {
            family.sort_by_key(|entry| !entry.verified);
            family.into_iter().take(K)
        })
        .map(|entry| (entry.target, entry.token))
        .collect()
}

impl Dht {
    pub fn get_peers_stream(
        self: &Arc<Self>,
        info_hash: Id20,
        budget: Duration,
        announce_port: Option<u16>,
    ) -> mpsc::UnboundedReceiver<SocketAddr> {
        self.get_peers_announced(info_hash, budget, announce_port).0
    }

    pub fn get_peers_announced(
        self: &Arc<Self>,
        info_hash: Id20,
        budget: Duration,
        announce_port: Option<u16>,
    ) -> (mpsc::UnboundedReceiver<SocketAddr>, oneshot::Receiver<bool>) {
        let (tx, rx) = mpsc::unbounded_channel::<SocketAddr>();
        let (done_tx, done_rx) = oneshot::channel();
        if self.server.is_private(&info_hash) {
            return (rx, done_rx);
        }
        let this = self.clone();
        let closed = tx.clone();
        let handle = tokio::spawn(async move {
            tokio::select! {
                finished = tokio::time::timeout(
                    budget,
                    this.iterative_get_peers(info_hash, tx, announce_port),
                ) => {
                    let _ = done_tx.send(finished.unwrap_or(false));
                }
                _ = closed.closed() => {}
            }
        });
        let mut handles = self.lookup_handles.lock();
        handles.retain(|handle| !handle.is_finished());
        if self.shutdown.load(Ordering::Acquire) {
            handle.abort();
        } else {
            handles.push(handle);
        }
        (rx, done_rx)
    }

    async fn iterative_get_peers(
        self: Arc<Self>,
        info_hash: Id20,
        peer_tx: mpsc::UnboundedSender<SocketAddr>,
        announce_port: Option<u16>,
    ) -> bool {
        if self.server.is_private(&info_hash) {
            return false;
        }
        let mut seed_seen = HashSet::new();
        let mut targets: Vec<DhtTarget> = self
            .closest_routing(&info_hash, K * 2)
            .into_iter()
            .map(DhtTarget::Addr)
            .filter(|target| seed_seen.insert(target.clone()))
            .collect();
        let mut used_bootstrap = targets.len() < K;
        if used_bootstrap {
            let hosts = self.bootstrap_hosts.lock().clone();
            targets.extend(
                bootstrap_targets()
                    .into_iter()
                    .chain(hosts)
                    .filter(|target| seed_seen.insert(target.clone())),
            );
        }
        if targets.is_empty() {
            tracing::debug!("dht: no bootstrap nodes available");
            return false;
        }

        let mut shortlist: BTreeMap<Id20, LookupCandidate> = BTreeMap::new();
        let mut queried: HashSet<DhtTarget> = HashSet::new();
        let mut peers_seen: HashSet<SocketAddr> = HashSet::new();
        let mut announce_targets: AnnounceTargets = BTreeMap::new();
        let mut failed: HashSet<DhtTarget> = HashSet::new();

        targets.truncate(MAX_ROUND_QUERIES);
        queried.extend(targets.iter().cloned());

        let mut futs: JoinSet<(DhtTarget, Option<GetPeersReply>)> = JoinSet::new();
        for target in targets {
            if self.server.is_private(&info_hash) {
                return false;
            }
            let this = self.clone();
            futs.spawn(async move {
                let reply = this.query_get_peers(target.clone(), info_hash).await;
                (target, reply)
            });
        }

        let mut total_peers = 0usize;
        let mut total_nodes = 0usize;
        let mut rounds_without_progress = 0usize;

        loop {
            if self.server.is_private(&info_hash) {
                return false;
            }
            let Some(joined) = futs.join_next().await else {
                break;
            };
            let (failed_target, res) = match joined {
                Ok((target, res)) => (Some(target), res),
                Err(_) => (None, None),
            };
            let ipv6_ok = self.ipv6_usable();

            if let Some((from, responder_id, peers, nodes, token)) = res {
                let mut new_peers = 0usize;
                for p in peers {
                    if peers_seen.insert(p) {
                        new_peers += 1;
                        if peer_tx.send(p).is_err() {
                            return false;
                        }
                    }
                }
                total_peers += new_peers;

                let node_id = responder_id.unwrap_or_else(|| pseudo_id_target(&from));
                let responder_public = match &from {
                    DhtTarget::Addr(addr) => public_dht_endpoint(*addr),
                    DhtTarget::Host(_, _) => true,
                };
                let is_router = matches!(&from, DhtTarget::Addr(addr) if self.router_addrs.lock().contains(addr));
                let responder_verified =
                    responder_id.is_some() && target_id_verified(&node_id, &from);
                if responder_public && !is_router {
                    shortlist.insert(
                        node_id.distance(&info_hash),
                        LookupCandidate {
                            target: from.clone(),
                            verified: responder_verified,
                        },
                    );
                    if responder_id.is_some() {
                        if let DhtTarget::Addr(from) = &from {
                            self.add_routing(node_id, *from);
                        }
                    }
                }
                if responder_public {
                    if let Some(tok) = token {
                        record_announce_target(
                            &mut announce_targets,
                            node_id.distance(&info_hash),
                            from,
                            tok,
                            responder_verified,
                        );
                    }
                }

                let mut progressed = false;
                for (nid, naddr) in &nodes {
                    if !public_dht_endpoint(*naddr) || (naddr.is_ipv6() && !ipv6_ok) {
                        continue;
                    }
                    total_nodes += 1;
                    let d = nid.distance(&info_hash);
                    let target = DhtTarget::Addr(*naddr);
                    if !failed.contains(&target) {
                        if let std::collections::btree_map::Entry::Vacant(e) = shortlist.entry(d) {
                            e.insert(LookupCandidate {
                                target,
                                verified: node_id_valid(nid, naddr.ip()),
                            });
                            progressed = true;
                        }
                    }
                    self.add_routing_questionable(*nid, *naddr);
                }

                while shortlist.len() > K * 4 {
                    shortlist.pop_last();
                }

                if progressed || new_peers > 0 {
                    rounds_without_progress = 0;
                } else {
                    rounds_without_progress += 1;
                }
            } else if let Some(target) = failed_target {
                shortlist.retain(|_, candidate| candidate.target != target);
                failed.insert(target);
            }

            let to_dispatch = next_dispatch(&shortlist, &mut queried);
            let dispatched = to_dispatch.len();
            for target in to_dispatch {
                if self.server.is_private(&info_hash) {
                    return false;
                }
                let this = self.clone();
                futs.spawn(async move {
                    let reply = this.query_get_peers(target.clone(), info_hash).await;
                    (target, reply)
                });
            }

            if dispatched == 0 && futs.is_empty() && !used_bootstrap && shortlist.is_empty() {
                used_bootstrap = true;
                let fallback: Vec<DhtTarget> = bootstrap_targets()
                    .into_iter()
                    .chain(self.bootstrap_hosts.lock().iter().cloned())
                    .collect();
                for target in fallback {
                    if queried.insert(target.clone()) {
                        let this = self.clone();
                        futs.spawn(async move {
                            let reply = this.query_get_peers(target.clone(), info_hash).await;
                            (target, reply)
                        });
                    }
                }
            }
            if dispatched == 0 && futs.is_empty() {
                break;
            }
            if rounds_without_progress > 20 && peers_seen.len() >= 40 {
                break;
            }
        }

        tracing::debug!(
            "dht get_peers: peers={} nodes_learned={} nodes_queried={}",
            total_peers,
            total_nodes,
            queried.len()
        );

        let mut announced = false;
        if let Some(port) = announce_port.filter(|_| self.proxy_datagram.is_none()) {
            let allow_v6 = self.announce_v6();
            for (addr, token) in select_announce_targets(announce_targets, allow_v6) {
                if self.server.is_private(&info_hash) {
                    return false;
                }
                let txn = random_transaction_id();
                let our_id = self.node_id_for(&addr);
                let pkt = build_announce_peer(&txn, &our_id, &info_hash, port, &token);
                if self.server.is_private(&info_hash) {
                    return false;
                }
                announced |= self.send_target(&pkt, &addr).await.is_ok();
            }
        }
        announced
    }

    pub(super) async fn query_get_peers(
        self: Arc<Self>,
        target: DhtTarget,
        info_hash: Id20,
    ) -> Option<GetPeersReply> {
        if self.server.is_private(&info_hash) {
            return None;
        }
        let via_host = matches!(target, DhtTarget::Host(..));
        let (target, resolved_addrs) = match target {
            DhtTarget::Host(host, port) if self.proxy_datagram.is_some() => {
                if !proxy_host_allowed(&host) {
                    return None;
                }
                (DhtTarget::Host(host, port), None)
            }
            DhtTarget::Host(host, port) => {
                let addresses =
                    tokio::time::timeout(QUERY_TIMEOUT, lookup_host((host.as_str(), port)))
                        .await
                        .ok()?
                        .ok()?
                        .filter(|address| public_dht_endpoint(*address))
                        .filter(|address| match address {
                            SocketAddr::V4(_) => self.sock.is_some(),
                            SocketAddr::V6(_) => self.ipv6_usable(),
                        })
                        .collect::<Vec<_>>();
                if addresses.is_empty() {
                    return None;
                }
                {
                    let mut routers = self.router_addrs.lock();
                    if routers.len() + addresses.len() <= MAX_ROUTER_ADDRS {
                        routers.extend(addresses.iter().copied());
                    }
                }
                (DhtTarget::Addr(addresses[0]), Some(addresses))
            }
            target => (target, None),
        };
        let (txn, rx, _guard) = self.register_transaction(target.clone(), resolved_addrs);
        let families = want_families(
            match &target {
                DhtTarget::Addr(addr) => Some(addr.is_ipv6()),
                DhtTarget::Host(..) => None,
            },
            self.ipv6_usable(),
            self.routing.lock().live_len_up_to(CROSS_FAMILY_MIN_NODES),
            self.routing6.lock().live_len_up_to(CROSS_FAMILY_MIN_NODES),
        );
        let packet = build_get_peers_bytes(
            &txn,
            &self.node_id_for(&target),
            &info_hash,
            families,
            self.proxy_datagram.is_some(),
        );
        if self.server.is_private(&info_hash) {
            return None;
        }
        let send_res = self.send_target(&packet, &target).await;
        if send_res.is_err() {
            return None;
        }
        let resp = match tokio::time::timeout(QUERY_TIMEOUT, rx).await {
            Ok(Ok(r)) => r,
            Ok(Err(_)) => return None,
            Err(_) => {
                if let DhtTarget::Addr(addr) = target {
                    self.record_failure(addr);
                }
                return None;
            }
        };
        if let (true, DhtTarget::Addr(addr)) = (via_host, &resp.from) {
            let mut routers = self.router_addrs.lock();
            if routers.len() < MAX_ROUTER_ADDRS {
                routers.insert(*addr);
            }
        }
        parse_get_peers_response(&resp.body)
            .map(|(rid, peers, nodes, token)| (resp.from, rid, peers, nodes, token))
    }

    pub(super) async fn ping_node(
        self: &Arc<Self>,
        target: SocketAddr,
        expected_id: Option<Id20>,
    ) -> bool {
        if self.proxy_datagram.is_some() {
            return false;
        }
        let target_kind = DhtTarget::Addr(target);
        let (txn, rx, _guard) = self.register_transaction(target_kind.clone(), Some(vec![target]));
        let packet = build_ping_bytes(&txn, &self.node_id(target.is_ipv6()));
        if self.send_target(&packet, &target_kind).await.is_err() {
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
        match id {
            Some(id) if expected_id.is_none_or(|expected| expected == id) => {
                self.add_routing(id, target);
                true
            }
            Some(id) => {
                self.add_routing(id, target);
                false
            }
            None => false,
        }
    }

    pub fn add_node(self: &Arc<Self>, addr: SocketAddr) {
        if self.proxy_datagram.is_some()
            || self.shutdown.load(Ordering::Acquire)
            || !public_dht_endpoint(addr)
        {
            return;
        }
        {
            let now = Instant::now();
            let mut seen = self.port_pinged.lock();
            if seen.len() >= MAX_PORT_PINGED {
                seen.retain(|_, at| now.duration_since(*at) < PORT_PING_TTL);
                if seen.len() >= MAX_PORT_PINGED {
                    return;
                }
            }
            match seen.get(&addr) {
                Some(at) if now.duration_since(*at) < PORT_PING_TTL => return,
                _ => {
                    seen.insert(addr, now);
                }
            }
        }
        let this = self.clone();
        tokio::spawn(async move {
            this.ping_node(addr, None).await;
        });
    }

    pub async fn bootstrap(self: &Arc<Self>) {
        self.bootstrap_for(self.node_id(false)).await;
    }

    pub(super) async fn bootstrap_for(self: &Arc<Self>, target: Id20) {
        if self.shutdown.load(Ordering::Acquire) {
            return;
        }
        let mut rx = self.get_peers_stream(target, Duration::from_secs(15), None);
        while rx.recv().await.is_some() {}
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

fn pseudo_id(addr: SocketAddr) -> Id20 {
    use sha1::{Digest, Sha1};
    let mut h = Sha1::new();
    match addr {
        SocketAddr::V4(a) => {
            h.update(a.ip().octets());
            h.update(a.port().to_be_bytes());
        }
        SocketAddr::V6(a) => {
            h.update(a.ip().octets());
            h.update(a.port().to_be_bytes());
        }
    }
    Id20::from_slice(&h.finalize()[..20]).unwrap()
}

fn pseudo_id_target(target: &DhtTarget) -> Id20 {
    match target {
        DhtTarget::Addr(addr) => pseudo_id(*addr),
        DhtTarget::Host(host, port) => {
            use sha1::{Digest, Sha1};
            let mut h = Sha1::new();
            h.update(host.as_bytes());
            h.update(port.to_be_bytes());
            Id20::from_slice(&h.finalize()[..20]).unwrap()
        }
    }
}
