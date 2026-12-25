use super::*;

#[test]
fn oversized_totals_are_not_split() {
    let probe = |content_length| ProbeResult {
        content_length,
        etag: None,
        last_modified: None,
        suggested_filename: None,
        content_type: None,
        range_supported: true,
        final_url: None,
    };
    assert!(multi_chunk_eligible(
        &probe(8 * PIECE_SIZE),
        false,
        PIECE_SIZE
    ));
    assert!(multi_chunk_eligible(
        &probe(MAX_MULTI_CHUNK_LENGTH),
        false,
        PIECE_SIZE
    ));
    assert!(!multi_chunk_eligible(&probe(u64::MAX), false, PIECE_SIZE));
    assert!(!multi_chunk_eligible(&probe(u64::MAX), true, PIECE_SIZE));
    assert!(!multi_chunk_eligible(&probe(0), true, PIECE_SIZE));
    assert!(!multi_chunk_eligible(&probe(PIECE_SIZE), false, PIECE_SIZE));
}

#[test]
fn piece_queue_partitions_content_into_1mib_pieces() {
    let total = PIECE_SIZE * 3 + 7;
    let q = PieceQueue::new(total);
    assert_eq!(q.pieces.len(), 4);
    assert_eq!(q.pieces[0].offset, 0);
    assert_eq!(q.pieces[0].length, PIECE_SIZE as u32);
    assert_eq!(q.pieces[3].offset, PIECE_SIZE * 3);
    assert_eq!(q.pieces[3].length, 7);
    let sum: u64 = q.pieces.iter().map(|p| p.length as u64).sum();
    assert_eq!(sum, total);
}

#[test]
fn claim_marks_inflight_and_skips_busy_pieces() {
    let q = PieceQueue::new(PIECE_SIZE * 3);
    let a = q.claim_next().unwrap();
    let b = q.claim_next().unwrap();
    let c = q.claim_next().unwrap();
    assert_ne!(a, b);
    assert_ne!(b, c);
    assert!(q.claim_next().is_none(), "queue should be exhausted");
}

#[test]
fn release_returns_piece_to_pool_for_work_stealing() {
    let q = PieceQueue::new(PIECE_SIZE * 2);
    let a = q.claim_next().unwrap();
    let b = q.claim_next().unwrap();
    assert!(q.claim_next().is_none());
    q.release(a);
    let stolen = q.claim_next().unwrap();
    assert_eq!(stolen, a);
    q.complete(b);
    q.complete(a);
    assert!(q.claim_next().is_none());
}

#[test]
fn complete_prevents_reclaim() {
    let q = PieceQueue::new(PIECE_SIZE * 2);
    let a = q.claim_next().unwrap();
    q.complete(a);
    let b = q.claim_next().unwrap();
    assert_ne!(b, a, "completed piece must not be reclaimed");
    q.complete(b);
    assert!(q.claim_next().is_none());
}

#[test]
fn blacklist_is_a_preference_for_mirror_pool() {
    use super::super::uri_selector::Strategy;
    let pool = MirrorPool::new(
        vec!["http://a.test/f".to_string()],
        Strategy::Feedback,
        4,
        None,
    );
    for _ in 0..5 {
        pool.record_failure("a.test:80");
    }
    assert!(pool.has_live());
    let (idx, key) = pool.acquire().expect("sole mirror stays usable");
    assert_eq!(idx, 0);
    pool.release(&key);

    let pool = MirrorPool::new(
        vec!["http://a.test/f".to_string(), "http://b.test/f".to_string()],
        Strategy::Feedback,
        4,
        None,
    );
    for _ in 0..5 {
        pool.record_failure("a.test:80");
    }
    assert_eq!(pool.acquire().map(|p| p.0), Some(1));
}

#[test]
fn inorder_pool_skips_a_blacklisted_first_mirror() {
    use super::super::uri_selector::Strategy;
    let pool = MirrorPool::new(
        vec!["http://a.test/f".to_string(), "http://b.test/f".to_string()],
        Strategy::Inorder,
        4,
        None,
    );
    assert_eq!(pool.acquire().map(|p| p.0), Some(0));
    pool.release("a.test:80");
    for _ in 0..3 {
        pool.record_failure("a.test:80");
    }
    assert_eq!(pool.acquire().map(|p| p.0), Some(1));
}

fn two_mirror_pool() -> MirrorPool {
    MirrorPool::new(
        vec![
            "http://fast.test/f".to_string(),
            "http://slow.test/f".to_string(),
        ],
        super::super::uri_selector::Strategy::Feedback,
        16,
        None,
    )
}

fn lease_at(
    pool: &MirrorPool,
    piece: usize,
    mirror: usize,
    age: std::time::Duration,
    done: u32,
) -> CancellationToken {
    let stop = CancellationToken::new();
    pool.leases.lock().insert(
        piece,
        PieceLease {
            mirror,
            started: std::time::Instant::now() - age,
            start_completed: 0,
            length: PIECE_SIZE as u32,
            completed: Arc::new(AtomicU32::new(done)),
            stop: stop.clone(),
            watch: None,
        },
    );
    stop
}

fn picks(pool: &MirrorPool, n: usize) -> Vec<usize> {
    (0..n).map(|_| pool.acquire().unwrap().0).collect()
}

#[test]
fn unmeasured_mirrors_share_connections_evenly() {
    assert_eq!(picks(&two_mirror_pool(), 4), vec![0, 1, 0, 1]);
}

#[test]
fn connections_follow_measured_speed() {
    let pool = two_mirror_pool();
    pool.record_success("fast.test:80", 2_000_000, 1.0);
    pool.record_success("slow.test:80", 1_000_000, 1.0);
    let chosen = picks(&pool, 9);
    assert_eq!(chosen.iter().filter(|&&i| i == 0).count(), 6);
    assert_eq!(chosen.iter().filter(|&&i| i == 1).count(), 3);
}

#[test]
fn an_untested_mirror_counts_as_fast_as_the_best_measured_one() {
    let pool = MirrorPool::new(
        vec![
            "http://fast.test/f".to_string(),
            "http://slow.test/f".to_string(),
            "http://new.test/f".to_string(),
        ],
        super::super::uri_selector::Strategy::Feedback,
        16,
        None,
    );
    pool.record_success("fast.test:80", 1_000_000, 1.0);
    pool.record_success("slow.test:80", 10_000, 1.0);
    assert_eq!(picks(&pool, 4), vec![0, 2, 0, 2]);
}

#[test]
fn endgame_prefers_the_fastest_measured_mirror() {
    let pool = two_mirror_pool();
    pool.record_success("slow.test:80", 1_000_000, 1.0);
    pool.record_success("fast.test:80", 1_100_000, 1.0);
    assert_eq!(picks(&pool, 2), vec![0, 1]);
    pool.release("fast.test:80");
    pool.release("slow.test:80");
    pool.active.lock().insert("fast.test:80".to_string(), 5);
    assert_eq!(pool.acquire().map(|p| p.0), Some(1));
    pool.release("slow.test:80");
    pool.endgame.store(true, Ordering::Relaxed);
    assert_eq!(pool.acquire().map(|p| p.0), Some(0));
}

#[test]
fn a_crawling_mirror_sheds_connections_down_to_one() {
    let pool = two_mirror_pool();
    pool.record_success("fast.test:80", 4 * 1024 * 1024, 1.0);
    pool.active.lock().insert("fast.test:80".to_string(), 4);
    pool.active.lock().insert("slow.test:80".to_string(), 3);
    let stops: Vec<CancellationToken> = (0..3)
        .map(|i| lease_at(&pool, i, 1, std::time::Duration::from_secs(3), 96 * 1024))
        .collect();
    assert!(pool.rebalance_tick());
    assert_eq!(stops.iter().filter(|s| s.is_cancelled()).count(), 1);

    pool.active.lock().insert("slow.test:80".to_string(), 1);
    pool.leases.lock().retain(|_, l| !l.stop.is_cancelled());
    pool.leases.lock().remove(&2);
    let before = stops.iter().filter(|s| s.is_cancelled()).count();
    assert!(!pool.rebalance_tick(), "a mirror keeps its last connection");
    assert_eq!(stops.iter().filter(|s| s.is_cancelled()).count(), before);
}

#[test]
fn comparable_mirrors_keep_their_connections() {
    let pool = two_mirror_pool();
    pool.record_success("fast.test:80", 1024 * 1024, 1.0);
    pool.active.lock().insert("fast.test:80".to_string(), 1);
    pool.active.lock().insert("slow.test:80".to_string(), 3);
    let stops: Vec<CancellationToken> = (0..3)
        .map(|i| lease_at(&pool, i, 1, std::time::Duration::from_secs(2), 1200 * 1024))
        .collect();
    assert!(!pool.rebalance_tick());
    assert!(stops.iter().all(|s| !s.is_cancelled()));
}

#[test]
fn a_piece_crawling_on_a_slow_mirror_is_reclaimed_in_the_endgame() {
    let pool = two_mirror_pool();
    pool.endgame.store(true, Ordering::Relaxed);
    pool.record_success("fast.test:80", 10 * 1024 * 1024, 1.0);
    let first = lease_at(&pool, 1, 1, std::time::Duration::from_secs(3), 4096);
    let second = lease_at(&pool, 2, 1, std::time::Duration::from_secs(3), 8192);
    assert!(pool.rebalance_tick());
    assert!(first.is_cancelled() && second.is_cancelled());
    assert!(!pool.rebalance_tick(), "a piece is reclaimed once");
}

#[test]
fn young_leases_and_near_done_pieces_are_left_alone_in_the_endgame() {
    let pool = two_mirror_pool();
    pool.endgame.store(true, Ordering::Relaxed);
    pool.record_success("fast.test:80", 1024 * 1024, 1.0);
    let young = lease_at(&pool, 0, 1, std::time::Duration::from_millis(500), 0);
    let nearly = lease_at(
        &pool,
        1,
        1,
        std::time::Duration::from_secs(2),
        PIECE_SIZE as u32 - 200 * 1024,
    );
    assert!(!pool.rebalance_tick());
    assert!(!young.is_cancelled() && !nearly.is_cancelled());
}

#[test]
fn a_single_endpoint_never_rebalances() {
    let pool = MirrorPool::new(
        vec!["http://a.test/f".to_string(), "http://a.test/g".to_string()],
        super::super::uri_selector::Strategy::Feedback,
        4,
        None,
    );
    assert!(!pool.rebalance);
    let stop = lease_at(&pool, 0, 1, std::time::Duration::from_secs(3), 0);
    pool.endgame.store(true, Ordering::Relaxed);
    assert!(!pool.rebalance_tick());
    assert!(!stop.is_cancelled());
}

fn single_server_pool() -> MirrorPool {
    let pool = MirrorPool::new(
        vec!["http://a.test/f".to_string()],
        super::super::uri_selector::Strategy::Feedback,
        16,
        None,
    );
    pool.record_success("a.test:80", 4 * 1024 * 1024, 1.0);
    pool.endgame.store(true, Ordering::Relaxed);
    pool.idle.store(1, Ordering::Relaxed);
    pool
}

#[test]
fn a_silent_connection_on_the_only_server_is_reclaimed_once() {
    let pool = single_server_pool();
    let age = std::time::Duration::from_secs(6);
    pool.idle.store(0, Ordering::Relaxed);
    let stop = lease_at(&pool, 0, 0, age, 4096);
    pool.leases.lock().get_mut(&0).unwrap().start_completed = 4096;
    let now = std::time::Instant::now();
    assert!(pool.lagging_leases(now).is_empty(), "nobody is free");

    pool.idle.store(1, Ordering::Relaxed);
    let found = pool.lagging_leases(now);
    assert_eq!(found.len(), 1);
    assert!(!stop.is_cancelled(), "the link is checked first");
    assert!(pool.lagging_leases(now).is_empty(), "checked once");

    pool.recheck_lease(&found[0]);
    assert!(pool.lagging_leases(now).is_empty(), "asked again at once");
    assert!(pool.lagging_leases(now + RECLAIM_STALL).is_empty());
    let found = pool.lagging_leases(now + RECLAIM_RECHECK * 2);
    pool.stop_lease(&found[0]);
    assert!(stop.is_cancelled());

    let again = lease_at(&pool, 0, 0, age, 0);
    pool.stop_lease(&found[0]);
    assert!(!again.is_cancelled(), "a newer connection was stopped");
    let later = now + RECLAIM_RECHECK * 4;
    assert!(pool.lagging_leases(later).is_empty(), "reclaimed twice");
}

#[test]
fn a_crawling_connection_on_the_only_server_is_reclaimed() {
    for limit in [0u64, 8 * 1024 * 1024] {
        let pool = single_server_pool();
        pool.throttle.task().set_limit(limit);
        let age = std::time::Duration::from_secs(3);
        lease_at(&pool, 0, 0, age, 4096);
        lease_at(&pool, 1, 0, age, 4096);
        let start = std::time::Instant::now();
        assert!(pool.lagging_leases(start).is_empty());
        for (piece, bytes) in [(0, 8 * 1024), (1, 900 * 1024)] {
            pool.leases.lock()[&piece]
                .completed
                .store(bytes, Ordering::Relaxed);
        }
        let found = pool.lagging_leases(start + RECLAIM_RATE_WINDOW);
        let pieces: Vec<usize> = found.iter().map(|lagging| lagging.piece).collect();
        let expected: &[usize] = if limit == 0 { &[0] } else { &[] };
        assert_eq!(pieces, expected, "limit {limit}");
    }
}

#[test]
fn waiting_for_a_low_speed_limit_is_not_a_stall() {
    let pool = single_server_pool();
    pool.throttle.task().set_limit(4096);
    lease_at(&pool, 0, 0, std::time::Duration::from_secs(8), 0);
    assert!(pool.lagging_leases(std::time::Instant::now()).is_empty());
}

#[test]
fn a_piece_is_not_reclaimed_twice_between_mirrors() {
    let pool = two_mirror_pool();
    pool.endgame.store(true, Ordering::Relaxed);
    pool.record_success("fast.test:80", 10 * 1024 * 1024, 1.0);
    let age = std::time::Duration::from_secs(3);
    let first = lease_at(&pool, 0, 1, age, 0);
    assert!(pool.rebalance_tick());
    assert!(first.is_cancelled());
    let second = lease_at(&pool, 0, 1, age, 0);
    assert!(!pool.rebalance_tick());
    assert!(!second.is_cancelled());
}

#[test]
fn a_piece_that_stalls_on_its_second_mirror_moves_on() {
    let pool = two_mirror_pool();
    pool.endgame.store(true, Ordering::Relaxed);
    pool.record_success("fast.test:80", 10 * 1024 * 1024, 1.0);
    pool.record_success("slow.test:80", 1024 * 1024, 1.0);
    let age = std::time::Duration::from_secs(5);
    for mirror in [1, 0] {
        let stalled = lease_at(&pool, 0, mirror, age, 0);
        assert!(pool.rebalance_tick());
        assert!(stalled.is_cancelled());
    }
    lease_at(&pool, 0, 1, age, 0);
    assert!(!pool.rebalance_tick(), "every mirror had its turn");
}

#[test]
fn a_reclaim_that_finds_no_free_slot_is_left_for_later() {
    let pool = MirrorPool::new(
        vec![
            "http://fast.test/f".to_string(),
            "http://slow.test/f".to_string(),
        ],
        super::super::uri_selector::Strategy::Feedback,
        2,
        None,
    );
    pool.endgame.store(true, Ordering::Relaxed);
    pool.record_success("fast.test:80", 10 * 1024 * 1024, 1.0);
    pool.active.lock().insert("fast.test:80".to_string(), 1);
    let age = std::time::Duration::from_secs(3);
    let stops = [
        lease_at(&pool, 0, 1, age, 4096),
        lease_at(&pool, 1, 1, age, 4096),
    ];

    assert!(pool.rebalance_tick());
    let cancelled = stops.iter().filter(|s| s.is_cancelled()).count();
    assert_eq!(cancelled, 1, "only one fast slot is free");

    let left = usize::from(stops[0].is_cancelled());
    pool.end_lease(1 - left);
    assert!(pool.rebalance_tick());
    assert!(stops[left].is_cancelled());
}

#[test]
fn the_long_back_off_waits_until_every_mirror_is_failing() {
    let pool = two_mirror_pool();
    let delay = |error| pool.retry_delay(error, 3).as_secs();
    pool.record_failure(&pool.keys[0]);
    assert_eq!(delay("HTTP request failed: refused"), 3);
    pool.record_failure(&pool.keys[1]);
    assert_eq!(delay("HTTP request failed: refused"), 8);
    assert_eq!(delay("HTTP error: 503"), 3);
    pool.record_success(&pool.keys[1], 1, 1.0);
    assert_eq!(delay("HTTP request failed: refused"), 3);
}

#[test]
fn mirror_usage_counts_live_and_finished_bytes() {
    let pool = two_mirror_pool();
    let completed = Arc::new(AtomicU32::new(100));
    pool.lease(
        3,
        PieceLease {
            mirror: 1,
            started: std::time::Instant::now(),
            start_completed: 100,
            length: PIECE_SIZE as u32,
            completed: Arc::clone(&completed),
            stop: CancellationToken::new(),
            watch: None,
        },
    );
    completed.store(600, Ordering::Relaxed);
    assert_eq!(pool.mirror_usage(), vec![(0, 0, false), (500, 1, false)]);

    completed.store(900, Ordering::Relaxed);
    pool.end_lease(3);
    assert_eq!(pool.mirror_usage(), vec![(0, 0, false), (800, 0, false)]);

    for _ in 0..3 {
        pool.record_failure("fast.test:80");
    }
    assert_eq!(pool.mirror_usage()[0], (0, 0, true));
}

#[test]
fn tracker_reports_per_mirror_state_and_keeps_totals_after_detach() {
    let pool = Arc::new(two_mirror_pool());
    let tracker = MirrorTracker::default();
    assert!(tracker.snapshot().is_empty());
    {
        let _attached = tracker.attach(Arc::clone(&pool));
        let completed = Arc::new(AtomicU32::new(0));
        pool.lease(
            0,
            PieceLease {
                mirror: 0,
                started: std::time::Instant::now(),
                start_completed: 0,
                length: PIECE_SIZE as u32,
                completed: Arc::clone(&completed),
                stop: CancellationToken::new(),
                watch: None,
            },
        );
        completed.store(4096, Ordering::Relaxed);
        for _ in 0..3 {
            pool.record_failure("slow.test:80");
        }
        let live = tracker.snapshot();
        assert_eq!(live[0].uri, "http://fast.test/f");
        assert_eq!(
            (live[0].completed, live[0].connections, live[0].state),
            (4096, 1, MirrorState::Active)
        );
        assert_eq!(live[1].state, MirrorState::Failing);
    }
    let kept = tracker.snapshot();
    assert_eq!(
        (
            kept[0].completed,
            kept[0].connections,
            kept[0].speed,
            kept[0].state
        ),
        (4096, 0, 0, MirrorState::Idle)
    );
    assert_eq!(kept[1].state, MirrorState::Failing);

    tracker.clear();
    assert!(tracker.snapshot().is_empty());
}

#[test]
fn resolved_target_strips_headers_cross_origin() {
    use super::super::uri_selector::Strategy;
    let orig = "https://a.test/f".to_string();
    let pool = MirrorPool::new(
        vec![orig.clone()],
        Strategy::Feedback,
        4,
        Some((orig.clone(), "https://cdn.test/x?sig=1".to_string())),
    );
    let base = h(&[
        ("authorization", "Bearer t"),
        ("cookie", "a=b"),
        ("x-token", "secret"),
        ("user-agent", "ua"),
    ]);
    let (url, headers, cached) = pool.target(0, &base);
    assert!(cached);
    assert_eq!(url, "https://cdn.test/x?sig=1");
    assert!(headers.get("authorization").is_none());
    assert!(headers.get("cookie").is_none());
    assert!(headers.get("x-token").is_none());
    assert_eq!(headers.get("user-agent").unwrap(), "ua");

    pool.record_resolved(0, "https://a.test/other");
    pool.forget_resolved(0);
    let (url, headers, cached) = pool.target(0, &base);
    assert!(!cached);
    assert_eq!(url, orig);
    assert!(headers.get("authorization").is_some());

    pool.record_resolved(0, "https://a.test/real");
    let (_, headers, cached) = pool.target(0, &base);
    assert!(cached);
    assert!(headers.get("authorization").is_some());
}

#[test]
fn queue_reports_inflight_pieces() {
    let q = PieceQueue::new(PIECE_SIZE * 2);
    assert!(!q.has_inflight());
    let a = q.claim_next().unwrap();
    assert!(q.has_inflight());
    q.complete(a);
    assert!(!q.has_inflight());
}

#[test]
fn reclaim_stall_after_uses_explicit_limit_and_saturates_without_panic() {
    assert_eq!(reclaim_stall_after(0, 4), RECLAIM_STALL);
    let limit = 10 * 1024;
    let expected = std::time::Duration::from_secs_f64(
        4.0 * 4.0 * Throttle::quantum_for(limit) as f64 / limit as f64,
    );
    assert_eq!(reclaim_stall_after(limit, 4), expected.max(RECLAIM_STALL));
    assert_eq!(reclaim_stall_after(1, usize::MAX), std::time::Duration::MAX);

    use super::super::uri_selector::Strategy;
    let global = Arc::new(SpeedLimiter::new(1));
    let task = Arc::new(SpeedLimiter::new(0));
    let mut pool = MirrorPool::new(vec!["http://a.test/f".into()], Strategy::Feedback, 4, None);
    pool.throttle = Throttle::new(global.clone(), task);
    let now = std::time::Instant::now();
    let completed = Arc::new(AtomicU32::new(0));
    pool.leases.lock().insert(
        0,
        PieceLease {
            mirror: 0,
            started: now - std::time::Duration::from_secs(60),
            start_completed: 0,
            completed,
            length: PIECE_SIZE as u32,
            stop: CancellationToken::new(),
            watch: None,
        },
    );
    pool.endgame.store(true, Ordering::Release);
    pool.idle.store(1, Ordering::Release);
    assert!(pool.lagging_leases(now).is_empty());
    global.set_limit(0);
    assert_eq!(pool.lagging_leases(now).len(), 1);
}
