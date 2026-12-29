use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::time::{Duration, Instant};

use rand::RngExt;

use crate::core::Id20;

const PEER_STORE_TTL: Duration = Duration::from_secs(30 * 60);
pub(super) const TOKEN_ROTATION: Duration = Duration::from_secs(5 * 60);
const MAX_STORED_PEERS: usize = 2048;
pub(super) const MAX_PEERS_PER_HASH: usize = 256;
pub(super) const MAX_PEERS_PER_IP: usize = 4;

#[derive(Debug, Clone)]
struct StoredPeer {
    addr: SocketAddr,
    seen: Instant,
}

#[derive(Debug, Default)]
pub(super) struct PeerStore {
    pub(super) private: HashSet<Id20>,
    by_hash: HashMap<Id20, Vec<StoredPeer>>,
}

impl PeerStore {
    pub(super) fn set_private(&mut self, hash: Id20, private: bool) {
        if private {
            self.private.insert(hash);
            self.by_hash.remove(&hash);
        } else {
            self.private.remove(&hash);
        }
    }

    pub(super) fn get(&mut self, hash: Id20, is_ipv6: bool) -> Vec<SocketAddr> {
        let now = Instant::now();
        let Some(entries) = self.by_hash.get_mut(&hash) else {
            return Vec::new();
        };
        entries.retain(|peer| now.duration_since(peer.seen) <= PEER_STORE_TTL);
        let found = entries
            .iter()
            .rev()
            .filter(|peer| peer.addr.is_ipv6() == is_ipv6)
            .map(|peer| peer.addr)
            .collect();
        if entries.is_empty() {
            self.by_hash.remove(&hash);
        }
        found
    }

    pub(super) fn add(&mut self, hash: Id20, addr: SocketAddr) {
        if self.private.contains(&hash) {
            return;
        }
        let entries = self.by_hash.entry(hash).or_default();
        let seen = Instant::now();
        if let Some(existing) = entries.iter_mut().find(|peer| peer.addr == addr) {
            existing.seen = seen;
            return;
        }
        let from_same_ip = |peer: &StoredPeer| peer.addr.ip() == addr.ip();
        if entries.iter().filter(|peer| from_same_ip(peer)).count() >= MAX_PEERS_PER_IP {
            remove_oldest(entries, from_same_ip);
        }
        if entries.len() >= MAX_PEERS_PER_HASH {
            remove_oldest(entries, |_| true);
        }
        entries.push(StoredPeer { addr, seen });
        self.trim();
    }

    fn trim(&mut self) {
        let mut total: usize = self.by_hash.values().map(Vec::len).sum();
        while total > MAX_STORED_PEERS {
            let oldest_hash = self
                .by_hash
                .iter()
                .filter_map(|(hash, entries)| {
                    let oldest = entries.iter().map(|peer| peer.seen).min()?;
                    Some((oldest, *hash))
                })
                .min_by_key(|(seen, _)| *seen);
            let Some((_, hash)) = oldest_hash else {
                return;
            };
            if let Some(entries) = self.by_hash.get_mut(&hash) {
                remove_oldest(entries, |_| true);
                if entries.is_empty() {
                    self.by_hash.remove(&hash);
                }
            }
            total -= 1;
        }
    }

    #[cfg(test)]
    pub(super) fn contains(&self, hash: &Id20) -> bool {
        self.by_hash.contains_key(hash)
    }
}

fn remove_oldest(entries: &mut Vec<StoredPeer>, among: impl Fn(&StoredPeer) -> bool) {
    let oldest = entries
        .iter()
        .enumerate()
        .filter(|(_, peer)| among(peer))
        .min_by_key(|(_, peer)| peer.seen)
        .map(|(index, _)| index);
    if let Some(index) = oldest {
        entries.remove(index);
    }
}

#[derive(Debug)]
pub(super) struct TokenState {
    current: [u8; 16],
    previous: [u8; 16],
    pub(super) rotated: Instant,
}

impl TokenState {
    pub(super) fn new() -> Self {
        let mut current = [0u8; 16];
        rand::rng().fill(&mut current);
        Self {
            current,
            previous: current,
            rotated: Instant::now(),
        }
    }

    fn rotate_if_needed(&mut self) {
        let elapsed = self.rotated.elapsed();
        if elapsed < TOKEN_ROTATION {
            return;
        }
        if elapsed >= TOKEN_ROTATION * 2 {
            rand::rng().fill(&mut self.current);
            rand::rng().fill(&mut self.previous);
            self.rotated = Instant::now();
            return;
        }
        self.previous = self.current;
        rand::rng().fill(&mut self.current);
        self.rotated += TOKEN_ROTATION;
    }

    pub(super) fn token_for(&mut self, addr: SocketAddr) -> Vec<u8> {
        self.rotate_if_needed();
        token_for_secret(&self.current, addr)
    }

    pub(super) fn is_valid(&mut self, addr: SocketAddr, token: &[u8]) -> bool {
        self.rotate_if_needed();
        token == token_for_secret(&self.current, addr).as_slice()
            || token == token_for_secret(&self.previous, addr).as_slice()
    }
}

fn token_for_secret(secret: &[u8; 16], addr: SocketAddr) -> Vec<u8> {
    use sha1::{Digest, Sha1};
    let mut digest = Sha1::new();
    digest.update(secret);
    match addr {
        SocketAddr::V4(a) => digest.update(a.ip().octets()),
        SocketAddr::V6(a) => digest.update(a.ip().octets()),
    }
    digest.finalize()[..8].to_vec()
}
