use std::collections::HashMap;
use std::time::{Duration, Instant};

use risuko_util::limiter::Throttle;
use tokio_util::sync::CancellationToken;

use super::plan::{Plan, State};

pub(super) const CHECK_INTERVAL: Duration = Duration::from_millis(500);
pub(super) const STALL: Duration = Duration::from_secs(5);
const MIN_AGE: Duration = Duration::from_secs(2);
const RECHECK: Duration = Duration::from_secs(15);
const RATE_WINDOW: Duration = Duration::from_secs(3);
const RECONNECT_SECS: f64 = 1.0;

// Pieces that were already taken from a mirror, and when one that was left alone is looked at again
pub(super) type Reclaimed = HashMap<(usize, usize), Option<Instant>>;

pub(super) struct Lease {
    pub source: usize,
    pub started: Instant,
    pub from: u32,
    length: u32,
    pub stop: CancellationToken,
    watch: Option<Watch>,
}

struct Watch {
    seen: u32,
    moved_at: Instant,
    sample: Option<(Instant, u32)>,
    rate: Option<f64>,
}

pub(super) struct Lagging {
    pub piece: usize,
    pub source: usize,
    started: Instant,
}

impl Lease {
    pub(super) fn new(source: usize, from: u32, length: u32, stop: CancellationToken) -> Self {
        Self {
            source,
            started: Instant::now(),
            from,
            length,
            stop,
            watch: None,
        }
    }

    fn is_mature(&self, now: Instant) -> bool {
        !self.stop.is_cancelled() && now.duration_since(self.started) >= MIN_AGE
    }

    fn rate(&self, written: u32, now: Instant) -> f64 {
        let done = written.saturating_sub(self.from);
        f64::from(done) / now.duration_since(self.started).as_secs_f64().max(0.001)
    }

    fn remaining(&self, written: u32) -> f64 {
        f64::from(self.length.saturating_sub(written))
    }

    fn observe(&mut self, done: u32, now: Instant) -> (Duration, Option<f64>) {
        let watch = self.watch.get_or_insert(Watch {
            seen: self.from,
            moved_at: self.started,
            sample: None,
            rate: None,
        });
        if done != watch.seen {
            watch.seen = done;
            watch.moved_at = now;
        }
        match watch.sample {
            None if done > self.from => watch.sample = Some((now, done)),
            Some((at, bytes)) if now.saturating_duration_since(at) >= RATE_WINDOW => {
                let secs = now.saturating_duration_since(at).as_secs_f64();
                watch.rate = Some(f64::from(done.saturating_sub(bytes)) / secs);
                watch.sample = Some((now, done));
            }
            _ => {}
        }
        (now.saturating_duration_since(watch.moved_at), watch.rate)
    }
}

fn stall_after(limit: u64, leases: usize) -> Duration {
    match limit {
        0 => STALL,
        limit => STALL.max(
            Duration::try_from_secs_f64(
                4.0 * leases as f64 * Throttle::quantum_for(limit) as f64 / limit as f64,
            )
            .unwrap_or(Duration::MAX),
        ),
    }
}

impl Plan {
    pub(super) fn rates(&self, state: &State, now: Instant) -> Vec<Option<f64>> {
        let mut live = vec![(0.0, 0u32); state.endpoints.len()];
        for (&piece, lease) in state.leases.iter().filter(|(_, l)| l.is_mature(now)) {
            let entry = &mut live[state.sources[lease.source].endpoint];
            entry.0 += lease.rate(self.written(piece), now);
            entry.1 += 1;
        }
        live.into_iter()
            .zip(&state.endpoints)
            .map(|((sum, count), endpoint)| match count {
                0 => Some(endpoint.rate).filter(|&rate| rate > 0.0),
                count => Some(sum / f64::from(count)),
            })
            .collect()
    }

    fn has_room(&self, state: &State, endpoint: usize, booked: usize) -> bool {
        !state.endpoints[endpoint].is_failing() && booked < self.per_server
    }

    pub(super) fn rebalance(&self) {
        if !self.can_rebalance {
            return;
        }
        let mut state = self.state();
        if state.is_endgame {
            self.reclaim_slowest(&mut state);
        } else {
            self.shed_slow_connection(&state);
        }
    }

    fn shed_slow_connection(&self, state: &State) {
        let now = Instant::now();
        let rates = self.rates(state, now);
        if rates.iter().flatten().count() < 2 {
            return;
        }
        let best = rates
            .iter()
            .enumerate()
            .filter(|(i, _)| self.has_room(state, *i, state.endpoints[*i].active))
            .filter_map(|(_, rate)| *rate)
            .fold(0.0, f64::max);
        let rate_sum: f64 = rates.iter().flatten().sum();
        let total: usize = state.endpoints.iter().map(|e| e.active).sum();
        if best <= 0.0 || rate_sum <= 0.0 {
            return;
        }
        let holds_too_many = |endpoint: usize| {
            rates[endpoint].is_some_and(|rate| {
                let share = (total as f64 * rate / rate_sum).ceil().max(1.0) as usize;
                rate * 2.0 < best && state.endpoints[endpoint].active > share
            })
        };
        let victim = state
            .leases
            .iter()
            .filter(|(_, lease)| {
                lease.is_mature(now) && holds_too_many(state.sources[lease.source].endpoint)
            })
            .map(|(&piece, lease)| (piece, lease, lease.rate(self.written(piece), now)))
            .min_by(|a, b| a.2.total_cmp(&b.2));
        if let Some((piece, lease, _)) = victim {
            tracing::info!(
                "Moving piece {piece} off a slow mirror ({})",
                state.endpoints[state.sources[lease.source].endpoint].key
            );
            lease.stop.cancel();
        }
    }

    fn reclaim_slowest(&self, state: &mut State) {
        let now = Instant::now();
        let rates = self.rates(state, now);
        let mut booked: Vec<usize> = state.endpoints.iter().map(|e| e.active).collect();
        let mut taken = Vec::new();
        for (&piece, lease) in &state.leases {
            let written = self.written(piece);
            let remaining = lease.remaining(written);
            if !lease.is_mature(now) || remaining <= 0.0 {
                continue;
            }
            let victim = state.sources[lease.source].endpoint;
            let other = (0..rates.len())
                .filter(|&i| i != victim && self.has_room(state, i, booked[i]))
                .filter_map(|i| rates[i].map(|rate| (i, rate)))
                .max_by(|a, b| a.1.total_cmp(&b.1));
            let Some((other, rate)) = other else {
                continue;
            };
            let here = remaining / lease.rate(written, now).max(1.0);
            let there = remaining / rate.max(f64::MIN_POSITIVE) + RECONNECT_SECS;
            let key = (piece, lease.source);
            if rate > 0.0 && here > there * 2.0 && !state.reclaimed.contains_key(&key) {
                tracing::info!("Reclaiming piece {piece} from a slow mirror");
                lease.stop.cancel();
                taken.push(key);
                // A piece sent back to the slow mirror could not be reclaimed again
                booked[other] += 1;
            }
        }
        state
            .reclaimed
            .extend(taken.into_iter().map(|key| (key, None)));
    }

    pub(super) fn lagging(&self, limit: u64, now: Instant) -> Vec<Lagging> {
        let mut state = self.state();
        let state = &mut *state;
        let typical = state.endpoints.first().map_or(0.0, |e| e.rate);
        // Under a limit every connection waits its turn, which must not look like a stall
        let stall_after = stall_after(limit, state.leases.len());
        let has_idle = state.is_endgame && state.waiting > 0;
        let mut found = Vec::new();
        for (&piece, lease) in &mut state.leases {
            let written = self.written(piece);
            let (silent, recent) = lease.observe(written, now);
            let remaining = lease.remaining(written);
            if !has_idle || !lease.is_mature(now) || remaining <= 0.0 {
                continue;
            }
            // The limiter sets the rates under a limit, so they say nothing about the connection
            let crawls = limit == 0
                && typical > 0.0
                && recent.is_some_and(|rate| {
                    let fresh = remaining / typical + RECONNECT_SECS;
                    rate * 4.0 < typical && remaining / rate.max(1.0) > fresh * 2.0
                });
            let key = (piece, lease.source);
            let is_due = state
                .reclaimed
                .get(&key)
                .is_none_or(|again| again.is_some_and(|at| now >= at));
            if (silent >= stall_after || crawls) && is_due {
                state.reclaimed.insert(key, None);
                found.push(Lagging {
                    piece,
                    source: lease.source,
                    started: lease.started,
                });
            }
        }
        found
    }

    pub(super) fn stop_lease(&self, lagging: &Lagging) {
        let state = self.state();
        let lease = state.leases.get(&lagging.piece);
        if let Some(lease) = lease.filter(|lease| lease.started == lagging.started) {
            tracing::info!(
                "Reclaiming piece {} from a lagging connection",
                lagging.piece
            );
            lease.stop.cancel();
        }
    }

    pub(super) fn recheck_later(&self, lagging: &Lagging) {
        let key = (lagging.piece, lagging.source);
        let later = Instant::now() + RECHECK;
        self.state().reclaimed.insert(key, Some(later));
    }
}

#[cfg(test)]
mod tests;
