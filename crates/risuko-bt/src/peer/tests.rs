use std::io;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use bytes::{Bytes, BytesMut};
use tokio::io::{AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::mpsc;
use tokio::time::timeout;

use super::accept::{accept, KnownInfoHash};
use super::connection::{Delivery, EventOut, LOCAL_DISCONNECT, PIECE_LANE_SLOTS};
use super::link::{Link, RecvHalf, SendHalf};
use super::negotiate::{alternate_dial_cannot_help, terminal_dial_error};
use super::pump::{read_loop, write_loop};
use super::*;
use crate::core::Id20;
use crate::limiter::Throttle;
use crate::utp::{UtpSocket, UtpStream};
use crate::wire::mse::{self, DhKeys, DH_LEN};
use crate::wire::{Handshake, Message, MessageEncoder, HANDSHAKE_LEN};

type Accepted = io::Result<(PeerHandle, mpsc::Receiver<PeerEvent>)>;

async fn accept_own(
    stream: TcpStream,
    our_peer_id: Id20,
    known: Vec<KnownInfoHash>,
    policy: EncryptionPolicy,
) -> Accepted {
    let addr = stream.peer_addr()?;
    let link = Link::tcp(stream);
    accept(link, addr, our_peer_id, known, policy, Delivery::Own).await
}

async fn accept_utp_own(
    stream: UtpStream,
    our_peer_id: Id20,
    known: Vec<KnownInfoHash>,
    policy: EncryptionPolicy,
) -> Accepted {
    let addr = stream.peer_addr();
    let link = Link::utp(stream);
    accept(link, addr, our_peer_id, known, policy, Delivery::Own).await
}

fn send_half(io: impl AsyncWrite + Unpin + Send + 'static) -> SendHalf {
    SendHalf {
        io: Box::new(io),
        cipher: None,
        needs_flush: false,
    }
}

fn piece(index: u32, byte: u8, len: usize) -> Message {
    Message::Piece {
        index,
        begin: 0,
        data: Bytes::from(vec![byte; len]),
    }
}

async fn run_pair() -> (
    PeerHandle,
    mpsc::Receiver<PeerEvent>,
    PeerHandle,
    mpsc::Receiver<PeerEvent>,
) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let info_hash = Id20([1u8; 20]);
    let peer_a = Id20([2u8; 20]);
    let peer_b = Id20([3u8; 20]);

    let accept_fut = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        accept_own(
            stream,
            peer_b,
            vec![info_hash.into()],
            EncryptionPolicy::Prefer,
        )
        .await
        .unwrap()
    });

    let (handle_a, rx_a) = connect(SpawnPeer {
        addr,
        info_hash,
        our_peer_id: peer_a,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        encryption: EncryptionPolicy::PlaintextOnly,
        advertise_v2: true,
        advertise_dht: true,
        ext_handshake_builder: None,
        proxy: None,
        deferred: false,
    })
    .await
    .unwrap();

    let (handle_b, rx_b) = accept_fut.await.unwrap();
    (handle_a, rx_a, handle_b, rx_b)
}

#[test]
fn alternate_dials_are_only_suppressed_for_identity_failures() {
    for (kind, message) in [
        (std::io::ErrorKind::ConnectionReset, "reset"),
        (std::io::ErrorKind::UnexpectedEof, "eof"),
        (std::io::ErrorKind::BrokenPipe, "broken pipe"),
        (std::io::ErrorKind::NotConnected, "not connected"),
        (std::io::ErrorKind::TimedOut, "timeout"),
        (std::io::ErrorKind::InvalidData, "invalid handshake length"),
    ] {
        let err = std::io::Error::new(kind, message);
        assert!(
            !alternate_dial_cannot_help(&err),
            "{kind:?} / {message} should allow an alternate dial"
        );
    }

    for message in [
        "info hash mismatch",
        "info hash mismatch after mse",
        "self-connection (peer_id matches ours)",
    ] {
        let err = terminal_dial_error(message);
        assert!(alternate_dial_cannot_help(&err), "{message} is terminal");
        assert_eq!(err.to_string(), message);
    }
}

#[tokio::test]
async fn local_disconnect_promptly_closes_actor_and_emits_once() {
    let (local, mut local_rx, remote, mut remote_rx) = run_pair().await;
    assert!(matches!(
        local_rx.recv().await,
        Some(PeerEvent::Handshook { .. })
    ));
    assert!(matches!(
        remote_rx.recv().await,
        Some(PeerEvent::Handshook { .. })
    ));

    let _remote = remote;
    local.tx.send(PeerCommand::Disconnect).await.unwrap();

    let event = tokio::time::timeout(Duration::from_millis(500), local_rx.recv())
        .await
        .expect("local disconnect event timed out")
        .expect("event channel closed before Disconnected");
    assert!(matches!(
        event,
        PeerEvent::Disconnected { ref reason } if reason == "local disconnect"
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(500), local_rx.recv())
            .await
            .expect("event channel did not close after Disconnected")
            .is_none(),
        "peer actor emitted more than one terminal event"
    );
}

#[tokio::test]
async fn aborted_io_task_still_reports_the_disconnect() {
    let (local, mut local_rx, _remote, mut remote_rx) = run_pair().await;
    assert!(matches!(
        local_rx.recv().await,
        Some(PeerEvent::Handshook { .. })
    ));
    assert!(matches!(
        remote_rx.recv().await,
        Some(PeerEvent::Handshook { .. })
    ));

    local.io_abort.abort();

    let event = tokio::time::timeout(Duration::from_millis(500), local_rx.recv())
        .await
        .expect("abort produced no terminal event")
        .expect("event channel closed before Disconnected");
    assert!(matches!(
        event,
        PeerEvent::Disconnected { ref reason } if reason == LOCAL_DISCONNECT
    ));
    assert!(
        tokio::time::timeout(Duration::from_millis(500), local_rx.recv())
            .await
            .expect("event channel did not close after Disconnected")
            .is_none(),
        "peer actor emitted more than one terminal event"
    );
}

#[tokio::test]
async fn recv_gate_delays_reads_after_received_blocks() {
    use crate::limiter::RateLimiter;

    let (a, mut rx_a, b, mut rx_b) = run_pair().await;
    assert!(matches!(
        rx_a.recv().await.unwrap(),
        PeerEvent::Handshook { .. }
    ));
    assert!(matches!(
        rx_b.recv().await.unwrap(),
        PeerEvent::Handshook { .. }
    ));
    let start = std::time::Instant::now();
    b.gate.set(Throttle::new(
        Arc::new(RateLimiter::unlimited()),
        Arc::new(RateLimiter::new(64 * 1024)),
    ));
    for i in 0..8u32 {
        a.tx.send(PeerCommand::Send(Message::Piece {
            index: 0,
            begin: i * 16 * 1024,
            data: Bytes::from(vec![7u8; 16 * 1024]),
        }))
        .await
        .unwrap();
    }
    for _ in 0..8 {
        assert!(matches!(
            rx_b.recv().await.unwrap(),
            PeerEvent::Message(Message::Piece { .. })
        ));
    }
    a.tx.send(PeerCommand::Send(Message::Have { piece_index: 9 }))
        .await
        .unwrap();
    assert!(matches!(
        rx_b.recv().await.unwrap(),
        PeerEvent::Message(Message::Have { .. })
    ));
    let waited = start.elapsed();
    assert!(waited >= Duration::from_millis(800), "waited {waited:?}");
    assert!(waited < Duration::from_secs(5), "waited {waited:?}");
}

#[tokio::test]
async fn handshake_and_message() {
    let (a, mut rx_a, b, mut rx_b) = run_pair().await;

    assert!(matches!(
        rx_a.recv().await.unwrap(),
        PeerEvent::Handshook { .. }
    ));
    assert!(matches!(
        rx_b.recv().await.unwrap(),
        PeerEvent::Handshook { .. }
    ));

    a.tx.send(PeerCommand::Send(Message::Interested))
        .await
        .unwrap();
    let ev = rx_b.recv().await.unwrap();
    match ev {
        PeerEvent::Message(Message::Interested) => {}
        _ => panic!("expected Interested, got {ev:?}"),
    }
    b.tx.send(PeerCommand::Send(Message::Have { piece_index: 42 }))
        .await
        .unwrap();
    let ev = rx_a.recv().await.unwrap();
    match ev {
        PeerEvent::Message(Message::Have { piece_index }) => assert_eq!(piece_index, 42),
        _ => panic!("expected Have"),
    }

    a.piece_tx.send(piece(1, 0x11, 16 * 1024)).await.unwrap();
    a.tx.send(PeerCommand::Send(Message::Have { piece_index: 2 }))
        .await
        .unwrap();
    let mut seen = 0;
    for _ in 0..2 {
        match rx_b.recv().await.unwrap() {
            PeerEvent::Message(Message::Piece { index: 1, data, .. }) => {
                assert_eq!(data, vec![0x11; 16 * 1024]);
                seen += 1;
            }
            PeerEvent::Message(Message::Have { piece_index: 2 }) => seen += 1,
            e => panic!("unexpected: {e:?}"),
        }
    }
    assert_eq!(seen, 2);

    b.piece_tx.send(piece(1, 0x11, 16 * 1024)).await.unwrap();
    b.tx.send(PeerCommand::Send(Message::Have { piece_index: 2 }))
        .await
        .unwrap();
    let mut seen = 0;
    for _ in 0..2 {
        match rx_a.recv().await.unwrap() {
            PeerEvent::Message(Message::Piece { index: 1, data, .. }) => {
                assert_eq!(data, vec![0x11; 16 * 1024]);
                seen += 1;
            }
            PeerEvent::Message(Message::Have { piece_index: 2 }) => seen += 1,
            e => panic!("unexpected: {e:?}"),
        }
    }
    assert_eq!(seen, 2);
}

#[tokio::test]
async fn deferred_reader_waits_for_its_sink_then_feeds_it_directly() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let info_hash = Id20([1u8; 20]);
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        accept_own(
            stream,
            Id20([3u8; 20]),
            vec![info_hash.into()],
            EncryptionPolicy::PlaintextOnly,
        )
        .await
        .unwrap()
    });
    let (mut client, mut hello) = connect(SpawnPeer {
        addr,
        info_hash,
        our_peer_id: Id20([2u8; 20]),
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        encryption: EncryptionPolicy::PlaintextOnly,
        advertise_v2: true,
        advertise_dht: true,
        ext_handshake_builder: None,
        proxy: None,
        deferred: true,
    })
    .await
    .unwrap();
    let (remote, _remote_rx) = server.await.unwrap();
    assert!(matches!(
        hello.recv().await,
        Some(PeerEvent::Handshook { .. })
    ));
    assert!(hello.recv().await.is_none());

    let (tx, mut rx) = mpsc::channel(8);
    remote
        .tx
        .send(PeerCommand::Send(Message::Interested))
        .await
        .unwrap();
    assert!(
        tokio::time::timeout(Duration::from_millis(200), rx.recv())
            .await
            .is_err(),
        "nothing is delivered before the sink is bound"
    );
    let bind = client.bind.take().unwrap();
    assert!(bind.send(PeerEventSink::new(7, tx)).is_ok());
    assert!(matches!(
        rx.recv().await,
        Some((7, PeerEvent::Message(Message::Interested)))
    ));
    remote.tx.send(PeerCommand::Disconnect).await.unwrap();
    loop {
        match rx.recv().await {
            Some((7, PeerEvent::Disconnected { .. })) => break,
            Some(_) => {}
            None => panic!("sink closed without a disconnect"),
        }
    }
}

async fn prefer_encrypted_outcome(server_policy: EncryptionPolicy) -> bool {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let info_hash = Id20([0x31u8; 20]);
    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let (stream, _) = listener.accept().await.unwrap();
            if let Ok(accepted) = accept_own(
                stream,
                Id20([0x32u8; 20]),
                vec![info_hash.into()],
                server_policy,
            )
            .await
            {
                return accepted;
            }
        }
        panic!("no handshake accepted");
    });
    let (_client, mut rx) = connect(SpawnPeer {
        addr,
        info_hash,
        our_peer_id: Id20([0x33u8; 20]),
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        encryption: EncryptionPolicy::PreferEncrypted,
        advertise_v2: false,
        advertise_dht: true,
        ext_handshake_builder: None,
        proxy: None,
        deferred: false,
    })
    .await
    .unwrap();
    let _server = server.await.unwrap();
    match rx.recv().await.unwrap() {
        PeerEvent::Handshook { encrypted, .. } => encrypted,
        e => panic!("unexpected event: {e:?}"),
    }
}

#[tokio::test]
async fn prefer_encrypted_tries_mse_first_then_falls_back_to_plaintext() {
    assert!(prefer_encrypted_outcome(EncryptionPolicy::Prefer).await);
    assert!(!prefer_encrypted_outcome(EncryptionPolicy::PlaintextOnly).await);
}

#[tokio::test]
async fn rejects_wrong_info_hash() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let hash_a = Id20([1u8; 20]);
    let hash_b = Id20([9u8; 20]);
    let peer_a = Id20([2u8; 20]);
    let peer_b = Id20([3u8; 20]);

    let accept_fut = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        accept_own(
            stream,
            peer_b,
            vec![hash_b.into()],
            EncryptionPolicy::Prefer,
        )
        .await
    });

    let res = connect(SpawnPeer {
        addr,
        info_hash: hash_a,
        our_peer_id: peer_a,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        encryption: EncryptionPolicy::PlaintextOnly,
        advertise_v2: true,
        advertise_dht: true,
        ext_handshake_builder: None,
        proxy: None,
        deferred: false,
    })
    .await;
    assert!(res.is_err() || accept_fut.await.unwrap().is_err());
}

#[tokio::test]
async fn private_spawn_does_not_advertise_dht() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let info_hash = Id20([0x41; 20]);
    let local_peer_id = Id20([0x42; 20]);
    let remote_peer_id = Id20([0x43; 20]);

    let server = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut bytes = [0u8; HANDSHAKE_LEN];
        stream.read_exact(&mut bytes).await.unwrap();
        let request = Handshake::parse(&bytes).unwrap();
        let (byte, mask) = crate::wire::handshake::reserved::DHT;
        assert_eq!(request.reserved[byte] & mask, 0);
        let response = Handshake::new_with_v2(info_hash, remote_peer_id, false);
        stream.write_all(&response.to_bytes()).await.unwrap();
    });

    let (handle, mut events) = connect(SpawnPeer {
        addr,
        info_hash,
        our_peer_id: local_peer_id,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        encryption: EncryptionPolicy::PlaintextOnly,
        advertise_v2: false,
        advertise_dht: false,
        ext_handshake_builder: None,
        proxy: None,
        deferred: false,
    })
    .await
    .unwrap();
    assert!(matches!(
        events.recv().await,
        Some(PeerEvent::Handshook { .. })
    ));
    handle.tx.send(PeerCommand::Disconnect).await.unwrap();
    server.await.unwrap();
}

#[tokio::test]
async fn mse_end_to_end_handshake_and_messages() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let info_hash = Id20([7u8; 20]);
    let peer_a = Id20([8u8; 20]);
    let peer_b = Id20([9u8; 20]);

    let accept_fut = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        accept_own(
            stream,
            peer_b,
            vec![info_hash.into()],
            EncryptionPolicy::RequireEncryption,
        )
        .await
        .unwrap()
    });

    let (a, mut rx_a) = connect(SpawnPeer {
        addr,
        info_hash,
        our_peer_id: peer_a,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(10),
        encryption: EncryptionPolicy::RequireEncryption,
        advertise_v2: true,
        advertise_dht: true,
        ext_handshake_builder: None,
        proxy: None,
        deferred: false,
    })
    .await
    .unwrap();
    let (b, mut rx_b) = accept_fut.await.unwrap();

    match rx_a.recv().await.unwrap() {
        PeerEvent::Handshook { encrypted, .. } => assert!(encrypted),
        e => panic!("unexpected event: {e:?}"),
    }
    match rx_b.recv().await.unwrap() {
        PeerEvent::Handshook { encrypted, .. } => assert!(encrypted),
        e => panic!("unexpected event: {e:?}"),
    }

    a.tx.send(PeerCommand::Send(Message::Interested))
        .await
        .unwrap();
    match rx_b.recv().await.unwrap() {
        PeerEvent::Message(Message::Interested) => {}
        e => panic!("unexpected: {e:?}"),
    }
    b.tx.send(PeerCommand::Send(Message::Have { piece_index: 7 }))
        .await
        .unwrap();
    match rx_a.recv().await.unwrap() {
        PeerEvent::Message(Message::Have { piece_index }) => assert_eq!(piece_index, 7),
        e => panic!("unexpected: {e:?}"),
    }

    a.piece_tx.send(piece(1, 0x11, 16 * 1024)).await.unwrap();
    a.tx.send(PeerCommand::Send(Message::Have { piece_index: 2 }))
        .await
        .unwrap();
    let mut seen = 0;
    for _ in 0..2 {
        match rx_b.recv().await.unwrap() {
            PeerEvent::Message(Message::Piece { index: 1, data, .. }) => {
                assert_eq!(data, vec![0x11; 16 * 1024]);
                seen += 1;
            }
            PeerEvent::Message(Message::Have { piece_index: 2 }) => seen += 1,
            e => panic!("unexpected: {e:?}"),
        }
    }
    assert_eq!(seen, 2);

    b.piece_tx.send(piece(1, 0x11, 16 * 1024)).await.unwrap();
    b.tx.send(PeerCommand::Send(Message::Have { piece_index: 2 }))
        .await
        .unwrap();
    let mut seen = 0;
    for _ in 0..2 {
        match rx_a.recv().await.unwrap() {
            PeerEvent::Message(Message::Piece { index: 1, data, .. }) => {
                assert_eq!(data, vec![0x11; 16 * 1024]);
                seen += 1;
            }
            PeerEvent::Message(Message::Have { piece_index: 2 }) => seen += 1,
            e => panic!("unexpected: {e:?}"),
        }
    }
    assert_eq!(seen, 2);
}

#[tokio::test]
async fn prefer_utp_runs_mse_over_utp_when_encryption_required() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server_utp = UtpSocket::bind(addr).await.unwrap();
    let client_utp = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let info_hash = Id20([7u8; 20]);
    let peer_a = Id20([8u8; 20]);
    let peer_b = Id20([9u8; 20]);
    let tcp_seen = Arc::new(AtomicBool::new(false));

    let tcp_seen_task = tcp_seen.clone();
    let tcp_watch = tokio::spawn(async move {
        if let Ok(Ok(_)) = tokio::time::timeout(Duration::from_secs(1), listener.accept()).await {
            tcp_seen_task.store(true, Ordering::SeqCst);
        }
    });
    let accept_utp_sock = server_utp.clone();
    let accept_fut = tokio::spawn(async move {
        let stream = accept_utp_sock.accept().await.unwrap();
        accept_utp_own(
            stream,
            peer_b,
            vec![info_hash.into()],
            EncryptionPolicy::RequireEncryption,
        )
        .await
        .unwrap()
    });

    let (_client, mut rx_client) = connect_prefer_utp(
        SpawnPeer {
            addr,
            info_hash,
            our_peer_id: peer_a,
            connect_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(10),
            encryption: EncryptionPolicy::RequireEncryption,
            advertise_v2: true,
            advertise_dht: true,
            ext_handshake_builder: None,
            proxy: None,
            deferred: false,
        },
        Some(client_utp),
    )
    .await
    .unwrap();
    let (_server, mut rx_server) = accept_fut.await.unwrap();

    for rx in [&mut rx_client, &mut rx_server] {
        match rx.recv().await.unwrap() {
            PeerEvent::Handshook { encrypted, utp, .. } => assert!(encrypted && utp),
            e => panic!("unexpected event: {e:?}"),
        }
    }
    tcp_watch.await.unwrap();
    assert!(!tcp_seen.load(Ordering::SeqCst), "TCP should not be needed");
}

#[tokio::test]
async fn utp_mse_handshake_both_directions() {
    let info_hash = Id20([0x5au8; 20]);
    let client_id = Id20([1u8; 20]);
    let server_id = Id20([2u8; 20]);
    let server_sock = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let client_sock = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let server_addr = server_sock.local_addr();

    let server = tokio::spawn(async move {
        let stream = server_sock.accept().await.unwrap();
        let (handle, mut rx) = accept_utp_own(
            stream,
            server_id,
            vec![info_hash.into()],
            EncryptionPolicy::RequireEncryption,
        )
        .await
        .unwrap();
        match rx.recv().await.unwrap() {
            PeerEvent::Handshook { encrypted, utp, .. } => assert!(encrypted && utp),
            e => panic!("expected Handshook, got {e:?}"),
        }
        handle
            .tx
            .send(PeerCommand::Send(Message::Have { piece_index: 9 }))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    });

    let result = tokio::time::timeout(Duration::from_secs(10), async move {
        let (_handle, mut rx) = connect_prefer_utp(
            SpawnPeer {
                addr: server_addr,
                info_hash,
                our_peer_id: client_id,
                connect_timeout: Duration::from_secs(5),
                read_timeout: Duration::from_secs(5),
                encryption: EncryptionPolicy::RequireEncryption,
                advertise_v2: false,
                advertise_dht: true,
                ext_handshake_builder: None,
                proxy: None,
                deferred: false,
            },
            Some(client_sock.clone()),
        )
        .await
        .unwrap();
        match rx.recv().await.unwrap() {
            PeerEvent::Handshook {
                peer_id,
                encrypted,
                utp,
                ..
            } => {
                assert_eq!(peer_id, server_id);
                assert!(encrypted && utp);
            }
            e => panic!("expected Handshook, got {e:?}"),
        }
        match rx.recv().await.unwrap() {
            PeerEvent::Message(Message::Have { piece_index }) => assert_eq!(piece_index, 9),
            e => panic!("expected Have over encrypted µTP, got {e:?}"),
        }
    })
    .await;
    result.expect("encrypted µTP exchange timed out");
    server.await.unwrap();
}

#[tokio::test]
async fn utp_accept_rejects_plaintext_when_encryption_required() {
    let info_hash = Id20([0x5bu8; 20]);
    let server_sock = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let client_sock = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let server_addr = server_sock.local_addr();
    let client = tokio::spawn(async move {
        let mut s = client_sock.connect(server_addr).await.unwrap();
        let hs = Handshake::new_with_v2(info_hash, Id20([3u8; 20]), false);
        s.write_all(&hs.to_bytes()).await.unwrap();
        s.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    });
    let stream = server_sock.accept().await.unwrap();
    let result = accept_utp_own(
        stream,
        Id20([4u8; 20]),
        vec![info_hash.into()],
        EncryptionPolicy::RequireEncryption,
    )
    .await;
    assert!(matches!(result, Err(e) if e.kind() == std::io::ErrorKind::InvalidData));
    client.await.unwrap();
}

#[tokio::test]
async fn utp_plaintext_handshake_and_message_over_loopback() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let info_hash = Id20([7u8; 20]);
    let client_id = Id20([1u8; 20]);
    let server_id = Id20([2u8; 20]);

    let server_sock = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let client_sock = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let server_addr = server_sock.local_addr();

    let server = tokio::spawn(async move {
        let mut s = server_sock.accept().await.unwrap();
        let mut buf = [0u8; HANDSHAKE_LEN];
        s.read_exact(&mut buf).await.unwrap();
        let remote = Handshake::parse(&buf).unwrap();
        assert_eq!(remote.info_hash, info_hash);
        assert_eq!(remote.peer_id, client_id);
        let reply = Handshake::new_with_v2(remote.info_hash, server_id, false);
        s.write_all(&reply.to_bytes()).await.unwrap();
        s.write_all(&MessageEncoder::encode(&Message::Have { piece_index: 7 }))
            .await
            .unwrap();
        s.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    });

    let result = tokio::time::timeout(Duration::from_secs(10), async move {
        let spawn = SpawnPeer {
            addr: server_addr,
            info_hash,
            our_peer_id: client_id,
            connect_timeout: Duration::from_secs(5),
            read_timeout: Duration::from_secs(5),
            encryption: EncryptionPolicy::PlaintextOnly,
            advertise_v2: false,
            advertise_dht: true,
            ext_handshake_builder: None,
            proxy: None,
            deferred: false,
        };
        let (_handle, mut rx) = connect_prefer_utp(spawn, Some(client_sock.clone()))
            .await
            .unwrap();

        match rx.recv().await.unwrap() {
            PeerEvent::Handshook {
                peer_id,
                info_hash: ih,
                encrypted,
                ..
            } => {
                assert_eq!(peer_id, server_id);
                assert_eq!(ih, info_hash);
                assert!(!encrypted);
            }
            e => panic!("expected Handshook, got {e:?}"),
        }
        match rx.recv().await.unwrap() {
            PeerEvent::Message(Message::Have { piece_index }) => assert_eq!(piece_index, 7),
            e => panic!("expected Have over µTP, got {e:?}"),
        }
    })
    .await;
    result.expect("µTP handshake/message exchange timed out");
    server.await.unwrap();
}

#[tokio::test]
async fn utp_fallback_engages_when_tcp_refused() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let info_hash = Id20([7u8; 20]);
    let client_id = Id20([1u8; 20]);
    let server_id = Id20([2u8; 20]);

    let server_sock = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let client_utp = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let server_addr = server_sock.local_addr();

    let server = tokio::spawn(async move {
        let mut s = server_sock.accept().await.unwrap();
        let mut buf = [0u8; HANDSHAKE_LEN];
        s.read_exact(&mut buf).await.unwrap();
        let remote = Handshake::parse(&buf).unwrap();
        let reply = Handshake::new_with_v2(remote.info_hash, server_id, false);
        s.write_all(&reply.to_bytes()).await.unwrap();
        s.flush().await.unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    });

    let spawn = SpawnPeer {
        addr: server_addr,
        info_hash,
        our_peer_id: client_id,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        encryption: EncryptionPolicy::PlaintextOnly,
        advertise_v2: false,
        advertise_dht: true,
        ext_handshake_builder: None,
        proxy: None,
        deferred: false,
    };
    let (_handle, mut rx) = tokio::time::timeout(
        Duration::from_secs(10),
        connect_with_utp_fallback(spawn, Some(client_utp)),
    )
    .await
    .expect("utp fallback timed out")
    .expect("utp fallback connect failed");
    match rx.recv().await.unwrap() {
        PeerEvent::Handshook { peer_id, .. } => assert_eq!(peer_id, server_id),
        e => panic!("expected Handshook via µTP fallback, got {e:?}"),
    }
    server.await.unwrap();
}

#[tokio::test]
async fn utp_inbound_accept_completes_handshake() {
    let info_hash = Id20([9u8; 20]);
    let client_id = Id20([1u8; 20]);
    let server_id = Id20([2u8; 20]);

    let server_sock = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let client_sock = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
        .await
        .unwrap();
    let server_addr = server_sock.local_addr();

    let server = tokio::spawn(async move {
        let s = server_sock.accept().await.unwrap();
        let known = vec![KnownInfoHash {
            info_hash,
            advertise_v2: false,
            advertise_dht: true,
            ext_handshake_builder: None,
        }];
        let (handle, mut rx) = accept_utp_own(s, server_id, known, EncryptionPolicy::PlaintextOnly)
            .await
            .unwrap();
        match rx.recv().await.unwrap() {
            PeerEvent::Handshook {
                peer_id,
                info_hash: ih,
                ..
            } => {
                assert_eq!(peer_id, client_id);
                assert_eq!(ih, info_hash);
            }
            e => panic!("server expected Handshook, got {e:?}"),
        }
        handle
            .tx
            .send(PeerCommand::Send(Message::Have { piece_index: 9 }))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(300)).await;
    });

    let result = tokio::time::timeout(Duration::from_secs(10), async move {
        let (_handle, mut rx) = connect_prefer_utp(
            SpawnPeer {
                addr: server_addr,
                info_hash,
                our_peer_id: client_id,
                connect_timeout: Duration::from_secs(5),
                read_timeout: Duration::from_secs(5),
                encryption: EncryptionPolicy::PlaintextOnly,
                advertise_v2: false,
                advertise_dht: true,
                ext_handshake_builder: None,
                proxy: None,
                deferred: false,
            },
            Some(client_sock.clone()),
        )
        .await
        .unwrap();
        match rx.recv().await.unwrap() {
            PeerEvent::Handshook { peer_id, .. } => assert_eq!(peer_id, server_id),
            e => panic!("client expected Handshook, got {e:?}"),
        }
        match rx.recv().await.unwrap() {
            PeerEvent::Message(Message::Have { piece_index }) => assert_eq!(piece_index, 9),
            e => panic!("client expected Have over µTP, got {e:?}"),
        }
    })
    .await;
    result.expect("inbound µTP accept handshake timed out");
    server.await.unwrap();
}

struct RawInitiator {
    stream: TcpStream,
    crypto_select: u32,
    leftover: Vec<u8>,
}

async fn read_until(stream: &mut TcpStream, buf: &mut Vec<u8>, len: usize) {
    while buf.len() < len {
        let n = timeout(Duration::from_secs(5), stream.read_buf(buf))
            .await
            .expect("responder went quiet")
            .unwrap();
        assert_ne!(n, 0, "responder closed early");
    }
}

async fn raw_mse_initiate(
    mut stream: TcpStream,
    info_hash: Id20,
    crypto_provide: u32,
    ia: &[u8],
) -> RawInitiator {
    let keys = DhKeys::generate();
    stream.write_all(&keys.public_be).await.unwrap();
    let mut yb = [0u8; DH_LEN];
    stream.read_exact(&mut yb).await.unwrap();
    let s = keys.shared_secret(&yb).unwrap();
    let key_a = mse::rc4_key(b"keyA", &s, &info_hash.0);
    let key_b = mse::rc4_key(b"keyB", &s, &info_hash.0);
    let mut enc_out = mse::init_rc4(&key_a);
    let mut payload = mse::build_initiator_payload(crypto_provide, &[], ia);
    enc_out.apply_keystream(&mut payload);
    let mut to_send = mse::req1(&s).to_vec();
    to_send.extend_from_slice(&mse::xor20(&mse::req2(&info_hash.0), &mse::req3(&s)));
    to_send.extend_from_slice(&payload);
    stream.write_all(&to_send).await.unwrap();

    let mut vc = [0u8; 8];
    mse::init_rc4(&key_b).apply_keystream(&mut vc);
    let mut seen = Vec::new();
    let vc_at = loop {
        let mut chunk = [0u8; 256];
        let n = timeout(Duration::from_secs(5), stream.read(&mut chunk))
            .await
            .expect("responder never answered")
            .expect("responder dropped the connection instead of replying");
        assert_ne!(n, 0, "responder closed before replying");
        let from = mse::scan_start_after_append(seen.len(), vc.len());
        seen.extend_from_slice(&chunk[..n]);
        if let Some(at) = mse::find_subsequence_from(&seen, &vc, from) {
            break at;
        }
    };
    let mut dec_in = mse::init_rc4(&key_b);
    let mut tail = seen[vc_at..].to_vec();
    read_until(&mut stream, &mut tail, 14).await;
    dec_in.apply_keystream(&mut tail[..14]);
    let crypto_select = u32::from_be_bytes([tail[8], tail[9], tail[10], tail[11]]);
    let pad_d = usize::from(u16::from_be_bytes([tail[12], tail[13]]));
    read_until(&mut stream, &mut tail, 14 + pad_d).await;
    dec_in.apply_keystream(&mut tail[14..14 + pad_d]);
    RawInitiator {
        stream,
        crypto_select,
        leftover: tail[14 + pad_d..].to_vec(),
    }
}

async fn accept_one(
    listener: TcpListener,
    info_hash: Id20,
) -> std::io::Result<(PeerHandle, mpsc::Receiver<PeerEvent>)> {
    let (stream, _) = listener.accept().await.unwrap();
    accept_own(
        stream,
        Id20([0x62u8; 20]),
        vec![info_hash.into()],
        EncryptionPolicy::Prefer,
    )
    .await
}

#[tokio::test]
async fn mse_responder_accepts_an_initial_payload_beyond_one_kilobyte() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let info_hash = Id20([0x61u8; 20]);
    let server = tokio::spawn(accept_one(listener, info_hash));

    let mut ia = Handshake::new_with_features(info_hash, Id20([0x63u8; 20]), false, false)
        .to_bytes()
        .to_vec();
    for _ in 0..400 {
        ia.extend_from_slice(&MessageEncoder::encode(&Message::Choke));
    }
    assert!(ia.len() > 1024);
    let stream = TcpStream::connect(addr).await.unwrap();
    let exchange = async {
        let initiator = raw_mse_initiate(stream, info_hash, mse::crypto::RC4, &ia).await;
        assert_eq!(initiator.crypto_select, mse::crypto::RC4);
        let (_handle, mut rx) = server.await.unwrap().expect("responder rejected a long IA");
        assert!(matches!(
            rx.recv().await,
            Some(PeerEvent::Handshook {
                encrypted: true,
                ..
            })
        ));
        for _ in 0..400 {
            assert!(matches!(
                rx.recv().await,
                Some(PeerEvent::Message(Message::Choke))
            ));
        }
        drop(initiator);
    };
    timeout(Duration::from_secs(15), exchange)
        .await
        .expect("long IA exchange timed out");
}

#[tokio::test]
async fn mse_responder_reads_the_plaintext_handshake_after_an_empty_ia() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let info_hash = Id20([0x64u8; 20]);
    let server = tokio::spawn(accept_one(listener, info_hash));

    let stream = TcpStream::connect(addr).await.unwrap();
    let exchange = async {
        let mut initiator = raw_mse_initiate(stream, info_hash, mse::crypto::PLAINTEXT, &[]).await;
        assert_eq!(initiator.crypto_select, mse::crypto::PLAINTEXT);
        let ours = Handshake::new_with_features(info_hash, Id20([0x65u8; 20]), false, false);
        initiator.stream.write_all(&ours.to_bytes()).await.unwrap();
        let mut theirs = initiator.leftover.clone();
        read_until(&mut initiator.stream, &mut theirs, HANDSHAKE_LEN).await;
        let theirs = Handshake::parse(&theirs[..HANDSHAKE_LEN].try_into().unwrap()).unwrap();
        assert_eq!(theirs.info_hash, info_hash);

        let (_handle, mut rx) = server
            .await
            .unwrap()
            .expect("responder rejected a plaintext handshake sent after the reply");
        assert!(matches!(
            rx.recv().await,
            Some(PeerEvent::Handshook {
                encrypted: false,
                ..
            })
        ));
    };
    timeout(Duration::from_secs(15), exchange)
        .await
        .expect("plaintext exchange timed out");
}

#[tokio::test]
async fn writer_sends_control_frames_ahead_of_queued_pieces() {
    let (client, mut server) = tokio::io::duplex(1 << 20);
    let (cmd_tx, cmd_rx) = mpsc::channel(8);
    let (piece_tx, piece_rx) = mpsc::channel(PIECE_LANE_SLOTS);
    for i in 0..3u32 {
        piece_tx.send(piece(i, 7, 16)).await.unwrap();
    }
    cmd_tx
        .send(PeerCommand::Send(Message::Interested))
        .await
        .unwrap();
    cmd_tx.send(PeerCommand::Disconnect).await.unwrap();
    let reason = write_loop(send_half(client), cmd_rx, piece_rx).await;
    assert_eq!(reason, "local disconnect");
    let mut out = Vec::new();
    server.read_to_end(&mut out).await.unwrap();
    assert_eq!(&out[..5], &[0, 0, 0, 1, 2]);
    drop(piece_tx);
}

#[tokio::test(start_paused = true)]
async fn writer_evicts_a_peer_that_never_reads() {
    let (client, _server) = tokio::io::duplex(16);
    let (_cmd_tx, cmd_rx) = mpsc::channel(8);
    let (piece_tx, piece_rx) = mpsc::channel(PIECE_LANE_SLOTS);
    piece_tx.send(piece(0, 7, 1024)).await.unwrap();
    let reason = write_loop(send_half(client), cmd_rx, piece_rx).await;
    assert_eq!(reason, "write timeout");
}

struct WriteSizes(Arc<std::sync::Mutex<Vec<usize>>>);

impl AsyncWrite for WriteSizes {
    fn poll_write(
        self: Pin<&mut Self>,
        _cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        self.0.lock().unwrap().push(buf.len());
        Poll::Ready(Ok(buf.len()))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }
}

#[tokio::test]
async fn a_full_piece_lane_is_written_in_bounded_batches() {
    let sizes = Arc::new(std::sync::Mutex::new(Vec::new()));
    let (cmd_tx, cmd_rx) = mpsc::channel(8);
    let (piece_tx, piece_rx) = mpsc::channel(PIECE_LANE_SLOTS);
    for index in 0..PIECE_LANE_SLOTS as u32 {
        piece_tx.try_send(piece(index, 7, 16 * 1024)).unwrap();
    }
    let writer = send_half(WriteSizes(sizes.clone()));
    let task = tokio::spawn(write_loop(writer, cmd_rx, piece_rx));
    while piece_tx.capacity() < PIECE_LANE_SLOTS {
        tokio::task::yield_now().await;
    }
    cmd_tx.send(PeerCommand::Disconnect).await.unwrap();
    task.await.unwrap();

    let frame = 16 * 1024 + 13;
    let sizes = sizes.lock().unwrap();
    assert_eq!(sizes.iter().sum::<usize>(), PIECE_LANE_SLOTS * frame);
    assert!(sizes.iter().all(|&size| size <= 128 * 1024), "{sizes:?}");
}

#[tokio::test(start_paused = true)]
async fn under_a_limit_every_block_waits_until_the_ones_before_are_paid() {
    use crate::limiter::RateLimiter;

    let block = 16 * 1024;
    let mut sent = BytesMut::new();
    for begin in 0..16u32 {
        let data = Bytes::from(vec![7u8; block]);
        let piece = Message::Piece {
            index: 0,
            begin: begin * 16 * 1024,
            data,
        };
        MessageEncoder::encode_into(&mut sent, &piece);
    }
    let (mut far, near) = tokio::io::duplex(sent.len());
    far.write_all(&sent).await.unwrap();
    let gate = RecvGate::default();
    gate.set(Throttle::new(
        Arc::new(RateLimiter::unlimited()),
        Arc::new(RateLimiter::new(4 * block as u64)),
    ));
    let (tx, mut rx) = mpsc::channel(16);
    let start = tokio::time::Instant::now();
    let recv = RecvHalf {
        io: Box::new(near),
        buf: BytesMut::new(),
        cipher: None,
    };
    tokio::spawn(async move { read_loop(recv, &EventOut::Own(tx), &gate).await });
    let credit = Duration::from_secs(1);
    for before in 0..16 {
        rx.recv().await.unwrap();
        let waited = start.elapsed();
        let cost = Duration::from_millis(250) * before;
        assert!(waited + credit >= cost, "block {before} after {waited:?}");
    }
}
