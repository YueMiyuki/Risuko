use std::sync::Arc;

use super::*;
use crate::engine::http::monitor::MAX_SEGMENTS;
use crate::engine::http::{Monitor, PIECE_SIZE};
use crate::engine::task::MirrorState;

const FAST: &str = "http://fast.test/f";
const SLOW: &str = "http://slow.test/f";

fn plan_of(uris: &[&str], per_server: usize, is_inorder: bool) -> Plan {
    let uris: Vec<String> = uris.iter().map(|uri| uri.to_string()).collect();
    Plan::new(16 * PIECE_SIZE, PIECE_SIZE, &uris, per_server, is_inorder)
}

fn two_mirrors() -> Plan {
    plan_of(&[FAST, SLOW], 16, false)
}

fn take(plan: &Plan) -> Box<Assignment> {
    match plan.claim(&CancellationToken::new()) {
        Claim::Take(work) => work,
        _ => panic!("no piece to take"),
    }
}

fn picks(plan: &Plan, count: usize) -> Vec<usize> {
    (0..count).map(|_| take(plan).source).collect()
}

#[test]
fn a_piece_has_one_owner_until_it_is_given_back() {
    let uris = vec![FAST.to_string()];
    let plan = Plan::new(2 * PIECE_SIZE + 7, PIECE_SIZE, &uris, 16, false);
    let taken: Vec<_> = (0..3).map(|_| take(&plan)).collect();
    assert_eq!(taken[2].start, 2 * PIECE_SIZE);
    assert_eq!(taken[2].end, 2 * PIECE_SIZE + 6);
    assert!(matches!(plan.claim(&CancellationToken::new()), Claim::Wait));
    assert!(plan.state().is_endgame);

    // What was written stays written for the next owner
    plan.add_written(0, 5);
    plan.settle(0);
    let again = take(&plan);
    assert_eq!((again.piece, again.already, again.start), (0, 5, 5));
    for piece in 0..3 {
        plan.add_written(
            piece,
            u64::from(plan.piece_len(piece) - plan.written(piece)),
        );
        plan.settle(piece);
    }
    assert!(plan.is_finished());
    assert!(matches!(plan.claim(&CancellationToken::new()), Claim::Done));
}

#[test]
fn piece_size_grows_with_the_file() {
    assert_eq!(piece_size_for(100 * PIECE_SIZE, 16), PIECE_SIZE);
    assert_eq!(piece_size_for(1024 * PIECE_SIZE, 16), 16 * PIECE_SIZE);
    assert_eq!(piece_size_for(10_000 * PIECE_SIZE, 16), 16 * PIECE_SIZE);
}

#[test]
fn a_failing_mirror_is_avoided_but_never_given_up() {
    let plan = two_mirrors();
    for _ in 0..3 {
        plan.record_failure(0);
    }
    assert_eq!(picks(&plan, 2), [1, 1]);
    for _ in 0..3 {
        plan.record_failure(1);
    }
    assert_eq!(picks(&plan, 1), [0]);

    let inorder = plan_of(&[FAST, SLOW], 4, true);
    assert_eq!(picks(&inorder, 2), [0, 0]);
    for _ in 0..3 {
        inorder.record_failure(0);
    }
    assert_eq!(picks(&inorder, 1), [1]);
}

#[test]
fn every_mirror_failing_is_what_allows_a_long_back_off() {
    let plan = two_mirrors();
    plan.record_failure(0);
    assert!(!plan.are_all_failing());
    plan.record_failure(1);
    assert!(plan.are_all_failing());
    plan.record_success(1, 1, 1.0);
    assert!(!plan.are_all_failing());
}

#[test]
fn connections_follow_measured_speed() {
    assert_eq!(picks(&two_mirrors(), 4), [0, 1, 0, 1]);

    let plan = two_mirrors();
    plan.record_success(0, 2_000_000, 1.0);
    plan.record_success(1, 1_000_000, 1.0);
    let chosen = picks(&plan, 9);
    assert_eq!(chosen.iter().filter(|&&source| source == 0).count(), 6);

    // An untried mirror counts as fast as the best one
    let plan = plan_of(&[FAST, SLOW, "http://new.test/f"], 16, false);
    plan.record_success(0, 1_000_000, 1.0);
    plan.record_success(1, 10_000, 1.0);
    assert_eq!(picks(&plan, 4), [0, 2, 0, 2]);
}

#[test]
fn the_endgame_takes_the_fastest_mirror_however_busy_it_is() {
    let plan = two_mirrors();
    plan.record_success(0, 1_100_000, 1.0);
    plan.record_success(1, 1_000_000, 1.0);
    plan.state().endpoints[0].active = 5;
    assert_eq!(picks(&plan, 1), [1]);
    plan.state().is_endgame = true;
    assert_eq!(picks(&plan, 1), [0]);
}

#[test]
fn a_server_takes_no_more_connections_than_allowed() {
    let plan = plan_of(&[FAST, "http://fast.test/g"], 2, false);
    assert_eq!(picks(&plan, 2), [0, 0]);
    assert!(matches!(plan.claim(&CancellationToken::new()), Claim::Wait));
}

#[test]
fn segments_show_where_in_the_file_the_bytes_are() {
    let plan = plan_of(&[FAST], 16, false);
    let restored = plan.restore(1, u32::MAX) + plan.restore(8, 512);
    assert_eq!(restored, PIECE_SIZE + 512);
    let segments = plan.segments(2);
    let done: Vec<u64> = segments.iter().map(|segment| segment.completed).collect();
    assert_eq!(done, [PIECE_SIZE, 512]);
    assert!(plan.segments(1).is_empty());
    assert_eq!(plan.segments(100_000).len(), MAX_SEGMENTS);
}

#[test]
fn the_monitor_keeps_mirror_totals_after_the_download_ends() {
    let plan = Arc::new(two_mirrors());
    let monitor = Monitor::default();
    assert!(monitor.mirrors().is_empty());
    let running = monitor.attach(plan.clone());
    let work = take(&plan);
    plan.add_written(work.piece, 4096);
    for _ in 0..3 {
        plan.record_failure(1);
    }
    let live = monitor.mirrors();
    assert_eq!(live[0].uri, FAST);
    assert_eq!(
        (live[0].completed, live[0].connections, live[0].state),
        (4096, 1, MirrorState::Active)
    );
    assert_eq!(live[1].state, MirrorState::Failing);

    plan.add_written(work.piece, 1000);
    plan.settle(work.piece);
    drop(running);
    let kept = monitor.mirrors();
    assert_eq!(
        (kept[0].completed, kept[0].connections, kept[0].state),
        (5096, 0, MirrorState::Idle)
    );
    monitor.clear();
    assert!(monitor.mirrors().is_empty());
}
