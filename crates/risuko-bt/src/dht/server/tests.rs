use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV6};
use std::sync::Arc;
use std::time::{Duration, Instant};

use risuko_util::sync::Mutex;

use crate::bencode::{decode_all, Value};
use crate::core::Id20;
use crate::dht::address::public_dht_endpoint;
use crate::dht::krpc::{
    build_get_peers, parse_compact_nodes, parse_get_peers_response, GetPeers, Want,
};
use crate::dht::limiter::{
    is_query_packet, malformed_query_reply, InboundLimiter, MAX_TRACKED_QUERY_IPS, QUERY_BLOCK,
    QUERY_BURST, REPLY_BYTES_PER_SEC,
};
use crate::dht::node_id;
use crate::dht::server::{build_query_response, InboundDhtState, MAX_KRPC_RESPONSE_BYTES};
use crate::dht::store::{TokenState, MAX_PEERS_PER_HASH, MAX_PEERS_PER_IP, TOKEN_ROTATION};
use crate::dht::table::RoutingTable;
use crate::dht::test_support::{ip, routed};

#[test]
fn read_only_querier_is_answered_but_not_routed() {
    let our_id = Id20::from_slice(&[9u8; 20]).unwrap();
    let from: SocketAddr = "8.8.8.8:6000".parse().unwrap();
    for (read_only, routed) in [(true, 0), (false, 1)] {
        let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
        let mut fields = vec![
            (
                b"a".to_vec(),
                Value::Dict(vec![(b"id".to_vec(), Value::Bytes(vec![7u8; 20]))]),
            ),
            (b"q".to_vec(), Value::Bytes(b"ping".to_vec())),
            (b"t".to_vec(), Value::Bytes(b"ro".to_vec())),
            (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
        ];
        if read_only {
            fields.push((b"ro".to_vec(), Value::Int(1)));
        }
        let reply = build_query_response(&Value::Dict(fields), from, &state).unwrap();
        assert_eq!(
            decode_all(&reply)
                .unwrap()
                .get(b"y")
                .and_then(Value::as_bytes),
            Some(b"r" as &[u8])
        );
        assert_eq!(state.routing.lock().len(), routed, "read_only={read_only}");
    }
}

fn query_from(method: &[u8], args: Vec<(Vec<u8>, Value)>) -> Value {
    let mut all = vec![(b"id".to_vec(), Value::Bytes(vec![7u8; 20]))];
    all.extend(args);
    Value::Dict(vec![
        (b"a".to_vec(), Value::Dict(all)),
        (b"q".to_vec(), Value::Bytes(method.to_vec())),
        (b"t".to_vec(), Value::Bytes(b"ip".to_vec())),
        (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
    ])
}

#[test]
fn every_query_response_names_the_requester_in_a_top_level_ip_key() {
    let our_id = Id20::from_slice(&[9u8; 20]).unwrap();
    let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
    let hash = Value::Bytes(vec![5u8; 20]);
    let token = Value::Bytes(
        state
            .tokens
            .lock()
            .token_for("8.8.8.8:6000".parse().unwrap()),
    );
    let queries = [
        query_from(b"ping", vec![]),
        query_from(b"find_node", vec![(b"target".to_vec(), hash.clone())]),
        query_from(b"get_peers", vec![(b"info_hash".to_vec(), hash.clone())]),
        query_from(
            b"announce_peer",
            vec![
                (b"info_hash".to_vec(), hash),
                (b"port".to_vec(), Value::Int(6881)),
                (b"token".to_vec(), token),
            ],
        ),
    ];
    let from: SocketAddr = "8.8.8.8:6000".parse().unwrap();
    for query in &queries {
        let reply = decode_all(&build_query_response(query, from, &state).unwrap()).unwrap();
        assert_eq!(
            reply.get(b"y").and_then(Value::as_bytes),
            Some(b"r" as &[u8])
        );
        assert_eq!(
            reply.get(b"ip").and_then(Value::as_bytes),
            Some([8u8, 8, 8, 8, 0x17, 0x70].as_slice())
        );
        assert!(reply.get(b"r").and_then(|r| r.get(b"ip")).is_none());
    }
}

#[test]
fn the_requester_ip_is_six_bytes_for_v4_and_eighteen_for_v6() {
    let our_id = Id20::from_slice(&[9u8; 20]).unwrap();
    let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
    let ping = query_from(b"ping", vec![]);
    let ip_of = |from: &str| {
        let reply =
            decode_all(&build_query_response(&ping, from.parse().unwrap(), &state).unwrap())
                .unwrap();
        reply
            .get(b"ip")
            .and_then(Value::as_bytes)
            .map(<[u8]>::to_vec)
            .unwrap()
    };
    let v6 = ip_of("[2a00:1450:4001:80b::200e]:6881");
    assert_eq!(v6.len(), 18);
    assert_eq!(&v6[16..], &6881u16.to_be_bytes());
    assert_eq!(ip_of("[::ffff:8.8.4.4]:6881"), vec![8, 8, 4, 4, 0x1a, 0xe1]);
}

#[test]
fn errors_after_the_id_check_carry_the_ip_key_and_trimmed_responses_stay_valid() {
    let our_id = Id20::from_slice(&[9u8; 20]).unwrap();
    let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
    let from: SocketAddr = "[2a00:1450:4001:80b::200e]:6881".parse().unwrap();
    let ip_len = |bytes: &[u8]| {
        decode_all(bytes)
            .unwrap()
            .get(b"ip")
            .and_then(Value::as_bytes)
            .map(<[u8]>::len)
    };
    let post_id_errors = [
        query_from(b"nope", vec![]),
        query_from(b"find_node", vec![]),
        query_from(b"get_peers", vec![]),
        query_from(
            b"announce_peer",
            vec![(b"info_hash".to_vec(), Value::Bytes(vec![5u8; 20]))],
        ),
    ];
    for query in &post_id_errors {
        let bytes = build_query_response(query, from, &state).unwrap();
        let reply = decode_all(&bytes).unwrap();
        assert_eq!(
            reply.get(b"y").and_then(Value::as_bytes),
            Some(b"e".as_slice())
        );
        assert_eq!(ip_len(&bytes), Some(18));
    }
    let no_method = Value::Dict(vec![
        (b"t".to_vec(), Value::Bytes(b"ip".to_vec())),
        (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
    ]);
    let no_args = Value::Dict(vec![
        (b"q".to_vec(), Value::Bytes(b"ping".to_vec())),
        (b"t".to_vec(), Value::Bytes(b"ip".to_vec())),
        (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
    ]);
    let bad_id = Value::Dict(vec![
        (
            b"a".to_vec(),
            Value::Dict(vec![(b"id".to_vec(), Value::Bytes(vec![7u8; 3]))]),
        ),
        (b"q".to_vec(), Value::Bytes(b"ping".to_vec())),
        (b"t".to_vec(), Value::Bytes(b"ip".to_vec())),
        (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
    ]);
    for query in [no_method, no_args, bad_id] {
        let bytes = build_query_response(&query, from, &state).unwrap();
        let reply = decode_all(&bytes).unwrap();
        assert_eq!(
            reply.get(b"y").and_then(Value::as_bytes),
            Some(b"e".as_slice())
        );
        assert_eq!(ip_len(&bytes), None);
    }
    for index in 1..=60u8 {
        let id = Id20::from_slice(&[index; 20]).unwrap();
        state.add_routing(id, SocketAddr::from(([8, index, 8, 8], 6881)));
        state.add_routing(
            id,
            SocketAddr::new(
                IpAddr::V6(Ipv6Addr::new(0x2a00, u16::from(index), 0, 0, 0, 0, 0, 1)),
                6881,
            ),
        );
    }
    let hash = Value::Bytes(vec![5u8; 20]);
    let mut args = vec![(b"info_hash".to_vec(), hash)];
    args.push((
        b"want".to_vec(),
        Value::List(vec![
            Value::Bytes(b"n4".to_vec()),
            Value::Bytes(b"n6".to_vec()),
        ]),
    ));
    let bytes = build_query_response(&query_from(b"get_peers", args), from, &state).unwrap();
    assert!(bytes.len() <= MAX_KRPC_RESPONSE_BYTES);
    assert_eq!(
        decode_all(&bytes)
            .unwrap()
            .get(b"ip")
            .and_then(Value::as_bytes)
            .map(<[u8]>::len),
        Some(18)
    );
}

#[test]
fn inbound_ping_and_unknown_query() {
    let our_id = Id20::from_slice(&[9u8; 20]).unwrap();
    let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
    let remote = Id20::from_slice(&[7u8; 20]).unwrap();
    let ping = Value::Dict(vec![
        (
            b"a".to_vec(),
            Value::Dict(vec![(
                b"id".to_vec(),
                Value::Bytes(remote.as_bytes().to_vec()),
            )]),
        ),
        (b"q".to_vec(), Value::Bytes(b"ping".to_vec())),
        (b"t".to_vec(), Value::Bytes(b"abc".to_vec())),
        (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
    ]);
    let reply = build_query_response(&ping, "8.8.8.8:6000".parse().unwrap(), &state).unwrap();
    let reply = decode_all(&reply).unwrap();
    assert_eq!(
        reply.get(b"t").and_then(Value::as_bytes),
        Some(b"abc" as &[u8])
    );
    assert_eq!(
        reply.get(b"y").and_then(Value::as_bytes),
        Some(b"r" as &[u8])
    );
    assert_eq!(state.routing.lock().len(), 1);

    let mut unknown = ping.clone();
    if let Value::Dict(items) = &mut unknown {
        if let Some((_, value)) = items.iter_mut().find(|(key, _)| key == b"q") {
            *value = Value::Bytes(b"no_such_method".to_vec());
        }
    }
    let reply = decode_all(
        &build_query_response(&unknown, "127.0.0.1:6000".parse().unwrap(), &state).unwrap(),
    )
    .unwrap();
    assert_eq!(
        reply.get(b"y").and_then(Value::as_bytes),
        Some(b"e" as &[u8])
    );
    assert_eq!(
        reply
            .get(b"e")
            .and_then(Value::as_list)
            .and_then(|e| e.first())
            .and_then(Value::as_int),
        Some(204)
    );
}

#[test]
fn inbound_get_peers_token_and_announce() {
    let our_id = Id20::from_slice(&[9u8; 20]).unwrap();
    let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
    let remote = Id20::from_slice(&[7u8; 20]).unwrap();
    let hash = Id20::from_slice(&[3u8; 20]).unwrap();
    let from: SocketAddr = "127.0.0.1:6000".parse().unwrap();
    let get = Value::Dict(vec![
        (
            b"a".to_vec(),
            Value::Dict(vec![
                (b"id".to_vec(), Value::Bytes(remote.as_bytes().to_vec())),
                (
                    b"info_hash".to_vec(),
                    Value::Bytes(hash.as_bytes().to_vec()),
                ),
            ]),
        ),
        (b"q".to_vec(), Value::Bytes(b"get_peers".to_vec())),
        (b"t".to_vec(), Value::Bytes(b"g1".to_vec())),
        (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
    ]);
    let body = decode_all(&build_query_response(&get, from, &state).unwrap()).unwrap();
    let token = body
        .get(b"r")
        .and_then(|r| r.get(b"token"))
        .and_then(Value::as_bytes)
        .unwrap()
        .to_vec();
    let announce = Value::Dict(vec![
        (
            b"a".to_vec(),
            Value::Dict(vec![
                (b"id".to_vec(), Value::Bytes(remote.as_bytes().to_vec())),
                (
                    b"info_hash".to_vec(),
                    Value::Bytes(hash.as_bytes().to_vec()),
                ),
                (b"port".to_vec(), Value::Int(6881)),
                (b"token".to_vec(), Value::Bytes(token)),
            ]),
        ),
        (b"q".to_vec(), Value::Bytes(b"announce_peer".to_vec())),
        (b"t".to_vec(), Value::Bytes(b"a1".to_vec())),
        (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
    ]);
    let reply = decode_all(&build_query_response(&announce, from, &state).unwrap()).unwrap();
    assert_eq!(
        reply.get(b"y").and_then(Value::as_bytes),
        Some(b"r" as &[u8])
    );
    assert_eq!(
        state.peers.lock().get(hash, false),
        vec!["127.0.0.1:6881".parse().unwrap()]
    );
}

#[test]
fn inbound_get_peers_values_follow_transport_not_want() {
    let our_id = Id20::from_slice(&[9u8; 20]).unwrap();
    let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
    let remote = Id20::from_slice(&[7u8; 20]).unwrap();
    let hash = Id20::from_slice(&[3u8; 20]).unwrap();
    state
        .peers
        .lock()
        .add(hash, "192.0.2.1:6881".parse().unwrap());
    state
        .peers
        .lock()
        .add(hash, "[2001:db8::1]:6881".parse().unwrap());

    let request = Value::Dict(vec![
        (
            b"a".to_vec(),
            Value::Dict(vec![
                (b"id".to_vec(), Value::Bytes(remote.as_bytes().to_vec())),
                (
                    b"info_hash".to_vec(),
                    Value::Bytes(hash.as_bytes().to_vec()),
                ),
                (
                    b"want".to_vec(),
                    Value::List(vec![Value::Bytes(b"n6".to_vec())]),
                ),
            ]),
        ),
        (b"q".to_vec(), Value::Bytes(b"get_peers".to_vec())),
        (b"t".to_vec(), Value::Bytes(b"g6".to_vec())),
        (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
    ]);
    let reply = decode_all(
        &build_query_response(&request, "127.0.0.1:6000".parse().unwrap(), &state).unwrap(),
    )
    .unwrap();
    let response = reply.get(b"r").unwrap();
    let values = response.get(b"values").and_then(Value::as_list).unwrap();
    assert_eq!(values.len(), 1);
    assert_eq!(values[0].as_bytes().unwrap().len(), 6);
    assert!(response.get(b"nodes6").is_some());
    assert!(response.get(b"nodes").is_none());
}

#[test]
fn inbound_get_peers_response_stays_within_udp_budget() {
    let our_id = Id20::from_slice(&[9u8; 20]).unwrap();
    let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
    let remote = Id20::from_slice(&[7u8; 20]).unwrap();
    let hash = Id20::from_slice(&[3u8; 20]).unwrap();
    for port in 1..2000u16 {
        state.peers.lock().add(
            hash,
            SocketAddr::new(Ipv4Addr::new(192, 0, 2, 1).into(), port),
        );
    }
    let request = Value::Dict(vec![
        (
            b"a".to_vec(),
            Value::Dict(vec![
                (b"id".to_vec(), Value::Bytes(remote.as_bytes().to_vec())),
                (
                    b"info_hash".to_vec(),
                    Value::Bytes(hash.as_bytes().to_vec()),
                ),
                (
                    b"want".to_vec(),
                    Value::List(vec![Value::Bytes(b"n4".to_vec())]),
                ),
            ]),
        ),
        (b"q".to_vec(), Value::Bytes(b"get_peers".to_vec())),
        (b"t".to_vec(), Value::Bytes(b"aa".to_vec())),
        (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
    ]);
    let encoded =
        build_query_response(&request, "127.0.0.1:6881".parse().unwrap(), &state).unwrap();
    assert!(encoded.len() <= MAX_KRPC_RESPONSE_BYTES);
    assert!(decode_all(&encoded).unwrap().get(b"r").is_some());
}

#[test]
fn private_hashes_are_not_stored() {
    let our_id = Id20::from_slice(&[9u8; 20]).unwrap();
    let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
    let hash = Id20::from_slice(&[3u8; 20]).unwrap();
    state.set_private(hash, true);
    state
        .peers
        .lock()
        .add(hash, "127.0.0.1:6881".parse().unwrap());
    assert!(state.peers.lock().get(hash, false).is_empty());
}

#[test]
fn unknown_get_peers_does_not_create_empty_store_bucket() {
    let our_id = Id20::from_slice(&[9u8; 20]).unwrap();
    let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
    let hash = Id20::from_slice(&[3u8; 20]).unwrap();

    assert!(state.peers.lock().get(hash, false).is_empty());
    assert!(!state.peers.lock().contains(&hash));
}

#[test]
fn private_hashes_follow_normal_dht_response_without_storage() {
    let our_id = Id20::from_slice(&[9u8; 20]).unwrap();
    let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
    let remote = Id20::from_slice(&[7u8; 20]).unwrap();
    let hash = Id20::from_slice(&[3u8; 20]).unwrap();
    let from: SocketAddr = "8.8.8.8:6000".parse().unwrap();
    state.set_private(hash, true);

    let token = state.tokens.lock().token_for(from);
    for (query, tid) in [
        (b"get_peers".as_slice(), b"g1".as_slice()),
        (b"announce_peer".as_slice(), b"a1".as_slice()),
    ] {
        let request = Value::Dict(vec![
            (
                b"a".to_vec(),
                Value::Dict(vec![
                    (b"id".to_vec(), Value::Bytes(remote.as_bytes().to_vec())),
                    (
                        b"info_hash".to_vec(),
                        Value::Bytes(hash.as_bytes().to_vec()),
                    ),
                    (b"port".to_vec(), Value::Int(6881)),
                    (b"token".to_vec(), Value::Bytes(token.clone())),
                ]),
            ),
            (b"q".to_vec(), Value::Bytes(query.to_vec())),
            (b"t".to_vec(), Value::Bytes(tid.to_vec())),
            (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
        ]);
        let reply = decode_all(&build_query_response(&request, from, &state).unwrap()).unwrap();
        assert_eq!(
            reply.get(b"y").and_then(Value::as_bytes),
            Some(b"r" as &[u8])
        );
        assert!(reply.get(b"e").is_none());
    }
    assert_eq!(state.routing.lock().len(), 1);
    assert!(!state.peers.lock().contains(&hash));
}

#[test]
fn announce_peer_treats_any_nonzero_implied_port_as_implied() {
    let our_id = Id20::from_slice(&[9u8; 20]).unwrap();
    let remote = Id20::from_slice(&[7u8; 20]).unwrap();
    let hash = Id20::from_slice(&[3u8; 20]).unwrap();
    let from: SocketAddr = "8.8.4.4:6000".parse().unwrap();
    for (implied, expected_port) in [(0, 6881), (1, 6000), (2, 6000), (-1, 6000)] {
        let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
        let token = state.tokens.lock().token_for(from);
        let request = Value::Dict(vec![
            (
                b"a".to_vec(),
                Value::Dict(vec![
                    (b"id".to_vec(), Value::Bytes(remote.as_bytes().to_vec())),
                    (b"implied_port".to_vec(), Value::Int(implied)),
                    (
                        b"info_hash".to_vec(),
                        Value::Bytes(hash.as_bytes().to_vec()),
                    ),
                    (b"port".to_vec(), Value::Int(6881)),
                    (b"token".to_vec(), Value::Bytes(token)),
                ]),
            ),
            (b"q".to_vec(), Value::Bytes(b"announce_peer".to_vec())),
            (b"t".to_vec(), Value::Bytes(b"imp".to_vec())),
            (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
        ]);
        let reply = decode_all(&build_query_response(&request, from, &state).unwrap()).unwrap();
        assert_eq!(
            reply.get(b"y").and_then(Value::as_bytes),
            Some(b"r" as &[u8]),
            "implied_port={implied}"
        );
        assert_eq!(
            state.peers.lock().get(hash, false),
            vec![SocketAddr::new(from.ip(), expected_port)],
            "implied_port={implied}"
        );
    }
}

#[test]
fn inbound_limiter_blocks_bursts_and_recovers() {
    let t0 = Instant::now();
    let mut limiter = InboundLimiter::new(t0);
    let ip: IpAddr = "192.0.2.9".parse().unwrap();
    let allowed = (0..50).filter(|_| limiter.allow(ip, t0)).count();
    assert_eq!(allowed, QUERY_BURST as usize);
    assert!(!limiter.allow(ip, t0 + Duration::from_secs(60)));
    assert!(limiter.allow(ip, t0 + QUERY_BLOCK + Duration::from_secs(1)));
    assert!(limiter.allow("192.0.2.10".parse().unwrap(), t0));
    assert!(limiter.take_reply_budget(1024, t0));
    assert!(!limiter.take_reply_budget(64 * 1024, t0));
}

#[test]
fn malformed_query_replies_share_the_global_reply_budget() {
    let t0 = Instant::now();
    let packet = b"d1:t2:ab1:y1:qXe";
    let ip: IpAddr = "192.0.2.9".parse().unwrap();

    let mut limiter = InboundLimiter::new(t0);
    assert!(malformed_query_reply(packet, ip, &mut limiter, t0).is_some());
    assert!(malformed_query_reply(b"d1:t2:ab1:y1:rXe", ip, &mut limiter, t0).is_none());

    let mut limiter = InboundLimiter::new(t0);
    assert!(limiter.take_reply_budget(REPLY_BYTES_PER_SEC as usize, t0));
    let other: IpAddr = "192.0.2.10".parse().unwrap();
    assert!(malformed_query_reply(packet, other, &mut limiter, t0).is_none());
    assert!(
        malformed_query_reply(packet, other, &mut limiter, t0 + Duration::from_secs(1)).is_some()
    );
}

#[test]
fn peer_store_caps_per_ip_and_per_hash() {
    let our_id = Id20::from_slice(&[9u8; 20]).unwrap();
    let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
    let hash = Id20::from_slice(&[3u8; 20]).unwrap();
    let other = Id20::from_slice(&[4u8; 20]).unwrap();
    state
        .peers
        .lock()
        .add(other, "198.51.100.1:1000".parse().unwrap());
    for port in 1000..1100 {
        state
            .peers
            .lock()
            .add(hash, SocketAddr::from(([203, 0, 113, 5], port)));
    }
    assert_eq!(state.peers.lock().get(hash, false).len(), MAX_PEERS_PER_IP);
    for i in 0..1000u32 {
        let b = i.to_be_bytes();
        state
            .peers
            .lock()
            .add(hash, SocketAddr::from(([10, b[1], b[2], b[3]], 6881)));
    }
    assert_eq!(
        state.peers.lock().get(hash, false).len(),
        MAX_PEERS_PER_HASH
    );
    assert_eq!(state.peers.lock().get(other, false).len(), 1);
}

#[test]
fn undecodable_non_query_packets_get_no_error_reply() {
    assert!(is_query_packet(b"d1:t2:ab1:y1:q"));
    assert!(!is_query_packet(b"d1:t2:ab1:y1:r"));
}

#[test]
fn read_only_flag_is_set_for_proxied_queries() {
    let id = Id20::from_slice(&[1u8; 20]).unwrap();
    let ro = decode_all(&build_get_peers(b"ab", &id, &id, Want::V4, true)).unwrap();
    assert_eq!(ro.get(b"ro").and_then(Value::as_int), Some(1));
    let rw = decode_all(&build_get_peers(b"ab", &id, &id, Want::V4, false)).unwrap();
    assert!(rw.get(b"ro").is_none());
}

#[test]
fn tokens_expire_after_ten_minutes_when_the_node_was_idle() {
    let addr: SocketAddr = "8.8.8.8:6000".parse().unwrap();
    let mut tokens = TokenState::new();
    let token = tokens.token_for(addr);
    assert!(tokens.is_valid(addr, &token));
    let Some(rotated) = Instant::now().checked_sub(TOKEN_ROTATION * 4) else {
        return;
    };
    tokens.rotated = rotated;
    assert!(!tokens.is_valid(addr, &token));
}

#[test]
fn token_rotation_keeps_its_schedule_after_a_late_call() {
    let addr: SocketAddr = "8.8.8.8:6000".parse().unwrap();
    let mut tokens = TokenState::new();
    let token = tokens.token_for(addr);
    tokens.rotated = Instant::now() - Duration::from_secs(9 * 60);
    assert!(tokens.is_valid(addr, &token));
    tokens.rotated -= Duration::from_secs(61);
    assert!(!tokens.is_valid(addr, &token));
}

#[test]
fn ipv4_mapped_ipv6_contacts_are_dropped_from_responses() {
    let mapped: Ipv6Addr = "::ffff:8.8.8.8".parse().unwrap();
    let global: Ipv6Addr = "2001:4860:4860::8888".parse().unwrap();
    let mut nodes6 = Vec::new();
    let mut values = Vec::new();
    for ip in [mapped, global] {
        nodes6.extend_from_slice(&[0x44u8; 20]);
        nodes6.extend_from_slice(&ip.octets());
        nodes6.extend_from_slice(&6881u16.to_be_bytes());
        let mut peer = ip.octets().to_vec();
        peer.extend_from_slice(&6881u16.to_be_bytes());
        values.push(Value::Bytes(peer));
    }
    let body = Value::Dict(vec![(
        b"r".to_vec(),
        Value::Dict(vec![
            (b"id".to_vec(), Value::Bytes(vec![0u8; 20])),
            (b"nodes6".to_vec(), Value::Bytes(nodes6)),
            (b"values".to_vec(), Value::List(values)),
        ]),
    )]);
    let GetPeers { peers, nodes, .. } = parse_get_peers_response(&body).unwrap();
    let expected = SocketAddr::V6(SocketAddrV6::new(global, 6881, 0, 0));
    assert_eq!(peers, vec![expected]);
    assert_eq!(nodes.len(), 1);
    assert_eq!(nodes[0].1, expected);
    assert!(!public_dht_endpoint(
        "[::ffff:8.8.8.8]:6881".parse().unwrap()
    ));
    assert!(!public_dht_endpoint("[::8.8.8.8]:6881".parse().unwrap()));
}

#[test]
fn inbound_replies_do_not_relay_unverified_nodes() {
    let our_id = Id20::from_slice(&[9u8; 20]).unwrap();
    let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
    let find_node = |from: &str, id: u8| {
        let request = Value::Dict(vec![
            (
                b"a".to_vec(),
                Value::Dict(vec![
                    (b"id".to_vec(), Value::Bytes(vec![id; 20])),
                    (b"target".to_vec(), Value::Bytes(vec![3u8; 20])),
                ]),
            ),
            (b"q".to_vec(), Value::Bytes(b"find_node".to_vec())),
            (b"t".to_vec(), Value::Bytes(b"fn".to_vec())),
            (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
        ]);
        let reply =
            decode_all(&build_query_response(&request, from.parse().unwrap(), &state).unwrap())
                .unwrap();
        let nodes = reply
            .get(b"r")
            .and_then(|r| r.get(b"nodes"))
            .and_then(Value::as_bytes)
            .unwrap()
            .to_vec();
        parse_compact_nodes(&nodes, false)
    };
    assert!(find_node("8.8.8.8:6000", 7).is_empty());
    assert!(find_node("9.9.9.9:6000", 8).is_empty());
    assert_eq!(state.routing.lock().len(), 2);

    let verified: SocketAddr = "1.1.1.1:6881".parse().unwrap();
    state.routing.lock().add(Id20([5u8; 20]), verified);
    let nodes = find_node("9.9.9.9:6000", 8);
    assert_eq!(nodes, vec![(Id20([5u8; 20]), verified)]);
}

#[test]
fn inbound_limiter_groups_ipv6_sources_by_prefix() {
    let t0 = Instant::now();
    let mut limiter = InboundLimiter::new(t0);
    let allowed = (0..100u16)
        .filter(|n| {
            let ip: IpAddr = format!("2001:4860:1:2::{n:x}").parse().unwrap();
            limiter.allow(ip, t0)
        })
        .count();
    assert_eq!(allowed, QUERY_BURST as usize);
    assert!(limiter.allow("2001:4860:1:3::1".parse().unwrap(), t0));
}

#[test]
fn inbound_limiter_admits_new_sources_when_the_table_is_full() {
    let t0 = Instant::now();
    let mut limiter = InboundLimiter::new(t0);
    for n in 0..MAX_TRACKED_QUERY_IPS as u32 {
        let ip = IpAddr::V4(Ipv4Addr::from(0x0800_0000 + n));
        for _ in 0..QUERY_BURST as usize + 1 {
            limiter.allow(ip, t0);
        }
    }
    assert!(limiter.allow("203.0.113.9".parse().unwrap(), t0));
    assert!(limiter.ips.len() <= MAX_TRACKED_QUERY_IPS);
}

#[test]
fn a_full_limiter_table_evicts_unblocked_sources_before_blocked_ones() {
    let t0 = Instant::now();
    let mut limiter = InboundLimiter::new(t0);
    let blocked: IpAddr = "192.0.2.9".parse().unwrap();
    for _ in 0..QUERY_BURST as usize + 1 {
        limiter.allow(blocked, t0);
    }
    let later = t0 + Duration::from_secs(5);
    for n in 1..MAX_TRACKED_QUERY_IPS as u32 {
        limiter.allow(IpAddr::V4(Ipv4Addr::from(0x0800_0000 + n)), later);
    }
    assert_eq!(limiter.ips.len(), MAX_TRACKED_QUERY_IPS);
    assert!(limiter.allow("203.0.113.9".parse().unwrap(), later));
    assert!(!limiter.allow(blocked, later));
}

#[test]
fn queriers_with_mismatched_ids_are_still_answered_and_routed_as_unverified() {
    let our_id = Id20([9u8; 20]);
    let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
    let from: SocketAddr = "8.8.8.8:6000".parse().unwrap();

    let reply = build_query_response(&query_from(b"ping", vec![]), from, &state).unwrap();

    assert_eq!(
        decode_all(&reply)
            .unwrap()
            .get(b"y")
            .and_then(Value::as_bytes),
        Some(b"r" as &[u8])
    );
    let node = routed(&state.routing.lock(), &Id20([7u8; 20])).unwrap();
    assert!(!node.verified);
}

#[test]
fn compliant_queriers_are_routed_as_verified() {
    let our_id = Id20([9u8; 20]);
    let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
    let ip = ip("93.184.216.34");
    let compliant = node_id::generate_node_id(ip);
    let query = Value::Dict(vec![
        (
            b"a".to_vec(),
            Value::Dict(vec![(b"id".to_vec(), Value::Bytes(compliant.0.to_vec()))]),
        ),
        (b"q".to_vec(), Value::Bytes(b"ping".to_vec())),
        (b"t".to_vec(), Value::Bytes(b"ok".to_vec())),
        (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
    ]);

    build_query_response(&query, SocketAddr::new(ip, 6000), &state).unwrap();

    assert!(routed(&state.routing.lock(), &compliant).unwrap().verified);
}

#[test]
fn replies_carry_the_node_id_of_the_queriers_family() {
    let id4 = Id20([4u8; 20]);
    let id6 = Id20([6u8; 20]);
    let state = InboundDhtState::with_routing6(
        Arc::new(Mutex::new(RoutingTable::new(id4))),
        Arc::new(Mutex::new(RoutingTable::new(id6))),
    );
    let ping = query_from(b"ping", vec![]);
    let replied_id = |from: &str| {
        let reply = build_query_response(&ping, from.parse().unwrap(), &state).unwrap();
        decode_all(&reply)
            .unwrap()
            .get(b"r")
            .and_then(|r| r.get(b"id"))
            .and_then(Value::as_bytes)
            .map(<[u8]>::to_vec)
    };
    assert_eq!(replied_id("8.8.8.8:6000"), Some(id4.0.to_vec()));
    assert_eq!(
        replied_id("[2001:4860:4860::8888]:6000"),
        Some(id6.0.to_vec())
    );
}
