use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};

use rand::RngExt;

use super::table::{public_dht_endpoint, valid_routing_addr};
use super::CROSS_FAMILY_MIN_NODES;
use crate::bencode::{encode_to_vec, Value};
use crate::core::peer_id::{parse_version_part, PEER_ID_PREFIX};
use crate::core::Id20;
use crate::external_ip::{ExternalIp, Route, Source};

#[cfg(test)]
mod tests;

type GetPeersResponseBody = (
    Option<Id20>,
    Vec<SocketAddr>,
    Vec<(Id20, SocketAddr)>,
    Option<Vec<u8>>,
);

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

pub(super) fn parse_compact_nodes(bytes: &[u8], v6: bool) -> Vec<(Id20, SocketAddr)> {
    let width = if v6 { 38 } else { 26 };
    bytes
        .chunks_exact(width)
        .filter_map(|chunk| {
            let id = Id20::from_slice(&chunk[..20]).ok()?;
            let addr = if v6 {
                let mut octets = [0u8; 16];
                octets.copy_from_slice(&chunk[20..36]);
                let ip = Ipv6Addr::from(octets);
                let port = u16::from_be_bytes([chunk[36], chunk[37]]);
                SocketAddr::V6(SocketAddrV6::new(ip, port, 0, 0))
            } else {
                let ip = Ipv4Addr::new(chunk[20], chunk[21], chunk[22], chunk[23]);
                let port = u16::from_be_bytes([chunk[24], chunk[25]]);
                SocketAddr::V4(SocketAddrV4::new(ip, port))
            };
            valid_routing_addr(addr).then_some((id, addr))
        })
        .collect()
}

pub(super) fn random_transaction_id() -> [u8; 8] {
    let mut txn = [0u8; 8];
    rand::rng().fill(&mut txn);
    txn
}

pub(super) fn build_announce_peer(
    txn: &[u8],
    our_id: &Id20,
    info_hash: &Id20,
    port: u16,
    token: &[u8],
) -> Vec<u8> {
    let args = Value::Dict(vec![
        (b"id".to_vec(), Value::Bytes(our_id.as_bytes().to_vec())),
        (b"implied_port".to_vec(), Value::Int(0)),
        (
            b"info_hash".to_vec(),
            Value::Bytes(info_hash.as_bytes().to_vec()),
        ),
        (b"port".to_vec(), Value::Int(port as i64)),
        (b"token".to_vec(), Value::Bytes(token.to_vec())),
    ]);
    let msg = Value::Dict(vec![
        (b"a".to_vec(), args),
        (b"q".to_vec(), Value::Bytes(b"announce_peer".to_vec())),
        (b"t".to_vec(), Value::Bytes(txn.to_vec())),
        (b"v".to_vec(), Value::Bytes(DHT_VERSION.to_vec())),
        (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
    ]);
    encode_to_vec(&msg)
}

#[cfg(test)]
fn build_get_peers(txn: u16, our_id: &Id20, info_hash: &Id20) -> Vec<u8> {
    build_get_peers_bytes(&txn.to_be_bytes(), our_id, info_hash, Want::Both, false)
}

pub(super) fn build_ping_bytes(txn: &[u8], our_id: &Id20) -> Vec<u8> {
    let args = Value::Dict(vec![(
        b"id".to_vec(),
        Value::Bytes(our_id.as_bytes().to_vec()),
    )]);
    encode_to_vec(&Value::Dict(vec![
        (b"a".to_vec(), args),
        (b"q".to_vec(), Value::Bytes(b"ping".to_vec())),
        (b"t".to_vec(), Value::Bytes(txn.to_vec())),
        (b"v".to_vec(), Value::Bytes(DHT_VERSION.to_vec())),
        (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
    ]))
}

pub(super) fn build_get_peers_bytes(
    txn: &[u8],
    our_id: &Id20,
    info_hash: &Id20,
    families: Want,
    read_only: bool,
) -> Vec<u8> {
    let mut want = Vec::new();
    if families != Want::V6 {
        want.push(Value::Bytes(b"n4".to_vec()));
    }
    if families != Want::V4 {
        want.push(Value::Bytes(b"n6".to_vec()));
    }
    let args = Value::Dict(vec![
        (b"id".to_vec(), Value::Bytes(our_id.as_bytes().to_vec())),
        (
            b"info_hash".to_vec(),
            Value::Bytes(info_hash.as_bytes().to_vec()),
        ),
        (b"want".to_vec(), Value::List(want)),
    ]);
    let mut fields = vec![
        (b"a".to_vec(), args),
        (b"q".to_vec(), Value::Bytes(b"get_peers".to_vec())),
        (b"t".to_vec(), Value::Bytes(txn.to_vec())),
        (b"v".to_vec(), Value::Bytes(DHT_VERSION.to_vec())),
        (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
    ];
    if read_only {
        fields.push((b"ro".to_vec(), Value::Int(1)));
    }
    encode_to_vec(&Value::Dict(fields))
}

pub(super) fn parse_get_peers_response(body: &Value) -> Option<GetPeersResponseBody> {
    let r_val = body.get(b"r")?;
    r_val.as_dict()?;
    let responder_id = r_val
        .get(b"id")
        .and_then(|v| v.as_bytes())
        .and_then(|b| Id20::from_slice(b).ok());
    let mut peers: Vec<SocketAddr> = Vec::new();
    if let Some(values) = r_val.get(b"values").and_then(|v| v.as_list()) {
        for v in values {
            if let Some(b) = v.as_bytes() {
                match b.len() {
                    6 => {
                        let ip = Ipv4Addr::new(b[0], b[1], b[2], b[3]);
                        let port = u16::from_be_bytes([b[4], b[5]]);
                        let addr = SocketAddr::V4(SocketAddrV4::new(ip, port));
                        if public_dht_endpoint(addr) {
                            peers.push(addr);
                        }
                    }
                    18 => {
                        let mut o = [0u8; 16];
                        o.copy_from_slice(&b[..16]);
                        let ip = Ipv6Addr::from(o);
                        let port = u16::from_be_bytes([b[16], b[17]]);
                        let addr = SocketAddr::V6(SocketAddrV6::new(ip, port, 0, 0));
                        if public_dht_endpoint(addr) {
                            peers.push(addr);
                        }
                    }
                    _ => {}
                }
            }
        }
    }
    let mut nodes: Vec<(Id20, SocketAddr)> = Vec::new();
    if let Some(n) = r_val.get(b"nodes").and_then(|v| v.as_bytes()) {
        nodes.extend(parse_compact_nodes(n, false));
    }
    if let Some(n6) = r_val.get(b"nodes6").and_then(|v| v.as_bytes()) {
        nodes.extend(parse_compact_nodes(n6, true));
    }
    let token = r_val
        .get(b"token")
        .and_then(|v| v.as_bytes())
        .map(|b| b.to_vec());
    Some((responder_id, peers, nodes, token))
}

pub(super) fn compact_peer(addr: SocketAddr) -> Vec<u8> {
    let mut out = Vec::with_capacity(match addr {
        SocketAddr::V4(_) => 6,
        SocketAddr::V6(_) => 18,
    });
    match addr {
        SocketAddr::V4(a) => out.extend_from_slice(&a.ip().octets()),
        SocketAddr::V6(a) => out.extend_from_slice(&a.ip().octets()),
    }
    out.extend_from_slice(&addr.port().to_be_bytes());
    out
}

pub(super) fn compact_nodes(
    nodes: impl IntoIterator<Item = (Id20, SocketAddr)>,
    v6: bool,
) -> Vec<u8> {
    let width = if v6 { 38 } else { 26 };
    let mut out = Vec::new();
    for (id, addr) in nodes {
        if v6 != addr.is_ipv6() {
            continue;
        }
        out.reserve(width);
        out.extend_from_slice(id.as_bytes());
        out.extend_from_slice(&compact_peer(addr));
    }
    out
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
    compact_peer(crate::net::canonical_addr(from))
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
