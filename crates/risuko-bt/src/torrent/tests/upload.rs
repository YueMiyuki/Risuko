use super::*;

const BLOCK: u32 = 16 * 1024;
const SPLIT_PIECE: usize = 256 * 1024;

fn upload_peer(fast: bool) -> (Peer, PieceTracker, Lengths, mpsc::Receiver<PeerCommand>) {
    let lengths = Lengths::new(4 * 64 * 1024, 64 * 1024).unwrap();
    let mut tracker = PieceTracker::new(lengths);
    tracker.set_local(lengths.validate_piece(0).unwrap(), true);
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
    (peer, tracker, lengths, rx)
}

fn count_rejects(rx: &mut mpsc::Receiver<PeerCommand>) -> usize {
    let commands = std::iter::from_fn(|| rx.try_recv().ok());
    commands
        .filter(|cmd| matches!(cmd, PeerCommand::Send(Message::RejectRequest { .. })))
        .count()
}

fn payload(len: usize) -> Vec<u8> {
    (0..len).map(|i| (i % 251) as u8).collect()
}

fn info(files: &[(&str, usize)], piece: usize) -> crate::core::TorrentMeta {
    use crate::bencode::{encode_to_vec, Value};
    let total: usize = files.iter().map(|(_, len)| len).sum();
    let file = |(name, len): &(&str, usize)| {
        let path = Value::List(vec![Value::Bytes(name.as_bytes().to_vec())]);
        Value::Dict(vec![
            (b"length".to_vec(), Value::Int(*len as i64)),
            (b"path".to_vec(), path),
        ])
    };
    let info = Value::Dict(vec![
        (
            b"files".to_vec(),
            Value::List(files.iter().map(file).collect()),
        ),
        (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
        (b"piece length".to_vec(), Value::Int(piece as i64)),
        (
            b"pieces".to_vec(),
            Value::Bytes(vec![0; 20 * total.div_ceil(piece)]),
        ),
    ]);
    let bytes = encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]));
    crate::core::metainfo::parse_torrent(&bytes).unwrap()
}

async fn stored(data: &[u8]) -> (tempfile::TempDir, Arc<FilesystemStorage>) {
    let tmp = tempfile::tempdir().unwrap();
    let meta = info(&[("f.bin", data.len())], data.len());
    let storage = FilesystemStorage::new(&meta.info, tmp.path());
    storage.write_at(0, data).await.unwrap();
    (tmp, Arc::new(storage))
}

struct Rig {
    uploads: Arc<Uploads>,
    stats: Arc<Mutex<TorrentStats>>,
    sent: Arc<AtomicU64>,
    failures: Arc<AtomicU32>,
    rx: mpsc::Receiver<Message>,
    task: tokio::task::JoinHandle<()>,
}

impl Rig {
    fn new(storage: &Arc<FilesystemStorage>, limiter: Throttle) -> Self {
        let (lane, rx) = mpsc::channel(crate::peer::connection::PIECE_LANE_SLOTS);
        let uploads = Arc::new(Uploads::new(true));
        let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
        let (sent, failures) = <(Arc<AtomicU64>, Arc<AtomicU32>)>::default();
        let uploader = Uploader {
            uploads: Arc::clone(&uploads),
            storage: Arc::clone(storage),
            lane,
            limiter,
            stats: Arc::clone(&stats),
            upload_tick: Arc::default(),
            peer_uploaded: Arc::clone(&sent),
            read_failures: Arc::clone(&failures),
        };
        Self {
            uploads,
            stats,
            sent,
            failures,
            rx,
            task: tokio::spawn(uploader.run()),
        }
    }

    fn ask(&self, begin: u32, length: u32) {
        let (start, size) = (u64::from(begin), u64::from(length));
        self.uploads.add(Order {
            block: (0, begin, length),
            offset: start,
            extent: crate::read_cache::extent_for(0, SPLIT_PIECE as u64, start, size),
            is_wanted: true,
        });
    }

    fn cancel(&self, begin: u32, length: u32) {
        assert!(self.uploads.withdraw(|b| b == (0, begin, length)));
    }

    async fn piece(&mut self) -> (u32, Bytes) {
        match self.rx.recv().await {
            Some(Message::Piece { begin, data, .. }) => (begin, data),
            other => panic!("expected a piece, got {other:?}"),
        }
    }

    async fn rejected(&mut self) -> u32 {
        match self.rx.recv().await {
            Some(Message::RejectRequest { begin, .. }) => begin,
            other => panic!("expected a reject, got {other:?}"),
        }
    }
}

fn limited(bytes_per_second: usize) -> (Arc<RateLimiter>, Throttle) {
    let slow = Arc::new(RateLimiter::new(bytes_per_second as u64));
    let throttle = Throttle::new(Arc::clone(&slow), Arc::new(RateLimiter::unlimited()));
    (slow, throttle)
}

#[test]
fn bulk_replies_stop_once_the_peer_queue_backs_up() {
    let (tx, _rx) = mpsc::channel::<PeerCommand>(64);
    for _ in 0..=MAX_QUEUED_BULK_REPLIES {
        assert!(!reply_queue_backed_up(&tx));
        tx.try_send(PeerCommand::Disconnect).unwrap();
    }
    assert!(reply_queue_backed_up(&tx));
}

#[test]
fn a_peer_can_be_owed_only_so_many_answers() {
    let (mut peer, tracker, lengths, mut rx) = upload_peer(true);
    let asked = MAX_OWED_UPLOADS as u32 * 4;
    for begin in 0..asked {
        if let Some(order) = admit_upload(&mut peer, &tracker, &lengths, (0, begin, 1)) {
            peer.uploads.add(order);
        }
    }
    assert_eq!(peer.uploads.len(), MAX_OWED_UPLOADS);
    assert_eq!(count_rejects(&mut rx), asked as usize - MAX_OWED_UPLOADS);
    for begin in 0..asked {
        cancel_upload(&mut peer, (0, begin, 1));
    }
    assert_eq!(peer.uploads.len(), MAX_OWED_UPLOADS);
    assert!(admit_upload(&mut peer, &tracker, &lengths, (0, 0, 1)).is_none());
}

#[test]
fn a_repeated_request_is_ignored_not_rejected() {
    for fast in [true, false] {
        let (mut peer, tracker, lengths, mut rx) = upload_peer(fast);
        let block = (0, 0, BLOCK);
        let order = admit_upload(&mut peer, &tracker, &lengths, block).unwrap();
        assert!(peer.uploads.add(order));
        assert!(admit_upload(&mut peer, &tracker, &lengths, block).is_none());
        assert_eq!(count_rejects(&mut rx), 0);
    }
}

#[test]
fn a_choked_peer_gets_one_copy_of_each_allowed_fast_piece() {
    let (mut peer, tracker, lengths, mut rx) = upload_peer(true);
    peer.am_choking = true;
    peer.sent_allowed_fast.insert(0);
    let whole = (0, 0, 4 * BLOCK);
    let order = admit_upload(&mut peer, &tracker, &lengths, whole).unwrap();
    peer.uploads.add(order);
    cancel_upload(&mut peer, whole);
    for chunk in 0..4 {
        let block = (0, chunk * BLOCK, BLOCK);
        assert!(admit_upload(&mut peer, &tracker, &lengths, block).is_some());
    }
    assert_eq!(count_rejects(&mut rx), 0);
    assert!(admit_upload(&mut peer, &tracker, &lengths, (0, 0, BLOCK)).is_none());
    assert_eq!(count_rejects(&mut rx), 1);
    peer.am_choking = false;
    assert!(admit_upload(&mut peer, &tracker, &lengths, (0, 0, BLOCK)).is_some());
}

#[test]
fn a_choke_turns_what_is_not_allowed_fast_into_rejects() {
    let (mut peer, ..) = upload_peer(true);
    peer.sent_allowed_fast.insert(1);
    for index in 0..3 {
        peer.uploads.add(Order {
            block: (index, 0, BLOCK),
            offset: 0,
            extent: None,
            is_wanted: true,
        });
    }
    drop_choked_uploads(&peer);
    let mut answers = Vec::new();
    for _ in 0..3 {
        answers.push(
            match futures_util::FutureExt::now_or_never(peer.uploads.next()) {
                Some(Next::Reject(block)) => (false, block.0),
                Some(Next::Order(order)) => {
                    assert!(peer.uploads.finish(order.block));
                    (true, order.block.0)
                }
                None => panic!("nothing is owed"),
            },
        );
    }
    assert_eq!(answers, [(false, 0), (false, 2), (true, 1)]);
}

#[tokio::test]
async fn a_piece_is_served_in_order_with_one_read_per_window() {
    let data = payload(SPLIT_PIECE);
    let (_tmp, storage) = stored(&data).await;
    let mut rig = Rig::new(&storage, Throttle::unlimited());
    for chunk in 0..16 {
        rig.ask(chunk * BLOCK, BLOCK);
    }
    for chunk in 0..16 {
        let (begin, block) = rig.piece().await;
        assert_eq!(begin, chunk * BLOCK);
        assert_eq!(block[..], data[begin as usize..][..BLOCK as usize]);
    }
    let windows = SPLIT_PIECE as u64 / crate::read_cache::WINDOW;
    assert_eq!(storage.read_cache_loads(), windows);
    assert_eq!(rig.stats.lock().uploaded_bytes, SPLIT_PIECE as u64);
    assert_eq!(rig.sent.load(Ordering::Relaxed), SPLIT_PIECE as u64);
}

#[test]
fn piece_frames_are_charged_their_header_and_a_wire_floor() {
    assert_eq!(piece_frame_cost(0), MIN_PIECE_FRAME_COST);
    assert_eq!(piece_frame_cost(1), MIN_PIECE_FRAME_COST);
    assert_eq!(piece_frame_cost(16384), 16384 + PIECE_FRAME_OVERHEAD);
}

#[tokio::test(start_paused = true)]
async fn withdrawn_blocks_use_no_upload_budget() {
    let (_tmp, storage) = stored(&payload(SPLIT_PIECE)).await;
    let (_, one_block_a_second) = limited(piece_frame_cost(BLOCK as usize));
    let mut rig = Rig::new(&storage, one_block_a_second);
    for chunk in 0..16 {
        rig.ask(chunk * BLOCK, BLOCK);
    }
    for chunk in 1..15 {
        rig.cancel(chunk * BLOCK, BLOCK);
    }
    let started = tokio::time::Instant::now();
    for chunk in 1..15 {
        assert_eq!(rig.rejected().await, chunk * BLOCK);
    }
    assert_eq!(rig.piece().await.0, 0);
    assert_eq!(rig.piece().await.0, 15 * BLOCK);
    assert!(started.elapsed() < Duration::from_secs(3));
}

#[tokio::test(start_paused = true)]
async fn a_block_withdrawn_during_the_limiter_wait_pays_for_the_next_one() {
    let (_tmp, storage) = stored(&payload(SPLIT_PIECE)).await;
    let cost = piece_frame_cost(BLOCK as usize);
    let (slow, ten_seconds_a_block) = limited(cost / 10);
    slow.acquire(cost / 10).await;
    let mut rig = Rig::new(&storage, ten_seconds_a_block);
    let started = tokio::time::Instant::now();
    rig.ask(0, BLOCK);
    tokio::time::sleep(Duration::from_secs(8)).await;
    rig.cancel(0, BLOCK);
    rig.ask(BLOCK, BLOCK);
    rig.ask(2 * BLOCK, BLOCK);
    assert_eq!(rig.rejected().await, 0);
    for (chunk, by) in [(1, 12), (2, 22)] {
        assert_eq!(rig.piece().await.0, chunk * BLOCK);
        let took = started.elapsed().as_secs();
        assert!((by - 4..by).contains(&took), "block {chunk} took {took} s");
    }
}

#[tokio::test(start_paused = true)]
async fn a_peer_that_leaves_during_the_limiter_wait_is_not_credited() {
    let (_tmp, storage) = stored(&payload(SPLIT_PIECE)).await;
    let (slow, limiter) = limited(1024);
    let rig = Rig::new(&storage, limiter);
    rig.ask(0, 8 * BLOCK);
    tokio::time::sleep(Duration::from_secs(1)).await;
    drop(rig.rx);
    let left = tokio::time::Instant::now();
    rig.task.await.unwrap();
    assert!(left.elapsed() < Duration::from_millis(50));
    assert_eq!(rig.sent.load(Ordering::Relaxed), 0);
    assert_eq!(rig.stats.lock().uploaded_bytes, 0);
    assert_eq!(storage.read_cache_loads(), 0);
    slow.acquire(1024).await;
    assert!(left.elapsed() < Duration::from_secs(20));
}

#[test]
fn three_failed_reads_of_wanted_data_in_a_row_are_a_storage_error() {
    let stats = Mutex::new(TorrentStats::initial(10, 0, vec![10]));
    let failures = AtomicU32::new(0);
    let gone = StorageError::Io(std::io::Error::other("gone"));
    for _ in 1..MAX_READ_FAILURES {
        record_upload_read(Err(&gone), true, &failures, &stats);
    }
    record_upload_read(Ok(()), true, &failures, &stats);
    assert_eq!(failures.load(Ordering::Relaxed), 0);
    for _ in 1..MAX_READ_FAILURES {
        record_upload_read(Err(&gone), true, &failures, &stats);
    }
    for _ in 0..MAX_READ_FAILURES {
        record_upload_read(Err(&gone), false, &failures, &stats);
    }
    record_upload_read(Ok(()), false, &failures, &stats);
    assert_eq!(stats.lock().error, None);
    record_upload_read(Err(&gone), true, &failures, &stats);
    let shown = stats.lock().error.clone().unwrap();
    assert!(stats.lock().storage_error);
    assert!(shown.starts_with("Disk read failed:") && shown.contains("gone"));
    let other = StorageError::Io(std::io::Error::other("another"));
    record_upload_read(Err(&other), true, &failures, &stats);
    assert_eq!(stats.lock().error, Some(shown));
}

#[test]
fn a_halt_pause_is_due_after_a_write_halt_or_three_failed_reads() {
    assert!(!halt_pause_is_due(false, false, 0));
    assert!(!halt_pause_is_due(false, false, MAX_READ_FAILURES - 1));
    assert!(halt_pause_is_due(false, false, MAX_READ_FAILURES));
    assert!(halt_pause_is_due(false, true, 0));
    assert!(!halt_pause_is_due(true, true, MAX_READ_FAILURES));
}

async fn two_files() -> (tempfile::TempDir, Arc<FilesystemStorage>) {
    let meta = info(
        &[("a.bin", SPLIT_PIECE), ("b.bin", BLOCK as usize)],
        SPLIT_PIECE,
    );
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    let parts = crate::storage::parts_dir_for(&root, "abcd");
    let storage = FilesystemStorage::new(&meta.info, &root).with_parts_dir(parts);
    let only_a: HashSet<usize> = [0].into_iter().collect();
    storage.set_selection(Some(&only_a)).await;
    (tmp, Arc::new(storage))
}

#[tokio::test]
async fn a_block_whose_shared_read_was_invalidated_is_read_again_and_served() {
    let (_tmp, storage) = two_files().await;
    let data = payload(SPLIT_PIECE);
    storage.write_at(0, &data).await.unwrap();
    let hold = storage.hold_next_write();
    let promotion = tokio::spawn({
        let storage = Arc::clone(&storage);
        async move { storage.promote_file(1).await }
    });
    hold.reached.notified().await;
    let mut rigs = [0; 2].map(|_| Rig::new(&storage, Throttle::unlimited()));
    for rig in &rigs {
        rig.ask(BLOCK, BLOCK);
    }
    settle().await;
    storage.invalidate_read_cache();
    settle().await;
    hold.release.notify_one();
    promotion.await.unwrap().unwrap();
    for rig in &mut rigs {
        let (begin, block) = rig.piece().await;
        assert_eq!(block[..], data[begin as usize..][..BLOCK as usize]);
        assert_eq!(rig.failures.load(Ordering::Relaxed), 0);
    }
    assert_eq!(storage.read_cache_loads(), 1);
}

#[tokio::test]
async fn blocks_of_a_missing_file_are_rejected_and_end_in_an_error_with_its_cause() {
    let (_tmp, storage) = two_files().await;
    let mut rig = Rig::new(&storage, Throttle::unlimited());
    for chunk in 0..MAX_READ_FAILURES {
        assert_eq!(rig.stats.lock().error, None);
        rig.ask(chunk * BLOCK, BLOCK);
        assert_eq!(rig.rejected().await, chunk * BLOCK);
    }
    let cause = storage.read_owned(0, 16384).await.unwrap_err();
    let error = rig.stats.lock().error.clone();
    assert_eq!(error, Some(format!("Disk read failed: {cause}")));
    assert_eq!(rig.sent.load(Ordering::Relaxed), 0);
}

#[tokio::test]
async fn a_failed_read_leaves_only_its_own_file_in_doubt() {
    let (tmp, storage) = two_files().await;
    let second = [7; BLOCK as usize];
    storage.write_at(0, &payload(SPLIT_PIECE)).await.unwrap();
    storage.write_at(SPLIT_PIECE as u64, &second).await.unwrap();
    let path = storage.layout().files()[0].path.clone();
    let moved = tmp.path().join("moved");
    for (is_gone, doubtful) in [(false, vec![]), (true, vec![0])] {
        storage.close_handles().await.unwrap();
        storage.invalidate_read_cache();
        if is_gone {
            std::fs::rename(&path, &moved).unwrap();
        }
        let mut rig = Rig::new(&storage, Throttle::unlimited());
        rig.ask(0, BLOCK);
        assert!(rig.rx.recv().await.is_some());
        if is_gone {
            std::fs::rename(&moved, &path).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(60);
        let needed = vec![SPLIT_PIECE as u64, second.len() as u64];
        let settled = storage.settled_disk_state(needed, deadline).await;
        assert_eq!(settled.unwrap().1, doubtful);
    }
}
