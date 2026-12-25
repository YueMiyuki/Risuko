use std::net::{Ipv4Addr, SocketAddr, SocketAddrV4, UdpSocket as StdUdpSocket};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Instant;

use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch, Barrier};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

use super::bootstrap::bundled_seeds;
use super::routing::{self, Contact, NodeId};
use super::rpc::Expect;
use super::wire::*;
use super::*;

#[derive(Default)]
struct LoopbackEvents {
    bootstrap: AtomicUsize,
    hello: AtomicUsize,
    routing: AtomicUsize,
    source: AtomicUsize,
}

fn free_loopback_port() -> u16 {
    let socket = StdUdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
    socket.local_addr().unwrap().port()
}

// waits for the lookup to close its status channel
async fn finished(status: &mut watch::Receiver<KadLookupStatus>) {
    timeout(Duration::from_secs(10), async {
        while status.changed().await.is_ok() {}
    })
    .await
    .expect("the lookup ends");
}

fn config(directory: &std::path::Path, port: u16) -> KadConfig {
    let mut config = KadConfig::new(directory, port, 4662);
    config.bind_addr = Ipv4Addr::LOCALHOST;
    config.seeds = Some(Vec::new());
    config.allow_private_contacts = true;
    config
}

async fn test_service(timing: Timing) -> (Arc<KadService>, tempfile::TempDir, u16) {
    let directory = tempfile::tempdir().unwrap();
    let port = free_loopback_port();
    let mut config = config(directory.path(), port);
    config.timing = timing;
    let service = KadService::bind(config).await.unwrap();
    (service, directory, port)
}

async fn add_loopback_contact(service: &KadService, id: KadId, addr: SocketAddrV4) {
    let result =
        service
            .routing()
            .lock()
            .insert_for_test(Contact::new(id, addr, 4662, KAD_VERSION));
    assert!(matches!(
        result,
        routing::InsertResult::Inserted | routing::InsertResult::Updated
    ));
}

fn bootstrap_response(node_id: KadId) -> KadPacket {
    bootstrap_response_with(node_id, 4662, KAD_VERSION)
}

async fn ask(client: &UdpSocket, node: SocketAddrV4, packet: KadPacket) -> Option<KadPacket> {
    client.send_to(&packet.encode(), node).await.unwrap();
    let mut buffer = [0u8; 1500];
    match timeout(Duration::from_millis(400), client.recv_from(&mut buffer)).await {
        Ok(Ok((length, _))) => KadPacket::decode(&buffer[..length]).ok(),
        _ => None,
    }
}

async fn exchange_raw(client: &UdpSocket, node: SocketAddrV4, datagram: &[u8]) -> Vec<u8> {
    client.send_to(datagram, node).await.unwrap();
    let mut buffer = [0u8; 1500];
    let (length, _) = timeout(Duration::from_millis(400), client.recv_from(&mut buffer))
        .await
        .expect("an answer")
        .unwrap();
    buffer[..length].to_vec()
}

#[tokio::test]
async fn an_obfuscated_request_gets_an_obfuscated_answer() {
    use super::obfuscation::testing::{open_with_key, seal_for_node};

    let (service, _directory, port) = test_service(Timing::default()).await;
    let node = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let my_wire_id = wire::id_to_wire(&service.node_id().0);
    let client = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let hello = build_hello_request(&[3u8; 16], 4672, 4662, KAD_VERSION).encode();

    let sealed = seal_for_node(&hello, &my_wire_id, 0x1234_5678);
    let reply = exchange_raw(&client, node, &sealed).await;
    assert!(!obfuscation::is_plain(&reply));
    assert_eq!(reply[0] & 0x03, 2);
    let opened = open_with_key(&reply, 0x1234_5678).expect("sealed with the asker's key");
    assert_eq!(opened.receiver_key, 0x1234_5678);
    assert_ne!(opened.sender_key, 0);
    let packet = KadPacket::decode(&opened.payload).unwrap();
    assert_eq!(packet.opcode, OP_HELLO_RES);
    assert_eq!(
        parse_hello(&packet.payload).unwrap().id,
        service.node_id().0
    );

    let keyless = seal_for_node(&hello, &my_wire_id, 0);
    let reply = exchange_raw(&client, node, &keyless).await;
    assert_eq!(KadPacket::decode(&reply).unwrap().opcode, OP_HELLO_RES);

    let reply = exchange_raw(&client, node, &hello).await;
    assert_eq!(KadPacket::decode(&reply).unwrap().opcode, OP_HELLO_RES);

    let for_someone_else = seal_for_node(&hello, &[0x55u8; 16], 0x1234_5678);
    client.send_to(&for_someone_else, node).await.unwrap();
    let mut buffer = [0u8; 64];
    assert!(
        timeout(Duration::from_millis(150), client.recv_from(&mut buffer))
            .await
            .is_err()
    );
    service.shutdown().await;
}

#[tokio::test]
async fn two_nodes_talk_obfuscated_once_they_know_each_other() {
    let lookup = Timing {
        request_timeout: Duration::from_millis(300),
        deadline: Duration::from_secs(3),
        ..Timing::default()
    };
    let (alice, _alice_dir, alice_port) = test_service(lookup).await;
    let (bob, _bob_dir, bob_port) = test_service(lookup).await;
    let alice_addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, alice_port);
    let bob_addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, bob_port);
    let cancel = CancellationToken::new();
    let soon = || Instant::now() + Duration::from_secs(2);
    let ping = || KadPacket::new(OP_PING, Vec::new());

    let plain = alice
        .rpc
        .request(bob_addr, ping(), Expect::Pong, &cancel, soon())
        .await
        .unwrap();
    assert_eq!(plain.opcode, OP_PONG);
    assert_eq!(bob.rpc.crypt.key_from(alice_addr), 0);

    alice
        .rpc
        .crypt
        .learn(bob_addr, wire::id_to_wire(&bob.node_id().0), KAD_VERSION);
    let sealed = alice
        .rpc
        .request(bob_addr, ping(), Expect::Pong, &cancel, soon())
        .await
        .unwrap();
    assert_eq!(sealed.opcode, OP_PONG);
    assert_ne!(
        bob.rpc.crypt.key_from(alice_addr),
        0,
        "bob read a sealed request"
    );
    assert_ne!(
        alice.rpc.crypt.key_from(bob_addr),
        0,
        "alice read a sealed reply"
    );
    assert!(alice.rpc.crypt.seals_for(bob_addr));
    alice.shutdown().await;
    bob.shutdown().await;
}

#[tokio::test]
#[ignore = "needs a real aMule daemon that has this node in its nodes.dat"]
async fn interop_with_a_real_kad_node() {
    let var = |name: &str| std::env::var(name).unwrap_or_else(|_| panic!("{name} is not set"));
    let peer: SocketAddrV4 = var("KAD_INTEROP_PEER").parse().unwrap();
    let me: SocketAddrV4 = var("KAD_INTEROP_ME").parse().unwrap();
    let decoy_addr: SocketAddrV4 = var("KAD_INTEROP_DECOY").parse().unwrap();
    let mut node_id = [0u8; 16];
    hex::decode_to_slice(var("KAD_INTEROP_NODE_ID"), &mut node_id).unwrap();
    let decoy_id = [0x5au8; 16];

    let directory = tempfile::tempdir().unwrap();
    state::save(directory.path(), NodeId(node_id), &[]).unwrap();
    let mut config = config(directory.path(), me.port());
    config.seeds = Some(vec![peer]);
    config.bind_addr = *me.ip();
    let service = KadService::bind(config).await.unwrap();
    assert_eq!(service.node_id().0, node_id);
    let decoy = UdpSocket::bind(decoy_addr).await.unwrap();
    add_loopback_contact(&service, decoy_id, decoy_addr).await;
    let crypt = &service.rpc.crypt;
    let cancel = CancellationToken::new();
    let soon = || Instant::now() + Duration::from_secs(10);

    for _ in 0..45 {
        service.hello_contact(peer, &cancel, soon()).await;
        if crypt.seals_for(peer) {
            break;
        }
        sleep(Duration::from_secs(2)).await;
    }
    assert!(
        crypt.seals_for(peer),
        "the plain hello did not teach the peer's id"
    );
    let (by_id, _, _) = crypt.seen.read();
    println!("after hello: replies sealed for this node id so far: {by_id}");

    let pong = service
        .rpc
        .request(
            peer,
            KadPacket::new(OP_PING, Vec::new()),
            Expect::Pong,
            &cancel,
            soon(),
        )
        .await
        .expect("the real node answers a sealed ping");
    assert_eq!(pong.opcode, OP_PONG);
    let (_, by_key, _) = crypt.seen.read();
    assert!(
        by_key >= 1,
        "the pong was not sealed with the key this node sent"
    );
    assert!(crypt.seals_for(peer), "the sealed ping went unanswered");
    println!("outgoing: sealed ping answered with a sealed pong");

    let mut buffer = [0u8; 1500];
    let waited = timeout(Duration::from_secs(420), async {
        loop {
            let (length, from) = decoy.recv_from(&mut buffer).await.unwrap();
            if from.ip() == std::net::IpAddr::V4(*peer.ip()) {
                return length;
            }
        }
    })
    .await;
    let (by_id, by_key, replies) = crypt.seen.read();
    println!("opened by node id: {by_id}, opened by key: {by_key}, sealed replies sent: {replies}");
    println!(
        "obfuscated datagrams that could not be opened: {}",
        crypt.seen.unreadable.load(Ordering::Relaxed)
    );
    let length = waited.expect("the real node never contacted the node named in a sealed reply");
    assert!(
        by_id >= 1,
        "no sealed request from the real node was opened"
    );
    assert!(replies >= 1, "no sealed reply was sent");
    let datagram = &buffer[..length];
    let sealed_for_decoy = !obfuscation::is_plain(datagram)
        && obfuscation::testing::open_for_node(datagram, &wire::id_to_wire(&decoy_id)).is_some();
    println!(
        "incoming: the real node read a sealed reply and contacted the named node ({} bytes, sealed for it: {sealed_for_decoy})",
        length
    );
    service.shutdown().await;
}

#[tokio::test]
async fn a_hello_reply_that_asks_for_it_is_acknowledged() {
    use super::obfuscation::testing::{open_for_node, seal_for_node};

    let (alice, _alice_dir, _alice_port) = test_service(Timing::default()).await;
    let alice_wire_id = wire::id_to_wire(&alice.node_id().0);
    let peer = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let SocketAddr::V4(peer_addr) = peer.local_addr().unwrap() else {
        unreachable!()
    };
    let peer_id = [0x31u8; 16];
    let their_key = 0x00c0_ffee;
    let answered = tokio::spawn(async move {
        let mut buffer = [0u8; 1500];
        let (length, from) = peer.recv_from(&mut buffer).await.unwrap();
        assert_eq!(
            KadPacket::decode(&buffer[..length]).unwrap().opcode,
            OP_HELLO_REQ
        );
        let mut reply = wire::build_hello_response(&peer_id, peer_addr.port(), 4662, KAD_VERSION);
        assert_eq!(reply.payload[19], 1, "one tag so far");
        reply.payload[19] = 2;
        KadTag::uint(wire::TAG_MISC_OPTIONS, wire::MISC_OPTION_WANTS_ACK)
            .encode(&mut reply.payload);
        let sealed = seal_for_node(&reply.encode(), &alice_wire_id, their_key);
        peer.send_to(&sealed, from).await.unwrap();
        let (length, _) = timeout(Duration::from_secs(2), peer.recv_from(&mut buffer))
            .await
            .expect("an acknowledgement")
            .unwrap();
        let opened = open_for_node(&buffer[..length], &wire::id_to_wire(&peer_id))
            .expect("sealed for the peer");
        (
            opened.receiver_key,
            KadPacket::decode(&opened.payload).unwrap(),
        )
    });

    let cancel = CancellationToken::new();
    alice
        .hello_contact(peer_addr, &cancel, Instant::now() + Duration::from_secs(2))
        .await;
    let (receiver_key, ack) = answered.await.unwrap();
    assert_eq!(
        receiver_key, their_key,
        "the key the peer handed out comes back"
    );
    assert_eq!(ack.opcode, wire::OP_HELLO_RES_ACK);
    assert_eq!(ack.payload[..16], alice_wire_id);
    assert_eq!(ack.payload[16], 0);
    alice.shutdown().await;
}

#[tokio::test]
async fn a_node_that_cannot_read_obfuscation_is_asked_again_in_plain() {
    let lookup = Timing {
        request_timeout: Duration::from_millis(200),
        deadline: Duration::from_secs(3),
        ..Timing::default()
    };
    let (alice, _alice_dir, _alice_port) = test_service(lookup).await;
    let old = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let SocketAddr::V4(old_addr) = old.local_addr().unwrap() else {
        unreachable!()
    };
    let seen = Arc::new(AtomicUsize::new(0));
    let counted = seen.clone();
    tokio::spawn(async move {
        let mut buffer = [0u8; 1500];
        while let Ok((length, from)) = old.recv_from(&mut buffer).await {
            counted.fetch_add(1, Ordering::Relaxed);
            if buffer[..length] == KadPacket::new(OP_PING, Vec::new()).encode()[..] {
                let pong = wire::build_pong(from.port()).encode();
                let _ = old.send_to(&pong, from).await;
            }
        }
    });

    alice.rpc.crypt.learn(old_addr, [0x21u8; 16], KAD_VERSION);
    assert!(alice.rpc.crypt.seals_for(old_addr));
    let cancel = CancellationToken::new();
    let reply = alice
        .rpc
        .request(
            old_addr,
            KadPacket::new(OP_PING, Vec::new()),
            Expect::Pong,
            &cancel,
            Instant::now() + Duration::from_secs(2),
        )
        .await
        .unwrap();
    assert_eq!(reply.opcode, OP_PONG);
    assert_eq!(seen.load(Ordering::Relaxed), 2, "one sealed try, one plain");
    assert!(!alice.rpc.crypt.seals_for(old_addr));
    alice.shutdown().await;
}

#[tokio::test]
async fn the_node_answers_ping_hello_lookup_and_bootstrap_requests() {
    let (service, _directory, port) = test_service(Timing::default()).await;
    let known = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 40_000);
    add_loopback_contact(&service, [5u8; 16], known).await;
    let node = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port);
    let client = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let own_id = service.node_id().0;

    let pong = ask(&client, node, wire::build_ping()).await.unwrap();
    assert_eq!(pong.opcode, OP_PONG);
    assert_eq!(
        parse_pong(&pong.payload).unwrap(),
        client.local_addr().unwrap().port()
    );

    let hello = build_hello_request(&[3u8; 16], 4672, 4662, KAD_VERSION);
    let reply = ask(&client, node, hello).await.unwrap();
    assert_eq!(reply.opcode, OP_HELLO_RES);
    let hello = parse_hello(&reply.payload).unwrap();
    assert_eq!(
        (hello.id, hello.tcp_port, hello.version),
        (own_id, 4662, KAD_VERSION)
    );

    let lookup = build_routing_request(2, &[9u8; 16], &own_id);
    let reply = ask(&client, node, lookup).await.unwrap();
    assert_eq!(reply.opcode, OP_ROUTING_RES);
    let (_, contacts) = parse_routing_response(&reply.payload, 32).unwrap();
    assert_eq!(contacts.len(), 1);
    assert_eq!((contacts[0].id, contacts[0].udp_port), ([5u8; 16], 40_000));

    let misaddressed = build_routing_request(2, &[9u8; 16], &[1u8; 16]);
    assert!(ask(&client, node, misaddressed).await.is_none());
    let search = wire::build_source_search_request(&[9u8; 16], 10, 0);
    assert!(ask(&client, node, search).await.is_none());

    let reply = ask(&client, node, build_bootstrap_request()).await.unwrap();
    assert_eq!(reply.opcode, OP_BOOTSTRAP_RES);
    let (sender, contacts) = parse_bootstrap_response(&reply.payload).unwrap();
    assert_eq!((sender.id, contacts.len()), (own_id, 1));
    assert!(ask(&client, node, build_bootstrap_request())
        .await
        .is_none());
}

fn bootstrap_response_with(node_id: KadId, tcp_port: u16, version: u8) -> KadPacket {
    let mut payload = Vec::with_capacity(21);
    payload.extend_from_slice(&node_id);
    payload.extend_from_slice(&tcp_port.to_le_bytes());
    payload.push(version);
    payload.extend_from_slice(&0u16.to_le_bytes());
    KadPacket::new(OP_BOOTSTRAP_RES, payload)
}

fn direct_source(id: KadId, addr: SocketAddrV4) -> KadSourceRecord {
    KadSourceRecord {
        id,
        tags: vec![
            KadTag::uint(wire::TAG_SOURCE_TYPE, 1),
            KadTag::uint(
                wire::TAG_SOURCE_IP,
                u32::from_be_bytes(addr.ip().octets()) as u64,
            ),
            KadTag::uint(wire::TAG_SOURCE_PORT, addr.port() as u64),
        ],
    }
}

// mock nodes read requests the way current eMule and aMule nodes do
fn mock_read(datagram: &[u8], node_id: &KadId) -> Option<(KadPacket, u32)> {
    if obfuscation::is_plain(datagram) {
        return KadPacket::decode(datagram).ok().map(|packet| (packet, 0));
    }
    let wire_id = wire::id_to_wire(node_id);
    let opened = obfuscation::testing::open_for_node(datagram, &wire_id)?;
    let packet = KadPacket::decode(&opened.payload).ok()?;
    Some((packet, opened.sender_key))
}

fn mock_write(datagram: Vec<u8>, their_key: u32) -> Vec<u8> {
    match their_key {
        0 => datagram,
        key => obfuscation::testing::seal_with_key(&datagram, key),
    }
}

async fn run_loopback_node(
    socket: UdpSocket,
    node_id: KadId,
    sources: Vec<SocketAddrV4>,
    events: Arc<LoopbackEvents>,
    routing_observed: Option<mpsc::Sender<()>>,
    routing_barrier: Option<Arc<Barrier>>,
    shutdown: CancellationToken,
) {
    let mut buffer = vec![0u8; wire::MAX_DATAGRAM_SIZE];
    loop {
        let received = tokio::select! {
            _ = shutdown.cancelled() => break,
            result = socket.recv_from(&mut buffer) => result,
        };
        let Ok((length, remote)) = received else {
            break;
        };
        let Some((packet, their_key)) = mock_read(&buffer[..length], &node_id) else {
            continue;
        };
        let responses = match packet.opcode {
            OP_BOOTSTRAP_REQ => {
                events.bootstrap.fetch_add(1, Ordering::Relaxed);
                vec![bootstrap_response(node_id)]
            }
            OP_HELLO_REQ => {
                events.hello.fetch_add(1, Ordering::Relaxed);
                vec![wire::build_hello_response(
                    &node_id,
                    socket.local_addr().unwrap().port(),
                    4662,
                    KAD_VERSION,
                )]
            }
            OP_ROUTING_REQ => {
                events.routing.fetch_add(1, Ordering::Relaxed);
                if let Some(observed) = &routing_observed {
                    let _ = observed.send(()).await;
                }
                if let Some(barrier) = &routing_barrier {
                    barrier.wait().await;
                }
                let Ok((_, target, requested_node_id)) =
                    wire::parse_routing_request(&packet.payload)
                else {
                    continue;
                };
                if requested_node_id != node_id {
                    continue;
                }
                vec![wire::build_routing_response(&target, &[])]
            }
            OP_SEARCH_SOURCE_REQ => {
                events.source.fetch_add(1, Ordering::Relaxed);
                let Ok((target, _, _)) = wire::parse_source_search_request(&packet.payload) else {
                    continue;
                };
                sources
                    .iter()
                    .enumerate()
                    .map(|(index, source)| {
                        wire::build_source_search_response(
                            &target,
                            &[direct_source(
                                [node_id[0].wrapping_add(1 + index as u8); 16],
                                *source,
                            )],
                        )
                    })
                    .collect()
            }
            OP_PING => vec![KadPacket::new(OP_PONG, 4672u16.to_le_bytes().to_vec())],
            _ => continue,
        };
        for response in responses {
            let datagram = mock_write(response.encode(), their_key);
            let _ = socket.send_to(&datagram, remote).await;
        }
    }
}

async fn run_bootstrap_only_node(
    socket: UdpSocket,
    node_id: KadId,
    tcp_port: u16,
    version: u8,
    requests: Arc<AtomicUsize>,
    shutdown: CancellationToken,
) {
    let mut buffer = vec![0u8; wire::MAX_DATAGRAM_SIZE];
    loop {
        let received = tokio::select! {
            _ = shutdown.cancelled() => break,
            result = socket.recv_from(&mut buffer) => result,
        };
        let Ok((length, remote)) = received else {
            break;
        };
        let Some((packet, their_key)) = mock_read(&buffer[..length], &node_id) else {
            continue;
        };
        if packet.opcode != OP_BOOTSTRAP_REQ {
            continue;
        }
        requests.fetch_add(1, Ordering::Relaxed);
        let response = bootstrap_response_with(node_id, tcp_port, version);
        let datagram = mock_write(response.encode(), their_key);
        let _ = socket.send_to(&datagram, remote).await;
    }
}

struct ScriptedNode {
    id: KadId,
    referrals: Vec<KadWireContact>,
    silent_routing: bool,
    source: Option<SocketAddrV4>,
    compress_sources: bool,
    routing_gate: Option<Arc<Barrier>>,
    routing_delay: Duration,
    events: Arc<LoopbackEvents>,
}

impl ScriptedNode {
    fn new(id: KadId) -> Self {
        Self {
            id,
            referrals: Vec::new(),
            silent_routing: false,
            source: None,
            compress_sources: false,
            routing_gate: None,
            routing_delay: Duration::ZERO,
            events: Arc::new(LoopbackEvents::default()),
        }
    }
}

fn compressed(packet: &KadPacket) -> Vec<u8> {
    use std::io::Write;
    let mut encoder = flate2::write::ZlibEncoder::new(
        vec![wire::KAD_PROTOCOL_COMPRESSED, packet.opcode],
        flate2::Compression::fast(),
    );
    encoder.write_all(&packet.payload).unwrap();
    encoder.finish().unwrap()
}

fn loopback_wire_contact(id: KadId, addr: SocketAddrV4) -> KadWireContact {
    KadWireContact {
        id,
        ip: *addr.ip(),
        udp_port: addr.port(),
        tcp_port: 4662,
        version: KAD_VERSION,
    }
}

async fn spawn_scripted_node(
    node: ScriptedNode,
    shutdown: CancellationToken,
) -> (SocketAddrV4, JoinHandle<()>) {
    let (socket, addr) = bind_loopback_udp().await;
    let handle = tokio::spawn(async move {
        let mut buffer = vec![0u8; wire::MAX_DATAGRAM_SIZE];
        loop {
            let received = tokio::select! {
                _ = shutdown.cancelled() => break,
                result = socket.recv_from(&mut buffer) => result,
            };
            let Ok((length, remote)) = received else {
                break;
            };
            let Some((packet, their_key)) = mock_read(&buffer[..length], &node.id) else {
                continue;
            };
            let events = &node.events;
            let datagrams = match packet.opcode {
                OP_BOOTSTRAP_REQ => {
                    events.bootstrap.fetch_add(1, Ordering::Relaxed);
                    vec![bootstrap_response(node.id).encode()]
                }
                OP_HELLO_REQ => {
                    events.hello.fetch_add(1, Ordering::Relaxed);
                    vec![
                        wire::build_hello_response(&node.id, addr.port(), 4662, KAD_VERSION)
                            .encode(),
                    ]
                }
                OP_ROUTING_REQ => {
                    events.routing.fetch_add(1, Ordering::Relaxed);
                    if node.silent_routing {
                        continue;
                    }
                    sleep(node.routing_delay).await;
                    if let Some(gate) = &node.routing_gate {
                        gate.wait().await;
                    }
                    let Ok((_, target, _)) = wire::parse_routing_request(&packet.payload) else {
                        continue;
                    };
                    vec![wire::build_routing_response(&target, &node.referrals).encode()]
                }
                OP_SEARCH_SOURCE_REQ => {
                    events.source.fetch_add(1, Ordering::Relaxed);
                    let (Some(source), Ok((target, _, _))) = (
                        node.source,
                        wire::parse_source_search_request(&packet.payload),
                    ) else {
                        continue;
                    };
                    let response = wire::build_source_search_response(
                        &target,
                        &[direct_source([node.id[0].wrapping_add(1); 16], source)],
                    );
                    if node.compress_sources {
                        vec![compressed(&response)]
                    } else {
                        vec![response.encode()]
                    }
                }
                OP_PING => {
                    vec![KadPacket::new(OP_PONG, 4672u16.to_le_bytes().to_vec()).encode()]
                }
                _ => continue,
            };
            for datagram in datagrams {
                let _ = socket
                    .send_to(&mock_write(datagram, their_key), remote)
                    .await;
            }
        }
    });
    (addr, handle)
}

async fn bind_loopback_udp() -> (UdpSocket, SocketAddrV4) {
    let socket = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
        .await
        .unwrap();
    let addr = match socket.local_addr().unwrap() {
        SocketAddr::V4(addr) => addr,
        SocketAddr::V6(_) => unreachable!(),
    };
    (socket, addr)
}

async fn spawn_source_node(
    node_id: KadId,
    sources: Vec<SocketAddrV4>,
    events: Arc<LoopbackEvents>,
) -> (SocketAddrV4, CancellationToken, JoinHandle<()>) {
    let (socket, addr) = bind_loopback_udp().await;
    let shutdown = CancellationToken::new();
    let node = tokio::spawn(run_loopback_node(
        socket,
        node_id,
        sources,
        events,
        None,
        None,
        shutdown.clone(),
    ));
    (addr, shutdown, node)
}

fn loopback_lookup() -> Timing {
    Timing {
        request_timeout: Duration::from_millis(250),
        deadline: Duration::from_secs(3),
        retries: 0,
    }
}

fn fast_lookup() -> Timing {
    Timing {
        request_timeout: Duration::from_millis(300),
        deadline: Duration::from_secs(10),
        retries: 0,
    }
}

#[tokio::test]
async fn lookup_converges_after_the_closest_nodes_have_responded() {
    let stop = CancellationToken::new();
    let hash = [0x44; 16];
    let mut seed = ScriptedNode::new([0x80; 16]);
    let mut near_a = ScriptedNode::new([0x45; 16]);
    let mut near_b = ScriptedNode::new([0x46; 16]);
    for node in [&mut seed, &mut near_a, &mut near_b] {
        node.source = Some(SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 4662));
    }
    let (a_events, b_events, seed_events) = (
        near_a.events.clone(),
        near_b.events.clone(),
        seed.events.clone(),
    );
    let (a_addr, a_task) = spawn_scripted_node(near_a, stop.clone()).await;
    let (b_addr, b_task) = spawn_scripted_node(near_b, stop.clone()).await;
    seed.referrals = vec![
        loopback_wire_contact([0x45; 16], a_addr),
        loopback_wire_contact([0x46; 16], b_addr),
    ];
    let (seed_addr, seed_task) = spawn_scripted_node(seed, stop.clone()).await;
    let (service, _directory, _) = test_service(fast_lookup()).await;
    add_loopback_contact(&service, [0x80; 16], seed_addr).await;

    let lookup = service.lookup_sources(hash, 1, None, CancellationToken::new());
    let KadLookup {
        sources: _sources,
        mut status,
    } = lookup;
    finished(&mut status).await;

    for events in [&seed_events, &a_events, &b_events] {
        assert_eq!(events.routing.load(Ordering::Relaxed), 1);
        assert_eq!(events.source.load(Ordering::Relaxed), 1);
    }
    assert_eq!(status.borrow().queried_nodes, 3);
    assert_eq!(status.borrow().state, KadState::Ready);

    service.shutdown().await;
    stop.cancel();
    for task in [a_task, b_task, seed_task] {
        task.await.unwrap();
    }
}

#[tokio::test]
async fn timed_out_node_is_not_queried_again_within_one_lookup() {
    let stop = CancellationToken::new();
    let mut silent = ScriptedNode::new([0x45; 16]);
    silent.silent_routing = true;
    let silent_events = silent.events.clone();
    let (silent_addr, silent_task) = spawn_scripted_node(silent, stop.clone()).await;
    let referral = loopback_wire_contact([0x45; 16], silent_addr);
    let mut first = ScriptedNode::new([0x80; 16]);
    first.referrals = vec![referral.clone()];
    let mut second = ScriptedNode::new([0x81; 16]);
    second.referrals = vec![referral];
    second.routing_delay = Duration::from_millis(700);
    let second_events = second.events.clone();
    let (first_addr, first_task) = spawn_scripted_node(first, stop.clone()).await;
    let (second_addr, second_task) = spawn_scripted_node(second, stop.clone()).await;
    let (service, _directory, _) = test_service(fast_lookup()).await;
    add_loopback_contact(&service, [0x80; 16], first_addr).await;
    add_loopback_contact(&service, [0x81; 16], second_addr).await;

    let lookup = service.lookup_sources([0x44; 16], 1, None, CancellationToken::new());
    let KadLookup {
        sources: _sources,
        mut status,
    } = lookup;
    finished(&mut status).await;

    assert_eq!(second_events.routing.load(Ordering::Relaxed), 1);
    assert_eq!(silent_events.routing.load(Ordering::Relaxed), 1);
    assert_eq!(silent_events.source.load(Ordering::Relaxed), 0);

    service.shutdown().await;
    stop.cancel();
    for task in [silent_task, first_task, second_task] {
        task.await.unwrap();
    }
}

#[tokio::test]
async fn sources_stream_while_a_slow_node_is_still_pending() {
    let stop = CancellationToken::new();
    let gate = Arc::new(Barrier::new(2));
    let mut slow = ScriptedNode::new([0x45; 16]);
    slow.routing_gate = Some(gate.clone());
    let mut near = [0x46; 16];
    near[..4].fill(0x44);
    let mut fast = ScriptedNode::new(near);
    fast.source = Some(SocketAddrV4::new(Ipv4Addr::new(8, 8, 4, 4), 4662));
    let (slow_addr, slow_task) = spawn_scripted_node(slow, stop.clone()).await;
    let (fast_addr, fast_task) = spawn_scripted_node(fast, stop.clone()).await;
    let (service, _directory, _) = test_service(Timing {
        request_timeout: Duration::from_secs(5),
        ..fast_lookup()
    })
    .await;
    add_loopback_contact(&service, [0x45; 16], slow_addr).await;
    add_loopback_contact(&service, near, fast_addr).await;

    let lookup = service.lookup_sources([0x44; 16], 1, None, CancellationToken::new());
    let KadLookup {
        mut sources,
        mut status,
    } = lookup;
    let source = timeout(Duration::from_secs(2), sources.recv())
        .await
        .expect("source should arrive before the slow node answers")
        .unwrap();
    assert_eq!(
        source.addr,
        SocketAddrV4::new(Ipv4Addr::new(8, 8, 4, 4), 4662)
    );
    assert!(status.has_changed().is_ok(), "the lookup is still running");
    gate.wait().await;
    finished(&mut status).await;

    service.shutdown().await;
    stop.cancel();
    slow_task.await.unwrap();
    fast_task.await.unwrap();
}

#[tokio::test]
async fn compressed_source_response_is_delivered() {
    let stop = CancellationToken::new();
    let mut node = ScriptedNode::new([0x80; 16]);
    node.source = Some(SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 4662));
    node.compress_sources = true;
    let (addr, task) = spawn_scripted_node(node, stop.clone()).await;
    let (service, _directory, _) = test_service(fast_lookup()).await;
    add_loopback_contact(&service, [0x80; 16], addr).await;

    let lookup = service.lookup_sources([0x44; 16], 1, None, CancellationToken::new());
    let KadLookup {
        mut sources,
        mut status,
    } = lookup;
    finished(&mut status).await;
    let source = timeout(Duration::from_secs(1), sources.recv())
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        source.addr,
        SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 4662)
    );

    service.shutdown().await;
    stop.cancel();
    task.await.unwrap();
}

#[test]
fn bundled_seed_asset_is_bounded() {
    assert!(bundled_seeds().len() <= 32);
}

#[tokio::test]
async fn bind_fails_when_the_initial_identity_cannot_be_persisted() {
    let directory = tempfile::tempdir().unwrap();
    let blocking_file = directory.path().join("not-a-directory");
    std::fs::write(&blocking_file, b"x").unwrap();
    let config = config(&blocking_file.join("kad"), free_loopback_port());

    assert!(matches!(
        KadService::bind(config).await,
        Err(KadError::State(_))
    ));
}

#[test]
fn bootstrap_responder_validation_requires_a_usable_kad_contact() {
    let is_valid =
        |contact: &KadWireContact, local| contact.to_contact().is_valid_for_routing(local);
    let local_id = NodeId([0x11; 16]);
    let valid = KadWireContact {
        id: [0x22; 16],
        ip: Ipv4Addr::new(8, 8, 8, 8),
        udp_port: 4672,
        tcp_port: 4662,
        version: KAD_VERSION,
    };

    assert!(is_valid(&valid, local_id));

    let invalid_version = KadWireContact {
        version: 1,
        ..valid.clone()
    };
    assert!(!is_valid(&invalid_version, local_id));

    let udp_only = KadWireContact {
        tcp_port: 0,
        ..valid.clone()
    };
    assert!(is_valid(&udp_only, local_id));

    let missing_udp_port = KadWireContact {
        udp_port: 0,
        ..valid.clone()
    };
    assert!(!is_valid(&missing_udp_port, local_id));

    let private_endpoint = KadWireContact {
        ip: Ipv4Addr::new(10, 0, 0, 1),
        ..valid.clone()
    };
    assert!(!is_valid(&private_endpoint, local_id));

    let self_endpoint = KadWireContact {
        id: local_id.0,
        ..valid
    };
    assert!(!is_valid(&self_endpoint, local_id));
}

#[tokio::test]
async fn source_lookup_skips_contacts_before_kad_version_three() {
    let events = Arc::new(LoopbackEvents::default());
    let (node_addr, node_cancel, node) = spawn_source_node(
        [0x80; 16],
        vec![SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 4662)],
        events.clone(),
    )
    .await;
    let (service, _directory, _) = test_service(Timing {
        request_timeout: Duration::from_millis(250),
        deadline: Duration::from_secs(2),
        retries: 0,
    })
    .await;
    let inserted = service
        .routing()
        .lock()
        .insert_for_test(Contact::new([0x80; 16], node_addr, 4662, 2));
    assert!(matches!(
        inserted,
        routing::InsertResult::Inserted | routing::InsertResult::Updated
    ));

    let KadLookup {
        sources: _sources,
        mut status,
    } = service.lookup_sources([0x44; 16], 1234, None, CancellationToken::new());
    finished(&mut status).await;

    assert_eq!(events.routing.load(Ordering::Relaxed), 1);
    assert_eq!(events.source.load(Ordering::Relaxed), 0);

    service.shutdown().await;
    node_cancel.cancel();
    node.await.unwrap();
}

#[tokio::test]
async fn bootstrap_tries_bundled_seeds_after_an_unusable_cached_response() {
    let (bad_socket, bad_addr) = bind_loopback_udp().await;
    let bad_requests = Arc::new(AtomicUsize::new(0));
    let bad_shutdown = CancellationToken::new();
    let bad_node = tokio::spawn(run_bootstrap_only_node(
        bad_socket,
        [0x70; 16],
        4662,
        1,
        bad_requests.clone(),
        bad_shutdown.clone(),
    ));

    let seed_events = Arc::new(LoopbackEvents::default());
    let (seed_addr, seed_shutdown, seed_node) =
        spawn_source_node([0x80; 16], Vec::new(), seed_events.clone()).await;

    let directory = tempfile::tempdir().unwrap();
    let mut config = config(directory.path(), free_loopback_port());
    config.seeds = Some(vec![seed_addr]);
    config.timing = Timing {
        request_timeout: Duration::from_millis(250),
        deadline: Duration::from_secs(2),
        retries: 0,
    };
    let service = KadService::bind(config).await.unwrap();
    add_loopback_contact(&service, [0x70; 16], bad_addr).await;

    let cancel = CancellationToken::new();
    service
        .bootstrap(&cancel, Instant::now() + Duration::from_secs(2), |_| {})
        .await
        .expect("a valid seed should recover bootstrap");

    assert_eq!(bad_requests.load(Ordering::Relaxed), 1);
    assert_eq!(seed_events.bootstrap.load(Ordering::Relaxed), 1);

    service.shutdown().await;
    bad_shutdown.cancel();
    seed_shutdown.cancel();
    bad_node.await.unwrap();
    seed_node.await.unwrap();
}

#[tokio::test]
async fn silent_contacts_do_not_delay_bootstrap() {
    let mut silent = Vec::new();
    let (service, _directory, _) = test_service(Timing {
        request_timeout: Duration::from_secs(3),
        retries: 0,
        ..Timing::default()
    })
    .await;
    for index in 0..6u8 {
        let (socket, addr) = bind_loopback_udp().await;
        add_loopback_contact(&service, [0x10 + index; 16], addr).await;
        silent.push(socket);
    }
    let events = Arc::new(LoopbackEvents::default());
    let mut nodes = Vec::new();
    for index in 0..routing::ALPHA as u8 {
        let (addr, stop, node) =
            spawn_source_node([0x80 + index; 16], Vec::new(), events.clone()).await;
        add_loopback_contact(&service, [0x80 + index; 16], addr).await;
        nodes.push((stop, node));
    }

    timeout(
        Duration::from_secs(2),
        service.bootstrap(
            &CancellationToken::new(),
            Instant::now() + Duration::from_secs(20),
            |_| {},
        ),
    )
    .await
    .expect("enough answers end the bootstrap")
    .unwrap();
    assert_eq!(events.hello.load(Ordering::Relaxed), routing::ALPHA);

    service.shutdown().await;
    for (stop, node) in nodes {
        stop.cancel();
        node.await.unwrap();
    }
}

#[tokio::test]
async fn loopback_lookup_bootstraps_hello_routes_and_delivers_sources() {
    let events = Arc::new(LoopbackEvents::default());
    let (node_addr, node_cancel, node) = spawn_source_node(
        [0x80; 16],
        vec![SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 4662)],
        events.clone(),
    )
    .await;
    let (service, _directory, _) = test_service(loopback_lookup()).await;
    add_loopback_contact(&service, [0x80; 16], node_addr).await;

    let hash = [0x44; 16];
    let lookup = service.lookup_sources(hash, 1234, None, CancellationToken::new());
    let KadLookup {
        mut sources,
        mut status,
    } = lookup;
    finished(&mut status).await;
    let source = timeout(Duration::from_secs(1), sources.recv())
        .await
        .unwrap()
        .unwrap();

    assert_eq!(
        source.addr,
        SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 4662)
    );
    assert_eq!(status.borrow().state, KadState::Ready);
    assert_eq!(status.borrow().queried_nodes, 1);
    assert_eq!(status.borrow().discovered_sources, 1);
    assert_eq!(events.bootstrap.load(Ordering::Relaxed), 1);
    assert_eq!(events.hello.load(Ordering::Relaxed), 1);
    assert_eq!(events.routing.load(Ordering::Relaxed), 1);
    assert_eq!(events.source.load(Ordering::Relaxed), 1);

    service.shutdown().await;
    node_cancel.cancel();
    node.await.unwrap();
}

#[tokio::test]
async fn lookup_for_client_rejects_its_own_ed2k_source_hash() {
    let events = Arc::new(LoopbackEvents::default());
    let (node_addr, node_cancel, node) = spawn_source_node(
        [0x80; 16],
        vec![SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 4662)],
        events.clone(),
    )
    .await;
    let (service, _directory, _) = test_service(loopback_lookup()).await;
    add_loopback_contact(&service, [0x80; 16], node_addr).await;

    let lookup =
        service.lookup_sources([0x44; 16], 1234, Some([0x81; 16]), CancellationToken::new());
    let KadLookup {
        mut sources,
        mut status,
    } = lookup;
    finished(&mut status).await;

    assert!(timeout(Duration::from_secs(1), sources.recv())
        .await
        .unwrap()
        .is_none());
    assert_eq!(status.borrow().discovered_sources, 0);
    assert_eq!(events.source.load(Ordering::Relaxed), 1);

    service.shutdown().await;
    node_cancel.cancel();
    node.await.unwrap();
}

#[tokio::test]
async fn loopback_lookup_collects_split_source_response_datagrams() {
    let events = Arc::new(LoopbackEvents::default());
    let (node_addr, node_cancel, node) = spawn_source_node(
        [0x90; 16],
        vec![
            SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 4662),
            SocketAddrV4::new(Ipv4Addr::new(8, 8, 4, 4), 4662),
        ],
        events.clone(),
    )
    .await;
    let (service, _directory, _) = test_service(loopback_lookup()).await;
    add_loopback_contact(&service, [0x90; 16], node_addr).await;

    let lookup = service.lookup_sources([0x55; 16], 1234, None, CancellationToken::new());
    let KadLookup {
        mut sources,
        mut status,
    } = lookup;
    finished(&mut status).await;
    let mut discovered = Vec::new();
    while let Some(source) = sources.recv().await {
        discovered.push(source.addr);
    }

    assert_eq!(discovered.len(), 2);
    assert!(discovered.contains(&SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 4662,)));
    assert!(discovered.contains(&SocketAddrV4::new(Ipv4Addr::new(8, 8, 4, 4), 4662,)));
    assert_eq!(status.borrow().discovered_sources, 2);
    assert_eq!(events.source.load(Ordering::Relaxed), 1);

    service.shutdown().await;
    node_cancel.cancel();
    node.await.unwrap();
}

#[tokio::test]
async fn shutdown_cancels_lookup_blocked_on_a_full_source_receiver() {
    let events = Arc::new(LoopbackEvents::default());
    let (node_addr, node_cancel, node) = spawn_source_node(
        [0x80; 16],
        vec![
            SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 4662),
            SocketAddrV4::new(Ipv4Addr::new(8, 8, 4, 4), 4662),
        ],
        events,
    )
    .await;
    let (service, _directory, _) = test_service(loopback_lookup()).await;
    add_loopback_contact(&service, [0x80; 16], node_addr).await;

    let lookup = service.lookup_with_capacity([0x55; 16], 1234, None, CancellationToken::new(), 1);
    let KadLookup {
        sources,
        mut status,
    } = lookup;
    timeout(Duration::from_secs(1), async {
        loop {
            status
                .changed()
                .await
                .expect("lookup status sender should remain open");
            if status.borrow().discovered_sources == 1 {
                break;
            }
        }
    })
    .await
    .expect("first source should fill the bounded receiver");

    timeout(Duration::from_secs(1), service.shutdown())
        .await
        .expect("shutdown should cancel a source send blocked on receiver capacity");
    assert_eq!(status.borrow().state, KadState::Stopped);
    finished(&mut status).await;
    drop(sources);

    node_cancel.cancel();
    node.await.unwrap();
}

#[tokio::test]
async fn loopback_routing_requests_use_the_full_alpha_window() {
    let events = Arc::new(LoopbackEvents::default());
    let node_cancel = CancellationToken::new();
    let barrier = Arc::new(Barrier::new(routing::ALPHA + 1));
    let (routing_tx, mut routing_rx) = mpsc::channel(routing::ALPHA);
    let mut nodes = Vec::new();
    let mut addresses = Vec::new();
    for index in 0..routing::ALPHA {
        let (socket, addr) = bind_loopback_udp().await;
        addresses.push(addr);
        nodes.push(tokio::spawn(run_loopback_node(
            socket,
            [0x80 + index as u8; 16],
            vec![SocketAddrV4::new(
                Ipv4Addr::new(8, 8, 4, index as u8 + 1),
                4662,
            )],
            events.clone(),
            Some(routing_tx.clone()),
            Some(barrier.clone()),
            node_cancel.clone(),
        )));
    }
    drop(routing_tx);
    let (service, _directory, _) = test_service(Timing {
        request_timeout: Duration::from_secs(2),
        deadline: Duration::from_secs(5),
        retries: 0,
    })
    .await;
    for (index, addr) in addresses.into_iter().enumerate() {
        add_loopback_contact(&service, [0x80 + index as u8; 16], addr).await;
    }

    let lookup = service.lookup_sources([0x22; 16], 99, None, CancellationToken::new());
    let KadLookup {
        mut sources,
        mut status,
    } = lookup;
    timeout(Duration::from_millis(500), async {
        for _ in 0..routing::ALPHA {
            routing_rx.recv().await.unwrap();
        }
    })
    .await
    .expect("all alpha routing requests should be sent before a reply");
    timeout(Duration::from_millis(500), async {
        loop {
            status
                .changed()
                .await
                .expect("lookup status sender should remain open");
            if status.borrow().state == KadState::Searching
                && status.borrow().queried_nodes == routing::ALPHA
            {
                break;
            }
        }
    })
    .await
    .expect("status watcher should report routing progress before replies");
    barrier.wait().await;
    finished(&mut status).await;
    let mut discovered = Vec::new();
    while let Ok(Some(source)) = timeout(Duration::from_millis(50), sources.recv()).await {
        discovered.push(source.addr);
    }
    assert_eq!(status.borrow().queried_nodes, routing::ALPHA);
    assert_eq!(discovered.len(), routing::ALPHA);

    service.shutdown().await;
    node_cancel.cancel();
    for node in nodes {
        node.await.unwrap();
    }
}

#[tokio::test]
async fn loopback_timeout_cancellation_and_shutdown_release_the_socket() {
    let (blackhole, blackhole_addr) = bind_loopback_udp().await;
    let (service, _directory, port) = test_service(Timing {
        request_timeout: Duration::from_millis(40),
        deadline: Duration::from_millis(150),
        retries: 0,
    })
    .await;

    let cancel = CancellationToken::new();
    let timed_out = service
        .rpc
        .request(
            blackhole_addr,
            wire::build_ping(),
            Expect::Pong,
            &cancel,
            Instant::now() + Duration::from_millis(100),
        )
        .await;
    assert!(
        matches!(timed_out, Err(KadError::Io(error)) if error.kind() == std::io::ErrorKind::TimedOut)
    );
    assert_eq!(service.rpc.pending_count(), 0);

    let request_cancel = CancellationToken::new();
    let request_service = service.clone();
    let request_cancel_for_task = request_cancel.clone();
    let cancelled = tokio::spawn(async move {
        request_service
            .rpc
            .request(
                blackhole_addr,
                wire::build_ping(),
                Expect::Pong,
                &request_cancel_for_task,
                Instant::now() + Duration::from_secs(2),
            )
            .await
    });
    sleep(Duration::from_millis(10)).await;
    request_cancel.cancel();
    assert!(matches!(cancelled.await.unwrap(), Err(KadError::Cancelled)));
    assert_eq!(service.rpc.pending_count(), 0);

    let shutdown_service = service.clone();
    let interrupted_by_shutdown = tokio::spawn(async move {
        let no_cancel = CancellationToken::new();
        shutdown_service
            .rpc
            .request(
                blackhole_addr,
                wire::build_ping(),
                Expect::Pong,
                &no_cancel,
                Instant::now() + Duration::from_secs(2),
            )
            .await
    });
    sleep(Duration::from_millis(10)).await;
    service.shutdown().await;
    assert!(matches!(
        interrupted_by_shutdown.await.unwrap(),
        Err(KadError::Cancelled)
    ));
    assert_eq!(service.rpc.pending_count(), 0);
    drop(blackhole);
    let rebound = UdpSocket::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, port)).await;
    assert!(rebound.is_ok(), "Kad shutdown should release the UDP port");
}

#[tokio::test]
async fn cancelled_lookup_does_not_record_a_service_timeout() {
    let (service, _directory, _port) = test_service(Timing::default()).await;
    add_loopback_contact(
        &service,
        [0x44; 16],
        SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4672),
    )
    .await;
    service.update_health(|health| health.state = KadState::Ready);
    let cancel = CancellationToken::new();
    cancel.cancel();

    let lookup = service.lookup_sources([0x33; 16], 1, None, cancel);
    let KadLookup {
        sources: _sources,
        mut status,
    } = lookup;
    finished(&mut status).await;
    assert_eq!(status.borrow().state, KadState::Stopped);

    let health = service.health_snapshot().await;
    assert_eq!(health.state, KadState::Ready);
    assert_ne!(health.last_error.as_deref(), Some("cancelled"));

    service.shutdown().await;
}
