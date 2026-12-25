use super::*;

async fn dials_back_a_utp_stranger_turned_away_while_paused(private: bool) -> bool {
    use crate::bencode::{encode_to_vec, Value};
    use crate::session::{AddTorrentOptions, AddTorrentResponse, Session, SessionOptions};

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
    let mut info = vec![
        (b"length".to_vec(), Value::Int(1024)),
        (b"name".to_vec(), Value::Bytes(b"stranger.bin".to_vec())),
        (b"piece length".to_vec(), Value::Int(1024)),
        (b"pieces".to_vec(), Value::Bytes(vec![0u8; 20])),
    ];
    if private {
        info.push((b"private".to_vec(), Value::Int(1)));
    }
    let bytes = encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), Value::Dict(info))]));
    let AddTorrentResponse::Added(_, handle) = session
        .add_from_meta(
            crate::parse_torrent(&bytes).unwrap(),
            AddTorrentOptions::default(),
        )
        .await
        .unwrap()
    else {
        panic!("expected Added");
    };
    session.pause(&handle).await.unwrap();

    let stranger = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let (cmd_tx, _cmd_rx) = mpsc::channel(8);
    let (piece_tx, _piece_rx) = mpsc::channel(8);
    let (bind, _bind_rx) = oneshot::channel();
    handle
        .cmd_tx()
        .send(TorrentCommand::AddInboundPeer(
            crate::torrent::InboundPeer {
                addr: stranger.local_addr().unwrap(),
                cmd_tx,
                piece_tx,
                bind,
                reserved: [0; 8],
                peer_id: Id20::new([9; 20]),
                io_abort: tokio::spawn(async {}).abort_handle(),
                encrypted: false,
                utp: true,
            },
        ))
        .await
        .unwrap();
    session.unpause(&handle).await.unwrap();

    let dialled = tokio::time::timeout(
        if private {
            Duration::from_secs(1)
        } else {
            Duration::from_secs(10)
        },
        stranger.accept(),
    )
    .await
    .is_ok();
    session.shutdown().await;
    dialled
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn public_torrents_dial_back_a_utp_peer_turned_away_while_paused() {
    assert!(dials_back_a_utp_stranger_turned_away_while_paused(false).await);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn private_torrents_never_dial_an_unlisted_utp_peer_turned_away_while_paused() {
    assert!(!dials_back_a_utp_stranger_turned_away_while_paused(true).await);
}

async fn zero_a_piece_across_a_pause(
    fail_flush: bool,
) -> (
    tempfile::TempDir,
    Arc<crate::session::Session>,
    Arc<ManagedTorrent>,
    u64,
) {
    use crate::bencode::{encode_to_vec, Value};
    use crate::session::{AddTorrentOptions, AddTorrentResponse, Session, SessionOptions};

    const PIECE: usize = 1024;
    let tmp = tempfile::tempdir().unwrap();
    let payload: Vec<u8> = (0..PIECE * 4).map(|i| (i % 251) as u8 + 1).collect();
    let pieces: Vec<u8> = payload
        .chunks(PIECE)
        .flat_map(|piece| crate::core::hash::sha1(piece).as_bytes().to_vec())
        .collect();
    let info = Value::Dict(vec![
        (b"length".to_vec(), Value::Int(payload.len() as i64)),
        (b"name".to_vec(), Value::Bytes(b"seed.bin".to_vec())),
        (b"piece length".to_vec(), Value::Int(PIECE as i64)),
        (b"pieces".to_vec(), Value::Bytes(pieces)),
    ]);
    let file = tmp.path().join("seed.bin");
    std::fs::write(&file, &payload).unwrap();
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
    let bytes = encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]));
    let AddTorrentResponse::Added(_, handle) = session
        .add_from_meta(
            crate::parse_torrent(&bytes).unwrap(),
            AddTorrentOptions::default(),
        )
        .await
        .unwrap()
    else {
        panic!("expected Added");
    };
    eventually("the payload to verify", || handle.stats().finished).await;

    let dir = tmp.path().to_path_buf();
    if fail_flush {
        crate::storage::FAIL_SYNC_UNDER.lock().push(dir.clone());
    }
    let paused = session.pause(&handle).await;
    crate::storage::FAIL_SYNC_UNDER
        .lock()
        .retain(|listed| *listed != dir);
    paused.unwrap();

    let mut on_disk = std::fs::read(&file).unwrap();
    on_disk[2 * PIECE..3 * PIECE].fill(0);
    std::fs::write(&file, &on_disk).unwrap();
    session.unpause(&handle).await.unwrap();
    (tmp, session, handle, PIECE as u64)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_flush_on_pause_rechecks_on_resume() {
    let (_tmp, session, handle, piece) = zero_a_piece_across_a_pause(true).await;
    eventually("the recheck to find the zeroed piece", || {
        let stats = handle.stats();
        !stats.finished && stats.left_bytes == piece
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stats = handle.stats();
    assert!(!stats.finished);
    assert_eq!(stats.left_bytes, piece);
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clean_pause_does_not_recheck() {
    let (_tmp, session, handle, _) = zero_a_piece_across_a_pause(false).await;
    let stats = handle.stats();
    assert!(stats.finished);
    assert_eq!(stats.left_bytes, 0);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stats = handle.stats();
    assert!(stats.finished);
    assert_eq!(stats.left_bytes, 0);
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_flush_on_pause_is_reported_in_the_stats() {
    let (_tmp, session, handle, _) = zero_a_piece_across_a_pause(true).await;
    assert!(handle.stats().flush_failed);
    session.shutdown().await;
    assert!(handle.stats().flush_failed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_flush_at_shutdown_is_reported_in_the_stats_when_shutdown_returns() {
    let (tmp, session, handle, _) = zero_a_piece_across_a_pause(false).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(!handle.stats().flush_failed);
    let dir = tmp.path().to_path_buf();
    crate::storage::FAIL_SYNC_UNDER.lock().push(dir.clone());
    session.shutdown().await;
    crate::storage::FAIL_SYNC_UNDER
        .lock()
        .retain(|listed| *listed != dir);
    assert!(handle.stats().flush_failed);
}

async fn download_with_failing_flushes() -> (
    tempfile::TempDir,
    tempfile::TempDir,
    Arc<crate::session::Session>,
    Arc<crate::session::Session>,
    Arc<ManagedTorrent>,
    Vec<u8>,
) {
    use crate::bencode::{encode_to_vec, Value};
    use crate::session::{
        AddTorrentOptions, AddTorrentResponse, ListenerOptions, Session, SessionOptions,
    };

    const PIECE: usize = 16 * 1024;
    let payload: Vec<u8> = (0..PIECE * 4).map(|i| (i % 251) as u8 + 1).collect();
    let pieces: Vec<u8> = payload
        .chunks(PIECE)
        .flat_map(|piece| crate::core::hash::sha1(piece).as_bytes().to_vec())
        .collect();
    let info = Value::Dict(vec![
        (b"length".to_vec(), Value::Int(payload.len() as i64)),
        (b"name".to_vec(), Value::Bytes(b"flush.bin".to_vec())),
        (b"piece length".to_vec(), Value::Int(PIECE as i64)),
        (b"pieces".to_vec(), Value::Bytes(pieces)),
    ]);
    let bytes = encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]));
    let seed_dir = tempfile::tempdir().unwrap();
    let leech_dir = tempfile::tempdir().unwrap();
    std::fs::write(seed_dir.path().join("flush.bin"), &payload).unwrap();
    let opts = SessionOptions {
        disable_dht: true,
        disable_local_service_discovery: true,
        listen: Some(ListenerOptions {
            listen_addr: Some("127.0.0.1:0".parse().unwrap()),
            enable_upnp_port_forwarding: false,
            ..Default::default()
        }),
        ..Default::default()
    };
    let seed = Session::new_with_opts(seed_dir.path().to_path_buf(), opts.clone())
        .await
        .unwrap();
    let leech = Session::new_with_opts(leech_dir.path().to_path_buf(), opts)
        .await
        .unwrap();
    let add = |session: Arc<Session>| {
        let meta = crate::parse_torrent(&bytes).unwrap();
        async move {
            match session
                .add_from_meta(meta, AddTorrentOptions::default())
                .await
                .unwrap()
            {
                AddTorrentResponse::Added(_, handle) => handle,
                _ => panic!("expected Added"),
            }
        }
    };
    let seeding = add(Arc::clone(&seed)).await;
    eventually("the seed to verify", || seeding.stats().finished).await;

    crate::storage::FAIL_SYNC_UNDER
        .lock()
        .push(leech_dir.path().to_path_buf());
    let handle = add(Arc::clone(&leech)).await;
    let seed_addr: SocketAddr = format!("127.0.0.1:{}", seed.listen_port()).parse().unwrap();
    leech.add_peer(handle.info_hash(), seed_addr).await.unwrap();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while handle.stats().left_bytes != 0 {
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out downloading"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    eventually("the completion to settle", || {
        let stats = handle.stats();
        stats.finished || stats.error.is_some()
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stats = handle.stats();
    assert!(!stats.finished);
    assert!(stats.storage_error);
    let error = stats.error.unwrap_or_default();
    assert!(error.contains("flush"), "{error}");
    (seed_dir, leech_dir, seed, leech, handle, payload)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_flush_at_completion_is_an_error_not_a_finish() {
    let (_seed_dir, leech_dir, seed, leech, handle, payload) =
        download_with_failing_flushes().await;
    let dir = leech_dir.path().to_path_buf();

    crate::storage::FAIL_SYNC_UNDER
        .lock()
        .retain(|listed| *listed != dir);
    leech.pause(&handle).await.unwrap();
    leech.unpause(&handle).await.unwrap();
    eventually("the recheck to finish the torrent", || {
        let stats = handle.stats();
        stats.finished && stats.error.is_none() && stats.left_bytes == 0
    })
    .await;
    assert!(!handle.stats().storage_error);
    assert_eq!(
        std::fs::read(leech_dir.path().join("flush.bin")).unwrap(),
        payload
    );
    leech.shutdown().await;
    seed.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_recheck_does_not_finish_while_its_flush_fails() {
    let (_seed_dir, leech_dir, seed, leech, handle, payload) =
        download_with_failing_flushes().await;
    let dir = leech_dir.path().to_path_buf();

    leech.pause(&handle).await.unwrap();
    leech.unpause(&handle).await.unwrap();
    eventually("the recheck to settle", || {
        let stats = handle.stats();
        stats.left_bytes == 0 && (stats.finished || stats.error.is_some())
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stats = handle.stats();
    assert!(!stats.finished);
    let error = stats.error.unwrap_or_default();
    assert!(error.contains("flush"), "{error}");

    crate::storage::FAIL_SYNC_UNDER
        .lock()
        .retain(|listed| *listed != dir);
    leech.pause(&handle).await.unwrap();
    leech.unpause(&handle).await.unwrap();
    eventually("the recheck to finish the torrent", || {
        let stats = handle.stats();
        stats.finished && stats.error.is_none() && stats.left_bytes == 0
    })
    .await;
    assert_eq!(
        std::fs::read(leech_dir.path().join("flush.bin")).unwrap(),
        payload
    );
    leech.shutdown().await;
    seed.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_failed_flush_stays_in_the_stats_after_flushes_work_again() {
    let (_seed_dir, leech_dir, seed, leech, handle, _payload) =
        download_with_failing_flushes().await;
    assert!(handle.stats().flush_failed);
    let dir = leech_dir.path().to_path_buf();

    crate::storage::FAIL_SYNC_UNDER
        .lock()
        .retain(|listed| *listed != dir);
    leech.pause(&handle).await.unwrap();
    leech.unpause(&handle).await.unwrap();
    eventually("the recheck to finish the torrent", || {
        let stats = handle.stats();
        stats.finished && stats.error.is_none() && stats.left_bytes == 0
    })
    .await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    assert!(handle.stats().flush_failed);
    leech.shutdown().await;
    seed.shutdown().await;
}

fn two_single_piece_files(root: &Path) -> (FilesystemStorage, Lengths) {
    let file = |name: &str| TorrentMetaInfo {
        path: vec![name.into()],
        length: 16,
        padding: false,
        executable: false,
    };
    let info = ValidatedTorrentMetaV1Info {
        name: "pair".into(),
        piece_length: 16,
        pieces: vec![0; 40],
        private: false,
        files: vec![file("a"), file("b")],
        single_file_mode: false,
    };
    (
        FilesystemStorage::new(&info, root),
        Lengths::new(32, 16).unwrap(),
    )
}

#[tokio::test]
async fn a_finished_torrent_flushes_data_written_after_it_finished() {
    let tmp = tempfile::tempdir().unwrap();
    let (storage, _) = two_single_piece_files(tmp.path());
    storage
        .write_at_owned(16, Bytes::from_static(&[2; 16]))
        .await
        .unwrap();
    let stats = Mutex::new(TorrentStats::initial(32, 0, vec![16, 16]));
    stats.lock().finished = true;
    let dir = tmp.path().to_path_buf();
    crate::storage::FAIL_SYNC_UNDER.lock().push(dir.clone());
    let error = finish_if_complete(&storage, &stats, true, false).await;
    crate::storage::FAIL_SYNC_UNDER
        .lock()
        .retain(|listed| *listed != dir);
    let error = error.unwrap_or_default();
    assert!(error.contains("flush"), "{error}");
    let stats = stats.lock();
    assert!(!stats.finished);
    assert_eq!(stats.error.as_deref(), Some(error.as_str()));
    assert!(stats.storage_error);
}

#[tokio::test]
async fn completion_is_signalled_only_when_a_torrent_turns_finished() {
    let tmp = tempfile::tempdir().unwrap();
    let (storage, _) = two_single_piece_files(tmp.path());
    let signal = Arc::new(tokio::sync::Notify::new());
    let mut initial = TorrentStats::initial(32, 0, vec![16, 16]);
    initial.finished_signal = Some(Arc::clone(&signal));
    let stats = Mutex::new(initial);
    let signalled = || tokio::time::timeout(Duration::ZERO, signal.notified());

    finish_if_complete(&storage, &stats, false, false).await;
    assert!(signalled().await.is_err());
    finish_if_complete(&storage, &stats, true, false).await;
    assert!(signalled().await.is_ok());
    finish_if_complete(&storage, &stats, true, false).await;
    assert!(signalled().await.is_err());
}

#[tokio::test]
async fn the_session_signal_reaches_its_torrents() {
    use crate::bencode::{encode_to_vec, Value};
    use crate::session::{AddTorrentOptions, ListenerOptions, Session, SessionOptions};

    let payload = vec![7u8; 1024];
    let info = Value::Dict(vec![
        (b"length".to_vec(), Value::Int(1024)),
        (b"name".to_vec(), Value::Bytes(b"done.bin".to_vec())),
        (b"piece length".to_vec(), Value::Int(1024)),
        (
            b"pieces".to_vec(),
            Value::Bytes(crate::core::hash::sha1(&payload).as_bytes().to_vec()),
        ),
    ]);
    let bytes = encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]));
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("done.bin"), &payload).unwrap();
    let signal = Arc::new(tokio::sync::Notify::new());
    let opts = SessionOptions {
        disable_dht: true,
        disable_local_service_discovery: true,
        listen: Some(ListenerOptions {
            listen_addr: Some("127.0.0.1:0".parse().unwrap()),
            enable_upnp_port_forwarding: false,
            ..Default::default()
        }),
        finished_signal: Some(Arc::clone(&signal)),
        ..Default::default()
    };
    let session = Session::new_with_opts(dir.path().to_path_buf(), opts)
        .await
        .unwrap();
    session
        .add_from_meta(
            crate::parse_torrent(&bytes).unwrap(),
            AddTorrentOptions::default(),
        )
        .await
        .unwrap();
    tokio::time::timeout(Duration::from_secs(10), signal.notified())
        .await
        .expect("no completion signal");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_paused_as_soon_as_it_finishes_still_tells_the_tracker() {
    use crate::bencode::{encode_to_vec, Value};
    use crate::session::{AddTorrentOptions, AddTorrentResponse, ListenerOptions};
    use crate::session::{Session, SessionOptions};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let announce = format!("http://{}/announce", listener.local_addr().unwrap());
    let events = Arc::new(Mutex::new(Vec::new()));
    let seen = Arc::clone(&events);
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut request = Vec::new();
            let mut buf = [0u8; 2048];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut buf).await.unwrap_or(0);
                if read == 0 {
                    break;
                }
                request.extend_from_slice(&buf[..read]);
            }
            let request = String::from_utf8_lossy(&request);
            let event = ["started", "completed", "stopped"]
                .into_iter()
                .find(|event| request.contains(&format!("event={event}")));
            seen.lock().extend(event);
            let _ = socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 27\r\nConnection: close\r\n\r\nd8:intervali1800e5:peers0:e")
                .await;
        }
    });

    let payload = vec![7u8; 1024];
    let info = Value::Dict(vec![
        (b"length".to_vec(), Value::Int(1024)),
        (b"name".to_vec(), Value::Bytes(b"done.bin".to_vec())),
        (b"piece length".to_vec(), Value::Int(1024)),
        (
            b"pieces".to_vec(),
            Value::Bytes(crate::core::hash::sha1(&payload).as_bytes().to_vec()),
        ),
    ]);
    let plain = encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info.clone())]));
    let tracked = encode_to_vec(&Value::Dict(vec![
        (b"announce".to_vec(), Value::Bytes(announce.into_bytes())),
        (b"info".to_vec(), info),
    ]));
    let (seed_dir, leech_dir) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    std::fs::write(seed_dir.path().join("done.bin"), &payload).unwrap();
    let signal = Arc::new(tokio::sync::Notify::new());
    let opts = SessionOptions {
        disable_dht: true,
        disable_local_service_discovery: true,
        listen: Some(ListenerOptions {
            listen_addr: Some("127.0.0.1:0".parse().unwrap()),
            enable_upnp_port_forwarding: false,
            ..Default::default()
        }),
        ..Default::default()
    };
    let seed = Session::new_with_opts(seed_dir.path().to_path_buf(), opts.clone())
        .await
        .unwrap();
    let leech = Session::new_with_opts(
        leech_dir.path().to_path_buf(),
        SessionOptions {
            finished_signal: Some(Arc::clone(&signal)),
            ..opts
        },
    )
    .await
    .unwrap();
    let add = |session: Arc<Session>, bytes: Vec<u8>| async move {
        let meta = crate::parse_torrent(&bytes).unwrap();
        match session
            .add_from_meta(meta, AddTorrentOptions::default())
            .await
            .unwrap()
        {
            AddTorrentResponse::Added(_, handle) => handle,
            _ => panic!("expected Added"),
        }
    };
    let seeding = add(Arc::clone(&seed), plain).await;
    eventually("the seed to verify", || seeding.stats().finished).await;
    let handle = add(Arc::clone(&leech), tracked).await;
    eventually("the first announce", || events.lock().contains(&"started")).await;
    tokio::time::sleep(Duration::from_millis(100)).await;

    let seed_addr: SocketAddr = format!("127.0.0.1:{}", seed.listen_port()).parse().unwrap();
    leech.add_peer(handle.info_hash(), seed_addr).await.unwrap();
    tokio::time::timeout(Duration::from_secs(20), signal.notified())
        .await
        .expect("no completion signal");
    leech.pause(&handle).await.unwrap();
    eventually("the stop announce", || events.lock().contains(&"stopped")).await;

    assert_eq!(*events.lock(), ["started", "completed", "stopped"]);
    leech.shutdown().await;
    seed.shutdown().await;
}

#[tokio::test]
async fn finishing_reports_a_failed_flush_in_the_stats_for_good() {
    let tmp = tempfile::tempdir().unwrap();
    let (storage, _) = two_single_piece_files(tmp.path());
    let stats = Mutex::new(TorrentStats::initial(32, 0, vec![16, 16]));
    storage
        .write_at_owned(0, Bytes::from_static(&[1; 16]))
        .await
        .unwrap();
    assert_eq!(
        finish_if_complete(&storage, &stats, true, false).await,
        None
    );
    assert!(stats.lock().finished);
    assert!(!stats.lock().flush_failed);

    storage
        .write_at_owned(16, Bytes::from_static(&[2; 16]))
        .await
        .unwrap();
    let dir = tmp.path().to_path_buf();
    crate::storage::FAIL_SYNC_UNDER.lock().push(dir.clone());
    let error = finish_if_complete(&storage, &stats, true, false).await;
    crate::storage::FAIL_SYNC_UNDER
        .lock()
        .retain(|listed| *listed != dir);
    assert!(error.is_some());
    {
        let stats = stats.lock();
        assert!(!stats.finished);
        assert!(stats.flush_failed);
        assert_eq!(stats.error, error);
    }

    assert_eq!(
        finish_if_complete(&storage, &stats, true, false).await,
        None
    );
    assert!(stats.lock().finished);
    assert!(stats.lock().flush_failed);
}

async fn deselect_the_missing_file(
    failing_flush: bool,
) -> (
    tempfile::TempDir,
    FilesystemStorage,
    Mutex<TorrentStats>,
    Option<String>,
) {
    let tmp = tempfile::tempdir().unwrap();
    let (storage, lengths) = two_single_piece_files(tmp.path());
    storage
        .write_at_owned(0, Bytes::from_static(&[1; 16]))
        .await
        .unwrap();
    let mut pieces = PieceTracker::new(lengths);
    mark_verified_piece_local(&mut pieces, lengths.validate_piece(0).unwrap());
    let stats = Mutex::new(TorrentStats::initial(32, pieces.bytes_left(), vec![16, 16]));
    let dir = tmp.path().to_path_buf();
    if failing_flush {
        crate::storage::FAIL_SYNC_UNDER.lock().push(dir.clone());
    }
    let mut state = Pieces::new(lengths, storage.layout(), None, None);
    state.tracker = pieces;
    let Selected {
        only_files,
        applied,
        flush_error,
    } = select_files(&storage, Some(vec![0]), &mut state, &stats, false).await;
    crate::storage::FAIL_SYNC_UNDER
        .lock()
        .retain(|listed| *listed != dir);
    assert_eq!(only_files, Some(vec![0]));
    assert!(applied.is_ok());
    (tmp, storage, stats, flush_error)
}

#[tokio::test]
async fn deselecting_the_missing_files_reports_a_failed_flush_instead_of_finishing() {
    let (_tmp, _storage, stats, flushed) = deselect_the_missing_file(true).await;
    let stats = stats.lock();
    assert!(!stats.finished);
    let error = stats.error.clone().unwrap_or_default();
    assert!(error.contains("flush"), "{error}");
    assert_eq!(flushed, Some(error));
}

#[tokio::test]
async fn deselecting_the_missing_files_flushes_before_finishing() {
    let (tmp, storage, stats, flushed) = deselect_the_missing_file(false).await;
    assert_eq!(flushed, None);
    assert!(stats.lock().finished);
    assert_eq!(stats.lock().error, None);
    let dir = tmp.path().to_path_buf();
    crate::storage::FAIL_SYNC_UNDER.lock().push(dir.clone());
    let clean = storage.sync_written().await;
    crate::storage::FAIL_SYNC_UNDER
        .lock()
        .retain(|listed| *listed != dir);
    assert!(
        clean.is_ok(),
        "the selection finished with unflushed writes"
    );
}

const STAMPED_PIECE: usize = 1024;

async fn two_stamped_files(
    b_fill: Option<u8>,
    only_files: Option<Vec<usize>>,
) -> (
    tempfile::TempDir,
    Arc<crate::session::Session>,
    Arc<ManagedTorrent>,
    PathBuf,
    Vec<u8>,
) {
    use crate::bencode::{encode_to_vec, Value};
    use crate::session::{AddTorrentOptions, AddTorrentResponse, Session, SessionOptions};

    let file = |path: &[&str]| {
        Value::Dict(vec![
            (b"length".to_vec(), Value::Int(STAMPED_PIECE as i64)),
            (
                b"path".to_vec(),
                Value::List(
                    path.iter()
                        .map(|part| Value::Bytes(part.as_bytes().to_vec()))
                        .collect(),
                ),
            ),
        ])
    };
    let pieces: Vec<u8> = [3u8, 4]
        .iter()
        .flat_map(|fill| {
            crate::core::hash::sha1(&[*fill; STAMPED_PIECE])
                .as_bytes()
                .to_vec()
        })
        .collect();
    let info = Value::Dict(vec![
        (
            b"files".to_vec(),
            Value::List(vec![file(&["a"]), file(&["sub", "b"])]),
        ),
        (b"name".to_vec(), Value::Bytes(b"pair".to_vec())),
        (b"piece length".to_vec(), Value::Int(STAMPED_PIECE as i64)),
        (b"pieces".to_vec(), Value::Bytes(pieces)),
    ]);
    let bytes = encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]));
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("pair");
    std::fs::create_dir_all(root.join("sub")).unwrap();
    std::fs::write(root.join("a"), [3u8; STAMPED_PIECE]).unwrap();
    if let Some(fill) = b_fill {
        std::fs::write(root.join("sub").join("b"), [fill; STAMPED_PIECE]).unwrap();
    }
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
    let AddTorrentResponse::Added(_, handle) = session
        .add_from_meta(
            crate::parse_torrent(&bytes).unwrap(),
            AddTorrentOptions {
                only_files,
                ..Default::default()
            },
        )
        .await
        .unwrap()
    else {
        panic!("expected Added");
    };
    (tmp, session, handle, root, bytes)
}

fn stamp_on_disk(root: &Path, path: &[&str]) -> crate::create::FileStamp {
    let file = path
        .iter()
        .fold(root.to_path_buf(), |dir, part| dir.join(part));
    let meta = std::fs::metadata(file).unwrap();
    crate::create::FileStamp {
        path: path.iter().map(|part| part.to_string()).collect(),
        length: meta.len(),
        modified: meta.modified().unwrap(),
    }
}

async fn fake_leecher(
    handle: &ManagedTorrent,
    n: u8,
) -> (
    crate::peer::connection::PeerEventSink,
    mpsc::Receiver<PeerCommand>,
    mpsc::Receiver<Message>,
) {
    let (cmd_tx, cmd_rx) = mpsc::channel(64);
    let (piece_tx, piece_rx) = mpsc::channel(8);
    let (bind, bound) = oneshot::channel();
    handle
        .cmd_tx()
        .send(TorrentCommand::AddInboundPeer(
            crate::torrent::InboundPeer {
                addr: SocketAddr::from(([127, 0, 0, n], 40_000)),
                cmd_tx,
                piece_tx,
                bind,
                reserved: [0; 8],
                peer_id: Id20::new([n; 20]),
                io_abort: tokio::spawn(async {}).abort_handle(),
                encrypted: false,
                utp: false,
            },
        ))
        .await
        .unwrap();
    (bound.await.unwrap(), cmd_rx, piece_rx)
}

async fn unchoke_delay(commands: &mut mpsc::Receiver<PeerCommand>) -> Duration {
    let asked = tokio::time::Instant::now();
    tokio::time::timeout(Duration::from_secs(5), async {
        while !matches!(
            commands.recv().await.expect("peer dropped"),
            PeerCommand::Send(Message::Unchoke)
        ) {}
    })
    .await
    .expect("never unchoked");
    asked.elapsed()
}

#[tokio::test(start_paused = true)]
async fn paused_and_idle_seeding_torrents_tick_slowly() {
    let (_tmp, session, handle, _root, _) = two_stamped_files(Some(4), None).await;
    eventually("the payload to verify", || handle.stats().finished).await;
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(ticks_in(&handle, Duration::from_secs(20)).await <= 11);

    let (sink, _commands, _pieces) = fake_leecher(&handle, 2).await;
    assert!(ticks_in(&handle, Duration::from_secs(5)).await >= 9);
    let gone = PeerEvent::Disconnected {
        reason: "gone".into(),
    };
    assert!(sink.send(gone).await);
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(ticks_in(&handle, Duration::from_secs(20)).await <= 11);

    session.pause(&handle).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(ticks_in(&handle, Duration::from_secs(61)).await <= 3);

    session.unpause(&handle).await.unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!((8..=11).contains(&ticks_in(&handle, Duration::from_secs(20)).await));
    session.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_block_that_arrives_after_its_cancel_is_used() {
    let (_tmp, session, handle, _root, _) = two_stamped_files(None, None).await;
    let (sink, mut commands, _pieces) = fake_leecher(&handle, 2).await;
    for message in [
        Message::Bitfield(vec![0b1100_0000].into()),
        Message::Unchoke,
    ] {
        assert!(sink.send(PeerEvent::Message(message)).await);
    }
    let (index, begin, length) = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            if let Some(PeerCommand::Send(Message::Request {
                index,
                begin,
                length,
            })) = commands.recv().await
            {
                return (index, begin, length);
            }
        }
    })
    .await
    .expect("never asked");
    let data = vec![4u8; length as usize].into();
    for message in [Message::Choke, Message::Piece { index, begin, data }] {
        assert!(sink.send(PeerEvent::Message(message)).await);
    }
    eventually("the late block to finish the torrent", || {
        handle.stats().finished
    })
    .await;
    session.shutdown().await;
}

#[tokio::test(start_paused = true)]
async fn a_free_upload_slot_is_filled_without_waiting() {
    let (_tmp, session, handle, _root, _) = two_stamped_files(Some(4), None).await;
    eventually("the payload to verify", || handle.stats().finished).await;
    let mut leechers = Vec::new();
    for n in 2..8 {
        leechers.push(fake_leecher(&handle, n).await);
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    let interested = || PeerEvent::Message(Message::Interested);
    for (sink, commands, _) in &mut leechers[..4] {
        assert!(sink.send(interested()).await);
        assert_eq!(unchoke_delay(commands).await, Duration::ZERO);
    }
    for (sink, _, _) in &leechers[4..] {
        assert!(sink.send(interested()).await);
    }
    tokio::time::sleep(Duration::from_millis(1100)).await;

    let lost_interest = PeerEvent::Message(Message::NotInterested);
    assert!(leechers[0].0.send(lost_interest).await);
    assert_eq!(unchoke_delay(&mut leechers[4].1).await, Duration::ZERO);

    let gone = PeerEvent::Disconnected {
        reason: "gone".into(),
    };
    assert!(leechers[1].0.send(gone).await);
    assert_eq!(unchoke_delay(&mut leechers[5].1).await, Duration::ZERO);
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_complete_torrent_stamps_every_file() {
    let (_tmp, session, handle, root, _) = two_stamped_files(Some(4), None).await;
    eventually("the payload to verify", || handle.stats().finished).await;
    assert_eq!(
        handle.complete_file_stamps().await,
        Some(vec![
            stamp_on_disk(&root, &["a"]),
            stamp_on_disk(&root, &["sub", "b"]),
        ])
    );
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_short_or_missing_file_gets_no_stamps() {
    let (_tmp, session, handle, root, _) = two_stamped_files(Some(4), None).await;
    eventually("the payload to verify", || handle.stats().finished).await;
    assert!(handle.complete_file_stamps().await.is_some());

    let a = std::fs::OpenOptions::new()
        .write(true)
        .open(root.join("a"))
        .unwrap();
    a.set_len(STAMPED_PIECE as u64 - 1).unwrap();
    assert_eq!(handle.complete_file_stamps().await, None);
    a.set_len(STAMPED_PIECE as u64).unwrap();
    assert!(handle.complete_file_stamps().await.is_some());

    std::fs::remove_file(root.join("sub").join("b")).unwrap();
    assert_eq!(handle.complete_file_stamps().await, None);
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_partial_selection_gets_stamps_only_with_every_piece_present() {
    let (_tmp, session, handle, _root, _) = two_stamped_files(Some(0), Some(vec![0])).await;
    eventually("the selected file to verify", || handle.stats().finished).await;
    assert_eq!(handle.complete_file_stamps().await, None);
    session.shutdown().await;

    let (_tmp, session, handle, _root, _) = two_stamped_files(Some(4), Some(vec![0])).await;
    eventually("the selected file to verify", || handle.stats().finished).await;
    assert!(handle.complete_file_stamps().await.is_some());
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_flush_withholds_stamps_for_the_rest_of_the_run() {
    let (tmp, session, handle, _root, _) = two_stamped_files(Some(4), None).await;
    eventually("the payload to verify", || handle.stats().finished).await;
    assert!(handle.complete_file_stamps().await.is_some());

    let dir = tmp.path().to_path_buf();
    crate::storage::FAIL_SYNC_UNDER.lock().push(dir.clone());
    let paused = session.pause(&handle).await;
    crate::storage::FAIL_SYNC_UNDER
        .lock()
        .retain(|listed| *listed != dir);
    paused.unwrap();
    session.unpause(&handle).await.unwrap();
    eventually("the recheck to finish the torrent", || {
        let stats = handle.stats();
        stats.finished && stats.error.is_none()
    })
    .await;
    assert_eq!(handle.complete_file_stamps().await, None);
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn stamps_skip_the_recheck_only_while_the_files_keep_their_times() {
    use crate::session::{AddTorrentOptions, AddTorrentResponse};

    let (_tmp, session, handle, root, bytes) = two_stamped_files(Some(4), None).await;
    eventually("the payload to verify", || handle.stats().finished).await;
    let stamps = handle.complete_file_stamps().await.unwrap();
    session
        .delete(crate::TorrentIdOrHash::Id(handle.id), false)
        .await
        .unwrap();
    assert_eq!(handle.complete_file_stamps().await, None);

    let a = root.join("a");
    let stamped = stamps
        .iter()
        .find(|stamp| stamp.path == ["a"])
        .unwrap()
        .modified;
    std::fs::write(&a, [0u8; STAMPED_PIECE]).unwrap();
    let set_time = |time| {
        std::fs::File::options()
            .write(true)
            .open(&a)
            .unwrap()
            .set_modified(time)
            .unwrap()
    };
    let add = || {
        let meta = crate::parse_torrent(&bytes).unwrap();
        let session = Arc::clone(&session);
        let known_files = KnownFiles::Complete(stamps.clone());
        async move {
            match session
                .add_from_meta(
                    meta,
                    AddTorrentOptions {
                        known_files,
                        ..Default::default()
                    },
                )
                .await
                .unwrap()
            {
                AddTorrentResponse::Added(_, handle) => handle,
                _ => panic!("expected Added"),
            }
        }
    };

    set_time(stamped);
    let trusted = add().await;
    eventually("the stamped torrent to finish", || trusted.stats().finished).await;
    assert_eq!(trusted.stats().left_bytes, 0);
    session
        .delete(crate::TorrentIdOrHash::Id(trusted.id), false)
        .await
        .unwrap();

    set_time(stamped + Duration::from_secs(5));
    let rechecked = add().await;
    eventually("the recheck to settle", || {
        rechecked.stats().left_bytes == STAMPED_PIECE as u64
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stats = rechecked.stats();
    assert!(!stats.finished);
    assert_eq!(stats.left_bytes, STAMPED_PIECE as u64);
    session.shutdown().await;
}

async fn start_with_a_blocked_part_file(
    a_on_disk: bool,
) -> (
    tempfile::TempDir,
    Arc<crate::session::Session>,
    Arc<ManagedTorrent>,
    PathBuf,
    u64,
) {
    use crate::bencode::{encode_to_vec, Value};
    use crate::session::{AddTorrentOptions, AddTorrentResponse, Session, SessionOptions};

    const PIECE: usize = 1024;
    let a = vec![1u8; PIECE];
    let file = |path: &[&str]| {
        Value::Dict(vec![
            (b"length".to_vec(), Value::Int(PIECE as i64)),
            (
                b"path".to_vec(),
                Value::List(
                    path.iter()
                        .map(|part| Value::Bytes(part.as_bytes().to_vec()))
                        .collect(),
                ),
            ),
        ])
    };
    let pieces: Vec<u8> = [a.clone(), vec![2u8; PIECE]]
        .iter()
        .flat_map(|piece| crate::core::hash::sha1(piece).as_bytes().to_vec())
        .collect();
    let info = Value::Dict(vec![
        (
            b"files".to_vec(),
            Value::List(vec![file(&["a"]), file(&["sub", "b"])]),
        ),
        (b"name".to_vec(), Value::Bytes(b"multi".to_vec())),
        (b"piece length".to_vec(), Value::Int(PIECE as i64)),
        (b"pieces".to_vec(), Value::Bytes(pieces)),
    ]);
    let meta =
        crate::parse_torrent(&encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]))).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("multi");
    let parts = crate::storage::parts_dir_for(&root, &meta.info_hash.to_hex());
    std::fs::create_dir_all(&parts).unwrap();
    std::fs::write(parts.join("1"), b"").unwrap();
    std::fs::write(root.join("sub"), b"").unwrap();
    if a_on_disk {
        std::fs::write(root.join("a"), &a).unwrap();
    }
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
    let AddTorrentResponse::Added(_, handle) = session
        .add_from_meta(
            meta,
            AddTorrentOptions {
                only_files: Some(vec![0, 1]),
                ..Default::default()
            },
        )
        .await
        .unwrap()
    else {
        panic!("expected Added");
    };
    (tmp, session, handle, root, PIECE as u64)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_selection_failure_at_start_is_an_error_and_resume_retries() {
    let (_tmp, session, handle, root, piece) = start_with_a_blocked_part_file(false).await;
    eventually("the selection error", || handle.stats().error.is_some()).await;
    let stats = handle.stats();
    assert!(stats.storage_error);
    let error = stats.error.unwrap();
    let blocked = root.join("sub").join("b").display().to_string();
    assert!(error.contains(&blocked), "{error}");
    assert_eq!(stats.left_bytes, piece);

    std::fs::remove_file(root.join("sub")).unwrap();
    handle
        .upload_read_failures
        .store(MAX_READ_FAILURES, Ordering::Relaxed);
    session.pause(&handle).await.unwrap();
    session.unpause(&handle).await.unwrap();
    let stats = handle.stats();
    assert_eq!(stats.error, None);
    assert!(!stats.storage_error);
    assert_eq!(handle.upload_read_failures.load(Ordering::Relaxed), 0);
    assert_eq!(stats.left_bytes, 2 * piece);
    let parts = crate::storage::parts_dir_for(&root, &handle.info_hash().to_hex());
    assert!(!parts.join("1").exists());
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_selection_failure_never_finishes_the_reduced_selection() {
    let (_tmp, session, handle, root, piece) = start_with_a_blocked_part_file(true).await;
    eventually("the scan to find file a", || handle.stats().left_bytes == 0).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let stats = handle.stats();
    assert!(stats.error.is_some());
    assert!(!stats.finished);

    std::fs::remove_file(root.join("sub")).unwrap();
    session.pause(&handle).await.unwrap();
    session.unpause(&handle).await.unwrap();
    let stats = handle.stats();
    assert_eq!(stats.error, None);
    assert_eq!(stats.left_bytes, piece);
    assert!(!stats.finished);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(!handle.stats().finished);
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changing_the_selection_while_halted_recovers_on_resume() {
    let (_tmp, session, handle, _root, _) = start_with_a_blocked_part_file(true).await;
    eventually("the scan to find file a", || handle.stats().left_bytes == 0).await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    handle.set_only_files(Some(vec![0])).await.unwrap();
    let stats = handle.stats();
    assert!(stats.error.is_some());
    assert!(!stats.finished);

    session.pause(&handle).await.unwrap();
    session.unpause(&handle).await.unwrap();
    eventually("the resumed torrent to finish", || {
        let stats = handle.stats();
        stats.finished && stats.error.is_none()
    })
    .await;
    session.shutdown().await;
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn reprepare_of_complete_stamped_torrent_only_creates_empty_files() {
    use crate::storage::HOLD_PREPARE_UNDER;
    use std::os::unix::fs::PermissionsExt;

    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("f0");
    std::fs::write(&path, [3u8; 100]).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
    HOLD_PREPARE_UNDER.lock().push(tmp.path().to_path_buf());
    let session = quiet_session(tmp.path()).await;
    let opts = crate::session::AddTorrentOptions {
        only_files: Some(vec![0, 1]),
        known_files: KnownFiles::Complete(vec![crate::create::FileStamp {
            path: vec!["f0".into()],
            length: 100,
            modified: std::fs::metadata(&path).unwrap().modified().unwrap(),
        }]),
        ..Default::default()
    };
    let meta = files_torrent(&[&[3u8; 100], &[], &[]], 1024);
    let (_, handle) = add_flat(&session, meta, opts).await;
    eventually("the stamped piece to be marked local", || {
        handle.stats().progress_bytes == 100
    })
    .await;
    handle.set_only_files(None).await.unwrap();
    HOLD_PREPARE_UNDER.lock().retain(|dir| dir != tmp.path());

    eventually("re-prepare to finish", || {
        handle.stats().file_scan == FileScan::Done
    })
    .await;
    assert!(tmp.path().join("f1").exists());
    assert!(tmp.path().join("f2").exists());
    assert!(handle.stats().finished);
    assert_eq!(handle.stats().error, None);
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn untrusted_resume_with_initial_owned_files_blocks_preexisting_selection() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("f0"), [7u8; 1024]).unwrap();
    std::fs::write(tmp.path().join("f1"), [9u8; 1024]).unwrap();
    let session = quiet_session(tmp.path()).await;
    let meta = files_torrent(&[&[7u8; 1024], &[8u8; 1024]], 1024);
    let opts = crate::session::AddTorrentOptions {
        only_files: Some(vec![0]),
        allow_existing_files: false,
        initial_owned_files: vec![0],
        ..Default::default()
    };
    let (_, handle) = add_flat(&session, meta, opts).await;
    eventually("owned file 0 to resume", || {
        handle.stats().file_scan == FileScan::Done && handle.stats().finished
    })
    .await;
    assert_eq!(handle.stats().owned_files, vec![0]);

    assert!(handle.set_only_files(None).await.is_err());
    assert_eq!(handle.stats().owned_files, vec![0]);
    assert_eq!(std::fs::read(tmp.path().join("f1")).unwrap(), [9u8; 1024]);

    std::fs::remove_file(tmp.path().join("f1")).unwrap();
    handle.set_only_files(None).await.unwrap();
    assert_eq!(handle.stats().owned_files, vec![0, 1]);
    session.shutdown().await;
}
