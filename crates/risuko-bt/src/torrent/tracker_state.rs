use super::*;

pub(super) fn clamp_tracker_interval(
    interval: Duration,
    min_interval: Option<Duration>,
) -> Duration {
    let floor = min_interval.map_or(TRACKER_MIN_INTERVAL, |min| {
        min.clamp(TRACKER_MIN_INTERVAL, TRACKER_MAX_INTERVAL)
    });
    interval.clamp(floor, TRACKER_MAX_INTERVAL)
}

pub(super) fn tracker_retry_delay(consecutive_failures: u32) -> Duration {
    const BACKOFF_SECS: [u64; 9] = [15, 30, 60, 120, 300, 600, 1200, 2400, 3600];
    let idx = consecutive_failures.saturating_sub(1) as usize;
    Duration::from_secs(BACKOFF_SECS[idx.min(BACKOFF_SECS.len() - 1)])
}

pub(super) fn announce_event(entry: &TrackerUrlState, finished: bool) -> AnnounceEvent {
    if !entry.started_sent {
        AnnounceEvent::Started
    } else if finished && !entry.completed_sent {
        AnnounceEvent::Completed
    } else {
        AnnounceEvent::None
    }
}

#[derive(Clone)]
pub(super) struct TrackerUrlState {
    pub(super) url: String,
    pub(super) next_at: Instant,
    pub(super) min_next_at: Instant,
    pub(super) failures: u32,
    pub(super) started_sent: bool,
    pub(super) completed_sent: bool,
    pub(super) disabled: bool,
    pub(super) tracker_id: Option<Vec<u8>>,
    pub(super) seeders: Option<u32>,
    pub(super) leechers: Option<u32>,
}

impl TrackerUrlState {
    pub(super) fn is_working(&self) -> bool {
        self.started_sent && self.failures == 0
    }

    pub(super) fn record_success(
        &mut self,
        event: AnnounceEvent,
        finished_at_send: bool,
        finished_now: bool,
        resp: &AnnounceResponse,
        now: Instant,
    ) {
        self.failures = 0;
        if event == AnnounceEvent::Started {
            self.started_sent = true;
            self.completed_sent |= finished_at_send;
        } else if event == AnnounceEvent::Completed {
            self.completed_sent = true;
        }
        self.min_next_at = now
            + resp
                .min_interval
                .map_or(Duration::ZERO, |min| min.min(TRACKER_MAX_INTERVAL));
        self.next_at = if finished_now && !self.completed_sent {
            now
        } else {
            now + clamp_tracker_interval(resp.interval, resp.min_interval)
        };
        if let Some(id) = &resp.tracker_id {
            self.tracker_id = Some(id.clone());
        }
        self.seeders = resp.seeders;
        self.leechers = resp.leechers;
    }

    pub(super) fn record_failure(
        &mut self,
        error: &TrackerError,
        now: Instant,
        starved: bool,
    ) -> Option<Duration> {
        self.failures = self.failures.saturating_add(1);
        let backoff = tracker_retry_delay(self.failures);
        let delay = match error {
            TrackerError::UnsupportedScheme(_)
            | TrackerError::Rejected {
                retry_in: Some(RetryIn::Never),
                ..
            } => {
                self.disabled = true;
                return None;
            }
            TrackerError::Rejected {
                retry_in: Some(RetryIn::After(wait)),
                ..
            } => {
                self.min_next_at = self.min_next_at.max(now + *wait);
                backoff.max(*wait)
            }
            TrackerError::Io(_) | TrackerError::Timeout | TrackerError::Http(_) => {
                // A tracker that answers with a status may be throttling us
                let answered =
                    matches!(error, TrackerError::Http(e) if e.starts_with("HTTP status "));
                let hurry =
                    starved && !answered && self.failures <= u32::from(STARVED_FAILURE_LIMIT);
                backoff.min(if hurry {
                    STARVED_TRACKER_RETRY_MAX
                } else {
                    TRACKER_TRANSPORT_RETRY_MAX
                })
            }
            _ => backoff,
        };
        self.next_at = now + delay;
        Some(delay)
    }
}

#[derive(Clone)]
pub(super) struct TrackerRunState {
    pub(super) tiers: Vec<Vec<TrackerUrlState>>,
    pub(super) last_successful_tier: Option<usize>,
    pub(super) starved: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum TrackerPick {
    Due { tier: usize, index: usize },
    Idle(Option<Instant>),
}

impl TrackerRunState {
    pub(super) fn pick(&self, now: Instant) -> TrackerPick {
        // BEP 27 allows switching trackers only when the current one fails
        let current = self.last_successful_tier.filter(|&tier| {
            self.tiers
                .get(tier)
                .is_some_and(|urls| urls.iter().any(TrackerUrlState::is_working))
        });
        let mut earliest: Option<Instant> = None;
        for (tier, urls) in self.tiers.iter().enumerate().skip(current.unwrap_or(0)) {
            for (index, entry) in urls.iter().enumerate() {
                if entry.disabled {
                    continue;
                }
                if entry.next_at <= now {
                    return TrackerPick::Due { tier, index };
                }
                earliest = Some(earliest.map_or(entry.next_at, |at| at.min(entry.next_at)));
                if entry.is_working() {
                    return TrackerPick::Idle(earliest);
                }
            }
        }
        TrackerPick::Idle(earliest)
    }

    #[expect(clippy::too_many_arguments, reason = "each argument is separate state")]
    pub(super) fn settle_tier_success(
        &mut self,
        tier: usize,
        url: &str,
        event: AnnounceEvent,
        finished_at_send: bool,
        finished_now: bool,
        resp: &AnnounceResponse,
        now: Instant,
    ) -> bool {
        if let Some(urls) = self.tiers.get_mut(tier) {
            if let Some(index) = urls.iter().position(|entry| entry.url == url) {
                let mut entry = urls.remove(index);
                entry.record_success(event, finished_at_send, finished_now, resp, now);
                urls.insert(0, entry);
            }
        }
        self.last_successful_tier
            .replace(tier)
            .is_some_and(|previous| previous != tier)
    }

    pub(super) fn settle_tier_failure(
        &mut self,
        tier: usize,
        url: &str,
        error: &TrackerError,
        now: Instant,
    ) -> Option<Duration> {
        self.tiers
            .get_mut(tier)?
            .iter_mut()
            .find(|entry| entry.url == url)?
            .record_failure(error, now, self.starved)
    }
}

pub(super) struct TrackerLifecycle {
    pub(super) by_info_hash: HashMap<Id20, TrackerRunState>,
    pub(super) wake: watch::Sender<u64>,
    pub(super) appended: Vec<Vec<String>>,
    pub(super) stopping: Option<watch::Receiver<()>>,
}

impl Default for TrackerLifecycle {
    fn default() -> Self {
        Self {
            by_info_hash: HashMap::new(),
            wake: watch::channel(0).0,
            appended: Vec::new(),
            stopping: None,
        }
    }
}

impl TrackerLifecycle {
    pub(super) fn subscribe(&self) -> watch::Receiver<u64> {
        self.wake.subscribe()
    }

    pub(super) fn begin_stop(&mut self) -> watch::Sender<()> {
        let (done_tx, done_rx) = watch::channel(());
        self.stopping = Some(done_rx);
        done_tx
    }

    pub(super) fn pending_stop(&self) -> Option<watch::Receiver<()>> {
        self.stopping.clone()
    }

    pub(super) fn announce_now(&mut self, completion: bool) {
        let now = Instant::now();
        for state in self.by_info_hash.values_mut() {
            for entry in state.tiers.iter_mut().flatten() {
                if entry.is_working()
                    && entry.next_at > now
                    && (!completion || !entry.completed_sent)
                {
                    let earliest = if completion {
                        now
                    } else {
                        now.max(entry.min_next_at)
                    };
                    entry.next_at = entry.next_at.min(earliest);
                }
            }
        }
        self.wake.send_modify(|n| *n = n.wrapping_add(1));
    }

    pub(super) fn retry_failed_now(&mut self) {
        let now = Instant::now();
        for state in self.by_info_hash.values_mut() {
            for entry in state.tiers.iter_mut().flatten() {
                if !entry.disabled && entry.failures > 0 {
                    entry.next_at = entry.next_at.min(now.max(entry.min_next_at));
                }
            }
        }
        self.wake.send_modify(|n| *n = n.wrapping_add(1));
    }

    pub(super) fn advance(&mut self, slept: Duration, delay: Duration) {
        let now = Instant::now();
        let sooner = |at: Instant| now + at.saturating_duration_since(now).saturating_sub(slept);
        for state in self.by_info_hash.values_mut() {
            for entry in state.tiers.iter_mut().flatten() {
                if !entry.disabled {
                    entry.min_next_at = sooner(entry.min_next_at);
                    let due = sooner(entry.next_at)
                        .max(now + delay)
                        .max(entry.min_next_at);
                    entry.next_at = entry.next_at.min(due);
                }
            }
        }
        self.wake.send_modify(|n| *n = n.wrapping_add(1));
    }

    pub(super) fn swarm_counts(&self) -> (Option<u32>, Option<u32>) {
        self.by_info_hash
            .values()
            .flat_map(|state| state.tiers.iter().flatten())
            .fold((None, None), |(seeders, leechers), entry| {
                (seeders.max(entry.seeders), leechers.max(entry.leechers))
            })
    }

    pub(super) fn run_state(
        &mut self,
        info_hash: Id20,
        tiers: &[Vec<String>],
    ) -> &mut TrackerRunState {
        let appended = &self.appended;
        self.by_info_hash.entry(info_hash).or_insert_with(|| {
            let now = Instant::now();
            let late = appended.iter().filter(|tier| !tiers.contains(tier));
            TrackerRunState {
                tiers: tiers
                    .iter()
                    .chain(late)
                    .map(|tier| tracker_url_states(tier, now))
                    .collect(),
                last_successful_tier: None,
                starved: false,
            }
        })
    }

    pub(super) fn append_tier(&mut self, urls: &[String]) {
        if urls.is_empty() {
            return;
        }
        let now = Instant::now();
        self.appended.push(urls.to_vec());
        for state in self.by_info_hash.values_mut() {
            state.tiers.push(tracker_url_states(urls, now));
        }
        self.wake.send_modify(|n| *n = n.wrapping_add(1));
    }
}

pub(super) fn tracker_url_states(urls: &[String], next_at: Instant) -> Vec<TrackerUrlState> {
    urls.iter()
        .map(|url| TrackerUrlState {
            url: url.clone(),
            next_at,
            min_next_at: next_at,
            failures: 0,
            started_sent: false,
            completed_sent: false,
            disabled: false,
            tracker_id: None,
            seeders: None,
            leechers: None,
        })
        .collect()
}
