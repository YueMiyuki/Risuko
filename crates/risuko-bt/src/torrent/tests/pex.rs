use super::*;

#[test]
fn holepunch_rendezvous_reaches_inbound_peer_by_listen_addr() {
    let mut fx = HolepunchFixture::new();
    let target_listen = test_peer(14_011);
    let (target_tx, mut target_rx) = mpsc::channel(4);
    let mut target = Peer::connected(
        test_peer(51_000),
        target_tx,
        test_piece_lane(),
        1,
        1,
        1,
        false,
        false,
        None,
    );
    target.listen_addr = Some(target_listen);
    target.their_ut_holepunch_id = Some(9);
    fx.peers.insert(1, target);
    let initiator = SocketAddr::from(([198, 51, 100, 7], 14_012));
    let (from_cmd, mut from_rx) = mpsc::channel(4);
    let mut budget = holepunch_budget(fx.now);

    fx.handle(
        rendezvous_msg(target_listen),
        &hp_sender(2, initiator, &from_cmd),
        &mut budget,
    );

    let (ext, msg) = sent_holepunch(target_rx.try_recv().unwrap());
    assert_eq!(
        (ext, msg.msg_type, msg.addr),
        (9, holepunch_type::CONNECT, initiator)
    );
    let (ext, msg) = sent_holepunch(from_rx.try_recv().unwrap());
    assert_eq!(
        (ext, msg.msg_type, msg.addr),
        (7, holepunch_type::CONNECT, target_listen)
    );
}

#[test]
fn ip_budgets_stay_bounded_and_are_pruned_only_once_settled() {
    let t0 = Instant::now();
    let ip = |n: usize| IpAddr::from([198, 51, (n / 250) as u8, (n % 250) as u8 + 1]);
    let mut budgets = IpBudgets::default();
    for n in 0..MAX_IP_BUDGETS + 10 {
        let at = t0 + Duration::from_millis(n as u64);
        budgets.entry(ip(n), at).connect.take(1, at);
    }
    assert_eq!(budgets.entries.len(), MAX_IP_BUDGETS);
    assert!(!budgets.entries.contains_key(&ip(0)));
    assert!(budgets.entries.contains_key(&ip(MAX_IP_BUDGETS + 9)));

    budgets.prune(t0 + Duration::from_secs(1));
    assert_eq!(budgets.entries.len(), MAX_IP_BUDGETS);

    let drained = ip(MAX_IP_BUDGETS + 9);
    let at = t0 + Duration::from_secs(2);
    budgets.entry(drained, at).pex.take(PEX_ACCEPT_BURST, at);
    budgets.prune(t0 + Duration::from_secs(30));
    assert_eq!(budgets.entries.len(), 1);
    assert!(budgets.entries.contains_key(&drained));

    budgets.prune(at + PEX_ACCEPT_REFILL * PEX_ACCEPT_BURST + Duration::from_secs(1));
    assert!(budgets.entries.is_empty());
}

#[test]
fn holepunch_messages_from_peers_without_the_extension_are_ignored() {
    let mut fx = HolepunchFixture::new();
    let (target_tx, mut target_rx) = mpsc::channel(4);
    let target_addr = test_peer(14_221);
    let mut target = Peer::connected(
        target_addr,
        target_tx,
        test_piece_lane(),
        1,
        1,
        1,
        true,
        false,
        None,
    );
    target.their_ut_holepunch_id = Some(9);
    fx.peers.insert(1, target);
    let (cmd, mut rx) = mpsc::channel(4);
    let mut sender = hp_sender(2, test_peer(14_220), &cmd);
    sender.hp_id = None;
    let mut budget = holepunch_budget(fx.now);

    fx.handle(connect_msg(test_peer(14_222)), &sender, &mut budget);
    fx.handle(rendezvous_msg(target_addr), &sender, &mut budget);

    assert_eq!(fx.queued(), 0);
    assert!(target_rx.try_recv().is_err());
    assert!(rx.try_recv().is_err());
}

#[test]
fn pex_contacts_drop_local_addresses_for_public_sources() {
    let now = Instant::now();
    let mut budget = TokenBucket::new(PEX_ACCEPT_BURST, PEX_ACCEPT_REFILL, now);
    let added = vec![
        (SocketAddr::from(([127, 0, 0, 1], 6881)), 0),
        (SocketAddr::from(([10, 0, 0, 5], 6881)), 0),
        (SocketAddr::from(([192, 168, 0, 9], 6881)), 0),
        (SocketAddr::from(([198, 51, 100, 4], 6881)), 0),
    ];

    let public = admit_pex_contacts(
        IpAddr::from([203, 0, 113, 1]),
        added.clone(),
        false,
        &HashSet::new(),
        &mut budget,
        now,
    );
    assert_eq!(public, vec![added[3]]);

    let lan = admit_pex_contacts(
        IpAddr::from([192, 168, 0, 2]),
        added.clone(),
        false,
        &HashSet::new(),
        &mut budget,
        now,
    );
    assert_eq!(lan, added[1..].to_vec());

    let loopback = admit_pex_contacts(
        IpAddr::from([127, 0, 0, 1]),
        added.clone(),
        false,
        &HashSet::new(),
        &mut budget,
        now,
    );
    assert_eq!(loopback, added);
}

#[test]
fn pex_contacts_keep_one_port_per_ip() {
    let now = Instant::now();
    let mut budget = TokenBucket::new(PEX_ACCEPT_BURST, PEX_ACCEPT_REFILL, now);
    let victim = IpAddr::from([198, 51, 100, 9]);
    let mut added: Vec<(SocketAddr, u8)> = (0..50u16)
        .map(|port| (SocketAddr::new(victim, 7000 + port), 0))
        .collect();
    added.push((SocketAddr::from(([198, 51, 100, 10], 6881)), 0));

    let admitted = admit_pex_contacts(
        IpAddr::from([203, 0, 113, 1]),
        added,
        false,
        &HashSet::new(),
        &mut budget,
        now,
    );

    assert_eq!(
        admitted,
        vec![
            (SocketAddr::new(victim, 7000), 0),
            (SocketAddr::from(([198, 51, 100, 10], 6881)), 0)
        ]
    );
}

#[test]
fn pex_contacts_from_loopback_sources_keep_every_port() {
    let now = Instant::now();
    let mut budget = TokenBucket::new(PEX_ACCEPT_BURST, PEX_ACCEPT_REFILL, now);
    let added: Vec<(SocketAddr, u8)> = (0..5u16)
        .map(|port| (SocketAddr::from(([127, 0, 0, 1], 7000 + port)), 0))
        .collect();

    let admitted = admit_pex_contacts(
        IpAddr::from([127, 0, 0, 1]),
        added.clone(),
        false,
        &HashSet::new(),
        &mut budget,
        now,
    );

    assert_eq!(admitted, added);
}

#[test]
fn pex_contacts_skip_seeds_once_the_torrent_is_complete() {
    let now = Instant::now();
    let mut budget = TokenBucket::new(PEX_ACCEPT_BURST, PEX_ACCEPT_REFILL, now);
    let seed = (SocketAddr::from(([198, 51, 100, 4], 6881)), pex_flag::SEED);
    let leecher = (SocketAddr::from(([198, 51, 100, 5], 6881)), 0);

    let source = IpAddr::from([203, 0, 113, 1]);
    assert_eq!(
        admit_pex_contacts(
            source,
            vec![seed, leecher],
            true,
            &HashSet::new(),
            &mut budget,
            now
        ),
        vec![leecher]
    );
    assert_eq!(
        admit_pex_contacts(
            source,
            vec![seed, leecher],
            false,
            &HashSet::new(),
            &mut budget,
            now
        ),
        vec![seed, leecher]
    );
}

#[test]
fn pex_budget_is_only_spent_on_unknown_contacts() {
    let now = Instant::now();
    let mut budget = TokenBucket::new(PEX_ACCEPT_BURST, PEX_ACCEPT_REFILL, now);
    assert_eq!(budget.take(PEX_ACCEPT_BURST, now), PEX_ACCEPT_BURST);
    let known: Vec<(SocketAddr, u8)> = (1..=50u8)
        .map(|host| (SocketAddr::from(([198, 51, 100, host], 6881)), 0))
        .collect();
    let fresh: Vec<(SocketAddr, u8)> = (1..=5u8)
        .map(|host| (SocketAddr::from(([198, 51, 101, host], 6881)), 0))
        .collect();
    let known_addrs = known.iter().map(|(addr, _)| *addr).collect::<HashSet<_>>();
    let mut added = known.clone();
    added.extend(fresh);

    let admitted = admit_pex_contacts(
        IpAddr::from([203, 0, 113, 1]),
        added,
        false,
        &known_addrs,
        &mut budget,
        now,
    );

    assert_eq!(admitted, known);
}

#[test]
fn pex_acceptance_is_budgeted_per_source() {
    let now = Instant::now();
    let mut budget = TokenBucket::new(PEX_ACCEPT_BURST, PEX_ACCEPT_REFILL, now);
    let source = IpAddr::from([203, 0, 113, 1]);
    let batch = |round: u8| -> Vec<(SocketAddr, u8)> {
        (0..50u8)
            .map(|host| {
                (
                    SocketAddr::from(([198, 51, 100 + round, host + 1], 6881)),
                    0,
                )
            })
            .collect()
    };

    let mut total = 0;
    for round in 0..20u8 {
        total += admit_pex_contacts(
            source,
            batch(round),
            false,
            &HashSet::new(),
            &mut budget,
            now,
        )
        .len();
    }
    assert_eq!(total, PEX_ACCEPT_BURST as usize);

    let later = now + PEX_ACCEPT_REFILL * 10;
    assert_eq!(
        admit_pex_contacts(
            source,
            batch(30),
            false,
            &HashSet::new(),
            &mut budget,
            later
        )
        .len(),
        10
    );
}

#[test]
fn token_bucket_refills_gradually_and_never_exceeds_its_cap() {
    let now = Instant::now();
    let mut bucket = TokenBucket::new(4, Duration::from_secs(10), now);
    assert_eq!(bucket.take(10, now), 4);
    assert_eq!(bucket.take(1, now), 0);
    assert_eq!(bucket.take(1, now + Duration::from_secs(9)), 0);
    assert_eq!(bucket.take(1, now + Duration::from_secs(10)), 1);
    assert_eq!(bucket.take(10, now + Duration::from_secs(10_000)), 4);
    assert_eq!(bucket.take(1, now), 0);
}

#[test]
fn pex_bookkeeping_waits_for_a_delivered_message() {
    let neighbour_addr = SocketAddr::from(([198, 51, 100, 30], 6881));
    let gone_addr = SocketAddr::from(([198, 51, 100, 31], 6881));
    let (tx, mut rx) = mpsc::channel(1);
    let mut recipient = Peer::connected(
        test_peer(14_300),
        tx,
        test_piece_lane(),
        1,
        1,
        1,
        true,
        false,
        None,
    );
    recipient.their_ut_pex_id = Some(4);
    recipient.pex_sent.insert(gone_addr);
    recipient
        .cmd_tx
        .try_send(PeerCommand::Send(Message::KeepAlive))
        .unwrap();
    let (other_tx, _other_rx) = mpsc::channel(1);
    let neighbour = Peer::connected(
        neighbour_addr,
        other_tx,
        test_piece_lane(),
        1,
        1,
        1,
        true,
        false,
        None,
    );
    let mut peers = HashMap::from([(1u32, recipient), (2u32, neighbour)]);

    send_pex_updates(&mut peers, 8);

    assert!(!peers[&1].pex_sent.contains(&neighbour_addr));
    assert!(peers[&1].pex_sent.contains(&gone_addr));
    assert!(matches!(
        rx.try_recv(),
        Ok(PeerCommand::Send(Message::KeepAlive))
    ));

    send_pex_updates(&mut peers, 8);

    assert_eq!(peers[&1].pex_sent, HashSet::from([neighbour_addr]));
    let Ok(PeerCommand::Send(Message::Extended { ext_id: 4, payload })) = rx.try_recv() else {
        panic!("expected a ut_pex message");
    };
    let update = crate::wire::extended::parse_ut_pex_full(&payload).unwrap();
    assert_eq!(
        update.added.iter().map(|(a, _)| *a).collect::<Vec<_>>(),
        [neighbour_addr]
    );
    assert_eq!(update.dropped, [gone_addr]);
}

#[test]
fn pex_advertises_mapped_listen_addresses_as_plain_ipv4() {
    let mapped: SocketAddr = "[::ffff:198.51.100.44]:6881".parse().unwrap();
    let plain = SocketAddr::from(([198, 51, 100, 44], 6881));
    let (recipient_tx, mut rx) = mpsc::channel(4);
    let mut recipient = Peer::connected(
        test_peer(14_315),
        recipient_tx,
        test_piece_lane(),
        1,
        1,
        1,
        true,
        false,
        None,
    );
    recipient.their_ut_pex_id = Some(4);
    let (tx, _rx) = mpsc::channel(1);
    let mut neighbour = Peer::connected(mapped, tx, test_piece_lane(), 1, 1, 1, false, false, None);
    neighbour.listen_addr = Some(mapped);
    let mut peers = HashMap::from([(1u32, recipient), (2u32, neighbour)]);

    send_pex_updates(&mut peers, 8);

    let Ok(PeerCommand::Send(Message::Extended { payload, .. })) = rx.try_recv() else {
        panic!("expected a ut_pex message");
    };
    let update = crate::wire::extended::parse_ut_pex_full(&payload).unwrap();
    assert_eq!(
        update.added.iter().map(|(a, _)| *a).collect::<Vec<_>>(),
        [plain]
    );
    assert_eq!(peers[&1].pex_sent, HashSet::from([plain]));
}

#[test]
fn pex_withholds_local_contacts_from_public_recipients() {
    let lan_addr = SocketAddr::from(([192, 168, 1, 5], 6881));
    let public_addr = SocketAddr::from(([198, 51, 100, 40], 6881));
    let (public_tx, mut public_rx) = mpsc::channel(4);
    let mut public = Peer::connected(
        test_peer(14_310),
        public_tx,
        test_piece_lane(),
        1,
        1,
        1,
        true,
        false,
        None,
    );
    public.their_ut_pex_id = Some(4);
    let (lan_tx, mut lan_rx) = mpsc::channel(4);
    let mut lan = Peer::connected(
        SocketAddr::from(([192, 168, 1, 9], 6881)),
        lan_tx,
        test_piece_lane(),
        1,
        1,
        1,
        true,
        false,
        None,
    );
    lan.their_ut_pex_id = Some(4);
    let (a_tx, _a_rx) = mpsc::channel(1);
    let lan_peer = Peer::connected(
        lan_addr,
        a_tx,
        test_piece_lane(),
        1,
        1,
        1,
        true,
        false,
        None,
    );
    let (b_tx, _b_rx) = mpsc::channel(1);
    let public_peer = Peer::connected(
        public_addr,
        b_tx,
        test_piece_lane(),
        1,
        1,
        1,
        true,
        false,
        None,
    );
    let mut peers = HashMap::from([(1u32, public), (2, lan), (3, lan_peer), (4, public_peer)]);

    send_pex_updates(&mut peers, 8);

    let contacts = |rx: &mut mpsc::Receiver<PeerCommand>| {
        let Ok(PeerCommand::Send(Message::Extended { payload, .. })) = rx.try_recv() else {
            panic!("expected a ut_pex message");
        };
        let mut added = crate::wire::extended::parse_ut_pex_full(&payload)
            .unwrap()
            .added
            .into_iter()
            .map(|(a, _)| a)
            .collect::<Vec<_>>();
        added.sort();
        added
    };
    assert!(contacts(&mut public_rx).iter().all(|a| *a != lan_addr));
    assert!(peers[&1].pex_sent.contains(&public_addr));
    assert!(!peers[&1].pex_sent.contains(&lan_addr));
    let seen_by_lan = contacts(&mut lan_rx);
    assert!(seen_by_lan.contains(&lan_addr) && seen_by_lan.contains(&public_addr));
}

#[test]
fn holepunch_rendezvous_naming_the_relay_returns_no_self() {
    let mut fx = HolepunchFixture::new();
    let initiator = SocketAddr::from(([198, 51, 100, 7], 14_251));
    let relay_public = IpAddr::from([203, 0, 113, 9]);
    let (cmd, mut rx) = mpsc::channel(4);
    let mut budget = holepunch_budget(fx.now);
    let mut sender = hp_sender(2, initiator, &cmd);
    sender.their_view_of_us = Some(relay_public);

    fx.handle(
        rendezvous_msg(SocketAddr::new(relay_public, 6881)),
        &sender,
        &mut budget,
    );
    let (ext, msg) = sent_holepunch(rx.try_recv().unwrap());
    assert_eq!(
        (ext, msg.msg_type, msg.err_code),
        (7, holepunch_type::ERROR, holepunch_err::NO_SELF)
    );

    sender.their_view_of_us = Some("::ffff:203.0.113.9".parse().unwrap());
    fx.handle(
        rendezvous_msg(SocketAddr::new(relay_public, 6881)),
        &sender,
        &mut budget,
    );
    assert_eq!(
        sent_holepunch(rx.try_recv().unwrap()).1.err_code,
        holepunch_err::NO_SELF
    );

    fx.handle(
        rendezvous_msg(SocketAddr::new(relay_public, 7777)),
        &sender,
        &mut budget,
    );
    assert_eq!(
        sent_holepunch(rx.try_recv().unwrap()).1.err_code,
        holepunch_err::NOT_CONNECTED
    );
}

#[test]
fn pex_candidates_leave_backlog_room_for_other_sources() {
    let mut queues = PeerQueues::default();
    let blocklist = RwLock::new(BlockList::default());

    for n in 0..MAX_PEER_BACKLOG as u32 + 100 {
        let addr = SocketAddr::from(([198, 51, 100, (n % 250) as u8 + 1], 10_000 + n as u16));
        queue_sourced_candidate(addr, PeerSource::Pex, false, &mut queues, &blocklist);
    }
    assert_eq!(queues.backlog.len(), MAX_PEX_BACKLOG);

    let tracker = SocketAddr::from(([192, 0, 2, 77], 6881));
    let mut queue = |addr, source, known_useful| {
        queue_sourced_candidate(addr, source, known_useful, &mut queues, &blocklist)
    };
    let late_pex = SocketAddr::from(([192, 0, 2, 78], 6881));
    assert!(!queue(late_pex, PeerSource::Pex, false));
    assert!(queue(tracker, PeerSource::Tracker, false));
    let useful_pex = SocketAddr::from(([192, 0, 2, 79], 6881));
    assert!(queue(useful_pex, PeerSource::Pex, true));
    assert_eq!(queues.priority.back(), Some(&useful_pex));
    assert_eq!(queues.backlog.back(), Some(&tracker));
}

fn pex_message(addrs: &[SocketAddr], dropped: &[SocketAddr]) -> Bytes {
    let added: Vec<(SocketAddr, u8)> = addrs.iter().map(|addr| (*addr, 0)).collect();
    crate::wire::extended::build_ut_pex(&added, dropped)
}

struct PexIntake {
    known_addrs: HashSet<SocketAddr>,
    budgets: IpBudgets,
    sources: HashMap<SocketAddr, u32>,
    now: Instant,
}

impl PexIntake {
    fn new() -> Self {
        Self {
            known_addrs: HashSet::new(),
            budgets: IpBudgets::default(),
            sources: HashMap::new(),
            now: Instant::now(),
        }
    }

    fn ingest(&mut self, pid: u32, payload: &[u8]) -> Vec<SocketAddr> {
        self.ingest_ranked(pid, payload, &PeerRanker::default())
    }

    fn ingest_ranked(&mut self, pid: u32, payload: &[u8], ranker: &PeerRanker) -> Vec<SocketAddr> {
        let source = IpAddr::from([198, 51, 100, 7]);
        self.now += PEX_MIN_INBOUND_GAP;
        ingest_pex(
            pid,
            source,
            payload,
            false,
            &self.known_addrs,
            &mut self.budgets,
            &mut self.sources,
            self.now,
            ranker,
        )
    }
}

#[test]
fn pex_intake_remembers_the_relay_and_spaces_messages_apart() {
    let mut intake = PexIntake::new();
    let a = SocketAddr::from(([198, 51, 100, 21], 6881));
    let b = SocketAddr::from(([198, 51, 100, 22], 6881));
    assert_eq!(intake.ingest(3, &pex_message(&[a, b], &[])), vec![a, b]);
    assert_eq!(intake.sources.get(&a), Some(&3));
    assert_eq!(intake.sources.get(&b), Some(&3));

    let c = SocketAddr::from(([198, 51, 100, 23], 6881));
    let payload = pex_message(&[c], &[]);
    let too_soon = ingest_pex(
        3,
        IpAddr::from([198, 51, 100, 7]),
        &payload,
        false,
        &intake.known_addrs,
        &mut intake.budgets,
        &mut intake.sources,
        intake.now + Duration::from_secs(1),
        &PeerRanker::default(),
    );
    assert!(too_soon.is_empty());
    assert!(!intake.sources.contains_key(&c));
}

#[test]
fn pex_contacts_are_queued_highest_priority_first_and_every_relay_is_remembered() {
    let pool = priority_pool(12);
    let mut wire = pool.clone();
    wire.reverse();
    let mut intake = PexIntake::new();
    let ordered = intake.ingest_ranked(5, &pex_message(&wire, &[]), &elected_ranker());
    assert_eq!(ordered, pool);
    assert!(pool.iter().all(|addr| intake.sources.get(addr) == Some(&5)));

    let mut unranked = PexIntake::new();
    assert_eq!(unranked.ingest(5, &pex_message(&wire, &[])), wire);
}

#[test]
fn pex_intake_spends_the_source_addresses_shared_budget() {
    let mut intake = PexIntake::new();
    let mut accepted = 0;
    let mut last_batch = 0;
    for message in 0..5u8 {
        let addrs: Vec<SocketAddr> = (1..=MAX_PEX_ADDED_PER_MSG as u8)
            .map(|n| SocketAddr::from(([198, 51, 100 + message, n], 6881)))
            .collect();
        last_batch = intake.ingest(1, &pex_message(&addrs, &[])).len();
        accepted += last_batch;
    }
    assert!(last_batch < MAX_PEX_ADDED_PER_MSG, "{last_batch}");
    assert!(accepted > PEX_ACCEPT_BURST as usize, "{accepted}");
    assert!(accepted < 5 * MAX_PEX_ADDED_PER_MSG, "{accepted}");
}

#[test]
fn a_dropped_contact_only_clears_the_relay_that_announced_it() {
    let mut intake = PexIntake::new();
    let plain = SocketAddr::from(([198, 51, 100, 31], 6881));
    let mapped = SocketAddr::from((
        std::net::Ipv6Addr::from([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 198, 51, 100, 32]),
        6881,
    ));
    let canonical = canonical_addr(mapped);
    assert_ne!(mapped, canonical);
    intake.ingest(3, &pex_message(&[plain, mapped], &[]));
    assert_eq!(intake.sources.get(&canonical), Some(&3));

    intake.ingest(4, &pex_message(&[], &[plain, mapped]));
    assert_eq!(intake.sources.get(&plain), Some(&3));
    assert_eq!(intake.sources.get(&canonical), Some(&3));

    intake.ingest(3, &pex_message(&[], &[plain, mapped]));
    assert!(intake.sources.is_empty());
}
