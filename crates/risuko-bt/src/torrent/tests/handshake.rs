use super::*;

#[test]
fn the_extended_handshake_records_how_the_peer_sees_us() {
    let (tx, _rx) = mpsc::channel(1);
    let mut peer = Peer::connected(
        test_peer(52_401),
        tx,
        test_piece_lane(),
        1,
        1,
        1,
        true,
        true,
        None,
    );
    let seen = IpAddr::from([203, 0, 113, 9]);
    let with_ip = ExtHandshake::decode(
        &ExtHandshake::new_outgoing(2, 3, None)
            .with_yourip(seen)
            .encode(),
    )
    .unwrap();
    merge_ext_handshake(&mut peer, &with_ip);
    assert_eq!(peer.their_yourip, Some(seen));
    merge_ext_handshake(&mut peer, &ext_handshake_from(vec![], vec![]));
    assert_eq!(peer.their_yourip, Some(seen));
}

#[test]
fn a_peers_yourip_casts_one_peer_vote_from_its_network() {
    let external = ExternalIp::new();
    let seen = IpAddr::from([93, 184, 216, 34]);
    let handshake = |yourip: Option<IpAddr>| {
        let mut hs = ExtHandshake::new_outgoing(2, 3, None);
        if let Some(yourip) = yourip {
            hs = hs.with_yourip(yourip);
        }
        ExtHandshake::decode(&hs.encode()).unwrap()
    };
    let voters = [[23, 1, 0, 9], [23, 2, 0, 9], [23, 3, 0, 9]].map(IpAddr::from);

    vote_yourip(&external, voters[0], &handshake(Some(seen)), Route::Direct);
    vote_yourip(&external, voters[0], &handshake(Some(seen)), Route::Direct);
    vote_yourip(&external, voters[1], &handshake(None), Route::Direct);
    vote_yourip(
        &external,
        voters[1],
        &handshake(Some(IpAddr::from([192, 168, 1, 5]))),
        Route::Direct,
    );
    vote_yourip(&external, voters[1], &handshake(Some(seen)), Route::Direct);
    assert_eq!(external.external_v4(), None);

    vote_yourip(&external, voters[2], &handshake(Some(seen)), Route::Direct);
    assert_eq!(
        external.external_v4(),
        Some("93.184.216.34".parse().unwrap())
    );
}

#[test]
fn a_peers_yourip_over_a_proxied_route_never_elects() {
    use risuko_http::{Proxy, ProxyConnector};

    let external = ExternalIp::new();
    let exit = IpAddr::from([93, 184, 216, 34]);
    let hs = ExtHandshake::decode(
        &ExtHandshake::new_outgoing(2, 3, None)
            .with_yourip(exit)
            .encode(),
    )
    .unwrap();
    let proxy = ProxyConnector::from_proxy(Proxy::all("socks5://127.0.0.1:1080").unwrap());
    for octet in 1..=10u8 {
        vote_yourip(
            &external,
            IpAddr::from([23, octet, 0, 9]),
            &hs,
            Route::of(Some(&proxy)),
        );
    }
    assert_eq!(external.addresses(), Default::default());
    for octet in 1..=3u8 {
        vote_yourip(
            &external,
            IpAddr::from([23, octet, 0, 9]),
            &hs,
            Route::of(Some(&ProxyConnector::direct())),
        );
    }
    assert_eq!(
        external.external_v4(),
        Some("93.184.216.34".parse().unwrap())
    );
}

#[test]
fn initial_bitfield_is_suppressed_when_empty() {
    assert!(!should_send_initial_bitfield(&[]));
    assert!(!should_send_initial_bitfield(&[0]));
    assert!(!should_send_initial_bitfield(&[0, 0, 0]));
}

#[test]
fn initial_bitfield_is_sent_when_any_piece_is_local() {
    assert!(should_send_initial_bitfield(&[0x80]));
    assert!(should_send_initial_bitfield(&[0, 0x01]));
}

#[test]
fn fast_initial_availability_covers_empty_full_and_partial_swarms() {
    assert!(matches!(
        initial_availability_message(&[0], 4, true),
        Some(Message::HaveNone)
    ));
    assert!(matches!(
        initial_availability_message(&[0b1111_0000], 4, true),
        Some(Message::HaveAll)
    ));
    assert!(matches!(
        initial_availability_message(&[0b1010_0000], 4, true),
        Some(Message::Bitfield(_))
    ));
    assert!(initial_availability_message(&[0], 4, false).is_none());
}

#[test]
fn fast_peer_rejects_duplicate_initial_availability() {
    let (cmd_tx, _cmd_rx) = mpsc::channel(1);
    let mut peer = Peer::connected(
        test_peer(52_001),
        cmd_tx,
        test_piece_lane(),
        1,
        1,
        1,
        true,
        true,
        None,
    );
    assert!(accept_initial_availability(
        &mut peer,
        InitialAvailability::Bitfield
    ));
    assert!(!accept_initial_availability(
        &mut peer,
        InitialAvailability::HaveAll
    ));
}

#[test]
fn bitfield_of_the_wrong_size_is_rejected_without_using_up_a_slot() {
    for fast in [true, false] {
        let (cmd_tx, _cmd_rx) = mpsc::channel(1);
        let mut peer = Peer::connected(
            test_peer(52_002),
            cmd_tx,
            test_piece_lane(),
            2,
            1,
            1,
            true,
            fast,
            None,
        );
        assert!(!accept_bitfield(&mut peer, 1));
        assert!(!accept_bitfield(&mut peer, 3));
        assert!(!accept_bitfield(&mut peer, 0));
        assert_eq!(peer.bitfield_messages, 0);
        assert!(peer.initial_availability.is_none());
        assert!(accept_bitfield(&mut peer, 2));
        assert_eq!(peer.bitfield_messages, 1);
    }
}

#[test]
fn fast_peer_may_send_only_one_bitfield() {
    let (cmd_tx, _cmd_rx) = mpsc::channel(1);
    let mut peer = Peer::connected(
        test_peer(52_003),
        cmd_tx,
        test_piece_lane(),
        2,
        1,
        1,
        true,
        true,
        None,
    );
    assert!(accept_bitfield(&mut peer, 2));
    assert!(!accept_bitfield(&mut peer, 2));
}

#[test]
fn peer_without_fast_may_repeat_a_bitfield_only_a_few_times() {
    let (cmd_tx, _cmd_rx) = mpsc::channel(1);
    let mut peer = Peer::connected(
        test_peer(52_004),
        cmd_tx,
        test_piece_lane(),
        2,
        1,
        1,
        true,
        false,
        None,
    );
    for _ in 0..MAX_BITFIELD_MESSAGES {
        assert!(accept_bitfield(&mut peer, 2));
    }
    assert!(!accept_bitfield(&mut peer, 2));
    assert!(!accept_bitfield(&mut peer, 2));
}

#[test]
fn allowed_fast_set_is_stable_bounded_and_in_range() {
    let hash = Id20::new([7; 20]);
    let addr = "192.0.2.1:6881".parse().unwrap();
    let first = allowed_fast_set(&hash, addr, 17);
    assert_eq!(first, allowed_fast_set(&hash, addr, 17));
    assert!(first.len() <= MAX_FAST_PIECES);
    assert!(first.iter().all(|index| *index < 17));
    assert!(first.iter().collect::<HashSet<_>>().len() == first.len());
}

#[test]
fn allowed_fast_set_matches_the_bep_6_reference_vector() {
    let hash = Id20::new([0xaa; 20]);
    let set = allowed_fast_set(&hash, "80.4.4.200:6881".parse().unwrap(), 1313);
    assert_eq!(set[..7], [1059, 431, 808, 1217, 287, 376, 1188]);
}

#[test]
fn allowed_fast_set_ignores_the_host_part_of_the_address() {
    let hash = Id20::new([3; 20]);
    let set = |addr: &str| allowed_fast_set(&hash, addr.parse().unwrap(), 5000);
    assert_eq!(set("80.4.4.1:1"), set("80.4.4.200:9"));
    assert_ne!(set("80.4.4.1:1"), set("80.4.5.1:1"));
    assert_eq!(set("[2001:db8:1:2::1]:1"), set("[2001:db8:1:2:ffff::7]:2"));
    assert_ne!(set("[2001:db8:1:2::1]:1"), set("[2001:db8:1:3::1]:1"));
    assert_eq!(set("[::ffff:80.4.4.200]:1"), set("80.4.4.1:1"));
    assert_ne!(set("[::1]:1"), set("0.0.0.1:1"));
}

#[test]
fn extended_handshake_advertises_upload_only_once_complete() {
    let ext = OurExtHandshake {
        holepunch: true,
        listen_port: 6881,
        metadata_size: 100,
        private: false,
        prefers_encryption: true,
    };
    let ip = IpAddr::from([192, 0, 2, 1]);
    assert_eq!(
        ExtHandshake::decode(&ext.build(ip, None).encode())
            .unwrap()
            .upload_only,
        None
    );
    assert_eq!(
        ExtHandshake::decode(&ext.build(ip, Some(true)).encode())
            .unwrap()
            .upload_only,
        Some(true)
    );
}

fn ext_handshake_from(entries: Vec<(&str, i64)>, flags: Vec<(&str, i64)>) -> ExtHandshake {
    use crate::bencode::{encode_to_vec, Value};
    let m = entries
        .into_iter()
        .map(|(name, id)| (name.as_bytes().to_vec(), Value::Int(id)))
        .collect();
    let mut dict = vec![(b"m".to_vec(), Value::Dict(m))];
    dict.extend(
        flags
            .into_iter()
            .map(|(key, value)| (key.as_bytes().to_vec(), Value::Int(value))),
    );
    ExtHandshake::decode(&encode_to_vec(&Value::Dict(dict))).unwrap()
}

#[test]
fn follow_up_extended_handshake_only_changes_what_it_mentions() {
    let (tx, _rx) = mpsc::channel(1);
    let mut peer = Peer::connected(
        test_peer(52_400),
        tx,
        test_piece_lane(),
        1,
        1,
        1,
        true,
        true,
        None,
    );
    let full = ext_handshake_from(
        vec![("ut_pex", 4), ("ut_metadata", 2), ("ut_holepunch", 7)],
        vec![("e", 1)],
    );
    merge_ext_handshake(&mut peer, &full);
    assert_eq!(
        (
            peer.their_ut_pex_id,
            peer.their_ut_metadata_id,
            peer.their_ut_holepunch_id
        ),
        (Some(4), Some(2), Some(7))
    );
    assert!(peer.prefers_encryption && !peer.upload_only);

    merge_ext_handshake(
        &mut peer,
        &ext_handshake_from(vec![], vec![("upload_only", 1)]),
    );
    assert_eq!(
        (
            peer.their_ut_pex_id,
            peer.their_ut_metadata_id,
            peer.their_ut_holepunch_id
        ),
        (Some(4), Some(2), Some(7))
    );
    assert!(peer.prefers_encryption && peer.upload_only);

    merge_ext_handshake(&mut peer, &ext_handshake_from(vec![("ut_pex", 0)], vec![]));
    assert_eq!(
        (
            peer.their_ut_pex_id,
            peer.their_ut_metadata_id,
            peer.their_ut_holepunch_id
        ),
        (None, Some(2), Some(7))
    );

    merge_ext_handshake(
        &mut peer,
        &ext_handshake_from(vec![("ut_pex", 9)], vec![("upload_only", 0)]),
    );
    assert_eq!(peer.their_ut_pex_id, Some(9));
    assert!(!peer.upload_only);
}
