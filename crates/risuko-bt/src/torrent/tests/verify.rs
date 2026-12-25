use super::*;

#[cfg(unix)]
#[tokio::test]
async fn a_completed_x_file_is_executable_before_the_torrent_reports_finished() {
    use std::os::unix::fs::PermissionsExt;
    let piece_length = crate::core::CHUNK_SIZE;
    let info = ValidatedTorrentMetaV1Info {
        name: "run.sh".into(),
        piece_length,
        pieces: vec![0; 20],
        private: false,
        files: vec![TorrentMetaInfo {
            path: vec!["run.sh".into()],
            length: piece_length as u64,
            padding: false,
            executable: true,
        }],
        single_file_mode: true,
    };
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("run.sh");
    std::fs::write(&path, vec![0u8; piece_length as usize]).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let storage = Arc::new(FilesystemStorage::new(&info, tmp.path()));
    let lengths = Lengths::new(piece_length as u64, piece_length).unwrap();
    let mut pieces = PieceTracker::new(lengths);
    let mut chunks = ChunkTracker::new(lengths);
    let stats = Arc::new(Mutex::new(TorrentStats::initial(
        piece_length as u64,
        piece_length as u64,
        vec![piece_length as u64],
    )));
    let mut peers = HashMap::new();
    let mut assemblies = HashMap::new();
    let mut corruption = CorruptionTracker::new(None);

    process_verify_result(
        VerifyResult {
            piece_index: 0,
            write_error: None,
            verify_ok: true,
            from_webseed: false,
            hash_conflict: false,
            contributors: Vec::new(),
            failed_copy: None,
            culprits: Vec::new(),
        },
        &lengths,
        &mut pieces,
        &mut chunks,
        &mut peers,
        &storage,
        &stats,
        &mut assemblies,
        &mut corruption,
        &RwLock::new(BlockList::default()),
        false,
    )
    .await;

    assert!(stats.lock().finished);
    let mode = std::fs::metadata(&path).unwrap().permissions().mode();
    assert_ne!(mode & 0o111, 0, "mode {mode:o}");
}

fn piece_result(
    verify_ok: bool,
    contributors: &[IpAddr],
    failed_copy: Option<Arc<Vec<ChunkDigest>>>,
    culprits: Vec<IpAddr>,
) -> VerifyResult {
    VerifyResult {
        piece_index: 3,
        write_error: None,
        verify_ok,
        from_webseed: false,
        hash_conflict: false,
        contributors: contributors.to_vec(),
        failed_copy,
        culprits,
    }
}

#[test]
fn sole_contributor_is_struck_at_once_and_banned_at_the_limit() {
    let mut corruption = CorruptionTracker::new(Some(2));
    let a: IpAddr = "192.0.2.1".parse().unwrap();
    assert!(corruption
        .record_result(&piece_result(false, &[a], None, Vec::new()))
        .is_empty());
    assert_eq!(
        corruption.record_result(&piece_result(false, &[a], None, Vec::new())),
        vec![a]
    );
    assert!(corruption.strikes.is_empty());
}

#[test]
fn multi_source_failure_strikes_only_the_differing_chunk_source() {
    let mut corruption = CorruptionTracker::new(Some(1));
    let a: IpAddr = "192.0.2.1".parse().unwrap();
    let b: IpAddr = "192.0.2.2".parse().unwrap();
    let chunk = crate::core::CHUNK_SIZE as usize;
    let good = vec![7u8; 2 * chunk];
    let mut bad = good.clone();
    bad[chunk + 5] ^= 0xff;
    let sources = [Some(ChunkSource::Peer(a)), Some(ChunkSource::Peer(b))];
    let failed = Arc::new(chunk_digests(&bad, &sources));
    assert!(corruption
        .record_result(&piece_result(
            false,
            &[a, b],
            Some(failed.clone()),
            Vec::new()
        ))
        .is_empty());
    assert!(corruption.strikes.is_empty());
    let prior = corruption.copies.lock().get(3).expect("record kept");
    let culprits = differing_sources(&prior, &chunk_digests(&good, &sources));
    assert_eq!(culprits, vec![b]);
    assert_eq!(
        corruption.record_result(&piece_result(true, &[a, b], None, culprits)),
        vec![b]
    );
    assert!(corruption.copies.lock().get(3).is_none());
}

#[test]
fn webseed_success_drops_the_record_without_strikes() {
    let mut corruption = CorruptionTracker::new(Some(1));
    let a: IpAddr = "192.0.2.1".parse().unwrap();
    let b: IpAddr = "192.0.2.2".parse().unwrap();
    let copy = Arc::new(vec![(Some(a), [0u8; 20])]);
    corruption.record_result(&piece_result(false, &[a, b], Some(copy), Vec::new()));
    assert!(corruption.copies.lock().get(3).is_some());
    let mut ok = piece_result(true, &[], None, Vec::new());
    ok.from_webseed = true;
    assert!(corruption.record_result(&ok).is_empty());
    assert!(corruption.copies.lock().get(3).is_none());
}

#[test]
fn failed_copy_records_are_bounded_and_evict_the_oldest() {
    let mut copies = FailedCopies::default();
    for piece in 0..=MAX_FAILED_COPIES as u32 {
        copies.insert(piece, Arc::new(Vec::new()));
    }
    assert!(copies.get(0).is_none());
    assert!(copies.get(1).is_some());
    assert_eq!(copies.map.len(), MAX_FAILED_COPIES);
}

#[test]
fn hash_failures_never_ban_when_disabled() {
    let mut corruption = CorruptionTracker::new(None);
    let a: IpAddr = "192.0.2.1".parse().unwrap();
    assert!(corruption.copies_handle().is_none());
    for _ in 0..10 {
        assert!(corruption
            .record_result(&piece_result(false, &[a], None, Vec::new()))
            .is_empty());
        assert!(corruption.record_strikes(&[a]).is_empty());
    }
    assert!(corruption.strikes.is_empty());
}

#[test]
fn a_piece_that_keeps_failing_rests_its_peers_in_turn() {
    let mut corruption = CorruptionTracker::new(None);
    let a: IpAddr = "192.0.2.1".parse().unwrap();
    let b: IpAddr = "192.0.2.2".parse().unwrap();
    let failed = |peers: &[IpAddr]| piece_result(false, peers, None, Vec::new());
    let rested: Vec<Vec<IpAddr>> = (0..4)
        .map(|_| corruption.peers_to_rest(&failed(&[a, b])))
        .collect();
    assert_eq!(rested, [vec![], vec![], vec![b], vec![a]]);
    assert_eq!(corruption.peers_to_rest(&failed(&[a])), [a]);
    assert!(corruption.peers_to_rest(&failed(&[])).is_empty());

    corruption.record_result(&piece_result(true, &[a], None, Vec::new()));
    assert!(corruption.peers_to_rest(&failed(&[a])).is_empty());
}

#[test]
fn a_piece_that_keeps_failing_rests_longer_each_time() {
    let mut corruption = CorruptionTracker::new(None);
    let a: IpAddr = "192.0.2.1".parse().unwrap();
    let rest_after_a_failure = |corruption: &mut CorruptionTracker| {
        corruption.peers_to_rest(&piece_result(false, &[a], None, Vec::new()));
        corruption.rest_for(3).as_secs()
    };
    let rests: Vec<u64> = (0..10)
        .map(|_| rest_after_a_failure(&mut corruption))
        .collect();
    assert_eq!(rests, [20, 20, 20, 40, 80, 160, 320, 600, 600, 600]);

    corruption.record_result(&piece_result(true, &[a], None, Vec::new()));
    assert_eq!(rest_after_a_failure(&mut corruption), 20);
}

#[tokio::test]
async fn a_peer_rests_from_a_failing_piece_longer_than_once_and_through_an_unchoke() {
    let (mut peers, mut pieces, mut chunks, mut rx) = driven_peer(4);
    let lengths = *pieces.lengths();
    let size = lengths.total_length();
    let info = ValidatedTorrentMetaV1Info {
        name: "f".into(),
        piece_length: lengths.piece_length(),
        pieces: vec![0; 4 * 20],
        private: false,
        files: vec![TorrentMetaInfo {
            path: vec!["f".into()],
            length: size,
            padding: false,
            executable: false,
        }],
        single_file_mode: true,
    };
    let tmp = tempfile::tempdir().unwrap();
    let storage = Arc::new(FilesystemStorage::new(&info, tmp.path()));
    let stats = Arc::new(Mutex::new(TorrentStats::initial(size, size, vec![size])));
    let mut corruption = CorruptionTracker::new(None);
    let ip = peers[&1].addr.ip();
    for _ in 0..4 {
        process_verify_result(
            piece_result(false, &[ip], None, Vec::new()),
            &lengths,
            &mut pieces,
            &mut chunks,
            &mut peers,
            &storage,
            &stats,
            &mut HashMap::new(),
            &mut corruption,
            &RwLock::new(BlockList::default()),
            false,
        )
        .await;
    }

    let peer = peers.get_mut(&1).unwrap();
    peer.unchoked();
    assert!(peer.rests_from(3, Instant::now() + REJECT_RETRY_BACKOFF));
    sent_requests(&mut rx);
    drive_peer(1, &mut peers, &mut pieces, &mut chunks, &HashSet::new());
    let mut asked = sent_requests(&mut rx);
    asked.sort_unstable();
    assert_eq!(asked, [(0, 0), (1, 0), (2, 0)]);
}

#[test]
fn ban_from_another_torrent_changes_the_revision_peers_are_swept_on() {
    let shared = RwLock::new(BlockList::default());
    let seen = shared.read().ban_revision();
    shared.write().ban("192.0.2.4".parse().unwrap());
    assert_ne!(shared.read().ban_revision(), seen);
    assert!(shared.read().contains("192.0.2.4".parse().unwrap()));
}

#[tokio::test]
async fn a_hybrid_hash_conflict_halts_the_torrent_without_striking_peers() {
    let conflict = VerifyResult {
        piece_index: 7,
        write_error: None,
        verify_ok: false,
        from_webseed: false,
        hash_conflict: true,
        contributors: vec!["192.0.2.9".parse().unwrap()],
        failed_copy: None,
        culprits: Vec::new(),
    };
    let mut corruption = CorruptionTracker::new(Some(1));
    assert!(corruption.record_result(&conflict).is_empty());
    assert!(corruption.strikes.is_empty());
    let mut queue = DiskQueue::new(u64::MAX);
    let halted = queue
        .record_write(&conflict)
        .expect("a hash conflict stops downloading");
    assert!(halted.error.contains("Piece 7"), "{}", halted.error);
    assert!(!halted.storage);
    assert!(queue.is_full());
    assert_eq!(queue.record_write(&conflict), None);
    queue.resume();
    assert!(!queue.is_full());
}

#[tokio::test]
async fn repeated_write_failures_halt_requests_until_resumed() {
    let mut queue = DiskQueue::new(u64::MAX);
    let outcome = |write_error: Option<&str>| VerifyResult {
        piece_index: 0,
        write_error: write_error.map(str::to_string),
        verify_ok: true,
        from_webseed: false,
        hash_conflict: false,
        contributors: Vec::new(),
        failed_copy: None,
        culprits: Vec::new(),
    };
    for _ in 1..MAX_WRITE_FAILURES {
        assert_eq!(
            queue.record_write(&outcome(Some("No space left on device"))),
            None
        );
    }
    assert_eq!(queue.record_write(&outcome(None)), None);
    for _ in 1..MAX_WRITE_FAILURES {
        assert_eq!(
            queue.record_write(&outcome(Some("No space left on device"))),
            None
        );
    }
    assert!(!queue.is_full());
    assert_eq!(
        queue.record_write(&outcome(Some("No space left on device"))),
        Some(WriteHalt {
            error: "Disk write failed: No space left on device".into(),
            storage: true,
        })
    );
    assert!(queue.is_full());
    queue.resume();
    assert!(!queue.is_full());
}

#[tokio::test]
async fn disk_queue_pauses_at_its_byte_limit_and_releases_failed_tasks() {
    let mut queue = DiskQueue::new(100);
    let done = |piece_index| VerifyResult {
        piece_index,
        write_error: None,
        verify_ok: true,
        from_webseed: false,
        hash_conflict: false,
        contributors: Vec::new(),
        failed_copy: None,
        culprits: Vec::new(),
    };
    queue.spawn(60, async move { done(1) });
    assert!(!queue.is_full());
    queue.spawn(60, async move { done(2) });
    assert!(queue.is_full());
    queue.spawn(30, async move { panic!("write task failed") });
    let mut joined = 0;
    while let Some(result) = queue.join_next().await {
        joined += 1;
        let _ = result;
    }
    assert_eq!(joined, 3);
    assert_eq!(queue.queued_bytes, 0);
    assert!(queue.sizes.is_empty());
    assert!(!queue.is_full());
    assert!(queue.is_empty());
}

#[test]
fn verified_piece_progress_is_idempotent() {
    let (lengths, layout) = two_file_layout();
    let mut stats = TorrentStats::initial(
        lengths.total_length(),
        lengths.total_length(),
        layout.files().iter().map(|f| f.length).collect(),
    );
    let mut tracker = PieceTracker::new(lengths);
    let piece = tracker.lengths().validate_piece(1).unwrap();

    if mark_verified_piece_local(&mut tracker, piece) {
        add_piece_progress(&mut stats, tracker.lengths(), &layout, piece);
    }
    assert_eq!(stats.progress_bytes, 10);
    assert_eq!(*stats.file_progress, vec![5, 5]);

    if mark_verified_piece_local(&mut tracker, piece) {
        add_piece_progress(&mut stats, tracker.lengths(), &layout, piece);
    }
    assert_eq!(stats.progress_bytes, 10);
    assert_eq!(*stats.file_progress, vec![5, 5]);
}

#[test]
fn disk_queue_limit_holds_at_least_three_pieces() {
    assert_eq!(disk_queue_limit(16 * 1024), MAX_QUEUED_DISK_BYTES);
    let huge = 64 * 1024 * 1024;
    assert_eq!(disk_queue_limit(huge), 3 * u64::from(huge));
    let mut queue = DiskQueue::new(disk_queue_limit(huge));
    queue.queued_bytes = u64::from(huge);
    assert!(!queue.is_full());
}
