use super::*;

pub fn split_tracker_list(raw: &str) -> impl Iterator<Item = &str> {
    raw.split([',', '\n', '\r'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
}

pub fn split_tracker_lists<I, S>(raw: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    normalize_tracker_urls(raw, &[])
}

pub(crate) fn normalize_tracker_urls<I, S>(incoming: I, existing: &[String]) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen: HashSet<String> = existing.iter().cloned().collect();
    let mut out = Vec::new();
    for raw in incoming {
        for part in split_tracker_list(raw.as_ref()) {
            if seen.insert(part.to_string()) {
                out.push(part.to_string());
            }
        }
    }
    out
}

fn shuffle_tier(urls: &mut [String]) {
    let mut rng = rand::rng();
    for i in (1..urls.len()).rev() {
        let j = (rand::RngExt::random::<u64>(&mut rng) as usize) % (i + 1);
        urls.swap(i, j);
    }
}

pub(crate) fn declared_tracker_tiers(meta: &TorrentMeta) -> Vec<Vec<String>> {
    if meta.announce_list.iter().any(|tier| !tier.is_empty()) {
        meta.announce_list.clone()
    } else {
        meta.announce
            .as_deref()
            .map(|raw| {
                split_tracker_list(raw)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .into_iter()
            .collect()
    }
}

fn collect_tracker_tiers(meta: &TorrentMeta) -> Vec<Vec<String>> {
    let source = declared_tracker_tiers(meta);

    let mut seen = HashSet::new();
    source
        .into_iter()
        .map(|tier| {
            let mut urls = tier
                .into_iter()
                .filter(|url| seen.insert(url.clone()))
                .collect::<Vec<_>>();
            shuffle_tier(&mut urls);
            urls
        })
        .filter(|tier: &Vec<String>| !tier.is_empty())
        .collect()
}

pub(super) fn collect_announce_tiers(meta: &TorrentMeta) -> (Vec<Vec<String>>, usize) {
    let mut tiers = collect_obfuscated_tiers(meta);
    let obfuscated = tiers.len();
    let mut plain = collect_tracker_tiers(meta);
    for tier in &mut plain {
        tier.retain(|url| !tiers.iter().flatten().any(|known| known == url));
    }
    tiers.extend(plain.into_iter().filter(|tier| !tier.is_empty()));
    (tiers, obfuscated)
}

pub(super) fn flatten_tracker_tiers(tiers: &[Vec<String>]) -> Vec<String> {
    let mut seen = HashSet::new();
    tiers
        .iter()
        .flatten()
        .filter(|url| seen.insert(url.as_str()))
        .cloned()
        .collect()
}

pub(super) fn collect_obfuscated_tiers(meta: &TorrentMeta) -> Vec<Vec<String>> {
    let mut seen = HashSet::new();
    meta.obfuscate_announce_list
        .iter()
        .map(|tier| {
            let mut urls: Vec<String> = tier
                .iter()
                .filter(|url| url.starts_with("http://") || url.starts_with("https://"))
                .filter(|url| seen.insert((*url).clone()))
                .cloned()
                .collect();
            shuffle_tier(&mut urls);
            urls
        })
        .filter(|tier| !tier.is_empty())
        .collect()
}

pub(super) type TierChangeTx = mpsc::Sender<oneshot::Sender<()>>;
type RankerFor = fn(Route, u16) -> PeerRanker;

pub(super) struct TrackerPollers {
    pub(super) shutdown_tx: watch::Sender<Option<bool>>,
    tasks: tokio::task::JoinSet<()>,
}

impl TrackerPollers {
    pub(super) fn idle() -> Self {
        Self {
            shutdown_tx: watch::channel(None).0,
            tasks: tokio::task::JoinSet::new(),
        }
    }

    pub(super) fn is_empty(&self) -> bool {
        self.tasks.is_empty()
    }

    pub(super) fn signal_shutdown(&self, announce_stopped: bool) {
        let _ = self.shutdown_tx.send(Some(announce_stopped));
    }

    pub(super) async fn shutdown(&mut self, announce_stopped: bool) {
        self.signal_shutdown(announce_stopped);
        self.join().await;
    }

    pub(super) async fn join(&mut self) {
        let deadline = tokio::time::Instant::now() + TRACKER_SHUTDOWN_GRACE;

        while !self.tasks.is_empty() {
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break;
            }
            match tokio::time::timeout(remaining, self.tasks.join_next()).await {
                Ok(Some(Ok(()))) => {}
                Ok(Some(Err(e))) if e.is_cancelled() => {}
                Ok(Some(Err(e))) => tracing::warn!("tracker task failed during stop: {e}"),
                Ok(None) => return,
                Err(_) => break,
            }
        }

        if !self.tasks.is_empty() {
            tracing::warn!(
                "tracker shutdown exceeded {:?}; aborting {} poller(s)",
                TRACKER_SHUTDOWN_GRACE,
                self.tasks.len()
            );
            self.tasks.abort_all();
            while let Some(result) = self.tasks.join_next().await {
                if let Err(e) = result {
                    if !e.is_cancelled() {
                        tracing::warn!("tracker task failed after abort: {e}");
                    }
                }
            }
        }
    }
}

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

#[allow(clippy::too_many_arguments)]
#[derive(Clone)]
pub(super) struct TrackerCtx {
    pub(super) tx: mpsc::Sender<PeerEnvelope>,
    pub(super) peer_id: Id20,
    pub(super) key: u32,
    pub(super) port: u16,
    pub(super) stats: Arc<Mutex<TorrentStats>>,
    pub(super) proxy: Option<risuko_http::ProxyConnector>,
    pub(super) lifecycle: Arc<Mutex<TrackerLifecycle>>,
    pub(super) tier_change_tx: Option<TierChangeTx>,
    pub(super) source_addr: Option<SocketAddr>,
    pub(super) generation: GenerationToken,
    pub(super) obfuscated_tiers: usize,
    pub(super) ranker_for: RankerFor,
}

impl TrackerCtx {
    fn request(
        &self,
        info_hash: Id20,
        event: AnnounceEvent,
        num_want: u32,
        obfuscate: bool,
        tracker_id: Option<Vec<u8>>,
    ) -> AnnounceRequest {
        let (uploaded, downloaded, left) = {
            let stats = self.stats.lock();
            (
                stats.uploaded_bytes,
                stats.session_downloaded,
                stats.left_bytes,
            )
        };
        AnnounceRequest {
            info_hash,
            peer_id: self.peer_id,
            key: self.key,
            port: self.port,
            uploaded,
            downloaded,
            left,
            event,
            num_want,
            obfuscate,
            tracker_id,
        }
    }

    async fn announce(
        &self,
        url: &str,
        req: &AnnounceRequest,
        timeout: Duration,
    ) -> Result<AnnounceResponse, TrackerError> {
        crate::tracker::announce_with_proxy_and_source(
            url,
            req,
            timeout,
            self.proxy.as_ref(),
            self.source_addr,
        )
        .await
    }

    fn starved(&self) -> bool {
        let stats = self.stats.lock();
        !stats.finished && stats.peers.is_empty()
    }

    async fn forward_peers(
        &self,
        shutdown: &mut watch::Receiver<Option<bool>>,
        url: &str,
        mut peers: Vec<SocketAddr>,
        generation: u64,
        mse_first: bool,
    ) -> bool {
        retain_tracker_peers(url, &mut peers);
        (self.ranker_for)(Route::of(self.proxy.as_ref()), self.port).order_batch(&mut peers);
        for addr in peers {
            let sent = tokio::select! {
                biased;
                _ = shutdown.changed() => return false,
                sent = self.tx.send(PeerEnvelope {
                    generation,
                    candidate: PeerCandidate { addr, source: PeerSource::Tracker },
                    mse_first,
                }) => sent,
            };
            if sent.is_err() {
                return false;
            }
        }
        true
    }
}

pub(super) fn retain_tracker_peers(url: &str, peers: &mut Vec<SocketAddr>) {
    peers.retain(|&peer| crate::tracker::tracker_may_supply(url, peer));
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
    tracker_id: Option<Vec<u8>>,
    seeders: Option<u32>,
    leechers: Option<u32>,
}

impl TrackerUrlState {
    fn is_working(&self) -> bool {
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

    fn record_failure(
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

    #[allow(clippy::too_many_arguments)]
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
    wake: watch::Sender<u64>,
    appended: Vec<Vec<String>>,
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

    fn pending_stop(&self) -> Option<watch::Receiver<()>> {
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

fn redacted_tracker_error(error: &TrackerError, url: &str) -> String {
    error
        .to_string()
        .replace(url, &crate::tracker::redacted_tracker_url(url))
}

fn log_announce_ok(shown: &str, event: AnnounceEvent, resp: &AnnounceResponse) {
    tracing::info!(target: "diag", "tracker ANNOUNCE ok url={shown} event={event:?} peers={} interval_s={}", resp.peers.len(), resp.interval.as_secs());
    if let Some(warning) = &resp.warning {
        tracing::info!(target: "diag", "tracker ANNOUNCE warning url={shown}: {warning:?}");
    }
}

fn publish_swarm_counts(lifecycle: &Mutex<TrackerLifecycle>, stats: &Mutex<TorrentStats>) {
    let (seeders, leechers) = lifecycle.lock().swarm_counts();
    let mut stats = stats.lock();
    stats.swarm_seeders = seeders;
    stats.swarm_leechers = leechers;
}

pub(super) async fn announce_stopped(ctx: &TrackerCtx, tiers: &[Vec<String>], info_hash: Id20) {
    let now = Instant::now();
    let finished = ctx.stats.lock().finished;
    let started = {
        let mut lifecycle = ctx.lifecycle.lock();
        let mut started = Vec::new();
        for (tier, urls) in lifecycle
            .run_state(info_hash, tiers)
            .tiers
            .iter_mut()
            .enumerate()
        {
            for entry in urls.iter_mut().filter(|entry| entry.started_sent) {
                started.push((
                    entry.url.clone(),
                    tier < ctx.obfuscated_tiers,
                    entry.tracker_id.clone(),
                    finished && !entry.completed_sent,
                ));
                entry.started_sent = false;
                if entry.failures == 0 {
                    entry.next_at = now;
                }
            }
        }
        started
    };
    let mut stops = tokio::task::JoinSet::new();
    for (url, obfuscate, tracker_id, owes_completed) in started {
        // A pause can arrive before the next tick has announced the completion
        let completed = owes_completed.then(|| {
            let event = AnnounceEvent::Completed;
            ctx.request(info_hash, event, 0, obfuscate, tracker_id.clone())
        });
        let stopped = ctx.request(info_hash, AnnounceEvent::Stopped, 0, obfuscate, tracker_id);
        let ctx = ctx.clone();
        stops.spawn(async move {
            let shown = crate::tracker::redacted_tracker_url(&url);
            if let Some(completed) = completed {
                // STOPPED still needs time for a lost datagram in each phase
                let timeout = Duration::from_millis(1500);
                if let Err(e) = ctx.announce(&url, &completed, timeout).await {
                    tracing::debug!(
                        "tracker COMPLETED failed url={shown}: {}",
                        redacted_tracker_error(&e, &url)
                    );
                }
            }
            match ctx
                .announce(&url, &stopped, crate::tracker::STOPPED_ANNOUNCE_TIMEOUT)
                .await
            {
                Ok(_) => tracing::debug!("tracker STOPPED ok url={shown}"),
                Err(e) => tracing::debug!(
                    "tracker STOPPED failed url={shown}: {}",
                    redacted_tracker_error(&e, &url)
                ),
            }
        });
    }
    while stops.join_next().await.is_some() {}
}

async fn run_tracker_tier_poller(
    ctx: &TrackerCtx,
    tiers: &[Vec<String>],
    info_hash: Id20,
    shutdown: &mut watch::Receiver<Option<bool>>,
) {
    let mut wake = ctx.lifecycle.lock().subscribe();

    loop {
        if shutdown.borrow().is_some() {
            break;
        }
        let picked = {
            let mut lifecycle = ctx.lifecycle.lock();
            let state = lifecycle.run_state(info_hash, tiers);
            if state.tiers.is_empty() {
                break;
            }
            match state.pick(Instant::now()) {
                TrackerPick::Due { tier, index } => Ok((tier, state.tiers[tier][index].clone())),
                TrackerPick::Idle(until) => Err(until),
            }
        };
        let (tier, selected) = match picked {
            Ok(picked) => picked,
            Err(until) => {
                let wait = until.map(|at| at.saturating_duration_since(Instant::now()));
                tokio::select! {
                    biased;
                    _ = shutdown.changed() => break,
                    _ = wake.changed() => {}
                    _ = async {
                        match wait {
                            Some(wait) => tokio::time::sleep(wait).await,
                            None => std::future::pending().await,
                        }
                    } => {}
                }
                continue;
            }
        };
        let obfuscate = tier < ctx.obfuscated_tiers;
        let shown = crate::tracker::redacted_tracker_url(&selected.url);

        let finished = ctx.stats.lock().finished;
        let event = announce_event(&selected, finished);
        let req = ctx.request(
            info_hash,
            event,
            200,
            obfuscate,
            selected.tracker_id.clone(),
        );
        let request_generation = ctx.generation.current();
        let result = tokio::select! {
            biased;
            _ = shutdown.changed() => break,
            result = ctx.announce(&selected.url, &req, TRACKER_ANNOUNCE_TIMEOUT) => result,
        };
        match result {
            Ok(resp) => {
                log_announce_ok(&shown, event, &resp);
                let finished_now = ctx.stats.lock().finished;
                let changed_tier = ctx
                    .lifecycle
                    .lock()
                    .run_state(info_hash, tiers)
                    .settle_tier_success(
                        tier,
                        &selected.url,
                        event,
                        finished,
                        finished_now,
                        &resp,
                        Instant::now(),
                    );
                publish_swarm_counts(&ctx.lifecycle, &ctx.stats);
                let request_generation = match (&ctx.tier_change_tx, changed_tier) {
                    (Some(tier_tx), true) => {
                        let (ack_tx, ack_rx) = oneshot::channel();
                        tokio::select! {
                            biased;
                            _ = shutdown.changed() => break,
                            _ = async {
                                if tier_tx.send(ack_tx).await.is_ok() {
                                    let _ = ack_rx.await;
                                }
                            } => {}
                        }
                        ctx.generation.current()
                    }
                    _ => request_generation,
                };
                if !ctx
                    .forward_peers(
                        shutdown,
                        &selected.url,
                        resp.peers,
                        request_generation,
                        obfuscate,
                    )
                    .await
                {
                    break;
                }
            }
            Err(e) => {
                let starved = ctx.starved();
                let retry = {
                    let mut lifecycle = ctx.lifecycle.lock();
                    let state = lifecycle.run_state(info_hash, tiers);
                    state.starved = starved;
                    state.settle_tier_failure(tier, &selected.url, &e, Instant::now())
                };
                tracing::info!(target: "diag", "tracker ANNOUNCE fail url={shown} event={event:?} retry_s={} err={}", retry.map_or_else(|| "never".to_string(), |delay| delay.as_secs().to_string()), redacted_tracker_error(&e, &selected.url));
            }
        }
    }
}

type TrackerAnnounceDone = (
    usize,
    usize,
    String,
    AnnounceEvent,
    Result<AnnounceResponse, TrackerError>,
    u64,
    bool,
);

async fn run_tracker_swarm_poller(
    ctx: &TrackerCtx,
    tiers: &[Vec<String>],
    info_hash: Id20,
    shutdown: &mut watch::Receiver<Option<bool>>,
) {
    let mut wake = ctx.lifecycle.lock().subscribe();
    let mut inflight: HashSet<(usize, usize)> = HashSet::new();
    let mut announces: tokio::task::JoinSet<TrackerAnnounceDone> = tokio::task::JoinSet::new();

    loop {
        if shutdown.borrow().is_some() {
            break;
        }
        let finished = ctx.stats.lock().finished;
        let mut next_due: Option<Instant> = None;
        {
            let now = Instant::now();
            let mut lifecycle = ctx.lifecycle.lock();
            let state = lifecycle.run_state(info_hash, tiers);
            let mut due = Vec::new();
            for (ti, tier) in state.tiers.iter().enumerate() {
                for (ui, entry) in tier.iter().enumerate() {
                    if entry.disabled || inflight.contains(&(ti, ui)) {
                        continue;
                    }
                    if entry.next_at > now {
                        next_due = Some(next_due.map_or(entry.next_at, |d| d.min(entry.next_at)));
                    } else {
                        due.push((entry.failures, ti, ui));
                    }
                }
            }
            // Retries must not take the slots ahead of trackers never tried
            due.sort_unstable();
            let free = TRACKER_MAX_CONCURRENT_ANNOUNCES.saturating_sub(inflight.len());
            for (_, ti, ui) in due.into_iter().take(free) {
                let entry = &state.tiers[ti][ui];
                let event = announce_event(entry, finished);
                let obfuscate = ti < ctx.obfuscated_tiers;
                let req = ctx.request(info_hash, event, 200, obfuscate, entry.tracker_id.clone());
                let url = entry.url.clone();
                let request_generation = ctx.generation.current();
                let ctx = ctx.clone();
                inflight.insert((ti, ui));
                announces.spawn(async move {
                    let result = ctx.announce(&url, &req, TRACKER_ANNOUNCE_TIMEOUT).await;
                    let shown = crate::tracker::redacted_tracker_url(&url);
                    match &result {
                        Ok(resp) => log_announce_ok(&shown, event, resp),
                        Err(e) => {
                            tracing::info!(target: "diag", "tracker ANNOUNCE fail url={shown} event={event:?} err={}", redacted_tracker_error(e, &url));
                        }
                    }
                    (ti, ui, url, event, result, request_generation, finished)
                });
            }
        }

        let sleep_for = next_due
            .map(|d| d.saturating_duration_since(Instant::now()))
            .unwrap_or(Duration::from_secs(60));
        let done = tokio::select! {
            biased;
            _ = shutdown.changed() => break,
            Some(joined) = announces.join_next(), if !announces.is_empty() => joined,
            _ = wake.changed() => continue,
            _ = tokio::time::sleep(sleep_for) => continue,
        };
        let Ok((ti, ui, url, event, result, request_generation, finished_at_send)) = done else {
            continue;
        };
        inflight.remove(&(ti, ui));
        match result {
            Ok(resp) => {
                let finished_now = ctx.stats.lock().finished;
                {
                    let mut lifecycle = ctx.lifecycle.lock();
                    let state = lifecycle.run_state(info_hash, tiers);
                    if let Some(entry) = state.tiers.get_mut(ti).and_then(|t| t.get_mut(ui)) {
                        entry.record_success(
                            event,
                            finished_at_send,
                            finished_now,
                            &resp,
                            Instant::now(),
                        );
                    }
                }
                publish_swarm_counts(&ctx.lifecycle, &ctx.stats);
                let mse_first = ti < ctx.obfuscated_tiers;
                if !ctx
                    .forward_peers(shutdown, &url, resp.peers, request_generation, mse_first)
                    .await
                {
                    break;
                }
            }
            Err(e) => {
                let starved = ctx.starved();
                let mut lifecycle = ctx.lifecycle.lock();
                let state = lifecycle.run_state(info_hash, tiers);
                if let Some(entry) = state.tiers.get_mut(ti).and_then(|t| t.get_mut(ui)) {
                    entry.record_failure(&e, Instant::now(), starved);
                }
            }
        }
    }
}

async fn run_tracker_poller(
    ctx: TrackerCtx,
    tiers: Vec<Vec<String>>,
    info_hash: Id20,
    mut shutdown: watch::Receiver<Option<bool>>,
) {
    if tiers.is_empty() {
        return;
    }
    let pending_stop = ctx.lifecycle.lock().pending_stop();
    if let Some(mut pending_stop) = pending_stop {
        tokio::select! {
            biased;
            _ = shutdown.changed() => return,
            _ = pending_stop.changed() => {}
        }
    }
    if ctx.tier_change_tx.is_some() {
        run_tracker_tier_poller(&ctx, &tiers, info_hash, &mut shutdown).await;
    } else {
        run_tracker_swarm_poller(&ctx, &tiers, info_hash, &mut shutdown).await;
    }
    if (*shutdown.borrow()).unwrap_or(true) {
        announce_stopped(&ctx, &tiers, info_hash).await;
    }
}

pub(super) fn spawn_tracker_tier_pollers(
    ctx: TrackerCtx,
    tiers: Vec<Vec<String>>,
    info_hashes: &[Id20],
) -> TrackerPollers {
    let (shutdown_tx, shutdown_rx) = watch::channel(None);
    let mut tasks = tokio::task::JoinSet::new();
    if !tiers.is_empty() {
        for &info_hash in info_hashes {
            tasks.spawn(run_tracker_poller(
                ctx.clone(),
                tiers.clone(),
                info_hash,
                shutdown_rx.clone(),
            ));
        }
    }
    TrackerPollers { shutdown_tx, tasks }
}

#[cfg(test)]
pub(super) fn spawn_tracker_pollers(
    tx: mpsc::Sender<PeerEnvelope>,
    trackers: Vec<String>,
    info_hashes: Vec<Id20>,
    peer_id: Id20,
    port: u16,
    stats: Arc<Mutex<TorrentStats>>,
    proxy: Option<risuko_http::ProxyConnector>,
) -> TrackerPollers {
    let tiers = if trackers.is_empty() {
        Vec::new()
    } else {
        vec![trackers]
    };
    let key = info_hashes
        .first()
        .map(|h| u32::from_be_bytes(h.0[..4].try_into().unwrap()))
        .unwrap_or_default();
    spawn_tracker_tier_pollers(
        TrackerCtx {
            tx,
            peer_id,
            key,
            port,
            stats,
            proxy,
            lifecycle: Arc::new(Mutex::new(TrackerLifecycle::default())),
            tier_change_tx: None,
            source_addr: None,
            generation: GenerationToken::new(),
            obfuscated_tiers: 0,
            ranker_for: PeerRanker::observed,
        },
        tiers,
        &info_hashes,
    )
}
