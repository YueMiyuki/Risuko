use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use rand::RngExt;
use risuko_util::sync::Mutex;

use super::krpc::{compact_nodes, compact_peer, compact_requester, krpc_error, DHT_VERSION};
use super::table::{public_dht_endpoint, RoutingLiveness, RoutingTable};
use super::K;
use crate::bencode::{encode_to_vec, Value};
use crate::core::Id20;
use crate::net::host_prefix;

#[cfg(test)]
mod tests;

const QUERY_RATE_PER_SEC: f64 = 5.0;
const QUERY_BURST: f64 = 10.0;
const QUERY_BLOCK: Duration = Duration::from_secs(5 * 60);
const MAX_TRACKED_QUERY_IPS: usize = 4096;
const REPLY_BYTES_PER_SEC: f64 = 32.0 * 1024.0;
const PEER_STORE_TTL: Duration = Duration::from_secs(30 * 60);
const TOKEN_ROTATION: Duration = Duration::from_secs(5 * 60);
const MAX_STORED_PEERS: usize = 2048;
const MAX_PEERS_PER_HASH: usize = 256;
const MAX_PEERS_PER_IP: usize = 4;
const MAX_KRPC_RESPONSE_BYTES: usize = 1024;

#[derive(Debug, Clone)]
struct StoredPeer {
    addr: SocketAddr,
    seen: Instant,
}

#[derive(Debug)]
struct TokenState {
    current: [u8; 16],
    previous: [u8; 16],
    rotated: Instant,
}

impl TokenState {
    fn new() -> Self {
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

    fn token_for(&mut self, addr: SocketAddr) -> Vec<u8> {
        self.rotate_if_needed();
        token_for_secret(&self.current, addr)
    }

    fn valid(&mut self, addr: SocketAddr, token: &[u8]) -> bool {
        self.rotate_if_needed();
        token == token_for_secret(&self.current, addr).as_slice()
            || token == token_for_secret(&self.previous, addr).as_slice()
    }
}

#[derive(Debug)]
pub(super) struct InboundDhtState {
    routing: Arc<Mutex<RoutingTable>>,
    routing6: Arc<Mutex<RoutingTable>>,
    peers: Mutex<HashMap<Id20, Vec<StoredPeer>>>,
    tokens: Mutex<TokenState>,
    private_hashes: Mutex<HashSet<Id20>>,
}

impl InboundDhtState {
    #[cfg(test)]
    pub(super) fn new(our_id: Id20, routing: Arc<Mutex<RoutingTable>>) -> Self {
        Self::with_routing6(routing, Arc::new(Mutex::new(RoutingTable::new(our_id))))
    }

    pub(super) fn with_routing6(
        routing: Arc<Mutex<RoutingTable>>,
        routing6: Arc<Mutex<RoutingTable>>,
    ) -> Self {
        Self {
            routing,
            routing6,
            peers: Mutex::new(HashMap::new()),
            tokens: Mutex::new(TokenState::new()),
            private_hashes: Mutex::new(HashSet::new()),
        }
    }

    fn table(&self, v6: bool) -> &Mutex<RoutingTable> {
        if v6 {
            &self.routing6
        } else {
            &self.routing
        }
    }

    fn node_id(&self, v6: bool) -> Id20 {
        self.table(v6).lock().our_id
    }

    fn token(&self, addr: SocketAddr) -> Vec<u8> {
        self.tokens.lock().token_for(addr)
    }

    fn valid_token(&self, addr: SocketAddr, token: &[u8]) -> bool {
        self.tokens.lock().valid(addr, token)
    }

    fn get_peers(&self, hash: Id20, family: Option<bool>) -> Vec<SocketAddr> {
        let now = Instant::now();
        let mut peers = self.peers.lock();
        let Some(entries) = peers.get_mut(&hash) else {
            return Vec::new();
        };
        entries.retain(|peer| now.duration_since(peer.seen) <= PEER_STORE_TTL);
        let result = entries
            .iter()
            .rev()
            .filter(|peer| {
                matches!(
                    (family, peer.addr),
                    (Some(true), SocketAddr::V6(_)) | (Some(false), SocketAddr::V4(_)) | (None, _)
                )
            })
            .map(|peer| peer.addr)
            .collect();
        let empty = entries.is_empty();
        if empty {
            peers.remove(&hash);
        }
        result
    }

    fn add_peer(&self, hash: Id20, addr: SocketAddr) {
        let private_hashes = self.private_hashes.lock();
        if private_hashes.contains(&hash) {
            return;
        }
        let mut peers = self.peers.lock();
        let entries = peers.entry(hash).or_default();
        if let Some(existing) = entries.iter_mut().find(|peer| peer.addr == addr) {
            existing.seen = Instant::now();
            return;
        }
        let same_ip: Vec<usize> = entries
            .iter()
            .enumerate()
            .filter(|(_, peer)| peer.addr.ip() == addr.ip())
            .map(|(idx, _)| idx)
            .collect();
        if same_ip.len() >= MAX_PEERS_PER_IP {
            if let Some(idx) = same_ip.into_iter().min_by_key(|idx| entries[*idx].seen) {
                entries.remove(idx);
            }
        }
        if entries.len() >= MAX_PEERS_PER_HASH {
            if let Some(idx) = entries
                .iter()
                .enumerate()
                .min_by_key(|(_, peer)| peer.seen)
                .map(|(idx, _)| idx)
            {
                entries.remove(idx);
            }
        }
        entries.push(StoredPeer {
            addr,
            seen: Instant::now(),
        });
        while peers.values().map(Vec::len).sum::<usize>() > MAX_STORED_PEERS {
            let oldest = peers
                .iter()
                .flat_map(|(hash, entries)| {
                    entries
                        .iter()
                        .enumerate()
                        .map(move |(idx, peer)| (*hash, idx, peer.seen))
                })
                .min_by_key(|(_, _, seen)| *seen);
            if let Some((hash, idx, _)) = oldest {
                if let Some(entries) = peers.get_mut(&hash) {
                    entries.remove(idx);
                    if entries.is_empty() {
                        peers.remove(&hash);
                    }
                }
            } else {
                break;
            }
        }
        drop(private_hashes);
    }

    pub(super) fn set_private(&self, hash: Id20, private: bool) {
        let mut hashes = self.private_hashes.lock();
        if private {
            hashes.insert(hash);
            self.peers.lock().remove(&hash);
        } else {
            hashes.remove(&hash);
        }
    }

    pub(super) fn is_private(&self, hash: &Id20) -> bool {
        self.private_hashes.lock().contains(hash)
    }

    fn add_routing(&self, id: Id20, addr: SocketAddr) {
        if public_dht_endpoint(addr) {
            self.table(addr.is_ipv6()).lock().add_with_liveness(
                id,
                addr,
                RoutingLiveness::Questionable,
            );
        }
    }

    fn closest_nodes(
        &self,
        target: &Id20,
        n: usize,
        want4: bool,
        want6: bool,
    ) -> Vec<(Id20, SocketAddr)> {
        let mut nodes = if want4 {
            self.routing.lock().closest_good_nodes(target, n)
        } else {
            Vec::new()
        };
        if want6 {
            nodes.extend(self.routing6.lock().closest_good_nodes(target, n));
        }
        nodes
    }
}

const MAX_RESPONSE_PEERS: usize = 100;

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

fn parse_want(args: &Value, from: SocketAddr) -> (bool, bool) {
    let Some(want) = args.get(b"want").and_then(Value::as_list) else {
        return (from.is_ipv4(), from.is_ipv6());
    };
    let mut n4 = false;
    let mut n6 = false;
    for item in want {
        match item.as_bytes() {
            Some(b"n4") => n4 = true,
            Some(b"n6") => n6 = true,
            _ => {}
        }
    }
    (n4, n6)
}

#[allow(clippy::ptr_arg)]
fn bounded_response_bytes(response: &mut Vec<(Vec<u8>, Value)>) -> Vec<u8> {
    if let Some((_, Value::Dict(body))) = response.iter_mut().find(|(key, _)| key == b"r") {
        let max_values = MAX_KRPC_RESPONSE_BYTES / 6;
        for (key, width) in [
            (b"values".as_slice(), 6usize),
            (b"nodes".as_slice(), 26usize),
            (b"nodes6".as_slice(), 38usize),
        ] {
            let Some(index) = body.iter().position(|(field, _)| field == key) else {
                continue;
            };
            match &mut body[index].1 {
                Value::List(values) if key == b"values" => values.truncate(max_values),
                Value::Bytes(bytes) => {
                    let max_bytes = (MAX_KRPC_RESPONSE_BYTES / width) * width;
                    bytes.truncate(bytes.len().min(max_bytes) / width * width);
                }
                _ => {
                    body.remove(index);
                }
            }
        }
    }
    loop {
        let owned = Value::Dict(std::mem::take(response));
        let encoded = encode_to_vec(&owned);
        let Value::Dict(restored) = owned else {
            return encoded;
        };
        *response = restored;
        if encoded.len() <= MAX_KRPC_RESPONSE_BYTES {
            return encoded;
        }
        let mut trimmed = false;
        if let Some((_, Value::Dict(body))) = response.iter_mut().find(|(key, _)| key == b"r") {
            for key in [
                b"values".as_slice(),
                b"nodes6".as_slice(),
                b"nodes".as_slice(),
            ] {
                let Some(index) = body.iter().position(|(field, _)| field == key) else {
                    continue;
                };
                match &mut body[index].1 {
                    Value::List(values) if !values.is_empty() => {
                        values.truncate(values.len() / 2);
                        if values.is_empty() {
                            body.remove(index);
                        }
                    }
                    Value::Bytes(bytes) if !bytes.is_empty() => {
                        let width = if key == b"nodes6" { 38 } else { 26 };
                        bytes.truncate((bytes.len() / width / 2) * width);
                        if bytes.is_empty() {
                            body.remove(index);
                        }
                    }
                    _ => {
                        body.remove(index);
                    }
                }
                trimmed = true;
                break;
            }
        }
        if !trimmed {
            return encoded;
        }
    }
}

pub(super) fn build_query_response(
    msg: &Value,
    from: SocketAddr,
    server: &InboundDhtState,
) -> Option<Vec<u8>> {
    let tid = msg.get(b"t").and_then(Value::as_bytes)?;
    if tid.is_empty() || tid.len() > 32 {
        return None;
    }
    let Some(query) = msg.get(b"q").and_then(Value::as_bytes) else {
        return Some(krpc_error(tid, 203, b"missing query", None));
    };
    let Some(args) = msg.get(b"a").filter(|a| a.as_dict().is_some()) else {
        return Some(krpc_error(tid, 203, b"missing arguments", None));
    };
    let remote_id = args
        .get(b"id")
        .and_then(Value::as_bytes)
        .and_then(|bytes| Id20::from_slice(bytes).ok());
    let Some(remote_id) = remote_id else {
        return Some(krpc_error(tid, 203, b"invalid id", None));
    };
    let read_only = msg.get(b"ro").and_then(Value::as_int) == Some(1);
    if !read_only {
        server.add_routing(remote_id, from);
    }

    let our_id = server.node_id(from.is_ipv6());
    let mut response = vec![
        (
            b"r".to_vec(),
            Value::Dict(vec![(
                b"id".to_vec(),
                Value::Bytes(our_id.as_bytes().to_vec()),
            )]),
        ),
        (b"t".to_vec(), Value::Bytes(tid.to_vec())),
        (b"v".to_vec(), Value::Bytes(DHT_VERSION.to_vec())),
        (b"y".to_vec(), Value::Bytes(b"r".to_vec())),
    ];
    match query {
        b"ping" => {}
        b"find_node" => {
            let target = args
                .get(b"target")
                .and_then(Value::as_bytes)
                .and_then(|bytes| Id20::from_slice(bytes).ok());
            let Some(target) = target else {
                return Some(krpc_error(tid, 203, b"invalid target", Some(from)));
            };
            let (want4, want6) = parse_want(args, from);
            let nodes = server.closest_nodes(&target, K, want4, want6);
            let mut body = vec![(b"id".to_vec(), Value::Bytes(our_id.as_bytes().to_vec()))];
            if want4 {
                body.push((
                    b"nodes".to_vec(),
                    Value::Bytes(compact_nodes(nodes.iter().copied(), false)),
                ));
            }
            if want6 {
                body.push((
                    b"nodes6".to_vec(),
                    Value::Bytes(compact_nodes(nodes.iter().copied(), true)),
                ));
            }
            response[0] = (b"r".to_vec(), Value::Dict(body));
        }
        b"get_peers" => {
            let hash = args
                .get(b"info_hash")
                .and_then(Value::as_bytes)
                .and_then(|bytes| Id20::from_slice(bytes).ok());
            let Some(hash) = hash else {
                return Some(krpc_error(tid, 203, b"invalid info_hash", Some(from)));
            };
            let (want4, want6) = parse_want(args, from);
            let peers = server.get_peers(hash, Some(from.is_ipv6()));
            let nodes = server.closest_nodes(&hash, K, want4, want6);
            let mut body = vec![
                (b"id".to_vec(), Value::Bytes(our_id.as_bytes().to_vec())),
                (b"token".to_vec(), Value::Bytes(server.token(from))),
            ];
            let values: Vec<Value> = peers
                .into_iter()
                .take(MAX_RESPONSE_PEERS)
                .map(|addr| Value::Bytes(compact_peer(addr)))
                .collect();
            if !values.is_empty() {
                body.push((b"values".to_vec(), Value::List(values)));
            }
            if want4 {
                body.push((
                    b"nodes".to_vec(),
                    Value::Bytes(compact_nodes(nodes.iter().copied(), false)),
                ));
            }
            if want6 {
                body.push((
                    b"nodes6".to_vec(),
                    Value::Bytes(compact_nodes(nodes.iter().copied(), true)),
                ));
            }
            response[0] = (b"r".to_vec(), Value::Dict(body));
        }
        b"announce_peer" => {
            let hash = args
                .get(b"info_hash")
                .and_then(Value::as_bytes)
                .and_then(|bytes| Id20::from_slice(bytes).ok());
            let token = args.get(b"token").and_then(Value::as_bytes);
            let Some(hash) = hash else {
                return Some(krpc_error(tid, 203, b"invalid info_hash", Some(from)));
            };
            let Some(token) = token else {
                return Some(krpc_error(tid, 203, b"missing token", Some(from)));
            };
            if !server.valid_token(from, token) {
                return Some(krpc_error(tid, 203, b"invalid token", Some(from)));
            }
            let implied = args
                .get(b"implied_port")
                .and_then(Value::as_int)
                .unwrap_or(0);
            let implied = implied != 0;
            let port = if implied {
                from.port()
            } else {
                args.get(b"port")
                    .and_then(Value::as_int)
                    .and_then(|p| u16::try_from(p).ok())
                    .unwrap_or(0)
            };
            if port == 0 {
                return Some(krpc_error(tid, 203, b"invalid port", Some(from)));
            }
            server.add_peer(hash, SocketAddr::new(from.ip(), port));
        }
        _ => return Some(krpc_error(tid, 204, b"method unknown", Some(from))),
    }
    response.push((b"ip".to_vec(), Value::Bytes(compact_requester(from))));
    Some(bounded_response_bytes(&mut response))
}

fn is_query_packet(packet: &[u8]) -> bool {
    packet.windows(6).any(|w| w == b"1:y1:q")
}

pub(super) fn malformed_query_reply(
    packet: &[u8],
    ip: IpAddr,
    limiter: &mut InboundLimiter,
    now: Instant,
) -> Option<Vec<u8>> {
    if !is_query_packet(packet) || !limiter.allow(ip, now) {
        return None;
    }
    let tid = recover_transaction_id(packet)?;
    let reply = krpc_error(&tid, 203, b"invalid bencode", None);
    limiter.take_reply_budget(reply.len(), now).then_some(reply)
}

pub(super) struct InboundLimiter {
    ips: HashMap<IpAddr, QueryBucket>,
    reply_tokens: f64,
    reply_refilled: Instant,
}

struct QueryBucket {
    tokens: f64,
    refilled: Instant,
    blocked_until: Option<Instant>,
}

impl InboundLimiter {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            ips: HashMap::new(),
            reply_tokens: REPLY_BYTES_PER_SEC,
            reply_refilled: now,
        }
    }

    pub(super) fn allow(&mut self, ip: IpAddr, now: Instant) -> bool {
        let ip = host_prefix(ip);
        if self.ips.len() >= MAX_TRACKED_QUERY_IPS && !self.ips.contains_key(&ip) {
            self.make_room(now);
        }
        let bucket = self.ips.entry(ip).or_insert(QueryBucket {
            tokens: QUERY_BURST,
            refilled: now,
            blocked_until: None,
        });
        if let Some(until) = bucket.blocked_until {
            if now < until {
                return false;
            }
            bucket.blocked_until = None;
            bucket.tokens = QUERY_BURST;
        }
        let elapsed = now.duration_since(bucket.refilled).as_secs_f64();
        bucket.refilled = now;
        bucket.tokens = (bucket.tokens + elapsed * QUERY_RATE_PER_SEC).min(QUERY_BURST);
        if bucket.tokens < 1.0 {
            bucket.blocked_until = Some(now + QUERY_BLOCK);
            return false;
        }
        bucket.tokens -= 1.0;
        true
    }

    fn make_room(&mut self, now: Instant) {
        self.ips.retain(|_, b| {
            b.blocked_until.is_some_and(|t| t > now)
                || now.duration_since(b.refilled) < Duration::from_secs(10)
        });
        if self.ips.len() < MAX_TRACKED_QUERY_IPS {
            return;
        }
        let mut by_age: Vec<((bool, Instant), IpAddr)> = self
            .ips
            .iter()
            .map(|(ip, bucket)| {
                let blocked = bucket.blocked_until.is_some_and(|t| t > now);
                ((blocked, bucket.refilled), *ip)
            })
            .collect();
        let evict = (MAX_TRACKED_QUERY_IPS / 8).max(1).min(by_age.len());
        by_age.select_nth_unstable_by_key(evict - 1, |(rank, _)| *rank);
        for (_, ip) in &by_age[..evict] {
            self.ips.remove(ip);
        }
    }

    pub(super) fn take_reply_budget(&mut self, bytes: usize, now: Instant) -> bool {
        let elapsed = now.duration_since(self.reply_refilled).as_secs_f64();
        self.reply_refilled = now;
        self.reply_tokens =
            (self.reply_tokens + elapsed * REPLY_BYTES_PER_SEC).min(REPLY_BYTES_PER_SEC);
        if self.reply_tokens < bytes as f64 {
            return false;
        }
        self.reply_tokens -= bytes as f64;
        true
    }
}

pub(super) fn recover_transaction_id(packet: &[u8]) -> Option<Vec<u8>> {
    let marker = b"1:t";
    let start = packet.windows(marker.len()).position(|w| w == marker)? + marker.len();
    let mut colon = start;
    while colon < packet.len() && packet[colon].is_ascii_digit() {
        colon += 1;
    }
    if colon == start || colon >= packet.len() || packet[colon] != b':' {
        return None;
    }
    let len = std::str::from_utf8(&packet[start..colon])
        .ok()?
        .parse::<usize>()
        .ok()?;
    if len == 0 || len > 32 || colon + 1 + len > packet.len() {
        return None;
    }
    Some(packet[colon + 1..colon + 1 + len].to_vec())
}
