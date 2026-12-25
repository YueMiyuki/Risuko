use std::net::{Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::{Duration, Instant};

use risuko_util::sync::Mutex;
use tokio::net::UdpSocket;
use tokio::sync::oneshot;

use crate::bencode::{decode_all, encode_to_vec, Value};
use crate::core::Id20;
use crate::dht::server::recover_transaction_id;
use crate::dht::table::ROUTING_STALE;
use crate::dht::test_support::far_id;
use crate::dht::transport::{
    deliver_reply, KrpcResponse, PendingEntry, PendingGuard, PendingMap, PendingToken,
};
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

#[test]
fn pending_guard_drop_does_not_remove_reused_transaction() {
    let pending: Arc<Mutex<PendingMap>> = Arc::new(Mutex::new(Default::default()));
    let txn = 0x1234u16.to_be_bytes().to_vec();
    let target: SocketAddr = "127.0.0.1:1".parse().unwrap();
    let (old_tx, _old_rx) = oneshot::channel();
    let (new_tx, _new_rx) = oneshot::channel();
    let old_token = PendingToken::new();
    let new_token = PendingToken::new();

    pending.lock().insert(
        txn.clone(),
        PendingEntry {
            tx: old_tx,
            target: DhtTarget::Addr(target),
            resolved_addrs: None,
            token: old_token.clone(),
        },
    );
    let guard = PendingGuard {
        pending: pending.clone(),
        txn: txn.clone(),
        token: old_token,
    };
    pending.lock().remove(&txn);
    pending.lock().insert(
        txn.clone(),
        PendingEntry {
            tx: new_tx,
            target: DhtTarget::Addr(target),
            resolved_addrs: None,
            token: new_token,
        },
    );

    drop(guard);

    assert!(pending.lock().contains_key(&txn));
}

fn pending_for(
    target: SocketAddr,
    txn: &[u8],
) -> (Mutex<PendingMap>, oneshot::Receiver<KrpcResponse>) {
    let (tx, rx) = oneshot::channel();
    let pending = Mutex::new(PendingMap::new());
    pending.lock().insert(
        txn.to_vec(),
        PendingEntry {
            tx,
            target: DhtTarget::Addr(target),
            resolved_addrs: None,
            token: PendingToken::new(),
        },
    );
    (pending, rx)
}

fn reply_reporting(txn: &[u8], ip: Option<[u8; 6]>) -> Value {
    let mut fields = vec![
        (
            b"r".to_vec(),
            Value::Dict(vec![(b"id".to_vec(), Value::Bytes(vec![3u8; 20]))]),
        ),
        (b"t".to_vec(), Value::Bytes(txn.to_vec())),
        (b"y".to_vec(), Value::Bytes(b"r".to_vec())),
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
        let (pending, mut rx) = pending_for(from, b"aa");
        let msg = reply_reporting(b"aa", Some(reported));
        assert!(deliver_reply(&pending, &external, b"aa", true, msg, from));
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
    let attempt = |from: SocketAddr,
                   target: SocketAddr,
                   reply_txn: &[u8],
                   is_response: bool,
                   ip: Option<[u8; 6]>| {
        let (pending, _rx) = pending_for(target, b"aa");
        let msg = reply_reporting(reply_txn, ip);
        deliver_reply(&pending, &external, reply_txn, is_response, msg, from)
    };
    for from in [public(8, 1), public(9, 2), public(11, 3)] {
        assert!(!attempt(from, from, b"zz", true, Some(reported)));
        assert!(!attempt(from, public(99, 9), b"aa", true, Some(reported)));
        assert!(attempt(from, from, b"aa", false, Some(reported)));
        assert!(attempt(from, from, b"aa", true, Some([10, 0, 0, 5, 0, 1])));
        assert!(attempt(from, from, b"aa", true, None));
    }
    for private in [
        "127.0.0.1:6881",
        "10.1.2.3:6881",
        "192.168.0.7:6881",
        "100.64.0.9:6881",
    ] {
        let from: SocketAddr = private.parse().unwrap();
        assert!(attempt(from, from, b"aa", true, Some(reported)));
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
    for table in [&dht.routing, &dht.routing6] {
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
    assert_eq!(dht.routing.lock().closest_good_nodes(&hash, K).len(), 1);

    assert!(dht
        .clone()
        .query_get_peers(DhtTarget::Addr(addr), hash)
        .await
        .is_none());
    assert!(dht.routing.lock().closest_good_nodes(&hash, K).is_empty());
    assert_eq!(dht.routing.lock().closest_nodes(&hash, K).len(), 1);

    assert!(!dht.ping_node(addr, Some(id)).await);
    assert!(dht.routing.lock().closest_nodes(&hash, K).is_empty());
    dht.shutdown().await;
}

#[tokio::test]
async fn outgoing_packets_use_the_node_id_of_the_target_family() {
    let dht = Dht::spawn().await.expect("bind DHT sockets");
    let v6_id = Id20([0x66; 20]);
    dht.routing6.lock().set_node_id(v6_id, Instant::now());
    let v4_id = dht.node_id(false);

    assert_ne!(v4_id, v6_id);
    let v4 = DhtTarget::Addr("8.8.8.8:6881".parse().unwrap());
    let v6 = DhtTarget::Addr("[2001:4860:4860::8888]:6881".parse().unwrap());
    assert_eq!(dht.node_id_for(&v4), v4_id);
    assert_eq!(dht.node_id_for(&v6), v6_id);
    assert_eq!(
        dht.node_id_for(&DhtTarget::Host("router.example.com".into(), 6881)),
        v4_id
    );
    dht.shutdown().await;
}
