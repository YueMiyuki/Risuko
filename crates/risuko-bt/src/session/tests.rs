use std::collections::HashMap;

use super::discovery::upnp_mapping_specs;
use super::listen::*;
use super::registry::*;
use super::*;
use crate::api::TorrentIdOrHash;
use crate::test_util::ipv6_loopback_available;

#[test]
fn private_torrents_ignore_extra_trackers() {
    let extra = || Some(vec!["udp://a:1, udp://b:2\nudp://a:1".to_string()]);
    assert_eq!(
        extra_tracker_tier(extra(), false),
        ["udp://a:1", "udp://b:2"]
    );
    assert!(extra_tracker_tier(extra(), true).is_empty());
}

fn announce_only_meta(announce: &str, announce_list: Vec<Vec<&str>>) -> crate::core::TorrentMeta {
    use crate::bencode::{encode_to_vec, Value};
    let tier = |urls: &[&str]| {
        Value::List(
            urls.iter()
                .map(|u| Value::Bytes(u.as_bytes().to_vec()))
                .collect(),
        )
    };
    let mut top = vec![
        (
            b"announce".to_vec(),
            Value::Bytes(announce.as_bytes().to_vec()),
        ),
        (
            b"info".to_vec(),
            Value::Dict(vec![
                (b"length".to_vec(), Value::Int(1)),
                (b"name".to_vec(), Value::Bytes(b"x".to_vec())),
                (b"piece length".to_vec(), Value::Int(16384)),
                (b"pieces".to_vec(), Value::Bytes(vec![0u8; 20])),
            ]),
        ),
    ];
    if !announce_list.is_empty() {
        top.push((
            b"announce-list".to_vec(),
            Value::List(announce_list.iter().map(|t| tier(t)).collect()),
        ));
    }
    crate::core::metainfo::parse_torrent(&encode_to_vec(&Value::Dict(top))).unwrap()
}

#[test]
fn extra_trackers_keep_the_torrents_own_announce_url() {
    let extras = || vec!["udp://x:1".to_string(), "http://a/announce".to_string()];
    let mut meta = announce_only_meta("http://a/announce", Vec::new());
    append_extra_tracker_tier(&mut meta, extras());
    let tiers = crate::torrent::declared_tracker_tiers(&meta);
    assert_eq!(tiers[0], ["http://a/announce"]);
    assert_eq!(tiers[1], ["udp://x:1"]);
    assert_eq!(tiers.len(), 2);
    assert_eq!(meta.announce_list, tiers);

    let mut listed = announce_only_meta("http://ignored/announce", vec![vec!["http://b/announce"]]);
    append_extra_tracker_tier(&mut listed, extras());
    assert_eq!(
        listed.announce_list,
        vec![
            vec!["http://b/announce".to_string()],
            vec!["udp://x:1".to_string(), "http://a/announce".to_string()],
        ]
    );

    let mut bare = announce_only_meta("http://a/announce", Vec::new());
    append_extra_tracker_tier(&mut bare, Vec::new());
    assert!(bare.announce_list.is_empty());
}

#[test]
fn announce_is_used_when_the_announce_list_holds_only_empty_tiers() {
    let mut meta = announce_only_meta("http://a/announce", vec![vec![]]);
    assert_eq!(
        crate::torrent::declared_tracker_tiers(&meta),
        vec![vec!["http://a/announce".to_string()]]
    );
    append_extra_tracker_tier(&mut meta, vec!["udp://x:1".to_string()]);
    assert_eq!(meta.announce_list.len(), 2);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn rerouting_a_paused_torrent_does_not_start_dht_lookups() {
    let tmp = tempfile::tempdir().unwrap();
    let session = Session::new_with_opts(
        tmp.path().to_path_buf(),
        SessionOptions {
            disable_dht: true,
            disable_local_service_discovery: true,
            ..Default::default()
        },
    )
    .await
    .unwrap();
    let meta = announce_only_meta("http://127.0.0.1:1/announce", Vec::new());
    let AddTorrentResponse::Added(_, handle) = session
        .add_from_meta(meta, AddTorrentOptions::default())
        .await
        .unwrap()
    else {
        panic!("expected Added");
    };
    session.pause(&handle).await.unwrap();
    let dht = crate::dht::Dht::spawn().await.unwrap();
    tokio::time::timeout(
        std::time::Duration::from_secs(15),
        session.reconfigure_p2p_proxy(None, Some(dht.clone())),
    )
    .await
    .expect("reconfigure did not finish")
    .unwrap();
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(dht.active_lookup_count(), 0);
    dht.cancel_lookups();
    session.shutdown().await;
}

#[test]
fn upnp_specs_map_tcp_and_actual_udp_ports() {
    assert_eq!(
        upnp_mapping_specs(41_000, Some(42_000), Some(43_000)),
        vec![
            (41_000, crate::upnp::MapProto::Tcp),
            (42_000, crate::upnp::MapProto::Udp),
            (43_000, crate::upnp::MapProto::Udp),
        ]
    );
    assert_eq!(
        upnp_mapping_specs(41_000, Some(42_000), Some(42_000)),
        vec![
            (41_000, crate::upnp::MapProto::Tcp),
            (42_000, crate::upnp::MapProto::Udp),
        ]
    );
    assert_eq!(
        upnp_mapping_specs(41_000, None, Some(43_000)),
        vec![
            (41_000, crate::upnp::MapProto::Tcp),
            (43_000, crate::upnp::MapProto::Udp),
        ]
    );
    assert_eq!(
        upnp_mapping_specs(41_000, None, None),
        vec![(41_000, crate::upnp::MapProto::Tcp)]
    );
}

#[test]
fn tracker_source_uses_explicit_listener_ip_and_ignores_wildcards() {
    let bound: SocketAddr = "192.0.2.7:43123".parse().unwrap();
    assert_eq!(
        direct_tracker_source_addr("192.0.2.7:0".parse().unwrap(), bound),
        Some("192.0.2.7:0".parse().unwrap())
    );
    assert_eq!(
        direct_tracker_source_addr("0.0.0.0:0".parse().unwrap(), bound),
        None
    );
}

use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpStream, UdpSocket};

use crate::utp::packet::{PacketType, UtpHeader};
use crate::utp::slots::IpSlots;

fn limits(max_total: usize, max_per_ip: usize, timeout: Duration) -> HandshakeLimits {
    HandshakeLimits {
        slots: IpSlots::new(max_total, max_per_ip),
        timeout,
    }
}

#[test]
fn handshake_limits_group_ipv6_sources_by_their_prefix() {
    let limits = HandshakeLimits::new();
    let in_prefix = |i: usize| -> std::net::IpAddr {
        format!("2001:db8:7:9:{:x}::{:x}", i + 1, i + 1)
            .parse()
            .unwrap()
    };
    let held: Vec<_> = (0..MAX_INBOUND_HANDSHAKES_PER_IP)
        .map(|i| {
            limits
                .slots
                .try_acquire(in_prefix(i))
                .expect("room in prefix")
        })
        .collect();
    assert!(limits
        .slots
        .try_acquire(in_prefix(MAX_INBOUND_HANDSHAKES_PER_IP))
        .is_none());
    assert!(limits
        .slots
        .try_acquire("2001:db8:7:a::1".parse().unwrap())
        .is_some());
    drop(held);
}

async fn quiet_session() -> (tempfile::TempDir, Arc<Session>) {
    let tmp = tempfile::tempdir().unwrap();
    let opts = SessionOptions {
        disable_dht: true,
        disable_local_service_discovery: true,
        ..Default::default()
    };
    let session = Session::new_with_opts(tmp.path().to_path_buf(), opts)
        .await
        .unwrap();
    (tmp, session)
}

async fn host_torrent(session: &Arc<Session>) -> Id20 {
    use crate::bencode::{encode_to_vec, Value};
    let info = Value::Dict(vec![
        (b"length".to_vec(), Value::Int(1024)),
        (b"name".to_vec(), Value::Bytes(b"inbound-test".to_vec())),
        (b"piece length".to_vec(), Value::Int(1024)),
        (b"pieces".to_vec(), Value::Bytes(vec![0u8; 20])),
    ]);
    let bytes = encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]));
    match session
        .add_torrent(
            AddTorrent::TorrentFileBytes(bytes.into()),
            Some(AddTorrentOptions::default()),
        )
        .await
        .unwrap()
    {
        AddTorrentResponse::Added(_, handle) | AddTorrentResponse::AlreadyManaged(_, handle) => {
            handle.info_hash
        }
    }
}

fn inner_with_hash(hash: Id20, id: usize) -> Mutex<SessionInner> {
    Mutex::new(SessionInner {
        torrents: HashMap::new(),
        by_hash: HashMap::from([(hash, id)]),
        claims: HashMap::new(),
        next_id: id + 1,
        removals: HashMap::new(),
    })
}

#[test]
fn the_info_hash_guard_clears_its_own_entry_on_drop() {
    let hash = Id20::new([7; 20]);
    let inner = inner_with_hash(hash, 3);
    let guard = InfoHashReleaseGuard::new(&inner, hash, 3);
    assert!(inner.lock().by_hash.contains_key(&hash));
    drop(guard);
    assert!(inner.lock().by_hash.is_empty());
}

#[test]
fn the_info_hash_guard_leaves_an_entry_that_maps_to_another_torrent() {
    let hash = Id20::new([7; 20]);
    let inner = inner_with_hash(hash, 4);
    drop(InfoHashReleaseGuard::new(&inner, hash, 3));
    assert_eq!(inner.lock().by_hash.get(&hash), Some(&4));
}

#[tokio::test]
async fn a_dropped_delete_releases_the_info_hash() {
    let (_tmp, session) = quiet_session().await;
    let hash = host_torrent(&session).await;
    let id = *session.inner.lock().by_hash.get(&hash).unwrap();
    let polled =
        futures_util::FutureExt::now_or_never(session.delete(TorrentIdOrHash::Hash(hash), false));
    assert!(polled.is_none());
    let inner = session.inner.lock();
    assert!(!inner.by_hash.contains_key(&hash));
    assert!(!inner.torrents.contains_key(&id));
}

#[tokio::test]
async fn a_dropped_add_releases_the_info_hash() {
    let (_tmp, session) = quiet_session().await;
    let meta = announce_only_meta("http://127.0.0.1:1/announce", Vec::new());
    let blocked = session.p2p_proxy.write().await;
    let polled = futures_util::FutureExt::now_or_never(
        session.add_from_meta(meta, AddTorrentOptions::default()),
    );
    assert!(polled.is_none());
    drop(blocked);
    assert!(session.inner.lock().by_hash.is_empty());
}

#[tokio::test]
async fn a_removed_torrent_does_not_fail_a_route_change() {
    let (_tmp, session) = quiet_session().await;
    let hash = host_torrent(&session).await;
    let handle = session.get(TorrentIdOrHash::Hash(hash)).unwrap();
    session
        .delete(TorrentIdOrHash::Hash(hash), false)
        .await
        .unwrap();
    assert_eq!(session.apply_route(&handle, None, None).await, Ok(()));
}

async fn assert_closed_promptly(stream: &mut TcpStream) {
    let mut buf = [0u8; 1];
    let read = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf))
        .await
        .expect("connection was kept open");
    assert!(matches!(read, Ok(0) | Err(_)));
}

#[tokio::test]
async fn idle_inbound_connections_are_dropped_at_the_handshake_deadline() {
    let (_tmp, session) = quiet_session().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accept = tokio::spawn(run_accept_loop(
        listener,
        Arc::downgrade(&session),
        limits(8, 8, Duration::from_millis(300)),
    ));
    let mut idle = TcpStream::connect(addr).await.unwrap();
    assert_closed_promptly(&mut idle).await;
    accept.abort();
}

#[tokio::test]
async fn one_address_cannot_hold_every_inbound_handshake_slot() {
    let (_tmp, session) = quiet_session().await;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let accept = tokio::spawn(run_accept_loop(
        listener,
        Arc::downgrade(&session),
        limits(8, 2, Duration::from_secs(30)),
    ));
    let mut first = TcpStream::connect(addr).await.unwrap();
    let mut second = TcpStream::connect(addr).await.unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;
    let mut third = TcpStream::connect(addr).await.unwrap();
    assert_closed_promptly(&mut third).await;
    let mut buf = [0u8; 1];
    for held in [&mut first, &mut second] {
        assert!(
            tokio::time::timeout(Duration::from_millis(200), held.read(&mut buf))
                .await
                .is_err(),
            "handshakes within the share keep their slot"
        );
    }
    accept.abort();
}

fn raw_utp(packet_type: PacketType, id: u16, seq_nr: u16, ack_nr: u16) -> UtpHeader {
    UtpHeader {
        packet_type,
        connection_id: id,
        timestamp_micros: 0,
        timestamp_diff_micros: 0,
        wnd_size: 65536,
        seq_nr,
        ack_nr,
        selective_ack: None,
    }
}

async fn assert_utp_peer_is_reset(session: &Arc<Session>, limits: HandshakeLimits) {
    let utp = crate::utp::UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let server = utp.local_addr();
    let accept = tokio::spawn(run_utp_accept_loop(utp, Arc::downgrade(session), limits));
    let raw = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    raw.send_to(&raw_utp(PacketType::Syn, 40, 1, 0).encode(&[]), server)
        .await
        .unwrap();
    let mut buf = [0u8; 2048];
    let (n, _) = tokio::time::timeout(Duration::from_secs(2), raw.recv_from(&mut buf))
        .await
        .expect("no syn-ack")
        .unwrap();
    let (state, _) = UtpHeader::decode(&buf[..n]).unwrap();
    let data = raw_utp(PacketType::Data, 41, 2, state.seq_nr.wrapping_sub(1));
    raw.send_to(&data.encode(&[0x13; 20]), server)
        .await
        .unwrap();

    let deadline = tokio::time::Instant::now() + Duration::from_millis(2500);
    let mut seen = Vec::new();
    while let Ok(Ok((n, _))) = tokio::time::timeout_at(deadline, raw.recv_from(&mut buf)).await {
        seen.push(UtpHeader::decode(&buf[..n]).unwrap().0.packet_type);
    }
    accept.abort();
    assert_eq!(
        seen.iter().filter(|ty| **ty == PacketType::Reset).count(),
        1,
        "{seen:?}"
    );
    assert!(!seen.contains(&PacketType::Fin), "{seen:?}");
}

#[tokio::test]
async fn inbound_utp_peers_are_reset_once_when_no_torrent_is_hosted() {
    let (_tmp, session) = quiet_session().await;
    assert_utp_peer_is_reset(&session, limits(8, 8, Duration::from_secs(10))).await;
}

#[tokio::test]
async fn inbound_utp_peers_that_stall_the_handshake_are_reset_not_closed_gracefully() {
    let (_tmp, session) = quiet_session().await;
    host_torrent(&session).await;
    assert_utp_peer_is_reset(&session, limits(8, 8, Duration::from_millis(300))).await;
}

#[tokio::test]
async fn blocklisted_inbound_utp_peers_are_reset_once() {
    let (_tmp, session) = quiet_session().await;
    host_torrent(&session).await;
    session.blocklist.write().ban("127.0.0.1".parse().unwrap());
    assert_utp_peer_is_reset(&session, limits(8, 8, Duration::from_secs(10))).await;
}

#[tokio::test]
async fn the_session_utp_gate_refuses_syns_from_blocklisted_sources() {
    let (_tmp, session) = quiet_session().await;
    let port = session
        .utp_socket()
        .expect("utp socket")
        .local_addr()
        .port();
    let server = SocketAddr::from(([127, 0, 0, 1], port));
    let reply_to_syn = |conn_id: u16, wait: Duration| async move {
        let raw = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        raw.send_to(&raw_utp(PacketType::Syn, conn_id, 1, 0).encode(&[]), server)
            .await
            .unwrap();
        let mut buf = [0u8; 2048];
        let (n, _) = tokio::time::timeout(wait, raw.recv_from(&mut buf))
            .await
            .ok()?
            .ok()?;
        Some(UtpHeader::decode(&buf[..n]).unwrap().0.packet_type)
    };
    session.blocklist.write().ban("127.0.0.1".parse().unwrap());
    assert_eq!(reply_to_syn(70, Duration::from_millis(300)).await, None);
    *session.blocklist.write() = BlockList::default();
    assert_eq!(
        reply_to_syn(80, Duration::from_secs(2)).await,
        Some(PacketType::State)
    );
}

#[tokio::test]
async fn inbound_utp_peers_without_a_handshake_slot_are_reset_once() {
    let (_tmp, session) = quiet_session().await;
    host_torrent(&session).await;
    assert_utp_peer_is_reset(&session, limits(0, 0, Duration::from_secs(10))).await;
}

async fn ipv6_session() -> Option<(tempfile::TempDir, Arc<Session>)> {
    if !ipv6_loopback_available() {
        eprintln!("skipping: no IPv6 loopback on this host");
        return None;
    }
    let tmp = tempfile::tempdir().unwrap();
    let opts = SessionOptions {
        disable_dht: true,
        disable_local_service_discovery: true,
        listen: Some(ListenerOptions {
            listen_ipv6: true,
            ..Default::default()
        }),
        ..Default::default()
    };
    let session = Session::new_with_opts(tmp.path().to_path_buf(), opts)
        .await
        .unwrap();
    Some((tmp, session))
}

#[tokio::test]
async fn utp_stays_ipv4_only_unless_listen_ipv6_is_set() {
    let (_tmp, session) = quiet_session().await;
    assert!(session.utp_socket().unwrap().v6_socket().is_none());

    let tmp = tempfile::tempdir().unwrap();
    let session = Session::new_with_opts(
        tmp.path().to_path_buf(),
        SessionOptions {
            disable_dht: true,
            disable_local_service_discovery: true,
            listen: Some(ListenerOptions::default()),
            ..Default::default()
        },
    )
    .await
    .unwrap();
    assert!(session.utp_socket().unwrap().v6_socket().is_none());
    let loopback: SocketAddr = "[::1]:9".parse().unwrap();
    let err = session
        .utp_socket()
        .unwrap()
        .connect_timeout(loopback, Duration::from_secs(2))
        .await
        .expect_err("a v4-only session must not dial v6 peers");
    assert_eq!(err.kind(), std::io::ErrorKind::AddrNotAvailable);
}

#[tokio::test]
async fn listen_ipv6_adds_a_v6only_utp_socket_next_to_the_v4_one() {
    let Some((_tmp, session)) = ipv6_session().await else {
        return;
    };
    let utp = session.utp_socket().unwrap();
    let v6 = utp.v6_socket().expect("no v6 uTP socket");
    assert!(utp.local_addr().is_ipv4());
    assert!(v6.local_addr().is_ipv6());
    assert_ne!(v6.local_addr().port(), 0);
    assert_eq!(
        utp.v6_local_addr().map(|addr| addr.port()),
        Some(v6.local_addr().port())
    );
}

fn free_udp_port() -> u16 {
    std::net::UdpSocket::bind("[::1]:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port()
}

#[tokio::test]
async fn v6_utp_binding_prefers_the_listen_port_then_the_v4_port_then_ephemeral() {
    if !ipv6_loopback_available() {
        eprintln!("skipping: no IPv6 loopback on this host");
        return;
    }
    let held = bind_utp_v6(0, None, None).await.expect("v6 bind");
    let taken = held.local_addr().port();
    let held_too = bind_utp_v6(0, None, None).await.expect("v6 bind");
    let also_taken = held_too.local_addr().port();
    assert_ne!(taken, also_taken);

    let mut landed_on_listen_port = false;
    for _ in 0..8 {
        let (listen, v4) = (free_udp_port(), free_udp_port());
        let socket = bind_utp_v6(listen, Some(v4), None).await.expect("v6 bind");
        if socket.local_addr().port() == listen {
            landed_on_listen_port = true;
            break;
        }
    }
    assert!(landed_on_listen_port, "a free listen port was never used");

    let mut landed_on_v4_port = false;
    for _ in 0..8 {
        let v4 = free_udp_port();
        let socket = bind_utp_v6(taken, Some(v4), None).await.expect("v6 bind");
        if socket.local_addr().port() == v4 {
            landed_on_v4_port = true;
            break;
        }
    }
    assert!(landed_on_v4_port, "a free v4 port was never used");

    let fallback = bind_utp_v6(taken, Some(also_taken), None)
        .await
        .expect("ephemeral fallback");
    let port = fallback.local_addr().port();
    assert!(port != taken && port != also_taken);
    let fallback = bind_utp_v6(taken, None, None)
        .await
        .expect("ephemeral fallback");
    assert_ne!(fallback.local_addr().port(), taken);
}

#[tokio::test]
async fn v6_and_v4_utp_sockets_share_a_port_without_colliding() {
    let Some((_tmp, session)) = ipv6_session().await else {
        return;
    };
    let utp = session.utp_socket().unwrap();
    let v6 = utp.v6_socket().unwrap();
    if utp.local_addr().port() != v6.local_addr().port() {
        eprintln!("skipping: the v6 port was already taken on this host");
        return;
    }
    let v4_client = crate::utp::UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let v6_client = crate::utp::UtpSocket::bind("[::1]:0".parse().unwrap())
        .await
        .unwrap();
    let port = utp.local_addr().port();
    tokio::time::timeout(Duration::from_secs(10), async {
        v4_client
            .connect(SocketAddr::from(([127, 0, 0, 1], port)))
            .await
            .expect("v4 dial");
        v6_client
            .connect(SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port)))
            .await
            .expect("v6 dial");
    })
    .await
    .expect("dials timed out");
}

#[tokio::test]
async fn an_inbound_utp_peer_completes_the_handshake_over_ipv6_through_the_accept_loop() {
    let Some((_tmp, session)) = ipv6_session().await else {
        return;
    };
    let info_hash = host_torrent(&session).await;
    let port = session
        .utp_socket()
        .unwrap()
        .v6_local_addr()
        .unwrap()
        .port();
    let client = crate::utp::UtpSocket::bind("[::1]:0".parse().unwrap())
        .await
        .unwrap();
    let mut stream = tokio::time::timeout(
        Duration::from_secs(5),
        client.connect(SocketAddr::from((std::net::Ipv6Addr::LOCALHOST, port))),
    )
    .await
    .expect("v6 connect timed out")
    .unwrap();
    let hello = crate::wire::Handshake::new_with_features(info_hash, Id20([5u8; 20]), false, true);
    stream.write_all(&hello.to_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    let mut reply = [0u8; crate::wire::HANDSHAKE_LEN];
    tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut reply))
        .await
        .expect("no handshake reply")
        .unwrap();
    assert_eq!(&reply[28..48], info_hash.as_bytes());
}

#[tokio::test]
async fn outbound_utp_dials_to_v6_peers_leave_through_the_v6_socket() {
    let Some((_tmp, session)) = ipv6_session().await else {
        return;
    };
    let peer = crate::utp::UtpSocket::bind("[::1]:0".parse().unwrap())
        .await
        .unwrap();
    let peer_addr = peer.local_addr();
    let utp = session.utp_socket().unwrap();
    let accept = tokio::spawn(async move { peer.accept().await });
    let mut dialed = tokio::time::timeout(Duration::from_secs(5), utp.connect(peer_addr))
        .await
        .expect("v6 dial timed out")
        .expect("v6 dial failed");
    dialed.write_all(b"hi").await.unwrap();
    dialed.flush().await.unwrap();
    let inbound = tokio::time::timeout(Duration::from_secs(5), accept)
        .await
        .expect("peer saw no connection")
        .unwrap()
        .unwrap();
    assert_eq!(
        inbound.peer_addr().port(),
        utp.v6_local_addr().unwrap().port()
    );
    assert!(inbound.peer_addr().is_ipv6());
    assert_eq!(dialed.peer_addr(), peer_addr);
}

#[tokio::test]
async fn an_inbound_utp_peer_completes_the_handshake_through_the_accept_loop() {
    let (_tmp, session) = quiet_session().await;
    let info_hash = host_torrent(&session).await;
    let port = session.utp_socket().unwrap().local_addr().port();
    let client = crate::utp::UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let mut stream = client
        .connect(SocketAddr::from(([127, 0, 0, 1], port)))
        .await
        .unwrap();
    let hello = crate::wire::Handshake::new_with_features(info_hash, Id20([5u8; 20]), false, true);
    stream.write_all(&hello.to_bytes()).await.unwrap();
    stream.flush().await.unwrap();
    let mut reply = [0u8; crate::wire::HANDSHAKE_LEN];
    tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut reply))
        .await
        .expect("no handshake reply")
        .unwrap();
    assert_eq!(&reply[28..48], info_hash.as_bytes());
}
