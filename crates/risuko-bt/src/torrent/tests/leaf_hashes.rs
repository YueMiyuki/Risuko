use super::*;

fn v2_table_data(total: u64) -> Vec<u8> {
    let mut data = vec![0u8; total as usize];
    for (i, b) in data.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(31).wrapping_add(7);
    }
    data
}

fn make_v2_tables(num_pieces: usize, piece_length: u32) -> (Vec<MerkleProofTable>, Id32) {
    let blocks_per_piece = piece_length / BLOCK_SIZE;
    let total = num_pieces as u64 * piece_length as u64;
    let data = v2_table_data(total);
    let piece_roots: Vec<Id32> = data
        .chunks(piece_length as usize)
        .map(|p| {
            let mut leaves: Vec<Id32> = p.chunks(BLOCK_SIZE as usize).map(hash_block).collect();
            let target = blocks_per_piece as usize;
            if leaves.len() < target {
                leaves.resize(target, Id32([0u8; 32]));
            }
            if target == 1 {
                leaves[0]
            } else {
                compute_root(&leaves)
            }
        })
        .collect();
    let file_root = if piece_roots.len() == 1 {
        piece_roots[0]
    } else {
        piece_layer_root(&piece_roots, blocks_per_piece)
    };
    let mut layer_bytes = Vec::with_capacity(piece_roots.len() * 32);
    for r in &piece_roots {
        layer_bytes.extend_from_slice(&r.0);
    }
    let table = MerkleProofTable::from_layer_bytes(file_root, total, piece_length, &layer_bytes)
        .expect("build table");
    (vec![table], file_root)
}

#[test]
fn v2_file_offset_skips_empty_v1_entries() {
    let piece_length = BLOCK_SIZE;
    let (mut tables, _) = make_v2_tables(2, piece_length);
    let (second, second_root) = make_v2_tables(3, piece_length);
    tables.extend(second);
    let file = |name: &str, length: u64| TorrentMetaInfo {
        path: vec![name.into()],
        length,
        padding: false,
        executable: false,
    };
    let info = ValidatedTorrentMetaV1Info {
        name: "hybrid".into(),
        piece_length,
        pieces: vec![0; 20 * 5].into(),
        private: false,
        files: vec![
            file("a", 2 * piece_length as u64),
            file("empty", 0),
            file("b", 3 * piece_length as u64),
        ],
        single_file_mode: false,
    };
    let layout = FileSet::from_meta(&info, Path::new("/tmp"));
    assert_eq!(
        v2_file_offset(&tables, &layout, second_root),
        Some((1, 2 * piece_length as u64))
    );
}

async fn leaf_hash_fixture(
    pieces: u32,
) -> (
    tempfile::TempDir,
    Arc<Vec<MerkleProofTable>>,
    Id32,
    Arc<FilesystemStorage>,
    Lengths,
    PieceTracker,
) {
    let piece_length = 4 * BLOCK_SIZE;
    let total = u64::from(pieces) * u64::from(piece_length);
    let (tables, root) = make_v2_tables(pieces as usize, piece_length);
    let info = ValidatedTorrentMetaV1Info {
        name: "leaf.bin".into(),
        piece_length,
        pieces: vec![0; 20 * pieces as usize].into(),
        private: false,
        files: vec![TorrentMetaInfo {
            path: vec!["leaf.bin".into()],
            length: total,
            padding: false,
            executable: false,
        }],
        single_file_mode: true,
    };
    let tmp = tempfile::tempdir().unwrap();
    let storage = Arc::new(FilesystemStorage::new(&info, tmp.path()));
    storage.write_at(0, &v2_table_data(total)).await.unwrap();
    let lengths = Lengths::new(total, piece_length).unwrap();
    let mut tracker = PieceTracker::new(lengths);
    for i in 0..pieces {
        tracker.set_local(lengths.validate_piece(i).unwrap(), true);
    }
    (tmp, Arc::new(tables), root, storage, lengths, tracker)
}

fn leaf_request(root: Id32) -> LeafHashRequest {
    LeafHashRequest {
        pieces_root: root.0,
        index: 0,
        length: 2,
        proof_layers: 0,
    }
}

async fn next_leaf_reply(rx: &mut mpsc::Receiver<PeerCommand>) -> Message {
    let reply = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("reply in time");
    let Some(PeerCommand::Send(message)) = reply else {
        panic!("expected a message, got {reply:?}");
    };
    message
}

#[tokio::test]
async fn repeated_leaf_hash_requests_for_one_piece_do_not_reread_the_disk() {
    let (_tmp, tables, root, storage, _lengths, tracker) = leaf_hash_fixture(2).await;
    let pool = LeafHashPool::new(1, Throttle::unlimited());
    let slots = Arc::new(Semaphore::new(1));
    let (tx, mut rx) = mpsc::channel(8);
    let mut answers = Vec::new();
    for _ in 0..3 {
        serve_leaf_hash_request(
            leaf_request(root),
            Some(&tables),
            &pool,
            &slots,
            &storage,
            &tracker,
            tx.clone(),
        );
        let Message::Hashes { hashes, .. } = next_leaf_reply(&mut rx).await else {
            panic!("expected hashes");
        };
        answers.push(hashes);
        storage
            .write_at(0, &vec![0u8; 8 * BLOCK_SIZE as usize])
            .await
            .unwrap();
    }
    assert_eq!(answers[0], answers[1]);
    assert_eq!(answers[0], answers[2]);
}

#[tokio::test]
async fn a_peer_at_its_leaf_queue_cap_is_rejected_while_other_peers_still_wait() {
    let (_tmp, tables, root, storage, _lengths, tracker) = leaf_hash_fixture(2).await;
    let pool = LeafHashPool::new(0, Throttle::unlimited());
    let flooder_slots = Arc::new(Semaphore::new(1));
    let honest_slots = Arc::new(Semaphore::new(1));
    let (flood_tx, mut flood_rx) = mpsc::channel(8);
    let (honest_tx, mut honest_rx) = mpsc::channel(8);
    let serve = |slots: &Arc<Semaphore>, tx: &mpsc::Sender<PeerCommand>| {
        serve_leaf_hash_request(
            leaf_request(root),
            Some(&tables),
            &pool,
            slots,
            &storage,
            &tracker,
            tx.clone(),
        )
    };

    serve(&flooder_slots, &flood_tx);
    serve(&flooder_slots, &flood_tx);
    assert!(matches!(
        flood_rx.try_recv(),
        Ok(PeerCommand::Send(Message::HashReject { .. }))
    ));
    serve(&honest_slots, &honest_tx);
    assert!(flood_rx.try_recv().is_err());
    assert!(honest_rx.try_recv().is_err());

    pool.jobs.add_permits(2);
    assert!(matches!(
        next_leaf_reply(&mut flood_rx).await,
        Message::Hashes { .. }
    ));
    assert!(matches!(
        next_leaf_reply(&mut honest_rx).await,
        Message::Hashes { .. }
    ));
}

#[tokio::test]
async fn a_peer_can_queue_a_whole_window_of_leaf_hash_requests_behind_a_busy_pool() {
    let (_tmp, tables, root, storage, _lengths, tracker) = leaf_hash_fixture(2).await;
    let pool = LeafHashPool::new(0, Throttle::unlimited());
    let (cmd_tx, _cmd_rx) = mpsc::channel(1);
    let peer = Peer::connected(
        "127.0.0.1:6881".parse().unwrap(),
        cmd_tx,
        test_piece_lane(),
        1,
        8,
        8,
        true,
        false,
        None,
    );
    let (tx, mut rx) = mpsc::channel(256);
    let window = MAX_PEER_QUEUED_LEAF_JOBS;
    let serve = || {
        serve_leaf_hash_request(
            leaf_request(root),
            Some(&tables),
            &pool,
            &peer.leaf_slots,
            &storage,
            &tracker,
            tx.clone(),
        )
    };
    for _ in 0..window {
        serve();
    }
    assert!(rx.try_recv().is_err(), "a pipelined request was rejected");
    serve();
    assert!(matches!(
        rx.try_recv(),
        Ok(PeerCommand::Send(Message::HashReject { .. }))
    ));
    pool.jobs.add_permits(window);
    for _ in 0..window {
        assert!(matches!(
            next_leaf_reply(&mut rx).await,
            Message::Hashes { .. }
        ));
    }
}

fn serve_leaf(
    pool: &LeafHashPool,
    slots: &Arc<Semaphore>,
    tx: &mpsc::Sender<PeerCommand>,
    tables: &Arc<Vec<MerkleProofTable>>,
    root: Id32,
    storage: &Arc<FilesystemStorage>,
    tracker: &PieceTracker,
) {
    serve_leaf_hash_request(
        leaf_request(root),
        Some(tables),
        pool,
        slots,
        storage,
        tracker,
        tx.clone(),
    );
}

async fn assert_no_leaf_reply(rx: &mut mpsc::Receiver<PeerCommand>) {
    assert!(tokio::time::timeout(Duration::from_millis(100), rx.recv())
        .await
        .is_err());
}

#[tokio::test]
async fn leaf_hash_replies_are_charged_to_the_upload_limiter() {
    let (_tmp, tables, root, storage, _lengths, tracker) = leaf_hash_fixture(2).await;
    let global = Arc::new(RateLimiter::new(1));
    let limiter = Throttle::new(Arc::clone(&global), Arc::new(RateLimiter::unlimited()));
    let pool = LeafHashPool::new(1, limiter);
    let slots = Arc::new(Semaphore::new(1));
    let (tx, mut rx) = mpsc::channel(8);
    serve_leaf(&pool, &slots, &tx, &tables, root, &storage, &tracker);
    assert_no_leaf_reply(&mut rx).await;
    global.set_limit(0);
    assert!(matches!(
        next_leaf_reply(&mut rx).await,
        Message::Hashes { .. }
    ));
}

#[tokio::test]
async fn bulk_replies_wait_for_the_upload_limiter() {
    let global = Arc::new(RateLimiter::new(1));
    let limiter = Throttle::new(Arc::clone(&global), Arc::new(RateLimiter::unlimited()));
    let slots = Arc::new(Semaphore::new(1));
    let (tx, mut rx) = mpsc::channel(8);
    let reply = Message::Extended {
        ext_id: 3,
        payload: Bytes::from(vec![0u8; 1_000]),
    };
    send_bulk_reply(&slots, &limiter, &tx, reply, 1_000, Message::KeepAlive);
    assert_no_leaf_reply(&mut rx).await;
    global.set_limit(0);
    assert!(matches!(
        next_leaf_reply(&mut rx).await,
        Message::Extended { ext_id: 3, .. }
    ));
}

#[tokio::test]
async fn a_peer_with_no_free_slot_gets_the_reject() {
    let slots = Arc::new(Semaphore::new(0));
    let (tx, mut rx) = mpsc::channel(8);
    let reply = Message::Extended {
        ext_id: 3,
        payload: Bytes::from(vec![0u8; 1_000]),
    };
    let reject = Message::Extended {
        ext_id: 3,
        payload: crate::wire::extended::ut_metadata_reject(0),
    };
    send_bulk_reply(&slots, &Throttle::unlimited(), &tx, reply, 1_000, reject);
    let Ok(PeerCommand::Send(Message::Extended { payload, .. })) = rx.try_recv() else {
        panic!("expected the reject at once");
    };
    assert_eq!(payload, crate::wire::extended::ut_metadata_reject(0));
    assert_no_leaf_reply(&mut rx).await;
}

#[test]
fn only_the_first_port_message_of_a_peer_counts() {
    let mut seen = false;
    assert!(!accept_dht_port(&mut seen, 0));
    assert!(!seen);
    assert!(accept_dht_port(&mut seen, 6881));
    assert!(!accept_dht_port(&mut seen, 6882));
    assert!(!accept_dht_port(&mut seen, 6881));
}

#[tokio::test]
async fn cached_leaf_hash_replies_are_charged_to_the_upload_limiter() {
    let (_tmp, tables, root, storage, _lengths, tracker) = leaf_hash_fixture(2).await;
    let global = Arc::new(RateLimiter::unlimited());
    let limiter = Throttle::new(Arc::clone(&global), Arc::new(RateLimiter::unlimited()));
    let pool = LeafHashPool::new(1, limiter);
    let slots = Arc::new(Semaphore::new(1));
    let (tx, mut rx) = mpsc::channel(8);
    serve_leaf(&pool, &slots, &tx, &tables, root, &storage, &tracker);
    assert!(matches!(
        next_leaf_reply(&mut rx).await,
        Message::Hashes { .. }
    ));
    global.set_limit(1);
    serve_leaf(&pool, &slots, &tx, &tables, root, &storage, &tracker);
    assert_no_leaf_reply(&mut rx).await;
    global.set_limit(0);
    assert!(matches!(
        next_leaf_reply(&mut rx).await,
        Message::Hashes { .. }
    ));
}

#[tokio::test]
async fn leaf_hash_disk_reads_do_not_spend_the_upload_budget() {
    let (_tmp, tables, root, storage, _lengths, tracker) = leaf_hash_fixture(2).await;
    let global = Arc::new(RateLimiter::new(1024));
    let limiter = Throttle::new(global, Arc::new(RateLimiter::unlimited()));
    let pool = LeafHashPool::new(1, limiter);
    let slots = Arc::new(Semaphore::new(1));
    let (tx, mut rx) = mpsc::channel(8);
    serve_leaf(&pool, &slots, &tx, &tables, root, &storage, &tracker);
    assert!(matches!(
        next_leaf_reply(&mut rx).await,
        Message::Hashes { .. }
    ));
}

#[tokio::test]
async fn leaf_hash_disk_reads_are_bounded_by_their_own_budget() {
    let (_tmp, tables, root, storage, _lengths, tracker) = leaf_hash_fixture(2).await;
    let pool = LeafHashPool::new(1, Throttle::unlimited());
    pool.reads.set_limit(1);
    let slots = Arc::new(Semaphore::new(1));
    let (tx, mut rx) = mpsc::channel(8);
    serve_leaf(&pool, &slots, &tx, &tables, root, &storage, &tracker);
    assert_no_leaf_reply(&mut rx).await;
    pool.reads.set_limit(0);
    assert!(matches!(
        next_leaf_reply(&mut rx).await,
        Message::Hashes { .. }
    ));
}

#[tokio::test]
async fn cached_leaf_hashes_need_neither_a_pool_permit_nor_a_read_budget() {
    let (_tmp, tables, root, storage, _lengths, tracker) = leaf_hash_fixture(2).await;
    let pool = LeafHashPool::new(1, Throttle::unlimited());
    let slots = Arc::new(Semaphore::new(1));
    let (tx, mut rx) = mpsc::channel(8);
    serve_leaf(&pool, &slots, &tx, &tables, root, &storage, &tracker);
    assert!(matches!(
        next_leaf_reply(&mut rx).await,
        Message::Hashes { .. }
    ));
    pool.jobs.acquire().await.unwrap().forget();
    pool.reads.set_limit(1);
    serve_leaf(&pool, &slots, &tx, &tables, root, &storage, &tracker);
    assert!(matches!(
        next_leaf_reply(&mut rx).await,
        Message::Hashes { .. }
    ));
}

#[tokio::test]
async fn leaf_hash_pool_permit_is_not_held_while_the_reply_waits_for_the_peer() {
    let (_tmp, tables, root, storage, _lengths, tracker) = leaf_hash_fixture(2).await;
    let pool = LeafHashPool::new(1, Throttle::unlimited());
    let slots = Arc::new(Semaphore::new(1));
    let (tx, mut rx) = mpsc::channel(1);
    assert!(tx.try_send(PeerCommand::Disconnect).is_ok());
    serve_leaf(&pool, &slots, &tx, &tables, root, &storage, &tracker);
    tokio::time::timeout(Duration::from_secs(5), async {
        while pool.cache.lock().entries.is_empty() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("piece is read and hashed");
    assert_eq!(pool.jobs.available_permits(), 1);
    assert!(matches!(rx.recv().await, Some(PeerCommand::Disconnect)));
    assert!(matches!(
        next_leaf_reply(&mut rx).await,
        Message::Hashes { .. }
    ));
}

#[tokio::test]
async fn parked_leaf_hash_requests_share_the_table_instead_of_copying_it() {
    let (_tmp, tables, root, storage, _lengths, tracker) = leaf_hash_fixture(2).await;
    let pool = LeafHashPool::new(0, Throttle::unlimited());
    let slots = Arc::new(Semaphore::new(1));
    let (tx, mut rx) = mpsc::channel(8);
    serve_leaf(&pool, &slots, &tx, &tables, root, &storage, &tracker);
    tokio::task::yield_now().await;
    assert_eq!(Arc::strong_count(&tables), 2);
    pool.jobs.add_permits(1);
    assert!(matches!(
        next_leaf_reply(&mut rx).await,
        Message::Hashes { .. }
    ));
}

#[test]
fn leaf_hash_cache_evicts_the_least_recently_used_piece_within_its_byte_budget() {
    let mut cache = LeafHashCache::default();
    let blocks = |n: usize| -> LeafBlocks { Arc::from(vec![Id32([0u8; 32]); n]) };
    let per_entry = LEAF_HASH_CACHE_BYTES / 32 / 2;
    cache.insert((0, 0), blocks(per_entry));
    cache.insert((0, 1), blocks(per_entry));
    assert!(cache.get((0, 0)).is_some());
    cache.insert((0, 2), blocks(per_entry));
    assert!(cache.get((0, 1)).is_none());
    assert!(cache.get((0, 0)).is_some());
    assert!(cache.get((0, 2)).is_some());
    assert!(cache.bytes <= LEAF_HASH_CACHE_BYTES);
    cache.insert((1, 0), blocks(LEAF_HASH_CACHE_BYTES / 32 + 1));
    assert!(cache.get((1, 0)).is_none());
}

#[test]
fn build_hash_response_serves_full_piece_layer() {
    let (tables, root) = make_v2_tables(4, 64 * 1024);
    let base = tables[0].piece_layer_base();
    let length = tables[0].piece_layer_padded_len();
    let expected = tables[0].serve_full_piece_layer().unwrap();

    match build_hash_response(Some(&tables), root.0, base, 0, length, 0) {
        Message::Hashes {
            pieces_root,
            base_layer,
            index,
            length: l,
            proof_layers,
            hashes,
        } => {
            assert_eq!(pieces_root, root.0);
            assert_eq!(base_layer, base);
            assert_eq!(index, 0);
            assert_eq!(l, length);
            assert_eq!(proof_layers, 0);
            assert_eq!(hashes.as_ref(), expected.as_slice());
        }
        other => panic!("expected Hashes, got {other:?}"),
    }
}

#[test]
fn build_hash_response_rejects_unknown_root() {
    let (tables, _root) = make_v2_tables(4, 64 * 1024);
    let bogus = [0xAAu8; 32];
    match build_hash_response(Some(&tables), bogus, 2, 0, 4, 0) {
        Message::HashReject { pieces_root, .. } => assert_eq!(pieces_root, bogus),
        _ => panic!("expected HashReject"),
    }
}

#[test]
fn build_hash_response_hybrid_torrent_served_via_tables() {
    let (tables, root) = make_v2_tables(4, 64 * 1024);
    let base = tables[0].piece_layer_base();
    let length = tables[0].piece_layer_padded_len();
    let expected = tables[0].serve_full_piece_layer().unwrap();

    match build_hash_response(Some(&tables), root.0, base, 0, length, 0) {
        Message::Hashes { hashes, .. } => {
            assert_eq!(
                hashes.as_ref(),
                expected.as_slice(),
                "hybrid torrent should serve piece layer via explicit tables"
            );
        }
        other => panic!("expected Hashes for hybrid torrent, got {other:?}"),
    }
}

#[test]
fn build_hash_response_rejects_when_no_tables() {
    match build_hash_response(None, [0u8; 32], 0, 0, 1, 0) {
        Message::HashReject { .. } => {}
        _ => panic!("expected HashReject for None tables"),
    }
}

#[test]
fn build_hash_response_rejects_partial_request() {
    let (tables, root) = make_v2_tables(4, 64 * 1024);
    match build_hash_response(Some(&tables), root.0, 2, 0, 4, 2) {
        Message::HashReject { .. } => {}
        _ => panic!("expected HashReject for proofs past the root"),
    }
    match build_hash_response(Some(&tables), root.0, 2, 2, 2, 1) {
        Message::Hashes { hashes, .. } => assert_eq!(hashes.len(), 3 * 32),
        other => panic!("expected Hashes for a proven range, got {other:?}"),
    }
    match build_hash_response(Some(&tables), root.0, 99, 0, 4, 0) {
        Message::HashReject { .. } => {}
        _ => panic!("expected HashReject for wrong base_layer"),
    }
}
