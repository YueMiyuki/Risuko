use super::*;

#[test]
fn bulk_replies_stop_once_the_peer_queue_backs_up() {
    let (tx, _rx) = mpsc::channel::<PeerCommand>(64);
    for _ in 0..=MAX_QUEUED_BULK_REPLIES {
        assert!(!reply_queue_backed_up(&tx));
        tx.try_send(PeerCommand::Disconnect).unwrap();
    }
    assert!(reply_queue_backed_up(&tx));
}

fn upload_peer(fast: bool) -> (Peer, PieceTracker, Lengths, mpsc::Receiver<PeerCommand>) {
    let lengths = Lengths::new(4 * 64 * 1024, 64 * 1024).unwrap();
    let mut piece_tracker = PieceTracker::new(lengths);
    piece_tracker.set_local(lengths.validate_piece(0).unwrap(), true);
    let (tx, rx) = mpsc::channel(8192);
    let mut peer = Peer::connected(
        test_peer(52_200),
        tx,
        test_piece_lane(),
        1,
        4,
        8,
        true,
        fast,
        None,
    );
    peer.am_choking = false;
    (peer, piece_tracker, lengths, rx)
}

fn drain_rejects(rx: &mut mpsc::Receiver<PeerCommand>) -> usize {
    let mut rejects = 0;
    while let Ok(cmd) = rx.try_recv() {
        if matches!(cmd, PeerCommand::Send(Message::RejectRequest { .. })) {
            rejects += 1;
        }
    }
    rejects
}

#[test]
fn upload_requests_are_capped_by_count_as_well_as_bytes() {
    let (mut peer, pt, lengths, mut rx) = upload_peer(true);
    let sent = MAX_PENDING_UPLOAD_REQUESTS as u32 * 4;
    let held: Vec<_> = (0..sent)
        .filter_map(|begin| admit_upload_request(&mut peer, &pt, &lengths, (0, begin, 1)))
        .collect();
    assert_eq!(held.len(), MAX_PENDING_UPLOAD_REQUESTS);
    assert_eq!(
        peer.pending_uploads.lock().keys.len(),
        MAX_PENDING_UPLOAD_REQUESTS
    );
    assert_eq!(
        drain_rejects(&mut rx),
        sent as usize - MAX_PENDING_UPLOAD_REQUESTS
    );
}

#[test]
fn request_and_cancel_pairs_cannot_outrun_the_live_job_cap() {
    let (mut peer, pt, lengths, mut rx) = upload_peer(true);
    peer.am_choking = true;
    peer.sent_allowed_fast.insert(0);
    let sent = MAX_PENDING_UPLOAD_REQUESTS as u32 * 4;
    let mut held = Vec::new();
    for begin in 0..sent {
        let key = (0, begin, 1);
        if let Some((_, _, live)) = admit_upload_request(&mut peer, &pt, &lengths, key) {
            held.push(live);
        }
        cancel_upload_request(&mut peer, key);
    }
    assert_eq!(held.len(), MAX_PENDING_UPLOAD_REQUESTS);
    assert!(peer.pending_uploads.lock().keys.is_empty());
    assert_eq!(peer.pending_uploads.lock().live, held.len());
    assert_eq!(drain_rejects(&mut rx), sent as usize);
    drop(held);
    assert_eq!(peer.pending_uploads.lock().live, 0);
    assert!(admit_upload_request(&mut peer, &pt, &lengths, (0, 0, 1)).is_some());
}

#[tokio::test]
async fn a_reject_owed_while_every_upload_slot_is_busy_goes_out_on_the_next_flush() {
    let (mut peer, pt, lengths, _unused) = upload_peer(true);
    let (cmd_tx, mut rx) = mpsc::channel(1);
    peer.cmd_tx = cmd_tx;
    let held: Vec<_> = (0..MAX_PENDING_UPLOAD_REQUESTS as u32)
        .map(|begin| {
            admit_upload_request(&mut peer, &pt, &lengths, (0, begin, 1))
                .expect("slot")
                .2
        })
        .collect();
    assert!(peer.cmd_tx.try_send(PeerCommand::Disconnect).is_ok());
    assert!(cancel_upload_request(&mut peer, (0, 0, 1)));
    assert_eq!(peer.pending_uploads.lock().owed.len(), 1);
    assert!(matches!(rx.try_recv(), Ok(PeerCommand::Disconnect)));
    flush_owed_rejects(&peer);
    assert!(matches!(
        rx.try_recv(),
        Ok(PeerCommand::Send(Message::RejectRequest {
            index: 0,
            begin: 0,
            length: 1
        }))
    ));
    assert!(peer.pending_uploads.lock().owed.is_empty());
    drop(held);
}

#[tokio::test]
async fn deferred_cancel_rejects_hold_a_live_slot_and_are_still_delivered() {
    let (mut peer, pt, lengths, _unused) = upload_peer(true);
    let (cmd_tx, mut rx) = mpsc::channel(1);
    assert!(cmd_tx.try_send(PeerCommand::Disconnect).is_ok());
    peer.cmd_tx = cmd_tx;
    let mut admitted = 0;
    for begin in 0..MAX_PENDING_UPLOAD_REQUESTS as u32 * 4 {
        let key = (0, begin, 1);
        if admit_upload_request(&mut peer, &pt, &lengths, key).is_some() {
            admitted += 1;
        }
        cancel_upload_request(&mut peer, key);
    }
    assert_eq!(admitted, MAX_PENDING_UPLOAD_REQUESTS);
    assert_eq!(
        peer.pending_uploads.lock().live,
        MAX_PENDING_UPLOAD_REQUESTS
    );
    let mut received = 0;
    tokio::time::timeout(Duration::from_secs(5), async {
        while peer.pending_uploads.lock().live != 0 {
            rx.recv().await;
            received += 1;
        }
    })
    .await
    .expect("deferred rejects drain once the peer reads");
    while rx.try_recv().is_ok() {
        received += 1;
    }
    assert_eq!(received, 1 + MAX_PENDING_UPLOAD_REQUESTS);
}

#[test]
fn cancelled_upload_bytes_stay_charged_until_the_job_ends() {
    let (mut peer, pt, lengths, _rx) = upload_peer(true);
    let key = (0, 0, 64 * 1024);
    let mut held = Vec::new();
    for _ in 0..MAX_PENDING_UPLOAD_REQUESTS * 2 {
        let Some((_, _, live)) = admit_upload_request(&mut peer, &pt, &lengths, key) else {
            break;
        };
        held.push(live);
        cancel_upload_request(&mut peer, key);
    }
    assert_eq!(
        held.len() as u64 * u64::from(key.2),
        MAX_PENDING_UPLOAD_BYTES
    );
    assert_eq!(
        peer.pending_uploads.lock().live_bytes,
        MAX_PENDING_UPLOAD_BYTES
    );
    held.pop();
    assert!(admit_upload_request(&mut peer, &pt, &lengths, key).is_some());
}

#[test]
fn a_duplicate_of_a_pending_upload_request_is_ignored_not_rejected() {
    let (mut fast, pt, lengths, mut rx) = upload_peer(true);
    assert!(admit_upload_request(&mut fast, &pt, &lengths, (0, 0, 16384)).is_some());
    assert!(admit_upload_request(&mut fast, &pt, &lengths, (0, 0, 16384)).is_none());
    assert_eq!(drain_rejects(&mut rx), 0);
    assert_eq!(fast.pending_uploads.lock().keys.len(), 1);

    let (mut plain, pt, lengths, mut rx) = upload_peer(false);
    assert!(admit_upload_request(&mut plain, &pt, &lengths, (0, 0, 16384)).is_some());
    assert!(admit_upload_request(&mut plain, &pt, &lengths, (0, 0, 16384)).is_none());
    assert_eq!(drain_rejects(&mut rx), 0);
}

#[test]
fn choked_peer_gets_one_copy_of_each_allowed_fast_piece() {
    let (mut peer, pt, lengths, mut rx) = upload_peer(true);
    peer.am_choking = true;
    peer.sent_allowed_fast.insert(0);
    for chunk in 0..4u32 {
        let key = (0, chunk * 16384, 16384);
        assert!(admit_upload_request(&mut peer, &pt, &lengths, key).is_some());
        assert!(peer.pending_uploads.lock().remove(&key));
    }
    assert_eq!(drain_rejects(&mut rx), 0);
    assert!(admit_upload_request(&mut peer, &pt, &lengths, (0, 0, 16384)).is_none());
    assert_eq!(drain_rejects(&mut rx), 1);
    peer.am_choking = false;
    assert!(admit_upload_request(&mut peer, &pt, &lengths, (0, 0, 16384)).is_some());
}

#[test]
fn canceled_allowed_fast_request_gives_its_budget_back() {
    let (mut peer, pt, lengths, _rx) = upload_peer(true);
    peer.am_choking = true;
    peer.sent_allowed_fast.insert(0);
    let key = (0, 0, 65536);
    assert!(admit_upload_request(&mut peer, &pt, &lengths, key).is_some());
    assert!(cancel_upload_request(&mut peer, key));
    assert!(admit_upload_request(&mut peer, &pt, &lengths, key).is_some());
}

#[tokio::test]
async fn choke_rejects_survive_a_full_channel() {
    let (tx, mut rx) = mpsc::channel(1);
    tx.try_send(PeerCommand::Disconnect).unwrap();
    let peer = Peer::connected(
        test_peer(6881),
        tx,
        test_piece_lane(),
        1,
        1,
        1,
        false,
        true,
        None,
    );
    peer.pending_uploads.lock().insert((3, 0, 16384));
    drop_choked_uploads(&peer);
    assert!(matches!(rx.recv().await, Some(PeerCommand::Disconnect)));
    assert!(matches!(
        rx.recv().await,
        Some(PeerCommand::Send(Message::RejectRequest { index: 3, .. }))
    ));
}

async fn upload_fixture(
    piece: usize,
    payload: &[u8],
) -> (
    tempfile::TempDir,
    Arc<FilesystemStorage>,
    Arc<Mutex<PendingUploads>>,
    mpsc::Sender<Message>,
    mpsc::Receiver<Message>,
) {
    use crate::bencode::{encode_to_vec, Value};
    let info = Value::Dict(vec![
        (b"length".to_vec(), Value::Int(payload.len() as i64)),
        (b"name".to_vec(), Value::Bytes(b"f.bin".to_vec())),
        (b"piece length".to_vec(), Value::Int(piece as i64)),
        (
            b"pieces".to_vec(),
            Value::Bytes(vec![0; 20 * payload.len().div_ceil(piece)]),
        ),
    ]);
    let bytes = encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]));
    let meta = crate::core::metainfo::parse_torrent(&bytes).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let storage = Arc::new(FilesystemStorage::new(&meta.info, tmp.path()));
    storage.write_at(0, payload).await.unwrap();
    let (tx, rx) = mpsc::channel(64);
    (
        tmp,
        storage,
        Arc::new(Mutex::new(PendingUploads::default())),
        tx,
        rx,
    )
}

fn upload_job(
    storage: &Arc<FilesystemStorage>,
    pending: &Arc<Mutex<PendingUploads>>,
    tx: &mpsc::Sender<Message>,
    stats: &Arc<Mutex<TorrentStats>>,
    begin: u32,
    piece_len: u64,
) -> UploadJob {
    let key = (0, begin, 16384);
    pending.lock().insert(key);
    UploadJob {
        pending: pending.clone(),
        storage: storage.clone(),
        lane: tx.clone(),
        stats: stats.clone(),
        upload_tick: Arc::new(AtomicU64::new(0)),
        read_failures: Arc::new(AtomicU32::new(0)),
        peer_uploaded: Arc::new(AtomicU64::new(0)),
        peer_uploaded_total: Arc::new(AtomicU64::new(0)),
        limiter: Throttle::unlimited(),
        supports_fast: true,
        key,
        offset: u64::from(begin),
        extent: crate::read_cache::extent_for(0, piece_len, u64::from(begin), 16384),
        wanted: true,
        live: LiveUpload {
            pending: pending.clone(),
            bytes: 16384,
        },
    }
}

#[tokio::test]
async fn serving_a_whole_piece_costs_one_storage_read_per_window() {
    let piece = 256 * 1024;
    let payload: Vec<u8> = (0..piece).map(|i| (i % 251) as u8).collect();
    let (_tmp, storage, pending, tx, mut rx) = upload_fixture(piece, &payload).await;
    let stats = Arc::new(Mutex::new(TorrentStats::initial(piece as u64, 0, vec![])));
    for blk in 0..16u32 {
        let job = upload_job(&storage, &pending, &tx, &stats, blk * 16384, piece as u64);
        serve_upload(job).await;
        let Some(Message::Piece { begin, data, .. }) = rx.recv().await else {
            panic!("expected a piece");
        };
        assert_eq!(begin, blk * 16384);
        assert_eq!(&data[..], &payload[begin as usize..begin as usize + 16384]);
    }
    assert_eq!(
        storage.read_cache_loads(),
        piece as u64 / crate::read_cache::WINDOW
    );
    assert_eq!(stats.lock().uploaded_bytes, 16 * 16384);
}

#[tokio::test(start_paused = true)]
async fn tiny_piece_messages_are_charged_for_their_framing() {
    let piece = 64 * 1024;
    let payload = vec![7u8; piece];
    let (_tmp, storage, pending, tx, mut rx) = upload_fixture(piece, &payload).await;
    let stats = Arc::new(Mutex::new(TorrentStats::initial(piece as u64, 0, vec![])));
    let global = Arc::new(RateLimiter::new(100));
    let limiter = Throttle::new(global, Arc::new(RateLimiter::unlimited()));
    let started = tokio::time::Instant::now();
    let requests = 30u32;
    tokio::time::timeout(Duration::from_secs(120), async {
        for begin in 0..requests {
            let key = (0, begin, 1);
            pending.lock().insert(key);
            serve_upload(UploadJob {
                pending: pending.clone(),
                storage: storage.clone(),
                lane: tx.clone(),
                stats: stats.clone(),
                upload_tick: Arc::new(AtomicU64::new(0)),
                read_failures: Arc::new(AtomicU32::new(0)),
                peer_uploaded: Arc::new(AtomicU64::new(0)),
                peer_uploaded_total: Arc::new(AtomicU64::new(0)),
                limiter: limiter.clone(),
                supports_fast: true,
                key,
                offset: u64::from(begin),
                extent: None,
                wanted: true,
                live: LiveUpload {
                    pending: pending.clone(),
                    bytes: 1,
                },
            })
            .await;
            assert!(matches!(rx.recv().await, Some(Message::Piece { .. })));
        }
    })
    .await
    .expect("uploads did not finish");
    assert_eq!(stats.lock().uploaded_bytes, u64::from(requests));
    assert!(
        started.elapsed() >= Duration::from_secs(15),
        "{requests} one-byte pieces went through a 100 B/s cap in {:?}",
        started.elapsed()
    );
}

#[test]
fn piece_frames_are_charged_their_header_and_a_wire_floor() {
    assert_eq!(piece_frame_cost(1), MIN_PIECE_FRAME_COST);
    assert_eq!(piece_frame_cost(0), MIN_PIECE_FRAME_COST);
    assert_eq!(
        piece_frame_cost(MIN_PIECE_FRAME_COST),
        MIN_PIECE_FRAME_COST + PIECE_FRAME_OVERHEAD
    );
    assert_eq!(piece_frame_cost(16384), 16384 + PIECE_FRAME_OVERHEAD);
}

#[tokio::test(start_paused = true)]
async fn cancelled_requests_do_not_book_the_upload_limiter() {
    let piece = 512 * 1024;
    let payload = vec![7u8; piece];
    for lane_slots in [1, crate::peer::connection::PIECE_LANE_SLOTS] {
        let (_tmp, storage, pending, _tx, _rx) = upload_fixture(piece, &payload).await;
        let stats = Arc::new(Mutex::new(TorrentStats::initial(piece as u64, 0, vec![])));
        let one_block_a_second = Arc::new(RateLimiter::new(piece_frame_cost(16384) as u64));
        let limiter = Throttle::new(one_block_a_second, Arc::new(RateLimiter::unlimited()));
        let (tx, mut rx) = mpsc::channel(lane_slots);
        for block in 0..20u32 {
            let mut job = upload_job(&storage, &pending, &tx, &stats, block * 16384, piece as u64);
            job.limiter = limiter.clone();
            tokio::spawn(serve_upload(job));
            tokio::task::yield_now().await;
        }
        for block in 1..19u32 {
            pending.lock().remove(&(0, block * 16384, 16384));
        }

        let started = tokio::time::Instant::now();
        for expected in [0, 19 * 16384] {
            let Some(Message::Piece { begin, .. }) = rx.recv().await else {
                panic!("expected a piece");
            };
            assert_eq!(begin, expected);
        }
        assert!(
            started.elapsed() < Duration::from_secs(3),
            "{lane_slots} slots: {:?}",
            started.elapsed()
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_block_canceled_during_the_limiter_wait_pays_for_the_next_one() {
    let piece = 64 * 1024;
    let payload = vec![7u8; piece];
    let (_tmp, storage, pending, tx, mut rx) = upload_fixture(piece, &payload).await;
    let stats = Arc::new(Mutex::new(TorrentStats::initial(piece as u64, 0, vec![])));
    let cost = piece_frame_cost(16384);
    let slow = Arc::new(RateLimiter::new(cost as u64 / 10));
    slow.acquire(cost / 10).await;
    let limiter = Throttle::new(slow, Arc::new(RateLimiter::unlimited()));
    let mut first = upload_job(&storage, &pending, &tx, &stats, 0, piece as u64);
    first.limiter = limiter.clone();
    let started = tokio::time::Instant::now();
    tokio::spawn(serve_upload(first));
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert!(pending.lock().remove(&(0, 0, 16384)));
    for (block, by) in [(1, 12), (2, 22)] {
        let begin = block * 16384;
        let mut next = upload_job(&storage, &pending, &tx, &stats, begin, piece as u64);
        next.limiter = limiter.clone();
        tokio::spawn(serve_upload(next));
        let Some(Message::Piece { begin: sent, .. }) = rx.recv().await else {
            panic!("expected a piece");
        };
        let took = started.elapsed().as_secs();
        assert_eq!(sent, begin);
        assert!((by - 4..by).contains(&took), "block {block} took {took} s");
    }
}

#[tokio::test(start_paused = true)]
async fn a_peer_that_leaves_during_the_limiter_wait_is_not_credited() {
    let piece = 64 * 1024;
    let payload = vec![7u8; piece];
    let (_tmp, storage, pending, tx, rx) = upload_fixture(piece, &payload).await;
    let stats = Arc::new(Mutex::new(TorrentStats::initial(piece as u64, 0, vec![])));
    let mut job = upload_job(&storage, &pending, &tx, &stats, 0, piece as u64);
    let slow = Arc::new(RateLimiter::new(1024));
    job.limiter = Throttle::new(slow, Arc::new(RateLimiter::unlimited()));
    let tick = job.upload_tick.clone();
    let served = tokio::spawn(serve_upload(job));
    tokio::time::sleep(Duration::from_secs(1)).await;
    drop(rx);
    served.await.unwrap();

    assert_eq!(tick.load(Ordering::Relaxed), 0);
    assert_eq!(stats.lock().uploaded_bytes, 0);
    assert_eq!(storage.read_cache_loads(), 0);
    assert!(pending.lock().keys.is_empty());
}

#[tokio::test]
async fn cancelled_upload_is_not_sent_or_credited() {
    let piece = 64 * 1024;
    let payload = vec![7u8; piece];
    let (_tmp, storage, pending, tx, mut rx) = upload_fixture(piece, &payload).await;
    let stats = Arc::new(Mutex::new(TorrentStats::initial(piece as u64, 0, vec![])));
    let job = upload_job(&storage, &pending, &tx, &stats, 0, piece as u64);
    let tick = job.upload_tick.clone();
    assert!(pending.lock().remove(&job.key));
    serve_upload(job).await;
    assert!(rx.try_recv().is_err());
    assert_eq!(tick.load(Ordering::Relaxed), 0);
    assert_eq!(storage.read_cache_loads(), 0);
    assert_eq!(stats.lock().uploaded_bytes, 0);
}

#[tokio::test]
async fn cancelled_uploads_keep_their_slot_while_the_parked_job_lives() {
    let piece = 64 * 1024;
    let payload = vec![7u8; piece];
    let (_tmp, storage, _pending, _tx, _rx) = upload_fixture(piece, &payload).await;
    let lengths = Lengths::new(piece as u64, piece as u32).unwrap();
    let mut piece_tracker = PieceTracker::new(lengths);
    piece_tracker.set_local(lengths.validate_piece(0).unwrap(), true);
    let (cmd_tx, _cmd_rx) = mpsc::channel(8192);
    let addr = "127.0.0.1:52400".parse().unwrap();
    let mut peer = Peer::connected(addr, cmd_tx, test_piece_lane(), 1, 4, 8, true, true, None);
    peer.am_choking = false;
    let stats = Arc::new(Mutex::new(TorrentStats::initial(piece as u64, 0, vec![])));
    let (piece_tx, piece_rx) = mpsc::channel(1);
    assert!(piece_tx.try_send(Message::KeepAlive).is_ok());
    let mut admitted = 0;
    for begin in 0..MAX_PENDING_UPLOAD_REQUESTS as u32 * 4 {
        let key = (0, begin, 1);
        if let Some((offset, _, live)) =
            admit_upload_request(&mut peer, &piece_tracker, &lengths, key)
        {
            admitted += 1;
            tokio::spawn(serve_upload(UploadJob {
                pending: Arc::clone(&peer.pending_uploads),
                storage: storage.clone(),
                lane: piece_tx.clone(),
                stats: stats.clone(),
                upload_tick: Arc::new(AtomicU64::new(0)),
                read_failures: Arc::new(AtomicU32::new(0)),
                peer_uploaded: Arc::new(AtomicU64::new(0)),
                peer_uploaded_total: Arc::new(AtomicU64::new(0)),
                limiter: Throttle::unlimited(),
                supports_fast: true,
                key,
                offset: offset + u64::from(begin),
                extent: None,
                wanted: true,
                live,
            }));
            tokio::task::yield_now().await;
        }
        cancel_upload_request(&mut peer, key);
    }
    assert_eq!(admitted, MAX_PENDING_UPLOAD_REQUESTS);
    assert_eq!(
        peer.pending_uploads.lock().live,
        MAX_PENDING_UPLOAD_REQUESTS
    );
    drop(piece_rx);
    tokio::time::timeout(Duration::from_secs(5), async {
        while peer.pending_uploads.lock().live != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("parked jobs end once the lane closes");
    assert_eq!(peer.pending_uploads.lock().live_bytes, 0);
}

#[test]
fn three_failed_reads_of_wanted_data_in_a_row_are_a_storage_error() {
    let stats = Mutex::new(TorrentStats::initial(10, 0, vec![10]));
    let failures = AtomicU32::new(0);
    let gone = StorageError::Io(std::io::Error::other("gone"));
    for _ in 1..MAX_READ_FAILURES {
        record_upload_read(Err(&gone), true, &failures, &stats);
    }
    assert_eq!(stats.lock().error, None);
    record_upload_read(Ok(()), true, &failures, &stats);
    assert_eq!(failures.load(Ordering::Relaxed), 0);
    for _ in 1..MAX_READ_FAILURES {
        record_upload_read(Err(&gone), true, &failures, &stats);
    }
    assert_eq!(stats.lock().error, None);
    record_upload_read(Err(&gone), true, &failures, &stats);
    let stats = stats.lock().clone();
    assert!(stats.storage_error);
    let error = stats.error.unwrap();
    assert!(error.starts_with("Disk read failed:"), "{error}");
    assert!(error.contains("gone"), "{error}");
}

#[test]
fn a_halt_pause_is_due_after_a_write_halt_or_three_failed_reads() {
    assert!(!halt_pause_is_due(false, false, 0));
    assert!(!halt_pause_is_due(false, false, MAX_READ_FAILURES - 1));
    assert!(halt_pause_is_due(false, false, MAX_READ_FAILURES));
    assert!(halt_pause_is_due(false, true, 0));
    assert!(!halt_pause_is_due(true, true, MAX_READ_FAILURES));
}

#[test]
fn a_failed_read_keeps_an_error_that_is_already_shown() {
    let stats = Mutex::new(TorrentStats::initial(10, 0, vec![10]));
    stats
        .lock()
        .set_error("Disk write failed: full".into(), true);
    let failures = AtomicU32::new(MAX_READ_FAILURES);
    let gone = StorageError::Io(std::io::Error::other("gone"));
    record_upload_read(Err(&gone), true, &failures, &stats);
    assert_eq!(
        stats.lock().error.as_deref(),
        Some("Disk write failed: full")
    );
}

#[test]
fn reads_of_unwanted_data_neither_count_nor_reset() {
    let stats = Mutex::new(TorrentStats::initial(10, 0, vec![10]));
    let failures = AtomicU32::new(MAX_READ_FAILURES - 1);
    let gone = StorageError::Io(std::io::Error::other("gone"));
    for _ in 0..MAX_READ_FAILURES {
        record_upload_read(Err(&gone), false, &failures, &stats);
    }
    record_upload_read(Ok(()), false, &failures, &stats);
    assert_eq!(failures.load(Ordering::Relaxed), MAX_READ_FAILURES - 1);
    assert_eq!(stats.lock().error, None);
    record_upload_read(Err(&gone), true, &failures, &stats);
    assert!(stats.lock().storage_error);
}

const SPLIT_PIECE: usize = 256 * 1024;

async fn two_file_upload_storage(
    with_payload: bool,
) -> (tempfile::TempDir, Arc<FilesystemStorage>, Vec<u8>) {
    use crate::bencode::{encode_to_vec, Value};
    let file = |len: usize, name: &[u8]| {
        Value::Dict(vec![
            (b"length".to_vec(), Value::Int(len as i64)),
            (
                b"path".to_vec(),
                Value::List(vec![Value::Bytes(name.to_vec())]),
            ),
        ])
    };
    let info = Value::Dict(vec![
        (
            b"files".to_vec(),
            Value::List(vec![file(SPLIT_PIECE, b"a.bin"), file(16384, b"b.bin")]),
        ),
        (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
        (b"piece length".to_vec(), Value::Int(SPLIT_PIECE as i64)),
        (b"pieces".to_vec(), Value::Bytes(vec![0; 40])),
    ]);
    let bytes = encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]));
    let meta = crate::core::metainfo::parse_torrent(&bytes).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let storage = Arc::new(
        FilesystemStorage::new(&meta.info, &root)
            .with_parts_dir(crate::storage::parts_dir_for(&root, "abcd")),
    );
    let payload: Vec<u8> = (0..SPLIT_PIECE).map(|i| (i % 251) as u8).collect();
    if with_payload {
        storage.write_at(0, &payload).await.unwrap();
    }
    let only_a: HashSet<usize> = [0].into_iter().collect();
    storage.set_selection(Some(&only_a)).await;
    (tmp, storage, payload)
}

async fn hold_storage_io(
    storage: &Arc<FilesystemStorage>,
) -> (
    crate::storage::WriteHold,
    tokio::task::JoinHandle<Result<(), StorageError>>,
) {
    let hold = storage.hold_next_write();
    let promotion = tokio::spawn({
        let storage = Arc::clone(storage);
        async move { storage.promote_file(1).await }
    });
    hold.reached.notified().await;
    (hold, promotion)
}

fn spawn_window_uploads(
    storage: &Arc<FilesystemStorage>,
    stats: &Arc<Mutex<TorrentStats>>,
    failures: &Arc<AtomicU32>,
    tx: &mpsc::Sender<Message>,
    wanted: bool,
) -> Vec<tokio::task::JoinHandle<()>> {
    let pending = Arc::new(Mutex::new(PendingUploads::default()));
    [0, 16384, 32768]
        .into_iter()
        .map(|begin| {
            let mut job = upload_job(storage, &pending, tx, stats, begin, SPLIT_PIECE as u64);
            job.read_failures = Arc::clone(failures);
            job.wanted = wanted;
            tokio::spawn(serve_upload(job))
        })
        .collect()
}

#[tokio::test]
async fn a_block_whose_shared_read_was_invalidated_is_read_again_and_served() {
    let (_tmp, storage, payload) = two_file_upload_storage(true).await;
    let (hold, promotion) = hold_storage_io(&storage).await;
    let stats = Arc::new(Mutex::new(TorrentStats::initial(
        SPLIT_PIECE as u64,
        0,
        vec![],
    )));
    let failures = Arc::new(AtomicU32::new(MAX_READ_FAILURES - 1));
    let (tx, mut rx) = mpsc::channel(64);
    let uploads = spawn_window_uploads(&storage, &stats, &failures, &tx, true);
    settle().await;
    storage.invalidate_read_cache();
    settle().await;
    hold.release.notify_one();
    promotion.await.unwrap().unwrap();
    for upload in uploads {
        upload.await.unwrap();
    }
    let mut served = Vec::new();
    while let Ok(message) = rx.try_recv() {
        let Message::Piece { begin, data, .. } = message else {
            panic!("expected a piece, got {message:?}");
        };
        assert_eq!(&data[..], &payload[begin as usize..begin as usize + 16384]);
        served.push(begin);
    }
    served.sort_unstable();
    assert_eq!(served, [0, 16384, 32768]);
    assert_eq!(storage.read_cache_loads(), 1);
    assert_eq!(failures.load(Ordering::Relaxed), 0);
    assert_eq!(stats.lock().error, None);
}

#[tokio::test]
async fn three_failed_reads_of_a_missing_file_set_a_storage_error_with_its_cause() {
    let (_tmp, storage, _) = two_file_upload_storage(false).await;
    let (hold, promotion) = hold_storage_io(&storage).await;
    let stats = Arc::new(Mutex::new(TorrentStats::initial(
        SPLIT_PIECE as u64,
        0,
        vec![],
    )));
    let failures = Arc::new(AtomicU32::new(0));
    let (tx, mut rx) = mpsc::channel(64);
    let uploads = spawn_window_uploads(&storage, &stats, &failures, &tx, true);
    settle().await;
    hold.release.notify_one();
    promotion.await.unwrap().unwrap();
    for upload in uploads {
        upload.await.unwrap();
    }
    let mut rejected = Vec::new();
    while let Ok(message) = rx.try_recv() {
        let Message::RejectRequest { begin, .. } = message else {
            panic!("expected a reject, got {message:?}");
        };
        rejected.push(begin);
    }
    rejected.sort_unstable();
    assert_eq!(rejected, [0, 16384, 32768]);
    assert_eq!(storage.read_cache_loads(), 1);
    assert_eq!(failures.load(Ordering::Relaxed), MAX_READ_FAILURES);
    let cause = storage.read_owned(0, 16384).await.unwrap_err();
    let stats = stats.lock().clone();
    assert!(stats.storage_error);
    assert_eq!(stats.error, Some(format!("Disk read failed: {cause}")));
}

#[tokio::test]
async fn a_failed_read_leaves_only_its_own_file_in_doubt() {
    let (tmp, storage, _) = two_file_upload_storage(true).await;
    let second = [7; 16384];
    storage.write_at(SPLIT_PIECE as u64, &second).await.unwrap();
    let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
    let (tx, _rx) = mpsc::channel(64);
    let path = storage.layout().files()[0].path.clone();
    let moved = tmp.path().join("moved");
    for (is_gone, doubtful) in [(false, vec![]), (true, vec![0])] {
        storage.close_handles().await.unwrap();
        if is_gone {
            std::fs::rename(&path, &moved).unwrap();
        }
        let pending = Arc::new(Mutex::new(PendingUploads::default()));
        let mut job = upload_job(&storage, &pending, &tx, &stats, 0, SPLIT_PIECE as u64);
        job.extent = None;
        serve_upload(job).await;
        if is_gone {
            std::fs::rename(&moved, &path).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        let needed = vec![SPLIT_PIECE as u64, second.len() as u64];
        let settled = storage.settled_disk_state(needed, deadline).await;
        assert_eq!(settled.unwrap().1, doubtful);
    }
}

#[tokio::test]
async fn failed_reads_of_unwanted_data_are_rejected_without_an_error() {
    let (_tmp, storage, _) = two_file_upload_storage(false).await;
    let stats = Arc::new(Mutex::new(TorrentStats::initial(
        SPLIT_PIECE as u64,
        0,
        vec![],
    )));
    let failures = Arc::new(AtomicU32::new(MAX_READ_FAILURES - 1));
    let (tx, mut rx) = mpsc::channel(64);
    for upload in spawn_window_uploads(&storage, &stats, &failures, &tx, false) {
        upload.await.unwrap();
    }
    for _ in 0..3 {
        assert!(matches!(rx.try_recv(), Ok(Message::RejectRequest { .. })));
    }
    assert!(rx.try_recv().is_err());
    assert_eq!(failures.load(Ordering::Relaxed), MAX_READ_FAILURES - 1);
    assert_eq!(stats.lock().error, None);
}

#[tokio::test(start_paused = true)]
async fn serve_upload_stops_immediately_on_closed_lane_and_limits_slice_debt() {
    let piece = 128 * 1024;
    let payload = vec![7u8; piece];
    let (_tmp, storage, pending, tx, rx) = upload_fixture(piece, &payload).await;
    let stats = Arc::new(Mutex::new(TorrentStats::initial(piece as u64, 0, vec![])));
    let slow = Arc::new(RateLimiter::new(1024));
    slow.acquire(2048).await;
    let limiter = Throttle::new(slow.clone(), Arc::new(RateLimiter::unlimited()));
    let key = (0, 0, piece as u32);
    pending.lock().insert(key);
    let job = UploadJob {
        pending: pending.clone(),
        storage: storage.clone(),
        lane: tx,
        stats: stats.clone(),
        upload_tick: Arc::new(AtomicU64::new(0)),
        read_failures: Arc::new(AtomicU32::new(0)),
        peer_uploaded: Arc::new(AtomicU64::new(0)),
        peer_uploaded_total: Arc::new(AtomicU64::new(0)),
        limiter: limiter.clone(),
        supports_fast: true,
        key,
        offset: 0,
        extent: None,
        wanted: true,
        live: LiveUpload {
            pending: pending.clone(),
            bytes: piece as u64,
        },
    };
    let served = tokio::spawn(serve_upload(job));
    tokio::time::sleep(Duration::from_millis(100)).await;
    let before_close = tokio::time::Instant::now();
    drop(rx);
    served.await.unwrap();
    assert!(before_close.elapsed() < Duration::from_millis(50));
    assert_eq!(pending.lock().paid, 0);

    let before_other = tokio::time::Instant::now();
    slow.acquire(1024).await;
    assert!(
        before_other.elapsed() < Duration::from_secs(20),
        "closed peer charged {:?}",
        before_other.elapsed()
    );
}

#[tokio::test(start_paused = true)]
async fn serve_upload_canceled_mid_multislice_credits_only_acquired_slices() {
    let piece = 64 * 1024;
    let payload = vec![7u8; piece];
    let (_tmp, storage, pending, tx, _rx) = upload_fixture(piece, &payload).await;
    let stats = Arc::new(Mutex::new(TorrentStats::initial(piece as u64, 0, vec![])));
    let cap = 16 * 1024;
    let slow = Arc::new(RateLimiter::new(cap as u64));
    slow.acquire(2 * cap).await;
    let limiter = Throttle::new(slow, Arc::new(RateLimiter::unlimited()));
    assert_eq!(limiter.quantum(), cap);
    let key = (0, 0, piece as u32);
    pending.lock().insert(key);
    let job = UploadJob {
        pending: pending.clone(),
        storage: storage.clone(),
        lane: tx,
        stats: stats.clone(),
        upload_tick: Arc::new(AtomicU64::new(0)),
        read_failures: Arc::new(AtomicU32::new(0)),
        peer_uploaded: Arc::new(AtomicU64::new(0)),
        peer_uploaded_total: Arc::new(AtomicU64::new(0)),
        limiter,
        supports_fast: true,
        key,
        offset: 0,
        extent: None,
        wanted: true,
        live: LiveUpload {
            pending: pending.clone(),
            bytes: piece as u64,
        },
    };
    let started = tokio::time::Instant::now();
    let served = tokio::spawn(serve_upload(job));
    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(pending.lock().remove(&key));
    served.await.unwrap();
    assert_eq!(pending.lock().paid, 2 * cap);
    assert!(started.elapsed() < Duration::from_millis(2500));
}
