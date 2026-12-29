use super::*;
use crate::engine::http::PIECE_SIZE;

const PIECE: u32 = PIECE_SIZE as u32;

fn plan_of(uris: &[&str], per_server: usize) -> Plan {
    let uris: Vec<String> = uris.iter().map(|uri| uri.to_string()).collect();
    Plan::new(16 * PIECE_SIZE, PIECE_SIZE, &uris, per_server, false)
}

fn two_mirrors(per_server: usize) -> Plan {
    plan_of(&["http://fast.test/f", "http://slow.test/f"], per_server)
}

fn lease(
    plan: &Plan,
    piece: usize,
    source: usize,
    age: Duration,
    written: u32,
) -> CancellationToken {
    let stop = CancellationToken::new();
    plan.restore(piece, written);
    let mut lease = Lease::new(source, 0, PIECE, stop.clone());
    lease.started = Instant::now() - age;
    plan.state().leases.insert(piece, lease);
    stop
}

fn set_active(plan: &Plan, active: [usize; 2]) {
    let mut state = plan.state();
    state.endpoints[0].active = active[0];
    state.endpoints[1].active = active[1];
}

fn secs(secs: u64) -> Duration {
    Duration::from_secs(secs)
}

#[test]
fn a_crawling_mirror_sheds_connections_down_to_one() {
    let plan = two_mirrors(16);
    plan.record_success(0, 4 * PIECE_SIZE, 1.0);
    set_active(&plan, [4, 3]);
    let stops: Vec<_> = (0..3)
        .map(|piece| lease(&plan, piece, 1, secs(3), 96 * 1024))
        .collect();
    let stopped = || stops.iter().filter(|stop| stop.is_cancelled()).count();
    plan.rebalance();
    assert_eq!(stopped(), 1);

    set_active(&plan, [4, 1]);
    plan.state()
        .leases
        .retain(|piece, l| *piece < 2 && !l.stop.is_cancelled());
    plan.rebalance();
    assert_eq!(stopped(), 1, "a mirror keeps its last connection");
}

#[test]
fn comparable_mirrors_and_a_single_server_are_left_alone() {
    let plan = two_mirrors(16);
    plan.record_success(0, 700 * 1024, 1.0);
    set_active(&plan, [1, 3]);
    let stops: Vec<_> = (0..3)
        .map(|piece| lease(&plan, piece, 1, secs(2), 900 * 1024))
        .collect();
    plan.rebalance();
    assert!(stops.iter().all(|stop| !stop.is_cancelled()));

    let one = plan_of(&["http://a.test/f", "http://a.test/g"], 4);
    let stop = lease(&one, 0, 1, secs(3), 0);
    one.state().is_endgame = true;
    one.rebalance();
    assert!(!stop.is_cancelled());
}

#[test]
fn the_endgame_takes_crawling_pieces_off_a_slow_mirror_once() {
    let plan = two_mirrors(16);
    plan.state().is_endgame = true;
    plan.record_success(0, 10 * PIECE_SIZE, 1.0);
    let crawling = lease(&plan, 0, 1, secs(3), 4096);
    let young = lease(&plan, 1, 1, Duration::from_millis(500), 0);
    let nearly = lease(&plan, 2, 1, secs(3), PIECE - 1024);
    plan.rebalance();
    assert!(crawling.is_cancelled());
    assert!(!young.is_cancelled() && !nearly.is_cancelled());

    let again = lease(&plan, 0, 1, secs(3), 4096);
    plan.rebalance();
    assert!(!again.is_cancelled(), "a piece is reclaimed once");
}

#[test]
fn a_piece_that_stalls_on_its_second_mirror_moves_on() {
    let plan = two_mirrors(16);
    plan.state().is_endgame = true;
    plan.record_success(0, 10 * PIECE_SIZE, 1.0);
    plan.record_success(1, PIECE_SIZE, 1.0);
    for source in [1, 0] {
        let stalled = lease(&plan, 0, source, secs(5), 0);
        plan.rebalance();
        assert!(stalled.is_cancelled(), "{source}");
    }
    let last = lease(&plan, 0, 1, secs(5), 0);
    plan.rebalance();
    assert!(!last.is_cancelled(), "every mirror had its turn");
}

#[test]
fn a_reclaim_that_finds_no_free_slot_is_left_for_later() {
    let plan = two_mirrors(2);
    plan.state().is_endgame = true;
    plan.record_success(0, 10 * PIECE_SIZE, 1.0);
    set_active(&plan, [1, 2]);
    let stops = [0, 1].map(|piece| lease(&plan, piece, 1, secs(3), 4096));
    plan.rebalance();
    let cancelled = stops.iter().filter(|stop| stop.is_cancelled()).count();
    assert_eq!(cancelled, 1, "only one fast slot is free");

    let left = usize::from(stops[0].is_cancelled());
    plan.state().leases.remove(&(1 - left));
    plan.rebalance();
    assert!(stops[left].is_cancelled());
}

fn one_server() -> Plan {
    let plan = plan_of(&["http://a.test/f"], 16);
    plan.record_success(0, 4 * PIECE_SIZE, 1.0);
    let mut state = plan.state();
    state.is_endgame = true;
    state.waiting = 1;
    drop(state);
    plan
}

#[test]
fn a_silent_connection_on_the_only_server_is_reclaimed_once() {
    let plan = one_server();
    plan.state().waiting = 0;
    let stop = lease(&plan, 0, 0, secs(6), 4096);
    plan.state().leases.get_mut(&0).unwrap().from = 4096;
    let now = Instant::now();
    assert!(plan.lagging(0, now).is_empty(), "nobody is free");

    plan.state().waiting = 1;
    let found = plan.lagging(0, now);
    assert_eq!(found.len(), 1);
    assert!(!stop.is_cancelled(), "the link is checked first");
    assert!(plan.lagging(0, now).is_empty(), "checked once");

    plan.recheck_later(&found[0]);
    assert!(
        plan.lagging(0, now + STALL).is_empty(),
        "asked again at once"
    );
    let found = plan.lagging(0, now + RECHECK * 2);
    plan.stop_lease(&found[0]);
    assert!(stop.is_cancelled());

    let again = lease(&plan, 0, 0, secs(6), 0);
    plan.stop_lease(&found[0]);
    assert!(!again.is_cancelled(), "a newer connection was stopped");
    assert!(
        plan.lagging(0, now + RECHECK * 4).is_empty(),
        "reclaimed twice"
    );
}

#[test]
fn a_crawling_connection_on_the_only_server_is_reclaimed_unless_limited() {
    for limit in [0, 8 * PIECE_SIZE] {
        let plan = one_server();
        lease(&plan, 0, 0, secs(3), 4096);
        lease(&plan, 1, 0, secs(3), 4096);
        let start = Instant::now();
        assert!(plan.lagging(limit, start).is_empty());
        plan.restore(0, 8 * 1024);
        plan.restore(1, 900 * 1024);
        let found = plan.lagging(limit, start + RATE_WINDOW);
        let pieces: Vec<usize> = found.iter().map(|lagging| lagging.piece).collect();
        let expected: &[usize] = if limit == 0 { &[0] } else { &[] };
        assert_eq!(pieces, expected, "limit {limit}");
    }
}

#[test]
fn waiting_for_a_low_speed_limit_is_not_a_stall() {
    assert_eq!(stall_after(0, 4), STALL);
    assert!(stall_after(4096, 4) > STALL);
    assert_eq!(stall_after(1, usize::MAX), Duration::MAX);
    let plan = one_server();
    lease(&plan, 0, 0, secs(60), 0);
    assert!(plan.lagging(1, Instant::now()).is_empty());
    assert_eq!(plan.lagging(0, Instant::now()).len(), 1);
}
