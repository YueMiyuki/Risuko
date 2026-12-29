use super::*;

#[test]
fn choke_slots_respect_limit_and_optimistic() {
    let candidates: Vec<(u32, u64)> =
        vec![(1, 100), (2, 500), (3, 300), (4, 50), (5, 400), (6, 200)];
    let set = select_unchoked(candidates.clone(), None, 4);
    assert_eq!(set.len(), 4);
    assert!(set.contains(&2) && set.contains(&5) && set.contains(&3) && set.contains(&6));

    let set = select_unchoked(candidates.clone(), Some(4), 4);
    assert_eq!(set.len(), 5);
    assert!(set.contains(&4));
    assert!(set.contains(&2) && set.contains(&5) && set.contains(&3) && set.contains(&6));

    let set = select_unchoked(candidates, Some(2), 4);
    assert_eq!(set.len(), 5);
    assert!(set.contains(&2) && set.contains(&5) && set.contains(&3) && set.contains(&6));
    assert!(set.contains(&1) || set.contains(&4));
}

#[test]
fn ties_are_broken_by_lowest_pid() {
    let set = select_unchoked(vec![(9, 5), (3, 5), (7, 5), (1, 5), (4, 5)], None, 4);
    assert_eq!(set, HashSet::from([1, 3, 4, 7]));
}

#[test]
fn adaptive_slots_grow_and_shrink_within_bounds() {
    let step = SLOT_RATE_STEP_BPS * CHOKE_EVAL_INTERVAL.as_secs();
    assert_eq!(adaptive_slots(&[]), MIN_UPLOAD_SLOTS);
    assert_eq!(adaptive_slots(&[0, 0, 0]), MIN_UPLOAD_SLOTS);
    let fast = [8 * step; 7];
    assert_eq!(adaptive_slots(&fast), 7);
    let mixed = [
        8 * step,
        8 * step,
        8 * step,
        8 * step,
        8 * step,
        step / 2,
        step / 2,
    ];
    assert_eq!(adaptive_slots(&mixed), 5);
    assert_eq!(
        adaptive_slots(&[8 * step, 8 * step, step / 2]),
        MIN_UPLOAD_SLOTS
    );
    assert_eq!(adaptive_slots(&[1000 * step; 40]), MAX_UPLOAD_SLOTS);
}

#[test]
fn rank_blends_history_with_the_current_window() {
    let (mut old, _rx1) = choke_peer(true, true);
    old.down_ewma = 1000;
    old.downloaded_window = 0;
    let (mut fresh, _rx2) = choke_peer(true, true);
    fresh.downloaded_window = 100;
    assert!(choke_rate(&old, false) > choke_rate(&fresh, false));
    fresh.snubbing = true;
    assert_eq!(choke_rate(&fresh, false), 0);
}

#[test]
fn freed_slots_go_to_choked_interested_peers() {
    let mut peers = HashMap::new();
    let mut rxs = Vec::new();
    for pid in 1..=7u32 {
        let (mut peer, rx) = choke_peer(true, true);
        peer.downloaded_window = u64::from(pid) * 10;
        peers.insert(pid, peer);
        rxs.push(rx);
    }
    fill_choke_slots(&mut peers, false, Some(1));
    let unchoked: Vec<u32> = (1..=7).filter(|pid| !peers[pid].am_choking).collect();
    assert_eq!(unchoked, vec![1, 4, 5, 6, 7]);
    assert!(peers[&1].optimistic_unchoke);
    peers.remove(&7);
    fill_choke_slots(&mut peers, false, Some(1));
    let unchoked: Vec<u32> = (1..=6).filter(|pid| !peers[pid].am_choking).collect();
    assert_eq!(unchoked, vec![1, 3, 4, 5, 6]);
}

#[test]
fn optimistic_rotation_is_round_robin() {
    let c = [1u32, 3, 7];
    assert_eq!(next_optimistic(&c, None), Some(1));
    assert_eq!(next_optimistic(&c, Some(1)), Some(3));
    assert_eq!(next_optimistic(&c, Some(3)), Some(7));
    assert_eq!(next_optimistic(&c, Some(7)), Some(1));
    assert_eq!(next_optimistic(&[], Some(7)), None);
}

#[test]
fn slow_start_continues_until_the_rate_stops_growing() {
    assert!(!slow_start_plateaued(0.0, 10.0));
    assert!(!slow_start_plateaued(100.0, 200.0));
    assert!(slow_start_plateaued(100.0, 110.0));
    assert!(slow_start_plateaued(100.0, 60.0));
    assert_eq!(slow_start_rate(50, Duration::from_millis(500)), 100.0);
}

#[test]
fn interest_events_only_fill_free_slots() {
    let mut peers = HashMap::new();
    let mut rxs = Vec::new();
    for pid in 1..=6u32 {
        let (mut peer, rx) = choke_peer(true, true);
        peer.downloaded_window = u64::from(pid) * 10;
        peers.insert(pid, peer);
        rxs.push(rx);
    }
    for pid in [1u32, 2, 3] {
        peers.get_mut(&pid).unwrap().am_choking = false;
    }
    fill_choke_slots(&mut peers, false, None);
    let unchoked: Vec<u32> = (1..=6).filter(|pid| !peers[pid].am_choking).collect();
    assert_eq!(unchoked, vec![1, 2, 3, 6]);
    fill_choke_slots(&mut peers, false, None);
    assert_eq!((1..=6).filter(|pid| !peers[pid].am_choking).count(), 4);
}

#[test]
fn unchoke_restarts_the_rate_window_only_after_a_choke() {
    let (tx, _rx) = mpsc::channel(8);
    let mut peer = Peer::connected(
        test_peer(52_201),
        tx,
        test_piece_lane(),
        1,
        200,
        500,
        true,
        true,
        None,
    );
    peer.slow_start = false;
    peer.delivered_window = 3;
    peer.window_start = Instant::now() - Duration::from_secs(30);

    peer.unchoked();
    peer.delivered_window += 1;
    assert!(pipeline_adjustment(
        peer.slow_start,
        peer.delivered_since_growth,
        peer.delivered_window,
        peer.window_start.elapsed(),
        6,
        500,
        peer.max_outstanding,
    )
    .is_none());

    peer.window_start = Instant::now() - Duration::from_secs(2);
    peer.unchoked();
    assert!(peer.window_start.elapsed() >= Duration::from_secs(2));
    assert_eq!(peer.delivered_window, 1);
}

#[test]
fn optimistic_pick_prefers_a_peer_without_a_turn() {
    let mut peers = HashMap::new();
    let mut rxs = Vec::new();
    for pid in 1..=3u32 {
        let (peer, rx) = choke_peer(true, true);
        peers.insert(pid, peer);
        rxs.push(rx);
    }
    peers.get_mut(&1).unwrap().optimistic_tried = true;
    assert_eq!(choose_optimistic(&mut peers, Some(1)), Some(3));
    assert_eq!(choose_optimistic(&mut peers, Some(3)), Some(2));
    assert_eq!(choose_optimistic(&mut peers, Some(2)), Some(3));
    assert_eq!(choose_optimistic(&mut peers, Some(3)), Some(1));
}
