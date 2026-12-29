use std::net::SocketAddr;
use std::sync::Arc;

use risuko_util::sync::Mutex;

use super::address::public_dht_endpoint;
use super::krpc::{compact_nodes, compact_requester, krpc_error, DHT_VERSION};
use super::store::{PeerStore, TokenState};
use super::table::{RoutingLiveness, RoutingTable};
use super::K;
use crate::bencode::{encode_to_vec, Value};
use crate::core::Id20;
use crate::tracker::compact;

#[cfg(test)]
mod tests;

const MAX_KRPC_RESPONSE_BYTES: usize = 1024;

#[derive(Debug)]
pub(super) struct InboundDhtState {
    routing: Arc<Mutex<RoutingTable>>,
    routing6: Arc<Mutex<RoutingTable>>,
    pub(super) peers: Mutex<PeerStore>,
    tokens: Mutex<TokenState>,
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
            peers: Mutex::default(),
            tokens: Mutex::new(TokenState::new()),
        }
    }

    pub(super) fn table(&self, v6: bool) -> &Mutex<RoutingTable> {
        if v6 {
            &self.routing6
        } else {
            &self.routing
        }
    }

    pub(super) fn node_id(&self, v6: bool) -> Id20 {
        self.table(v6).lock().our_id
    }

    pub(super) fn set_private(&self, hash: Id20, private: bool) {
        self.peers.lock().set_private(hash, private);
    }

    pub(super) fn is_private(&self, hash: &Id20) -> bool {
        self.peers.lock().private.contains(hash)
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

    fn closest_nodes(&self, target: &Id20, want: Families) -> Vec<(&'static str, Value)> {
        [(want.v4, false, "nodes"), (want.v6, true, "nodes6")]
            .into_iter()
            .filter(|(wanted, _, _)| *wanted)
            .map(|(_, v6, key)| {
                let nodes = self.table(v6).lock().closest_good_nodes(target, K);
                (key, Value::Bytes(compact_nodes(nodes, v6)))
            })
            .collect()
    }
}

#[derive(Clone, Copy)]
struct Families {
    v4: bool,
    v6: bool,
}

fn wanted_families(args: &Value, from: SocketAddr) -> Families {
    let Some(want) = args.get(b"want").and_then(Value::as_list) else {
        return Families {
            v4: from.is_ipv4(),
            v6: from.is_ipv6(),
        };
    };
    let has = |family: &[u8]| want.iter().any(|item| item.as_bytes() == Some(family));
    Families {
        v4: has(b"n4"),
        v6: has(b"n6"),
    }
}

fn id_argument(args: &Value, key: &[u8]) -> Option<Id20> {
    args.get(key)
        .and_then(Value::as_bytes)
        .and_then(|bytes| Id20::from_slice(bytes).ok())
}

enum Answer {
    Body {
        fields: Vec<(&'static str, Value)>,
        peers: Vec<SocketAddr>,
    },
    Error(i64, &'static [u8]),
}

impl Answer {
    fn fields(fields: Vec<(&'static str, Value)>) -> Self {
        Self::Body {
            fields,
            peers: Vec::new(),
        }
    }
}

fn answer(query: &[u8], args: &Value, from: SocketAddr, server: &InboundDhtState) -> Answer {
    match query {
        b"ping" => Answer::fields(Vec::new()),
        b"find_node" => match id_argument(args, b"target") {
            Some(target) => {
                Answer::fields(server.closest_nodes(&target, wanted_families(args, from)))
            }
            None => Answer::Error(203, b"invalid target"),
        },
        b"get_peers" => {
            let Some(hash) = id_argument(args, b"info_hash") else {
                return Answer::Error(203, b"invalid info_hash");
            };
            let token = server.tokens.lock().token_for(from);
            let mut fields = vec![("token", Value::Bytes(token))];
            fields.extend(server.closest_nodes(&hash, wanted_families(args, from)));
            let peers = server.peers.lock().get(hash, from.is_ipv6());
            Answer::Body { fields, peers }
        }
        b"announce_peer" => announce(args, from, server),
        _ => Answer::Error(204, b"method unknown"),
    }
}

fn announce(args: &Value, from: SocketAddr, server: &InboundDhtState) -> Answer {
    let Some(hash) = id_argument(args, b"info_hash") else {
        return Answer::Error(203, b"invalid info_hash");
    };
    let Some(token) = args.get(b"token").and_then(Value::as_bytes) else {
        return Answer::Error(203, b"missing token");
    };
    if !server.tokens.lock().is_valid(from, token) {
        return Answer::Error(203, b"invalid token");
    }
    let is_implied = args
        .get(b"implied_port")
        .and_then(Value::as_int)
        .is_some_and(|implied| implied != 0);
    let port = if is_implied {
        from.port()
    } else {
        args.get(b"port")
            .and_then(Value::as_int)
            .and_then(|port| u16::try_from(port).ok())
            .unwrap_or(0)
    };
    if port == 0 {
        return Answer::Error(203, b"invalid port");
    }
    server
        .peers
        .lock()
        .add(hash, SocketAddr::new(from.ip(), port));
    Answer::fields(Vec::new())
}

fn dict(fields: Vec<(&'static str, Value)>) -> Value {
    Value::Dict(
        fields
            .into_iter()
            .map(|(key, value)| (key.as_bytes().to_vec(), value))
            .collect(),
    )
}

// Encodes the response with as many of the peers as fit one datagram
fn encode_response(
    mut body: Vec<(&'static str, Value)>,
    peers: Vec<SocketAddr>,
    tid: &[u8],
    from: SocketAddr,
) -> Vec<u8> {
    let message = |body: Vec<(&'static str, Value)>| {
        encode_to_vec(&dict(vec![
            ("ip", Value::Bytes(compact_requester(from))),
            ("r", dict(body)),
            ("t", Value::Bytes(tid.to_vec())),
            ("v", Value::Bytes(DHT_VERSION.to_vec())),
            ("y", Value::Bytes(b"r".to_vec())),
        ]))
    };
    let Some(first) = peers.first() else {
        return message(body);
    };
    // "18:" or "6:" ahead of the address, and "6:valuesl" + "e" around the list
    let entry = if first.is_ipv6() { 21 } else { 8 };
    let room = MAX_KRPC_RESPONSE_BYTES.saturating_sub(message(body.clone()).len() + 10);
    let values: Vec<Value> = peers
        .into_iter()
        .take(room / entry)
        .map(|peer| Value::Bytes(compact::encode(peer)))
        .collect();
    body.push(("values", Value::List(values)));
    message(body)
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
    let Some(args) = msg.get(b"a").filter(|args| args.as_dict().is_some()) else {
        return Some(krpc_error(tid, 203, b"missing arguments", None));
    };
    let Some(remote_id) = id_argument(args, b"id") else {
        return Some(krpc_error(tid, 203, b"invalid id", None));
    };
    if msg.get(b"ro").and_then(Value::as_int) != Some(1) {
        server.add_routing(remote_id, from);
    }
    Some(match answer(query, args, from, server) {
        Answer::Body { mut fields, peers } => {
            let our_id = server.node_id(from.is_ipv6());
            fields.insert(0, ("id", Value::Bytes(our_id.as_bytes().to_vec())));
            encode_response(fields, peers, tid, from)
        }
        Answer::Error(code, reason) => krpc_error(tid, code, reason, Some(from)),
    })
}
