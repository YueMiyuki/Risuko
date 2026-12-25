use super::*;

async fn dht_round_with(
    announces: Vec<Option<bool>>,
    peers_per_lookup: usize,
) -> (Option<Vec<bool>>, Vec<SocketAddr>) {
    let targets: Vec<(Id20, Option<u16>)> = (0..announces.len() as u8)
        .map(|i| (Id20([i; 20]), Some(6881)))
        .collect();
    let (peer_tx, mut peer_rx) = mpsc::channel(16);
    let generation = GenerationToken::new();
    let outcomes = std::cell::RefCell::new(announces.into_iter());
    let announced = tokio::time::timeout(
        Duration::from_secs(60),
        dht_poll_round(
            &targets,
            &peer_tx,
            &generation,
            |_| {},
            |_, port| {
                assert_eq!(port, Some(6881));
                let outcome = outcomes.borrow_mut().next().unwrap();
                let (tx, rx) = mpsc::unbounded_channel();
                let (done_tx, done_rx) = oneshot::channel();
                for _ in 0..peers_per_lookup {
                    tx.send(test_peer(6881)).unwrap();
                }
                drop(tx);
                if let Some(sent) = outcome {
                    done_tx.send(sent).unwrap();
                }
                (rx, done_rx)
            },
        ),
    )
    .await
    .expect("round did not finish");
    drop(peer_tx);
    let mut found = Vec::new();
    while let Some(envelope) = peer_rx.recv().await {
        assert_eq!(envelope.candidate.source, PeerSource::Dht);
        found.push(envelope.candidate.addr);
    }
    (announced, found)
}

#[tokio::test(start_paused = true)]
async fn a_dht_round_reports_which_lookups_sent_an_announce() {
    let (announced, found) = dht_round_with(vec![Some(true)], 1).await;
    assert_eq!(announced, Some(vec![true]));
    assert_eq!(found.len(), 1);

    let (announced, _) = dht_round_with(vec![Some(false)], 3).await;
    assert_eq!(
        announced,
        Some(vec![false]),
        "peers alone are not an announce"
    );

    let (announced, _) = dht_round_with(vec![None], 0).await;
    assert_eq!(announced, Some(vec![false]), "a lookup that never settled");

    let (announced, found) = dht_round_with(vec![Some(true), Some(true)], 1).await;
    assert_eq!(announced, Some(vec![true, true]));
    assert_eq!(found.len(), 2);

    let (announced, _) = dht_round_with(vec![Some(true), Some(false)], 1).await;
    assert_eq!(announced, Some(vec![true, false]));
}

#[test]
fn a_hybrid_hash_that_failed_to_announce_does_not_make_its_sibling_repeat() {
    let hashes = [Id20([1; 20]), Id20([2; 20])];
    let t0 = Instant::now();
    let minutes = |m: u64| t0 + Duration::from_secs(m * 60);
    let mut last = vec![None; 2];

    let targets = dht_announce_targets(&hashes, &last, 6881, t0);
    assert_eq!(targets, [(hashes[0], Some(6881)), (hashes[1], Some(6881))]);
    record_dht_announces(&mut last, &targets, &[true, false], t0);
    assert_eq!(last, [Some(t0), None]);

    let targets = dht_announce_targets(&hashes, &last, 6881, minutes(2));
    assert_eq!(targets, [(hashes[0], None), (hashes[1], Some(6881))]);
    record_dht_announces(&mut last, &targets, &[true, true], minutes(2));
    assert_eq!(last, [Some(t0), Some(minutes(2))]);

    let targets = dht_announce_targets(&hashes, &last, 6881, minutes(16));
    assert_eq!(targets, [(hashes[0], Some(6881)), (hashes[1], None)]);
}

#[tokio::test(start_paused = true)]
async fn a_dht_burst_is_dialed_highest_priority_first() {
    let ranker = elected_ranker();
    let pool = priority_pool(12);
    let mut burst = pool.clone();
    burst.reverse();
    let (tx, rx) = mpsc::unbounded_channel();
    for addr in &burst {
        tx.send(*addr).unwrap();
    }
    drop(tx);
    let (done_tx, done_rx) = oneshot::channel();
    done_tx.send(true).unwrap();
    let lookup = std::cell::RefCell::new(Some((rx, done_rx)));
    let (peer_tx, mut peer_rx) = mpsc::channel(32);
    let announced = tokio::time::timeout(
        Duration::from_secs(60),
        dht_poll_round(
            &[(Id20([1; 20]), None)],
            &peer_tx,
            &GenerationToken::new(),
            |burst| ranker.order_batch(burst),
            |_, _| lookup.borrow_mut().take().unwrap(),
        ),
    )
    .await
    .expect("round did not finish");
    assert_eq!(announced, Some(vec![true]));
    drop(peer_tx);
    let mut found = Vec::new();
    while let Some(envelope) = peer_rx.recv().await {
        found.push(envelope.candidate.addr);
    }
    assert_eq!(found, pool);
}

#[tokio::test(start_paused = true)]
async fn a_streamed_dht_peer_is_never_held_back_to_fill_a_burst() {
    let ranker = elected_ranker();
    let pool = priority_pool(2);
    let (tx, rx) = mpsc::unbounded_channel();
    let (done_tx, done_rx) = oneshot::channel();
    let lookup = std::cell::RefCell::new(Some((rx, done_rx)));
    let (peer_tx, mut peer_rx) = mpsc::channel(8);
    let generation = GenerationToken::new();
    let round = dht_poll_round(
        &[(Id20([1; 20]), None)],
        &peer_tx,
        &generation,
        |burst| ranker.order_batch(burst),
        |_, _| lookup.borrow_mut().take().unwrap(),
    );
    let drive = async {
        for addr in [pool[1], pool[0]] {
            tx.send(addr).unwrap();
            let envelope = tokio::time::timeout(Duration::from_secs(5), peer_rx.recv())
                .await
                .expect("peer was held back")
                .expect("channel closed");
            assert_eq!(envelope.candidate.addr, addr);
        }
        drop(tx);
        done_tx.send(true).unwrap();
    };
    let (announced, ()) = tokio::time::timeout(Duration::from_secs(60), async {
        tokio::join!(round, drive)
    })
    .await
    .expect("round did not finish");
    assert_eq!(announced, Some(vec![true]));
}

#[tokio::test(start_paused = true)]
async fn a_dht_round_stops_when_the_torrent_stops_listening() {
    let (peer_tx, peer_rx) = mpsc::channel(1);
    drop(peer_rx);
    let announced = tokio::time::timeout(
        Duration::from_secs(60),
        dht_poll_round(
            &[(Id20([1; 20]), None)],
            &peer_tx,
            &GenerationToken::new(),
            |_| {},
            |_, _| {
                let (tx, rx) = mpsc::unbounded_channel();
                tx.send(test_peer(6881)).unwrap();
                (rx, oneshot::channel().1)
            },
        ),
    )
    .await
    .expect("round did not finish");
    assert_eq!(announced, None);
}

async fn dht_wait_secs(
    pace: &watch::Sender<DhtPace>,
    early_retry: Option<u64>,
    change_after: u64,
    change: impl FnOnce(&mut DhtPace),
) -> (bool, u64) {
    let mut rx = pace.subscribe();
    let mut resumed_at = pace.borrow().resume_at;
    let started = tokio::time::Instant::now();
    let early_retry = early_retry.map(Duration::from_secs);
    let wait = wait_for_dht_round(&mut rx, &mut resumed_at, early_retry);
    tokio::pin!(wait);
    let resumed = tokio::select! {
        resumed = &mut wait => resumed,
        _ = tokio::time::sleep(Duration::from_secs(change_after)) => {
            pace.send_modify(change);
            wait.await
        }
    };
    (resumed.unwrap(), started.elapsed().as_secs())
}

#[tokio::test(start_paused = true)]
async fn a_relaxed_dht_poller_looks_again_once_its_swarm_collapses() {
    let pace = watch::channel(DhtPace::default()).0;
    pace.send_modify(|pace| pace.relaxed = true);
    let (_, took) = dht_wait_secs(&pace, None, 60, |pace| pace.relaxed = false).await;
    assert!((120..=150).contains(&took), "{took}");

    pace.send_modify(|pace| pace.relaxed = true);
    let (_, took) = dht_wait_secs(&pace, None, 400, |pace| pace.relaxed = false).await;
    assert_eq!(took, 400);

    pace.send_modify(|pace| pace.relaxed = true);
    let (_, took) = dht_wait_secs(&pace, Some(10), 3600, |_| {}).await;
    assert!((900..=960).contains(&took), "{took}");
}

#[tokio::test(start_paused = true)]
async fn an_empty_dht_round_is_retried_early() {
    let pace = watch::channel(DhtPace::default()).0;
    let (_, took) = dht_wait_secs(&pace, Some(10), 3600, |_| {}).await;
    assert_eq!(took, 10);
    let (_, took) = dht_wait_secs(&pace, None, 3600, |_| {}).await;
    assert!((120..=150).contains(&took), "{took}");
}

#[tokio::test(start_paused = true)]
async fn waking_from_sleep_brings_the_next_dht_round_forward() {
    let pace = watch::channel(DhtPace::default()).0;
    pace.send_modify(|pace| pace.relaxed = true);
    let resume_at = tokio::time::Instant::now() + Duration::from_secs(80);
    let (resumed, took) = dht_wait_secs(&pace, None, 60, |pace| {
        pace.resume_at = Some(resume_at);
    })
    .await;
    assert!(resumed);
    assert_eq!(took, 80);

    let mut rx = pace.subscribe();
    let mut resumed_at = None;
    let resumed = wait_for_dht_round(&mut rx, &mut resumed_at, None).await;
    assert_eq!(resumed, Some(true), "woke while the round was running");
}

#[tokio::test(start_paused = true)]
async fn another_wake_does_not_put_off_the_dht_round() {
    let pace = watch::channel(DhtPace::default()).0;
    let mut rx = pace.subscribe();
    let mut resumed_at = None;
    let started = tokio::time::Instant::now();
    let wait = wait_for_dht_round(&mut rx, &mut resumed_at, None);
    let wakes = async {
        loop {
            let resume_at = tokio::time::Instant::now() + Duration::from_secs(30);
            pace.send_modify(|pace| pace.resume_at = Some(resume_at));
            tokio::time::sleep(Duration::from_secs(5)).await;
        }
    };
    tokio::select! {
        resumed = wait => assert_eq!(resumed, Some(true)),
        _ = wakes => {}
        _ = tokio::time::sleep(Duration::from_secs(3600)) => panic!("the round was put off"),
    }
    assert_eq!(started.elapsed().as_secs(), 30);
}

#[test]
fn suspended_time_is_noticed_even_when_it_comes_in_short_slices() {
    let secs = Duration::from_secs;
    let tick = Duration::from_millis(500);
    let mut wall = SystemTime::UNIX_EPOCH + secs(1_000_000);
    let mut watch = SleepWatch::new(wall);
    let mut pass = |by: Duration| {
        wall += by;
        watch.observe(wall, tick)
    };
    assert_eq!(pass(tick), None);
    assert_eq!(pass(secs(3600) + tick), Some(secs(3600)));
    assert_eq!(pass(secs(25) + tick), None);
    assert_eq!(pass(secs(25) + tick), None);
    assert_eq!(pass(secs(25) + tick), Some(secs(75)));
    for _ in 0..100 {
        assert_eq!(pass(secs(1) + tick), None, "clock jitter is not sleep");
    }
    let earlier = SystemTime::UNIX_EPOCH;
    assert_eq!(watch.observe(earlier, tick), None, "the clock stepped back");
}

#[test]
fn enqueue_skips_blocked_peer() {
    let mut list = BlockList::default();
    list.replace(&[test_peer(6881).ip().to_string()]);
    let mut queues = PeerQueues::default();
    let mut known_addrs = HashSet::new();
    assert!(!enqueue_peer_candidate(
        test_peer(6881),
        false,
        &mut queues,
        &mut known_addrs,
        &RwLock::new(list),
    ));
    assert!(queues.priority.is_empty());
    assert!(queues.backlog.is_empty());
    assert!(known_addrs.is_empty());
}
