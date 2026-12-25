use std::collections::{BTreeMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::time::{Duration, Instant};

use tokio::net::UdpSocket;
use tokio::sync::oneshot;

use crate::bencode::{decode_all, encode_to_vec, Value};
use crate::core::Id20;
use crate::dht::announce::{record_announce_target, select_announce_targets, AnnounceTargets};
use crate::dht::krpc::{krpc_error, want_families, Want};
use crate::dht::lookup::{next_dispatch, LookupCandidate};
use crate::dht::query::proxy_host_allowed;
use crate::dht::{Dht, DhtOptions, DhtTarget, CROSS_FAMILY_MIN_NODES, DEFAULT_BOOTSTRAP, K};

#[tokio::test]
async fn bootstrap_nodes_remain_host_targets_until_sent() {
    let targets = Dht::spawn().await.unwrap().bootstrap_targets();
    assert_eq!(targets.len(), DEFAULT_BOOTSTRAP.len());
    assert!(matches!(
        targets.first(),
        Some(DhtTarget::Host(host, 6881)) if host == "router.bittorrent.com"
    ));
}

#[tokio::test]
async fn a_private_hash_never_runs_a_lookup_or_reports_an_announce() {
    let dht = Dht::spawn().await.expect("bind DHT sockets");
    let hash = Id20::from_slice(&[3u8; 20]).unwrap();
    dht.set_private(hash, true);
    let (mut peers, sent) = dht.get_peers_announced(hash, Duration::from_secs(5), Some(6881));
    let first = tokio::time::timeout(Duration::from_secs(5), peers.recv())
        .await
        .expect("the stream closes at once");
    assert_eq!(first, None);
    let sent = tokio::time::timeout(Duration::from_secs(5), sent)
        .await
        .expect("the outcome settles at once");
    assert!(!sent.unwrap_or(false));
    assert_eq!(dht.active_lookup_count(), 0);
}

#[test]
fn announce_targets_keep_one_entry_per_family_for_a_shared_distance() {
    let distance = Id20::from_slice(&[5u8; 20]).unwrap();
    let v4 = DhtTarget::Addr("198.51.100.1:6881".parse().unwrap());
    let v6 = DhtTarget::Addr("[2001:db8::1]:6881".parse().unwrap());
    let mut targets = AnnounceTargets::new();
    record_announce_target(&mut targets, distance, v4.clone(), vec![4], false);
    record_announce_target(&mut targets, distance, v6.clone(), vec![6], false);
    assert_eq!(targets.len(), 2);
    let first = &targets[&(distance, false)];
    assert_eq!((&first.target, &first.token), (&v4, &vec![4]));
    let second = &targets[&(distance, true)];
    assert_eq!((&second.target, &second.token), (&v6, &vec![6]));
}

#[test]
fn announce_targets_prune_each_family_independently() {
    let mut targets = AnnounceTargets::new();
    for i in 0..(K * 2 + 4) as u8 {
        let mut id = [0u8; 20];
        id[19] = i + 1;
        let distance = Id20::from_slice(&id).unwrap();
        let v4 = DhtTarget::Addr(SocketAddr::from(([198, 51, 100, i + 1], 6881)));
        record_announce_target(&mut targets, distance, v4, vec![i], false);
    }
    let far = Id20::from_slice(&[0xffu8; 20]).unwrap();
    let v6 = DhtTarget::Addr("[2001:db8::1]:6881".parse().unwrap());
    record_announce_target(&mut targets, far, v6, vec![9], false);

    let v4_count = targets.keys().filter(|(_, v6)| !*v6).count();
    let v6_count = targets.keys().filter(|(_, v6)| *v6).count();
    assert_eq!(v4_count, K * 2);
    assert_eq!(v6_count, 1);
}

#[tokio::test]
async fn seed_selection_skips_ipv6_contacts_during_backoff() {
    let dht = Dht::spawn().await.expect("bind DHT sockets");
    let near = Id20::from_slice(&[1u8; 20]).unwrap();
    let v4: SocketAddr = "198.51.100.7:6881".parse().unwrap();
    let v6: SocketAddr = "[2001:db8::7]:6881".parse().unwrap();
    dht.add_routing(near, v4);
    dht.add_routing(Id20::from_slice(&[2u8; 20]).unwrap(), v6);
    *dht.v6_unreachable_since.lock() = Some(Instant::now());

    let seeds = dht.closest_routing(&near, K * 2);
    assert_eq!(seeds, vec![v4]);
    dht.shutdown().await;
}

#[test]
fn announce_targets_skip_ipv6_without_a_listener() {
    let mut targets = AnnounceTargets::new();
    for i in 0..(K + 2) as u8 {
        let mut id = [0u8; 20];
        id[19] = i + 1;
        let v4 = DhtTarget::Addr(SocketAddr::from(([198, 51, 100, i + 1], 6881)));
        record_announce_target(&mut targets, Id20(id), v4, vec![4], false);
        id[18] = 1;
        let v6 = DhtTarget::Addr(
            format!("[2001:4860:4860::{:x}]:6881", i + 1)
                .parse()
                .unwrap(),
        );
        record_announce_target(&mut targets, Id20(id), v6, vec![6], false);
    }
    let without = select_announce_targets(targets.clone(), false);
    assert_eq!(without.len(), K);
    assert!(without.iter().all(|(target, _)| !target.is_v6()));
    let with = select_announce_targets(targets, true);
    assert_eq!(with.len(), K * 2);
    assert_eq!(with.iter().filter(|(t, _)| t.is_v6()).count(), K);
}

#[test]
fn proxied_hostnames_must_not_look_local() {
    for host in [
        "router.bittorrent.com",
        "dht.libtorrent.org",
        "xn--bcher-kva.example",
        "Router.BitTorrent.com.",
        "8.8.8.8",
        "2001:4860:4860::8888",
    ] {
        assert!(proxy_host_allowed(host), "rejected {host}");
    }
    for host in [
        "",
        "localhost",
        "localhost.",
        "printer.local",
        "nas.lan",
        "svc.internal",
        "router.home.arpa",
        "intranet",
        "127.0.0.1",
        "10.0.0.7",
        "192.168.1.1",
        "::1",
        "fd00::1",
        "::ffff:127.0.0.1",
        "127.1",
        "10.1",
        "0177.0.0.1",
        "127.000.000.001",
        "0x7f.0.0.1",
        "127.0.0.0x1",
        "1.2.3.4.5",
        "a..example.com",
        ".example.com",
        "exa mple.com",
        "fe80::1%eth0",
        "bücher.example",
    ] {
        assert!(!proxy_host_allowed(host), "accepted {host}");
    }
}

#[tokio::test]
async fn proxied_lookup_sends_router_hostnames_to_the_proxy_unresolved() {
    use tokio::io::AsyncReadExt;
    use tokio::net::TcpListener;

    let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let relay_addr = relay.local_addr().unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let router_ip = Ipv4Addr::new(8, 8, 8, 8);
    let (seen_tx, seen_rx) = oneshot::channel::<String>();
    let server = tokio::spawn(async move {
        let (mut control, _) = listener.accept().await.unwrap();
        crate::test_util::socks5_grant_udp_associate(&mut control, relay_addr.port()).await;

        let mut frame = [0u8; 1024];
        let (n, source) = relay.recv_from(&mut frame).await.unwrap();
        assert_eq!(frame[3], 3, "hostname must stay a domain address");
        let host_len = usize::from(frame[4]);
        let host = String::from_utf8(frame[5..5 + host_len].to_vec()).unwrap();
        let payload = &frame[7 + host_len..n];
        let txn = decode_all(payload)
            .unwrap()
            .get(b"t")
            .and_then(Value::as_bytes)
            .unwrap()
            .to_vec();
        let _ = seen_tx.send(host);

        let reply = encode_to_vec(&Value::Dict(vec![
            (
                b"r".to_vec(),
                Value::Dict(vec![(b"id".to_vec(), Value::Bytes(vec![9u8; 20]))]),
            ),
            (b"t".to_vec(), Value::Bytes(txn)),
            (b"y".to_vec(), Value::Bytes(b"r".to_vec())),
        ]));
        let mut response = vec![0, 0, 0, 1];
        response.extend_from_slice(&router_ip.octets());
        response.extend_from_slice(&6881u16.to_be_bytes());
        response.extend_from_slice(&reply);
        relay.send_to(&response, source).await.unwrap();

        let mut one = [0u8; 1];
        let _ = control.read(&mut one).await;
    });

    let connector = risuko_http::ProxyConnector::from_proxy(
        risuko_http::Proxy::all(format!("socks5h://{proxy_addr}")).unwrap(),
    );
    let dht = Dht::spawn_with_options(Some(connector), DhtOptions::default())
        .await
        .unwrap();
    let reply = tokio::time::timeout(
        Duration::from_secs(3),
        dht.clone().query_get_peers(
            DhtTarget::Host("router.unresolvable.invalid".into(), 6881),
            Id20([1u8; 20]),
        ),
    )
    .await
    .expect("proxied lookup timed out");
    let seen = tokio::time::timeout(Duration::from_secs(1), seen_rx)
        .await
        .expect("hostname never reached the proxy")
        .unwrap();
    assert_eq!(seen, "router.unresolvable.invalid");
    let (from, ..) = reply.expect("response through the proxy");
    assert_eq!(from, DhtTarget::Addr(SocketAddr::from((router_ip, 6881))));
    assert!(dht
        .router_addrs
        .lock()
        .contains(&SocketAddr::from((router_ip, 6881))));
    dht.shutdown().await;
    drop(dht);
    let _ = tokio::time::timeout(Duration::from_secs(2), server).await;
}

#[test]
fn steady_state_lookups_ask_each_node_for_its_own_family() {
    let sparse = 0;
    let full = CROSS_FAMILY_MIN_NODES;
    let want = |target_v6: Option<bool>, v6_usable: bool, live4: usize, live6: usize| {
        want_families(target_v6, v6_usable, live4, live6)
    };
    assert_eq!(want(Some(false), true, full, full), Want::V4);
    assert_eq!(want(Some(true), true, full, full), Want::V6);
    assert_eq!(want(Some(false), true, full, sparse), Want::Both);
    assert_eq!(want(Some(true), true, sparse, full), Want::Both);
    assert_eq!(want(Some(false), false, full, sparse), Want::V4);
    assert_eq!(want(None, true, full, full), Want::Both);
    assert_eq!(want(None, false, full, full), Want::V4);
}

#[test]
fn announce_targets_prefer_verified_nodes_among_the_closest_set() {
    let mut targets = AnnounceTargets::new();
    for index in 0..(K * 2) as u8 {
        let mut id = [0u8; 20];
        id[19] = index + 1;
        let target = DhtTarget::Addr(SocketAddr::from(([198, 51, 100, index + 1], 6881)));
        record_announce_target(
            &mut targets,
            Id20(id),
            target,
            vec![index],
            index >= K as u8,
        );
    }

    let chosen = select_announce_targets(targets, false);

    assert_eq!(chosen.len(), K);
    assert!(chosen.iter().all(|(_, token)| token[0] >= K as u8));
}

#[test]
fn announce_targets_fill_with_the_closest_unverified_nodes() {
    let mut targets = AnnounceTargets::new();
    for index in 0..(K * 2) as u8 {
        let mut id = [0u8; 20];
        id[19] = index + 1;
        let target = DhtTarget::Addr(SocketAddr::from(([198, 51, 100, index + 1], 6881)));
        let verified = index >= (K * 2 - 3) as u8;
        record_announce_target(&mut targets, Id20(id), target, vec![index], verified);
    }

    let mut tokens: Vec<u8> = select_announce_targets(targets, false)
        .into_iter()
        .map(|(_, token)| token[0])
        .collect();
    tokens.sort_unstable();

    assert_eq!(tokens, vec![0, 1, 2, 3, 4, 13, 14, 15]);
}

#[test]
fn announce_targets_are_chosen_per_family() {
    let mut targets = AnnounceTargets::new();
    for index in 0..(K + 2) as u8 {
        let mut id = [0u8; 20];
        id[19] = index + 1;
        let v4 = DhtTarget::Addr(SocketAddr::from(([198, 51, 100, index + 1], 6881)));
        record_announce_target(&mut targets, Id20(id), v4, vec![4], index >= 2);
        let v6 = DhtTarget::Addr(
            format!("[2001:4860:4860::{:x}]:6881", index + 1)
                .parse()
                .unwrap(),
        );
        record_announce_target(&mut targets, Id20(id), v6, vec![6], false);
    }

    let chosen = select_announce_targets(targets, true);

    assert_eq!(chosen.len(), K * 2);
    assert_eq!(chosen.iter().filter(|(t, _)| t.is_v6()).count(), K);
}

fn lookup_candidates(count: u8, verified: impl Fn(u8) -> bool) -> BTreeMap<Id20, LookupCandidate> {
    (1..=count)
        .map(|index| {
            let mut distance = [0u8; 20];
            distance[19] = index;
            (
                Id20(distance),
                LookupCandidate {
                    target: DhtTarget::Addr(SocketAddr::from(([198, 51, 100, index], 6881))),
                    verified: verified(index),
                },
            )
        })
        .collect()
}

fn octets(targets: &[DhtTarget]) -> Vec<u8> {
    targets
        .iter()
        .map(|target| match target {
            DhtTarget::Addr(SocketAddr::V4(addr)) => addr.ip().octets()[3],
            other => panic!("unexpected target {other:?}"),
        })
        .collect()
}

#[test]
fn lookups_query_verified_candidates_before_unverified_ones_in_the_window() {
    let shortlist = lookup_candidates(8, |index| index >= 7);
    let mut queried = HashSet::new();

    let first = next_dispatch(&shortlist, &mut queried);
    assert_eq!(octets(&first), vec![7, 8, 1]);

    let second = next_dispatch(&shortlist, &mut queried);
    assert_eq!(octets(&second), vec![2, 3, 4]);
}

#[test]
fn lookups_do_not_promote_verified_candidates_outside_the_closest_window() {
    let shortlist = lookup_candidates((K * 2 + 4) as u8, |index| index as usize > K * 2);
    let mut queried = HashSet::new();

    let first = next_dispatch(&shortlist, &mut queried);

    assert_eq!(octets(&first), vec![1, 2, 3]);
}

#[test]
fn lookups_skip_candidates_that_were_already_queried() {
    let shortlist = lookup_candidates(4, |_| false);
    let mut queried = HashSet::new();
    queried.insert(DhtTarget::Addr(SocketAddr::from(([198, 51, 100, 1], 6881))));

    let chosen = next_dispatch(&shortlist, &mut queried);

    assert_eq!(octets(&chosen), vec![2, 3, 4]);
    assert!(next_dispatch(&shortlist, &mut queried).is_empty());
}

#[tokio::test]
async fn a_node_that_failed_does_not_return_to_the_lookup_when_named_again() {
    const DEAD: u8 = 16;
    let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let relay_port = relay.local_addr().unwrap().port();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let peer = SocketAddr::from(([93, 184, 216, 34], 6881));
    let server = tokio::spawn(async move {
        let (mut control, _) = listener.accept().await.unwrap();
        crate::test_util::socks5_grant_udp_associate(&mut control, relay_port).await;
        let node = |first: u8, last: u8, third: u8, host: u8| {
            let mut entry = vec![0u8; 20];
            entry[0] = first;
            entry[19] = last;
            entry.extend_from_slice(&[9, 9, third, host, 0x1a, 0xe1]);
            entry
        };
        let dead: Vec<u8> = (1..=DEAD).flat_map(|i| node(0, i, 9, i)).collect();
        let middle = [dead.clone(), node(1, 0, 8, 1)].concat();
        let last = [dead, node(2, 0, 7, 1)].concat();
        let reply = |from: [u8; 4], txn: &[u8], key: &[u8], value: Value| {
            let mut packet = vec![0, 0, 0, 1];
            packet.extend_from_slice(&from);
            packet.extend_from_slice(&6881u16.to_be_bytes());
            packet.extend_from_slice(&encode_to_vec(&Value::Dict(vec![
                (
                    b"r".to_vec(),
                    Value::Dict(vec![
                        (b"id".to_vec(), Value::Bytes(vec![0xff; 20])),
                        (key.to_vec(), value),
                    ]),
                ),
                (b"t".to_vec(), Value::Bytes(txn.to_vec())),
                (b"y".to_vec(), Value::Bytes(b"r".to_vec())),
            ])));
            packet
        };
        let mut frame = [0u8; 1500];
        let mut failed = 0;
        let mut waiting = None;
        loop {
            let (n, source) = relay.recv_from(&mut frame).await.unwrap();
            let (from, at) = match frame[3] {
                1 => ([frame[4], frame[5], frame[6], frame[7]], 10),
                _ => ([8, 8, 8, 8], 7 + usize::from(frame[4])),
            };
            let query = decode_all(&frame[at..n]).unwrap();
            let txn = query.get(b"t").and_then(Value::as_bytes).unwrap().to_vec();
            let get_peers = query.get(b"q").and_then(Value::as_bytes) == Some(b"get_peers");
            match if get_peers { from[2] } else { 9 } {
                9 => {
                    let mut packet = vec![0, 0, 0, 1];
                    packet.extend_from_slice(&from);
                    packet.extend_from_slice(&6881u16.to_be_bytes());
                    packet.extend_from_slice(&krpc_error(&txn, 202, b"no", None));
                    relay.send_to(&packet, source).await.unwrap();
                    failed += u8::from(get_peers);
                }
                8 if from[0] == 9 => waiting = Some((txn, source)),
                8 => {
                    let nodes = Value::Bytes(middle.clone());
                    let packet = reply(from, &txn, b"nodes", nodes);
                    relay.send_to(&packet, source).await.unwrap();
                }
                _ => {
                    let std::net::IpAddr::V4(ip) = peer.ip() else {
                        unreachable!()
                    };
                    let mut compact = ip.octets().to_vec();
                    compact.extend_from_slice(&peer.port().to_be_bytes());
                    let values = Value::List(vec![Value::Bytes(compact)]);
                    let packet = reply(from, &txn, b"values", values);
                    relay.send_to(&packet, source).await.unwrap();
                }
            }
            if failed >= DEAD {
                if let Some((txn, source)) = waiting.take() {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                    let nodes = Value::Bytes(last.clone());
                    let packet = reply([9, 9, 8, 1], &txn, b"nodes", nodes);
                    relay.send_to(&packet, source).await.unwrap();
                }
            }
        }
    });

    let connector = risuko_http::ProxyConnector::from_proxy(
        risuko_http::Proxy::all(format!("socks5h://{proxy_addr}")).unwrap(),
    );
    let dht = Dht::spawn_with_options(Some(connector), DhtOptions::default())
        .await
        .unwrap();
    let (mut peers, _sent) = dht.get_peers_announced(Id20([0u8; 20]), Duration::from_secs(8), None);
    let found = tokio::time::timeout(Duration::from_secs(10), peers.recv())
        .await
        .expect("lookup did not finish");
    assert_eq!(found, Some(peer));
    dht.shutdown().await;
    server.abort();
}
