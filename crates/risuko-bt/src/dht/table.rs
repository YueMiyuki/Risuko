use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use rand::RngExt;

use super::node_id::{node_id_valid, plan_node_id, IdPlan};
use super::K;
use crate::core::Id20;
use crate::net::host_prefix;

#[cfg(test)]
mod tests;

pub(super) const ROUTING_STALE: Duration = Duration::from_secs(15 * 60);

const BUCKET_SIZE: usize = K;
const MAX_QUERY_FAILURES: u8 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RoutingLiveness {
    Good,
    Questionable,
    Bad,
}

#[derive(Debug, Clone)]
pub(super) struct RoutingNode {
    pub(super) id: Id20,
    addr: SocketAddr,
    pub(super) last_seen: Instant,
    liveness: RoutingLiveness,
    failures: u8,
    pub(super) verified: bool,
}

#[derive(Debug)]
pub(super) struct RoutingBucket {
    prefix: [u8; 20],
    prefix_len: u8,
    pub(super) nodes: Vec<RoutingNode>,
    last_changed: Instant,
}

impl RoutingBucket {
    fn root() -> Self {
        Self {
            prefix: [0; 20],
            prefix_len: 0,
            nodes: Vec::with_capacity(BUCKET_SIZE),
            last_changed: Instant::now(),
        }
    }

    fn bit(bytes: &[u8; 20], index: u8) -> u8 {
        (bytes[index as usize / 8] >> (7 - (index % 8))) & 1
    }

    fn matches(&self, distance: &Id20) -> bool {
        let bytes = distance.as_bytes();
        (0..self.prefix_len).all(|bit| Self::bit(bytes, bit) == Self::bit(&self.prefix, bit))
    }

    fn contains_ours(&self) -> bool {
        (0..self.prefix_len).all(|bit| Self::bit(&self.prefix, bit) == 0)
    }

    fn child(&self, bit: u8) -> Self {
        let mut prefix = self.prefix;
        let byte = self.prefix_len as usize / 8;
        let shift = 7 - (self.prefix_len % 8);
        if bit == 0 {
            prefix[byte] &= !(1 << shift);
        } else {
            prefix[byte] |= 1 << shift;
        }
        Self {
            prefix,
            prefix_len: self.prefix_len + 1,
            nodes: Vec::with_capacity(BUCKET_SIZE),
            last_changed: self.last_changed,
        }
    }
}

#[derive(Debug)]
pub(crate) struct RoutingTable {
    pub(super) our_id: Id20,
    pub(super) id_changed: Option<Instant>,
    pub(super) buckets: Vec<RoutingBucket>,
}

impl RoutingTable {
    pub(super) fn new(our_id: Id20) -> Self {
        Self {
            our_id,
            id_changed: None,
            buckets: vec![RoutingBucket::root()],
        }
    }

    pub(super) fn follow_external_address(
        &mut self,
        elected: Option<IpAddr>,
        proxied: bool,
        interval: Duration,
        now: Instant,
    ) -> IdPlan {
        let plan = plan_node_id(
            &self.our_id,
            elected,
            proxied,
            self.id_changed,
            interval,
            now,
        );
        if let IdPlan::Replace(id) = plan {
            self.set_node_id(id, now);
        }
        plan
    }

    pub(super) fn set_node_id(&mut self, our_id: Id20, now: Instant) {
        let mut nodes: Vec<RoutingNode> = std::mem::take(&mut self.buckets)
            .into_iter()
            .flat_map(|bucket| bucket.nodes)
            .filter(|node| node.liveness != RoutingLiveness::Bad)
            .collect();
        nodes.sort_by_key(|node| {
            (
                node.liveness != RoutingLiveness::Good,
                !node.verified,
                std::cmp::Reverse(node.last_seen),
            )
        });
        self.our_id = our_id;
        self.id_changed = Some(now);
        self.buckets = vec![RoutingBucket::root()];
        for node in nodes {
            self.insert_node(node);
        }
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.buckets.iter().map(|b| b.nodes.len()).sum()
    }

    pub(super) fn live_len(&self) -> usize {
        self.live_len_up_to(usize::MAX)
    }

    pub(super) fn live_len_up_to(&self, cap: usize) -> usize {
        self.buckets
            .iter()
            .flat_map(|b| b.nodes.iter())
            .filter(|n| n.liveness != RoutingLiveness::Bad)
            .take(cap)
            .count()
    }

    fn bucket_index(&self, distance: &Id20) -> Option<usize> {
        self.buckets
            .iter()
            .position(|bucket| bucket.matches(distance))
    }

    fn split_bucket(&mut self, index: usize) {
        let bucket = self.buckets.remove(index);
        debug_assert!(bucket.prefix_len < 160);
        let mut zero = bucket.child(0);
        let mut one = bucket.child(1);
        for node in bucket.nodes {
            let distance = self.our_id.distance(&node.id);
            if RoutingBucket::bit(distance.as_bytes(), bucket.prefix_len) == 0 {
                zero.nodes.push(node);
            } else {
                one.nodes.push(node);
            }
        }
        self.buckets.insert(index, one);
        self.buckets.insert(index, zero);
    }

    pub(super) fn add(&mut self, id: Id20, addr: SocketAddr) {
        self.add_with_liveness(id, addr, RoutingLiveness::Good);
    }

    pub(super) fn add_with_liveness(
        &mut self,
        id: Id20,
        addr: SocketAddr,
        liveness: RoutingLiveness,
    ) {
        let distance = self.our_id.distance(&id);
        if distance == Id20([0; 20]) {
            return;
        }
        let now = Instant::now();
        if let Some(idx) = self.bucket_index(&distance) {
            let bucket = &mut self.buckets[idx];
            if let Some(position) = bucket.nodes.iter().position(|n| n.id == id) {
                if liveness != RoutingLiveness::Good {
                    return;
                }
                let existing = &mut bucket.nodes[position];
                if host_prefix(existing.addr.ip()) == host_prefix(addr.ip()) {
                    existing.addr = addr;
                    existing.last_seen = now;
                    existing.liveness = RoutingLiveness::Good;
                    existing.failures = 0;
                    bucket.last_changed = now;
                    return;
                }
                if existing.liveness != RoutingLiveness::Bad {
                    return;
                }
                bucket.nodes.remove(position);
            }
        }
        if !self.make_room_for_host(id, addr, liveness) {
            return;
        }
        self.insert_node(RoutingNode {
            id,
            addr,
            last_seen: now,
            liveness,
            failures: 0,
            verified: node_id_valid(&id, addr.ip()),
        });
    }

    fn insert_node(&mut self, fresh: RoutingNode) {
        let distance = self.our_id.distance(&fresh.id);
        if distance == Id20([0; 20]) {
            return;
        }
        let now = Instant::now();
        loop {
            let Some(idx) = self.bucket_index(&distance) else {
                return;
            };
            let bucket = &mut self.buckets[idx];
            if bucket.nodes.len() < BUCKET_SIZE {
                bucket.nodes.push(fresh);
                bucket.last_changed = now;
                return;
            }
            if bucket.contains_ours() && bucket.prefix_len < 160 {
                self.split_bucket(idx);
                continue;
            }
            let oldest_questionable = |unverified_only: bool| {
                bucket
                    .nodes
                    .iter()
                    .enumerate()
                    .filter(|(_, node)| {
                        node.liveness == RoutingLiveness::Questionable
                            && !(unverified_only && node.verified)
                    })
                    .min_by_key(|(_, node)| node.last_seen)
                    .map(|(idx, _)| idx)
            };
            let replace_idx = bucket
                .nodes
                .iter()
                .position(|node| node.liveness == RoutingLiveness::Bad)
                .or_else(|| {
                    if fresh.verified {
                        oldest_questionable(true)
                    } else {
                        None
                    }
                })
                .or_else(|| {
                    if fresh.liveness == RoutingLiveness::Good {
                        oldest_questionable(false)
                    } else {
                        None
                    }
                });
            if let Some(replace_idx) = replace_idx {
                bucket.nodes[replace_idx] = fresh;
                bucket.last_changed = now;
            }
            return;
        }
    }

    fn make_room_for_host(
        &mut self,
        id: Id20,
        addr: SocketAddr,
        liveness: RoutingLiveness,
    ) -> bool {
        let mut conflict = None;
        for (bucket_idx, bucket) in self.buckets.iter().enumerate() {
            for (node_idx, node) in bucket.nodes.iter().enumerate() {
                if node.id == id || host_prefix(node.addr.ip()) != host_prefix(addr.ip()) {
                    continue;
                }
                let replaceable = node.liveness == RoutingLiveness::Bad
                    || (liveness == RoutingLiveness::Good
                        && (node.liveness == RoutingLiveness::Questionable || node.addr == addr));
                if !replaceable {
                    return false;
                }
                conflict = Some((bucket_idx, node_idx));
            }
        }
        if let Some((bucket_idx, node_idx)) = conflict {
            self.buckets[bucket_idx].nodes.remove(node_idx);
        }
        true
    }

    pub(super) fn stale_refresh_target(&mut self, now: Instant) -> Option<Id20> {
        let idx = self
            .buckets
            .iter()
            .enumerate()
            .filter(|(_, bucket)| now.duration_since(bucket.last_changed) >= ROUTING_STALE)
            .min_by_key(|(_, bucket)| bucket.last_changed)
            .map(|(idx, _)| idx)?;
        let bucket = &mut self.buckets[idx];
        bucket.last_changed = now;
        if bucket.contains_ours() {
            return Some(self.our_id);
        }
        let mut distance = [0u8; 20];
        rand::rng().fill(&mut distance[..]);
        for bit in 0..bucket.prefix_len {
            let mask = 1u8 << (7 - bit % 8);
            let byte = &mut distance[bit as usize / 8];
            if RoutingBucket::bit(&bucket.prefix, bit) == 1 {
                *byte |= mask;
            } else {
                *byte &= !mask;
            }
        }
        Some(self.our_id.distance(&Id20(distance)))
    }

    pub(super) fn record_failure(&mut self, addr: SocketAddr) {
        for bucket in &mut self.buckets {
            for node in &mut bucket.nodes {
                if node.addr != addr || node.liveness == RoutingLiveness::Bad {
                    continue;
                }
                node.failures = node.failures.saturating_add(1);
                node.liveness = if node.failures >= MAX_QUERY_FAILURES {
                    RoutingLiveness::Bad
                } else {
                    RoutingLiveness::Questionable
                };
                return;
            }
        }
    }

    pub(super) fn refresh_stale(&mut self, now: Instant, limit: usize) -> Vec<(Id20, SocketAddr)> {
        let mut out = Vec::new();
        for bucket in &mut self.buckets {
            for node in &mut bucket.nodes {
                if out.len() >= limit {
                    return out;
                }
                if node.liveness == RoutingLiveness::Bad {
                    continue;
                }
                if now.duration_since(node.last_seen) >= ROUTING_STALE {
                    node.liveness = match node.liveness {
                        RoutingLiveness::Good => RoutingLiveness::Questionable,
                        RoutingLiveness::Questionable => RoutingLiveness::Bad,
                        RoutingLiveness::Bad => RoutingLiveness::Bad,
                    };
                    node.last_seen = now;
                    out.push((node.id, node.addr));
                }
            }
        }
        out
    }

    pub(super) fn snapshot(&self) -> Vec<(Id20, SocketAddr)> {
        self.buckets
            .iter()
            .flat_map(|bucket| bucket.nodes.iter())
            .filter(|node| node.liveness != RoutingLiveness::Bad)
            .map(|node| (node.id, node.addr))
            .collect()
    }

    pub(super) fn closest_nodes(&self, target: &Id20, n: usize) -> Vec<(Id20, SocketAddr)> {
        self.closest_matching(target, n, |node| node.liveness != RoutingLiveness::Bad)
    }

    pub(super) fn closest_good_nodes(&self, target: &Id20, n: usize) -> Vec<(Id20, SocketAddr)> {
        self.closest_matching(target, n, |node| node.liveness == RoutingLiveness::Good)
    }

    fn closest_matching(
        &self,
        target: &Id20,
        n: usize,
        keep: impl Fn(&RoutingNode) -> bool,
    ) -> Vec<(Id20, SocketAddr)> {
        let mut all: Vec<(Id20, Id20, SocketAddr)> = self
            .buckets
            .iter()
            .flat_map(|bucket| bucket.nodes.iter())
            .filter(|node| keep(node))
            .map(|node| (node.id.distance(target), node.id, node.addr))
            .collect();
        if all.len() > n {
            all.select_nth_unstable_by_key(n, |(dist, _, _)| *dist);
            all.truncate(n);
        }
        all.sort_unstable_by_key(|(dist, _, _)| *dist);
        all.into_iter().map(|(_, id, addr)| (id, addr)).collect()
    }
}
