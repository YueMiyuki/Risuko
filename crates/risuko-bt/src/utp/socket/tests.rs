use super::*;
use crate::test_util::{eventually, ipv6_loopback_available};
use crate::utp::inbound::{InboundGate, MAX_PENDING_INBOUND_PER_IP};
use crate::utp::packet::{PacketType, UtpHeader};
use crate::utp::router::MAX_DATAGRAM;
use std::net::Ipv6Addr;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

async fn loopback_pair() -> (Arc<UtpSocket>, Arc<UtpSocket>) {
    let a = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let b = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    (a, b)
}

#[tokio::test]
async fn proxy_router_survives_a_closed_association() {
    use tokio::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let (assoc_tx, mut assoc_rx) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let (mut control, _) = listener.accept().await.unwrap();
            let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
            let relay_port = relay.local_addr().unwrap().port();
            crate::test_util::socks5_grant_udp_associate(&mut control, relay_port).await;
            let _ = assoc_tx.send((relay, control));
        }
    });
    let connector = ProxyConnector::from_proxy(
        risuko_http::Proxy::all(format!("socks5h://{proxy_addr}")).unwrap(),
    )
    .connect_timeout(Duration::from_secs(2));
    let socket = UtpSocket::bind_with_proxy("127.0.0.1:0".parse().unwrap(), Some(connector))
        .await
        .unwrap();
    let (_relay, control) = assoc_rx.recv().await.unwrap();
    drop(control);
    tokio::time::timeout(Duration::from_secs(5), assoc_rx.recv())
        .await
        .expect("association was not rebuilt")
        .unwrap();
    let finished = socket
        .proxy_router_handle
        .lock()
        .as_ref()
        .is_some_and(|handle| handle.is_finished());
    assert!(
        !finished,
        "proxy router exited after the association closed"
    );
}

#[tokio::test]
async fn a_proxied_v4_socket_relays_ipv6_dials_through_the_proxy() {
    use tokio::net::TcpListener;
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = listener.local_addr().unwrap();
    let relay = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let relay_port = relay.local_addr().unwrap().port();
    let control = tokio::spawn(async move {
        let (mut control, _) = listener.accept().await.unwrap();
        crate::test_util::socks5_grant_udp_associate(&mut control, relay_port).await;
        let _held = control;
        std::future::pending::<()>().await;
    });
    let connector = ProxyConnector::from_proxy(
        risuko_http::Proxy::all(format!("socks5h://{proxy_addr}")).unwrap(),
    )
    .connect_timeout(Duration::from_secs(2));
    let socket = UtpSocket::bind_with_proxy("127.0.0.1:0".parse().unwrap(), Some(connector))
        .await
        .unwrap();
    assert!(socket.v6_socket().is_none());
    let remote: SocketAddr = "[2001:db8::7]:6881".parse().unwrap();
    let dialing = Arc::clone(&socket);
    let dial = tokio::spawn(async move {
        dialing
            .connect_timeout(remote, Duration::from_secs(2))
            .await
    });
    let mut frame = [0u8; 2048];
    let (n, _) = tokio::time::timeout(Duration::from_secs(5), relay.recv_from(&mut frame))
        .await
        .expect("the IPv6 dial never reached the proxy relay")
        .unwrap();
    assert!(n > 22);
    assert_eq!(frame[3], 4, "the relay header must name an IPv6 target");
    dial.abort();
    control.abort();
}

#[tokio::test]
async fn handshake_then_echo() {
    let (client_sock, server_sock) = loopback_pair().await;
    let server_addr = server_sock.local_addr();

    let server = tokio::spawn(async move {
        let mut s = server_sock.accept().await.unwrap();
        let mut buf = [0u8; 5];
        s.read_exact(&mut buf).await.unwrap();
        s.write_all(&buf).await.unwrap();
        s.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    });

    tokio::time::timeout(Duration::from_secs(5), async move {
        let mut c = client_sock.connect(server_addr).await.unwrap();
        c.write_all(b"hello").await.unwrap();
        c.flush().await.unwrap();
        let mut echo = [0u8; 5];
        c.read_exact(&mut echo).await.unwrap();
        assert_eq!(&echo, b"hello");
    })
    .await
    .expect("echo round trip timed out");
    server.await.unwrap();
}

#[tokio::test]
async fn bulk_transfer_preserves_bytes() {
    let (client_sock, server_sock) = loopback_pair().await;
    let server_addr = server_sock.local_addr();
    const N: usize = 256 * 1024;
    let data: Vec<u8> = (0..N).map(|i| (i % 251) as u8).collect();
    let expected = data.clone();

    let server = tokio::spawn(async move {
        let mut s = server_sock.accept().await.unwrap();
        let mut got = Vec::new();
        s.read_to_end(&mut got).await.unwrap();
        got
    });

    tokio::time::timeout(Duration::from_secs(20), async move {
        let mut c = client_sock.connect(server_addr).await.unwrap();
        c.write_all(&data).await.unwrap();
        c.shutdown().await.unwrap();
    })
    .await
    .expect("bulk send timed out");

    let got = tokio::time::timeout(Duration::from_secs(20), server)
        .await
        .expect("bulk recv timed out")
        .unwrap();
    assert_eq!(got.len(), expected.len());
    assert_eq!(got, expected);
}

#[tokio::test]
async fn connect_to_dead_peer_times_out() {
    let sock = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let dead: SocketAddr = "127.0.0.1:1".parse().unwrap();
    let err = sock
        .connect_timeout(dead, Duration::from_millis(600))
        .await
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::TimedOut);
}

async fn dual_stack_pair() -> Option<(Arc<UtpSocket>, Arc<UtpSocket>)> {
    if !ipv6_loopback_available() {
        eprintln!("skipping: no IPv6 loopback on this host");
        return None;
    }
    let v4 = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let v6 = UtpSocket::bind_v6_only_with_proxy(0, None).await.unwrap();
    v4.attach_v6(v6.clone());
    Some((v4, v6))
}

async fn dial_and_accept(
    dialer: &UtpSocket,
    listener: &Arc<UtpSocket>,
    target: SocketAddr,
) -> UtpStream {
    let listener = listener.clone();
    let accept = tokio::spawn(async move { listener.accept().await });
    let mut out = tokio::time::timeout(Duration::from_secs(5), dialer.connect(target))
        .await
        .expect("dial timed out")
        .expect("dial failed");
    out.write_all(b"hi").await.unwrap();
    out.flush().await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), accept)
        .await
        .expect("no inbound connection")
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn a_cancelled_dial_leaves_no_registered_connection() {
    let socket = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = silent.local_addr().unwrap();
    let dialer = socket.clone();
    let dial = tokio::spawn(async move { dialer.connect(target).await });
    tokio::time::timeout(Duration::from_secs(5), async {
        while socket.registry.lock().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("dial never registered");
    dial.abort();
    let _ = dial.await;
    assert!(socket.registry.lock().is_empty());
}

#[tokio::test]
async fn dials_pick_the_socket_that_matches_the_peers_address_family() {
    let Some((v4, v6)) = dual_stack_pair().await else {
        return;
    };
    let peer4 = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let peer6 = UtpSocket::bind("[::1]:0".parse().unwrap()).await.unwrap();

    let via4 = dial_and_accept(&v4, &peer4, peer4.local_addr()).await;
    assert_eq!(via4.peer_addr().port(), v4.local_addr().port());
    let via6 = dial_and_accept(&v4, &peer6, peer6.local_addr()).await;
    assert_eq!(via6.peer_addr().port(), v6.local_addr().port());
    assert!(via6.peer_addr().is_ipv6());
}

#[tokio::test]
async fn a_v4_mapped_peer_address_is_dialled_over_v4() {
    let Some((v4, _v6)) = dual_stack_pair().await else {
        return;
    };
    let peer = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let mapped = SocketAddr::new(
        IpAddr::V6(std::net::Ipv4Addr::LOCALHOST.to_ipv6_mapped()),
        peer.local_addr().port(),
    );
    assert!(mapped.is_ipv6());
    let inbound = dial_and_accept(&v4, &peer, mapped).await;
    assert!(inbound.peer_addr().is_ipv4());
}

#[tokio::test]
async fn address_families_without_a_socket_are_refused_not_misrouted() {
    let Some((_v4, v6)) = dual_stack_pair().await else {
        return;
    };
    let v4_only = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let wanted = [
        (&v4_only, "[::1]:9"),
        (&v6, "127.0.0.1:9"),
        (&v4_only, "[2001:db8::1]:9"),
    ];
    for (socket, addr) in wanted {
        let err = socket
            .connect_timeout(addr.parse().unwrap(), Duration::from_secs(1))
            .await
            .expect_err("dial must be refused");
        assert_eq!(err.kind(), io::ErrorKind::AddrNotAvailable, "{addr}");
    }
}

#[tokio::test]
async fn v6_dials_follow_the_proxy_route_of_the_primary_socket() {
    let Some((v4, _v6)) = dual_stack_pair().await else {
        return;
    };
    let peer6 = UtpSocket::bind("[::1]:0".parse().unwrap()).await.unwrap();
    let target = peer6.local_addr();
    dial_and_accept(&v4, &peer6, target).await;

    let closed = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let proxy_addr = closed.local_addr().unwrap();
    drop(closed);
    let connector = ProxyConnector::from_proxy(
        risuko_http::Proxy::all(format!("socks5h://{proxy_addr}")).unwrap(),
    )
    .connect_timeout(Duration::from_secs(2));
    tokio::time::timeout(
        Duration::from_secs(10),
        v4.reconfigure_proxy(Some(connector)),
    )
    .await
    .expect("reconfigure timed out");

    let err = tokio::time::timeout(Duration::from_secs(5), v4.connect(target))
        .await
        .expect("blocked dial must fail fast")
        .expect_err("v6 dial escaped the proxy");
    assert_eq!(err.kind(), io::ErrorKind::Unsupported);

    tokio::time::timeout(Duration::from_secs(10), v4.reconfigure_proxy(None))
        .await
        .expect("reconfigure timed out");
    dial_and_accept(&v4, &peer6, target).await;
}

#[tokio::test]
async fn the_inbound_filter_and_shutdown_reach_the_v6_sibling() {
    let Some((v4, v6)) = dual_stack_pair().await else {
        return;
    };
    let seen: Arc<Mutex<Vec<IpAddr>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    v4.set_inbound_filter(move |ip| {
        recorded.lock().push(ip);
        false
    });
    let raw = UdpSocket::bind("[::1]:0").await.unwrap();
    let v6_target = SocketAddr::new(IpAddr::V6(Ipv6Addr::LOCALHOST), v6.local_addr().port());
    let syn = raw_header(PacketType::Syn, 920, 1, 0);
    raw.send_to(&syn.encode(&[]), v6_target).await.unwrap();
    eventually("the filter to see the v6 SYN", || !seen.lock().is_empty()).await;
    assert!(received_types(&raw, Duration::from_millis(200))
        .await
        .is_empty());
    assert!(v6.registry.lock().is_empty());
    assert_eq!(*seen.lock(), vec![IpAddr::V6(Ipv6Addr::LOCALHOST)]);

    let late = UtpSocket::bind_v6_only_with_proxy(0, None).await.unwrap();
    assert!(late.gate.filter.read().is_none());
    let primary = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    primary.refuse_inbound();
    primary.attach_v6(late.clone());
    assert!(late.gate.filter.read().is_some());

    v4.shutdown();
    assert!(v6.router_handle.lock().is_none());
}

#[tokio::test]
async fn drop_clears_registry_to_close_driver_channels() {
    let sock = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let registry = sock.registry.clone();
    let key: ConnKey = ("127.0.0.1:9".parse().unwrap(), 7);
    let (registration, mut rx) = Registration::new(false);
    registry.lock().insert(key, registration);

    drop(sock);

    assert!(registry.lock().is_empty());
    let received = tokio::time::timeout(Duration::from_millis(100), rx.recv())
        .await
        .expect("registry sender kept the driver channel open");
    assert!(received.is_none());
}

async fn lossy_relay(
    server: SocketAddr,
    drop_c2s: fn(usize) -> bool,
    drop_s2c: fn(usize) -> bool,
) -> SocketAddr {
    let front = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let back = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let front_addr = front.local_addr().unwrap();
    let client: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));
    {
        let (front, back, client) = (front.clone(), back.clone(), client.clone());
        tokio::spawn(async move {
            let mut buf = [0u8; MAX_DATAGRAM];
            let mut n_seen = 0usize;
            while let Ok((n, from)) = front.recv_from(&mut buf).await {
                *client.lock() = Some(from);
                let drop = drop_c2s(n_seen);
                n_seen += 1;
                if !drop {
                    let _ = back.send_to(&buf[..n], server).await;
                }
            }
        });
    }
    tokio::spawn(async move {
        let mut buf = [0u8; MAX_DATAGRAM];
        let mut n_seen = 0usize;
        while let Ok((n, _)) = back.recv_from(&mut buf).await {
            let drop = drop_s2c(n_seen);
            n_seen += 1;
            let target = *client.lock();
            if let (false, Some(target)) = (drop, target) {
                let _ = front.send_to(&buf[..n], target).await;
            }
        }
    });
    front_addr
}

#[tokio::test]
async fn bulk_transfer_survives_loss_and_a_lost_syn_ack() {
    let (client_sock, server_sock) = loopback_pair().await;
    let relay = lossy_relay(
        server_sock.local_addr(),
        |i| i > 0 && i % 7 == 0,
        |i| i == 0,
    )
    .await;
    const N: usize = 200 * 1024;
    let data: Vec<u8> = (0..N).map(|i| (i % 253) as u8).collect();
    let expected = data.clone();

    let server = tokio::spawn(async move {
        let mut s = server_sock.accept().await.unwrap();
        let mut got = Vec::new();
        s.read_to_end(&mut got).await.unwrap();
        got
    });
    tokio::time::timeout(Duration::from_secs(30), async move {
        let mut c = client_sock.connect(relay).await.unwrap();
        c.write_all(&data).await.unwrap();
        c.shutdown().await.unwrap();
    })
    .await
    .expect("lossy send timed out");
    let got = tokio::time::timeout(Duration::from_secs(30), server)
        .await
        .expect("lossy recv timed out")
        .unwrap();
    assert_eq!(got.len(), expected.len());
    assert!(got == expected, "payload corrupted across retransmissions");
}

#[tokio::test]
async fn unknown_connection_is_answered_with_reset() {
    let sock = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let raw = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let stray = UtpHeader {
        packet_type: PacketType::Data,
        connection_id: 4242,
        timestamp_micros: 1,
        timestamp_diff_micros: 0,
        wnd_size: 1000,
        seq_nr: 77,
        ack_nr: 5,
        selective_ack: None,
    };
    raw.send_to(&stray.encode(b"hi"), sock.local_addr())
        .await
        .unwrap();
    let mut buf = [0u8; 64];
    let (n, _) = tokio::time::timeout(Duration::from_secs(2), raw.recv_from(&mut buf))
        .await
        .expect("no reset received")
        .unwrap();
    let (reset, _) = UtpHeader::decode(&buf[..n]).unwrap();
    assert_eq!(reset.packet_type, PacketType::Reset);
    assert_eq!(reset.connection_id, 4242);
    assert_eq!(reset.ack_nr, 77);
}

async fn assert_reset_aborts_connect(reset_id: fn(u16) -> u16, reset_ack: Option<fn(u16) -> u16>) {
    let client_sock = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let raw = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let raw_addr = raw.local_addr().unwrap();
    let responder = {
        let raw = raw.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; MAX_DATAGRAM];
            let (n, client) = raw.recv_from(&mut buf).await.unwrap();
            let (syn, _) = UtpHeader::decode(&buf[..n]).unwrap();
            assert_eq!(syn.packet_type, PacketType::Syn);
            let mut state = syn.clone();
            state.packet_type = PacketType::State;
            state.seq_nr = 1000;
            state.ack_nr = syn.seq_nr;
            raw.send_to(&state.encode(&[]), client).await.unwrap();
            let mut reset = state;
            reset.packet_type = PacketType::Reset;
            reset.connection_id = reset_id(syn.connection_id);
            if let Some(ack) = reset_ack {
                reset.ack_nr = ack(syn.seq_nr);
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
            raw.send_to(&reset.encode(&[]), client).await.unwrap();
        })
    };
    let mut stream = client_sock.connect(raw_addr).await.unwrap();
    responder.await.unwrap();
    let mut buf = [0u8; 8];
    let err = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf))
        .await
        .expect("reset not observed")
        .unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::ConnectionReset);
}

#[tokio::test]
async fn reset_addressed_to_send_id_aborts_the_connection() {
    assert_reset_aborts_connect(|id| id.wrapping_add(1), None).await;
}

#[tokio::test]
async fn reset_answering_a_state_packet_aborts_the_connection() {
    let next_seq = |syn_seq: u16| syn_seq.wrapping_add(1);
    assert_reset_aborts_connect(|id| id, Some(next_seq)).await;
    assert_reset_aborts_connect(|id| id.wrapping_add(1), Some(next_seq)).await;
}

#[tokio::test]
async fn oversized_datagrams_are_dropped_instead_of_truncated() {
    let client_sock = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let raw = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let raw_addr = raw.local_addr().unwrap();
    let peer = {
        let raw = raw.clone();
        tokio::spawn(async move {
            let mut buf = [0u8; MAX_DATAGRAM];
            let (n, client) = raw.recv_from(&mut buf).await.unwrap();
            let (syn, _) = UtpHeader::decode(&buf[..n]).unwrap();
            let state = UtpHeader {
                packet_type: PacketType::State,
                connection_id: syn.connection_id,
                timestamp_micros: 1,
                timestamp_diff_micros: 0,
                wnd_size: 65536,
                seq_nr: 1000,
                ack_nr: syn.seq_nr,
                selective_ack: None,
            };
            raw.send_to(&state.encode(&[]), client).await.unwrap();
            let data = UtpHeader {
                packet_type: PacketType::Data,
                ..state
            };
            raw.send_to(&data.encode(&[7u8; 3000]), client)
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(200)).await;
            raw.send_to(&data.encode(b"ok"), client).await.unwrap();
        })
    };
    let mut stream = client_sock.connect(raw_addr).await.unwrap();
    peer.await.unwrap();
    let mut buf = [0u8; 4096];
    let n = tokio::time::timeout(Duration::from_secs(2), stream.read(&mut buf))
        .await
        .expect("no data delivered")
        .unwrap();
    assert!(&buf[..n] == b"ok", "read {n} bytes");
}

#[tokio::test]
async fn path_mtu_discovery_raises_packet_size_on_a_roomy_path() {
    let (client_sock, server_sock) = loopback_pair().await;
    if !client_sock.sender.can_probe() {
        return;
    }
    let server_addr = server_sock.local_addr();
    let data: Vec<u8> = (0..512 * 1024).map(|i| (i % 249) as u8).collect();
    let expected = data.clone();
    let server = tokio::spawn(async move {
        let mut s = server_sock.accept().await.unwrap();
        let mut got = Vec::new();
        s.read_to_end(&mut got).await.unwrap();
        got
    });
    let floor = tokio::time::timeout(Duration::from_secs(20), async move {
        let mut c = client_sock.connect(server_addr).await.unwrap();
        c.write_all(&data).await.unwrap();
        c.flush().await.unwrap();
        let floor = c.mtu_floor();
        c.shutdown().await.unwrap();
        floor
    })
    .await
    .expect("transfer timed out");
    assert_eq!(server.await.unwrap(), expected);
    assert!(
        floor > 1254,
        "loopback carries more than the starting size (floor {floor})"
    );
}

#[tokio::test]
async fn path_mtu_discovery_settles_below_a_narrow_path() {
    const PATH_MTU: usize = 1300;
    let (client_sock, server_sock) = loopback_pair().await;
    if !client_sock.sender.can_probe() {
        return;
    }
    let server_addr = server_sock.local_addr();
    let front = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let back = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let relay = front.local_addr().unwrap();
    let client_addr: Arc<Mutex<Option<SocketAddr>>> = Arc::new(Mutex::new(None));
    {
        let (front, back, client_addr) = (front.clone(), back.clone(), client_addr.clone());
        tokio::spawn(async move {
            let mut seen = std::collections::HashSet::new();
            let mut buf = [0u8; MAX_DATAGRAM];
            while let Ok((n, from)) = front.recv_from(&mut buf).await {
                *client_addr.lock() = Some(from);
                let seq = u16::from_be_bytes([buf[16], buf[17]]);
                if n > PATH_MTU && seen.insert(seq) {
                    continue;
                }
                let _ = back.send_to(&buf[..n], server_addr).await;
            }
        });
    }
    tokio::spawn(async move {
        let mut buf = [0u8; MAX_DATAGRAM];
        while let Ok((n, _)) = back.recv_from(&mut buf).await {
            let target = *client_addr.lock();
            if let Some(target) = target {
                let _ = front.send_to(&buf[..n], target).await;
            }
        }
    });

    let data: Vec<u8> = (0..512 * 1024).map(|i| (i % 241) as u8).collect();
    let expected = data.clone();
    let server = tokio::spawn(async move {
        let mut s = server_sock.accept().await.unwrap();
        let mut got = Vec::new();
        s.read_to_end(&mut got).await.unwrap();
        got
    });
    let floor = tokio::time::timeout(Duration::from_secs(30), async move {
        let mut c = client_sock.connect(relay).await.unwrap();
        c.write_all(&data).await.unwrap();
        c.flush().await.unwrap();
        let floor = c.mtu_floor();
        c.shutdown().await.unwrap();
        floor
    })
    .await
    .expect("transfer over the narrow path timed out");
    assert!(server.await.unwrap() == expected, "payload corrupted");
    assert!(
        floor > 1254 && floor <= PATH_MTU,
        "floor {floor} should settle between the start size and the path MTU"
    );
}

fn raw_header(packet_type: PacketType, connection_id: u16, seq_nr: u16, ack_nr: u16) -> UtpHeader {
    UtpHeader {
        packet_type,
        connection_id,
        timestamp_micros: 0,
        timestamp_diff_micros: 0,
        wnd_size: 65536,
        seq_nr,
        ack_nr,
        selective_ack: None,
    }
}

async fn raw_syn(raw: &UdpSocket, server: SocketAddr, id: u16) -> UtpHeader {
    let syn = raw_header(PacketType::Syn, id, 1, 0);
    raw.send_to(&syn.encode(&[]), server).await.unwrap();
    let mut buf = [0u8; 64];
    let (n, _) = tokio::time::timeout(Duration::from_secs(2), raw.recv_from(&mut buf))
        .await
        .expect("no syn-ack")
        .unwrap();
    let (state, _) = UtpHeader::decode(&buf[..n]).unwrap();
    assert_eq!(state.packet_type, PacketType::State);
    state
}

async fn raw_data(raw: &UdpSocket, server: SocketAddr, id: u16, state: &UtpHeader, p: &[u8]) {
    let data = raw_header(
        PacketType::Data,
        id.wrapping_add(1),
        2,
        state.seq_nr.wrapping_sub(1),
    );
    raw.send_to(&data.encode(p), server).await.unwrap();
}

async fn received_types(raw: &UdpSocket, window: Duration) -> Vec<PacketType> {
    received_until(raw, None, window).await
}

async fn received_until(
    raw: &UdpSocket,
    wanted: Option<PacketType>,
    limit: Duration,
) -> Vec<PacketType> {
    let deadline = tokio::time::Instant::now() + limit;
    let mut types = Vec::new();
    let mut buf = [0u8; 2048];
    while let Ok(Ok((n, _))) = tokio::time::timeout_at(deadline, raw.recv_from(&mut buf)).await {
        let ty = UtpHeader::decode(&buf[..n]).unwrap().0.packet_type;
        types.push(ty);
        if Some(ty) == wanted {
            break;
        }
    }
    types
}

#[tokio::test]
async fn a_syn_flood_is_bounded_and_nothing_is_accepted_without_data() {
    let socket = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let raw = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    for id in 0..5000u16 {
        let syn = raw_header(PacketType::Syn, id.wrapping_mul(2), 1, 0);
        raw.send_to(&syn.encode(&[]), socket.local_addr())
            .await
            .unwrap();
    }
    eventually("the half-open connections", || {
        socket.registry.lock().len() >= MAX_PENDING_INBOUND_PER_IP
    })
    .await;
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        socket.registry.lock().len(),
        MAX_PENDING_INBOUND_PER_IP,
        "one source address may hold only its share of half-open connections"
    );
    assert!(
        tokio::time::timeout(Duration::from_millis(100), socket.accept())
            .await
            .is_err(),
        "a connection that sent no data must not reach accept"
    );
    let replies = received_types(&raw, Duration::from_millis(500)).await;
    assert!(replies.len() <= MAX_PENDING_INBOUND_PER_IP);
    assert!(replies.iter().all(|ty| *ty == PacketType::State));
}

#[tokio::test]
async fn an_evicted_half_open_connection_is_dropped_without_a_reset() {
    let udp = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    let sender = Arc::new(UdpSender::new(udp.clone()));
    let registry = Registry::default();
    let gate = InboundGate::with_limits((2, 3), (16, 16));
    let (tx, _rx) = mpsc::channel(8);
    let mut peers = Vec::new();
    for i in 0..3u16 {
        let raw = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let syn = raw_header(PacketType::Syn, 100 + 2 * i, 1, 0);
        gate.open(&sender, &registry, &tx, raw.local_addr().unwrap(), &syn);
        peers.push(raw);
    }
    assert_eq!(registry.lock().len(), 2);
    eventually("the evicted driver to release its slots", || {
        gate.live.in_use() == 2 && gate.pending.in_use() == 2
    })
    .await;
    let window = Duration::from_millis(300);
    let seen = tokio::join!(
        received_types(&peers[0], window),
        received_types(&peers[1], window),
        received_types(&peers[2], window),
    );
    assert_eq!(seen.0, vec![PacketType::State]);
    assert_eq!(seen.1, vec![PacketType::State]);
    assert_eq!(seen.2, vec![PacketType::State]);
}

#[tokio::test]
async fn the_first_data_packet_hands_the_stream_to_accept() {
    let socket = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let raw = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let state = raw_syn(&raw, socket.local_addr(), 300).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(200), socket.accept())
            .await
            .is_err()
    );
    raw_data(&raw, socket.local_addr(), 300, &state, b"hello").await;
    let mut stream = tokio::time::timeout(Duration::from_secs(2), socket.accept())
        .await
        .expect("stream not delivered")
        .unwrap();
    let mut buf = [0u8; 16];
    let n = stream.read(&mut buf).await.unwrap();
    assert_eq!(&buf[..n], b"hello");
}

#[tokio::test]
async fn aborting_an_accepted_stream_sends_one_reset_and_no_fin() {
    let socket = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let raw = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let state = raw_syn(&raw, socket.local_addr(), 500).await;
    raw_data(&raw, socket.local_addr(), 500, &state, b"x").await;
    let stream = tokio::time::timeout(Duration::from_secs(2), socket.accept())
        .await
        .expect("stream not delivered")
        .unwrap();
    stream.abort();
    let seen = received_types(&raw, Duration::from_millis(2500)).await;
    assert_eq!(
        seen.iter().filter(|ty| **ty == PacketType::Reset).count(),
        1,
        "{seen:?}"
    );
    assert!(!seen.contains(&PacketType::Fin), "{seen:?}");
    assert!(socket.registry.lock().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn an_abort_racing_the_driver_still_delivers_its_reset() {
    let socket = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    for round in 0..100u16 {
        let raw = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let id = 100 + round * 4;
        let state = raw_syn(&raw, socket.local_addr(), id).await;
        raw_data(&raw, socket.local_addr(), id, &state, b"x").await;
        let stream = tokio::time::timeout(Duration::from_secs(2), socket.accept())
            .await
            .expect("stream not delivered")
            .unwrap();
        stream.abort();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(1500);
        let mut buf = [0u8; 2048];
        let mut reset = false;
        while !reset {
            let Ok(Ok((n, _))) = tokio::time::timeout_at(deadline, raw.recv_from(&mut buf)).await
            else {
                break;
            };
            reset = UtpHeader::decode(&buf[..n]).unwrap().0.packet_type == PacketType::Reset;
        }
        assert!(reset, "round {round}");
    }
}

#[tokio::test]
async fn a_dropped_stream_still_closes_with_a_fin() {
    let socket = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let raw = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let state = raw_syn(&raw, socket.local_addr(), 700).await;
    raw_data(&raw, socket.local_addr(), 700, &state, b"x").await;
    let stream = tokio::time::timeout(Duration::from_secs(2), socket.accept())
        .await
        .expect("stream not delivered")
        .unwrap();
    drop(stream);
    let seen = received_until(&raw, Some(PacketType::Fin), Duration::from_secs(5)).await;
    assert!(seen.contains(&PacketType::Fin), "{seen:?}");
    assert!(!seen.contains(&PacketType::Reset), "{seen:?}");
}

#[tokio::test]
async fn refused_sources_get_no_reply_and_leave_no_state() {
    let socket = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let seen: Arc<Mutex<Vec<IpAddr>>> = Arc::new(Mutex::new(Vec::new()));
    let recorded = seen.clone();
    socket.set_inbound_filter(move |ip| {
        recorded.lock().push(ip);
        false
    });
    let raw = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let syn = raw_header(PacketType::Syn, 900, 1, 0);
    raw.send_to(&syn.encode(&[]), socket.local_addr())
        .await
        .unwrap();
    eventually("the filter to see the SYN", || !seen.lock().is_empty()).await;
    assert!(received_types(&raw, Duration::from_millis(200))
        .await
        .is_empty());
    assert!(socket.registry.lock().is_empty());
    assert_eq!(*seen.lock(), vec![IpAddr::from([127, 0, 0, 1])]);
}

#[tokio::test]
async fn a_socket_told_to_refuse_inbound_never_answers_a_syn() {
    let socket = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    socket.refuse_inbound();
    let raw = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let syn = raw_header(PacketType::Syn, 910, 1, 0);
    raw.send_to(&syn.encode(&[]), socket.local_addr())
        .await
        .unwrap();
    let probe = raw_header(PacketType::Data, 911, 2, 0);
    raw.send_to(&probe.encode(b"x"), socket.local_addr())
        .await
        .unwrap();
    let seen = received_until(&raw, Some(PacketType::Reset), Duration::from_secs(5)).await;
    assert_eq!(
        seen,
        vec![PacketType::Reset],
        "only the stray data packet is answered"
    );
    let late = received_types(&raw, Duration::from_millis(200)).await;
    assert!(
        !late.contains(&PacketType::State),
        "the SYN must never be acknowledged"
    );
    assert!(socket.registry.lock().is_empty());
    assert!(
        tokio::time::timeout(Duration::from_millis(50), socket.accept())
            .await
            .is_err()
    );
}

#[tokio::test]
async fn initiators_start_from_unpredictable_sequence_numbers() {
    let client = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let silent = UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let target = silent.local_addr().unwrap();
    let mut attempts = Vec::new();
    for _ in 0..8 {
        let client = client.clone();
        attempts.push(tokio::spawn(async move {
            let _ = client
                .connect_timeout(target, Duration::from_millis(300))
                .await;
        }));
    }
    let mut seqs = std::collections::HashSet::new();
    let mut buf = [0u8; 64];
    for _ in 0..8 {
        let (n, _) = tokio::time::timeout(Duration::from_secs(2), silent.recv_from(&mut buf))
            .await
            .expect("a SYN never arrived")
            .unwrap();
        let (syn, _) = UtpHeader::decode(&buf[..n]).unwrap();
        assert_eq!(syn.packet_type, PacketType::Syn);
        seqs.insert(syn.seq_nr);
    }
    for attempt in attempts {
        let _ = attempt.await;
    }
    assert!(
        seqs.len() > 1,
        "every SYN started from the same number: {seqs:?}"
    );
}
