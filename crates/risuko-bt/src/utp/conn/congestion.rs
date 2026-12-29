use std::collections::VecDeque;
use std::time::{Duration, Instant};

const TARGET_MICROS: f64 = 100_000.0;
const MAX_CWND_INCREASE_BYTES_PER_RTT: f64 = 3000.0;
const MIN_WINDOW: usize = 150;
const MAX_CWND: usize = 2 * 1024 * 1024;
const MIN_RTO: Duration = Duration::from_millis(500);
const MAX_RTO: Duration = Duration::from_secs(10);
pub(super) const INITIAL_RTO: Duration = Duration::from_secs(1);
pub(super) const BASE_DELAY_BUCKET: Duration = Duration::from_secs(60);
const BASE_DELAY_BUCKETS: usize = 2;
pub(super) const CUR_DELAY_SAMPLES: usize = 3;
pub(super) const MIN_BURST_PACKETS: usize = 16;
pub(super) const MIN_PACE_INTERVAL: Duration = Duration::from_millis(1);
const MAX_PACE_INTERVAL: Duration = Duration::from_millis(100);
const MAXED_OUT_WINDOW_MEMORY: Duration = Duration::from_secs(1);

pub(super) fn wrapping_lt(a: u32, b: u32) -> bool {
    (a.wrapping_sub(b) as i32) < 0
}

#[derive(Default)]
pub(super) struct DelayHistory {
    history: VecDeque<u32>,
    bucket_min: Option<u32>,
    bucket_start: Option<Instant>,
    recent: VecDeque<u32>,
}

impl DelayHistory {
    pub(super) fn add_sample(&mut self, sample: u32, now: Instant) -> u32 {
        match (self.bucket_start, self.bucket_min) {
            (Some(start), Some(min)) if now.duration_since(start) >= BASE_DELAY_BUCKET => {
                self.history.push_back(min);
                while self.history.len() >= BASE_DELAY_BUCKETS {
                    self.history.pop_front();
                }
                self.bucket_start = Some(now);
                self.bucket_min = Some(sample);
            }
            (Some(_), Some(min)) => {
                if wrapping_lt(sample, min) {
                    self.bucket_min = Some(sample);
                }
            }
            _ => {
                self.bucket_start = Some(now);
                self.bucket_min = Some(sample);
            }
        }
        self.recent.push_back(sample);
        while self.recent.len() > CUR_DELAY_SAMPLES {
            self.recent.pop_front();
        }
        let min_of = |values: &mut dyn Iterator<Item = u32>| {
            values.reduce(|a, b| if wrapping_lt(b, a) { b } else { a })
        };
        let base =
            min_of(&mut self.history.iter().copied().chain(self.bucket_min)).unwrap_or(sample);
        let current = min_of(&mut self.recent.iter().copied()).unwrap_or(sample);
        if wrapping_lt(current, base) {
            0
        } else {
            current.wrapping_sub(base)
        }
    }
}

pub(super) struct Congestion {
    pub(super) max_window: usize,
    pub(super) slow_start: bool,
    pub(super) ss_thresh: usize,
    delay: DelayHistory,
    pub(super) rtt: f64,
    rtt_var: f64,
    pub(super) rto: Duration,
    pub(super) recovery_seq: Option<u16>,
    pub(super) last_maxed_out: Option<Instant>,
}

impl Congestion {
    pub(super) fn new(initial_window: usize) -> Self {
        Self {
            max_window: initial_window,
            slow_start: true,
            ss_thresh: usize::MAX,
            delay: DelayHistory::default(),
            rtt: 0.0,
            rtt_var: 0.0,
            rto: INITIAL_RTO,
            recovery_seq: None,
            last_maxed_out: None,
        }
    }

    fn window_packets(&self, packet_size: usize) -> f64 {
        (self.max_window / packet_size.max(1)).max(1) as f64
    }

    pub(super) fn burst_limit(&self, packet_size: usize) -> usize {
        if self.rtt <= 0.0 {
            return usize::MAX;
        }
        let per_timer_tick =
            (self.window_packets(packet_size) * MIN_PACE_INTERVAL.as_secs_f64() / self.rtt).ceil();
        (per_timer_tick as usize).max(MIN_BURST_PACKETS)
    }

    pub(super) fn pace_interval(&self, burst: usize, packet_size: usize) -> Duration {
        Duration::from_secs_f64(self.rtt * burst as f64 / self.window_packets(packet_size))
            .clamp(MIN_PACE_INTERVAL, MAX_PACE_INTERVAL)
    }

    pub(super) fn note_block(&mut self, len: usize, in_flight: usize, peer_wnd: usize) {
        if in_flight > 0 && in_flight + len <= peer_wnd && in_flight + len > self.max_window {
            self.last_maxed_out = Some(Instant::now());
        }
    }

    pub(super) fn on_loss(&mut self, last_sent: u16) {
        if self.recovery_seq.is_none() {
            self.recovery_seq = Some(last_sent);
            self.max_window = (self.max_window / 2).max(MIN_WINDOW);
            self.ss_thresh = self.max_window;
            self.slow_start = false;
        }
    }

    pub(super) fn on_timeout(&mut self, packet_size: usize, measures_path: bool, last_sent: u16) {
        if measures_path && self.max_window > packet_size {
            self.ss_thresh = (self.max_window / 2).max(2 * packet_size);
        }
        self.max_window = packet_size.max(MIN_WINDOW);
        self.slow_start = true;
        self.rto = (self.rto * 2).min(MAX_RTO);
        self.recovery_seq = Some(last_sent);
    }

    pub(super) fn update_rtt(&mut self, sample: Duration) {
        let s = sample.as_secs_f64();
        if self.rtt == 0.0 {
            self.rtt = s;
            self.rtt_var = s / 2.0;
        } else {
            self.rtt_var = 0.75 * self.rtt_var + 0.25 * (self.rtt - s).abs();
            self.rtt = 0.875 * self.rtt + 0.125 * s;
        }
        let rto = Duration::from_secs_f64(self.rtt + 4.0 * self.rtt_var);
        self.rto = rto.clamp(MIN_RTO, MAX_RTO);
    }

    pub(super) fn on_ack(&mut self, their_delay: u32, acked_bytes: usize) {
        if acked_bytes == 0 {
            return;
        }
        let delay_factor = if their_delay == 0 {
            0.0
        } else {
            let our_delay = self.delay.add_sample(their_delay, Instant::now()) as f64;
            (TARGET_MICROS - our_delay) / TARGET_MICROS
        };
        let window = self.max_window.max(1) as f64;
        let window_factor = (acked_bytes as f64).min(window) / window.max(acked_bytes as f64);
        let mut gain = MAX_CWND_INCREASE_BYTES_PER_RTT * delay_factor * window_factor;
        let window_limited = self
            .last_maxed_out
            .is_some_and(|at| at.elapsed() < MAXED_OUT_WINDOW_MEMORY);
        if gain > 0.0 && !window_limited {
            gain = 0.0;
        }
        if self.slow_start {
            if delay_factor < 0.0 {
                self.slow_start = false;
            } else if window_limited {
                let ss_gain = gain.max(acked_bytes as f64);
                if self.max_window as f64 + ss_gain > self.ss_thresh as f64 {
                    self.slow_start = false;
                } else {
                    gain = ss_gain;
                }
            }
        }
        let next = self.max_window as f64 + gain;
        self.max_window = (next as i64).clamp(MIN_WINDOW as i64, MAX_CWND as i64) as usize;
    }
}
