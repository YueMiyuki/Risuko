use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::congestion::{
    wrapping_lt, DelayHistory, BASE_DELAY_BUCKET, CUR_DELAY_SAMPLES, INITIAL_RTO, MIN_BURST_PACKETS,
};
use super::mtu::{MAX_DATAGRAM_V4, MIN_DATAGRAM_V4, MSS, SEARCH_GRANULARITY, UTP_OVERHEAD};
use super::recv::{MAX_REORDER_DISTANCE, RECV_BUF_MAX};
use super::timers::MAX_RETRANSMITS;
use super::*;
use crate::utp::driver::Shared;
use crate::utp::stream::UtpStream;

fn remote() -> SocketAddr {
    "127.0.0.1:1".parse().unwrap()
}

fn initiator() -> Arc<Shared> {
    Shared::new(ConnState::initiator(remote(), 2))
}

fn responder() -> Arc<Shared> {
    let syn = UtpHeader {
        packet_type: PacketType::Syn,
        connection_id: 9,
        timestamp_micros: now_micros(),
        timestamp_diff_micros: 0,
        wnd_size: RECV_BUF_MAX as u32,
        seq_nr: 0,
        ack_nr: 0,
        selective_ack: None,
    };
    Shared::new(ConnState::responder(remote(), &syn))
}

#[test]
fn seq_after_handles_wraparound() {
    assert!(seq_after(5, 4));
    assert!(!seq_after(4, 5));
    assert!(!seq_after(4, 4));
    assert!(seq_after(1, 65535));
    assert!(!seq_after(65535, 1));
}

#[test]
fn fail_clears_in_flight_so_driver_stops_spinning() {
    let shared = initiator();
    let mut st = shared.state.lock();
    st.state = State::Connected;
    st.send.unacked.push_back(OutPacket {
        packet_type: PacketType::Data,
        seq_nr: 2,
        payload: vec![0u8; MSS],
        sent_at: Instant::now() - Duration::from_secs(60),
        transmissions: MAX_RETRANSMITS,
        need_resend: false,
        fast_resent: false,
    });
    st.send.queued.extend(std::iter::repeat_n(0u8, 100));

    st.fail(io::ErrorKind::TimedOut);
    assert!(st.send.unacked.is_empty());
    assert!(st.send.queued.is_empty());
    assert!(st.next_deadline().is_none());
}

#[test]
fn retrying_unsent_datagrams_arms_a_deadline_and_preserves_order() {
    let shared = responder();
    let mut st = shared.state.lock();
    assert!(st.send.unacked.is_empty());
    st.outbox = vec![vec![3]];

    assert!(st.retry_datagrams(vec![vec![1], vec![2]]));
    assert!(st.next_deadline().is_some());
    assert_eq!(st.timers.send_retry_count, 1);
    assert_eq!(st.outbox, vec![vec![1], vec![2], vec![3]]);
}

fn connected_initiator() -> Arc<Shared> {
    let shared = initiator();
    {
        let mut st = shared.state.lock();
        st.state = State::Connected;
        st.recv.ack_nr = 100;
        st.cc.max_window = 64 * MSS;
        st.cc.slow_start = false;
    }
    shared
}

fn ack(ack_nr: u16, selective_ack: Option<Vec<u8>>) -> UtpHeader {
    UtpHeader {
        packet_type: PacketType::State,
        connection_id: 1,
        timestamp_micros: now_micros(),
        timestamp_diff_micros: 0,
        wnd_size: RECV_BUF_MAX as u32,
        seq_nr: 101,
        ack_nr,
        selective_ack,
    }
}

fn send_packets(st: &mut ConnState, n: usize) {
    st.send.queued.extend(std::iter::repeat_n(7u8, n * MSS));
    st.fill_send_window();
    assert_eq!(st.send.unacked.len(), n);
    st.outbox.clear();
}

#[test]
fn three_duplicate_acks_fast_retransmit_the_next_packet() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    send_packets(&mut st, 6);
    let window = st.cc.max_window;
    st.handle_packet(&ack(2, None), &[]);
    assert!(st.outbox.is_empty());
    st.handle_packet(&ack(2, None), &[]);
    st.handle_packet(&ack(2, None), &[]);
    assert!(st.outbox.is_empty());
    st.handle_packet(&ack(2, None), &[]);
    assert_eq!(st.outbox.len(), 1, "third duplicate ack resends seq 3");
    let (resent, _) = UtpHeader::decode(&st.outbox[0]).unwrap();
    assert_eq!(resent.seq_nr, 3);
    assert_eq!(st.cc.max_window, window / 2);
    st.outbox.clear();
    st.handle_packet(&ack(2, None), &[]);
    assert!(st.outbox.is_empty());
    assert_eq!(st.cc.max_window, window / 2);
}

#[test]
fn selective_ack_needs_three_packets_past_a_hole() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    send_packets(&mut st, 6);
    st.handle_packet(&ack(1, Some(vec![0b0000_0011, 0, 0, 0])), &[]);
    assert!(st.outbox.is_empty());
    assert_eq!(st.send.unacked.len(), 4);
    st.handle_packet(&ack(1, Some(vec![0b0000_0111, 0, 0, 0])), &[]);
    let resent: Vec<u16> = st
        .outbox
        .iter()
        .map(|d| UtpHeader::decode(d).unwrap().0.seq_nr)
        .collect();
    assert_eq!(resent, vec![2]);
}

#[test]
fn ack_for_unsent_packet_is_ignored() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    send_packets(&mut st, 2);
    st.handle_packet(&ack(500, None), &[]);
    assert_eq!(st.send.unacked.len(), 2);
}

#[test]
fn timeout_collapses_window_and_resends_as_it_reopens() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    send_packets(&mut st, 4);
    st.timers.rto_base = Some(Instant::now() - Duration::from_secs(5));
    st.check_timers();
    assert_eq!(st.cc.max_window, st.mtu.packet_size);
    assert!(st.cc.slow_start, "a timeout re-enters slow start");
    assert!(st.cc.ss_thresh >= 2 * st.mtu.packet_size);
    assert_eq!(st.cc.rto, INITIAL_RTO * 2);
    assert_eq!(st.outbox.len(), 1);
    assert_eq!(st.send.in_flight, MSS);
    assert!(st.send.unacked.iter().skip(1).all(|p| p.need_resend));
    st.outbox.clear();
    st.fill_send_window();
    assert!(st.outbox.is_empty(), "a one-packet window holds one packet");
    st.handle_packet(&ack(2, None), &[]);
    st.fill_send_window();
    assert_eq!(st.outbox.len(), 2);
    assert_eq!(UtpHeader::decode(&st.outbox[0]).unwrap().0.seq_nr, 3);
}

fn time_out(st: &mut ConnState) {
    st.timers.rto_base = Some(Instant::now() - st.cc.rto);
    st.check_timers();
    st.outbox.clear();
}

#[test]
fn a_second_hole_after_a_timeout_does_not_cut_the_window_again() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    send_packets(&mut st, 6);
    time_out(&mut st);
    let ss_thresh = st.cc.ss_thresh;
    assert_eq!(ss_thresh, 32 * MSS);
    st.handle_packet(&ack(2, Some(vec![0b0000_0111, 0, 0, 0])), &[]);
    assert!(!st.outbox.is_empty(), "the second hole is still resent");
    assert!(st.cc.slow_start);
    assert_eq!(st.cc.ss_thresh, ss_thresh);
    assert!(st.cc.max_window >= st.mtu.packet_size);

    st.handle_packet(&ack(7, None), &[]);
    assert!(st.cc.recovery_seq.is_none(), "later losses cut the window");
}

#[test]
fn a_repeated_timeout_keeps_the_slow_start_threshold() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    send_packets(&mut st, 6);
    time_out(&mut st);
    time_out(&mut st);
    assert_eq!(st.cc.ss_thresh, 32 * MSS);
    assert!(st.cc.slow_start);
}

#[test]
fn a_lost_syn_does_not_end_slow_start_early() {
    let shared = initiator();
    let mut st = shared.state.lock();
    st.send.unacked.push_back(OutPacket {
        packet_type: PacketType::Syn,
        seq_nr: 1,
        payload: Vec::new(),
        sent_at: Instant::now(),
        transmissions: 1,
        need_resend: false,
        fast_resent: false,
    });
    time_out(&mut st);
    assert_eq!(st.cc.ss_thresh, usize::MAX);
    assert!(st.cc.slow_start);
}

#[test]
fn zero_receive_window_is_probed() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    st.send.peer_wnd = 0;
    st.send.queued.extend([1u8; 10]);
    st.fill_send_window();
    assert!(st.outbox.is_empty());
    let probe_at = st.timers.probe_at.expect("probe armed");
    assert!(st.next_deadline().is_some_and(|d| d <= probe_at));
    st.timers.probe_at = Some(Instant::now() - Duration::from_millis(1));
    st.check_timers();
    st.fill_send_window();
    assert_eq!(st.outbox.len(), 1, "one probe packet");
    assert!(!st.timers.probe_due);
}

#[test]
fn duplicate_syn_is_reacknowledged() {
    let shared = responder();
    let mut st = shared.state.lock();
    let mut syn = ack(0, None);
    syn.packet_type = PacketType::Syn;
    st.handle_packet(&syn, &[]);
    assert!(st.recv.needs_ack);
}

#[test]
fn acked_fin_wakes_shutdown() {
    let shared = connected_initiator();
    let waker = std::sync::Arc::new(CountingWaker::default());
    let mut st = shared.state.lock();
    st.send.wants_fin = true;
    st.maybe_send_fin();
    st.write_waker = Some(std::task::Waker::from(waker.clone()));
    st.handle_packet(&ack(2, None), &[]);
    assert!(st.send.unacked.is_empty());
    assert_eq!(waker.wakes.load(std::sync::atomic::Ordering::SeqCst), 1);
}

#[derive(Default)]
struct CountingWaker {
    wakes: std::sync::atomic::AtomicUsize,
}

impl std::task::Wake for CountingWaker {
    fn wake(self: std::sync::Arc<Self>) {
        self.wakes.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}

#[test]
fn nagle_coalesces_small_writes_while_data_is_in_flight() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    st.send.queued.extend([1u8; 10]);
    st.fill_send_window();
    assert_eq!(st.outbox.len(), 1);
    st.outbox.clear();
    st.send.queued.extend([2u8; 10]);
    st.fill_send_window();
    st.send.queued.extend([3u8; 10]);
    st.fill_send_window();
    assert!(st.outbox.is_empty());
    st.handle_packet(&ack(2, None), &[]);
    st.fill_send_window();
    assert_eq!(st.outbox.len(), 1);
    let (_, payload) = UtpHeader::decode(&st.outbox[0]).unwrap();
    assert_eq!(payload.len(), 20);
    st.outbox.clear();
    st.send.queued.extend(std::iter::repeat_n(4u8, MSS + 5));
    st.fill_send_window();
    assert_eq!(st.outbox.len(), 1);
    st.send.wants_fin = true;
    st.fill_send_window();
    assert_eq!(st.outbox.len(), 2);
}

fn probing_initiator() -> Arc<Shared> {
    let shared = connected_initiator();
    {
        let mut st = shared.state.lock();
        st.mtu.enabled = true;
        st.cc.max_window = 256 * MSS;
    }
    shared
}

#[test]
fn mtu_probe_ack_raises_the_floor() {
    let shared = probing_initiator();
    let mut st = shared.state.lock();
    let (floor, ceiling) = (st.mtu.floor, st.mtu.ceiling);
    assert_eq!((floor, ceiling), (MSS + UTP_OVERHEAD, MAX_DATAGRAM_V4));
    st.send.queued.extend(std::iter::repeat_n(9u8, 8 * MSS));
    st.fill_send_window();
    let (probe_seq, probe_bytes) = st.probe_out.clone().expect("probe queued");
    assert_eq!(probe_seq, 2, "the first data packet is the probe");
    assert_eq!(probe_bytes.len(), (floor + ceiling) / 2);
    assert!(st.outbox.iter().all(|d| d.len() <= floor));
    st.handle_packet(&ack(probe_seq, None), &[]);
    assert_eq!(st.mtu.floor, probe_bytes.len());
    assert_eq!(st.mtu.packet_size, st.mtu.floor - UTP_OVERHEAD);
    assert!(st.mtu.probe.is_none());
}

#[test]
fn lost_mtu_probe_lowers_the_ceiling_without_cutting_the_window() {
    let shared = probing_initiator();
    let mut st = shared.state.lock();
    st.send.queued.extend(std::iter::repeat_n(9u8, 8 * MSS));
    st.fill_send_window();
    let (probe_seq, probe_bytes) = st.probe_out.take().unwrap();
    st.outbox.clear();
    let window = st.cc.max_window;
    st.handle_packet(&ack(1, Some(vec![0b0000_0111, 0, 0, 0])), &[]);
    assert_eq!(st.mtu.ceiling, probe_bytes.len() - 1);
    assert!(st.cc.max_window >= window, "a lost probe isn't congestion");
    let resent: Vec<u16> = st
        .outbox
        .iter()
        .map(|d| UtpHeader::decode(d).unwrap().0.seq_nr)
        .collect();
    assert_eq!(
        resent,
        vec![probe_seq],
        "resent as a normal datagram (no don't-fragment)"
    );
    assert!(st.probe_out.is_none());
}

#[test]
fn probe_timing_out_alone_counts_as_too_big() {
    let shared = probing_initiator();
    let mut st = shared.state.lock();
    st.mtu.set_floor(500 + UTP_OVERHEAD);
    let payload = st.mtu.probe_payload(0);
    st.send.queued.extend(std::iter::repeat_n(9u8, payload));
    st.fill_send_window();
    let (_, probe_bytes) = st.probe_out.take().expect("probe queued");
    assert_eq!(st.send.unacked.len(), 1);
    let window = st.cc.max_window;
    st.timers.rto_base = Some(Instant::now() - Duration::from_secs(5));
    st.check_timers();
    assert_eq!(st.mtu.ceiling, probe_bytes.len() - 1);
    assert_eq!(
        st.cc.max_window, window,
        "no timeout collapse for a lone probe"
    );
    assert_eq!(st.outbox.len(), 1);
}

#[test]
fn refused_probe_is_resent_immediately() {
    let shared = probing_initiator();
    let mut st = shared.state.lock();
    st.send.queued.extend(std::iter::repeat_n(9u8, 8 * MSS));
    st.fill_send_window();
    let (seq, bytes) = st.probe_out.take().unwrap();
    st.outbox.clear();
    st.mtu_probe_send_failed(seq, true);
    assert_eq!(st.mtu.ceiling, bytes.len() - 1);
    assert_eq!(st.outbox.len(), 1);
    assert_eq!(UtpHeader::decode(&st.outbox[0]).unwrap().0.seq_nr, seq);
}

#[test]
fn probe_send_error_other_than_too_big_keeps_the_ceiling() {
    let shared = probing_initiator();
    let mut st = shared.state.lock();
    let ceiling = st.mtu.ceiling;
    st.send.queued.extend(std::iter::repeat_n(9u8, 8 * MSS));
    st.fill_send_window();
    let (seq, _) = st.probe_out.take().unwrap();
    st.outbox.clear();
    st.mtu_probe_send_failed(seq, false);
    assert_eq!(st.mtu.ceiling, ceiling);
    assert!(st.mtu.probe.is_none(), "an unprobed resend proves nothing");
    assert_eq!(st.outbox.len(), 1);
    assert_eq!(UtpHeader::decode(&st.outbox[0]).unwrap().0.seq_nr, seq);
}

#[test]
fn acked_probes_close_the_search() {
    let shared = probing_initiator();
    let mut st = shared.state.lock();
    let ceiling = st.mtu.ceiling;
    for _ in 0..16 {
        st.send.queued.extend(std::iter::repeat_n(9u8, 8 * MSS));
        st.fill_send_window();
        let Some((_, bytes)) = st.probe_out.take() else {
            break;
        };
        let floor = st.mtu.floor;
        assert_eq!(bytes.len(), (floor + st.mtu.ceiling) / 2);
        let last = st.send.seq_nr.wrapping_sub(1);
        st.handle_packet(&ack(last, None), &[]);
        assert!(st.mtu.floor > floor, "every acked probe raises the floor");
        st.send.queued.clear();
        st.outbox.clear();
    }
    assert_eq!(st.mtu.ceiling, ceiling);
    assert!(st.mtu.floor + SEARCH_GRANULARITY > ceiling);
}

#[test]
fn losing_a_probe_no_bigger_than_the_floor_is_ordinary_loss() {
    let shared = probing_initiator();
    let mut st = shared.state.lock();
    let (floor, ceiling) = (st.mtu.floor, st.mtu.ceiling);
    st.mtu.probe = Some((7, floor));
    assert!(!st.mtu.on_lost(7));
    assert_eq!((st.mtu.floor, st.mtu.ceiling), (floor, ceiling));
    assert!(st.mtu.probe.is_none());
}

#[test]
fn mtu_search_reopens_once_data_follows_the_reprobe_interval() {
    let shared = probing_initiator();
    let mut st = shared.state.lock();
    st.mtu.ceiling = st.mtu.floor;
    st.mtu.reprobe_at = Instant::now() - Duration::from_millis(1);
    st.send.queued.extend(std::iter::repeat_n(9u8, 8 * MSS));
    st.fill_send_window();
    assert_eq!(st.mtu.ceiling, MAX_DATAGRAM_V4);
    assert!(st.probe_out.is_some());
    assert!(st.mtu.reprobe_at > Instant::now());
}

#[test]
fn mtu_search_restarts_when_a_known_size_fails() {
    let shared = probing_initiator();
    let mut st = shared.state.lock();
    st.mtu.floor = 1400;
    st.mtu.ceiling = 1300;
    st.mtu.update_limits();
    assert_eq!(st.mtu.ceiling, 1400);
    assert_eq!(st.mtu.floor, (MIN_DATAGRAM_V4 + 1400) / 2);
    assert_eq!(st.mtu.packet_size, st.mtu.floor - UTP_OVERHEAD);
}

#[test]
fn no_probes_without_dont_fragment_support() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    st.cc.max_window = 256 * MSS;
    st.send.queued.extend(std::iter::repeat_n(9u8, 8 * MSS));
    st.fill_send_window();
    assert!(st.probe_out.is_none());
}

#[test]
fn selective_ack_mask_grows_past_32_packets() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    st.recv.reorder.insert(102, vec![1]);
    st.recv.reorder.insert(172, vec![1]);
    let mask = st.recv.selective_ack().unwrap();
    assert_eq!(mask.len(), 12);
    assert_eq!(mask[0] & 1, 1);
    assert_ne!(mask[70 / 8] & (1 << (70 % 8)), 0);
    st.recv.reorder.insert(102 + 400, vec![1]);
    assert_eq!(st.recv.selective_ack().unwrap().len(), 12);
}

#[test]
fn far_future_packets_are_not_buffered() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    let mut data = ack(1, None);
    data.packet_type = PacketType::Data;
    data.seq_nr = 100u16.wrapping_add(MAX_REORDER_DISTANCE + 5);
    st.handle_packet(&data, b"x");
    assert!(st.recv.reorder.is_empty());
    assert!(st.recv.needs_ack);
}

#[test]
fn draining_a_full_receive_buffer_sends_a_window_update() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    st.recv.ready.extend(std::iter::repeat_n(0u8, RECV_BUF_MAX));
    st.queue_state_packet();
    assert_eq!(st.recv.last_advertised.get(), 0);
    st.recv.ready.clear();
    st.note_window_update();
    assert!(st.recv.needs_ack);
}

#[test]
fn base_delay_forgets_minima_older_than_two_minutes() {
    let mut hist = DelayHistory::default();
    let t0 = Instant::now();
    assert_eq!(hist.add_sample(1_000, t0), 0);
    assert_eq!(
        hist.add_sample(51_000, t0),
        0,
        "min of recent samples still 1 ms"
    );
    hist.add_sample(51_000, t0);
    assert_eq!(hist.add_sample(51_000, t0), 50_000);
    assert_eq!(hist.add_sample(20_000, t0 + BASE_DELAY_BUCKET), 19_000);
    assert_eq!(hist.add_sample(20_000, t0 + BASE_DELAY_BUCKET * 2), 0);
    assert!(wrapping_lt(u32::MAX - 5, 3));
}

#[test]
fn ledbat_grows_below_target_and_shrinks_above_it() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    let window = st.cc.max_window;
    st.cc.last_maxed_out = Some(Instant::now());
    st.cc.on_ack(1_000, window);
    assert!(st.cc.max_window > window && st.cc.max_window <= window + 3000);
    let grown = st.cc.max_window;
    st.cc.on_ack(400_000, grown);
    assert!(st.cc.max_window >= grown, "one high sample is filtered");
    for _ in 0..CUR_DELAY_SAMPLES {
        st.cc.on_ack(400_000, grown);
    }
    assert!(st.cc.max_window < grown);
    let current = st.cc.max_window;
    st.cc.last_maxed_out = None;
    st.cc.on_ack(1_000, MSS);
    assert_eq!(st.cc.max_window, current);
}

fn assert_counters(st: &ConnState) {
    let flight: usize = st
        .send
        .unacked
        .iter()
        .filter(|p| !p.need_resend)
        .map(|p| p.payload.len())
        .sum();
    let resend = st.send.unacked.iter().filter(|p| p.need_resend).count();
    assert_eq!(st.send.in_flight, flight);
    assert_eq!(st.send.resend_count, resend);
    let reorder: usize = st.recv.reorder.values().map(Vec::len).sum();
    assert_eq!(st.recv.reorder_bytes, reorder);
}

#[test]
fn in_flight_counters_track_acks_sacks_and_timeouts() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    send_packets(&mut st, 40);
    assert_counters(&st);
    let mut mask = vec![0xFFu8; 8];
    mask[0] &= !1;
    st.handle_packet(&ack(1, Some(mask)), &[]);
    assert_counters(&st);
    let resent: Vec<u16> = st
        .outbox
        .iter()
        .map(|d| UtpHeader::decode(d).unwrap().0.seq_nr)
        .collect();
    assert_eq!(resent, vec![2, 3], "only the two holes are resent");
    assert!(st.send.unacked.len() <= 3);
    st.timers.rto_base = Some(Instant::now() - Duration::from_secs(5));
    st.check_timers();
    assert_counters(&st);
    st.handle_packet(&ack(41, None), &[]);
    assert_counters(&st);
    assert_eq!(st.send.in_flight, 0);
}

#[test]
fn out_of_order_receive_tracks_buffered_bytes() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    let data = |seq: u16| {
        let mut h = ack(1, None);
        h.packet_type = PacketType::Data;
        h.seq_nr = seq;
        h
    };
    st.handle_packet(&data(103), b"cc");
    st.handle_packet(&data(102), b"bbb");
    st.handle_packet(&data(102), b"bbb");
    assert_eq!(st.recv.reorder_bytes, 5);
    assert_counters(&st);
    st.handle_packet(&data(101), b"a");
    assert_eq!(st.recv.reorder_bytes, 0);
    assert_eq!(st.recv.ready.len(), 6);
    assert_eq!(st.recv.advertise_window() as usize, RECV_BUF_MAX - 6);
}

#[test]
fn window_growth_survives_ack_batching() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    st.cc.slow_start = true;
    st.cc.max_window = 4 * MSS;
    send_packets(&mut st, 4);
    st.send.queued.extend(std::iter::repeat_n(7u8, 4 * MSS));
    st.fill_send_window();
    assert!(st.cc.last_maxed_out.is_some());
    let before = st.cc.max_window;
    for seq in 2..=5 {
        st.handle_packet(&ack(seq, None), &[]);
    }
    assert!(st.cc.max_window >= before + 4 * MSS, "{}", st.cc.max_window);
}

#[test]
fn unacked_fin_acker_without_a_fin_times_out() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    st.send.wants_fin = true;
    st.maybe_send_fin();
    st.handle_packet(&ack(2, None), &[]);
    assert_eq!(st.state, State::FinSent);
    assert!(st.timers.fin_acked_at.is_some());
    assert!(st.next_deadline().is_some());
    st.check_timers();
    assert_eq!(st.state, State::FinSent);
    st.timers.fin_acked_at = Some(Instant::now() - LINGER_TIMEOUT - Duration::from_secs(1));
    st.check_timers();
    assert_eq!(st.state, State::Closed);
    assert!(st.recv.is_eof);
}

#[test]
fn large_windows_are_sent_in_paced_bursts() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    st.cc.rtt = 0.1;
    st.cc.max_window = 800 * MSS;
    st.send.queued.extend(std::iter::repeat_n(7u8, 100 * MSS));
    st.fill_send_window();
    let burst = st.cc.burst_limit(st.mtu.packet_size);
    assert_eq!(burst, MIN_BURST_PACKETS);
    assert_eq!(st.send.unacked.len(), burst);
    assert!(st.timers.pace_at.is_some() && st.next_deadline().is_some());
    st.fill_send_window();
    assert_eq!(
        st.send.unacked.len(),
        burst,
        "held until the pace timer fires"
    );
    st.timers.pace_at = Some(Instant::now() - Duration::from_millis(1));
    st.fill_send_window();
    assert_eq!(st.send.unacked.len(), 2 * burst);
    assert_counters(&st);
    st.cc.rtt = 0.0001;
    assert!(st.cc.burst_limit(st.mtu.packet_size) > 800);
}

fn reset_packet(connection_id: u16, ack_nr: u16) -> UtpHeader {
    UtpHeader {
        packet_type: PacketType::Reset,
        connection_id,
        timestamp_micros: now_micros(),
        timestamp_diff_micros: 0,
        wnd_size: 0,
        seq_nr: 9,
        ack_nr,
        selective_ack: None,
    }
}

#[test]
fn reset_answering_our_state_packet_closes_the_connection() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    let seq = st.send.seq_nr;
    st.handle_packet(&reset_packet(1, seq), &[]);
    assert_eq!(st.state, State::Closed);
    assert_eq!(st.error, Some(io::ErrorKind::ConnectionReset));

    let shared = responder();
    let mut st = shared.state.lock();
    let seq = st.send.seq_nr;
    st.handle_packet(&reset_packet(10, seq), &[]);
    assert_eq!(st.state, State::Closed);
}

#[test]
fn reset_outside_the_ack_window_or_for_another_connection_is_ignored() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    st.send.seq_nr = 5000;
    st.handle_packet(&reset_packet(1, 40_000), &[]);
    st.handle_packet(&reset_packet(1, 4_990), &[]);
    st.handle_packet(&reset_packet(77, 5000), &[]);
    st.handle_packet(&reset_packet(3, 5000), &[]);
    assert_eq!(st.state, State::Connected);
    st.handle_packet(&reset_packet(2, 4999), &[]);
    assert_eq!(st.state, State::Closed);
}

#[test]
fn reset_ack_window_starts_at_the_oldest_unacked_packet() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    send_packets(&mut st, 6);
    assert_eq!(st.send.seq_nr, 8);
    st.handle_packet(&reset_packet(1, 0), &[]);
    assert_eq!(st.state, State::Connected);
    st.handle_packet(&reset_packet(1, 4), &[]);
    assert_eq!(st.state, State::Closed);
}

#[test]
fn data_in_syn_sent_does_not_consume_the_queued_syn() {
    let shared = initiator();
    let mut st = shared.state.lock();
    st.send.unacked.push_back(OutPacket {
        packet_type: PacketType::Syn,
        seq_nr: 1,
        payload: Vec::new(),
        sent_at: Instant::now(),
        transmissions: 1,
        need_resend: false,
        fast_resent: false,
    });
    st.timers.arm_rto();
    let mut data = ack(1, None);
    data.packet_type = PacketType::Data;
    data.seq_nr = 777;
    st.handle_packet(&data, b"x");
    assert_eq!(st.state, State::SynSent);
    assert_eq!(st.send.unacked.len(), 1);
    assert!(st.timers.rto_base.is_some());
    assert!(st.recv.ready.is_empty());
}

fn data_packet(seq_nr: u16) -> UtpHeader {
    let mut data = ack(1, None);
    data.packet_type = PacketType::Data;
    data.seq_nr = seq_nr;
    data
}

fn decoded_types(st: &ConnState) -> Vec<PacketType> {
    st.outbox
        .iter()
        .map(|d| UtpHeader::decode(d).unwrap().0.packet_type)
        .collect()
}

#[test]
fn abort_queues_a_single_reset_and_never_a_fin() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    st.send.wants_fin = true;
    st.recv.needs_ack = true;
    st.abort();
    assert_eq!(st.state, State::Closed);
    assert_eq!(st.error, Some(io::ErrorKind::ConnectionAborted));
    st.maybe_send_fin();
    st.fill_send_window();
    assert_eq!(decoded_types(&st), vec![PacketType::Reset]);
    assert!(!st.recv.needs_ack);
    assert!(st.send.unacked.is_empty());
    assert!(st.next_deadline().is_none());
    st.abort();
    assert_eq!(st.outbox.len(), 1, "a second abort adds nothing");
}

#[test]
fn data_after_the_reader_is_gone_is_discarded_and_cannot_extend_the_linger() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    st.recv.is_reader_gone = true;
    st.send.wants_fin = true;
    st.maybe_send_fin();
    st.handle_packet(&ack(2, None), &[]);
    assert_eq!(st.state, State::FinSent);
    let acked_at = Instant::now() - Duration::from_secs(20);
    st.timers.fin_acked_at = Some(acked_at);

    st.handle_packet(&data_packet(101), &[7u8; 900]);
    assert!(st.recv.ready.is_empty());
    assert_eq!(st.recv.ack_nr, 101, "discarded data is still acknowledged");
    st.handle_packet(&data_packet(101), &[7u8; 900]);
    st.handle_packet(&data_packet(102), &[]);
    st.handle_packet(&data_packet(103), b"x");
    assert_eq!(st.timers.fin_acked_at, Some(acked_at));
    assert_eq!(st.recv.advertise_window() as usize, RECV_BUF_MAX);

    st.timers.fin_acked_at = Some(Instant::now() - LINGER_TIMEOUT - Duration::from_secs(1));
    st.check_timers();
    assert_eq!(st.state, State::Closed);
}

#[test]
fn a_live_reader_extends_the_linger_only_for_new_payload() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    st.send.wants_fin = true;
    st.maybe_send_fin();
    st.handle_packet(&ack(2, None), &[]);
    let acked_at = Instant::now() - Duration::from_secs(20);
    st.timers.fin_acked_at = Some(acked_at);

    st.handle_packet(&data_packet(101), &[]);
    assert_eq!(
        st.timers.fin_acked_at,
        Some(acked_at),
        "empty data is not progress"
    );
    st.handle_packet(&data_packet(102), b"abc");
    assert!(st.timers.fin_acked_at.unwrap() > acked_at);
    let refreshed = st.timers.fin_acked_at;
    st.handle_packet(&data_packet(102), b"abc");
    assert_eq!(
        st.timers.fin_acked_at, refreshed,
        "a duplicate is not progress"
    );
    assert_eq!(st.recv.ready.len(), 3);
}

#[test]
fn dropping_the_stream_frees_unread_bytes_and_bounds_its_lifetime() {
    let shared = connected_initiator();
    shared
        .state
        .lock()
        .recv
        .ready
        .extend(std::iter::repeat_n(1u8, 4096));
    drop(UtpStream::new(shared.clone()));
    let mut st = shared.state.lock();
    assert!(st.recv.ready.is_empty());
    assert!(st.recv.is_reader_gone && st.send.wants_fin);
    assert!(st.timers.drop_deadline.is_some());
    assert!(st.next_deadline().is_some());
    st.timers.drop_deadline = Some(Instant::now() - Duration::from_millis(1));
    st.check_timers();
    assert_eq!(st.state, State::Closed);
    assert_eq!(decoded_types(&st).last(), Some(&PacketType::Reset));
}

#[test]
fn dropping_the_stream_discards_buffered_out_of_order_payloads() {
    let shared = connected_initiator();
    {
        let mut st = shared.state.lock();
        st.handle_packet(&data_packet(102), b"bbb");
        st.handle_packet(&data_packet(103), b"cc");
        assert_eq!(st.recv.reorder_bytes, 5);
    }
    drop(UtpStream::new(shared.clone()));
    let mut st = shared.state.lock();
    assert_eq!(st.recv.reorder_bytes, 0);
    assert_counters(&st);
    st.handle_packet(&data_packet(101), b"a");
    assert!(
        st.recv.ready.is_empty(),
        "late gap-filling resurrected bytes"
    );
    assert_eq!(
        st.recv.ack_nr, 103,
        "the sequence still advances and is acknowledged"
    );
    assert_eq!(st.recv.advertise_window() as usize, RECV_BUF_MAX);
}

#[test]
fn a_stream_armed_for_abort_resets_instead_of_closing_gracefully() {
    let shared = connected_initiator();
    let stream = UtpStream::new(shared.clone());
    let arm = stream.arm_abort_on_drop();
    drop(stream);
    {
        let st = shared.state.lock();
        assert_eq!(st.state, State::Closed);
        assert_eq!(decoded_types(&st), vec![PacketType::Reset]);
    }
    drop(arm);

    let shared = connected_initiator();
    let stream = UtpStream::new(shared.clone());
    stream.arm_abort_on_drop().disarm();
    drop(stream);
    let st = shared.state.lock();
    assert_eq!(st.state, State::Connected);
    assert!(st.send.wants_fin && st.outbox.is_empty());
}

#[test]
fn a_half_open_responder_is_reset_when_no_data_arrives_in_time() {
    let shared = responder();
    let mut st = shared.state.lock();
    let deadline = Instant::now() + PENDING_INBOUND_TIMEOUT;
    st.timers.pending_deadline = Some(deadline);
    assert_eq!(st.next_deadline(), Some(deadline));
    st.check_timers();
    assert_eq!(st.state, State::Connected);
    st.timers.pending_deadline = Some(Instant::now() - Duration::from_millis(1));
    st.check_timers();
    assert_eq!(st.state, State::Closed);
    assert_eq!(decoded_types(&st), vec![PacketType::Reset]);
}

#[test]
fn a_half_open_responder_only_accepts_data_that_acknowledges_its_syn_ack() {
    let shared = responder();
    let mut st = shared.state.lock();
    st.send.seq_nr = 5;
    st.recv.ack_nr = 100;
    st.timers.pending_deadline = Some(Instant::now() + PENDING_INBOUND_TIMEOUT);
    for ack_nr in [0, 1, 3, 5, 6, 40_000] {
        let mut data = data_packet(101);
        data.ack_nr = ack_nr;
        st.handle_packet(&data, b"blind");
        assert!(st.recv.ready.is_empty(), "ack {ack_nr}");
        assert_eq!(st.recv.ack_nr, 100);
    }
    let mut data = data_packet(101);
    data.ack_nr = 4;
    st.handle_packet(&data, b"seen");
    assert_eq!(st.recv.ready.len(), 4);
    st.timers.pending_deadline = None;
    let mut data = data_packet(102);
    data.ack_nr = 3;
    st.handle_packet(&data, b"ok");
    assert_eq!(st.recv.ready.len(), 6, "established connections ack freely");
}

#[test]
fn a_half_open_responder_buffers_only_a_few_out_of_order_packets() {
    let shared = responder();
    let mut st = shared.state.lock();
    st.send.seq_nr = 2;
    st.recv.ack_nr = 100;
    st.timers.pending_deadline = Some(Instant::now() + PENDING_INBOUND_TIMEOUT);
    for seq in 102..202 {
        st.handle_packet(&data_packet(seq), &[1u8; 1000]);
    }
    assert_eq!(st.recv.reorder.len(), PENDING_REORDER_PACKETS);
    assert_counters(&st);
    st.timers.pending_deadline = None;
    for seq in 202..302 {
        st.handle_packet(&data_packet(seq), &[1u8; 1000]);
    }
    assert!(st.recv.reorder.len() > PENDING_REORDER_PACKETS);
}

#[test]
fn a_lost_fast_retransmit_is_repaired_after_an_rto() {
    let shared = connected_initiator();
    let mut st = shared.state.lock();
    send_packets(&mut st, 6);
    let sack = Some(vec![0b0000_0111, 0, 0, 0]);
    st.handle_packet(&ack(1, sack.clone()), &[]);
    assert_eq!(st.outbox.len(), 1);
    st.outbox.clear();
    st.handle_packet(&ack(1, sack.clone()), &[]);
    assert!(st.outbox.is_empty(), "not resent again straight away");
    st.send.unacked[0].sent_at = Instant::now() - st.cc.rto - Duration::from_millis(1);
    st.handle_packet(&ack(1, sack), &[]);
    assert_eq!(st.outbox.len(), 1);
}
