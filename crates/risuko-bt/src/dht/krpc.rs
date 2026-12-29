use std::net::{IpAddr, SocketAddr};

use rand::RngExt;

use super::address::{public_dht_endpoint, valid_routing_addr};
use super::CROSS_FAMILY_MIN_NODES;
use crate::bencode::{encode_to_vec, Value};
use crate::core::peer_id::{parse_version_part, PEER_ID_PREFIX};
use crate::core::Id20;
use crate::external_ip::{ExternalIp, Route, Source};
use crate::tracker::compact;

#[cfg(test)]
mod tests;

const fn version_byte(part: &str) -> u8 {
    let value = parse_version_part(part);
    if value > 255 {
        255
    } else {
        value as u8
    }
}

pub(super) const DHT_VERSION: [u8; 4] = [
    PEER_ID_PREFIX[1],
    PEER_ID_PREFIX[2],
    version_byte(env!("CARGO_PKG_VERSION_MAJOR")),
    version_byte(env!("CARGO_PKG_VERSION_MINOR")),
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Want {
    V4,
    V6,
    Both,
}

pub(super) fn want_families(
    target_v6: Option<bool>,
    v6_usable: bool,
    live4: usize,
    live6: usize,
) -> Want {
    match target_v6 {
        Some(false) if v6_usable && live6 < CROSS_FAMILY_MIN_NODES => Want::Both,
        Some(false) => Want::V4,
        Some(true) if live4 < CROSS_FAMILY_MIN_NODES => Want::Both,
        Some(true) => Want::V6,
        None if v6_usable => Want::Both,
        None => Want::V4,
    }
}

const fn node_width(v6: bool) -> usize {
    20 + if v6 { compact::V6_LEN } else { compact::V4_LEN }
}

pub(super) fn parse_compact_nodes(bytes: &[u8], v6: bool) -> Vec<(Id20, SocketAddr)> {
    bytes
        .chunks_exact(node_width(v6))
        .filter_map(|chunk| {
            let (id, addr) = chunk.split_at(20);
            let id = Id20::from_slice(id).ok()?;
            let addr = compact::decode(addr)?;
            valid_routing_addr(addr).then_some((id, addr))
        })
        .collect()
}

pub(super) fn compact_nodes(
    nodes: impl IntoIterator<Item = (Id20, SocketAddr)>,
    v6: bool,
) -> Vec<u8> {
    let mut out = Vec::new();
    for (id, addr) in nodes {
        if v6 == addr.is_ipv6() {
            out.extend_from_slice(id.as_bytes());
            out.extend_from_slice(&compact::encode(addr));
        }
    }
    out
}

pub(super) fn random_transaction_id() -> [u8; 8] {
    let mut txn = [0u8; 8];
    rand::rng().fill(&mut txn);
    txn
}

fn bytes(value: &[u8]) -> Value {
    Value::Bytes(value.to_vec())
}

fn query(txn: &[u8], method: &str, args: Vec<(Vec<u8>, Value)>, read_only: bool) -> Vec<u8> {
    let mut fields = vec![
        (b"a".to_vec(), Value::Dict(args)),
        (b"q".to_vec(), bytes(method.as_bytes())),
        (b"t".to_vec(), bytes(txn)),
        (b"v".to_vec(), bytes(&DHT_VERSION)),
        (b"y".to_vec(), bytes(b"q")),
    ];
    if read_only {
        fields.push((b"ro".to_vec(), Value::Int(1)));
    }
    encode_to_vec(&Value::Dict(fields))
}

pub(super) fn build_ping(txn: &[u8], our_id: &Id20) -> Vec<u8> {
    let args = vec![(b"id".to_vec(), bytes(our_id.as_bytes()))];
    query(txn, "ping", args, false)
}

pub(super) fn build_get_peers(
    txn: &[u8],
    our_id: &Id20,
    info_hash: &Id20,
    families: Want,
    read_only: bool,
) -> Vec<u8> {
    let mut want = Vec::new();
    if families != Want::V6 {
        want.push(bytes(b"n4"));
    }
    if families != Want::V4 {
        want.push(bytes(b"n6"));
    }
    let args = vec![
        (b"id".to_vec(), bytes(our_id.as_bytes())),
        (b"info_hash".to_vec(), bytes(info_hash.as_bytes())),
        (b"want".to_vec(), Value::List(want)),
    ];
    query(txn, "get_peers", args, read_only)
}

pub(super) fn build_announce_peer(
    txn: &[u8],
    our_id: &Id20,
    info_hash: &Id20,
    port: u16,
    token: &[u8],
) -> Vec<u8> {
    let args = vec![
        (b"id".to_vec(), bytes(our_id.as_bytes())),
        (b"implied_port".to_vec(), Value::Int(0)),
        (b"info_hash".to_vec(), bytes(info_hash.as_bytes())),
        (b"port".to_vec(), Value::Int(port.into())),
        (b"token".to_vec(), bytes(token)),
    ];
    query(txn, "announce_peer", args, false)
}

#[derive(Debug)]
pub(super) struct GetPeers {
    pub(super) responder: Option<Id20>,
    pub(super) peers: Vec<SocketAddr>,
    pub(super) nodes: Vec<(Id20, SocketAddr)>,
    pub(super) token: Option<Vec<u8>>,
}

pub(super) fn parse_get_peers_response(body: &Value) -> Option<GetPeers> {
    let reply = body.get(b"r")?;
    reply.as_dict()?;
    let field = |key: &[u8]| reply.get(key).and_then(Value::as_bytes);
    let peers = reply
        .get(b"values")
        .and_then(Value::as_list)
        .into_iter()
        .flatten()
        .filter_map(|value| compact::decode(value.as_bytes()?))
        .filter(|peer| public_dht_endpoint(*peer))
        .collect();
    let mut nodes = Vec::new();
    for (key, v6) in [(b"nodes".as_slice(), false), (b"nodes6".as_slice(), true)] {
        if let Some(list) = field(key) {
            nodes.extend(parse_compact_nodes(list, v6));
        }
    }
    Some(GetPeers {
        responder: field(b"id").and_then(|id| Id20::from_slice(id).ok()),
        peers,
        nodes,
        token: field(b"token").map(<[u8]>::to_vec),
    })
}

pub(super) fn krpc_error(
    tid: &[u8],
    code: i64,
    message: &'static [u8],
    requester: Option<SocketAddr>,
) -> Vec<u8> {
    let mut fields = vec![
        (
            b"e".to_vec(),
            Value::List(vec![Value::Int(code), Value::Bytes(message.to_vec())]),
        ),
        (b"t".to_vec(), Value::Bytes(tid.to_vec())),
        (b"v".to_vec(), Value::Bytes(DHT_VERSION.to_vec())),
        (b"y".to_vec(), Value::Bytes(b"e".to_vec())),
    ];
    if let Some(requester) = requester {
        fields.push((b"ip".to_vec(), Value::Bytes(compact_requester(requester))));
    }
    encode_to_vec(&Value::Dict(fields))
}

pub(super) fn compact_requester(from: SocketAddr) -> Vec<u8> {
    compact::encode(crate::net::canonical_addr(from))
}

fn reported_external_ip(body: &Value) -> Option<IpAddr> {
    let bytes = body.get(b"ip")?.as_bytes()?;
    match bytes.len() {
        6 | 18 => crate::net::ip_from_bytes(&bytes[..bytes.len() - 2]),
        _ => None,
    }
}

pub(super) fn note_reported_ip(external: &ExternalIp, body: &Value, from: SocketAddr) {
    if !public_dht_endpoint(from) {
        return;
    }
    if let Some(observed) = reported_external_ip(body) {
        external.vote(observed, Source::Dht, from.ip(), Route::Direct);
    }
}
