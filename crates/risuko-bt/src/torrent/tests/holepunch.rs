use super::*;

#[test]
fn holepunch_connect_evicts_the_oldest_target_at_the_cap() {
    let mut fx = HolepunchFixture::new();
    let target = test_peer(14_101);
    let stale = SocketAddr::from(([203, 0, 113, 1], 20_000));
    for n in 0..MAX_HOLEPUNCH_ENTRIES {
        fx.holepunch.note_target(
            SocketAddr::from(([203, 0, 113, 1], 20_000 + n as u16)),
            fx.now + Duration::from_millis(n as u64),
        );
    }
    let (cmd, _rx) = mpsc::channel(1);
    let mut budget = holepunch_budget(fx.now);

    fx.handle(
        connect_msg(target),
        &hp_sender(1, test_peer(14_102), &cmd),
        &mut budget,
    );

    assert_eq!(fx.queues.priority, VecDeque::from([target]));
    assert_eq!(fx.holepunch.targets.len(), MAX_HOLEPUNCH_ENTRIES);
    assert!(fx.holepunch.targets.contains_key(&target));
    assert!(!fx.holepunch.targets.contains_key(&stale));
}

#[test]
fn holepunch_connect_skips_blocked_target() {
    let mut fx = HolepunchFixture::new();
    let target = test_peer(14_001);
    fx.blocklist.write().replace(&[target.ip().to_string()]);
    let (cmd, _rx) = mpsc::channel(1);
    let mut budget = holepunch_budget(fx.now);

    fx.handle(
        connect_msg(target),
        &hp_sender(1, test_peer(14_002), &cmd),
        &mut budget,
    );

    assert_eq!(fx.queued(), 0);
    assert!(fx.queues.known.is_empty());
    assert!(fx.holepunch.targets.is_empty());
}

#[test]
fn mse_capable_peers_are_dialed_encrypted_first() {
    use crate::peer::EncryptionPolicy;
    assert_eq!(
        dial_policy(EncryptionPolicy::Prefer, true),
        EncryptionPolicy::PreferEncrypted
    );
    assert_eq!(
        dial_policy(EncryptionPolicy::Prefer, false),
        EncryptionPolicy::Prefer
    );
    assert_eq!(
        dial_policy(EncryptionPolicy::PlaintextOnly, true),
        EncryptionPolicy::PlaintextOnly
    );
    assert_eq!(
        dial_policy(EncryptionPolicy::RequireEncryption, true),
        EncryptionPolicy::RequireEncryption
    );
}

#[test]
fn holepunch_connect_marks_target_for_utp_first_dial() {
    let mut fx = HolepunchFixture::new();
    let target = test_peer(14_003);
    let (cmd, _rx) = mpsc::channel(1);
    let mut budget = holepunch_budget(fx.now);

    fx.handle(
        connect_msg(target),
        &hp_sender(1, test_peer(14_004), &cmd),
        &mut budget,
    );

    assert_eq!(fx.queues.priority, VecDeque::from([target]));
    assert!(fx.holepunch.is_target(&target, fx.now));
}

#[test]
fn holepunch_connect_flood_from_one_peer_is_rate_limited() {
    let mut fx = HolepunchFixture::new();
    fx.queues.backlog = (0..MAX_PEER_BACKLOG)
        .map(|i| SocketAddr::from(([203, 0, 113, 2], 10_000 + i as u16)))
        .collect();
    let preloaded = fx.queues.backlog.iter().copied().collect::<HashSet<_>>();
    fx.queues.known = preloaded.clone();
    let (cmd, _rx) = mpsc::channel(1);
    let sender = hp_sender(1, test_peer(14_200), &cmd);
    let mut budget = holepunch_budget(fx.now);

    for n in 0..1100u32 {
        let target = SocketAddr::from(([198, 51, 100, (n % 200) as u8 + 1], 20_000 + n as u16));
        fx.handle(connect_msg(target), &sender, &mut budget);
    }

    let accepted = fx.queues.priority.len();
    assert_eq!(accepted, HOLEPUNCH_CONNECT_BURST as usize);
    assert_eq!(fx.holepunch.targets.len(), accepted);
    assert!(fx.queued() <= MAX_PEER_BACKLOG);
    let survivors = fx
        .queues
        .backlog
        .iter()
        .filter(|addr| preloaded.contains(addr))
        .count();
    assert_eq!(survivors, MAX_PEER_BACKLOG - accepted);
}

#[test]
fn holepunch_connect_budget_refills_over_time() {
    let mut fx = HolepunchFixture::new();
    let (cmd, _rx) = mpsc::channel(1);
    let sender = hp_sender(1, test_peer(14_210), &cmd);
    let mut budget = holepunch_budget(fx.now);
    let target = |n: u16| SocketAddr::from(([198, 51, 100, 9], 30_000 + n));

    for n in 0..HOLEPUNCH_CONNECT_BURST as u16 + 2 {
        fx.handle(connect_msg(target(n)), &sender, &mut budget);
    }
    assert_eq!(fx.queues.priority.len(), HOLEPUNCH_CONNECT_BURST as usize);

    fx.now += HOLEPUNCH_CONNECT_REFILL;
    fx.handle(connect_msg(target(500)), &sender, &mut budget);
    fx.handle(connect_msg(target(501)), &sender, &mut budget);
    assert_eq!(
        fx.queues.priority.len(),
        HOLEPUNCH_CONNECT_BURST as usize + 1
    );
    assert_eq!(fx.queues.priority.front(), Some(&target(500)));
}

#[test]
fn reconnecting_does_not_refill_the_holepunch_connect_budget() {
    let mut fx = HolepunchFixture::new();
    let mut budgets = IpBudgets::default();
    let source = test_peer(14_260);
    let (cmd, _rx) = mpsc::channel(1);
    let target =
        |pid: u32, n: u16| SocketAddr::from(([198, 51, 100, 9], 20_000 + pid as u16 * 100 + n));
    let connect_all =
        |fx: &mut HolepunchFixture, budgets: &mut IpBudgets, pid: u32, ip: IpAddr, count: u16| {
            let sender = hp_sender(pid, source, &cmd);
            for n in 0..count {
                let budget = &mut budgets.entry(ip, fx.now).connect;
                fx.handle(connect_msg(target(pid, n)), &sender, budget);
            }
        };

    let (tx, _peer_rx) = mpsc::channel(1);
    fx.peers.insert(
        1,
        Peer::connected(source, tx, test_piece_lane(), 1, 1, 1, false, false, None),
    );
    connect_all(&mut fx, &mut budgets, 1, source.ip(), 20);
    assert_eq!(fx.queues.priority.len(), HOLEPUNCH_CONNECT_BURST as usize);

    fx.peers.remove(&1);
    let mapped = match source.ip() {
        IpAddr::V4(v4) => IpAddr::V6(v4.to_ipv6_mapped()),
        IpAddr::V6(_) => unreachable!(),
    };
    for pid in 2..30u32 {
        let (tx, _peer_rx) = mpsc::channel(1);
        fx.peers.insert(
            pid,
            Peer::connected(source, tx, test_piece_lane(), 1, 1, 1, false, false, None),
        );
        let ip = if pid % 2 == 0 { source.ip() } else { mapped };
        connect_all(&mut fx, &mut budgets, pid, ip, 20);
        fx.peers.remove(&pid);
    }

    assert_eq!(fx.queues.priority.len(), HOLEPUNCH_CONNECT_BURST as usize);
    assert_eq!(budgets.entries.len(), 1);

    fx.now += HOLEPUNCH_CONNECT_REFILL;
    connect_all(&mut fx, &mut budgets, 40, source.ip(), 5);
    assert_eq!(
        fx.queues.priority.len(),
        HOLEPUNCH_CONNECT_BURST as usize + 1
    );
}

#[test]
fn unsolicited_holepunch_connects_share_one_torrent_wide_budget() {
    let mut fx = HolepunchFixture::new();
    let mut budgets = IpBudgets::default();
    let (cmd, _rx) = mpsc::channel(1);
    let target = |n: u16| SocketAddr::from(([198, 51, 100, 9], 34_000 + n));
    let mut send = |fx: &mut HolepunchFixture, n: u16| {
        let source = SocketAddr::from(([203, 0, 113, (n % 200) as u8 + 1], 40_000 + n));
        let sender = hp_sender(u32::from(n) + 1, source, &cmd);
        let budget = &mut budgets.entry(source.ip(), fx.now).connect;
        fx.handle(connect_msg(target(n)), &sender, budget);
    };

    for n in 0..64 {
        send(&mut fx, n);
    }
    assert_eq!(
        fx.queues.priority.len(),
        HOLEPUNCH_UNSOLICITED_BURST as usize
    );
    assert_eq!(
        fx.holepunch.targets.len(),
        HOLEPUNCH_UNSOLICITED_BURST as usize
    );

    fx.now += HOLEPUNCH_UNSOLICITED_REFILL;
    send(&mut fx, 100);
    send(&mut fx, 101);
    assert_eq!(
        fx.queues.priority.len(),
        HOLEPUNCH_UNSOLICITED_BURST as usize + 1
    );
    assert_eq!(fx.queues.priority.front(), Some(&target(100)));
}

#[test]
fn solicited_and_invalid_connects_leave_the_torrent_wide_budget_alone() {
    let mut fx = HolepunchFixture::new();
    let (cmd, _rx) = mpsc::channel(1);
    let relay = hp_sender(5, test_peer(14_270), &cmd);
    let public = hp_sender(6, test_peer(14_271), &cmd);
    let target = |n: u16| SocketAddr::from(([198, 51, 100, 11], 35_000 + n));

    for n in 0..HOLEPUNCH_UNSOLICITED_BURST as u16 * 2 {
        let mut budget = holepunch_budget(fx.now);
        fx.handle(
            connect_msg(SocketAddr::from(([10, 0, 0, 1], 6881 + n))),
            &public,
            &mut budget,
        );
    }
    assert_eq!(fx.queued(), 0);

    for n in 0..HOLEPUNCH_UNSOLICITED_BURST as u16 * 2 {
        fx.holepunch.note_initiated(target(n), 5, fx.now);
        let mut budget = holepunch_budget(fx.now);
        fx.handle(connect_msg(target(n)), &relay, &mut budget);
    }
    assert_eq!(
        fx.queues.priority.len(),
        HOLEPUNCH_UNSOLICITED_BURST as usize * 2
    );

    let mut budget = holepunch_budget(fx.now);
    for n in 0..HOLEPUNCH_UNSOLICITED_BURST as u16 + 2 {
        fx.handle(connect_msg(target(1000 + n)), &public, &mut budget);
    }
    assert_eq!(
        fx.queues.priority.len(),
        HOLEPUNCH_UNSOLICITED_BURST as usize * 2 + HOLEPUNCH_CONNECT_BURST as usize
    );
}

#[test]
fn reconnecting_does_not_reopen_the_pex_gap_or_refill_the_pex_budget() {
    let t0 = Instant::now();
    let ip = IpAddr::from([198, 51, 100, 30]);
    let mut budgets = IpBudgets::default();

    let first = budgets.entry(ip, t0);
    assert!(first.open_pex_gap(t0));
    assert_eq!(first.pex.take(PEX_ACCEPT_BURST, t0), PEX_ACCEPT_BURST);

    let reconnected = t0 + Duration::from_secs(1);
    let again = budgets.entry(ip, reconnected);
    assert!(!again.open_pex_gap(reconnected));
    assert_eq!(again.pex.take(1, reconnected), 0);

    let after_gap = t0 + PEX_MIN_INBOUND_GAP;
    let again = budgets.entry(ip, after_gap);
    assert!(again.open_pex_gap(after_gap));
    assert_eq!(again.pex.take(PEX_ACCEPT_BURST, after_gap), 3);
    assert_eq!(budgets.entries.len(), 1);
}

#[test]
fn answered_rendezvous_connect_skips_the_budget_exactly_once() {
    let mut fx = HolepunchFixture::new();
    let (cmd, _rx) = mpsc::channel(1);
    let relay = hp_sender(5, test_peer(14_230), &cmd);
    let other = hp_sender(6, test_peer(14_231), &cmd);
    let mut exhausted = holepunch_budget(fx.now);
    assert_eq!(
        exhausted.take(HOLEPUNCH_CONNECT_BURST, fx.now),
        HOLEPUNCH_CONNECT_BURST
    );
    let target = SocketAddr::from(([198, 51, 100, 20], 31_000));
    fx.holepunch.note_initiated(target, 5, fx.now);

    fx.handle(connect_msg(target), &other, &mut exhausted);
    assert_eq!(fx.queued(), 0);

    fx.handle(connect_msg(target), &relay, &mut exhausted);
    assert_eq!(fx.queues.priority, VecDeque::from([target]));

    fx.queues.priority.clear();
    fx.queues.known.clear();
    fx.handle(connect_msg(target), &relay, &mut exhausted);
    assert_eq!(fx.queued(), 0);
}

#[test]
fn holepunch_connect_ignores_local_targets_from_public_relays() {
    let (cmd, _rx) = mpsc::channel(1);
    let local_targets = [
        SocketAddr::from(([127, 0, 0, 1], 6881)),
        SocketAddr::from(([192, 168, 0, 5], 6881)),
        SocketAddr::from(([10, 1, 2, 3], 6881)),
        SocketAddr::from(([172, 16, 0, 9], 6881)),
        SocketAddr::from(([100, 64, 0, 1], 6881)),
        "[::1]:6881".parse().unwrap(),
        "[fc00::7]:6881".parse().unwrap(),
        "[::ffff:127.0.0.1]:6881".parse().unwrap(),
        "[::ffff:192.168.9.9]:6881".parse().unwrap(),
    ];
    let mut fx = HolepunchFixture::new();
    let public = hp_sender(1, test_peer(14_240), &cmd);
    for target in local_targets {
        let mut budget = holepunch_budget(fx.now);
        fx.handle(connect_msg(target), &public, &mut budget);
    }
    assert_eq!(fx.queued(), 0);
    assert!(fx.holepunch.targets.is_empty());

    let lan = hp_sender(2, SocketAddr::from(([192, 168, 0, 9], 6881)), &cmd);
    let mut budget = holepunch_budget(fx.now);
    fx.handle(connect_msg(local_targets[1]), &lan, &mut budget);
    fx.handle(connect_msg(local_targets[0]), &lan, &mut budget);
    assert_eq!(fx.queues.priority, VecDeque::from([local_targets[1]]));

    let loopback = hp_sender(3, SocketAddr::from(([127, 0, 0, 1], 6882)), &cmd);
    fx.handle(connect_msg(local_targets[0]), &loopback, &mut budget);
    assert_eq!(fx.queues.priority.front(), Some(&local_targets[0]));
}

#[test]
fn holepunch_connect_canonicalizes_mapped_targets() {
    let mut fx = HolepunchFixture::new();
    let (cmd, _rx) = mpsc::channel(1);
    let mut budget = holepunch_budget(fx.now);

    fx.handle(
        connect_msg("[::ffff:198.51.100.80]:6881".parse().unwrap()),
        &hp_sender(1, test_peer(14_250), &cmd),
        &mut budget,
    );

    let canonical = SocketAddr::from(([198, 51, 100, 80], 6881));
    assert_eq!(fx.queues.priority, VecDeque::from([canonical]));
    assert!(fx.holepunch.is_target(&canonical, fx.now));
}

#[test]
fn peer_supplied_addresses_follow_the_locality_of_their_source() {
    let public = IpAddr::from([203, 0, 113, 5]);
    let lan = IpAddr::from([192, 168, 1, 2]);
    let loopback = IpAddr::from([127, 0, 0, 1]);
    let addr = |s: &str| s.parse::<SocketAddr>().unwrap();

    assert!(peer_supplied_dialable(public, addr("198.51.100.4:6881")));
    assert!(peer_supplied_dialable(public, addr("[2001:db8::4]:6881")));
    for local in [
        "127.0.0.1:6881",
        "10.0.0.5:6881",
        "172.31.255.1:6881",
        "192.168.0.9:6881",
        "100.127.1.1:6881",
        "0.1.2.3:6881",
        "[::1]:6881",
        "[fd12::1]:6881",
        "[::ffff:10.0.0.1]:6881",
    ] {
        assert!(!peer_supplied_dialable(public, addr(local)), "{local}");
    }
    assert!(peer_supplied_dialable(
        public,
        addr("[::ffff:198.51.100.4]:6881")
    ));
    assert!(peer_supplied_dialable(lan, addr("192.168.0.9:6881")));
    assert!(peer_supplied_dialable(lan, addr("[fd12::1]:6881")));
    assert!(peer_supplied_dialable(lan, addr("198.51.100.4:6881")));
    assert!(!peer_supplied_dialable(lan, addr("127.0.0.1:6881")));
    assert!(!peer_supplied_dialable(lan, addr("[::1]:6881")));
    assert!(peer_supplied_dialable(loopback, addr("127.0.0.1:6882")));
    assert!(peer_supplied_dialable(
        loopback,
        addr("[::ffff:127.0.0.1]:6882")
    ));
    assert!(!peer_supplied_dialable(
        public,
        addr("[::ffff:127.0.0.1]:6882")
    ));
    assert!(peer_supplied_dialable(
        IpAddr::from([100, 64, 3, 3]),
        addr("10.0.0.5:6881")
    ));
    assert!(!peer_supplied_dialable(public, addr("198.51.100.4:0")));
    assert!(!peer_supplied_dialable(public, addr("169.254.1.1:6881")));
    assert!(!peer_supplied_dialable(lan, addr("162.158.0.1:6881")));
}

#[test]
fn holepunch_rendezvous_naming_our_elected_external_endpoint_returns_no_self() {
    let mut fx = HolepunchFixture::new();
    let initiator = SocketAddr::from(([198, 51, 100, 7], 14_252));
    let (cmd, mut rx) = mpsc::channel(4);
    let mut budget = holepunch_budget(fx.now);
    let external = ExternalIp::new();
    for octet in 1..=3u8 {
        external.vote(
            IpAddr::from([93, 184, 216, 34]),
            Source::Peer,
            IpAddr::from([23, octet, 0, 1]),
            Route::Direct,
        );
    }
    let mut sender = hp_sender(2, initiator, &cmd);
    sender.elected = external.addresses();
    assert_eq!(sender.their_view_of_us, None);

    let own = SocketAddr::from(([93, 184, 216, 34], 6881));
    fx.handle(rendezvous_msg(own), &sender, &mut budget);
    let (ext, msg) = sent_holepunch(rx.try_recv().unwrap());
    assert_eq!(
        (ext, msg.msg_type, msg.err_code),
        (7, holepunch_type::ERROR, holepunch_err::NO_SELF)
    );

    fx.handle(
        rendezvous_msg(SocketAddr::from(([93, 184, 216, 34], 7777))),
        &sender,
        &mut budget,
    );
    assert_eq!(
        sent_holepunch(rx.try_recv().unwrap()).1.err_code,
        holepunch_err::NOT_CONNECTED
    );
    fx.handle(
        rendezvous_msg(SocketAddr::from(([93, 184, 216, 35], 6881))),
        &sender,
        &mut budget,
    );
    assert_eq!(
        sent_holepunch(rx.try_recv().unwrap()).1.err_code,
        holepunch_err::NOT_CONNECTED
    );

    sender.elected = ExternalAddresses::default();
    fx.handle(rendezvous_msg(own), &sender, &mut budget);
    assert_eq!(
        sent_holepunch(rx.try_recv().unwrap()).1.err_code,
        holepunch_err::NOT_CONNECTED
    );
}

#[test]
fn holepunch_rendezvous_naming_the_initiator_returns_no_self() {
    let mut fx = HolepunchFixture::new();
    let initiator = SocketAddr::from(([198, 51, 100, 7], 14_261));
    let (cmd, mut rx) = mpsc::channel(4);
    let mut budget = holepunch_budget(fx.now);

    fx.handle(
        rendezvous_msg(initiator),
        &hp_sender(2, initiator, &cmd),
        &mut budget,
    );

    let (ext, msg) = sent_holepunch(rx.try_recv().unwrap());
    assert_eq!(
        (ext, msg.msg_type, msg.err_code),
        (7, holepunch_type::ERROR, holepunch_err::NO_SELF)
    );
}

#[test]
fn holepunch_rendezvous_does_not_relay_a_peer_to_itself_by_listen_addr() {
    let mut fx = HolepunchFixture::new();
    let observed = SocketAddr::from(([198, 51, 100, 7], 50_000));
    let listen = SocketAddr::from(([198, 51, 100, 7], 6881));
    let (cmd, mut rx) = mpsc::channel(4);
    let mut initiator = Peer::connected(
        observed,
        cmd.clone(),
        test_piece_lane(),
        1,
        1,
        1,
        false,
        false,
        None,
    );
    initiator.listen_addr = Some(listen);
    initiator.their_ut_holepunch_id = Some(7);
    fx.peers.insert(2, initiator);
    let mut budget = holepunch_budget(fx.now);

    fx.handle(
        rendezvous_msg(listen),
        &hp_sender(2, observed, &cmd),
        &mut budget,
    );

    let (_, msg) = sent_holepunch(rx.try_recv().unwrap());
    assert_eq!(
        (msg.msg_type, msg.err_code),
        (holepunch_type::ERROR, holepunch_err::NO_SELF)
    );
    assert!(rx.try_recv().is_err());
}

#[test]
fn holepunch_introduces_utp_initiators_by_their_observed_endpoint() {
    let mut fx = HolepunchFixture::new();
    let observed = SocketAddr::from(([198, 51, 100, 7], 50_000));
    let listen = SocketAddr::from(([198, 51, 100, 7], 6881));
    let target_addr = SocketAddr::from(([198, 51, 100, 8], 6881));
    let (cmd, _rx) = mpsc::channel(4);
    let mut initiator = Peer::connected(
        observed,
        cmd.clone(),
        test_piece_lane(),
        1,
        1,
        1,
        false,
        false,
        None,
    );
    initiator.listen_addr = Some(listen);
    initiator.their_ut_holepunch_id = Some(7);
    assert_eq!(holepunch_endpoint(&initiator), listen);
    initiator.link.utp = true;
    assert_eq!(holepunch_endpoint(&initiator), observed);

    let (target_tx, mut target_rx) = mpsc::channel(4);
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
    let mut budget = holepunch_budget(fx.now);

    fx.handle(
        rendezvous_msg(target_addr),
        &hp_sender(2, holepunch_endpoint(&initiator), &cmd),
        &mut budget,
    );

    let (ext, msg) = sent_holepunch(target_rx.try_recv().unwrap());
    assert_eq!(
        (ext, msg.msg_type, msg.addr),
        (9, holepunch_type::CONNECT, observed)
    );
}

fn relayed_target(
    fx: &mut HolepunchFixture,
    utp: bool,
) -> (SocketAddr, SocketAddr, mpsc::Receiver<PeerCommand>) {
    let observed = SocketAddr::from(([198, 51, 100, 8], 50_000));
    let listen = SocketAddr::from(([198, 51, 100, 8], 6881));
    let (target_tx, target_rx) = mpsc::channel(4);
    let mut target = Peer::connected(
        observed,
        target_tx,
        test_piece_lane(),
        1,
        1,
        1,
        false,
        false,
        None,
    );
    target.listen_addr = Some(listen);
    target.link.utp = utp;
    target.their_ut_holepunch_id = Some(9);
    fx.peers.insert(1, target);
    (observed, listen, target_rx)
}

#[test]
fn holepunch_hands_the_initiator_a_utp_targets_observed_endpoint() {
    let mut fx = HolepunchFixture::new();
    let (observed, listen, mut target_rx) = relayed_target(&mut fx, true);
    let initiator_addr = SocketAddr::from(([198, 51, 100, 7], 6881));
    let (cmd, mut initiator_rx) = mpsc::channel(4);
    let mut budget = holepunch_budget(fx.now);

    fx.handle(
        rendezvous_msg(listen),
        &hp_sender(2, initiator_addr, &cmd),
        &mut budget,
    );

    let (ext, msg) = sent_holepunch(initiator_rx.try_recv().unwrap());
    assert_eq!(
        (ext, msg.msg_type, msg.addr),
        (7, holepunch_type::CONNECT, observed)
    );
    let (ext, msg) = sent_holepunch(target_rx.try_recv().unwrap());
    assert_eq!(
        (ext, msg.msg_type, msg.addr),
        (9, holepunch_type::CONNECT, initiator_addr)
    );
}

#[test]
fn holepunch_hands_the_initiator_a_tcp_targets_listen_endpoint() {
    let mut fx = HolepunchFixture::new();
    let (observed, listen, _target_rx) = relayed_target(&mut fx, false);
    let (cmd, mut initiator_rx) = mpsc::channel(4);
    let mut budget = holepunch_budget(fx.now);

    for requested in [listen, observed] {
        fx.handle(
            rendezvous_msg(requested),
            &hp_sender(2, SocketAddr::from(([198, 51, 100, 7], 6881)), &cmd),
            &mut budget,
        );
        let (_, msg) = sent_holepunch(initiator_rx.try_recv().unwrap());
        assert_eq!((msg.msg_type, msg.addr), (holepunch_type::CONNECT, listen));
    }
}

#[test]
fn a_relayed_connect_answers_the_rendezvous_even_with_the_observed_port() {
    let t0 = Instant::now();
    let requested = SocketAddr::from(([198, 51, 100, 8], 6881));
    let observed = SocketAddr::from(([198, 51, 100, 8], 50_000));
    let elsewhere = SocketAddr::from(([198, 51, 100, 9], 50_000));
    let mut state = HolepunchState::new(true, 6881, None);
    state.note_initiated(requested, 1, t0);

    assert!(!state.take_answer(&observed, 2, t0), "another relay");
    assert!(!state.take_answer(&elsewhere, 1, t0), "another host");
    assert!(state.take_answer(&observed, 1, t0));
    assert!(!state.take_answer(&observed, 1, t0), "one-shot");
    assert!(!state.take_answer(&requested, 1, t0), "one-shot");
    assert!(!state.can_initiate(&requested, t0 + HOLEPUNCH_UNANSWERED_TTL));

    let mut stale = HolepunchState::new(true, 6881, None);
    stale.note_initiated(requested, 1, t0);
    assert!(!stale.take_answer(&observed, 1, t0 + HOLEPUNCH_TTL));
}

#[test]
fn an_inbound_peer_adopted_from_a_queued_punch_target_leaves_every_queue() {
    let mut fx = HolepunchFixture::new();
    let target = SocketAddr::from(([198, 51, 100, 8], 50_000));
    let (cmd, _rx) = mpsc::channel(4);
    let mut budget = holepunch_budget(fx.now);
    fx.handle(
        connect_msg(target),
        &hp_sender(1, SocketAddr::from(([198, 51, 100, 7], 6881)), &cmd),
        &mut budget,
    );
    assert_eq!(fx.queues.priority, VecDeque::from([target]));
    assert!(fx.holepunch.is_target(&target, fx.now));
    assert!(!inbound_addr_taken(target, &fx.peers));

    let (peer_tx, _peer_rx) = mpsc::channel(4);
    fx.peers.insert(
        5,
        Peer::connected(
            target,
            peer_tx,
            test_piece_lane(),
            1,
            1,
            1,
            false,
            false,
            None,
        ),
    );
    fx.queues.dial_retries.push_back((target, fx.now));
    fx.queues.useful_redials.push_back((target, fx.now));
    fx.queues.backlog.push_back(target);
    fx.queues.known.insert(target);
    fx.queues.remove(target);

    assert_eq!(fx.queued(), 0);
    assert!(fx.queues.known.contains(&target));
    assert!(inbound_addr_taken(target, &fx.peers));
}

#[test]
fn extended_handshake_omits_ut_holepunch_without_holepunch_support() {
    let build = |holepunch| {
        let ext = OurExtHandshake {
            holepunch,
            listen_port: 6881,
            metadata_size: 100,
            private: false,
            prefers_encryption: true,
        };
        ExtHandshake::decode(&ext.build(IpAddr::from([192, 0, 2, 1]), None).encode()).unwrap()
    };
    assert_eq!(
        build(true).advertised_id(EXT_NAME_UT_HOLEPUNCH),
        Some(OUR_UT_HOLEPUNCH_ID)
    );
    assert_eq!(build(false).advertised_id(EXT_NAME_UT_HOLEPUNCH), None);
    assert!(build(false)
        .advertised_id(EXT_NAME_UT_PEX)
        .is_some_and(|id| id != 0));
}

#[tokio::test]
async fn holepunch_needs_a_utp_socket_on_the_listen_port() {
    tokio::time::timeout(Duration::from_secs(10), async {
        let socket = UtpSocket::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let port = socket.local_addr().port();
        assert!(holepunch_supported(false, Some(&socket), port));
        assert!(!holepunch_supported(
            false,
            Some(&socket),
            port.wrapping_add(1)
        ));
        assert!(!holepunch_supported(false, None, port));
        assert!(!holepunch_supported(true, Some(&socket), port));
    })
    .await
    .expect("uTP bind timed out");
}

#[tokio::test]
async fn holepunch_for_v4_peers_does_not_depend_on_the_v6_socket_port() {
    if !crate::test_util::ipv6_loopback_available() {
        eprintln!("skipping: no IPv6 loopback on this host");
        return;
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        let v4 = UtpSocket::bind(SocketAddr::from(([127, 0, 0, 1], 0)))
            .await
            .unwrap();
        let v6 = UtpSocket::bind_v6_only_with_proxy(0, None).await.unwrap();
        let v6_port = v6.local_addr().port();
        v4.attach_v6(v6);
        let v4_port = v4.local_addr().port();
        assert_eq!(v4.v6_local_addr().map(|addr| addr.port()), Some(v6_port));
        assert!(holepunch_supported(false, Some(&v4), v4_port));
        if v6_port != v4_port {
            assert!(
                !holepunch_supported(false, Some(&v4), v6_port),
                "the v4 socket must sit on the advertised port"
            );
        }
    })
    .await
    .expect("uTP bind timed out");
}

#[test]
fn holepunch_only_targets_v6_peers_when_a_v6_utp_socket_exists() {
    let v6_target = SocketAddr::from((
        std::net::Ipv6Addr::from([0x2001, 0xdb8, 0, 0, 0, 0, 0, 5]),
        6881,
    ));
    let v4_target = SocketAddr::from(([198, 51, 100, 50], 6881));
    let mapped_target = SocketAddr::from((
        std::net::Ipv6Addr::from([0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xff, 0xff, 198, 51, 100, 51]),
        6881,
    ));
    let now = Instant::now();
    let without = HolepunchState::new(true, 6881, Some(6881));
    assert!(without.can_initiate(&v4_target, now));
    assert!(without.can_initiate(&mapped_target, now));
    assert!(!without.can_initiate(&v6_target, now));

    let with = HolepunchState::new(true, 6881, Some(6881)).with_v6_port(Some(6881));
    assert!(with.can_initiate(&v6_target, now));
    assert!(with.can_initiate(&v4_target, now));
}

#[test]
fn a_v6_socket_off_the_listen_port_keeps_v4_holepunch_but_skips_v6_targets() {
    let v6_target = SocketAddr::from((
        std::net::Ipv6Addr::from([0x2001, 0xdb8, 0, 0, 0, 0, 0, 5]),
        6881,
    ));
    let v4_target = SocketAddr::from(([198, 51, 100, 50], 6881));
    let now = Instant::now();
    let off_port = HolepunchState::new(true, 6881, Some(6881)).with_v6_port(Some(51_413));
    assert!(off_port.enabled);
    assert!(off_port.can_initiate(&v4_target, now));
    assert!(!off_port.can_initiate(&v6_target, now));
}

#[test]
fn holepunch_recognises_our_own_v6_utp_port_as_ours() {
    let ours = IpAddr::from([0x2001, 0xdb8, 0, 0, 0, 0, 0, 9]);
    let elected = ExternalAddresses::default();
    let on = |state: &HolepunchState, port: u16| {
        state.is_own_endpoint(SocketAddr::new(ours, port), Some(ours), &elected)
    };
    let plain = HolepunchState::new(true, 6881, Some(6881));
    assert!(on(&plain, 6881));
    assert!(!on(&plain, 51_413));
    let with_v6 = HolepunchState::new(true, 6881, Some(6881)).with_v6_port(Some(51_413));
    assert!(on(&with_v6, 51_413));
    assert!(!on(&with_v6, 40_000));
}

#[test]
fn disabled_holepunch_never_initiates() {
    let target = SocketAddr::from(([198, 51, 100, 50], 6881));
    let (relay_tx, mut relay_rx) = mpsc::channel(4);
    let mut relay = Peer::connected(
        test_peer(14_320),
        relay_tx,
        test_piece_lane(),
        1,
        1,
        1,
        true,
        false,
        None,
    );
    relay.their_ut_holepunch_id = Some(9);
    let peers = HashMap::from([(1u32, relay)]);
    let pex_source = HashMap::from([(target, 1u32)]);
    let mut holepunch = HolepunchState::new(false, 6881, None);

    try_initiate_holepunch(target, &pex_source, &mut holepunch, &peers, Instant::now());

    assert!(relay_rx.try_recv().is_err());
    assert!(holepunch.initiated.is_empty());
}

#[test]
fn an_unanswered_rendezvous_is_retried_after_the_short_expiry() {
    let target = SocketAddr::from(([198, 51, 100, 51], 6881));
    let (relay_tx, mut relay_rx) = mpsc::channel(8);
    let mut relay = Peer::connected(
        test_peer(14_330),
        relay_tx,
        test_piece_lane(),
        1,
        1,
        1,
        true,
        false,
        None,
    );
    relay.their_ut_holepunch_id = Some(9);
    let peers = HashMap::from([(1u32, relay)]);
    let pex_source = HashMap::from([(target, 1u32)]);
    let mut holepunch = HolepunchState::new(true, 6881, None);
    let t0 = Instant::now();

    try_initiate_holepunch(target, &pex_source, &mut holepunch, &peers, t0);
    let (ext, msg) = sent_holepunch(relay_rx.try_recv().unwrap());
    assert_eq!(
        (ext, msg.msg_type, msg.addr),
        (9, holepunch_type::RENDEZVOUS, target)
    );

    try_initiate_holepunch(
        target,
        &pex_source,
        &mut holepunch,
        &peers,
        t0 + Duration::from_secs(1),
    );
    assert!(relay_rx.try_recv().is_err());

    try_initiate_holepunch(
        target,
        &pex_source,
        &mut holepunch,
        &peers,
        t0 + HOLEPUNCH_UNANSWERED_TTL,
    );
    assert!(relay_rx.try_recv().is_ok());

    holepunch.forget(&target);
    try_initiate_holepunch(
        target,
        &pex_source,
        &mut holepunch,
        &peers,
        t0 + HOLEPUNCH_UNANSWERED_TTL,
    );
    assert!(relay_rx.try_recv().is_ok());
}

#[test]
fn a_failed_rendezvous_is_retried_at_every_scheduled_dial_retry() {
    let target = SocketAddr::from(([198, 51, 100, 52], 6881));
    let (relay_tx, mut relay_rx) = mpsc::channel(8);
    let mut relay = Peer::connected(
        test_peer(14_340),
        relay_tx,
        test_piece_lane(),
        1,
        1,
        1,
        true,
        false,
        None,
    );
    relay.their_ut_holepunch_id = Some(9);
    let peers = HashMap::from([(1u32, relay)]);
    let pex_source = HashMap::from([(target, 1u32)]);
    let mut holepunch = HolepunchState::new(true, 6881, None);
    let mut now = Instant::now();

    try_initiate_holepunch(target, &pex_source, &mut holepunch, &peers, now);
    assert!(relay_rx.try_recv().is_ok());

    for failures in 1..MAX_DIAL_FAILURES {
        let mut queues = PeerQueues::default();
        let before = Instant::now();
        schedule_peer_retry(target, false, failures, &mut queues);
        let (_, due) = queues.dial_retries.pop_front().expect("retry is scheduled");
        now += due.saturating_duration_since(before);

        try_initiate_holepunch(target, &pex_source, &mut holepunch, &peers, now);
        let (_, msg) = sent_holepunch(
            relay_rx
                .try_recv()
                .unwrap_or_else(|_| panic!("no RENDEZVOUS after failure {failures}")),
        );
        assert_eq!(msg.msg_type, holepunch_type::RENDEZVOUS);
    }
}

#[test]
fn an_answered_rendezvous_is_not_retried_within_the_full_ttl() {
    let t0 = Instant::now();
    let target = SocketAddr::from(([198, 51, 100, 53], 6881));
    let mut state = HolepunchState::new(true, 6881, None);
    state.note_initiated(target, 1, t0);
    assert!(state.take_answer(&target, 1, t0));

    assert!(!state.can_initiate(&target, t0 + HOLEPUNCH_UNANSWERED_TTL));
    assert!(!state.can_initiate(&target, t0 + DIAL_RETRY_DELAY * 9));
    assert!(state.can_initiate(&target, t0 + HOLEPUNCH_TTL));
}

#[test]
fn holepunch_tables_expire_and_never_exceed_their_cap() {
    let t0 = Instant::now();
    let mut state = HolepunchState::new(true, 6881, None);
    let addr = |n: usize| {
        SocketAddr::from((
            [198, 51, 100, (n / 60_000) as u8 + 1],
            (n % 60_000) as u16 + 1,
        ))
    };
    for n in 0..MAX_HOLEPUNCH_ENTRIES + 10 {
        let at = t0 + Duration::from_millis(n as u64);
        state.note_initiated(addr(n), 1, at);
        state.note_target(addr(n), at);
    }
    assert_eq!(state.initiated.len(), MAX_HOLEPUNCH_ENTRIES);
    assert_eq!(state.targets.len(), MAX_HOLEPUNCH_ENTRIES);
    assert!(!state.initiated.contains_key(&addr(0)));
    assert!(!state.targets.contains_key(&addr(9)));
    assert!(state.targets.contains_key(&addr(10)));

    let last = addr(MAX_HOLEPUNCH_ENTRIES + 9);
    assert!(state.is_target(&last, t0 + HOLEPUNCH_TTL));
    assert!(!state.is_target(&last, t0 + HOLEPUNCH_TTL + Duration::from_secs(10)));
    assert!(state.can_initiate(&last, t0 + HOLEPUNCH_TTL + Duration::from_secs(10)));

    state.prune(t0 + HOLEPUNCH_TTL + Duration::from_secs(10));
    assert!(state.initiated.is_empty() && state.targets.is_empty());
}

fn holepunch_relay(fx: &mut HolepunchFixture, addr: SocketAddr) {
    let (cmd, rx) = mpsc::channel(4);
    std::mem::forget(rx);
    let mut relay = Peer::connected(addr, cmd, test_piece_lane(), 1, 1, 1, false, false, None);
    relay.their_ut_holepunch_id = Some(7);
    fx.peers.insert(2, relay);
}

fn dispatch_connect(fx: &mut HolepunchFixture, budgets: &mut IpBudgets, target: SocketAddr) {
    let payload = build_holepunch(holepunch_type::CONNECT, target, 0);
    let mut swarm = Swarm::new(std::mem::take(&mut fx.holepunch));
    swarm.peers = std::mem::take(&mut fx.peers);
    swarm.ip_budgets = std::mem::take(budgets);
    dispatch_holepunch(
        2,
        &payload,
        &mut swarm,
        &fx.pending_dials,
        &mut fx.queues,
        &fx.blocklist,
    );
    fx.peers = std::mem::take(&mut swarm.peers);
    fx.holepunch = swarm.holepunch;
    *budgets = swarm.ip_budgets;
}

#[test]
fn the_holepunch_dispatcher_spends_the_relay_addresses_connect_budget() {
    let mut fx = HolepunchFixture::new();
    holepunch_relay(&mut fx, SocketAddr::from(([198, 51, 100, 7], 6881)));
    let mut budgets = IpBudgets::default();
    for n in 0..HOLEPUNCH_CONNECT_BURST as u8 + 2 {
        dispatch_connect(
            &mut fx,
            &mut budgets,
            SocketAddr::from(([198, 51, 100, 50 + n], 6881)),
        );
    }
    assert_eq!(fx.queues.priority.len(), HOLEPUNCH_CONNECT_BURST as usize);
    let relay_ip = IpAddr::from([198, 51, 100, 7]);
    assert!(!budgets.entry(relay_ip, fx.now).connect.is_full(fx.now));
    assert_eq!(budgets.entry(relay_ip, fx.now).connect.take(1, fx.now), 0);
}

#[test]
fn a_disabled_holepunch_dispatcher_ignores_connects() {
    let mut fx = HolepunchFixture::new();
    fx.holepunch = HolepunchState::new(false, 6881, Some(6881));
    holepunch_relay(&mut fx, SocketAddr::from(([198, 51, 100, 7], 6881)));
    let mut budgets = IpBudgets::default();
    dispatch_connect(
        &mut fx,
        &mut budgets,
        SocketAddr::from(([198, 51, 100, 50], 6881)),
    );
    assert_eq!(fx.queued(), 0);
    assert!(budgets.entries.is_empty());
}

#[test]
fn relay_departure_releases_unanswered_rendezvous_only() {
    let t0 = Instant::now();
    let mut state = HolepunchState::new(true, 6881, None);
    let waiting = SocketAddr::from(([198, 51, 100, 70], 6881));
    let answered = SocketAddr::from(([198, 51, 100, 71], 6881));
    let other = SocketAddr::from(([198, 51, 100, 72], 6881));
    state.note_initiated(waiting, 3, t0);
    state.note_initiated(answered, 3, t0);
    state.note_initiated(other, 4, t0);
    assert!(state.take_answer(&answered, 3, t0));

    state.drop_relay(3);

    assert!(state.can_initiate(&waiting, t0));
    assert!(!state.can_initiate(&answered, t0));
    assert!(!state.can_initiate(&other, t0));
}

#[test]
fn holepunch_promotion_preserves_cap_and_evicts_cold_tail() {
    let now = Instant::now();
    let existing_priority = test_peer(13_001);
    let useful = test_peer(13_002);
    let retry = test_peer(13_003);
    let mut queues = PeerQueues {
        priority: VecDeque::from([existing_priority]),
        useful_redials: VecDeque::from([(useful, now + Duration::from_secs(10))]),
        dial_retries: VecDeque::from([(retry, now + Duration::from_secs(30))]),
        backlog: (0..MAX_PEER_BACKLOG - 3)
            .map(|i| test_peer(20_000 + i as u16))
            .collect::<VecDeque<_>>(),
        ..Default::default()
    };
    let evicted = *queues.backlog.back().expect("full combined queue");
    let target = test_peer(45_001);
    let active = HashSet::from([test_peer(13_004)]);

    assert!(promote_holepunch_candidate(target, &active, &mut queues,));

    assert_eq!(queues.priority.front(), Some(&target));
    assert!(!queues.known.contains(&evicted));
    let queued = queues.len();
    assert_eq!(queued, MAX_PEER_BACKLOG);
    let expected = active
        .iter()
        .copied()
        .chain(queues.priority.iter().copied())
        .chain(queues.backlog.iter().copied())
        .chain(queues.dial_retries.iter().map(|(addr, _)| *addr))
        .chain(queues.useful_redials.iter().map(|(addr, _)| *addr))
        .collect::<HashSet<_>>();
    assert_eq!(queues.known, expected);
}
