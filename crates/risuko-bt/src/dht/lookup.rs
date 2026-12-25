use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use sha1::{Digest, Sha1};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinSet;

use super::address::public_dht_endpoint;
use super::announce::{record_announce_target, select_announce_targets, AnnounceTargets};
use super::krpc::{build_announce_peer, random_transaction_id, GetPeers};
use super::node_id::node_id_valid;
use super::{Dht, DhtTarget, DEFAULT_BOOTSTRAP, K, MAX_ROUND_QUERIES};
use crate::core::Id20;

#[cfg(test)]
mod tests;

const ALPHA: usize = 3;

struct LookupCandidate {
    target: DhtTarget,
    verified: bool,
}

fn next_dispatch(
    shortlist: &BTreeMap<Id20, LookupCandidate>,
    queried: &mut HashSet<DhtTarget>,
) -> Vec<DhtTarget> {
    let (mut window4, mut window6) = (0usize, 0usize);
    let mut window = Vec::new();
    for candidate in shortlist.values() {
        let used = if candidate.target.is_v6() {
            &mut window6
        } else {
            &mut window4
        };
        if *used < K * 2 {
            *used += 1;
            window.push(candidate);
        }
    }
    window.sort_by_key(|candidate| !candidate.verified);
    window
        .into_iter()
        .filter(|candidate| queried.insert(candidate.target.clone()))
        .take(ALPHA)
        .map(|candidate| candidate.target.clone())
        .collect()
}

#[derive(Default)]
struct Lookup {
    shortlist: BTreeMap<Id20, LookupCandidate>,
    queried: HashSet<DhtTarget>,
    failed: HashSet<DhtTarget>,
    peers_seen: HashSet<SocketAddr>,
    announce_targets: AnnounceTargets,
    rounds_without_progress: usize,
}

type Queries = JoinSet<(DhtTarget, Option<(DhtTarget, GetPeers)>)>;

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
        let (tx, rx) = mpsc::unbounded_channel();
        let (done_tx, done_rx) = oneshot::channel();
        if self.server.is_private(&info_hash) {
            return (rx, done_rx);
        }
        let this = self.clone();
        let closed = tx.clone();
        let lookup = tokio::spawn(async move {
            let lookup = this.iterative_get_peers(info_hash, tx, announce_port);
            tokio::select! {
                finished = tokio::time::timeout(budget, lookup) => {
                    let _ = done_tx.send(finished.unwrap_or(false));
                }
                _ = closed.closed() => {}
            }
        })
        .abort_handle();
        let mut lookups = self.lookups.lock();
        lookups.retain(|lookup| !lookup.is_finished());
        if self.is_running() {
            lookups.push(lookup);
        } else {
            lookup.abort();
        }
        (rx, done_rx)
    }

    fn bootstrap_targets(&self) -> Vec<DhtTarget> {
        DEFAULT_BOOTSTRAP
            .iter()
            .filter_map(|raw| {
                let (host, port) = raw.rsplit_once(':')?;
                Some(DhtTarget::Host(host.to_string(), port.parse().ok()?))
            })
            .chain(self.bootstrap_hosts.lock().iter().cloned())
            .collect()
    }

    fn send_queries(
        self: &Arc<Self>,
        queries: &mut Queries,
        targets: Vec<DhtTarget>,
        info_hash: Id20,
    ) {
        for target in targets {
            let this = self.clone();
            queries.spawn(async move {
                let reply = this.query_get_peers(target.clone(), info_hash).await;
                (target, reply)
            });
        }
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
        let mut lookup = Lookup::default();
        let mut targets: Vec<DhtTarget> = self
            .closest_routing(&info_hash, K * 2)
            .into_iter()
            .map(DhtTarget::Addr)
            .filter(|target| lookup.queried.insert(target.clone()))
            .collect();
        let mut used_bootstrap = targets.len() < K;
        if used_bootstrap {
            let routers = self.bootstrap_targets();
            targets.extend(
                routers
                    .into_iter()
                    .filter(|target| lookup.queried.insert(target.clone())),
            );
        }
        if targets.is_empty() {
            tracing::debug!("dht: no bootstrap nodes available");
            return false;
        }
        targets.truncate(MAX_ROUND_QUERIES);
        lookup.queried = targets.iter().cloned().collect();

        let mut queries = Queries::new();
        self.send_queries(&mut queries, targets, info_hash);
        while let Some(joined) = queries.join_next().await {
            if self.server.is_private(&info_hash) {
                return false;
            }
            match joined {
                Ok((_, Some((from, reply)))) => {
                    for peer in self.absorb(&mut lookup, info_hash, from, reply) {
                        if peer_tx.send(peer).is_err() {
                            return false;
                        }
                    }
                }
                Ok((target, None)) => {
                    lookup.shortlist.retain(|_, c| c.target != target);
                    lookup.failed.insert(target);
                }
                Err(_) => {}
            }

            let mut next = next_dispatch(&lookup.shortlist, &mut lookup.queried);
            if next.is_empty()
                && queries.is_empty()
                && !used_bootstrap
                && lookup.shortlist.is_empty()
            {
                used_bootstrap = true;
                next = self.bootstrap_targets();
                next.retain(|target| lookup.queried.insert(target.clone()));
            }
            self.send_queries(&mut queries, next, info_hash);
            if lookup.rounds_without_progress > 20 && lookup.peers_seen.len() >= 40 {
                break;
            }
        }

        tracing::debug!(
            "dht get_peers: peers={} nodes_queried={}",
            lookup.peers_seen.len(),
            lookup.queried.len()
        );
        match announce_port {
            Some(port) if !self.link.is_proxied() => {
                self.announce(info_hash, port, lookup.announce_targets)
                    .await
            }
            _ => false,
        }
    }

    async fn announce(&self, info_hash: Id20, port: u16, targets: AnnounceTargets) -> bool {
        let mut announced = false;
        for (target, token) in select_announce_targets(targets, self.announce_v6()) {
            if self.server.is_private(&info_hash) {
                return false;
            }
            let txn = random_transaction_id();
            let our_id = self.node_id(target.is_v6());
            let packet = build_announce_peer(&txn, &our_id, &info_hash, port, &token);
            announced |= self.send_target(&packet, &target).await.is_ok();
        }
        announced
    }

    fn absorb(
        &self,
        lookup: &mut Lookup,
        info_hash: Id20,
        from: DhtTarget,
        reply: GetPeers,
    ) -> Vec<SocketAddr> {
        let mut peers = reply.peers;
        peers.retain(|&peer| lookup.peers_seen.insert(peer));

        let node_id = reply.responder.unwrap_or_else(|| pseudo_id(&from));
        let (is_public, is_router, verified) = match &from {
            DhtTarget::Addr(addr) => (
                public_dht_endpoint(*addr),
                self.router_addrs.lock().contains(addr),
                reply.responder.is_some() && node_id_valid(&node_id, addr.ip()),
            ),
            DhtTarget::Host(..) => (true, false, false),
        };
        if is_public {
            let distance = node_id.distance(&info_hash);
            if !is_router {
                lookup.shortlist.insert(
                    distance,
                    LookupCandidate {
                        target: from.clone(),
                        verified,
                    },
                );
                if let (Some(_), DhtTarget::Addr(addr)) = (reply.responder, &from) {
                    self.add_routing(node_id, *addr);
                }
            }
            if let Some(token) = reply.token {
                record_announce_target(
                    &mut lookup.announce_targets,
                    distance,
                    from,
                    token,
                    verified,
                );
            }
        }

        let ipv6_ok = self.ipv6_usable();
        let mut progressed = !peers.is_empty();
        for (id, addr) in reply.nodes {
            if !public_dht_endpoint(addr) || (addr.is_ipv6() && !ipv6_ok) {
                continue;
            }
            let target = DhtTarget::Addr(addr);
            if !lookup.failed.contains(&target) {
                if let Entry::Vacant(entry) = lookup.shortlist.entry(id.distance(&info_hash)) {
                    entry.insert(LookupCandidate {
                        target,
                        verified: node_id_valid(&id, addr.ip()),
                    });
                    progressed = true;
                }
            }
            self.add_routing_questionable(id, addr);
        }
        while lookup.shortlist.len() > K * 4 {
            lookup.shortlist.pop_last();
        }
        lookup.rounds_without_progress = if progressed {
            0
        } else {
            lookup.rounds_without_progress + 1
        };
        peers
    }

    pub async fn bootstrap(self: &Arc<Self>) {
        self.bootstrap_for(self.node_id(false)).await;
    }

    pub(super) async fn bootstrap_for(self: &Arc<Self>, target: Id20) {
        if !self.is_running() {
            return;
        }
        let mut peers = self.get_peers_stream(target, Duration::from_secs(15), None);
        while peers.recv().await.is_some() {}
    }
}

// A stand-in ordering key for a responder that sent no usable id
fn pseudo_id(target: &DhtTarget) -> Id20 {
    let mut hash = Sha1::new();
    match target {
        DhtTarget::Addr(addr) => {
            hash.update(crate::tracker::compact::encode(*addr));
        }
        DhtTarget::Host(host, port) => {
            hash.update(host.as_bytes());
            hash.update(port.to_be_bytes());
        }
    }
    Id20(hash.finalize().into())
}
