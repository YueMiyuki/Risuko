use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tokio::sync::oneshot;

use crate::bencode::{decode_all, encode_to_vec, Value};
use crate::core::Id20;
use crate::dht::limiter::recover_transaction_id;
use crate::dht::table::ROUTING_STALE;
use crate::dht::test_support::far_id;
use crate::dht::transport::{deliver_reply, KrpcResponse, Pending};
use crate::dht::{Dht, DhtTarget, K};
use crate::external_ip::ExternalIp;

#[test]
fn malformed_packet_transaction_recovery_is_bounded() {
    assert_eq!(
        recover_transaction_id(b"d1:t2:ab1:y1:q"),
        Some(b"ab".to_vec())
    );
    assert_eq!(recover_transaction_id(b"d1:t0:1:y1:q"), None);
    assert_eq!(
        recover_transaction_id(b"d1:t33:0123456789012345678901234567890121:y1:q"),
        None
    );
    assert_eq!(recover_transaction_id(b"d1:tnope"), None);
}

fn pending_for(target: SocketAddr) -> (Pending, Vec<u8>, oneshot::Receiver<KrpcResponse>) {
    let pending = Pending::default();
    let (txn, rx, guard) = pending.register(DhtTarget::Addr(target), None);
    std::mem::forget(guard);
    (pending, txn, rx)
}

fn reply_reporting(kind: &[u8], txn: &[u8], ip: Option<[u8; 6]>) -> Value {
    let mut fields = vec![
        (
            b"r".to_vec(),
            Value::Dict(vec![(b"id".to_vec(), Value::Bytes(vec![3u8; 20]))]),
        ),
        (b"t".to_vec(), Value::Bytes(txn.to_vec())),
        (b"y".to_vec(), Value::Bytes(kind.to_vec())),
    ];
    if let Some(ip) = ip {
        fields.push((b"ip".to_vec(), Value::Bytes(ip.to_vec())));
    }
    Value::Dict(fields)
}

#[test]
fn replies_to_our_queries_from_public_nodes_vote_for_the_reported_address() {
    let external = ExternalIp::new();
    let reported = [93, 184, 216, 34, 0x1a, 0xe1];
    for octet in [8u8, 9, 11] {
        let from = SocketAddr::from(([octet, 8, 8, 8], 6881));
        let (pending, txn, mut rx) = pending_for(from);
        let msg = reply_reporting(b"r", &txn, Some(reported));
        assert!(deliver_reply(&pending, &external, msg, from));
        assert!(rx.try_recv().is_ok());
    }
    assert_eq!(
        external.external_v4(),
        Some("93.184.216.34".parse().unwrap())
    );
}

#[test]
fn unmatched_private_error_and_empty_replies_never_vote() {
    let external = ExternalIp::new();
    let reported = [93, 184, 216, 34, 0x1a, 0xe1];
    let public = |a: u8, b: u8| SocketAddr::from(([a, b, 8, 8], 6881));
    // None as the transaction means the one we are waiting for
    let attempt = |from: SocketAddr,
                   target: SocketAddr,
                   other_txn: Option<&[u8]>,
                   kind: &[u8],
                   ip: Option<[u8; 6]>| {
        let (pending, txn, _rx) = pending_for(target);
        let msg = reply_reporting(kind, other_txn.unwrap_or(&txn), ip);
        deliver_reply(&pending, &external, msg, from)
    };
    for from in [public(8, 1), public(9, 2), public(11, 3)] {
        assert!(!attempt(from, from, Some(b"zz"), b"r", Some(reported)));
        assert!(!attempt(from, public(99, 9), None, b"r", Some(reported)));
        assert!(attempt(from, from, None, b"e", Some(reported)));
        assert!(attempt(from, from, None, b"r", Some([10, 0, 0, 5, 0, 1])));
        assert!(attempt(from, from, None, b"r", None));
    }
    for private in [
        "127.0.0.1:6881",
        "10.1.2.3:6881",
        "192.168.0.7:6881",
        "100.64.0.9:6881",
    ] {
        let from: SocketAddr = private.parse().unwrap();
        assert!(attempt(from, from, None, b"r", Some(reported)));
    }
    assert_eq!(external.addresses(), Default::default());
}

#[tokio::test]
async fn udp_runtime_answers_ping() {
    let dht = Dht::spawn().await.expect("bind DHT sockets");
    let port = dht.local_port().expect("IPv4 DHT port");
    let client = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let remote = Id20::from_slice(&[4u8; 20]).unwrap();
    let request = Value::Dict(vec![
        (
            b"a".to_vec(),
            Value::Dict(vec![(
                b"id".to_vec(),
                Value::Bytes(remote.as_bytes().to_vec()),
            )]),
        ),
        (b"q".to_vec(), Value::Bytes(b"ping".to_vec())),
        (b"t".to_vec(), Value::Bytes(b"zz".to_vec())),
        (b"y".to_vec(), Value::Bytes(b"q".to_vec())),
    ]);
    client
        .send_to(&encode_to_vec(&request), (Ipv4Addr::LOCALHOST, port))
        .await
        .unwrap();
    let mut buf = [0u8; 512];
    let (n, _) = tokio::time::timeout(Duration::from_secs(1), client.recv_from(&mut buf))
        .await
        .unwrap()
        .unwrap();
    let response = decode_all(&buf[..n]).unwrap();
    assert_eq!(
        response.get(b"y").and_then(Value::as_bytes),
        Some(b"r" as &[u8])
    );
    assert_eq!(
        response.get(b"t").and_then(Value::as_bytes),
        Some(b"zz" as &[u8])
    );
    dht.shutdown().await;
}

#[tokio::test]
async fn refresh_routing_respects_the_limit_across_both_tables() {
    let dht = Dht::spawn().await.expect("bind DHT sockets");
    for i in 1..=3u8 {
        let mut id = [0u8; 20];
        id[0] = 0x80;
        id[19] = i;
        dht.add_routing(
            Id20::from_slice(&id).unwrap(),
            SocketAddr::from(([198, 51, 100, i], 6881)),
        );
        id[0] = 0x40;
        dht.add_routing(
            Id20::from_slice(&id).unwrap(),
            format!("[2001:db8:{i}::1]:6881").parse().unwrap(),
        );
    }
    for table in [&dht.table(false), &dht.table(true)] {
        for bucket in &mut table.lock().buckets {
            for node in &mut bucket.nodes {
                node.last_seen = Instant::now() - ROUTING_STALE;
            }
        }
    }

    let refreshed = dht.refresh_routing(4);
    assert_eq!(refreshed.len(), 4);
    assert_eq!(refreshed.iter().filter(|(_, a)| a.is_ipv6()).count(), 1);
    assert_eq!(dht.refresh_routing(4).len(), 2);
    dht.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn unanswered_lookups_and_pings_demote_the_target() {
    let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let addr = silent.local_addr().unwrap();
    let dht = Dht::spawn().await.expect("bind DHT sockets");
    let id = far_id(0x80, 1);
    let hash = far_id(0x80, 9);
    dht.add_routing(id, addr);
    assert_eq!(
        dht.table(false).lock().closest_good_nodes(&hash, K).len(),
        1
    );

    assert!(dht
        .clone()
        .query_get_peers(DhtTarget::Addr(addr), hash)
        .await
        .is_none());
    assert!(dht
        .table(false)
        .lock()
        .closest_good_nodes(&hash, K)
        .is_empty());
    assert_eq!(dht.table(false).lock().closest_nodes(&hash, K).len(), 1);

    assert!(!dht.ping_node(addr, Some(id)).await);
    assert!(dht.table(false).lock().closest_nodes(&hash, K).is_empty());
    dht.shutdown().await;
}

#[tokio::test]
async fn outgoing_packets_use_the_node_id_of_the_target_family() {
    let dht = Dht::spawn().await.expect("bind DHT sockets");
    let v6_id = Id20([0x66; 20]);
    dht.table(true).lock().set_node_id(v6_id, Instant::now());
    let v4_id = dht.node_id(false);

    assert_ne!(v4_id, v6_id);
    let v4 = DhtTarget::Addr("8.8.8.8:6881".parse().unwrap());
    let v6 = DhtTarget::Addr("[2001:4860:4860::8888]:6881".parse().unwrap());
    assert_eq!(dht.node_id(v4.is_v6()), v4_id);
    assert_eq!(dht.node_id(v6.is_v6()), v6_id);
    dht.shutdown().await;
}
