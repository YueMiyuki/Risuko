use super::*;

#[derive(Clone, Copy)]
pub(super) struct ChunkRange {
    pub(super) start: u64,
    pub(super) end: u64,
}

impl ChunkRange {
    pub(super) fn new(start: u64, end: u64) -> Self {
        debug_assert!(end >= start);
        Self { start, end }
    }

    pub(super) fn to_range_header_value(self) -> String {
        format!("bytes={}-{}", self.start, self.end)
    }
}

pub(super) fn multi_chunk_eligible(
    probe: &ProbeResult,
    resume_multi: bool,
    min_split_size: u64,
) -> bool {
    probe.range_supported
        && (1..=MAX_MULTI_CHUNK_LENGTH).contains(&probe.content_length)
        && (resume_multi || probe.content_length / min_split_size >= 2)
}

pub(super) fn choose_piece_size(content_length: u64, workers: usize) -> u64 {
    let target = content_length / (workers.max(1) as u64).saturating_mul(4);
    (target / PIECE_SIZE * PIECE_SIZE).clamp(PIECE_SIZE, MAX_PIECE_SIZE)
}

const PIECE_FREE: u8 = 0;
const PIECE_INFLIGHT: u8 = 1;
const PIECE_DONE: u8 = 2;

pub(super) struct Piece {
    pub(super) offset: u64,
    pub(super) length: u32,
    pub(super) completed: Arc<AtomicU32>,
    state: AtomicU8,
}

pub(super) struct PieceQueue {
    pub(super) pieces: Vec<Piece>,
    pub(super) piece_size: u64,
    next_hint: AtomicUsize,
    free_count: AtomicUsize,
    inflight_count: AtomicUsize,
    done_count: AtomicUsize,
    changed: tokio::sync::Notify,
}

impl PieceQueue {
    #[cfg(test)]
    pub(super) fn new(content_length: u64) -> Self {
        Self::with_piece_size(content_length, PIECE_SIZE)
    }

    pub(super) fn with_piece_size(content_length: u64, piece_size: u64) -> Self {
        debug_assert!(content_length > 0);
        let n = content_length.div_ceil(piece_size) as usize;
        let mut pieces = Vec::with_capacity(n);
        for i in 0..n {
            let offset = i as u64 * piece_size;
            let length = std::cmp::min(piece_size, content_length - offset) as u32;
            pieces.push(Piece {
                offset,
                length,
                completed: Arc::new(AtomicU32::new(0)),
                state: AtomicU8::new(PIECE_FREE),
            });
        }
        Self {
            pieces,
            piece_size,
            next_hint: AtomicUsize::new(0),
            free_count: AtomicUsize::new(n),
            inflight_count: AtomicUsize::new(0),
            done_count: AtomicUsize::new(0),
            changed: tokio::sync::Notify::new(),
        }
    }

    pub(super) fn claim_next(&self) -> Option<usize> {
        let n = self.pieces.len();
        if n == 0 || self.free_count.load(Ordering::Acquire) == 0 {
            return None;
        }
        let start = self.next_hint.load(Ordering::Relaxed) % n;
        for di in 0..n {
            let i = (start + di) % n;
            let p = &self.pieces[i];
            if p.state
                .compare_exchange(
                    PIECE_FREE,
                    PIECE_INFLIGHT,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                self.free_count.fetch_sub(1, Ordering::AcqRel);
                self.inflight_count.fetch_add(1, Ordering::AcqRel);
                self.next_hint.store(i + 1, Ordering::Relaxed);
                return Some(i);
            }
        }
        None
    }

    fn transition_state(&self, idx: usize, next: u8) {
        let prev = self.pieces[idx].state.swap(next, Ordering::AcqRel);
        if prev == next {
            return;
        }
        match prev {
            PIECE_FREE => {
                self.free_count.fetch_sub(1, Ordering::AcqRel);
            }
            PIECE_INFLIGHT => {
                self.inflight_count.fetch_sub(1, Ordering::AcqRel);
            }
            PIECE_DONE => {
                self.done_count.fetch_sub(1, Ordering::AcqRel);
            }
            _ => {}
        }
        match next {
            PIECE_FREE => {
                self.free_count.fetch_add(1, Ordering::AcqRel);
            }
            PIECE_INFLIGHT => {
                self.inflight_count.fetch_add(1, Ordering::AcqRel);
            }
            PIECE_DONE => {
                self.done_count.fetch_add(1, Ordering::AcqRel);
            }
            _ => {}
        }
    }

    pub(super) fn release(&self, idx: usize) {
        self.transition_state(idx, PIECE_FREE);
        let cur = self.next_hint.load(Ordering::Relaxed);
        if idx < cur {
            self.next_hint.store(idx, Ordering::Relaxed);
        }
        self.changed.notify_waiters();
    }

    pub(super) fn has_inflight(&self) -> bool {
        self.inflight_count.load(Ordering::Acquire) > 0
    }

    fn has_free(&self) -> bool {
        self.free_count.load(Ordering::Acquire) > 0
    }

    pub(super) fn complete(&self, idx: usize) {
        self.transition_state(idx, PIECE_DONE);
        self.changed.notify_waiters();
    }

    pub(super) async fn wait_for_change(&self) {
        let changed = self.changed.notified();
        tokio::pin!(changed);
        // Register before re-checking so a release in between is not missed
        changed.as_mut().enable();
        if self.has_inflight() && !self.has_free() {
            changed.await;
        }
    }

    pub(super) fn is_finished(&self) -> bool {
        self.done_count.load(Ordering::Acquire) == self.pieces.len()
    }

    pub(super) async fn wait_until_finished(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.is_finished() {
                return;
            }
            changed.await;
        }
    }
}

fn endpoint_key(uri: &str) -> String {
    match url::Url::parse(uri) {
        Ok(u) => {
            let host = u.host_str().unwrap_or("").to_ascii_lowercase();
            match u.port_or_known_default() {
                Some(p) => format!("{host}:{p}"),
                None if host.is_empty() => uri.to_string(),
                None => host,
            }
        }
        Err(_) => uri.to_string(),
    }
}

pub(super) struct PieceLease {
    pub(super) mirror: usize,
    pub(super) started: std::time::Instant,
    pub(super) start_completed: u32,
    pub(super) length: u32,
    pub(super) completed: Arc<AtomicU32>,
    pub(super) stop: CancellationToken,
    pub(super) watch: Option<LeaseWatch>,
}

pub(super) struct LaggingLease {
    pub(super) piece: usize,
    pub(super) mirror: usize,
    started: std::time::Instant,
}

pub(super) struct LeaseWatch {
    seen: u32,
    moved_at: std::time::Instant,
    sample: Option<(std::time::Instant, u32)>,
    rate: Option<f64>,
}

impl PieceLease {
    fn mature(&self, now: std::time::Instant) -> bool {
        !self.stop.is_cancelled() && now.duration_since(self.started) >= RECLAIM_MIN_AGE
    }

    fn rate(&self, now: std::time::Instant) -> f64 {
        let done = self
            .completed
            .load(Ordering::Relaxed)
            .saturating_sub(self.start_completed);
        f64::from(done) / now.duration_since(self.started).as_secs_f64().max(0.001)
    }

    fn remaining(&self) -> f64 {
        f64::from(
            self.length
                .saturating_sub(self.completed.load(Ordering::Relaxed)),
        )
    }

    fn observe(&mut self, now: std::time::Instant) -> (std::time::Duration, Option<f64>) {
        let done = self.completed.load(Ordering::Relaxed);
        let watch = self.watch.get_or_insert(LeaseWatch {
            seen: self.start_completed,
            moved_at: self.started,
            sample: None,
            rate: None,
        });
        if done != watch.seen {
            watch.seen = done;
            watch.moved_at = now;
        }
        match watch.sample {
            None if done > self.start_completed => watch.sample = Some((now, done)),
            Some((at, bytes)) if now.saturating_duration_since(at) >= RECLAIM_RATE_WINDOW => {
                let secs = now.saturating_duration_since(at).as_secs_f64();
                watch.rate = Some(f64::from(done.saturating_sub(bytes)) / secs);
                watch.sample = Some((now, done));
            }
            _ => {}
        }
        (now.saturating_duration_since(watch.moved_at), watch.rate)
    }
}

pub(super) struct MirrorPool {
    uris: Vec<String>,
    pub(super) keys: Vec<String>,
    strategy: super::uri_selector::Strategy,
    pub(super) stats: risuko_util::sync::Mutex<super::uri_selector::ServerStats>,
    active: risuko_util::sync::Mutex<std::collections::HashMap<String, usize>>,
    max_conn_per_server: usize,
    resolved: risuko_util::sync::Mutex<Vec<Option<String>>>,
    pub(super) changed: AtomicBool,
    pub(super) rebalance: bool,
    pub(super) endgame: AtomicBool,
    leases: risuko_util::sync::Mutex<std::collections::HashMap<usize, PieceLease>>,
    settled: Vec<AtomicU64>,
    pub(super) idle: AtomicUsize,
    reclaimed: risuko_util::sync::Mutex<
        std::collections::HashMap<(usize, usize), Option<std::time::Instant>>,
    >,
    pub(super) throttle: Throttle,
}

impl MirrorPool {
    pub(super) fn new(
        uris: Vec<String>,
        strategy: super::uri_selector::Strategy,
        max_conn_per_server: usize,
        probed: Option<(String, String)>,
    ) -> Self {
        let keys: Vec<String> = uris.iter().map(|u| endpoint_key(u)).collect();
        let rebalance = strategy != super::uri_selector::Strategy::Inorder
            && keys.iter().collect::<std::collections::HashSet<_>>().len() > 1;
        let resolved = uris
            .iter()
            .map(|u| match &probed {
                Some((orig, fin)) if orig == u && fin != u && is_http_scheme(fin) => {
                    Some(fin.clone())
                }
                _ => None,
            })
            .collect();
        let settled = uris.iter().map(|_| AtomicU64::new(0)).collect();
        Self {
            resolved: risuko_util::sync::Mutex::new(resolved),
            changed: AtomicBool::new(false),
            uris,
            keys,
            strategy,
            stats: risuko_util::sync::Mutex::new(super::uri_selector::ServerStats::default()),
            active: risuko_util::sync::Mutex::new(std::collections::HashMap::new()),
            max_conn_per_server: max_conn_per_server.max(1),
            rebalance,
            endgame: AtomicBool::new(false),
            leases: risuko_util::sync::Mutex::new(std::collections::HashMap::new()),
            settled,
            idle: AtomicUsize::new(0),
            reclaimed: risuko_util::sync::Mutex::new(std::collections::HashMap::new()),
            throttle: Throttle::unlimited(),
        }
    }

    pub(super) fn distinct_endpoints(&self) -> usize {
        let mut s = std::collections::HashSet::new();
        for k in &self.keys {
            s.insert(k.as_str());
        }
        s.len().max(1)
    }

    pub(super) fn has_live(&self) -> bool {
        !self.uris.is_empty()
    }

    pub(super) fn acquire(&self) -> Option<(usize, String)> {
        let stats = self.stats.lock();
        let mut active = self.active.lock();
        let all_blacklisted = self.keys.iter().all(|k| stats.is_blacklisted(k));
        let eligible: Vec<usize> = (0..self.uris.len())
            .filter(|&i| {
                let k = &self.keys[i];
                let at_cap = active.get(k).copied().unwrap_or(0) >= self.max_conn_per_server;
                let blacklisted = !all_blacklisted && stats.is_blacklisted(k);
                !at_cap && !blacklisted
            })
            .collect();
        let chosen = *eligible.first()?;
        let active_of = |i: usize| active.get(&self.keys[i]).copied().unwrap_or(0);
        let ema_of = |i: usize| stats.get(&self.keys[i]).map(|s| s.ema_bps).unwrap_or(0.0);
        let chosen = if self.rebalance {
            let rates = self.rates(&stats, &self.leases.lock(), std::time::Instant::now());
            let by_rate = |a: &usize, b: &usize| {
                rates[*a]
                    .unwrap_or(0.0)
                    .partial_cmp(&rates[*b].unwrap_or(0.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(b.cmp(a))
            };
            let fastest = eligible
                .iter()
                .copied()
                .filter(|&i| rates[i].is_some())
                .max_by(by_rate);
            match fastest {
                Some(i) if self.endgame.load(Ordering::Acquire) => i,
                _ => {
                    let known_max = rates.iter().flatten().copied().fold(0.0, f64::max);
                    let fallback = if known_max > 0.0 { known_max } else { 1.0 };
                    let load = |i: usize| {
                        (active_of(i) + 1) as f64 / rates[i].unwrap_or(fallback).max(1.0)
                    };
                    *eligible
                        .iter()
                        .min_by(|&&a, &&b| {
                            load(a)
                                .partial_cmp(&load(b))
                                .unwrap_or(std::cmp::Ordering::Equal)
                                .then(a.cmp(&b))
                        })
                        .unwrap_or(&chosen)
                }
            }
        } else {
            match self.strategy {
                super::uri_selector::Strategy::Inorder => eligible[0],
                super::uri_selector::Strategy::Adaptive => *eligible
                    .iter()
                    .min_by(|&&a, &&b| {
                        active_of(a).cmp(&active_of(b)).then(
                            ema_of(b)
                                .partial_cmp(&ema_of(a))
                                .unwrap_or(std::cmp::Ordering::Equal),
                        )
                    })
                    .unwrap_or(&chosen),
                super::uri_selector::Strategy::Feedback => *eligible
                    .iter()
                    .min_by_key(|&&i| (active_of(i), i))
                    .unwrap_or(&chosen),
            }
        };
        let key = self.keys[chosen].clone();
        *active.entry(key.clone()).or_insert(0) += 1;
        Some((chosen, key))
    }

    pub(super) fn target(&self, idx: usize, base: &HeaderMap) -> (String, HeaderMap, bool) {
        let cached = self.resolved.lock().get(idx).cloned().flatten();
        match cached {
            Some(url) => {
                let headers = if same_origin(&self.uris[idx], &url) {
                    base.clone()
                } else {
                    cross_origin_headers(base)
                };
                (url, headers, true)
            }
            None => (self.uris[idx].clone(), base.clone(), false),
        }
    }

    pub(super) fn record_resolved(&self, idx: usize, final_url: &str) {
        if final_url != self.uris[idx] && is_http_scheme(final_url) {
            if let Some(slot) = self.resolved.lock().get_mut(idx) {
                *slot = Some(final_url.to_string());
            }
        }
    }

    pub(super) fn forget_resolved(&self, idx: usize) {
        if let Some(slot) = self.resolved.lock().get_mut(idx) {
            *slot = None;
        }
    }

    pub(super) fn release(&self, key: &str) {
        let mut active = self.active.lock();
        if let Some(c) = active.get_mut(key) {
            *c = c.saturating_sub(1);
        }
    }
    pub(super) fn record_success(&self, key: &str, bytes: u64, secs: f64) {
        self.stats.lock().record_success(key, bytes, secs);
    }
    pub(super) fn record_failure(&self, key: &str) {
        self.stats.lock().record_failure(key);
    }

    // Back off longer only once every endpoint is failing, so no other mirror is kept waiting
    pub(super) fn retry_delay(&self, error: &str, retry_count: u32) -> std::time::Duration {
        let stats = self.stats.lock();
        let all_failing = self
            .keys
            .iter()
            .all(|k| stats.get(k).is_some_and(|s| s.fail_count > 0));
        if all_failing && error.starts_with("HTTP request failed") {
            reconnect_delay(retry_count)
        } else {
            std::time::Duration::from_secs(u64::from(retry_count))
        }
    }

    pub(super) fn lease(&self, piece: usize, lease: PieceLease) {
        self.leases.lock().insert(piece, lease);
    }

    pub(super) fn end_lease(&self, piece: usize) {
        let mut leases = self.leases.lock();
        if let Some(lease) = leases.remove(&piece) {
            let done = lease
                .completed
                .load(Ordering::Relaxed)
                .saturating_sub(lease.start_completed);
            if let Some(settled) = self.settled.get(lease.mirror) {
                settled.fetch_add(u64::from(done), Ordering::Relaxed);
            }
        }
    }

    fn mirror_usage(&self) -> Vec<(u64, u32, bool)> {
        let stats = self.stats.lock();
        let leases = self.leases.lock();
        let mut usage: Vec<(u64, u32, bool)> = self
            .settled
            .iter()
            .zip(&self.keys)
            .map(|(settled, key)| {
                (
                    settled.load(Ordering::Relaxed),
                    0,
                    stats.is_blacklisted(key),
                )
            })
            .collect();
        for lease in leases.values() {
            if let Some(slot) = usage.get_mut(lease.mirror) {
                let done = lease
                    .completed
                    .load(Ordering::Relaxed)
                    .saturating_sub(lease.start_completed);
                slot.0 += u64::from(done);
                slot.1 += 1;
            }
        }
        usage
    }

    fn rates(
        &self,
        stats: &super::uri_selector::ServerStats,
        leases: &std::collections::HashMap<usize, PieceLease>,
        now: std::time::Instant,
    ) -> Vec<Option<f64>> {
        let mut live: std::collections::HashMap<&str, (f64, u32)> =
            std::collections::HashMap::new();
        for lease in leases.values().filter(|l| l.mature(now)) {
            let entry = live
                .entry(self.keys[lease.mirror].as_str())
                .or_insert((0.0, 0));
            entry.0 += lease.rate(now);
            entry.1 += 1;
        }
        self.keys
            .iter()
            .map(|k| match live.get(k.as_str()) {
                Some(&(sum, n)) => Some(sum / f64::from(n)),
                None => stats.get(k).map(|s| s.ema_bps).filter(|&r| r > 0.0),
            })
            .collect()
    }

    fn has_room(
        &self,
        key: &str,
        stats: &super::uri_selector::ServerStats,
        active: &std::collections::HashMap<String, usize>,
    ) -> bool {
        !stats.is_blacklisted(key)
            && active.get(key).copied().unwrap_or(0) < self.max_conn_per_server
    }

    pub(super) fn rebalance_tick(&self) -> bool {
        if !self.rebalance {
            return false;
        }
        if self.endgame.load(Ordering::Acquire) {
            self.reclaim_slowest()
        } else {
            self.shed_slow_connection()
        }
    }

    fn shed_slow_connection(&self) -> bool {
        let stats = self.stats.lock();
        let active = self.active.lock();
        let leases = self.leases.lock();
        let now = std::time::Instant::now();
        let rates = self.rates(&stats, &leases, now);
        let mut by_key: std::collections::HashMap<&str, f64> = std::collections::HashMap::new();
        for (i, rate) in rates.iter().enumerate() {
            if let Some(rate) = rate {
                by_key.insert(self.keys[i].as_str(), *rate);
            }
        }
        if by_key.len() < 2 {
            return false;
        }
        let best = by_key
            .iter()
            .filter(|(k, _)| self.has_room(k, &stats, &active))
            .map(|(_, &r)| r)
            .fold(0.0, f64::max);
        let rate_sum: f64 = by_key.values().sum();
        let total: usize = active.values().sum();
        if best <= 0.0 || rate_sum <= 0.0 {
            return false;
        }
        let over_share = |key: &str| {
            let Some(&rate) = by_key.get(key) else {
                return false;
            };
            let held = active.get(key).copied().unwrap_or(0);
            let share = (total as f64 * rate / rate_sum).ceil().max(1.0) as usize;
            rate * 2.0 < best && held > share
        };
        let victim = leases
            .iter()
            .filter(|(_, l)| l.mature(now) && over_share(&self.keys[l.mirror]))
            .min_by(|a, b| {
                a.1.rate(now)
                    .partial_cmp(&b.1.rate(now))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        let Some((piece, lease)) = victim else {
            return false;
        };
        tracing::info!(
            "Moving piece {piece} off slow mirror {}",
            self.keys[lease.mirror]
        );
        lease.stop.cancel();
        true
    }

    pub(super) fn lagging_leases(&self, now: std::time::Instant) -> Vec<LaggingLease> {
        let stats = self.stats.lock();
        let mut leases = self.leases.lock();
        let mut once = self.reclaimed.lock();
        let ema = self
            .keys
            .first()
            .and_then(|k| stats.get(k))
            .map_or(0.0, |s| s.ema_bps);
        let limit = tightest(
            self.throttle.global().limit_bps(),
            self.throttle.task().limit_bps(),
        );
        // Under a limit every connection waits its turn, which must not look like a stall
        let stall_after = reclaim_stall_after(limit, leases.len());
        let idle = self.endgame.load(Ordering::Acquire) && self.idle.load(Ordering::Acquire) > 0;
        let mut found = Vec::new();
        for (&piece, lease) in leases.iter_mut() {
            let (silent, recent) = lease.observe(now);
            let remaining = lease.remaining();
            if !idle || !lease.mature(now) || remaining <= 0.0 {
                continue;
            }
            // The limiter sets the rates under a limit, so they say nothing about the connection
            let lagging = limit == 0
                && ema > 0.0
                && recent.is_some_and(|rate| {
                    let eta_fresh = remaining / ema + RECLAIM_RECONNECT_SECS;
                    rate * 4.0 < ema && remaining / rate.max(1.0) > eta_fresh * 2.0
                });
            let key = (piece, lease.mirror);
            let due = once
                .get(&key)
                .is_none_or(|again| again.is_some_and(|at| now >= at));
            if (silent >= stall_after || lagging) && due {
                once.insert(key, None);
                found.push(LaggingLease {
                    piece,
                    mirror: lease.mirror,
                    started: lease.started,
                });
            }
        }
        found
    }

    pub(super) fn stop_lease(&self, lagging: &LaggingLease) {
        let leases = self.leases.lock();
        if let Some(lease) = leases
            .get(&lagging.piece)
            .filter(|lease| lease.started == lagging.started)
        {
            tracing::info!(
                "Reclaiming piece {} from a lagging connection",
                lagging.piece
            );
            lease.stop.cancel();
        }
    }

    pub(super) fn recheck_lease(&self, lagging: &LaggingLease) {
        let later = std::time::Instant::now() + RECLAIM_RECHECK;
        self.reclaimed
            .lock()
            .insert((lagging.piece, lagging.mirror), Some(later));
    }

    fn reclaim_slowest(&self) -> bool {
        let stats = self.stats.lock();
        let mut booked = self.active.lock().clone();
        let leases = self.leases.lock();
        let mut once = self.reclaimed.lock();
        let now = std::time::Instant::now();
        let rates = self.rates(&stats, &leases, now);
        let mut reclaimed = false;
        for (piece, lease) in leases.iter() {
            let remaining = lease.remaining();
            if !lease.mature(now) || remaining <= 0.0 {
                continue;
            }
            let victim_key = &self.keys[lease.mirror];
            let alt = (0..self.uris.len())
                .filter(|&i| {
                    let k = &self.keys[i];
                    k != victim_key && self.has_room(k, &stats, &booked)
                })
                .filter_map(|i| rates[i].map(|rate| (i, rate)))
                .max_by(|a, b| a.1.total_cmp(&b.1));
            let Some((alt, alt_rate)) = alt else {
                continue;
            };
            let eta_here = remaining / lease.rate(now).max(1.0);
            let eta_alt = remaining / alt_rate.max(f64::MIN_POSITIVE) + RECLAIM_RECONNECT_SECS;
            let key = (*piece, lease.mirror);
            if alt_rate > 0.0 && eta_here > eta_alt * 2.0 && !once.contains_key(&key) {
                once.insert(key, None);
                tracing::info!("Reclaiming piece {piece} from slow mirror {victim_key}");
                lease.stop.cancel();
                reclaimed = true;
                // A piece sent back to the slow mirror could not be reclaimed again
                *booked.entry(self.keys[alt].clone()).or_insert(0) += 1;
            }
        }
        reclaimed
    }
}

const MIRROR_SPEED_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);

#[derive(Default)]
pub struct MirrorTracker {
    pool: risuko_util::sync::Mutex<Option<Arc<MirrorPool>>>,
    last: risuko_util::sync::Mutex<Vec<MirrorStat>>,
    sample: risuko_util::sync::Mutex<Option<(std::time::Instant, Vec<u64>)>>,
}

pub(super) struct MirrorTrackerAttachment<'a>(&'a MirrorTracker);

impl Drop for MirrorTrackerAttachment<'_> {
    fn drop(&mut self) {
        self.0.detach();
    }
}

impl MirrorTracker {
    #[cfg(test)]
    pub(crate) fn with_stats(stats: Vec<MirrorStat>) -> Self {
        Self {
            last: risuko_util::sync::Mutex::new(stats),
            ..Self::default()
        }
    }

    pub(super) fn attach(&self, pool: Arc<MirrorPool>) -> MirrorTrackerAttachment<'_> {
        *self.sample.lock() = None;
        *self.pool.lock() = Some(pool);
        MirrorTrackerAttachment(self)
    }

    pub(super) fn clear(&self) {
        *self.pool.lock() = None;
        *self.sample.lock() = None;
        self.last.lock().clear();
    }

    fn detach(&self) {
        let mut stats = self.snapshot();
        for stat in &mut stats {
            stat.speed = 0;
            stat.connections = 0;
            if stat.state == MirrorState::Active {
                stat.state = MirrorState::Idle;
            }
        }
        *self.pool.lock() = None;
        *self.sample.lock() = None;
        *self.last.lock() = stats;
    }

    pub fn snapshot(&self) -> Vec<MirrorStat> {
        let Some(pool) = self.pool.lock().clone() else {
            return self.last.lock().clone();
        };
        let usage = pool.mirror_usage();
        let now = std::time::Instant::now();
        let mut last = self.last.lock();
        let mut sample = self.sample.lock();
        let speeds: Vec<u64> = match sample.as_ref() {
            Some((at, _)) if now.duration_since(*at) < MIRROR_SPEED_WINDOW => usage
                .iter()
                .enumerate()
                .map(|(i, _)| last.get(i).map(|s| s.speed).unwrap_or(0))
                .collect(),
            Some((at, prev)) if prev.len() == usage.len() => {
                let secs = now.duration_since(*at).as_secs_f64();
                let speeds = usage
                    .iter()
                    .zip(prev)
                    .map(|(u, p)| (u.0.saturating_sub(*p) as f64 / secs) as u64)
                    .collect();
                *sample = Some((now, usage.iter().map(|u| u.0).collect()));
                speeds
            }
            _ => {
                *sample = Some((now, usage.iter().map(|u| u.0).collect()));
                vec![0; usage.len()]
            }
        };
        let stats: Vec<MirrorStat> = pool
            .uris
            .iter()
            .zip(usage)
            .zip(speeds)
            .map(
                |((uri, (completed, connections, failing)), speed)| MirrorStat {
                    uri: uri.clone(),
                    completed,
                    speed,
                    connections,
                    state: if failing {
                        MirrorState::Failing
                    } else if connections > 0 {
                        MirrorState::Active
                    } else {
                        MirrorState::Idle
                    },
                },
            )
            .collect();
        *last = stats.clone();
        stats
    }
}

fn reclaim_stall_after(limit: u64, active_leases: usize) -> std::time::Duration {
    match limit {
        0 => RECLAIM_STALL,
        limit => RECLAIM_STALL.max(
            std::time::Duration::try_from_secs_f64(
                4.0 * active_leases as f64 * Throttle::quantum_for(limit) as f64 / limit as f64,
            )
            .unwrap_or(std::time::Duration::MAX),
        ),
    }
}

#[cfg(test)]
mod tests;
