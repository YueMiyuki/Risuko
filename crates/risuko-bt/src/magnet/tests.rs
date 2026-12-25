#[test]
fn assembly_shares_pieces_and_regrants_claimed_tail() {
    let size = META_PIECE_SIZE * 2 + 10;
    let a = Assembly::new(size, ByteBudget::new(usize::MAX));
    let none = HashSet::new();
    assert_eq!(a.claim(2, &none), vec![0, 1]);
    assert_eq!(a.claim(2, &none), vec![2, 0]);
    a.store(0, &vec![1u8; META_PIECE_SIZE]);
    a.store(1, &vec![2u8; META_PIECE_SIZE]);
    assert!(!a.is_complete());
    assert_eq!(a.piece_len(2), 10);
    a.store(2, &[3u8; 10]);
    assert!(a.is_complete());
    assert_eq!(a.assemble().unwrap().len(), size);
    a.reset();
    assert!(!a.is_complete());
    let skip: HashSet<usize> = [0, 1].into();
    assert!(a.missing_all_in(&[0, 1, 2].into()));
    assert!(!a.missing_all_in(&skip));
}

fn filler_info() -> Vec<u8> {
    let filler = vec![b'x'; META_PIECE_SIZE + 100];
    let mut info = format!("d1:a{}:", filler.len()).into_bytes();
    info.extend_from_slice(&filler);
    info.push(b'e');
    info
}

fn hashes_of(info: &[u8]) -> TorrentInfoHashes {
    TorrentInfoHashes {
        v1: Some(Id20::from_slice(Sha1::digest(info).as_slice()).unwrap()),
        v2: None,
    }
}

#[derive(Default)]
struct MockPeer {
    garbage_piece: Option<usize>,
    fast: bool,
    ask_for_piece: Option<i64>,
    yourip: Option<std::net::IpAddr>,
}

type CommandLog = Arc<Mutex<Vec<String>>>;

fn metadata_peer(
    info: Vec<u8>,
    garbage_piece: Option<usize>,
) -> (crate::peer::PeerHandle, mpsc::Receiver<PeerEvent>) {
    let (handle, rx, _) = metadata_peer_with(
        info,
        MockPeer {
            garbage_piece,
            ..Default::default()
        },
    );
    (handle, rx)
}

fn metadata_peer_with(
    info: Vec<u8>,
    mock: MockPeer,
) -> (
    crate::peer::PeerHandle,
    mpsc::Receiver<PeerEvent>,
    CommandLog,
) {
    use crate::wire::extended::ut_metadata_data;
    let (tx, mut cmd_rx) = mpsc::channel::<PeerCommand>(64);
    let (event_tx, rx) = mpsc::channel(64);
    let log: CommandLog = Arc::default();
    let task_log = log.clone();
    let handle = crate::peer::PeerHandle {
        addr: "127.0.0.1:6881".parse().unwrap(),
        tx,
        piece_tx: mpsc::channel(1).0,
        io_abort: tokio::spawn(async {}).abort_handle(),
        gate: Default::default(),
        bind: None,
    };
    tokio::spawn(async move {
        let mut reserved = [0u8; 8];
        reserved[handshake_reserved::EXT_PROTOCOL.0] |= handshake_reserved::EXT_PROTOCOL.1;
        if mock.fast {
            reserved[handshake_reserved::FAST.0] |= handshake_reserved::FAST.1;
        }
        let _ = event_tx
            .send(PeerEvent::Handshook {
                peer_id: Id20([7u8; 20]),
                reserved,
                info_hash: Id20([8u8; 20]),
                encrypted: false,
                utp: false,
            })
            .await;
        let mut hs = ExtHandshake::new_outgoing(2, 3, Some(info.len() as u64));
        hs.yourip = mock.yourip;
        let _ = event_tx
            .send(PeerEvent::Message(Message::Extended {
                ext_id: EXT_HANDSHAKE_ID,
                payload: hs.encode(),
            }))
            .await;
        if let Some(piece) = mock.ask_for_piece {
            let _ = event_tx
                .send(PeerEvent::Message(Message::Extended {
                    ext_id: OUR_UT_METADATA_ID,
                    payload: ut_metadata_request(piece),
                }))
                .await;
        }
        while let Some(cmd) = cmd_rx.recv().await {
            let PeerCommand::Send(msg) = cmd else {
                continue;
            };
            let Message::Extended { ext_id: 2, payload } = msg else {
                if matches!(msg, Message::HaveNone) {
                    task_log.lock().push("have_none".into());
                }
                continue;
            };
            let Some(msg) = parse_ut_metadata(payload) else {
                continue;
            };
            if msg.msg_type == ut_metadata_type::REJECT {
                task_log.lock().push(format!("reject:{}", msg.piece));
                continue;
            }
            task_log.lock().push(format!("request:{}", msg.piece));
            let idx = msg.piece as usize;
            let start = idx * META_PIECE_SIZE;
            let mut block = info[start..(start + META_PIECE_SIZE).min(info.len())].to_vec();
            if mock.garbage_piece == Some(idx) {
                block.fill(0xAA);
            }
            let reply = Message::Extended {
                ext_id: OUR_UT_METADATA_ID,
                payload: ut_metadata_data(idx as i64, info.len() as i64, &block),
            };
            if event_tx.send(PeerEvent::Message(reply)).await.is_err() {
                return;
            }
        }
    });
    (handle, rx, log)
}

#[test]
fn poisoned_assembly_is_a_mismatch_until_refilled() {
    let info = filler_info();
    let want = hashes_of(&info);
    let a = Assembly::new(info.len(), ByteBudget::new(usize::MAX));
    assert!(matches!(assemble_checked(&a, want), Assembled::Incomplete));
    a.store(0, &vec![0xAA; META_PIECE_SIZE]);
    a.store(1, &info[META_PIECE_SIZE..]);
    assert!(matches!(assemble_checked(&a, want), Assembled::Mismatch));
    a.reset();
    a.store(0, &info[..META_PIECE_SIZE]);
    a.store(1, &info[META_PIECE_SIZE..]);
    assert!(matches!(assemble_checked(&a, want), Assembled::Verified(b) if b == info));
}

#[tokio::test]
async fn honest_peer_recovers_from_a_poisoned_shared_block() {
    let info = filler_info();
    let want = hashes_of(&info);
    let share = MetadataShare::default();
    share
        .attach(info.len())
        .store(0, &vec![0xAA; META_PIECE_SIZE]);

    let (handle, rx) = metadata_peer(info.clone(), None);
    let got = try_fetch_from_peer_inner(&handle, rx, want, &share, &|_| {}).await;
    assert_eq!(
        got.map(|(bytes, _, complete)| (bytes, complete)),
        Some((info, true))
    );
}

#[tokio::test]
async fn the_peers_yourip_reaches_the_observer_before_metadata_is_requested() {
    let info = filler_info();
    let want = hashes_of(&info);
    let share = MetadataShare::default();
    let seen = std::net::IpAddr::from([93, 184, 216, 34]);
    let external = ExternalIp::new();
    let (handle, rx, _) = metadata_peer_with(
        info.clone(),
        MockPeer {
            yourip: Some(seen),
            ..Default::default()
        },
    );
    let got = tokio::time::timeout(
        Duration::from_secs(10),
        try_fetch_from_peer_inner(&handle, rx, want, &share, &|hs| {
            crate::torrent::vote_yourip(
                &external,
                std::net::IpAddr::from([23, 1, 0, 9]),
                hs,
                Route::Direct,
            )
        }),
    )
    .await
    .expect("fetch did not finish");
    assert!(got.is_some());
    assert_eq!(external.external_v4(), None);
    for octet in 2..=3u8 {
        external.vote(
            seen,
            crate::external_ip::Source::Peer,
            std::net::IpAddr::from([23, octet, 0, 9]),
            Route::Direct,
        );
    }
    assert_eq!(
        external.external_v4(),
        Some("93.184.216.34".parse().unwrap())
    );
}

#[tokio::test]
async fn peer_serving_a_bad_block_is_dropped() {
    let info = filler_info();
    let want = hashes_of(&info);
    let share = MetadataShare::default();

    let (handle, rx) = metadata_peer(info, Some(0));
    let got = tokio::time::timeout(
        Duration::from_secs(10),
        try_fetch_from_peer_inner(&handle, rx, want, &share, &|_| {}),
    )
    .await;
    assert!(matches!(got, Ok(None)));
}

async fn fetch_with(mock: MockPeer) -> (Option<Vec<u8>>, CommandLog) {
    let info = filler_info();
    let want = hashes_of(&info);
    let share = MetadataShare::default();
    let (handle, rx, log) = metadata_peer_with(info, mock);
    let got = tokio::time::timeout(
        Duration::from_secs(10),
        try_fetch_from_peer_inner(&handle, rx, want, &share, &|_| {}),
    )
    .await
    .expect("fetch did not finish");
    (got.map(|(bytes, _, _)| bytes), log)
}

#[tokio::test]
async fn fast_peers_hear_have_none_before_any_metadata_request() {
    let (got, log) = fetch_with(MockPeer {
        fast: true,
        ..Default::default()
    })
    .await;
    assert!(got.is_some());
    let log = log.lock().clone();
    assert_eq!(
        log.first().map(String::as_str),
        Some("have_none"),
        "{log:?}"
    );
    assert_eq!(log.iter().filter(|e| *e == "have_none").count(), 1);
}

#[tokio::test]
async fn peers_without_the_fast_bit_are_not_sent_have_none() {
    let (got, log) = fetch_with(MockPeer::default()).await;
    assert!(got.is_some());
    assert!(!log.lock().iter().any(|e| e == "have_none"));
}

#[tokio::test]
async fn metadata_requests_from_the_remote_are_rejected_while_resolving() {
    let (got, log) = fetch_with(MockPeer {
        ask_for_piece: Some(1),
        ..Default::default()
    })
    .await;
    assert!(got.is_some());
    tokio::time::timeout(Duration::from_secs(5), async {
        while !log.lock().iter().any(|e| e == "reject:1") {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("no reject for the remote's request");
}

#[test]
fn metadata_budget_is_shared_across_assemblies_and_released_on_drop() {
    let share = MetadataShare::with_budget(META_PIECE_SIZE * 3);
    let shared = share.attach(META_PIECE_SIZE * 4);
    let liar = share.attach(META_PIECE_SIZE * 5);
    let block = vec![1u8; META_PIECE_SIZE];
    assert!(shared.store(0, &block));
    assert!(shared.store(1, &block));
    assert!(shared.store(1, &block), "a held piece costs nothing twice");
    assert!(liar.store(0, &block));
    assert!(!liar.store(1, &block));
    assert!(!shared.store(2, &block));
    drop(liar);
    assert!(shared.store(2, &block));
    shared.reset();
    let again = share.private_assembly(META_PIECE_SIZE * 3);
    assert!(again.store(0, &block) && again.store(1, &block) && again.store(2, &block));
}

#[test]
fn a_late_peer_evicts_the_heaviest_hoard_instead_of_failing() {
    let share = MetadataShare::with_budget(META_PIECE_SIZE * 3);
    let block = vec![1u8; META_PIECE_SIZE];
    let big = share.attach(META_PIECE_SIZE * 5);
    let small = share.private_assembly(META_PIECE_SIZE * 4);
    assert!(share.store(&big, 0, &block) && share.store(&big, 1, &block));
    assert!(share.store(&small, 0, &block));
    let late = share.private_assembly(META_PIECE_SIZE * 2);
    assert!(share.store(&late, 0, &block));
    assert_eq!(big.evictable_bytes(), 0);
    assert_eq!(small.evictable_bytes(), META_PIECE_SIZE);
    assert_eq!(late.evictable_bytes(), META_PIECE_SIZE);
}

#[test]
fn a_peer_with_nobody_to_evict_is_refused() {
    let share = MetadataShare::with_budget(META_PIECE_SIZE * 2);
    let block = vec![1u8; META_PIECE_SIZE];
    let alone = share.attach(META_PIECE_SIZE * 4);
    assert!(share.store(&alone, 0, &block) && share.store(&alone, 1, &block));
    assert!(!share.store(&alone, 2, &block));
    assert_eq!(alone.evictable_bytes(), META_PIECE_SIZE * 2);
}

#[test]
fn complete_assemblies_are_never_evicted() {
    let share = MetadataShare::with_budget(META_PIECE_SIZE * 3);
    let block = vec![1u8; META_PIECE_SIZE];
    let done = share.private_assembly(META_PIECE_SIZE * 2);
    assert!(share.store(&done, 0, &block) && share.store(&done, 1, &block));
    let late = share.private_assembly(META_PIECE_SIZE * 4);
    assert!(share.store(&late, 0, &block));
    assert!(!share.store(&late, 1, &block));
    assert!(done.is_complete());
}

#[tokio::test]
async fn honest_peer_fetches_while_two_sybils_hold_the_whole_budget() {
    let info = filler_info();
    let want = hashes_of(&info);
    let share = MetadataShare::with_budget(META_PIECE_SIZE * 4);
    let block = vec![1u8; META_PIECE_SIZE];
    let shared_sybil = share.attach(META_PIECE_SIZE * 8 + 1);
    let private_sybil = share.attach(META_PIECE_SIZE * 8 + 2);
    for idx in 0..2 {
        assert!(share.store(&shared_sybil, idx, &block));
        assert!(share.store(&private_sybil, idx, &block));
    }
    assert!(!shared_sybil.is_complete() && !private_sybil.is_complete());

    let (handle, rx) = metadata_peer(info.clone(), None);
    let got = tokio::time::timeout(
        Duration::from_secs(10),
        try_fetch_from_peer_inner(&handle, rx, want, &share, &|_| {}),
    )
    .await
    .expect("fetch did not finish");
    assert_eq!(got.map(|(bytes, _, _)| bytes), Some(info));
}

#[tokio::test]
async fn peer_is_dropped_when_the_metadata_budget_runs_out() {
    let info = filler_info();
    let want = hashes_of(&info);
    let share = MetadataShare::with_budget(META_PIECE_SIZE);
    let (handle, rx) = metadata_peer(info, None);
    let got = tokio::time::timeout(
        Duration::from_secs(10),
        try_fetch_from_peer_inner(&handle, rx, want, &share, &|_| {}),
    )
    .await;
    assert!(matches!(got, Ok(None)));
}

#[test]
fn share_gives_mismatched_size_a_private_assembly() {
    let share = MetadataShare::default();
    let a = share.attach(100);
    assert!(Arc::ptr_eq(&a, &share.attach(100)));
    assert!(!Arc::ptr_eq(&a, &share.attach(200)));
}

use super::fetch::{try_fetch_from_peer_inner, OUR_UT_METADATA_ID};
use super::layers::{fetch_piece_layers, LayerFetch, LAYER_FETCH_TIMEOUT};
use super::share::*;
use super::*;
use crate::core::hash::sha256;
use crate::core::ValidatedTorrentMetaV2Info;
use crate::external_ip::{ExternalIp, Route};
use crate::peer::{PeerCommand, PeerEvent};
use crate::tracker::AnnounceEvent;
use crate::wire::extended::{
    parse_ut_metadata, ut_metadata_request, ut_metadata_type, ExtHandshake, EXT_HANDSHAKE_ID,
};
use crate::wire::handshake::reserved as handshake_reserved;
use crate::wire::Message;
use risuko_util::sync::Mutex;
use sha1::{Digest, Sha1};

#[test]
fn metadata_announce_uses_supplied_listen_port() {
    let info_hash = Id20::from_slice(&[1u8; 20]).unwrap();
    let peer_id = Id20::from_slice(&[2u8; 20]).unwrap();
    let request = metadata_announce_request(info_hash, peer_id, 51_234);

    assert_eq!(request.port, 51_234);
    assert_eq!(request.info_hash, info_hash);
    assert_eq!(request.peer_id, peer_id);
    assert_eq!(request.event, AnnounceEvent::Started);
}

#[test]
fn synth_torrent_round_trips_through_parse() {
    use crate::bencode::{encode_to_vec, Value};
    let pieces = vec![0u8; 20];
    let info = Value::Dict(vec![
        (b"length".to_vec(), Value::Int(1024)),
        (b"name".to_vec(), Value::Bytes(b"hello".to_vec())),
        (b"piece length".to_vec(), Value::Int(1024)),
        (b"pieces".to_vec(), Value::Bytes(pieces)),
    ]);
    let info_bytes = encode_to_vec(&info);
    let trackers = vec!["http://tracker.example/announce".to_string()];
    let torrent_bytes = synth_torrent_bytes(&info_bytes, &trackers, &[], &BTreeMap::new());
    let meta = crate::parse_torrent(&torrent_bytes).unwrap();
    assert_eq!(meta.info.name, "hello");
    assert_eq!(meta.info.total_length(), 1024);
    assert_eq!(
        meta.announce.as_deref(),
        Some("http://tracker.example/announce")
    );
}

#[test]
fn synth_torrent_carries_web_seeds_in_url_list() {
    let info = b"d6:lengthi1024e4:name5:hello12:piece lengthi1024e6:pieces20:aaaaaaaaaaaaaaaaaaaae";
    let seeds = vec![
        "http://seed.example/files/".to_string(),
        "https://other.example/hello".to_string(),
    ];
    let bytes = synth_torrent_bytes(info, &[], &seeds, &BTreeMap::new());
    let meta = crate::parse_torrent(&bytes).unwrap();
    assert_eq!(meta.url_list, seeds);

    let bytes = synth_torrent_bytes(info, &[], &[], &BTreeMap::new());
    assert!(crate::parse_torrent(&bytes).unwrap().url_list.is_empty());
}

#[test]
fn info_privacy_is_read_from_the_private_flag() {
    assert!(info_is_private(b"d4:name1:x7:privatei1ee"));
    assert!(info_is_private(b"d4:name1:x7:privatei2ee"));
    assert!(info_is_private(b"d4:name1:x7:privatei-1ee"));
    assert!(!info_is_private(b"d4:name1:x7:privatei0ee"));
    assert!(!info_is_private(b"d4:name1:xe"));
    assert!(!info_is_private(b"not bencode"));
}

#[tokio::test]
async fn metadata_attempt_sends_stopped_with_the_tracker_id_to_trackers_it_announced_to() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/announce", listener.local_addr().unwrap());
    let (events_tx, mut events_rx) = mpsc::unbounded_channel::<String>();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let events_tx = events_tx.clone();
            tokio::spawn(async move {
                let mut buf = vec![0u8; 4096];
                let Ok(n) = socket.read(&mut buf).await else {
                    return;
                };
                let head = String::from_utf8_lossy(&buf[..n]).to_string();
                let event = head
                    .split("event=")
                    .nth(1)
                    .and_then(|rest| rest.split(['&', ' ']).next())
                    .unwrap_or("")
                    .to_string();
                let tracker_id = head
                    .split("trackerid=")
                    .nth(1)
                    .and_then(|rest| rest.split(['&', ' ']).next())
                    .unwrap_or("");
                let _ = events_tx.send(format!("{event}:{tracker_id}"));
                let body = b"d8:intervali600e5:peers0:10:tracker id4:t-42e";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = socket.write_all(body).await;
            });
        }
    });

    let magnet = format!("magnet:?xt=urn:btih:{}", "ab".repeat(20));
    let resolved = resolve_with_peers(
        &magnet,
        &[url],
        &[],
        Duration::from_secs(2),
        crate::peer::EncryptionPolicy::PlaintextOnly,
    )
    .await;
    assert!(resolved.is_err(), "no peers, so nothing resolves");

    let mut seen = Vec::new();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !(seen.contains(&"started:".to_string())
            && seen.contains(&"stopped:t-42".to_string()))
        {
            match events_rx.recv().await {
                Some(event) => seen.push(event),
                None => break,
            }
        }
    })
    .await
    .unwrap_or_default();
    assert!(seen.contains(&"started:".to_string()), "{seen:?}");
    assert!(seen.contains(&"stopped:t-42".to_string()), "{seen:?}");
}

async fn datagrams_reaching_udp_tracker(tracker_source: Option<SocketAddr>) -> usize {
    let socket = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
    let url = format!("udp://{}/announce", socket.local_addr().unwrap());
    let magnet = format!("magnet:?xt=urn:btih:{}", "ef".repeat(20));
    let resolved = resolve_with_conn_budget(
        &magnet,
        &[url],
        &[],
        6881,
        Duration::from_millis(1500),
        crate::peer::EncryptionPolicy::PlaintextOnly,
        None,
        None,
        None,
        tracker_source,
    )
    .await;
    assert!(resolved.is_err(), "no peers, so nothing resolves");
    let mut buf = [0u8; 64];
    let mut count = 0;
    while let Ok(Ok(_)) =
        tokio::time::timeout(Duration::from_millis(100), socket.recv_from(&mut buf)).await
    {
        count += 1;
    }
    count
}

#[tokio::test]
async fn magnet_tracker_announces_leave_from_the_configured_source_address() {
    assert!(datagrams_reaching_udp_tracker(None).await > 0);
    let unowned = SocketAddr::from(([192, 0, 2, 1], 0));
    assert_eq!(datagrams_reaching_udp_tracker(Some(unowned)).await, 0);
}

#[tokio::test]
async fn magnet_peer_hints_never_dial_loopback() {
    let hinted = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let supplied = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let magnet = format!(
        "magnet:?xt=urn:btih:{}&x.pe={}",
        "12".repeat(20),
        hinted.local_addr().unwrap()
    );
    let extra = [supplied.local_addr().unwrap()];
    let resolving = tokio::spawn(async move {
        resolve_with_peers(
            &magnet,
            &[],
            &extra,
            Duration::from_secs(5),
            crate::peer::EncryptionPolicy::PlaintextOnly,
        )
        .await
    });
    let supplied_dial = tokio::time::timeout(Duration::from_secs(3), supplied.accept()).await;
    assert!(
        supplied_dial.is_ok(),
        "caller-supplied peers are still dialled"
    );
    let hinted_dial = tokio::time::timeout(Duration::from_millis(500), hinted.accept()).await;
    assert!(hinted_dial.is_err(), "a magnet hint reached loopback");
    resolving.abort();
}

fn spawn_resolve(
    peer: SocketAddr,
    budget: Arc<crate::conn_budget::ConnBudget>,
) -> tokio::task::JoinHandle<Result<Resolved, String>> {
    let magnet = format!("magnet:?xt=urn:btih:{}", "cd".repeat(20));
    tokio::spawn(async move {
        resolve_with_conn_budget(
            &magnet,
            &[],
            &[peer],
            6881,
            Duration::from_secs(20),
            crate::peer::EncryptionPolicy::PlaintextOnly,
            None,
            None,
            Some(budget),
            None,
        )
        .await
    })
}

#[tokio::test]
async fn metadata_fetch_waits_for_budget_instead_of_failing() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let peer = listener.local_addr().unwrap();
    let budget = crate::conn_budget::ConnBudget::new(10);
    let held: Vec<_> = (0..10).map(|_| budget.try_acquire().unwrap()).collect();
    assert!(budget.try_acquire().is_none());
    let task = spawn_resolve(peer, budget.clone());

    let early = tokio::time::timeout(Duration::from_millis(800), listener.accept()).await;
    assert!(early.is_err(), "dialled without a budget slot");
    assert!(!task.is_finished(), "the magnet must keep waiting");

    drop(held);
    let (_sock, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
        .await
        .expect("dials once a slot frees")
        .unwrap();
    assert_eq!(budget.used(), 1, "the connection holds exactly one slot");
    task.abort();
}

#[tokio::test]
async fn metadata_fetch_uses_the_reserve_when_torrents_fill_the_rest() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let peer = listener.local_addr().unwrap();
    let budget = crate::conn_budget::ConnBudget::new(40);
    let mut lease = crate::conn_budget::BudgetLease::new(budget.clone());
    while lease.try_reserve() {}
    assert!(budget.is_full());
    let task = spawn_resolve(peer, budget.clone());
    let (_sock, _) = tokio::time::timeout(Duration::from_secs(5), listener.accept())
        .await
        .expect("reserve lets the dial through")
        .unwrap();
    task.abort();
}

#[test]
fn v1_info_can_be_used_without_piece_layers() {
    use crate::bencode::{encode_to_vec, Value};
    let pieces = vec![0u8; 20];
    let info = Value::Dict(vec![
        (b"length".to_vec(), Value::Int(1024)),
        (b"name".to_vec(), Value::Bytes(b"hello".to_vec())),
        (b"piece length".to_vec(), Value::Int(1024)),
        (b"pieces".to_vec(), Value::Bytes(pieces)),
    ]);
    let info_bytes = encode_to_vec(&info);
    let want_v1 = Some(Id20::from_slice(&[1u8; 20]).unwrap());

    assert!(can_use_v1_metadata_without_piece_layers(
        want_v1,
        &info_bytes
    ));
    assert!(!can_use_v1_metadata_without_piece_layers(None, &info_bytes));
}

#[test]
fn hybrid_info_round_trips_without_piece_layers_for_v1_download() {
    use crate::bencode::{encode_to_vec, Value};
    let length = 64 * 1024;
    let piece_length = 16 * 1024;
    let file_leaf = Value::Dict(vec![(
        Vec::new(),
        Value::Dict(vec![
            (b"length".to_vec(), Value::Int(length)),
            (b"pieces root".to_vec(), Value::Bytes(vec![1u8; 32])),
        ]),
    )]);
    let file_tree = Value::Dict(vec![(b"hello".to_vec(), file_leaf)]);
    let info = Value::Dict(vec![
        (b"file tree".to_vec(), file_tree),
        (b"length".to_vec(), Value::Int(length)),
        (b"meta version".to_vec(), Value::Int(2)),
        (b"name".to_vec(), Value::Bytes(b"hello".to_vec())),
        (b"piece length".to_vec(), Value::Int(piece_length)),
        (b"pieces".to_vec(), Value::Bytes(vec![0u8; 4 * Id20::LEN])),
    ]);
    let info_bytes = encode_to_vec(&info);
    let want_v1 = Some(Id20::from_slice(&[1u8; 20]).unwrap());

    assert!(can_use_v1_metadata_without_piece_layers(
        want_v1,
        &info_bytes
    ));

    let torrent_bytes = synth_torrent_bytes(&info_bytes, &[], &[], &BTreeMap::new());
    let meta = crate::parse_torrent(&torrent_bytes).unwrap();
    assert_eq!(meta.meta_version.as_str(), "hybrid");
    assert!(meta.piece_layers.is_empty());
    assert!(meta.info_v2.is_some());
    assert!(crate::core::build_v2_tables(&meta).unwrap().is_err());
}

#[test]
fn info_must_match_every_declared_hash() {
    let info = b"d4:name5:helloe";
    let v1 = Id20::from_slice(Sha1::digest(info).as_slice()).unwrap();
    let v2 = sha256(info);
    let other_v1 = Id20([9u8; 20]);
    let other_v2 = Id32([9u8; 32]);
    let want = |v1, v2| TorrentInfoHashes { v1, v2 };

    assert!(info_matches_magnet(info, want(Some(v1), None)));
    assert!(info_matches_magnet(info, want(None, Some(v2))));
    assert!(info_matches_magnet(info, want(Some(v1), Some(v2))));
    assert!(!info_matches_magnet(info, want(Some(other_v1), None)));
    assert!(!info_matches_magnet(info, want(None, Some(other_v2))));
    assert!(!info_matches_magnet(info, want(Some(v1), Some(other_v2))));
}

const LAYER_PIECE_LENGTH: u32 = 16 * 1024;

fn layer_handle() -> (crate::peer::PeerHandle, mpsc::Receiver<PeerCommand>) {
    let (tx, cmd_rx) = mpsc::channel(4096);
    let handle = crate::peer::PeerHandle {
        addr: "127.0.0.1:6881".parse().unwrap(),
        tx,
        piece_tx: mpsc::channel(1).0,
        io_abort: tokio::spawn(async {}).abort_handle(),
        gate: Default::default(),
        bind: None,
    };
    (handle, cmd_rx)
}

fn layer_torrent(piece_count: usize) -> (ValidatedTorrentMetaV2Info, Vec<Id32>) {
    use crate::core::merkle::piece_layer_root;
    let pieces: Vec<Id32> = (0..piece_count as u32)
        .map(|i| sha256(&i.to_be_bytes()))
        .collect();
    let root = piece_layer_root(&pieces, LAYER_PIECE_LENGTH / 16384);
    let v2 = ValidatedTorrentMetaV2Info {
        name: "layers".into(),
        piece_length: LAYER_PIECE_LENGTH,
        private: false,
        files: vec![crate::core::metainfo::TorrentMetaInfoV2 {
            path: vec!["layers".into()],
            length: piece_count as u64 * LAYER_PIECE_LENGTH as u64,
            pieces_root: root,
            executable: false,
        }],
        empty_files: Vec::new(),
    };
    (v2, pieces)
}

fn layer_reply(
    v2: &ValidatedTorrentMetaV2Info,
    pieces: &[Id32],
    index: u32,
    length: u32,
) -> Message {
    let pad = crate::core::merkle::pad_hash(LAYER_PIECE_LENGTH / 16384);
    let hashes: Vec<u8> = (index..index + length)
        .flat_map(|i| pieces.get(i as usize).copied().unwrap_or(pad).0)
        .collect();
    Message::Hashes {
        pieces_root: v2.files[0].pieces_root.0,
        base_layer: 0,
        index,
        length,
        proof_layers: 0,
        hashes: hashes.into(),
    }
}

async fn answer_layer_requests(
    cmd_rx: &mut mpsc::Receiver<PeerCommand>,
    event_tx: &mpsc::Sender<PeerEvent>,
    v2: &ValidatedTorrentMetaV2Info,
    pieces: &[Id32],
    expected: usize,
    reverse: bool,
) {
    let mut asked = Vec::new();
    while asked.len() < expected {
        if let Some(PeerCommand::Send(Message::HashRequest { index, length, .. })) =
            cmd_rx.recv().await
        {
            asked.push((index, length));
        }
    }
    if reverse {
        asked.reverse();
    }
    for (index, length) in asked {
        let reply = layer_reply(v2, pieces, index, length);
        event_tx.send(PeerEvent::Message(reply)).await.unwrap();
    }
}

fn reserved_layer_bytes(budget: &ByteBudget) -> usize {
    *budget.used.lock()
}

#[tokio::test]
async fn piece_layers_assemble_from_out_of_order_chunks_that_overshoot_the_piece_count() {
    use crate::core::merkle::piece_layer_requests;
    let (v2, pieces) = layer_torrent(1100);
    let expected = piece_layer_requests(1100).len();
    assert_eq!(expected, 3);
    let (handle, mut cmd_rx) = layer_handle();
    let (event_tx, mut rx) = mpsc::channel(16);
    let budget = ByteBudget::new(MAX_INFLIGHT_PIECE_LAYERS);
    let fetch = fetch_piece_layers(&handle, &mut rx, &v2, &budget);
    let serve = answer_layer_requests(&mut cmd_rx, &event_tx, &v2, &pieces, expected, true);
    let (layers, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(fetch, serve)
    })
    .await
    .expect("layer fetch did not finish");
    let layers = layers.expect("peer stayed connected");
    let canonical: Vec<u8> = pieces.iter().flat_map(|p| p.0).collect();
    assert_eq!(layers.get(&v2.files[0].pieces_root), Some(&canonical));
    assert_eq!(reserved_layer_bytes(&budget), 0);
}

#[tokio::test]
async fn piece_layers_beyond_the_in_flight_budget_are_given_up_without_leaking_it() {
    let (v2, pieces) = layer_torrent(1100);
    let (handle, mut cmd_rx) = layer_handle();
    let (event_tx, mut rx) = mpsc::channel(16);
    let chunk_bytes = 512 * 32;
    let budget = ByteBudget::new(chunk_bytes * 2);
    let fetch = fetch_piece_layers(&handle, &mut rx, &v2, &budget);
    let serve = answer_layer_requests(&mut cmd_rx, &event_tx, &v2, &pieces, 3, false);
    let (layers, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(fetch, serve)
    })
    .await
    .expect("layer fetch did not finish");
    assert!(layers.is_some_and(|layers| layers.is_empty()));
    assert_eq!(reserved_layer_bytes(&budget), 0);
    assert!(budget.reserve(chunk_bytes * 2));
}

#[tokio::test]
async fn tampered_piece_layers_fail_verification_and_release_their_bytes() {
    let (v2, mut pieces) = layer_torrent(5);
    let (handle, mut cmd_rx) = layer_handle();
    let (event_tx, mut rx) = mpsc::channel(16);
    let budget = ByteBudget::new(MAX_INFLIGHT_PIECE_LAYERS);
    pieces[2] = Id32([0xAA; 32]);
    let fetch = fetch_piece_layers(&handle, &mut rx, &v2, &budget);
    let serve = answer_layer_requests(&mut cmd_rx, &event_tx, &v2, &pieces, 1, false);
    let (layers, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(fetch, serve)
    })
    .await
    .expect("layer fetch did not finish");
    assert!(layers.is_some_and(|layers| layers.is_empty()));
    assert_eq!(reserved_layer_bytes(&budget), 0);
}

#[tokio::test(start_paused = true)]
async fn a_silent_peer_reserves_nothing_for_a_huge_declared_piece_layer() {
    let (mut v2, _) = layer_torrent(2);
    v2.files[0].length = (MAX_PIECE_LAYER_HASHES) * LAYER_PIECE_LENGTH as u64;
    let (handle, mut cmd_rx) = layer_handle();
    let (_event_tx, mut rx) = mpsc::channel(1);
    let budget = ByteBudget::new(MAX_INFLIGHT_PIECE_LAYERS);
    let fetch = fetch_piece_layers(&handle, &mut rx, &v2, &budget);
    let watch = async {
        let mut requests = 0;
        while let Some(PeerCommand::Send(Message::HashRequest { .. })) = cmd_rx.recv().await {
            requests += 1;
            assert_eq!(reserved_layer_bytes(&budget), 0);
            if requests == 4096 {
                break;
            }
        }
        requests
    };
    let (layers, requests) = tokio::time::timeout(Duration::from_secs(120), async {
        tokio::join!(fetch, watch)
    })
    .await
    .expect("layer fetch did not finish");
    assert_eq!(requests, 4096);
    assert!(layers.is_some_and(|layers| layers.is_empty()));
    assert_eq!(reserved_layer_bytes(&budget), 0);
}

const LAYER_CHUNK_BYTES: usize = 512 * 32;

#[tokio::test(start_paused = true)]
async fn a_starved_piece_layer_fetch_waits_for_room_then_requests_again() {
    let (v2, pieces) = layer_torrent(1100);
    let (handle, mut cmd_rx) = layer_handle();
    let (event_tx, mut rx) = mpsc::channel(16);
    let budget = ByteBudget::new(LAYER_CHUNK_BYTES * 3);
    assert!(budget.reserve(LAYER_CHUNK_BYTES));
    let fetch = fetch_piece_layers(&handle, &mut rx, &v2, &budget);
    let serve = async {
        answer_layer_requests(&mut cmd_rx, &event_tx, &v2, &pieces, 3, false).await;
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(
            cmd_rx.try_recv().is_err(),
            "the fetch asked again before the budget had room"
        );
        budget.release(LAYER_CHUNK_BYTES);
        answer_layer_requests(&mut cmd_rx, &event_tx, &v2, &pieces, 3, true).await;
    };
    let (layers, ()) = tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(fetch, serve)
    })
    .await
    .expect("layer fetch did not finish");
    let layers = layers.expect("peer stayed connected");
    let canonical: Vec<u8> = pieces.iter().flat_map(|p| p.0).collect();
    assert_eq!(layers.get(&v2.files[0].pieces_root), Some(&canonical));
    assert_eq!(reserved_layer_bytes(&budget), 0);
}

#[tokio::test(start_paused = true)]
async fn a_starved_piece_layer_fetch_gives_up_when_the_budget_never_frees() {
    let (v2, pieces) = layer_torrent(1100);
    let (handle, mut cmd_rx) = layer_handle();
    let (event_tx, mut rx) = mpsc::channel(16);
    let budget = ByteBudget::new(LAYER_CHUNK_BYTES * 3);
    assert!(budget.reserve(LAYER_CHUNK_BYTES));
    let started = tokio::time::Instant::now();
    let fetch = fetch_piece_layers(&handle, &mut rx, &v2, &budget);
    let serve = answer_layer_requests(&mut cmd_rx, &event_tx, &v2, &pieces, 3, false);
    let (layers, ()) = tokio::time::timeout(Duration::from_secs(120), async {
        tokio::join!(fetch, serve)
    })
    .await
    .expect("layer fetch did not finish");
    assert!(layers.is_some_and(|layers| layers.is_empty()));
    assert!(started.elapsed() >= LAYER_FETCH_TIMEOUT);
    assert_eq!(reserved_layer_bytes(&budget), LAYER_CHUNK_BYTES);
}

#[tokio::test(start_paused = true)]
async fn a_peer_that_drops_while_the_fetch_waits_for_room_ends_the_fetch() {
    let (v2, pieces) = layer_torrent(1100);
    let (handle, mut cmd_rx) = layer_handle();
    let (event_tx, mut rx) = mpsc::channel(16);
    let budget = ByteBudget::new(LAYER_CHUNK_BYTES * 3);
    assert!(budget.reserve(LAYER_CHUNK_BYTES));
    let fetch = fetch_piece_layers(&handle, &mut rx, &v2, &budget);
    let serve = async {
        answer_layer_requests(&mut cmd_rx, &event_tx, &v2, &pieces, 3, false).await;
        event_tx
            .send(PeerEvent::Disconnected {
                reason: "gone".into(),
            })
            .await
            .unwrap();
    };
    let (layers, ()) = tokio::time::timeout(Duration::from_secs(120), async {
        tokio::join!(fetch, serve)
    })
    .await
    .expect("layer fetch did not finish");
    assert!(layers.is_none());
    assert_eq!(reserved_layer_bytes(&budget), LAYER_CHUNK_BYTES);
}

#[test]
fn a_fresh_layer_fetch_buffers_nothing_however_large_the_file_is() {
    let mut fetch = LayerFetch::new(
        MAX_PIECE_LAYER_HASHES * 16384,
        MAX_PIECE_LAYER_HASHES as u32,
    );
    assert!(fetch.chunks.is_empty());
    assert_eq!(fetch.held(), 0);
    assert_eq!(fetch.pending.len(), 4096);
    assert_eq!(fetch.restart(), MAX_INFLIGHT_PIECE_LAYERS);
    assert!(fetch.chunks.is_empty());

    let mut small = LayerFetch::new(1100 * 16384, 1100);
    small.chunks.insert(0, vec![0; LAYER_CHUNK_BYTES]);
    assert_eq!(small.held(), LAYER_CHUNK_BYTES);
    assert_eq!(small.restart(), LAYER_CHUNK_BYTES * 3);
    assert_eq!(small.held(), 0);
}

#[tokio::test(start_paused = true)]
async fn a_huge_declared_piece_layer_reserves_only_the_bytes_that_arrive() {
    let (mut v2, pieces) = layer_torrent(2);
    v2.files[0].length = MAX_PIECE_LAYER_HASHES * LAYER_PIECE_LENGTH as u64;
    let (handle, mut cmd_rx) = layer_handle();
    let (event_tx, mut rx) = mpsc::channel(4);
    let budget = ByteBudget::new(MAX_INFLIGHT_PIECE_LAYERS);
    let fetch = fetch_piece_layers(&handle, &mut rx, &v2, &budget);
    let drive = async {
        let Some(PeerCommand::Send(Message::HashRequest { index, length, .. })) =
            cmd_rx.recv().await
        else {
            panic!("expected a hash request");
        };
        assert_eq!((index, length), (0, 512));
        let reply = layer_reply(&v2, &pieces, index, length);
        event_tx.send(PeerEvent::Message(reply)).await.unwrap();
        for _ in 0..1000 {
            if reserved_layer_bytes(&budget) != 0 {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(reserved_layer_bytes(&budget), LAYER_CHUNK_BYTES);
    };
    let (layers, ()) = tokio::time::timeout(Duration::from_secs(120), async {
        tokio::join!(fetch, drive)
    })
    .await
    .expect("layer fetch did not finish");
    assert!(layers.is_some_and(|layers| layers.is_empty()));
    assert_eq!(reserved_layer_bytes(&budget), 0);
}

#[tokio::test]
async fn oversized_piece_layers_are_refused_before_requesting() {
    let (handle, mut cmd_rx) = layer_handle();
    let (_event_tx, mut rx) = mpsc::channel(1);
    let piece_length = 16 * 1024;
    let v2 = ValidatedTorrentMetaV2Info {
        name: "huge".into(),
        piece_length,
        private: false,
        files: vec![crate::core::metainfo::TorrentMetaInfoV2 {
            path: vec!["huge".into()],
            length: (MAX_PIECE_LAYER_HASHES + 1) * piece_length as u64,
            pieces_root: Id32([1u8; 32]),
            executable: false,
        }],
        empty_files: Vec::new(),
    };

    let budget = ByteBudget::new(MAX_INFLIGHT_PIECE_LAYERS);
    let layers = fetch_piece_layers(&handle, &mut rx, &v2, &budget).await;
    assert!(layers.is_some_and(|l| l.is_empty()));
    assert!(cmd_rx.try_recv().is_err(), "no hash request may be sent");
}

#[test]
fn dialable_filter_drops_cloudflare_anycast() {
    use std::net::{Ipv4Addr, SocketAddr};
    let cf: SocketAddr = (Ipv4Addr::new(162, 158, 179, 174), 6881).into();
    let cf2: SocketAddr = (Ipv4Addr::new(172, 71, 219, 4), 60329).into();
    let ok: SocketAddr = (Ipv4Addr::new(111, 193, 237, 96), 34000).into();
    let loopback: SocketAddr = (Ipv4Addr::LOCALHOST, 6881).into();
    assert!(!is_dialable_peer_addr(cf));
    assert!(!is_dialable_peer_addr(cf2));
    assert!(is_dialable_peer_addr(ok));
    assert!(is_dialable_peer_addr(loopback));
}

#[test]
fn dialable_filter_sees_through_ipv4_mapped_addresses() {
    let dialable = |s: &str| is_dialable_peer_addr(s.parse::<SocketAddr>().unwrap());
    assert!(!dialable("[::ffff:0.0.0.0]:6881"));
    assert!(!dialable("[::ffff:255.255.255.255]:6881"));
    assert!(!dialable("[::ffff:224.0.0.1]:6881"));
    assert!(!dialable("[::ffff:169.254.1.1]:6881"));
    assert!(!dialable("[::ffff:162.158.179.174]:6881"));
    assert!(dialable("[::ffff:111.193.237.96]:34000"));
    assert!(dialable("[::ffff:127.0.0.1]:6881"));
    assert!(dialable("[2001:db8::1]:6881"));
}

#[test]
fn dialable_filter_drops_only_the_published_cloudflare_ranges() {
    use std::net::{Ipv4Addr, SocketAddr};
    let dialable =
        |a, b, c, d| is_dialable_peer_addr(SocketAddr::from((Ipv4Addr::new(a, b, c, d), 6881)));
    for (a, b, c, d) in [
        (173, 245, 48, 1),
        (173, 245, 63, 254),
        (141, 101, 70, 1),
        (108, 162, 255, 1),
        (188, 114, 100, 5),
        (190, 93, 240, 9),
        (197, 234, 243, 9),
        (198, 41, 200, 1),
        (104, 27, 0, 1),
        (131, 0, 75, 1),
    ] {
        assert!(!dialable(a, b, c, d), "{a}.{b}.{c}.{d} is Cloudflare");
    }
    for (a, b, c, d) in [
        (173, 245, 47, 255),
        (173, 245, 64, 0),
        (141, 101, 10, 1),
        (108, 162, 10, 1),
        (188, 114, 20, 5),
        (188, 114, 112, 0),
        (190, 93, 239, 9),
        (197, 234, 244, 9),
        (198, 41, 127, 1),
        (104, 28, 0, 1),
        (104, 31, 255, 1),
        (131, 0, 76, 1),
    ] {
        assert!(dialable(a, b, c, d), "{a}.{b}.{c}.{d} is not Cloudflare");
    }
}
