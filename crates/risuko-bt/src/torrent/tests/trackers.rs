use super::*;

#[test]
fn deselecting_a_file_drops_its_idle_partial_pieces() {
    let lengths = Lengths::new(
        4 * crate::core::CHUNK_SIZE as u64,
        2 * crate::core::CHUNK_SIZE,
    )
    .unwrap();
    let mut pieces = PieceTracker::new(lengths);
    let mut chunks = ChunkTracker::new(lengths);
    let p0 = lengths.validate_piece(0).unwrap();
    let p1 = lengths.validate_piece(1).unwrap();
    let first = chunks.next_chunk(p0, 1).unwrap();
    chunks.mark_received(first.info);
    let _live = chunks.next_chunk(p1, 2).unwrap();
    let mut assemblies = HashMap::from([(
        0,
        PieceAssembly {
            buf: vec![0; 2 * crate::core::CHUNK_SIZE as usize],
            sources: vec![Some(ChunkSource::Peer("192.0.2.9".parse().unwrap())), None],
            completed: false,
        },
    )]);

    drop_unwanted_partial_pieces(&pieces, &mut chunks, &mut assemblies, &lengths);
    assert!(chunks.is_tracked(0) && chunks.is_tracked(1));

    pieces.set_wanted(vec![false, false]);
    drop_unwanted_partial_pieces(&pieces, &mut chunks, &mut assemblies, &lengths);
    assert!(!chunks.is_tracked(0));
    assert!(assemblies.is_empty());
    assert!(chunks.is_tracked(1));
}

#[test]
fn tracker_intervals_and_failures_are_bounded() {
    let secs = Duration::from_secs;
    assert_eq!(clamp_tracker_interval(secs(1), None), TRACKER_MIN_INTERVAL);
    assert_eq!(
        clamp_tracker_interval(secs(24 * 60 * 60), None),
        TRACKER_MAX_INTERVAL
    );
    assert_eq!(clamp_tracker_interval(secs(3600), None), secs(3600));
    assert_eq!(clamp_tracker_interval(secs(7200), None), secs(7200));
    assert_eq!(
        clamp_tracker_interval(secs(900), Some(secs(3600))),
        secs(3600)
    );
    assert_eq!(clamp_tracker_interval(secs(900), Some(secs(10))), secs(900));
    assert_eq!(
        clamp_tracker_interval(secs(900), Some(secs(365 * 24 * 60 * 60))),
        TRACKER_MAX_INTERVAL
    );
    assert_eq!(tracker_retry_delay(1), secs(15));
    assert_eq!(tracker_retry_delay(2), secs(30));
    assert_eq!(tracker_retry_delay(5), secs(300));
    assert!(tracker_retry_delay(12) >= secs(30 * 60));
    assert_eq!(tracker_retry_delay(99), secs(3600));
    let mut previous = Duration::ZERO;
    for failures in 1..=20 {
        let delay = tracker_retry_delay(failures);
        assert!(delay >= previous);
        previous = delay;
    }
}

#[test]
fn announce_event_follows_started_then_completed() {
    let mut entry =
        tracker_url_states(&["https://t.example/announce".to_string()], Instant::now()).remove(0);
    assert_eq!(announce_event(&entry, false), AnnounceEvent::Started);
    assert_eq!(announce_event(&entry, true), AnnounceEvent::Started);
    entry.started_sent = true;
    assert_eq!(announce_event(&entry, false), AnnounceEvent::None);
    assert_eq!(announce_event(&entry, true), AnnounceEvent::Completed);
    entry.completed_sent = true;
    assert_eq!(announce_event(&entry, true), AnnounceEvent::None);
}

#[test]
fn normalize_tracker_urls_dedupes_against_existing_and_self() {
    let existing = vec!["udp://a.example:80/announce".to_string()];
    let added = normalize_tracker_urls(
        vec![
            "udp://a.example:80/announce".to_string(),
            "http://b.example/announce\nhttp://b.example/announce".to_string(),
            "http://c.example/announce,udp://d.example:6969/announce".to_string(),
        ],
        &existing,
    );
    assert_eq!(
        added,
        vec![
            "http://b.example/announce".to_string(),
            "http://c.example/announce".to_string(),
            "udp://d.example:6969/announce".to_string(),
        ]
    );
}

#[test]
fn lifecycle_generation_invalidates_stale_worker_results() {
    let token = GenerationToken::new();
    let first = token.current();
    assert!(token.is_current(first));
    let second = token.bump();
    assert!(!token.is_current(first));
    assert!(token.is_current(second));
}

#[test]
fn tracker_lifecycle_preserves_events_and_promoted_url_across_restart() {
    let hash = Id20::new([9; 20]);
    let tiers = vec![vec![
        "https://one.example/announce".to_string(),
        "https://two.example/announce".to_string(),
    ]];
    let mut lifecycle = TrackerLifecycle::default();
    {
        let state = lifecycle.run_state(hash, &tiers);
        state.tiers[0][1].started_sent = true;
        let promoted = state.tiers[0].remove(1);
        state.tiers[0].insert(0, promoted);
    }
    let restored = lifecycle.run_state(hash, &tiers);
    assert_eq!(restored.tiers[0][0].url, "https://two.example/announce");
    assert!(restored.tiers[0][0].started_sent);
    lifecycle.append_tier(&["https://new.example/announce".to_string()]);
    assert_eq!(lifecycle.run_state(hash, &tiers).tiers.len(), 2);
}

#[test]
fn appended_tier_reaches_a_poller_that_builds_its_state_late() {
    let hash = Id20::new([4; 20]);
    let old = vec![vec!["https://one.example/announce".to_string()]];
    let added = vec!["https://new.example/announce".to_string()];
    let mut lifecycle = TrackerLifecycle::default();
    let wake = lifecycle.subscribe();
    lifecycle.append_tier(&added);
    assert!(wake.has_changed().unwrap());
    assert_eq!(lifecycle.run_state(hash, &old).tiers.len(), 2);
    let mut fresh = TrackerLifecycle::default();
    fresh.append_tier(&added);
    let both = vec![old[0].clone(), added.clone()];
    assert_eq!(fresh.run_state(hash, &both).tiers.len(), 2);
}

#[tokio::test]
async fn public_torrent_announces_to_every_tier_concurrently() {
    let (hung_addr, hung_task) = hung_tracker().await;
    let (live_addr, live_task) = serve_tracker(
        b"d8:intervali1800e5:peers6:\x7f\x00\x00\x01\x1a\xe1e",
        |_| {},
    )
    .await;
    let (tx, mut rx) = mpsc::channel(8);
    let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
    let mut pollers = spawn_tracker_tier_pollers(
        tracker_ctx(
            tx,
            stats,
            Arc::new(Mutex::new(TrackerLifecycle::default())),
            None,
        ),
        vec![
            vec![format!("http://{hung_addr}/announce")],
            vec![format!("http://{live_addr}/announce")],
        ],
        &[Id20::new([1; 20])],
    );
    let envelope = tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("live tracker must answer while the first tier hangs")
        .expect("peer channel open");
    assert_eq!(envelope.candidate.addr.port(), 6881);
    pollers.shutdown(false).await;
    hung_task.abort();
    live_task.abort();
}

async fn recording_tracker() -> (
    SocketAddr,
    mpsc::UnboundedReceiver<String>,
    tokio::task::JoinHandle<()>,
) {
    scripted_tracker(b"d8:intervali1800e5:peers0:e").await
}

async fn serve_tracker(
    body: &'static [u8],
    on_request: impl Fn(String) + Send + 'static,
) -> (SocketAddr, tokio::task::JoinHandle<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let mut buf = [0u8; 4096];
            let n = socket.read(&mut buf).await.unwrap_or(0);
            let request = String::from_utf8_lossy(&buf[..n]);
            on_request(request.lines().next().unwrap_or_default().to_string());
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = socket.write_all(head.as_bytes()).await;
            let _ = socket.write_all(body).await;
        }
    });
    (addr, task)
}

async fn scripted_tracker(
    body: &'static [u8],
) -> (
    SocketAddr,
    mpsc::UnboundedReceiver<String>,
    tokio::task::JoinHandle<()>,
) {
    let (line_tx, line_rx) = mpsc::unbounded_channel();
    let (addr, task) = serve_tracker(body, move |line| {
        let _ = line_tx.send(line);
    })
    .await;
    (addr, line_rx, task)
}

async fn hung_tracker() -> (SocketAddr, tokio::task::JoinHandle<()>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let task = tokio::spawn(async move {
        let mut held = Vec::new();
        while let Ok((socket, _)) = listener.accept().await {
            held.push(socket);
        }
    });
    (addr, task)
}

const RANKED_TRACKER_PORT: u16 = 51413;

fn rank_direct_announces_on_the_test_port(route: Route, port: u16) -> PeerRanker {
    if route == Route::Direct && port == RANKED_TRACKER_PORT {
        elected_ranker()
    } else {
        PeerRanker::default()
    }
}

#[tokio::test]
async fn both_tracker_pollers_hand_peers_over_highest_priority_first() {
    for private in [true, false] {
        let pool = priority_pool(12);
        let mut body = b"d8:intervali1800e5:peers72:".to_vec();
        for addr in pool.iter().rev() {
            let SocketAddr::V4(addr) = addr else {
                panic!("the pool is IPv4 only")
            };
            body.extend_from_slice(&addr.ip().octets());
            body.extend_from_slice(&addr.port().to_be_bytes());
        }
        body.push(b'e');
        let (tracker, _lines, server) = scripted_tracker(Box::leak(body.into_boxed_slice())).await;
        let (tx, mut rx) = mpsc::channel(32);
        let (tier_tx, _tier_rx) = mpsc::channel(1);
        let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
        let mut pollers = spawn_tracker_tier_pollers(
            TrackerCtx {
                port: RANKED_TRACKER_PORT,
                ranker_for: rank_direct_announces_on_the_test_port,
                ..tracker_ctx(
                    tx,
                    stats,
                    Arc::new(Mutex::new(TrackerLifecycle::default())),
                    private.then_some(tier_tx),
                )
            },
            vec![vec![format!("http://{tracker}/announce")]],
            &[Id20::new([1; 20])],
        );
        let mut found = Vec::new();
        while found.len() < pool.len() {
            let envelope = tokio::time::timeout(Duration::from_secs(10), rx.recv())
                .await
                .unwrap_or_else(|_| panic!("private={private}: tracker peers never arrived"))
                .expect("peer channel open");
            found.push(envelope.candidate.addr);
        }
        tokio::time::timeout(Duration::from_secs(10), pollers.shutdown(false))
            .await
            .unwrap();
        server.abort();
        assert_eq!(found, pool, "private={private}");
    }
}

async fn announce_lines(private: bool, finished_at_start: bool, finish_later: bool) -> Vec<String> {
    let (addr, mut lines, server) = recording_tracker().await;
    let (tx, _rx) = mpsc::channel(8);
    let (tier_tx, _tier_rx) = mpsc::channel(1);
    let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
    stats.lock().finished = finished_at_start;
    let lifecycle = Arc::new(Mutex::new(TrackerLifecycle::default()));
    let mut pollers = spawn_tracker_tier_pollers(
        tracker_ctx(
            tx,
            Arc::clone(&stats),
            Arc::clone(&lifecycle),
            private.then_some(tier_tx),
        ),
        vec![vec![format!("http://{addr}/announce")]],
        &[Id20::new([1; 20])],
    );
    let first = tokio::time::timeout(Duration::from_secs(5), lines.recv())
        .await
        .expect("started announce")
        .expect("line");
    let mut seen = vec![first];
    if finish_later {
        stats.lock().finished = true;
    }
    tokio::time::sleep(Duration::from_millis(100)).await;
    lifecycle.lock().announce_now(finish_later);
    if let Ok(Some(line)) = tokio::time::timeout(Duration::from_secs(3), lines.recv()).await {
        seen.push(line);
    }
    pollers.shutdown(false).await;
    server.abort();
    seen
}

#[tokio::test]
async fn torrent_complete_at_start_owes_no_completed_event() {
    for private in [false, true] {
        let seen = announce_lines(private, true, false).await;
        assert!(seen[0].contains("event=started"), "{seen:?}");
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(!seen[1].contains("event="), "{seen:?}");
    }
}

#[tokio::test]
async fn completion_during_the_session_announces_completed_at_once() {
    for private in [false, true] {
        let seen = announce_lines(private, false, true).await;
        assert!(seen[0].contains("event=started"), "{seen:?}");
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert!(seen[1].contains("event=completed"), "{seen:?}");
    }
}

async fn failing_tracker() -> (
    SocketAddr,
    Arc<std::sync::atomic::AtomicUsize>,
    tokio::task::JoinHandle<()>,
) {
    let hits = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counted = Arc::clone(&hits);
    let (addr, task) = serve_tracker(b"d14:failure reason4:nopee", move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
    })
    .await;
    (addr, hits, task)
}

fn private_pollers(
    tiers: Vec<Vec<String>>,
    tier_tx: TierChangeTx,
) -> (TrackerPollers, mpsc::Receiver<PeerEnvelope>) {
    let (tx, rx) = mpsc::channel(8);
    let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
    let pollers = spawn_tracker_tier_pollers(
        tracker_ctx(
            tx,
            stats,
            Arc::new(Mutex::new(TrackerLifecycle::default())),
            Some(tier_tx),
        ),
        tiers,
        &[Id20::new([1; 20])],
    );
    (pollers, rx)
}

async fn wait_for_first_hit(hits: &std::sync::atomic::AtomicUsize) {
    eventually("the tracker to be contacted", || {
        hits.load(Ordering::SeqCst) > 0
    })
    .await;
}

#[tokio::test]
async fn failing_private_tracker_backs_off_instead_of_hot_looping() {
    let (addr, hits, server) = failing_tracker().await;
    let (tier_tx, mut tier_rx) = mpsc::channel(8);
    let (mut pollers, _rx) =
        private_pollers(vec![vec![format!("http://{addr}/announce")]], tier_tx);
    wait_for_first_hit(&hits).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    tokio::time::timeout(Duration::from_secs(10), pollers.shutdown(false))
        .await
        .unwrap();
    server.abort();
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    assert!(tier_rx.try_recv().is_err());
}

#[tokio::test]
async fn failing_private_tiers_neither_flip_nor_disconnect_peers() {
    let (first, first_hits, first_server) = failing_tracker().await;
    let (second, second_hits, second_server) = failing_tracker().await;
    let (tier_tx, mut tier_rx) = mpsc::channel(8);
    let (mut pollers, _rx) = private_pollers(
        vec![
            vec![format!("http://{first}/announce")],
            vec![format!("http://{second}/announce")],
        ],
        tier_tx,
    );
    wait_for_first_hit(&first_hits).await;
    wait_for_first_hit(&second_hits).await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    tokio::time::timeout(Duration::from_secs(10), pollers.shutdown(false))
        .await
        .unwrap();
    first_server.abort();
    second_server.abort();
    assert_eq!(first_hits.load(Ordering::SeqCst), 1);
    assert_eq!(second_hits.load(Ordering::SeqCst), 1);
    assert!(tier_rx.try_recv().is_err());
}

#[tokio::test]
async fn private_tier_leaves_siblings_dormant_after_the_first_tracker_answers() {
    let (first, mut first_lines, first_server) = recording_tracker().await;
    let (second, mut second_lines, second_server) = recording_tracker().await;
    let (tier_tx, _tier_rx) = mpsc::channel(8);
    let (mut pollers, _rx) = private_pollers(
        vec![vec![
            format!("http://{first}/announce"),
            format!("http://{second}/announce"),
        ]],
        tier_tx,
    );
    let first_line = tokio::time::timeout(Duration::from_secs(5), first_lines.recv())
        .await
        .expect("first tracker announce")
        .expect("line");
    assert!(first_line.contains("event=started"), "{first_line}");
    assert!(
        tokio::time::timeout(Duration::from_millis(1000), second_lines.recv())
            .await
            .is_err(),
        "the sibling must stay dormant while the first tracker works"
    );
    tokio::time::timeout(Duration::from_secs(10), pollers.shutdown(false))
        .await
        .unwrap();
    first_server.abort();
    second_server.abort();
}

fn run_state_of(tiers: &[&[&str]], now: Instant) -> TrackerRunState {
    TrackerRunState {
        tiers: tiers
            .iter()
            .map(|tier| {
                let urls: Vec<String> = tier.iter().map(|url| url.to_string()).collect();
                tracker_url_states(&urls, now)
            })
            .collect(),
        last_successful_tier: None,
        starved: false,
    }
}

fn ok_response(interval_secs: u64) -> AnnounceResponse {
    AnnounceResponse {
        interval: Duration::from_secs(interval_secs),
        peers: Vec::new(),
        min_interval: None,
        seeders: None,
        leechers: None,
        tracker_id: None,
        warning: None,
        external_ip: None,
    }
}

fn settle_ok(state: &mut TrackerRunState, tier: usize, url: &str, now: Instant) -> bool {
    state.settle_tier_success(
        tier,
        url,
        AnnounceEvent::Started,
        false,
        false,
        &ok_response(1800),
        now,
    )
}

struct TrackerLogCapture(Arc<Mutex<Vec<String>>>);

impl tracing::Subscriber for TrackerLogCapture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }

    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }

    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}

    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}

    fn event(&self, event: &tracing::Event<'_>) {
        struct Message(String);
        impl tracing::field::Visit for Message {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                if field.name() == "message" {
                    self.0 = format!("{value:?}");
                }
            }
        }
        let mut message = Message(String::new());
        event.record(&mut message);
        if message.0.starts_with("tracker ") {
            self.0.lock().push(message.0);
        }
    }

    fn enter(&self, _: &tracing::span::Id) {}

    fn exit(&self, _: &tracing::span::Id) {}
}

#[test]
fn only_loopback_trackers_forward_loopback_peers() {
    let peers = || -> Vec<SocketAddr> {
        ["203.0.113.5:6881", "127.0.0.1:6379", "192.168.1.10:6881"]
            .iter()
            .map(|raw| raw.parse().unwrap())
            .collect()
    };
    let mut from_public = peers();
    retain_tracker_peers("http://tracker.example/announce", &mut from_public);
    assert_eq!(
        from_public,
        vec![
            "203.0.113.5:6881".parse::<SocketAddr>().unwrap(),
            "192.168.1.10:6881".parse().unwrap(),
        ]
    );
    let mut from_loopback = peers();
    retain_tracker_peers("http://127.0.0.1:8000/announce", &mut from_loopback);
    assert_eq!(from_loopback, peers());
}

#[tokio::test]
async fn announce_logs_never_carry_tracker_paths_or_query_secrets() {
    let captured = Arc::new(Mutex::new(Vec::new()));
    let capture = tracing::Dispatch::new(TrackerLogCapture(Arc::clone(&captured)));
    // a lone live dispatch makes other threads register new callsites as never interested
    let _second_dispatch = tracing::Dispatch::new(tracing::subscriber::NoSubscriber::default());
    let _capture = tracing::dispatcher::set_default(&capture);
    let mut hosts = Vec::new();
    for private in [false, true] {
        let (ok, mut ok_lines, ok_server) = recording_tracker().await;
        let (bad, bad_hits, bad_server) = failing_tracker().await;
        hosts.push((ok, bad));
        let (tx, _rx) = mpsc::channel(8);
        let (tier_tx, _tier_rx) = mpsc::channel(8);
        let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
        let lifecycle = Arc::new(Mutex::new(TrackerLifecycle::default()));
        let mut pollers = spawn_tracker_tier_pollers(
            tracker_ctx(
                tx,
                Arc::clone(&stats),
                Arc::clone(&lifecycle),
                private.then_some(tier_tx),
            ),
            vec![
                vec!["ws://127.0.0.1:1/SECRETPATH/announce?passkey=SECRETKEY".to_string()],
                vec![format!(
                    "http://{bad}/SECRETPATH/announce?passkey=SECRETKEY"
                )],
                vec![format!("http://{ok}/SECRETPATH/announce?passkey=SECRETKEY")],
            ],
            &[Id20::new([1; 20])],
        );
        tokio::time::timeout(Duration::from_secs(5), ok_lines.recv())
            .await
            .expect("announce")
            .expect("line");
        wait_for_started(&lifecycle).await;
        assert!(bad_hits.load(Ordering::SeqCst) >= 1);
        let failed = format!("ANNOUNCE fail url=http://{bad} ");
        let deadline = Instant::now() + Duration::from_secs(5);
        while !captured.lock().iter().any(|line| line.contains(&failed)) {
            assert!(Instant::now() < deadline, "failure was never logged");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::timeout(Duration::from_secs(15), pollers.shutdown(true))
            .await
            .unwrap();
        ok_server.abort();
        bad_server.abort();
    }
    let logs = captured.lock().clone();
    assert!(logs.iter().all(|line| !line.contains("SECRET")), "{logs:?}");
    for (ok, bad) in hosts {
        let has = |needle: String| logs.iter().any(|line| line.contains(&needle));
        assert!(has(format!("ANNOUNCE ok url=http://{ok} ")), "{logs:?}");
        assert!(has(format!("STOPPED ok url=http://{ok}")), "{logs:?}");
        assert!(has(format!("ANNOUNCE fail url=http://{bad} ")), "{logs:?}");
    }
    assert!(
        logs.iter()
            .any(|line| line.contains("unsupported scheme: ws://127.0.0.1:1")),
        "{logs:?}"
    );
}

#[tokio::test]
async fn failover_to_a_backup_tier_still_delivers_its_first_peers() {
    let (bad, _hits, bad_server) = failing_tracker().await;
    let (good, _lines, good_server) =
        scripted_tracker(b"d8:intervali1800e5:peers6:\x7f\x00\x00\x01\x1a\xe1e").await;
    let tiers = vec![
        vec![format!("http://{bad}/announce")],
        vec![format!("http://{good}/announce")],
    ];
    let hash = Id20::new([1; 20]);
    let lifecycle = Arc::new(Mutex::new(TrackerLifecycle::default()));
    lifecycle
        .lock()
        .run_state(hash, &tiers)
        .last_successful_tier = Some(0);
    let generation = GenerationToken::new();
    let (tx, mut rx) = mpsc::channel(8);
    let (tier_tx, mut tier_rx) = mpsc::channel(4);
    let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
    let mut pollers = spawn_tracker_tier_pollers(
        TrackerCtx {
            generation: generation.clone(),
            ..tracker_ctx(tx, stats, lifecycle, Some(tier_tx))
        },
        tiers,
        &[hash],
    );
    let delivered = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            tokio::select! {
                biased;
                Some(ack) = tier_rx.recv() => {
                    generation.bump();
                    let _ = ack.send(());
                }
                Some(envelope) = rx.recv() => {
                    if generation.is_current(envelope.generation) {
                        return envelope;
                    }
                }
            }
        }
    })
    .await
    .expect("the backup tier's peers were discarded as stale");
    assert_eq!(delivered.candidate.addr.port(), 6881);
    tokio::time::timeout(Duration::from_secs(10), pollers.shutdown(false))
        .await
        .unwrap();
    bad_server.abort();
    good_server.abort();
}

#[tokio::test]
async fn a_tier_change_queued_behind_others_still_tags_its_peers_with_the_new_generation() {
    let (bad, _hits, bad_server) = failing_tracker().await;
    let (good, mut lines, good_server) =
        scripted_tracker(b"d8:intervali1800e5:peers6:\x7f\x00\x00\x01\x1a\xe1e").await;
    let tiers = vec![
        vec![format!("http://{bad}/announce")],
        vec![format!("http://{good}/announce")],
    ];
    let hash = Id20::new([1; 20]);
    let lifecycle = Arc::new(Mutex::new(TrackerLifecycle::default()));
    lifecycle
        .lock()
        .run_state(hash, &tiers)
        .last_successful_tier = Some(0);
    let generation = GenerationToken::new();
    let (tx, mut rx) = mpsc::channel(8);
    let (tier_tx, mut tier_rx) = mpsc::channel(1);
    let (earlier, _earlier_ack) = oneshot::channel();
    tier_tx.try_send(earlier).unwrap();
    let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
    let mut pollers = spawn_tracker_tier_pollers(
        TrackerCtx {
            generation: generation.clone(),
            ..tracker_ctx(tx, stats, lifecycle, Some(tier_tx))
        },
        tiers,
        &[hash],
    );
    tokio::time::timeout(Duration::from_secs(5), lines.recv())
        .await
        .expect("backup tier announce")
        .expect("line");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let delivered = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            tokio::select! {
                biased;
                Some(ack) = tier_rx.recv() => {
                    generation.bump();
                    let _ = ack.send(());
                }
                Some(envelope) = rx.recv() => {
                    if generation.is_current(envelope.generation) {
                        return envelope;
                    }
                }
            }
        }
    })
    .await
    .expect("the backup tier's peers were tagged with a stale generation");
    assert_eq!(delivered.candidate.addr.port(), 6881);
    tokio::time::timeout(Duration::from_secs(10), pollers.shutdown(false))
        .await
        .unwrap();
    bad_server.abort();
    good_server.abort();
}

#[tokio::test]
async fn shutdown_does_not_wait_for_an_unanswered_tier_change() {
    let (bad, _hits, bad_server) = failing_tracker().await;
    let (good, mut lines, good_server) =
        scripted_tracker(b"d8:intervali1800e5:peers6:\x7f\x00\x00\x01\x1a\xe1e").await;
    let tiers = vec![
        vec![format!("http://{bad}/announce")],
        vec![format!("http://{good}/announce")],
    ];
    let hash = Id20::new([1; 20]);
    let lifecycle = Arc::new(Mutex::new(TrackerLifecycle::default()));
    lifecycle
        .lock()
        .run_state(hash, &tiers)
        .last_successful_tier = Some(0);
    let (tx, _rx) = mpsc::channel(8);
    let (tier_tx, _tier_rx) = mpsc::channel(4);
    let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
    let mut pollers = spawn_tracker_tier_pollers(
        tracker_ctx(tx, stats, lifecycle, Some(tier_tx)),
        tiers,
        &[hash],
    );
    tokio::time::timeout(Duration::from_secs(5), lines.recv())
        .await
        .expect("backup tier announce")
        .expect("line");
    tokio::time::sleep(Duration::from_millis(200)).await;
    let started = Instant::now();
    tokio::time::timeout(Duration::from_secs(10), pollers.shutdown(false))
        .await
        .unwrap();
    assert!(started.elapsed() < Duration::from_secs(2));
    bad_server.abort();
    good_server.abort();
}

#[tokio::test]
async fn trackers_are_marked_for_a_fresh_start_before_a_hung_stop_finishes() {
    let (addr, hung_task) = hung_tracker().await;
    let hash = Id20::new([1; 20]);
    let tiers = vec![vec![format!("http://{addr}/announce")]];
    let lifecycle = Arc::new(Mutex::new(TrackerLifecycle::default()));
    {
        let mut lifecycle = lifecycle.lock();
        let entry = &mut lifecycle.run_state(hash, &tiers).tiers[0][0];
        entry.started_sent = true;
        entry.next_at = Instant::now() + Duration::from_secs(1800);
    }
    let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
    let ctx = tracker_ctx(mpsc::channel(1).0, stats, Arc::clone(&lifecycle), None);
    let stopped = tokio::time::timeout(
        Duration::from_millis(300),
        announce_stopped(&ctx, &tiers, hash),
    )
    .await;
    assert!(stopped.is_err(), "the hung tracker must outlast the window");
    let mut lifecycle = lifecycle.lock();
    let entry = &lifecycle.run_state(hash, &tiers).tiers[0][0];
    assert!(!entry.started_sent);
    assert!(entry.next_at <= Instant::now());
    hung_task.abort();
}

#[tokio::test]
async fn pollers_hold_their_first_announce_until_the_previous_stop_finishes() {
    for private in [false, true] {
        let (addr, mut lines, server) = recording_tracker().await;
        let (tx, _rx) = mpsc::channel(8);
        let (tier_tx, _tier_rx) = mpsc::channel(8);
        let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
        let lifecycle = Arc::new(Mutex::new(TrackerLifecycle::default()));
        let stop_done = lifecycle.lock().begin_stop();
        let mut pollers = spawn_tracker_tier_pollers(
            tracker_ctx(
                tx,
                stats,
                Arc::clone(&lifecycle),
                private.then_some(tier_tx),
            ),
            vec![vec![format!("http://{addr}/announce")]],
            &[Id20::new([1; 20])],
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(300), lines.recv())
                .await
                .is_err(),
            "announced while the previous stop was still running"
        );
        drop(stop_done);
        let line = tokio::time::timeout(Duration::from_secs(5), lines.recv())
            .await
            .expect("no announce after the stop finished")
            .expect("line");
        assert!(line.contains("event=started"), "{line}");
        tokio::time::timeout(Duration::from_secs(15), pollers.shutdown(false))
            .await
            .unwrap();
        server.abort();
    }
}

#[tokio::test]
async fn shutdown_does_not_wait_for_a_pending_stop() {
    for private in [false, true] {
        let (addr, mut lines, server) = recording_tracker().await;
        let (tx, _rx) = mpsc::channel(8);
        let (tier_tx, _tier_rx) = mpsc::channel(8);
        let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
        let lifecycle = Arc::new(Mutex::new(TrackerLifecycle::default()));
        let _stop_done = lifecycle.lock().begin_stop();
        let mut pollers = spawn_tracker_tier_pollers(
            tracker_ctx(tx, stats, lifecycle, private.then_some(tier_tx)),
            vec![vec![format!("http://{addr}/announce")]],
            &[Id20::new([1; 20])],
        );
        tokio::time::timeout(Duration::from_secs(2), pollers.shutdown(true))
            .await
            .expect("pollers stayed stuck behind the pending stop");
        assert!(pollers.is_empty());
        assert!(lines.try_recv().is_err());
        server.abort();
    }
}

#[tokio::test]
async fn a_tracker_never_tried_is_announced_before_retries_of_dead_ones() {
    let (hung, hung_task) = hung_tracker().await;
    let (good, mut lines, server) = recording_tracker().await;
    let mut urls: Vec<String> = (0..TRACKER_MAX_CONCURRENT_ANNOUNCES)
        .map(|n| format!("http://{hung}/announce?n={n}"))
        .collect();
    urls.push(format!("http://{good}/announce"));
    let tiers = vec![urls];
    let hash = Id20::new([1; 20]);
    let lifecycle = Arc::new(Mutex::new(TrackerLifecycle::default()));
    for entry in
        &mut lifecycle.lock().run_state(hash, &tiers).tiers[0][..TRACKER_MAX_CONCURRENT_ANNOUNCES]
    {
        entry.failures = 1;
    }
    let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
    let mut pollers = spawn_tracker_tier_pollers(
        tracker_ctx(mpsc::channel(8).0, stats, lifecycle, None),
        tiers,
        &[hash],
    );
    tokio::time::timeout(Duration::from_secs(5), lines.recv())
        .await
        .expect("retries held every announce slot")
        .expect("line");
    tokio::time::timeout(Duration::from_secs(10), pollers.shutdown(false))
        .await
        .unwrap();
    hung_task.abort();
    server.abort();
}

#[tokio::test]
async fn both_pollers_retry_sooner_for_a_download_with_no_peers() {
    for private in [false, true] {
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let url = format!("http://{closed}/announce");
        let tiers = vec![vec![url]];
        let hash = Id20::new([1; 20]);
        let lifecycle = Arc::new(Mutex::new(TrackerLifecycle::default()));
        lifecycle.lock().run_state(hash, &tiers).tiers[0][0].failures = 5;
        let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
        let (tier_tx, _tier_rx) = mpsc::channel(1);
        let mut pollers = spawn_tracker_tier_pollers(
            tracker_ctx(
                mpsc::channel(8).0,
                stats,
                Arc::clone(&lifecycle),
                private.then_some(tier_tx),
            ),
            tiers.clone(),
            &[hash],
        );
        let next_at = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                {
                    let mut lifecycle = lifecycle.lock();
                    let entry = &lifecycle.run_state(hash, &tiers).tiers[0][0];
                    if entry.failures == 6 {
                        break entry.next_at;
                    }
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("announce never failed");
        assert!(
            next_at <= Instant::now() + STARVED_TRACKER_RETRY_MAX,
            "private={private}"
        );
        tokio::time::timeout(Duration::from_secs(10), pollers.shutdown(false))
            .await
            .unwrap();
    }
}

#[test]
fn only_unreachable_trackers_are_hurried_and_only_for_a_while() {
    let t0 = Instant::now();
    let secs = Duration::from_secs;
    let mut state = run_state_of(&[&["net", "busy", "rej"]], t0);
    state.starved = true;
    let busy = TrackerError::Http("HTTP status 429 Too Many Requests".into());
    for _ in 0..STARVED_FAILURE_LIMIT {
        let delay = state.settle_tier_failure(0, "net", &failure(), t0).unwrap();
        assert!(delay <= STARVED_TRACKER_RETRY_MAX, "{delay:?}");
    }
    assert_eq!(
        state.settle_tier_failure(0, "net", &failure(), t0),
        Some(secs(600))
    );
    for _ in 0..5 {
        state.settle_tier_failure(0, "busy", &busy, t0);
        state.settle_tier_failure(0, "rej", &TrackerError::rejected("no"), t0);
    }
    assert_eq!(state.tiers[0][1].next_at, t0 + secs(300));
    assert_eq!(state.tiers[0][2].next_at, t0 + secs(300));
}

#[test]
fn trackers_fall_due_by_wall_clock_after_a_sleep() {
    let t0 = Instant::now();
    let mins = |m: u64| Duration::from_secs(m * 60);
    let hash = Id20::new([1; 20]);
    let mut state = run_state_of(&[&["soon", "later", "told", "off"]], t0);
    state.tiers[0][0].next_at = t0 + mins(20);
    state.tiers[0][1].next_at = t0 + mins(120);
    state.tiers[0][2].next_at = t0 + mins(90);
    state.tiers[0][2].min_next_at = t0 + mins(90);
    state.tiers[0][3].next_at = t0 + mins(20);
    state.tiers[0][3].disabled = true;
    let mut lifecycle = TrackerLifecycle::default();
    lifecycle.by_info_hash.insert(hash, state);
    let wake = lifecycle.subscribe();
    let delay = Duration::from_secs(20);

    lifecycle.advance(mins(60), delay);

    assert!(wake.has_changed().unwrap());
    let entries = &lifecycle.by_info_hash[&hash].tiers[0];
    assert!(entries[0].next_at >= t0 + delay && entries[0].next_at <= Instant::now() + delay);
    assert_eq!(entries[1].next_at, t0 + mins(60));
    assert_eq!(entries[2].next_at, t0 + mins(30));
    assert_eq!(entries[2].min_next_at, t0 + mins(30));
    assert_eq!(entries[3].next_at, t0 + mins(20));
}

#[tokio::test]
async fn a_working_backup_tracker_is_not_abandoned_when_the_primary_backoff_expires() {
    let (bad, hits, bad_server) = failing_tracker().await;
    let (good, mut lines, good_server) = recording_tracker().await;
    let tiers = vec![
        vec![format!("http://{bad}/announce")],
        vec![format!("http://{good}/announce")],
    ];
    let hash = Id20::new([1; 20]);
    let lifecycle = Arc::new(Mutex::new(TrackerLifecycle::default()));
    let (tx, _rx) = mpsc::channel(8);
    let (tier_tx, mut tier_rx) = mpsc::channel(4);
    let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
    let mut pollers = spawn_tracker_tier_pollers(
        tracker_ctx(tx, stats, Arc::clone(&lifecycle), Some(tier_tx)),
        tiers,
        &[hash],
    );
    tokio::time::timeout(Duration::from_secs(5), lines.recv())
        .await
        .expect("backup tier announce")
        .expect("line");
    wait_for_started(&lifecycle).await;
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    lifecycle.lock().retry_failed_now();
    assert!(
        tokio::time::timeout(Duration::from_millis(300), lines.recv())
            .await
            .is_err()
    );
    assert_eq!(hits.load(Ordering::SeqCst), 1);
    tokio::time::timeout(Duration::from_secs(10), pollers.shutdown(false))
        .await
        .unwrap();
    assert!(tier_rx.try_recv().is_err());
    bad_server.abort();
    good_server.abort();
}

#[test]
fn retry_failed_now_makes_failing_trackers_due_without_resetting_their_backoff() {
    let t0 = Instant::now();
    let secs = Duration::from_secs;
    let hash = Id20::new([7; 20]);
    let mut state = run_state_of(&[&["down", "told", "gone", "rej"]], t0);
    for _ in 0..12 {
        state.settle_tier_failure(0, "down", &failure(), t0);
    }
    for _ in 0..9 {
        state.settle_tier_failure(0, "rej", &TrackerError::rejected("no"), t0);
    }
    let told = TrackerError::Rejected {
        reason: "busy".into(),
        retry_in: Some(RetryIn::After(secs(2 * 3600))),
    };
    state.settle_tier_failure(0, "told", &told, t0);
    let never = TrackerError::Rejected {
        reason: "gone".into(),
        retry_in: Some(RetryIn::Never),
    };
    state.settle_tier_failure(0, "gone", &never, t0);
    assert_eq!(state.tiers[0][3].next_at, t0 + secs(3600));

    let mut lifecycle = TrackerLifecycle::default();
    lifecycle.by_info_hash.insert(hash, state);
    let wake = lifecycle.subscribe();
    lifecycle.retry_failed_now();
    assert!(wake.has_changed().unwrap());
    let state = lifecycle.by_info_hash.get_mut(&hash).unwrap();
    let now = Instant::now();
    assert!(state.tiers[0][0].next_at <= now);
    assert!(state.tiers[0][3].next_at <= now);
    assert_eq!(state.tiers[0][0].failures, 12);
    assert_eq!(state.tiers[0][3].failures, 9);
    assert_eq!(state.tiers[0][1].next_at, t0 + secs(2 * 3600));
    assert_eq!(state.pick(now), TrackerPick::Due { tier: 0, index: 0 });
    assert_eq!(
        state.settle_tier_failure(0, "down", &failure(), now),
        Some(secs(600))
    );
    assert_eq!(
        state.settle_tier_failure(0, "rej", &TrackerError::rejected("no"), now),
        Some(secs(3600))
    );
}

#[test]
fn retry_failed_now_leaves_a_working_backup_tier_in_charge() {
    let t0 = Instant::now();
    let hash = Id20::new([8; 20]);
    let mut state = run_state_of(&[&["a"], &["b"]], t0);
    state.settle_tier_failure(0, "a", &failure(), t0);
    settle_ok(&mut state, 1, "b", t0);
    let renew = state.tiers[1][0].next_at;
    let mut lifecycle = TrackerLifecycle::default();
    lifecycle.by_info_hash.insert(hash, state);
    lifecycle.retry_failed_now();
    let state = &lifecycle.by_info_hash[&hash];
    assert!(state.tiers[0][0].next_at <= Instant::now());
    assert_eq!(state.tiers[1][0].next_at, renew);
    assert_eq!(state.pick(Instant::now()), TrackerPick::Idle(Some(renew)));
}

#[test]
fn transport_failures_retry_within_ten_minutes_but_rejections_keep_backing_off() {
    let t0 = Instant::now();
    let secs = Duration::from_secs;
    let mut state = run_state_of(&[&["net", "rej"]], t0);
    let timeout = TrackerError::Timeout;
    let io = TrackerError::Io(std::io::Error::other("reset"));
    let http = failure();
    for failures in 1..=12 {
        let error = match failures % 3 {
            0 => &timeout,
            1 => &io,
            _ => &http,
        };
        state.settle_tier_failure(0, "net", error, t0);
        state.settle_tier_failure(0, "rej", &TrackerError::rejected("no"), t0);
    }
    assert_eq!(state.tiers[0][0].next_at, t0 + secs(600));
    assert_eq!(state.tiers[0][1].next_at, t0 + secs(3600));
    let mut fresh = run_state_of(&[&["net"]], t0);
    assert_eq!(
        fresh.settle_tier_failure(0, "net", &failure(), t0),
        Some(secs(15))
    );
}

#[test]
fn a_tracker_told_to_wait_is_not_retried_early_by_retry_failed_now() {
    let t0 = Instant::now();
    let secs = Duration::from_secs;
    let hash = Id20::new([9; 20]);
    let mut state = run_state_of(&[&["told"]], t0);
    let told = TrackerError::Rejected {
        reason: "busy".into(),
        retry_in: Some(RetryIn::After(secs(600))),
    };
    state.settle_tier_failure(0, "told", &told, t0);
    let mut lifecycle = TrackerLifecycle::default();
    lifecycle.by_info_hash.insert(hash, state);
    lifecycle.retry_failed_now();
    assert_eq!(
        lifecycle.by_info_hash[&hash].tiers[0][0].next_at,
        t0 + secs(600)
    );
}

#[test]
fn tier_pick_walks_in_list_order_and_stops_at_the_first_working_tracker() {
    let t0 = Instant::now();
    let mut state = run_state_of(&[&["a", "b"], &["c"]], t0);
    assert_eq!(state.pick(t0), TrackerPick::Due { tier: 0, index: 0 });
    assert!(!settle_ok(&mut state, 0, "a", t0));
    let renew = t0 + Duration::from_secs(1800);
    assert_eq!(state.pick(t0), TrackerPick::Idle(Some(renew)));
    assert_eq!(
        state.pick(t0 + Duration::from_secs(1799)),
        TrackerPick::Idle(Some(renew))
    );
    assert_eq!(state.pick(renew), TrackerPick::Due { tier: 0, index: 0 });
}

#[test]
fn failed_trackers_fail_over_in_order_and_keep_their_backoff() {
    let t0 = Instant::now();
    let secs = Duration::from_secs;
    let mut state = run_state_of(&[&["a", "b"], &["c"]], t0);
    assert!(state.settle_tier_failure(0, "a", &failure(), t0).is_some());
    assert_eq!(state.pick(t0), TrackerPick::Due { tier: 0, index: 1 });
    state.settle_tier_failure(0, "b", &failure(), t0);
    assert_eq!(state.pick(t0), TrackerPick::Due { tier: 1, index: 0 });
    state.settle_tier_failure(1, "c", &failure(), t0);
    assert_eq!(state.pick(t0), TrackerPick::Idle(Some(t0 + secs(15))));
    assert_eq!(
        state.pick(t0 + secs(14)),
        TrackerPick::Idle(Some(t0 + secs(15)))
    );
    assert_eq!(
        state.pick(t0 + secs(15)),
        TrackerPick::Due { tier: 0, index: 0 }
    );
    let delay = state.settle_tier_failure(0, "a", &failure(), t0 + secs(15));
    assert_eq!(delay, Some(secs(30)));
    assert_eq!(
        state.pick(t0 + secs(15)),
        TrackerPick::Due { tier: 0, index: 1 }
    );
}

#[test]
fn working_backup_tier_keeps_the_swarm_until_it_fails() {
    let t0 = Instant::now();
    let secs = Duration::from_secs;
    let mut state = run_state_of(&[&["a"], &["b"]], t0);
    state.settle_tier_failure(0, "a", &failure(), t0);
    assert_eq!(state.pick(t0), TrackerPick::Due { tier: 1, index: 0 });
    assert!(!settle_ok(&mut state, 1, "b", t0));
    let renew = t0 + secs(1800);
    assert_eq!(state.pick(t0 + secs(1)), TrackerPick::Idle(Some(renew)));
    assert_eq!(state.pick(t0 + secs(16)), TrackerPick::Idle(Some(renew)));
    assert_eq!(state.pick(renew), TrackerPick::Due { tier: 1, index: 0 });
    state.settle_tier_failure(1, "b", &failure(), renew);
    assert_eq!(state.pick(renew), TrackerPick::Due { tier: 0, index: 0 });
    assert!(settle_ok(&mut state, 0, "a", renew));
    assert!(!settle_ok(&mut state, 0, "a", renew + secs(2000)));
}

#[test]
fn a_stopped_backup_tier_hands_the_walk_back_to_the_primary() {
    let t0 = Instant::now();
    let mut state = run_state_of(&[&["a"], &["b"]], t0);
    state.settle_tier_failure(0, "a", &failure(), t0);
    settle_ok(&mut state, 1, "b", t0);
    state.tiers[1][0].started_sent = false;
    assert_eq!(
        state.pick(t0 + Duration::from_secs(16)),
        TrackerPick::Due { tier: 0, index: 0 }
    );
}

#[test]
fn promoted_tracker_leads_its_tier_after_it_answers() {
    let t0 = Instant::now();
    let mut state = run_state_of(&[&["a", "b"]], t0);
    state.settle_tier_failure(0, "a", &failure(), t0);
    settle_ok(&mut state, 0, "b", t0);
    let urls: Vec<_> = state.tiers[0].iter().map(|e| e.url.as_str()).collect();
    assert_eq!(urls, ["b", "a"]);
    assert!(matches!(
        state.pick(t0 + Duration::from_secs(20)),
        TrackerPick::Idle(Some(_))
    ));
}

#[test]
fn retry_in_never_and_unsupported_schemes_disable_a_tracker() {
    let t0 = Instant::now();
    let secs = Duration::from_secs;
    let mut state = run_state_of(&[&["a", "b", "ws://c"]], t0);
    let never = TrackerError::Rejected {
        reason: "gone".into(),
        retry_in: Some(RetryIn::Never),
    };
    assert_eq!(state.settle_tier_failure(0, "a", &never, t0), None);
    assert!(state.tiers[0][0].disabled);
    assert_eq!(state.pick(t0), TrackerPick::Due { tier: 0, index: 1 });
    let hour = TrackerError::Rejected {
        reason: "later".into(),
        retry_in: Some(RetryIn::After(secs(2 * 3600))),
    };
    assert_eq!(
        state.settle_tier_failure(0, "b", &hour, t0),
        Some(secs(2 * 3600))
    );
    let short = TrackerError::Rejected {
        reason: "soon".into(),
        retry_in: Some(RetryIn::After(secs(1))),
    };
    assert_eq!(
        state.settle_tier_failure(0, "b", &short, t0),
        Some(secs(30))
    );
    let scheme = TrackerError::UnsupportedScheme("ws".into());
    assert_eq!(state.settle_tier_failure(0, "ws://c", &scheme, t0), None);
    assert_eq!(
        state.pick(t0 + secs(3600 * 3)),
        TrackerPick::Due { tier: 0, index: 1 }
    );
    state.settle_tier_failure(0, "b", &never, t0);
    assert_eq!(state.pick(t0 + secs(3600 * 3)), TrackerPick::Idle(None));
}

#[test]
fn min_interval_floors_the_next_announce_and_a_forced_one() {
    let t0 = Instant::now();
    let secs = Duration::from_secs;
    let mut state = run_state_of(&[&["a"]], t0);
    let mut resp = ok_response(900);
    resp.min_interval = Some(secs(3600));
    state.settle_tier_success(0, "a", AnnounceEvent::Started, false, false, &resp, t0);
    assert_eq!(state.tiers[0][0].next_at, t0 + secs(3600));
    assert_eq!(state.tiers[0][0].min_next_at, t0 + secs(3600));

    let hash = Id20::new([5; 20]);
    let mut lifecycle = TrackerLifecycle::default();
    lifecycle.by_info_hash.insert(hash, state);
    lifecycle.announce_now(false);
    let entry = &lifecycle.by_info_hash[&hash].tiers[0][0];
    assert_eq!(entry.next_at, t0 + secs(3600));
    lifecycle.announce_now(true);
    let entry = &lifecycle.by_info_hash[&hash].tiers[0][0];
    assert!(entry.next_at <= Instant::now());
}

#[test]
fn swarm_counts_are_the_largest_reported_by_any_tracker() {
    let t0 = Instant::now();
    let mut state = run_state_of(&[&["a", "b"]], t0);
    let mut resp = ok_response(900);
    resp.seeders = Some(4);
    resp.leechers = Some(9);
    state.tiers[0][0].record_success(AnnounceEvent::None, false, false, &resp, t0);
    resp.seeders = Some(7);
    resp.leechers = None;
    state.tiers[0][1].record_success(AnnounceEvent::None, false, false, &resp, t0);
    let mut lifecycle = TrackerLifecycle::default();
    assert_eq!(lifecycle.swarm_counts(), (None, None));
    lifecycle.by_info_hash.insert(Id20::new([6; 20]), state);
    assert_eq!(lifecycle.swarm_counts(), (Some(7), Some(9)));
}

#[tokio::test]
async fn announced_swarm_counts_reach_the_torrent_stats() {
    for private in [false, true] {
        let (addr, mut lines, server) =
            scripted_tracker(b"d8:completei7e10:incompletei3e8:intervali1800e5:peers0:e").await;
        let (tx, _rx) = mpsc::channel(8);
        let (tier_tx, _tier_rx) = mpsc::channel(8);
        let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
        let mut pollers = spawn_tracker_tier_pollers(
            tracker_ctx(
                tx,
                Arc::clone(&stats),
                Arc::new(Mutex::new(TrackerLifecycle::default())),
                private.then_some(tier_tx),
            ),
            vec![vec![format!("http://{addr}/announce")]],
            &[Id20::new([1; 20])],
        );
        tokio::time::timeout(Duration::from_secs(5), lines.recv())
            .await
            .expect("announce")
            .expect("line");
        let deadline = Instant::now() + Duration::from_secs(5);
        while stats.lock().swarm_seeders.is_none() {
            assert!(Instant::now() < deadline, "swarm counts never published");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(stats.lock().swarm_seeders, Some(7));
        assert_eq!(stats.lock().swarm_leechers, Some(3));
        tokio::time::timeout(Duration::from_secs(10), pollers.shutdown(false))
            .await
            .unwrap();
        server.abort();
    }
}

#[tokio::test]
async fn tracker_id_is_echoed_on_later_and_stopped_announces() {
    for private in [false, true] {
        let (addr, mut lines, server) =
            scripted_tracker(b"d8:intervali1800e10:tracker id3:abc5:peers0:e").await;
        let (tx, _rx) = mpsc::channel(8);
        let (tier_tx, _tier_rx) = mpsc::channel(8);
        let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
        let lifecycle = Arc::new(Mutex::new(TrackerLifecycle::default()));
        let mut pollers = spawn_tracker_tier_pollers(
            tracker_ctx(
                tx,
                Arc::clone(&stats),
                Arc::clone(&lifecycle),
                private.then_some(tier_tx),
            ),
            vec![vec![format!("http://{addr}/announce")]],
            &[Id20::new([1; 20])],
        );
        let first = tokio::time::timeout(Duration::from_secs(5), lines.recv())
            .await
            .expect("started announce")
            .expect("line");
        assert!(!first.contains("trackerid="), "{first}");
        tokio::time::sleep(Duration::from_millis(100)).await;
        lifecycle.lock().announce_now(false);
        let second = tokio::time::timeout(Duration::from_secs(5), lines.recv())
            .await
            .expect("follow-up announce")
            .expect("line");
        assert!(second.contains("trackerid=abc"), "{second}");
        tokio::time::timeout(Duration::from_secs(15), pollers.shutdown(true))
            .await
            .unwrap();
        let stopped = tokio::time::timeout(Duration::from_secs(5), lines.recv())
            .await
            .expect("stopped announce")
            .expect("line");
        assert!(stopped.contains("event=stopped"), "{stopped}");
        assert!(stopped.contains("trackerid=abc"), "{stopped}");
        server.abort();
    }
}

async fn wait_for_started(lifecycle: &Mutex<TrackerLifecycle>) {
    eventually("the announce to settle", || {
        lifecycle
            .lock()
            .by_info_hash
            .values()
            .flat_map(|state| state.tiers.iter().flatten())
            .any(|entry| entry.started_sent)
    })
    .await;
}

#[tokio::test]
async fn stopped_tracker_is_announced_started_again_by_the_next_poller_set() {
    for private in [false, true] {
        let (addr, mut lines, server) = recording_tracker().await;
        let lifecycle = Arc::new(Mutex::new(TrackerLifecycle::default()));
        let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
        let tiers = vec![vec![format!("http://{addr}/announce")]];
        let spawn = |tiers: Vec<Vec<String>>| {
            let (tx, _rx) = mpsc::channel(8);
            let (tier_tx, _tier_rx) = mpsc::channel(8);
            spawn_tracker_tier_pollers(
                tracker_ctx(
                    tx,
                    Arc::clone(&stats),
                    Arc::clone(&lifecycle),
                    private.then_some(tier_tx),
                ),
                tiers,
                &[Id20::new([1; 20])],
            )
        };
        async fn next_line(lines: &mut mpsc::UnboundedReceiver<String>) -> String {
            tokio::time::timeout(Duration::from_secs(5), lines.recv())
                .await
                .expect("announce")
                .expect("line")
        }
        let mut pollers = spawn(tiers.clone());
        assert!(next_line(&mut lines).await.contains("event=started"));
        wait_for_started(&lifecycle).await;
        tokio::time::timeout(Duration::from_secs(15), pollers.shutdown(true))
            .await
            .unwrap();
        assert!(next_line(&mut lines).await.contains("event=stopped"));
        let mut resumed = spawn(tiers);
        assert!(next_line(&mut lines).await.contains("event=started"));
        wait_for_started(&lifecycle).await;
        tokio::time::timeout(Duration::from_secs(15), resumed.shutdown(false))
            .await
            .unwrap();
        server.abort();
    }
}

#[test]
fn announce_now_wakes_only_trackers_owed_the_event() {
    let mut lifecycle = TrackerLifecycle::default();
    let hash = Id20::new([1; 20]);
    let urls = vec![vec![
        "http://a/announce".to_string(),
        "http://b/announce".to_string(),
    ]];
    let far = Instant::now() + Duration::from_secs(1000);
    {
        let state = lifecycle.run_state(hash, &urls);
        for entry in state.tiers[0].iter_mut() {
            entry.started_sent = true;
            entry.next_at = far;
        }
        state.tiers[0][1].completed_sent = true;
    }
    let wake = lifecycle.subscribe();
    lifecycle.announce_now(true);
    let state = lifecycle.run_state(hash, &urls);
    assert!(state.tiers[0][0].next_at <= Instant::now());
    assert_eq!(state.tiers[0][1].next_at, far);
    assert!(wake.has_changed().unwrap());
}

#[tokio::test]
async fn add_trackers_after_shutdown_uses_a_fresh_poller_set() {
    let (tx, _rx) = mpsc::channel(8);
    let stats = Arc::new(Mutex::new(TorrentStats::initial(0, 0, vec![])));
    let peer_id = Id20::new([0; 20]);
    let hashes = vec![Id20::new([1; 20])];
    let mut pollers = spawn_tracker_pollers(
        tx.clone(),
        Vec::new(),
        hashes.clone(),
        peer_id,
        6881,
        Arc::clone(&stats),
        None,
    );
    let _keep_alive = pollers.shutdown_tx.subscribe();
    pollers.shutdown(false).await;
    assert!(pollers.is_empty());
    assert!(pollers.shutdown_tx.borrow().is_some());

    pollers = spawn_tracker_pollers(tx, Vec::new(), hashes, peer_id, 6881, stats, None);
    assert!(pollers.is_empty());
    assert!(
        pollers.shutdown_tx.borrow().is_none(),
        "recreated pollers must not inherit the previous shutdown latch"
    );
}

#[test]
fn split_tracker_lists_dedupes_in_first_seen_order() {
    let lists = ["udp://a:1, udp://b:2\nudp://a:1", "\r\nudp://c:3,udp://b:2"];
    assert_eq!(
        split_tracker_lists(lists),
        ["udp://a:1", "udp://b:2", "udp://c:3"]
    );
    assert!(split_tracker_lists([" , \n"]).is_empty());
}
