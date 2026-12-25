use super::*;

#[test]
fn tracker_authorization_stays_bounded_and_keeps_known_peers() {
    let mut authorized = HashSet::new();
    let kept = test_peer(1);
    let known = HashSet::from([kept]);
    authorize_tracker_peer(&mut authorized, &known, kept);
    for n in 0..(MAX_TRACKER_AUTHORIZED as u32 * 3) {
        let addr = SocketAddr::from(([10, (n >> 16) as u8, (n >> 8) as u8, n as u8], 6881));
        authorize_tracker_peer(&mut authorized, &known, addr);
        assert!(authorized.len() <= MAX_TRACKER_AUTHORIZED);
        assert!(authorized.contains(&addr));
    }
    assert!(authorized.contains(&kept));
    let crowded: HashSet<SocketAddr> = (0..MAX_TRACKER_AUTHORIZED as u32)
        .map(|n| SocketAddr::from(([10, 1, (n >> 8) as u8, n as u8], 6881)))
        .collect();
    let mut authorized = crowded.clone();
    authorize_tracker_peer(&mut authorized, &crowded, test_peer(2));
    assert_eq!(authorized, HashSet::from([test_peer(2)]));
}

#[test]
fn dht_announce_peer_is_repeated_only_every_fifteen_minutes() {
    let t0 = Instant::now();
    let minutes = |m: u64| t0 + Duration::from_secs(m * 60);
    assert!(dht_announce_due(None, t0));
    assert!(!dht_announce_due(Some(t0), minutes(2)));
    assert!(!dht_announce_due(Some(t0), minutes(14)));
    assert!(dht_announce_due(Some(t0), minutes(15)));
    assert!(dht_announce_due(Some(t0), minutes(40)));
    assert!(!dht_announce_due(Some(minutes(5)), t0));
}

#[test]
fn peer_queue_normalization_deduplicates_by_precedence_and_rebuilds_known_set() {
    let now = Instant::now();
    let active_a = test_peer(10_001);
    let active_b = test_peer(10_002);
    let priority_a = test_peer(10_003);
    let priority_b = test_peer(10_004);
    let useful = test_peer(10_005);
    let retry = test_peer(10_006);
    let cold = test_peer(10_007);
    let mut active = HashSet::from([active_a, active_b]);
    let mut queues = PeerQueues {
        priority: VecDeque::from([priority_a, priority_b, active_a]),
        useful_redials: VecDeque::from([
            (priority_b, now + Duration::from_secs(1)),
            (useful, now + Duration::from_secs(2)),
        ]),
        dial_retries: VecDeque::from([
            (useful, now + Duration::from_secs(3)),
            (retry, now + Duration::from_secs(4)),
        ]),
        backlog: VecDeque::from([retry, cold, active_b]),
    };
    let mut known_addrs = HashSet::from([test_peer(19_999)]);

    normalize_peer_queues(&mut queues, &active, &mut known_addrs);

    assert_eq!(queues.priority, VecDeque::from([priority_a, priority_b]));
    assert_eq!(
        queues
            .useful_redials
            .iter()
            .map(|(addr, _)| *addr)
            .collect::<Vec<_>>(),
        vec![useful]
    );
    assert_eq!(
        queues
            .dial_retries
            .iter()
            .map(|(addr, _)| *addr)
            .collect::<Vec<_>>(),
        vec![retry]
    );
    assert_eq!(queues.backlog, VecDeque::from([cold]));
    active.extend([priority_a, priority_b, useful, retry, cold]);
    assert_eq!(known_addrs, active);
}

#[test]
fn peer_queue_normalization_caps_combined_unique_candidates() {
    let mut queues = PeerQueues {
        backlog: (0..MAX_PEER_BACKLOG + 100)
            .map(|i| test_peer(20_000 + i as u16))
            .collect::<VecDeque<_>>(),
        ..Default::default()
    };
    let active = HashSet::from([test_peer(10_001)]);
    let mut known_addrs = HashSet::new();

    normalize_peer_queues(&mut queues, &active, &mut known_addrs);

    let queued = queues.len();
    assert_eq!(queued, MAX_PEER_BACKLOG);
    assert_eq!(known_addrs.len(), MAX_PEER_BACKLOG + active.len());
    assert!(active.is_subset(&known_addrs));
}

#[test]
fn holepunch_promotion_moves_delayed_candidate_to_priority_front() {
    let now = Instant::now();
    let active = HashSet::from([test_peer(11_001)]);
    let existing_priority = test_peer(11_002);
    let target = test_peer(11_003);
    let cold = test_peer(11_004);
    let mut queues = PeerQueues {
        priority: VecDeque::from([existing_priority]),
        backlog: VecDeque::from([cold]),
        dial_retries: VecDeque::from([(target, now + Duration::from_secs(30))]),
        useful_redials: VecDeque::from([(target, now + Duration::from_secs(10))]),
    };
    let mut known_addrs = HashSet::new();

    assert!(promote_holepunch_candidate(
        target,
        &active,
        &mut queues,
        &mut known_addrs,
    ));

    assert_eq!(queues.priority, VecDeque::from([target, existing_priority]));
    assert!(!queues.backlog.contains(&target));
    assert!(!queues.dial_retries.iter().any(|(addr, _)| *addr == target));
    assert!(!queues
        .useful_redials
        .iter()
        .any(|(addr, _)| *addr == target));
    let expected = active
        .iter()
        .copied()
        .chain(queues.priority.iter().copied())
        .chain(queues.backlog.iter().copied())
        .chain(queues.dial_retries.iter().map(|(addr, _)| *addr))
        .chain(queues.useful_redials.iter().map(|(addr, _)| *addr))
        .collect::<HashSet<_>>();
    assert_eq!(known_addrs, expected);
}

#[test]
fn holepunch_promotion_does_not_redial_active_or_pending_target() {
    let now = Instant::now();
    let target = test_peer(12_001);
    let active = HashSet::from([target, test_peer(12_002)]);
    let mut queues = PeerQueues {
        priority: VecDeque::from([target, test_peer(12_003)]),
        backlog: VecDeque::from([target, test_peer(12_004)]),
        dial_retries: VecDeque::from([(target, now + Duration::from_secs(30))]),
        useful_redials: VecDeque::from([(target, now + Duration::from_secs(10))]),
    };
    let mut known_addrs = HashSet::new();

    assert!(!promote_holepunch_candidate(
        target,
        &active,
        &mut queues,
        &mut known_addrs,
    ));

    assert!(!queues.priority.contains(&target));
    assert!(!queues.backlog.contains(&target));
    assert!(!queues.dial_retries.iter().any(|(addr, _)| *addr == target));
    assert!(!queues
        .useful_redials
        .iter()
        .any(|(addr, _)| *addr == target));
    let expected = active
        .iter()
        .copied()
        .chain(queues.priority.iter().copied())
        .chain(queues.backlog.iter().copied())
        .chain(queues.dial_retries.iter().map(|(addr, _)| *addr))
        .chain(queues.useful_redials.iter().map(|(addr, _)| *addr))
        .collect::<HashSet<_>>();
    assert_eq!(known_addrs, expected);
}

#[test]
fn obfuscated_trackers_form_the_leading_tiers() {
    use crate::bencode::{encode_to_vec, Value};
    let tier = |urls: &[&str]| {
        Value::List(
            urls.iter()
                .map(|u| Value::Bytes(u.as_bytes().to_vec()))
                .collect(),
        )
    };
    let torrent = encode_to_vec(&Value::Dict(vec![
        (
            b"announce-list".to_vec(),
            Value::List(vec![tier(&["http://a/announce", "udp://c:80"])]),
        ),
        (
            b"info".to_vec(),
            Value::Dict(vec![
                (b"length".to_vec(), Value::Int(1)),
                (b"name".to_vec(), Value::Bytes(b"x".to_vec())),
                (b"piece length".to_vec(), Value::Int(16384)),
                (b"pieces".to_vec(), Value::Bytes(vec![0u8; 20])),
            ]),
        ),
        (
            b"obfuscate-announce-list".to_vec(),
            Value::List(vec![tier(&["http://a/announce", "udp://b:80"])]),
        ),
    ]));
    let meta = crate::core::metainfo::parse_torrent(&torrent).unwrap();
    let obfuscated = collect_obfuscated_tiers(&meta);
    assert_eq!(obfuscated, vec![vec!["http://a/announce".to_string()]]);
    let (tiers, obfuscated_count) = collect_announce_tiers(&meta);
    assert_eq!(obfuscated_count, 1);
    assert_eq!(
        tiers,
        vec![
            vec!["http://a/announce".to_string()],
            vec!["udp://c:80".to_string()],
        ]
    );
}

#[test]
fn an_inbound_peer_whose_address_is_only_queued_is_adopted() {
    let addr = SocketAddr::from(([198, 51, 100, 60], 6881));
    let mut queues = PeerQueues::default();
    let mut known_addrs = HashSet::new();
    let blocklist = RwLock::new(BlockList::default());
    assert!(enqueue_peer_candidate(
        addr,
        false,
        &mut queues,
        &mut known_addrs,
        &blocklist
    ));
    assert!(known_addrs.contains(&addr));

    let (tx, _rx) = mpsc::channel(1);
    let mut peers = HashMap::new();
    peers.insert(
        1u32,
        Peer::connected(
            SocketAddr::from(([198, 51, 100, 61], 6881)),
            tx.clone(),
            1,
            1,
            1,
            false,
            false,
            None,
        ),
    );
    assert!(!inbound_addr_taken(addr, &peers));

    peers.insert(
        2u32,
        Peer::connected(addr, tx.clone(), 1, 1, 1, false, false, None),
    );
    assert!(inbound_addr_taken(addr, &peers));

    peers.remove(&2);
    let mut listening = Peer::connected(
        SocketAddr::from(([198, 51, 100, 60], 50_000)),
        tx,
        1,
        1,
        1,
        false,
        false,
        None,
    );
    listening.listen_addr = Some(addr);
    peers.insert(3u32, listening);
    assert!(inbound_addr_taken(addr, &peers));
}

#[test]
fn peer_registry_carries_the_route_the_connection_was_dialed_on() {
    let (torrent_id, pid) = (7_002, 0);
    let addr: SocketAddr = "127.0.0.1:6881".parse().unwrap();
    let scope = Arc::new(());
    let (tx, _rx) = mpsc::channel(1);
    peer_registry::put_with_lane(
        torrent_id,
        pid,
        &scope,
        peer_registry::PeerLane {
            tx,
            piece_tx: None,
            addr,
            io_abort: None,
            route: Route::Proxied,
        },
    );
    let lane = peer_registry::take_with_lane(torrent_id, pid, &scope).unwrap();
    assert_eq!(lane.route, Route::Proxied);

    let (tx, _rx) = mpsc::channel(1);
    peer_registry::put(torrent_id, pid, &scope, tx, addr, None);
    let lane = peer_registry::take_with_lane(torrent_id, pid, &scope).unwrap();
    assert_eq!(lane.route, Route::Direct);
}

#[tokio::test]
async fn adopted_peers_keep_their_connection_route_for_yourip_votes() {
    let (lengths, _) = two_file_layout();
    let mut piece_tracker = PieceTracker::new(lengths);
    let mut peers = HashMap::new();
    let external = ExternalIp::new();
    let seen = IpAddr::from([93, 184, 216, 34]);
    let hs = ExtHandshake::decode(
        &ExtHandshake::new_outgoing(2, 3, None)
            .with_yourip(seen)
            .encode(),
    )
    .unwrap();
    let io = tokio::spawn(std::future::pending::<()>());
    let mut keep_alive = Vec::new();
    for pid in 1..=13u32 {
        let route = if pid <= 10 {
            Route::Proxied
        } else {
            Route::Direct
        };
        let (cmd_tx, cmd_rx) = mpsc::channel(64);
        let (bind_tx, bind_rx) = oneshot::channel();
        let (event_tx, event_rx) = mpsc::channel(1);
        keep_alive.push((cmd_rx, bind_rx, event_rx));
        tokio::time::timeout(
            Duration::from_secs(5),
            adopt_inbound_peer(
                pid,
                SocketAddr::from(([23, pid as u8, 0, 9], 6881)),
                cmd_tx,
                None,
                bind_tx,
                event_tx,
                &mut peers,
                &lengths,
                &mut piece_tracker,
                1,
                4,
                [0; 8],
                Some(Id20([7; 20])),
                io.abort_handle(),
                Id20([9; 20]),
                PeerLink::default(),
                None,
                route,
            ),
        )
        .await
        .unwrap();
        vote_yourip(&external, peers[&pid].addr.ip(), &hs, peers[&pid].route);
        if pid == 10 {
            assert_eq!(external.addresses(), Default::default());
        }
    }
    assert_eq!(
        external.external_v4(),
        Some("93.184.216.34".parse().unwrap())
    );
    io.abort();
}

#[test]
fn tracker_batches_dial_by_priority_without_overtaking_older_batches_or_useful_peers() {
    let ranker = elected_ranker();
    let pool = priority_pool(20);
    let useful = pool[19];
    let mut older: Vec<SocketAddr> = pool[10..19].to_vec();
    let mut newer: Vec<SocketAddr> = pool[..10].to_vec();
    older.reverse();
    newer.reverse();
    ranker.order_batch(&mut older);
    ranker.order_batch(&mut newer);
    assert_eq!(older, pool[10..19]);
    assert_eq!(newer, pool[..10]);

    let mut queues = PeerQueues::default();
    let mut known_addrs = HashSet::new();
    let blocklist = RwLock::new(BlockList::default());
    let mut queue = |addr, priority| {
        assert!(enqueue_peer_candidate(
            addr,
            priority,
            &mut queues,
            &mut known_addrs,
            &blocklist,
        ));
    };
    for addr in &older {
        queue(*addr, false);
    }
    queue(useful, true);
    for addr in &newer {
        queue(*addr, false);
    }

    assert_eq!(queues.priority, VecDeque::from([useful]));
    let expected: VecDeque<SocketAddr> = older.iter().chain(&newer).copied().collect();
    assert_eq!(queues.backlog, expected);
}

#[test]
fn priority_peer_displaces_lowest_priority_cold_candidate_when_full() {
    let mut queues = PeerQueues {
        backlog: (0..MAX_PEER_BACKLOG)
            .map(|i| test_peer(30_000 + i as u16))
            .collect::<VecDeque<_>>(),
        ..Default::default()
    };
    let evicted = *queues.backlog.back().expect("full backlog");
    let mut known_addrs = queues.backlog.iter().copied().collect::<HashSet<_>>();
    let priority = test_peer(45_000);

    assert!(enqueue_peer_candidate(
        priority,
        true,
        &mut queues,
        &mut known_addrs,
        &RwLock::new(BlockList::default()),
    ));

    assert_eq!(queues.priority, VecDeque::from([priority]));
    assert_eq!(queues.backlog.len(), MAX_PEER_BACKLOG - 1);
    assert!(known_addrs.contains(&priority));
    assert!(!known_addrs.contains(&evicted));
    assert_eq!(known_addrs.len(), MAX_PEER_BACKLOG);
}

#[test]
fn dial_slots_count_pending_handshakes_against_peer_cap() {
    assert!(!dial_slot_available(99, 1, 100, MAX_PENDING_DIALS, true));
    assert!(!dial_slot_available(52, 48, 100, MAX_PENDING_DIALS, true));
    assert!(dial_slot_available(51, 47, 100, MAX_PENDING_DIALS, true));
    assert!(!dial_slot_available(51, 47, 100, MAX_PENDING_DIALS, false));
    assert!(!dial_slot_available(0, 36, 100, 36, true));
}

#[test]
fn peer_registry_scope_prevents_cross_session_take() {
    let torrent_id = 7;
    let pid = 3;
    let addr: SocketAddr = "127.0.0.1:6881".parse().unwrap();
    let scope_a = Arc::new(());
    let scope_b = Arc::new(());
    let (tx, _rx) = mpsc::channel(1);

    peer_registry::put(torrent_id, pid, &scope_a, tx, addr, None);

    assert!(peer_registry::take(torrent_id, pid, &scope_b).is_none());
    assert!(peer_registry::take(torrent_id, pid, &scope_a).is_some());
}

#[test]
fn peer_registry_sessions_with_equal_ids_do_not_clobber_each_other() {
    let (torrent_id, pid) = (7_001, 0);
    let scope_a = Arc::new(());
    let scope_b = Arc::new(());
    let addr_a: SocketAddr = "127.0.0.1:6001".parse().unwrap();
    let addr_b: SocketAddr = "127.0.0.1:6002".parse().unwrap();
    let (tx_a, _rx_a) = mpsc::channel(1);
    let (tx_b, _rx_b) = mpsc::channel(1);

    peer_registry::put(torrent_id, pid, &scope_a, tx_a, addr_a, None);
    peer_registry::put(torrent_id, pid, &scope_b, tx_b, addr_b, None);

    assert_eq!(
        peer_registry::take(torrent_id, pid, &scope_a).map(|(_, addr, _)| addr),
        Some(addr_a)
    );
    assert_eq!(
        peer_registry::take(torrent_id, pid, &scope_b).map(|(_, addr, _)| addr),
        Some(addr_b)
    );
}

#[test]
fn peer_registry_drain_scope_is_isolated_by_torrent_and_generation() {
    let torrent_a = 91_001;
    let torrent_b = 91_002;
    let scope_a = Arc::new(());
    let scope_b = Arc::new(());
    let addr_a = test_peer(51_001);
    let addr_b = test_peer(51_002);
    let addr_other_torrent = test_peer(51_003);
    let (tx_a, _rx_a) = mpsc::channel(1);
    let (tx_b, _rx_b) = mpsc::channel(1);
    let (tx_other, _rx_other) = mpsc::channel(1);

    peer_registry::put(torrent_a, 1, &scope_a, tx_a, addr_a, None);
    peer_registry::put(torrent_a, 2, &scope_b, tx_b, addr_b, None);
    peer_registry::put(torrent_b, 1, &scope_a, tx_other, addr_other_torrent, None);

    let drained = peer_registry::drain_scope(torrent_a, &scope_a);
    assert_eq!(drained.len(), 1);
    assert_eq!(drained[0].0, 1);
    assert_eq!(drained[0].2, addr_a);
    assert!(peer_registry::take(torrent_a, 1, &scope_a).is_none());
    assert!(peer_registry::take(torrent_a, 2, &scope_b).is_some());
    assert!(peer_registry::take(torrent_b, 1, &scope_a).is_some());
}

fn localhost_blocklist() -> RwLock<BlockList> {
    let mut list = BlockList::default();
    list.replace(&["127.0.0.1".into()]);
    RwLock::new(list)
}

struct BlocklistFixture {
    peers: HashMap<u32, Peer>,
    pending_dials: HashMap<u32, SocketAddr>,
    outbound_aborts: HashMap<u32, AbortHandle>,
    known_addrs: HashSet<SocketAddr>,
    queues: PeerQueues,
    useful_peers: HashMap<SocketAddr, usize>,
    pex_source: HashMap<SocketAddr, u32>,
    holepunch: HolepunchState,
    piece_tracker: PieceTracker,
    chunk_tracker: ChunkTracker,
    piece_assemblies: HashMap<u32, PieceAssembly>,
    lengths: Lengths,
    registry_scope: Arc<()>,
}

impl BlocklistFixture {
    fn new(peers: HashMap<u32, Peer>, known_addrs: HashSet<SocketAddr>) -> Self {
        let (lengths, _) = two_file_layout();
        Self {
            peers,
            pending_dials: HashMap::new(),
            outbound_aborts: HashMap::new(),
            known_addrs,
            queues: PeerQueues::default(),
            useful_peers: HashMap::new(),
            pex_source: HashMap::new(),
            holepunch: HolepunchState::default(),
            piece_tracker: PieceTracker::new(lengths),
            chunk_tracker: ChunkTracker::new(lengths),
            piece_assemblies: HashMap::new(),
            lengths,
            registry_scope: Arc::new(()),
        }
    }

    fn apply(&mut self, blocklist: &RwLock<BlockList>) -> (u32, u32) {
        apply_blocklist_to_torrent(
            blocklist,
            &mut self.peers,
            &mut self.pending_dials,
            &mut self.outbound_aborts,
            &mut self.known_addrs,
            &mut self.queues,
            &mut self.useful_peers,
            &mut self.pex_source,
            &mut self.holepunch,
            &mut self.piece_tracker,
            &mut self.chunk_tracker,
            &mut self.piece_assemblies,
            &self.lengths,
            42,
            &self.registry_scope,
        )
    }
}

#[tokio::test]
async fn apply_blocklist_cancels_peers_when_command_channel_is_full() {
    let blocklist = localhost_blocklist();

    let live_addr: SocketAddr = "127.0.0.1:6881".parse().unwrap();
    let pending_addr: SocketAddr = "127.0.0.1:6882".parse().unwrap();
    let (tx, _rx) = mpsc::channel(1);
    tx.try_send(PeerCommand::Send(Message::KeepAlive)).unwrap();
    let extra = tx.clone();

    let mut peers = HashMap::new();
    peers.insert(
        1,
        Peer::connected(live_addr, tx, 1, 1, 1, true, false, None),
    );

    let (pending_tx, _pending_rx) = mpsc::channel(1);
    pending_tx
        .try_send(PeerCommand::Send(Message::KeepAlive))
        .unwrap();
    let pending_extra = pending_tx.clone();
    let pending_io = tokio::spawn(async move {
        pending_extra.closed().await;
    });

    let mut state = BlocklistFixture::new(peers, HashSet::from([live_addr, pending_addr]));
    state.pending_dials.insert(2, pending_addr);
    peer_registry::put(
        42,
        2,
        &state.registry_scope,
        pending_tx,
        pending_addr,
        Some(pending_io.abort_handle()),
    );

    let mut outbound_tasks: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();
    state.outbound_aborts.insert(
        1,
        outbound_tasks.spawn(async move {
            extra.closed().await;
        }),
    );
    state
        .outbound_aborts
        .insert(2, outbound_tasks.spawn(std::future::pending::<()>()));

    let (disconnected, removed) = state.apply(&blocklist);

    assert_eq!(disconnected, 1);
    assert_eq!(removed, 1);
    assert!(state.peers.is_empty());
    assert!(state.pending_dials.is_empty());
    assert!(!state.known_addrs.contains(&live_addr));
    assert!(!state.known_addrs.contains(&pending_addr));
    assert!(state.outbound_aborts.is_empty());
    assert!(peer_registry::take(42, 2, &state.registry_scope).is_none());

    for _ in 0..2 {
        let joined = tokio::time::timeout(Duration::from_secs(1), outbound_tasks.join_next())
            .await
            .expect("blocklist abort should finish the outbound task");
        let result = joined.expect("joinset should still have a task");
        assert!(result.is_ok() || result.unwrap_err().is_cancelled());
    }

    let pending_io = tokio::time::timeout(Duration::from_secs(1), pending_io)
        .await
        .expect("blocklist abort should finish the pending outbound I/O task");
    assert!(pending_io.is_ok() || pending_io.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn apply_blocklist_aborts_inbound_peer_when_command_channel_is_full() {
    let blocklist = localhost_blocklist();

    let live_addr: SocketAddr = "127.0.0.1:6881".parse().unwrap();
    let (tx, _rx) = mpsc::channel(1);
    tx.try_send(PeerCommand::Send(Message::KeepAlive)).unwrap();
    let extra = tx.clone();

    let mut peer = Peer::connected(live_addr, tx, 1, 1, 1, false, false, None);
    let io_task = tokio::spawn(async move {
        extra.closed().await;
    });
    peer.io_abort = Some(io_task.abort_handle());

    let mut state = BlocklistFixture::new(HashMap::from([(1, peer)]), HashSet::from([live_addr]));
    let (disconnected, removed) = state.apply(&blocklist);

    assert_eq!(disconnected, 1);
    assert_eq!(removed, 0);
    assert!(state.peers.is_empty());
    assert!(!state.known_addrs.contains(&live_addr));
    assert!(state.outbound_aborts.is_empty());

    let joined = tokio::time::timeout(Duration::from_secs(1), io_task)
        .await
        .expect("blocklist abort should finish the inbound I/O task");
    assert!(joined.is_ok() || joined.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn handshake_rejection_aborts_outbound_task_when_command_channel_is_full() {
    let (tx, _rx) = mpsc::channel(1);
    tx.try_send(PeerCommand::Send(Message::KeepAlive)).unwrap();
    let io_extra = tx.clone();
    let outbound_extra = tx.clone();

    let io_task = tokio::spawn(async move {
        io_extra.closed().await;
    });
    let mut outbound_tasks: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();
    let mut outbound_aborts = HashMap::new();
    outbound_aborts.insert(
        1,
        outbound_tasks.spawn(async move {
            outbound_extra.closed().await;
        }),
    );
    let registry_scope = Arc::new(());

    reject_handshook_peer(
        1,
        &tx,
        Some(io_task.abort_handle()),
        &mut outbound_aborts,
        42,
        &registry_scope,
    );

    assert!(outbound_aborts.is_empty());

    let joined = tokio::time::timeout(Duration::from_secs(1), io_task)
        .await
        .expect("handshake rejection should finish the peer I/O task");
    assert!(joined.is_ok() || joined.unwrap_err().is_cancelled());

    let outbound = tokio::time::timeout(Duration::from_secs(1), outbound_tasks.join_next())
        .await
        .expect("handshake rejection should finish the outbound task")
        .expect("joinset should still have a task");
    assert!(outbound.is_ok() || outbound.unwrap_err().is_cancelled());
}

#[tokio::test]
async fn pause_aborts_inbound_peer_when_command_channel_is_full() {
    let live_addr: SocketAddr = "127.0.0.1:50123".parse().unwrap();
    let listen_addr: SocketAddr = "127.0.0.1:6881".parse().unwrap();
    let (tx, _rx) = mpsc::channel(1);
    tx.try_send(PeerCommand::Send(Message::KeepAlive)).unwrap();
    let extra = tx.clone();

    let mut peer = Peer::connected(live_addr, tx, 1, 1, 1, false, false, None);
    peer.listen_addr = Some(listen_addr);
    let io_task = tokio::spawn(async move {
        extra.closed().await;
    });
    peer.io_abort = Some(io_task.abort_handle());
    let (silent_tx, _silent_rx) = mpsc::channel(1);
    let silent = Peer::connected(
        "127.0.0.1:50124".parse().unwrap(),
        silent_tx,
        1,
        1,
        1,
        false,
        false,
        None,
    );

    let mut peers = HashMap::new();
    peers.insert(1, peer);
    peers.insert(2, silent);
    let mut useful_peers = HashMap::new();
    let (lengths, _) = two_file_layout();
    let mut piece_tracker = PieceTracker::new(lengths);
    let mut chunk_tracker = ChunkTracker::new(lengths);
    let mut piece_assemblies = HashMap::new();

    let paused_candidates = pause_teardown_live_peers(
        &mut peers,
        &mut useful_peers,
        &mut piece_tracker,
        &mut chunk_tracker,
        &mut piece_assemblies,
        &lengths,
        1,
        1,
    );

    assert!(peers.is_empty());
    assert_eq!(paused_candidates, vec![listen_addr]);

    let joined = tokio::time::timeout(Duration::from_secs(1), io_task)
        .await
        .expect("pause should finish the inbound I/O task");
    assert!(joined.is_ok() || joined.unwrap_err().is_cancelled());
}

#[test]
fn private_torrents_only_redial_inbound_peers_the_tracker_listed() {
    let listed = test_peer(51_413);
    let authorized: HashSet<SocketAddr> = [listed].into_iter().collect();
    let stranger: SocketAddr = "198.51.100.9:6881".parse().unwrap();
    let advertised = |private, addr: SocketAddr| {
        advertised_listen_addr(private, addr.ip(), addr.port(), &authorized)
    };
    assert_eq!(advertised(true, listed), Some(listed));
    assert_eq!(advertised(true, stranger), None);
    assert_eq!(advertised(false, stranger), Some(stranger));
    assert_eq!(
        advertised_listen_addr(false, stranger.ip(), 0, &authorized),
        None
    );
}

#[test]
fn dial_slots_are_held_back_only_for_dials_that_can_use_them() {
    assert_eq!(cold_dial_cap(0, false, true), 48);
    assert_eq!(cold_dial_cap(0, true, true), 36);
    assert_eq!(cold_dial_cap(3, false, true), 44);
    assert_eq!(cold_dial_cap(3, false, false), 48);
    assert_eq!(cold_dial_cap(7, true, false), 36);
    assert_eq!(cold_dial_cap(8, true, true), 48);
}

fn recycle(complete: bool, now: Instant, ranker: &PeerRanker) -> RecycleScope<'_> {
    RecycleScope {
        complete,
        now,
        total_pieces: 8,
        ranker,
    }
}

#[test]
fn useless_peers_are_recycled_oldest_first() {
    let now = Instant::now();
    let old = now - PEER_USELESS_AFTER - Duration::from_secs(5);
    let mut peers = HashMap::new();
    let mut rxs = Vec::new();
    let mut add = |pid: u32, age: Instant, tweak: &dyn Fn(&mut Peer)| {
        let (mut peer, rx) = choke_peer(false, true);
        peer.connected_at = age;
        tweak(&mut peer);
        peers.insert(pid, peer);
        rxs.push(rx);
    };
    add(1, old, &|_| {});
    add(2, old - Duration::from_secs(10), &|_| {});
    add(3, now, &|_| {});
    add(4, old, &|p| p.downloaded_total = 1);
    add(5, old, &|p| p.peer_interested = true);
    assert_eq!(
        redundant_peers(&peers, recycle(false, now, &PeerRanker::default()), 8),
        vec![2, 1]
    );
    assert_eq!(
        redundant_peers(&peers, recycle(false, now, &PeerRanker::default()), 1),
        vec![2]
    );
    peers.get_mut(&3).unwrap().upload_only = true;
    assert_eq!(
        redundant_peers(&peers, recycle(true, now, &PeerRanker::default()), 8),
        vec![3]
    );
}

#[test]
fn finished_torrent_makes_room_for_a_leecher_by_dropping_the_oldest_redundant_peer() {
    let now = Instant::now();
    let mut peers = HashMap::new();
    let mut rxs = Vec::new();
    for pid in 1..=4u32 {
        let (mut peer, rx) = choke_peer(false, true);
        peer.upload_only = pid != 4;
        peer.connected_at = now - Duration::from_secs(u64::from(10 * (5 - pid)));
        peers.insert(pid, peer);
        rxs.push(rx);
    }
    assert_eq!(
        inbound_eviction_victim(&peers, &[], recycle(true, now, &PeerRanker::default())),
        Some(1)
    );
    assert_eq!(
        inbound_eviction_victim(&peers, &[1], recycle(true, now, &PeerRanker::default())),
        Some(2)
    );
    assert_eq!(
        inbound_eviction_victim(
            &peers,
            &[1, 2, 3],
            recycle(true, now, &PeerRanker::default())
        ),
        None
    );
    assert_eq!(
        inbound_eviction_victim(&peers, &[], recycle(false, now, &PeerRanker::default())),
        None
    );
    peers.get_mut(&1).unwrap().peer_interested = true;
    assert_eq!(
        inbound_eviction_victim(&peers, &[], recycle(true, now, &PeerRanker::default())),
        Some(2)
    );
}

fn crowded_swarm(
    count: u32,
    age: Duration,
) -> (HashMap<u32, Peer>, Vec<mpsc::Receiver<PeerCommand>>) {
    let mut peers = HashMap::new();
    let mut rxs = Vec::new();
    for pid in 1..=count {
        let (mut peer, rx) = choke_peer(false, true);
        peer.upload_only = true;
        peer.connected_at = Instant::now() - age - Duration::from_secs(u64::from(pid));
        peers.insert(pid, peer);
        rxs.push(rx);
    }
    (peers, rxs)
}

#[test]
fn a_downloading_torrent_never_drops_a_peer_for_an_inbound_arrival() {
    let (peers, _rxs) = crowded_swarm(4, PEER_USELESS_AFTER + Duration::from_secs(60));
    let mut evictions = Vec::new();
    assert!(!redundant_peers(
        &peers,
        recycle(false, Instant::now(), &PeerRanker::default()),
        8
    )
    .is_empty());
    let room = inbound_room(
        &peers,
        &mut evictions,
        4,
        false,
        recycle(false, Instant::now(), &PeerRanker::default()),
    );
    assert!(room.crowded);
    assert_eq!(room.victim, None);
    let room = inbound_room(
        &peers,
        &mut evictions,
        4,
        false,
        recycle(true, Instant::now(), &PeerRanker::default()),
    );
    assert!(room.crowded);
    assert!(room.victim.is_some());
}

#[test]
fn a_paused_or_roomy_torrent_picks_no_inbound_victim() {
    let (peers, _rxs) = crowded_swarm(4, Duration::from_secs(600));
    let mut evictions = Vec::new();
    let paused = inbound_room(
        &peers,
        &mut evictions,
        4,
        true,
        recycle(true, Instant::now(), &PeerRanker::default()),
    );
    assert!(paused.crowded && paused.victim.is_none());
    let roomy = inbound_room(
        &peers,
        &mut evictions,
        5,
        false,
        recycle(true, Instant::now(), &PeerRanker::default()),
    );
    assert!(!roomy.crowded && roomy.victim.is_none());
}

#[test]
fn queued_evictions_free_room_only_while_their_peers_are_still_connected() {
    let (mut peers, _rxs) = crowded_swarm(4, Duration::from_secs(600));
    let mut evictions = Vec::new();
    let room = inbound_room(
        &peers,
        &mut evictions,
        4,
        false,
        recycle(true, Instant::now(), &PeerRanker::default()),
    );
    let victim = room.victim.expect("a finished torrent frees a slot");
    evictions.push(victim);
    let pending = inbound_room(
        &peers,
        &mut evictions,
        4,
        false,
        recycle(true, Instant::now(), &PeerRanker::default()),
    );
    assert!(!pending.crowded);
    assert_eq!(evictions, vec![victim]);

    peers.remove(&victim);
    evictions.push(victim);
    let gone = inbound_room(
        &peers,
        &mut evictions,
        3,
        false,
        recycle(true, Instant::now(), &PeerRanker::default()),
    );
    assert!(evictions.is_empty());
    assert!(gone.crowded);
    assert!(gone.victim.is_some());
}

fn redundant_swarm(
    addrs: &[SocketAddr],
    connected: Instant,
) -> (HashMap<u32, Peer>, Vec<mpsc::Receiver<PeerCommand>>) {
    let mut peers = HashMap::new();
    let mut rxs = Vec::new();
    for (index, addr) in addrs.iter().enumerate() {
        let (mut peer, rx) = choke_peer(false, true);
        peer.addr = *addr;
        peer.listen_addr = Some(*addr);
        peer.upload_only = true;
        peer.connected_at = connected + Duration::from_millis(index as u64);
        peers.insert(index as u32 + 1, peer);
        rxs.push(rx);
    }
    (peers, rxs)
}

#[test]
fn redundant_peers_of_one_age_window_are_recycled_lowest_priority_first() {
    let ranker = elected_ranker();
    let now = Instant::now();
    let mut addrs = priority_pool(6);
    addrs.swap(0, 5);
    addrs.swap(2, 3);
    let (peers, _rxs) = redundant_swarm(&addrs, now - Duration::from_secs(40));
    let mut by_priority: Vec<u32> = (1..=6).collect();
    by_priority.sort_by_key(|&pid| ranker.priority(addrs[pid as usize - 1]).unwrap());
    assert_ne!(by_priority, (1..=6).collect::<Vec<u32>>());

    assert_eq!(
        redundant_peers(&peers, recycle(true, now, &ranker), 6),
        by_priority
    );
    assert_eq!(
        redundant_peers(&peers, recycle(true, now, &ranker), 2),
        by_priority[..2]
    );
    assert_eq!(
        redundant_peers(&peers, recycle(true, now, &PeerRanker::default()), 6),
        (1..=6).collect::<Vec<u32>>()
    );
}

#[test]
fn an_older_redundant_peer_still_goes_before_a_younger_low_priority_one() {
    let ranker = elected_ranker();
    let now = Instant::now();
    let pool = priority_pool(2);
    let (best, worst) = (pool[0], pool[1]);
    let (mut peers, _rxs) = redundant_swarm(&[best, worst], now - Duration::from_secs(40));
    peers.get_mut(&2).unwrap().connected_at =
        now - Duration::from_secs(40) + EVICTION_TIE_WINDOW + Duration::from_secs(1);
    assert_eq!(
        redundant_peers(&peers, recycle(true, now, &ranker), 2),
        vec![1, 2]
    );
    peers.get_mut(&2).unwrap().connected_at =
        now - Duration::from_secs(40) + Duration::from_secs(1);
    assert_eq!(
        redundant_peers(&peers, recycle(true, now, &ranker), 2),
        vec![2, 1]
    );
}

#[test]
fn priority_never_makes_a_productive_peer_recyclable() {
    let ranker = elected_ranker();
    let now = Instant::now();
    let old = now - PEER_USELESS_AFTER - Duration::from_secs(67);
    let pool = priority_pool(5);
    let (mut peers, _rxs) = redundant_swarm(&pool, old);
    for peer in peers.values_mut() {
        peer.upload_only = false;
    }
    peers.get_mut(&5).unwrap().downloaded_total = 1;
    peers.get_mut(&4).unwrap().peer_interested = true;
    peers.get_mut(&3).unwrap().am_interested = true;
    peers.get_mut(&3).unwrap().peer_choking = false;
    let recycled = redundant_peers(&peers, recycle(false, now, &ranker), 8);
    assert_eq!(recycled, vec![2, 1]);
}

#[test]
fn a_candidate_without_a_priority_keeps_the_age_order() {
    let ranker = elected_ranker();
    let now = Instant::now();
    let mut addrs = priority_pool(3);
    addrs.push(SocketAddr::from((
        std::net::Ipv6Addr::new(0x2001, 0xdb8, 2, 0, 0, 0, 0, 5),
        6881,
    )));
    let (peers, _rxs) = redundant_swarm(&addrs, now - Duration::from_secs(40));
    assert_eq!(
        redundant_peers(&peers, recycle(true, now, &ranker), 8),
        vec![1, 2, 3, 4]
    );
}

#[test]
fn an_inbound_arrival_recycles_the_lowest_priority_redundant_peer() {
    let ranker = elected_ranker();
    let now = Instant::now();
    let mut addrs = priority_pool(4);
    addrs.swap(0, 3);
    let (peers, _rxs) = redundant_swarm(&addrs, now - Duration::from_secs(40));
    let mut by_priority: Vec<u32> = (1..=4).collect();
    by_priority.sort_by_key(|&pid| ranker.priority(addrs[pid as usize - 1]).unwrap());
    assert_eq!(
        inbound_eviction_victim(&peers, &[], recycle(true, now, &ranker)),
        Some(by_priority[0])
    );
    assert_eq!(
        inbound_eviction_victim(&peers, &[by_priority[0]], recycle(true, now, &ranker)),
        Some(by_priority[1])
    );
    assert_eq!(
        inbound_eviction_victim(&peers, &[], recycle(false, now, &ranker)),
        None
    );
}

#[test]
fn retries_are_queued_in_due_order() {
    let addr = |n: u16| test_peer(53_000 + n);
    let mut queues = PeerQueues::default();
    schedule_peer_retry(addr(1), false, 3, &mut queues);
    schedule_peer_retry(addr(2), false, 0, &mut queues);
    schedule_peer_retry(addr(3), false, 1, &mut queues);
    let order: Vec<_> = queues.dial_retries.iter().map(|(a, _)| *a).collect();
    assert_eq!(order, vec![addr(2), addr(3), addr(1)]);
    schedule_peer_retry(addr(4), true, 1, &mut queues);
    schedule_peer_retry(addr(5), true, 0, &mut queues);
    assert_eq!(
        queues.useful_redials.front().map(|(a, _)| *a),
        Some(addr(5))
    );
}

#[test]
fn a_download_with_no_peers_redials_its_useful_ones_sooner() {
    for failures in 1..STARVED_FAILURE_LIMIT {
        assert_eq!(retry_failures(true, true, failures), 1);
    }
    assert_eq!(retry_failures(true, true, 0), 0);
    assert_eq!(
        retry_failures(true, true, STARVED_FAILURE_LIMIT),
        STARVED_FAILURE_LIMIT
    );
    assert_eq!(retry_failures(true, false, 3), 3);
    assert_eq!(retry_failures(false, true, 3), 3);
}

#[test]
fn fd_exhaustion_is_not_charged_as_a_dial_failure() {
    let mut failures = HashMap::new();
    let a = test_peer(53_101);
    assert_eq!(settle_dial_failures(&mut failures, a, true, true), 0);
    assert!(failures.is_empty());
    assert_eq!(settle_dial_failures(&mut failures, a, false, true), 1);
    assert_eq!(settle_dial_failures(&mut failures, a, true, true), 0);
    assert_eq!(failures.get(&a), Some(&1));
    assert_eq!(settle_dial_failures(&mut failures, a, false, false), 0);
    assert!(failures.is_empty());
}

#[test]
fn dial_failures_and_useful_peers_stay_bounded() {
    let mut failures = HashMap::new();
    let a = test_peer(53_100);
    assert_eq!(bump_dial_failures(&mut failures, a), 1);
    assert_eq!(bump_dial_failures(&mut failures, a), 2);
    let mut useful = HashMap::new();
    for n in 0..(MAX_USEFUL_PEERS as u32 + 50) {
        let addr = SocketAddr::from(([10, 0, (n >> 8) as u8, n as u8], 6881));
        remember_useful_peer(&mut useful, addr, 8);
    }
    assert_eq!(useful.len(), MAX_USEFUL_PEERS);
}

#[test]
fn duplicate_peer_ids_keep_the_link_the_lower_id_initiated() {
    let mk = |outbound: bool, id: Id20| {
        let (tx, _rx) = mpsc::channel(4);
        Peer::connected(test_peer(53_200), tx, 1, 4, 8, outbound, true, Some(id))
    };
    let low = Id20::new([1; 20]);
    let high = Id20::new([9; 20]);
    let mut peers = HashMap::new();
    peers.insert(1, mk(true, high));
    assert!(matches!(
        resolve_duplicate(&peers, test_peer(1).ip(), Some(high), low, false),
        DuplicateAction::RejectNew
    ));
    assert!(matches!(
        resolve_duplicate(&peers, test_peer(1).ip(), Some(high), Id20::new([200; 20]), false),
        DuplicateAction::ReplaceOld(old) if old == vec![1]
    ));
    assert!(matches!(
        resolve_duplicate(&peers, test_peer(1).ip(), Some(high), low, true),
        DuplicateAction::RejectNew
    ));
    assert!(matches!(
        resolve_duplicate(&peers, test_peer(1).ip(), None, low, false),
        DuplicateAction::Keep
    ));
    assert!(matches!(
        resolve_duplicate(&peers, test_peer(1).ip(), Some(low), low, false),
        DuplicateAction::Keep
    ));
}

#[test]
fn private_peer_policy_allows_tracker_only() {
    let tracker = test_peer(15_001);
    let dht = test_peer(15_002);
    let auth = HashSet::new();
    assert!(peer_source_allowed(
        true,
        PeerSource::Tracker,
        tracker,
        &auth
    ));
    assert!(!peer_source_allowed(true, PeerSource::Dht, dht, &auth));
    assert!(!peer_source_allowed(true, PeerSource::Manual, dht, &auth));
}

#[test]
fn private_peer_policy_allows_reconnect_to_authorized_endpoint() {
    let addr = test_peer(15_003);
    let auth = HashSet::from([addr]);
    assert!(peer_source_allowed(true, PeerSource::Pex, addr, &auth));
    assert!(peer_source_allowed(true, PeerSource::Manual, addr, &auth));
}

#[test]
fn public_peer_policy_accepts_all_sources() {
    let addr = test_peer(15_004);
    let auth = HashSet::new();
    for source in [
        PeerSource::Manual,
        PeerSource::Tracker,
        PeerSource::Dht,
        PeerSource::Lsd,
        PeerSource::Pex,
    ] {
        assert!(peer_source_allowed(false, source, addr, &auth));
    }
}
