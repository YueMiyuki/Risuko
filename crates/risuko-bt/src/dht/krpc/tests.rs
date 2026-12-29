use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::Arc;

use risuko_util::sync::Mutex;

use crate::bencode::{decode_all, Value};
use crate::core::peer_id::parse_version_part;
use crate::core::Id20;
use crate::dht::krpc::{
    build_announce_peer, build_get_peers, build_ping, krpc_error, parse_compact_nodes,
    parse_get_peers_response, reported_external_ip, version_byte, GetPeers, Want, DHT_VERSION,
};
use crate::dht::server::{build_query_response, InboundDhtState};
use crate::dht::table::RoutingTable;

#[test]
fn get_peers_packet_is_bencoded_krpc_query() {
    let our_id = Id20::from_slice(&[0u8; 20]).unwrap();
    let info_hash = Id20::from_slice(&[1u8; 20]).unwrap();
    let packet = build_get_peers(
        &0xBEEFu16.to_be_bytes(),
        &our_id,
        &info_hash,
        Want::Both,
        false,
    );
    let decoded = decode_all(&packet).unwrap();
    assert_eq!(
        decoded.get(b"q").and_then(|v| v.as_bytes()),
        Some(b"get_peers" as &[u8])
    );
    assert_eq!(
        decoded.get(b"y").and_then(|v| v.as_bytes()),
        Some(b"q" as &[u8])
    );
    assert_eq!(
        decoded.get(b"t").and_then(|v| v.as_bytes()),
        Some(&[0xBE, 0xEF][..])
    );
    let a = decoded.get(b"a").unwrap().as_dict().unwrap();
    assert_eq!(a.len(), 3);
}

#[test]
fn announce_peer_packet_is_bencoded_krpc_query() {
    let our_id = Id20::from_slice(&[0u8; 20]).unwrap();
    let info_hash = Id20::from_slice(&[1u8; 20]).unwrap();
    let packet = build_announce_peer(b"opaque-tx", &our_id, &info_hash, 6881, b"tok");
    let decoded = decode_all(&packet).unwrap();
    assert_eq!(
        decoded.get(b"q").and_then(|v| v.as_bytes()),
        Some(b"announce_peer" as &[u8])
    );
    assert_eq!(
        decoded.get(b"y").and_then(|v| v.as_bytes()),
        Some(b"q" as &[u8])
    );
    assert_eq!(
        decoded.get(b"t").and_then(|v| v.as_bytes()),
        Some(b"opaque-tx" as &[u8])
    );
    let a = Value::Dict(decoded.get(b"a").unwrap().as_dict().unwrap().to_vec());
    assert_eq!(a.get(b"port").and_then(|v| v.as_int()), Some(6881));
    assert_eq!(
        a.get(b"token").and_then(|v| v.as_bytes()),
        Some(b"tok" as &[u8])
    );
    assert_eq!(
        a.get(b"info_hash").and_then(|v| v.as_bytes()),
        Some(&[1u8; 20][..])
    );
}

#[test]
fn parse_response_extracts_peers_and_nodes() {
    let peer_bytes: Vec<u8> = vec![1, 2, 3, 4, (5678u16 >> 8) as u8, (5678u16 & 0xff) as u8];
    let mut node_bytes = vec![0x22u8; 20];
    node_bytes.extend_from_slice(&[9, 8, 7, 6]);
    node_bytes.extend_from_slice(&11111u16.to_be_bytes());

    let r = Value::Dict(vec![
        (b"id".to_vec(), Value::Bytes(vec![0u8; 20])),
        (b"nodes".to_vec(), Value::Bytes(node_bytes)),
        (b"token".to_vec(), Value::Bytes(b"abcd".to_vec())),
        (
            b"values".to_vec(),
            Value::List(vec![Value::Bytes(peer_bytes)]),
        ),
    ]);
    let body = Value::Dict(vec![
        (b"r".to_vec(), r),
        (b"t".to_vec(), Value::Bytes(b"aa".to_vec())),
        (b"y".to_vec(), Value::Bytes(b"r".to_vec())),
    ]);
    let GetPeers {
        peers,
        nodes,
        token,
        ..
    } = parse_get_peers_response(&body).unwrap();
    assert_eq!(token.as_deref(), Some(b"abcd" as &[u8]));
    assert_eq!(peers.len(), 1);
    assert_eq!(
        peers[0],
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(1, 2, 3, 4), 5678))
    );
    assert_eq!(nodes.len(), 1);
    assert_eq!(
        nodes[0].1,
        SocketAddr::V4(SocketAddrV4::new(Ipv4Addr::new(9, 8, 7, 6), 11111))
    );
}

#[test]
fn parse_response_extracts_v6_peers_and_nodes6() {
    let mut peer6: Vec<u8> = Vec::with_capacity(18);
    let peer_ip6: Ipv6Addr = "2001:4860:4860::8888".parse().unwrap();
    peer6.extend_from_slice(&peer_ip6.octets());
    peer6.extend_from_slice(&6881u16.to_be_bytes());
    let mut node6 = vec![0x33u8; 20];
    let ip6: Ipv6Addr = "2001:db8::1".parse().unwrap();
    node6.extend_from_slice(&ip6.octets());
    node6.extend_from_slice(&12345u16.to_be_bytes());

    let r = Value::Dict(vec![
        (b"id".to_vec(), Value::Bytes(vec![0u8; 20])),
        (b"nodes6".to_vec(), Value::Bytes(node6)),
        (b"values".to_vec(), Value::List(vec![Value::Bytes(peer6)])),
    ]);
    let body = Value::Dict(vec![
        (b"r".to_vec(), r),
        (b"t".to_vec(), Value::Bytes(b"bb".to_vec())),
        (b"y".to_vec(), Value::Bytes(b"r".to_vec())),
    ]);
    let GetPeers { peers, nodes, .. } = parse_get_peers_response(&body).unwrap();
    assert_eq!(peers.len(), 1);
    assert_eq!(
        peers[0],
        SocketAddr::V6(SocketAddrV6::new(peer_ip6, 6881, 0, 0))
    );
    assert_eq!(nodes.len(), 1);
    assert_eq!(
        nodes[0].1,
        SocketAddr::V6(SocketAddrV6::new(ip6, 12345, 0, 0))
    );
}

#[test]
fn get_peers_packet_includes_want_n4_n6() {
    let our_id = Id20::from_slice(&[0u8; 20]).unwrap();
    let info_hash = Id20::from_slice(&[1u8; 20]).unwrap();
    let packet = build_get_peers(
        &0xABCDu16.to_be_bytes(),
        &our_id,
        &info_hash,
        Want::Both,
        false,
    );
    let decoded = decode_all(&packet).unwrap();
    let a = decoded.get(b"a").unwrap().as_dict().unwrap();
    let a_val = Value::Dict(a.to_vec());
    let want = a_val.get(b"want").unwrap().as_list().unwrap();
    let labels: Vec<&[u8]> = want.iter().filter_map(|v| v.as_bytes()).collect();
    assert!(labels.contains(&(b"n4" as &[u8])));
    assert!(labels.contains(&(b"n6" as &[u8])));
}

#[test]
fn reported_ip_accepts_only_compact_v4_and_v6_endpoints() {
    let body =
        |ip: Option<Value>| Value::Dict(ip.map(|v| vec![(b"ip".to_vec(), v)]).unwrap_or_default());
    assert_eq!(
        reported_external_ip(&body(Some(Value::Bytes(vec![
            93, 184, 216, 34, 0x1a, 0xe1
        ])))),
        Some("93.184.216.34".parse().unwrap())
    );
    let mut v6 = Ipv6Addr::new(0x2a00, 0x1450, 0x4001, 0x80b, 0, 0, 0, 0x200e)
        .octets()
        .to_vec();
    v6.extend_from_slice(&6881u16.to_be_bytes());
    assert_eq!(
        reported_external_ip(&body(Some(Value::Bytes(v6)))),
        Some("2a00:1450:4001:80b::200e".parse().unwrap())
    );
    for bad in [
        Value::Bytes(vec![93, 184, 216, 34]),
        Value::Bytes(vec![0; 5]),
        Value::Bytes(vec![0; 16]),
        Value::Bytes(Vec::new()),
        Value::Int(5),
    ] {
        assert_eq!(reported_external_ip(&body(Some(bad))), None);
    }
    assert_eq!(reported_external_ip(&body(None)), None);
}

#[test]
fn compact_node_parser_rejects_bad_tail_and_zero_port() {
    let id = [1u8; 20];
    let mut bytes = id.to_vec();
    bytes.extend_from_slice(&[1, 2, 3, 4, 0x1a, 0xe1]);
    bytes.extend_from_slice(&[0xff]);
    assert_eq!(parse_compact_nodes(&bytes, false).len(), 1);
    bytes[24] = 0;
    bytes[25] = 0;
    assert!(parse_compact_nodes(&bytes[..26], false).is_empty());
}

#[test]
fn version_bytes_follow_the_package_version_and_clamp_at_255() {
    assert_eq!(version_byte("0"), 0);
    assert_eq!(version_byte("254"), 254);
    assert_eq!(version_byte("4000"), 255);
    let major = parse_version_part(env!("CARGO_PKG_VERSION_MAJOR")).min(255) as u8;
    let minor = parse_version_part(env!("CARGO_PKG_VERSION_MINOR")).min(255) as u8;
    assert_eq!(DHT_VERSION[2..], [major, minor]);
}

#[test]
fn outgoing_queries_and_responses_carry_the_client_version() {
    let id = Id20([1u8; 20]);
    let version = |packet: Vec<u8>| {
        decode_all(&packet)
            .unwrap()
            .get(b"v")
            .and_then(Value::as_bytes)
            .map(<[u8]>::to_vec)
    };
    let expected = Some(DHT_VERSION.to_vec());
    assert_eq!(&DHT_VERSION[..2], b"RS");
    assert_eq!(version(build_ping(b"ab", &id)), expected);
    assert_eq!(
        version(build_get_peers(b"ab", &id, &id, Want::Both, false)),
        expected
    );
    assert_eq!(
        version(build_announce_peer(b"ab", &id, &id, 6881, b"tok")),
        expected
    );
    assert_eq!(version(krpc_error(b"ab", 203, b"x", None)), expected);

    let our_id = Id20([9u8; 20]);
    let state = InboundDhtState::new(our_id, Arc::new(Mutex::new(RoutingTable::new(our_id))));
    let ping = Value::Dict(vec![
        (
            b"a".to_vec(),
            Value::Dict(vec![(b"id".to_vec(), Value::Bytes(vec![7u8; 20]))]),
        ),
        (b"q".to_vec(), Value::Bytes(b"ping".to_vec())),
        (b"t".to_vec(), Value::Bytes(b"ab".to_vec())),
        (b"v".to_vec(), Value::Bytes(b"LT\x01\x02".to_vec())),
        (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
    ]);
    let reply = build_query_response(&ping, "8.8.8.8:6000".parse().unwrap(), &state).unwrap();
    assert_eq!(version(reply), expected);
}

#[test]
fn get_peers_want_list_follows_the_requested_families() {
    let id = Id20([1u8; 20]);
    let labels = |want: Want| {
        let pkt = build_get_peers(b"ab", &id, &id, want, false);
        decode_all(&pkt)
            .unwrap()
            .get(b"a")
            .unwrap()
            .get(b"want")
            .unwrap()
            .as_list()
            .unwrap()
            .iter()
            .filter_map(|v| v.as_bytes().map(<[u8]>::to_vec))
            .collect::<Vec<_>>()
    };
    assert_eq!(labels(Want::V4), vec![b"n4".to_vec()]);
    assert_eq!(labels(Want::V6), vec![b"n6".to_vec()]);
    assert_eq!(labels(Want::Both), vec![b"n4".to_vec(), b"n6".to_vec()]);
}
