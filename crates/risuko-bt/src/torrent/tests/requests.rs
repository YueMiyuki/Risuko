use super::*;

#[test]
fn wanted_pieces_cover_selected_files_only() {
    let info = ValidatedTorrentMetaV1Info {
        name: "sel".into(),
        piece_length: 10,
        pieces: vec![0u8; 3 * 20],
        private: false,
        files: vec![
            TorrentMetaInfo {
                path: vec!["a".into()],
                length: 15,
                padding: false,
                executable: false,
            },
            TorrentMetaInfo {
                path: vec![".pad".into(), "5".into()],
                length: 5,
                padding: true,
                executable: false,
            },
            TorrentMetaInfo {
                path: vec!["b".into()],
                length: 10,
                padding: false,
                executable: false,
            },
        ],
        single_file_mode: false,
    };
    let lengths = Lengths::new(30, 10).unwrap();
    let layout = FileSet::from_meta(&info, Path::new("/tmp"));
    assert_eq!(wanted_pieces(&layout, &lengths, None), vec![true; 3]);
    assert_eq!(
        wanted_pieces(&layout, &lengths, Some(&[2])),
        vec![false, false, true]
    );
    assert_eq!(
        wanted_pieces(&layout, &lengths, Some(&[0])),
        vec![true, true, false]
    );
    assert_eq!(
        wanted_pieces(&layout, &lengths, Some(&[1, 9])),
        vec![false; 3]
    );
    let wanted = wanted_pieces(&layout, &lengths, Some(&[2]));
    assert_eq!(PieceTracker::bytes_of(&lengths, |i| wanted[i]), 10);
    assert_eq!(info.selectable_file_indices(), vec![0, 2]);
}

#[test]
fn pipeline_slow_start_requires_a_full_successful_turnover() {
    assert_eq!(pipeline_slow_start_target(5, 6, 256), None);
    assert_eq!(pipeline_slow_start_target(6, 6, 256), Some(12));
}

#[test]
fn pipeline_slow_start_doubles_and_clamps_to_probe_or_peer_cap() {
    assert_eq!(pipeline_slow_start_target(12, 12, 256), Some(24));
    assert_eq!(pipeline_slow_start_target(24, 24, 256), Some(48));
    assert_eq!(pipeline_slow_start_target(48, 48, 256), Some(96));
    assert_eq!(pipeline_slow_start_target(250, 250, 500), Some(500));
    assert_eq!(pipeline_slow_start_target(6, 6, 10), Some(10));
    assert_eq!(pipeline_slow_start_target(500, 500, 500), None);
    assert_eq!(pipeline_slow_start_target(10, 10, 10), None);
}

#[test]
fn pipeline_target_tracks_delivery_rate() {
    assert_eq!(pipeline_target(128, Duration::from_secs(2), 6, 256, 6), 14);
    assert_eq!(pipeline_target(2, Duration::from_secs(2), 6, 256, 6), 6);
    assert_eq!(pipeline_target(3, Duration::from_secs(8), 1, 256, 6), 2);
    assert_eq!(pipeline_target(20, Duration::from_secs(2), 6, 256, 6), 14);
    assert_eq!(pipeline_target(128, Duration::from_secs(2), 32, 32, 32), 32);
    assert_eq!(pipeline_target(128, Duration::from_secs(2), 6, 256, 14), 28);
    assert_eq!(
        pipeline_target(128, Duration::from_secs(2), 6, 256, 64),
        128
    );
    assert_eq!(
        pipeline_target(128, Duration::from_secs(2), 6, 256, 160),
        256
    );
    assert_eq!(pipeline_target(40, Duration::from_secs(2), 6, 256, 64), 80);
    assert_eq!(pipeline_target(10, Duration::from_secs(2), 6, 256, 64), 20);
}

#[test]
fn slow_start_and_rate_control_are_mutually_exclusive_per_piece() {
    let elapsed = Duration::from_secs(2);
    assert_eq!(
        pipeline_adjustment(true, 6, 128, elapsed, 6, 256, 6),
        Some(PipelineAdjustment::SlowStart {
            target: 12,
            finished: false,
        })
    );
    assert_eq!(
        pipeline_adjustment(false, 64, 128, elapsed, 6, 256, 64),
        Some(PipelineAdjustment::Rate { target: 128 })
    );
}

#[test]
fn configured_outstanding_is_cap_not_floor() {
    let (floor, cap) = pipeline_bounds(Some(128));
    assert_eq!((floor, cap), (6, 128));
    assert_ne!(floor, cap);
    assert_eq!(shrink_pipeline(cap, floor), 64);
    assert_eq!(shrink_pipeline(64, floor), 32);
}

#[test]
fn adaptive_outstanding_uses_a_lower_default_but_keeps_explicit_hard_cap() {
    assert_eq!(pipeline_bounds(None), (6, 500));
    assert_eq!(pipeline_bounds(Some(256)), (6, 256));
    assert_eq!(pipeline_bounds(Some(1024)), (6, 500));
    assert_eq!(pipeline_bounds(Some(1)), (1, 1));
}

#[tokio::test]
async fn only_a_failed_piece_makes_the_picker_rewalk_its_dead_prefix() {
    let info = ValidatedTorrentMetaV1Info {
        name: "d.bin".into(),
        piece_length: 4,
        pieces: vec![0; 80],
        private: false,
        files: vec![TorrentMetaInfo {
            path: vec!["d.bin".into()],
            length: 16,
            padding: false,
            executable: false,
        }],
        single_file_mode: true,
    };
    let tmp = tempfile::tempdir().unwrap();
    let storage = Arc::new(FilesystemStorage::new(&info, tmp.path()));
    let lengths = Lengths::new(16, 4).unwrap();
    let mut pieces = PieceTracker::new(lengths);
    let mut chunks = ChunkTracker::new(lengths);
    pieces.mark_in_flight(lengths.validate_piece(0).unwrap());
    pieces.mark_in_flight(lengths.validate_piece(1).unwrap());
    let mut cursor = 0;
    pieces.next_requestable(&[0xf0], &mut cursor);
    assert_eq!(pieces.dead_prefix(), 2);
    let stats = Arc::new(Mutex::new(TorrentStats::initial(16, 16, vec![16])));
    let mut peers = HashMap::new();
    let mut assemblies = HashMap::new();
    let mut corruption = CorruptionTracker::new(Some(1));
    let blocklist = RwLock::new(BlockList::default());

    for (piece_index, verify_ok, dead_prefix) in [(1, true, 2), (0, false, 0)] {
        let result = VerifyResult {
            piece_index,
            verify_ok,
            ..Default::default()
        };
        process_verify_result(
            result,
            &lengths,
            &mut pieces,
            &mut chunks,
            &mut peers,
            &storage,
            &stats,
            &mut assemblies,
            &mut corruption,
            &blocklist,
            false,
        )
        .await;
        assert_eq!(pieces.dead_prefix(), dead_prefix);
    }
    assert!(pieces.is_requestable(lengths.validate_piece(0).unwrap()));
}

#[tokio::test]
async fn verified_piece_withdraws_interest_from_a_choking_peer_with_nothing_left() {
    let piece_length = crate::core::CHUNK_SIZE;
    let info = ValidatedTorrentMetaV1Info {
        name: "i.bin".into(),
        piece_length,
        pieces: vec![0; 40],
        private: false,
        files: vec![TorrentMetaInfo {
            path: vec!["i.bin".into()],
            length: 2 * piece_length as u64,
            padding: false,
            executable: false,
        }],
        single_file_mode: true,
    };
    let tmp = tempfile::tempdir().unwrap();
    let storage = Arc::new(FilesystemStorage::new(&info, tmp.path()));
    let lengths = Lengths::new(2 * piece_length as u64, piece_length).unwrap();
    let mut pieces = PieceTracker::new(lengths);
    let mut chunks = ChunkTracker::new(lengths);
    let stats = Arc::new(Mutex::new(TorrentStats::initial(
        2 * piece_length as u64,
        2 * piece_length as u64,
        vec![2 * piece_length as u64],
    )));
    let (tx, mut rx) = mpsc::channel(8);
    let mut holder = Peer::connected(test_peer(52_301), tx, 1, 4, 8, true, true, None);
    holder.am_interested = true;
    holder.bitfield = vec![0b0100_0000];
    let (tx, mut other_rx) = mpsc::channel(8);
    let mut bystander = Peer::connected(test_peer(52_302), tx, 1, 4, 8, true, true, None);
    bystander.am_interested = true;
    bystander.bitfield = vec![0b1000_0000];
    pieces.add_peer_bitfield(&holder.bitfield);
    pieces.add_peer_bitfield(&bystander.bitfield);
    let mut peers = HashMap::from([(1, holder), (2, bystander)]);
    let mut assemblies = HashMap::new();
    let mut corruption = CorruptionTracker::new(None);

    process_verify_result(
        VerifyResult {
            piece_index: 1,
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

    assert!(!peers[&1].am_interested);
    let mut sent = Vec::new();
    while let Ok(PeerCommand::Send(message)) = rx.try_recv() {
        sent.push(message);
    }
    assert!(sent.iter().any(|m| matches!(m, Message::NotInterested)));
    assert!(peers[&2].am_interested);
    while let Ok(PeerCommand::Send(message)) = other_rx.try_recv() {
        assert!(!matches!(message, Message::NotInterested));
    }
}

#[test]
fn canceled_requests_forget_the_oldest_first() {
    let mut canceled = CanceledRequests::default();
    for i in 0..=CanceledRequests::MAX as u32 {
        canceled.insert((i, 0, 16384));
    }
    assert!(!canceled.remove(&(0, 0, 16384)));
    assert!(canceled.remove(&(1, 0, 16384)));
    assert!(canceled.remove(&(CanceledRequests::MAX as u32, 0, 16384)));
    for round in 0..3 * CanceledRequests::MAX as u32 {
        let key = (round, 1, 16384);
        canceled.insert(key);
        canceled.remove(&key);
    }
    assert!(canceled.order.len() <= 2 * CanceledRequests::MAX + 1);
}

#[test]
fn torrent_request_budget_is_shared_in_proportion_to_demand() {
    assert_eq!(effective_request_limit(256, 256), 256);
    assert_eq!(effective_request_limit(256, TORRENT_REQUEST_BUDGET), 256);
    assert_eq!(effective_request_limit(256, 256 + 49 * 6), 256);
    assert_eq!(effective_request_limit(256, 4 * TORRENT_REQUEST_BUDGET), 64);
    assert_eq!(effective_request_limit(6, 100 * TORRENT_REQUEST_BUDGET), 1);
}

#[test]
fn pipeline_depth_shrinks_after_stall() {
    assert_eq!(shrink_pipeline(256, 6), 128);
    assert_eq!(shrink_pipeline(128, 6), 64);
    assert_eq!(shrink_pipeline(8, 6), 6);
    assert_eq!(shrink_pipeline(6, 6), 6);
}

#[test]
fn snubbed_peer_keeps_a_single_probe_request() {
    let (mut peers, mut pt, mut ct, _rx) = driven_peer(2);
    peers.get_mut(&1).unwrap().snubbing = true;
    drive_peer(1, &mut peers, &mut pt, &mut ct, &HashSet::new());
    assert_eq!(peers[&1].outstanding.len(), 1);
    assert!(!request_peer_eligible(&peers[&1]));
    drive_peer(1, &mut peers, &mut pt, &mut ct, &HashSet::new());
    assert_eq!(peers[&1].outstanding.len(), 1);
}

#[test]
fn choke_rejected_chunks_are_not_asked_again_until_unchoke() {
    let (mut peers, mut pt, mut ct, _rx) = driven_peer(1);
    let peer = peers.get_mut(&1).unwrap();
    peer.peer_choking = true;
    peer.remote_allowed_fast.insert(0);
    drive_peer(1, &mut peers, &mut pt, &mut ct, &HashSet::new());
    assert_eq!(peers[&1].outstanding, vec![(0, 0, 16 * 1024)]);
    let peer = peers.get_mut(&1).unwrap();
    peer.outstanding.clear();
    let vpi = pt.lengths().validate_piece(0).unwrap();
    ct.reject_chunk(vpi, 0, 1);
    peer.choke_rejected.insert((0, 0));
    drive_peer(1, &mut peers, &mut pt, &mut ct, &HashSet::new());
    assert!(peers[&1].outstanding.is_empty());
    let peer = peers.get_mut(&1).unwrap();
    peer.peer_choking = false;
    peer.choke_rejected.clear();
    drive_peer(1, &mut peers, &mut pt, &mut ct, &HashSet::new());
    assert_eq!(peers[&1].outstanding.len(), 1);
}

#[test]
fn rejected_piece_is_not_re_requested_from_an_unchoked_peer_until_the_backoff_ends() {
    let (mut peers, mut pt, mut ct, mut rx) = driven_peer(3);
    let lengths = *pt.lengths();
    drive_peer(1, &mut peers, &mut pt, &mut ct, &HashSet::new());
    assert_eq!(sent_requests(&mut rx).len(), 3);
    let peer = peers.get_mut(&1).unwrap();
    peer.last_piece = Some(0);
    let kick = apply_request_reject(1, peer, &mut pt, &mut ct, &lengths, (0, 0, 16384), (4, 8));
    assert_eq!(kick, Some(true));

    drive_peer(1, &mut peers, &mut pt, &mut ct, &HashSet::new());
    assert!(sent_requests(&mut rx).is_empty());
    assert_eq!(peers[&1].outstanding.len(), 2);

    let peer = peers.get_mut(&1).unwrap();
    for until in peer.reject_backoff.values_mut() {
        *until = Instant::now();
    }
    drive_peer(1, &mut peers, &mut pt, &mut ct, &HashSet::new());
    assert_eq!(sent_requests(&mut rx), vec![(0, 0)]);
}

#[test]
fn unexpected_reject_is_a_protocol_error_but_a_canceled_one_is_not() {
    let (mut peers, mut pt, mut ct, _rx) = driven_peer(2);
    let lengths = *pt.lengths();
    let peer = peers.get_mut(&1).unwrap();
    assert_eq!(
        apply_request_reject(1, peer, &mut pt, &mut ct, &lengths, (0, 0, 16384), (4, 8)),
        None
    );
    remember_canceled_request(peer, (0, 0, 16384));
    assert_eq!(
        apply_request_reject(1, peer, &mut pt, &mut ct, &lengths, (0, 0, 16384), (4, 8)),
        Some(false)
    );
}

#[test]
fn a_slow_peer_keeps_its_requests_as_long_as_it_delivers() {
    let timeout = Duration::from_secs(8);
    for delivers in [true, false] {
        let (mut peers, mut pt, mut ct, mut rx) = driven_peer(3);
        drive_peer(1, &mut peers, &mut pt, &mut ct, &HashSet::new());
        assert_eq!(sent_requests(&mut rx).len(), 3);
        assert_eq!(pt.requestable_remaining(), 0);

        let mut reclaim_at = |after: u32, peers: &mut HashMap<u32, Peer>| {
            let now = Instant::now() + timeout * after;
            if delivers {
                peers.get_mut(&1).unwrap().last_block = Some(now - timeout / 2);
            }
            reclaim_overdue_requests(peers, &mut pt, &mut ct, now, timeout, (6, 256))
        };
        assert_eq!(reclaim_at(1, &mut peers), if delivers { 0 } else { 3 });
        let peer = &peers[&1];
        assert_eq!((peer.slow, peer.snubbing), (delivers, !delivers));
        assert_eq!(peer.outstanding.len(), if delivers { 3 } else { 0 });
        assert_eq!(reclaim_at(4, &mut peers), if delivers { 3 } else { 0 });
        assert_eq!(pt.requestable_remaining(), 3);
    }
}

#[test]
fn a_skipped_request_is_repeated_to_the_same_peer_only_without_another_source() {
    let timeout = Duration::from_secs(8);
    let (mut peers, mut pt, mut ct, mut rx) = driven_peer(3);
    drive_peer(1, &mut peers, &mut pt, &mut ct, &HashSet::new());
    let asked = sent_requests(&mut rx);
    let (tx, _rx) = mpsc::channel(64);
    let mut second = Peer::connected(test_peer(52_101), tx, 1, 4, 8, true, true, None);
    second.bitfield = vec![0xff];
    second.peer_choking = false;
    peers.insert(2, second);

    let now = Instant::now() + timeout;
    let peer = peers.get_mut(&1).unwrap();
    assert!(peer.outstanding.answer(asked[1].0, asked[1].1, 16384));
    peer.last_block = Some(now);
    let mut canceled = |peers: &mut HashMap<u32, Peer>| {
        reclaim_overdue_requests(peers, &mut pt, &mut ct, now, timeout, (6, 256))
    };
    peers.get_mut(&2).unwrap().peer_choking = true;
    assert_eq!(
        canceled(&mut peers),
        0,
        "sent together, so it may still come"
    );

    let peer = peers.get_mut(&1).unwrap();
    peer.outstanding.newest_answered = Some(now);
    peer.outstanding.entries.get_mut(&asked[2]).unwrap().1 = now;
    peers.get_mut(&2).unwrap().peer_choking = false;
    assert_eq!(canceled(&mut peers), 0, "the second peer sends it");

    peers.get_mut(&2).unwrap().peer_choking = true;
    assert_eq!(canceled(&mut peers), 1);
    let left = &peers[&1].outstanding;
    assert!(!left.contains_chunk(asked[0].0, asked[0].1));
    assert!(left.contains_chunk(asked[2].0, asked[2].1));
    assert!(!peers[&1].snubbing);
}

#[test]
fn the_reject_of_a_canceled_request_leaves_the_new_one_alone() {
    let (mut peers, mut pt, mut ct, _rx) = driven_peer(1);
    let lengths = *pt.lengths();
    remember_canceled_request(peers.get_mut(&1).unwrap(), (0, 0, 16384));
    drive_peer(1, &mut peers, &mut pt, &mut ct, &HashSet::new());
    let peer = peers.get_mut(&1).unwrap();
    for (outcome, left) in [(Some(false), 1), (Some(true), 0)] {
        let kick = apply_request_reject(1, peer, &mut pt, &mut ct, &lengths, (0, 0, 16384), (4, 8));
        assert_eq!((kick, peer.outstanding.len()), (outcome, left));
        assert_eq!(peer.reject_backoff.len(), 1 - left);
    }
}

#[test]
fn interest_is_withdrawn_when_the_peer_has_nothing_left_for_us() {
    let (mut peers, mut pt, mut ct, mut rx) = driven_peer(1);
    let vpi = pt.lengths().validate_piece(0).unwrap();
    pt.set_local(vpi, true);
    drive_peer(1, &mut peers, &mut pt, &mut ct, &HashSet::new());
    assert!(!peers[&1].am_interested);
    assert!(matches!(
        rx.try_recv(),
        Ok(PeerCommand::Send(Message::NotInterested))
    ));
}

#[test]
fn interest_stays_while_the_needed_piece_is_in_flight_elsewhere() {
    let (mut peers, mut pt, mut ct, mut rx) = driven_peer(1);
    let vpi = pt.lengths().validate_piece(0).unwrap();
    pt.mark_in_flight(vpi);
    drive_peer(1, &mut peers, &mut pt, &mut ct, &HashSet::new());
    assert!(peers[&1].am_interested);
    assert!(rx.try_recv().is_err());
}

#[tokio::test]
async fn haves_that_miss_a_full_queue_are_flushed_later() {
    let (tx, mut rx) = mpsc::channel(1);
    let mut peer = Peer::connected(test_peer(53_300), tx, 1, 4, 8, true, true, None);
    peer.bitfield = vec![0b0100_0000];
    let mut peers = HashMap::new();
    peers.insert(1, peer);
    for piece in [0, 1, 2, 3] {
        broadcast_have(&mut peers, piece);
    }
    assert_eq!(peers[&1].pending_haves, vec![2, 3]);
    assert!(matches!(
        rx.try_recv(),
        Ok(PeerCommand::Send(Message::Have { piece_index: 0 }))
    ));
    let peer = peers.get_mut(&1).unwrap();
    flush_pending_haves(peer);
    assert_eq!(peer.pending_haves, vec![3]);
    assert!(matches!(
        rx.try_recv(),
        Ok(PeerCommand::Send(Message::Have { piece_index: 2 }))
    ));
    flush_pending_haves(peer);
    assert!(matches!(
        rx.try_recv(),
        Ok(PeerCommand::Send(Message::Have { piece_index: 3 }))
    ));
    assert!(peer.pending_haves.is_empty());
}

#[tokio::test]
async fn late_block_filling_last_missing_chunk_marks_piece_in_flight() {
    let chunk = crate::core::CHUNK_SIZE as usize;
    let payload = vec![5u8; 2 * chunk];
    let meta = files_torrent(&[&payload], 2 * chunk);
    let lengths = Lengths::new(meta.info.total_length(), meta.info.piece_length).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let storage = Arc::new(FilesystemStorage::new(&meta.info, tmp.path()));
    let stats = Arc::new(Mutex::new(TorrentStats::initial(
        lengths.total_length(),
        lengths.total_length(),
        vec![lengths.total_length()],
    )));
    let verifier = PieceVerifier::from_meta(&meta).unwrap();
    let registry_scope = Arc::new(());
    let upload_tick = Arc::new(AtomicU64::new(0));
    let upload_read_failures = Arc::new(AtomicU32::new(0));
    let (peer_src_tx, _peer_src_rx) = mpsc::channel(8);
    let generation = GenerationToken::new();
    let upload_limiter = Throttle::unlimited();
    let leaf_pool = LeafHashPool::new(1, upload_limiter.clone());
    let blocklist = RwLock::new(BlockList::default());
    let ctx = TorrentCtx {
        torrent_id: 1,
        info_hash: meta.info_hash,
        private_torrent: false,
        our_peer_id: Id20([1; 20]),
        registry_scope: &registry_scope,
        lengths: &lengths,
        storage: &storage,
        stats: &stats,
        upload_tick: &upload_tick,
        upload_read_failures: &upload_read_failures,
        peer_src_tx: &peer_src_tx,
        generation: &generation,
        verifier: &verifier,
        failed_copies: None,
        info_bytes: &meta.info_bytes,
        hash_tables: None,
        leaf_pool: &leaf_pool,
        pipeline_floor: 4,
        pipeline_cap: 16,
        max_peers: 8,
        upload_limiter: &upload_limiter,
        blocklist: &blocklist,
        listen_port: 6881,
    };

    let mut piece_tracker = PieceTracker::new(lengths);
    let mut chunk_tracker = ChunkTracker::new(lengths);
    let p0 = lengths.validate_piece(0).unwrap();
    let r0 = chunk_tracker.next_chunk(p0, 1).unwrap();
    let _r1 = chunk_tracker.next_chunk(p0, 2).unwrap();
    chunk_tracker.reject_chunk(p0, r0.info.chunk_index, 1);
    assert!(chunk_tracker.has_missing(p0));
    assert_eq!(piece_tracker.requestable_remaining(), 1);

    let (cmd_tx1, _cmd_rx1) = mpsc::channel(8);
    let (cmd_tx2, _cmd_rx2) = mpsc::channel(8);
    let mut peer1 = Peer::connected(
        "127.0.0.1:41001".parse().unwrap(),
        cmd_tx1,
        1,
        4,
        16,
        true,
        true,
        None,
    );
    peer1
        .canceled_requests
        .insert((0, r0.info.offset, r0.info.size));
    let peer2 = Peer::connected(
        "127.0.0.1:41002".parse().unwrap(),
        cmd_tx2,
        1,
        4,
        16,
        true,
        true,
        None,
    );
    let mut peers = HashMap::from([(1, peer1), (2, peer2)]);
    let mut piece_assemblies = HashMap::new();
    let mut bytes_this_tick = (0, 0);
    let mut write_tasks = DiskQueue::new(1024 * 1024);
    let mut pending_dials = HashMap::new();
    let mut outbound_aborts = HashMap::new();
    let mut known_addrs = HashSet::new();
    let mut queues = PeerQueues::default();
    let mut useful_peers = HashMap::new();
    let mut dial_failures = HashMap::new();
    let mut pex_source = HashMap::new();
    let mut holepunch = HolepunchState::new(false, 6881, None);
    let mut ip_budgets = IpBudgets::default();
    let mut choke_dirty = false;

    let kick = process_peer_event(
        &ctx,
        1,
        PeerEvent::Message(Message::Piece {
            index: 0,
            begin: r0.info.offset,
            data: Bytes::from(vec![5u8; chunk]),
        }),
        false,
        SwarmRefs {
            peers: &mut peers,
            piece_tracker: &mut piece_tracker,
            chunk_tracker: &mut chunk_tracker,
            piece_assemblies: &mut piece_assemblies,
            bytes_this_tick: &mut bytes_this_tick,
            write_tasks: &mut write_tasks,
            pending_dials: &mut pending_dials,
            outbound_aborts: &mut outbound_aborts,
            known_addrs: &mut known_addrs,
            queues: &mut queues,
            useful_peers: &mut useful_peers,
            dial_failures: &mut dial_failures,
            pex_source: &mut pex_source,
            holepunch: &mut holepunch,
            ip_budgets: &mut ip_budgets,
            choke_dirty: &mut choke_dirty,
        },
        None,
        &HashSet::new(),
        Route::Direct,
    )
    .await;
    assert!(kick);
    assert!(!chunk_tracker.has_missing(p0));
    assert_eq!(piece_tracker.requestable_remaining(), 0);
}

#[tokio::test]
async fn unwanted_piece_block_cleans_up_without_assembly_and_rest_stays_gated_on_late() {
    let chunk = crate::core::CHUNK_SIZE as usize;
    let payload = vec![6u8; 4 * chunk];
    let meta = files_torrent(&[&payload], 2 * chunk);
    let lengths = Lengths::new(meta.info.total_length(), meta.info.piece_length).unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let storage = Arc::new(FilesystemStorage::new(&meta.info, tmp.path()));
    let stats = Arc::new(Mutex::new(TorrentStats::initial(
        lengths.total_length(),
        lengths.total_length(),
        vec![lengths.total_length()],
    )));
    let verifier = PieceVerifier::from_meta(&meta).unwrap();
    let registry_scope = Arc::new(());
    let upload_tick = Arc::new(AtomicU64::new(0));
    let upload_read_failures = Arc::new(AtomicU32::new(0));
    let (peer_src_tx, _peer_src_rx) = mpsc::channel(8);
    let generation = GenerationToken::new();
    let upload_limiter = Throttle::unlimited();
    let leaf_pool = LeafHashPool::new(1, upload_limiter.clone());
    let blocklist = RwLock::new(BlockList::default());
    let ctx = TorrentCtx {
        torrent_id: 1,
        info_hash: meta.info_hash,
        private_torrent: false,
        our_peer_id: Id20([2; 20]),
        registry_scope: &registry_scope,
        lengths: &lengths,
        storage: &storage,
        stats: &stats,
        upload_tick: &upload_tick,
        upload_read_failures: &upload_read_failures,
        peer_src_tx: &peer_src_tx,
        generation: &generation,
        verifier: &verifier,
        failed_copies: None,
        info_bytes: &meta.info_bytes,
        hash_tables: None,
        leaf_pool: &leaf_pool,
        pipeline_floor: 4,
        pipeline_cap: 16,
        max_peers: 8,
        upload_limiter: &upload_limiter,
        blocklist: &blocklist,
        listen_port: 6881,
    };

    let mut piece_tracker = PieceTracker::new(lengths);
    let mut chunk_tracker = ChunkTracker::new(lengths);
    let p0 = lengths.validate_piece(0).unwrap();
    let p1 = lengths.validate_piece(1).unwrap();
    let r0 = chunk_tracker.next_chunk(p0, 1).unwrap();
    let r1 = chunk_tracker.next_chunk(p1, 1).unwrap();
    piece_tracker.set_wanted(vec![false, true]);

    let (cmd_tx, _cmd_rx) = mpsc::channel(8);
    let mut peer = Peer::connected(
        "127.0.0.1:41010".parse().unwrap(),
        cmd_tx,
        1,
        4,
        16,
        true,
        true,
        None,
    );
    peer.outstanding.insert(0, r0.info.offset, r0.info.size);
    peer.canceled_requests
        .insert((1, r1.info.offset, r1.info.size));
    peer.rest_failed_piece(1, Duration::from_secs(60));
    let mut peers = HashMap::from([(1, peer)]);
    let mut piece_assemblies = HashMap::new();
    let mut bytes_this_tick = (0, 0);
    let mut write_tasks = DiskQueue::new(1024 * 1024);
    let mut pending_dials = HashMap::new();
    let mut outbound_aborts = HashMap::new();
    let mut known_addrs = HashSet::new();
    let mut queues = PeerQueues::default();
    let mut useful_peers = HashMap::new();
    let mut dial_failures = HashMap::new();
    let mut pex_source = HashMap::new();
    let mut holepunch = HolepunchState::new(false, 6881, None);
    let mut ip_budgets = IpBudgets::default();
    let mut choke_dirty = false;

    let kick = process_peer_event(
        &ctx,
        1,
        PeerEvent::Message(Message::Piece {
            index: 0,
            begin: r0.info.offset,
            data: Bytes::from(vec![6u8; chunk]),
        }),
        false,
        SwarmRefs {
            peers: &mut peers,
            piece_tracker: &mut piece_tracker,
            chunk_tracker: &mut chunk_tracker,
            piece_assemblies: &mut piece_assemblies,
            bytes_this_tick: &mut bytes_this_tick,
            write_tasks: &mut write_tasks,
            pending_dials: &mut pending_dials,
            outbound_aborts: &mut outbound_aborts,
            known_addrs: &mut known_addrs,
            queues: &mut queues,
            useful_peers: &mut useful_peers,
            dial_failures: &mut dial_failures,
            pex_source: &mut pex_source,
            holepunch: &mut holepunch,
            ip_budgets: &mut ip_budgets,
            choke_dirty: &mut choke_dirty,
        },
        None,
        &HashSet::new(),
        Route::Direct,
    )
    .await;
    assert!(kick);
    assert!(!piece_assemblies.contains_key(&0));
    assert!(!chunk_tracker.is_tracked(0));
    assert!(!chunk_tracker.has_live_requests(0));

    let kick_late_rest = process_peer_event(
        &ctx,
        1,
        PeerEvent::Message(Message::Piece {
            index: 1,
            begin: r1.info.offset,
            data: Bytes::from(vec![6u8; chunk]),
        }),
        false,
        SwarmRefs {
            peers: &mut peers,
            piece_tracker: &mut piece_tracker,
            chunk_tracker: &mut chunk_tracker,
            piece_assemblies: &mut piece_assemblies,
            bytes_this_tick: &mut bytes_this_tick,
            write_tasks: &mut write_tasks,
            pending_dials: &mut pending_dials,
            outbound_aborts: &mut outbound_aborts,
            known_addrs: &mut known_addrs,
            queues: &mut queues,
            useful_peers: &mut useful_peers,
            dial_failures: &mut dial_failures,
            pex_source: &mut pex_source,
            holepunch: &mut holepunch,
            ip_budgets: &mut ip_budgets,
            choke_dirty: &mut choke_dirty,
        },
        None,
        &HashSet::new(),
        Route::Direct,
    )
    .await;
    assert!(kick_late_rest);
    assert!(!piece_assemblies.contains_key(&1));

    peers
        .get_mut(&1)
        .unwrap()
        .outstanding
        .insert(1, r1.info.offset, r1.info.size);
    let kick_on_time_rest = process_peer_event(
        &ctx,
        1,
        PeerEvent::Message(Message::Piece {
            index: 1,
            begin: r1.info.offset,
            data: Bytes::from(vec![6u8; chunk]),
        }),
        false,
        SwarmRefs {
            peers: &mut peers,
            piece_tracker: &mut piece_tracker,
            chunk_tracker: &mut chunk_tracker,
            piece_assemblies: &mut piece_assemblies,
            bytes_this_tick: &mut bytes_this_tick,
            write_tasks: &mut write_tasks,
            pending_dials: &mut pending_dials,
            outbound_aborts: &mut outbound_aborts,
            known_addrs: &mut known_addrs,
            queues: &mut queues,
            useful_peers: &mut useful_peers,
            dial_failures: &mut dial_failures,
            pex_source: &mut pex_source,
            holepunch: &mut holepunch,
            ip_budgets: &mut ip_budgets,
            choke_dirty: &mut choke_dirty,
        },
        None,
        &HashSet::new(),
        Route::Direct,
    )
    .await;
    assert!(kick_on_time_rest);
    assert!(piece_assemblies.contains_key(&1));
}
