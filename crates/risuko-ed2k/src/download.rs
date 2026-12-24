use std::collections::HashMap;
use std::net::SocketAddrV4;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock};
use tokio::sync::{mpsc, Mutex, Notify, OwnedSemaphorePermit, Semaphore};
use tokio::time::{interval, Duration, Instant};
use tokio_util::sync::CancellationToken;

use risuko_util::limiter::Throttle;

use super::chunks::{hash_part_from_disk, write_block, ChunkManager};
use super::kad::{routing::is_public_ipv4, KadLookupStatus, KadService, KadState};
use super::partial;
use super::peer::{PeerConnection, PeerEvent};
use super::protocol::{new_user_hash, PeerCaps};
use super::server::{ServerConnection, ServerEvent, SERVER_LOGIN_TIMEOUT};
use super::server_list::server_list;
use super::share::{PartMap, ShareContext, SharedFile};
use super::types::*;

const MAX_ACTIVE_PEER_DIALS: usize = 64;
const MAX_PENDING_PEER_SOURCES: usize = 300;
const MAX_PARKED_PEERS: usize = 200;
const SERVER_REASK_INTERVAL: Duration = Duration::from_secs(800);
const SERVER_DWELL: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 300_000 });
const SERVER_PASS_PAUSE: Duration = Duration::from_millis(if cfg!(test) { 600 } else { 300_000 });
const SERVER_FALLBACK_WAIT: Duration = Duration::from_secs(30);
const KAD_FALLBACK_WAIT: Duration = Duration::from_secs(45);
const PEER_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(20);
const PEER_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const PEER_QUEUE_TIMEOUT: Duration = Duration::from_secs(180);
const PEER_TRANSFER_TIMEOUT: Duration = Duration::from_secs(60);
const MAX_PEER_REJECTED_PACKETS: u32 = 256;
const MAX_SLOT_RETRIES: u32 = 32;
const FILE_REASK_INTERVAL: Duration = Duration::from_secs(29 * 60);
const FILE_REASK_JITTER_SECS: u64 = 120;
const SLOT_ASK_INTERVAL: Duration = Duration::from_secs(630);
const MAX_EARLY_SLOT_ASKS: u32 = 2;
const MAX_IDLE_PASSES: u32 = 3;
const NO_SOURCES: &str = "No sources found";
const REASK_BACKOFF: Duration = Duration::from_secs(30);
const SOURCE_RETRY_BASE: Duration = Duration::from_secs(2 * 60);
const SOURCE_RETRY_MAX: Duration = Duration::from_secs(30 * 60);
const MAX_SOURCE_ATTEMPTS: u32 = 5;
const MAX_TRACKED_SOURCES: usize = 4096;
const KAD_RELOOKUP_INTERVAL: Duration = Duration::from_secs(30 * 60);
const KAD_IDLE_RELOOKUP_DELAY: Duration = Duration::from_secs(5 * 60);
const KAD_IDLE_CHECK_INTERVAL: Duration = Duration::from_secs(15);
const BAD_HASHSET_ERROR: &str = "peer sent a hashset that does not match the file hash";
const UNREQUESTED_DATA_ERROR: &str = "peer keeps sending data that was not requested";
const CORRUPT_DATA_ERROR: &str = "peer served corrupt data";
const MISCONDUCT_ERRORS: [&str; 3] = [
    BAD_HASHSET_ERROR,
    UNREQUESTED_DATA_ERROR,
    CORRUPT_DATA_ERROR,
];

#[derive(Debug, Clone, Copy)]
pub(crate) struct PeerTimeouts {
    pub(crate) handshake: Duration,
    pub(crate) request: Duration,
    pub(crate) queue: Duration,
    pub(crate) transfer: Duration,
}

impl Default for PeerTimeouts {
    fn default() -> Self {
        Self {
            handshake: PEER_HANDSHAKE_TIMEOUT,
            request: PEER_REQUEST_TIMEOUT,
            queue: PEER_QUEUE_TIMEOUT,
            transfer: PEER_TRANSFER_TIMEOUT,
        }
    }
}

static NEXT_PEER_ID: AtomicU64 = AtomicU64::new(1);

static PARKED_PEERS: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MAX_PARKED_PEERS)));

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceOrigin {
    Link,
    Server,
    Kad,
}

#[derive(Debug, Clone, Copy)]
struct SourceCandidate {
    addr: SocketAddrV4,
    client_id: u32,
    server_ip: u32,
    server_port: u16,
    origin: SourceOrigin,
}

type CandidateDispatcher =
    Arc<dyn Fn(SourceCandidate, OwnedSemaphorePermit) + Send + Sync + 'static>;

#[derive(Debug, Clone, Copy)]
struct QueuedSource {
    candidate: SourceCandidate,
    // None when the peer was not asked for a slot
    rank: Option<u16>,
    asked: Option<Instant>,
    due: Instant,
}

pub(crate) struct QueuedSources {
    sources: risuko_util::sync::Mutex<HashMap<SocketAddrV4, QueuedSource>>,
    limit: usize,
    changed: Notify,
    wake: Arc<Notify>,
}

impl QueuedSources {
    fn new(limit: usize, wake: Arc<Notify>) -> Arc<Self> {
        Arc::new(Self {
            sources: risuko_util::sync::Mutex::new(HashMap::new()),
            limit,
            changed: Notify::new(),
            wake,
        })
    }

    fn add(
        &self,
        candidate: SourceCandidate,
        rank: Option<u16>,
        asked: Option<Instant>,
        delay: Duration,
    ) -> bool {
        let now = Instant::now();
        {
            let mut sources = self.sources.lock();
            if sources.len() >= self.limit && !sources.contains_key(&candidate.addr) {
                return false;
            }
            sources.insert(
                candidate.addr,
                QueuedSource {
                    candidate,
                    rank,
                    asked: rank.and(asked),
                    due: now + delay,
                },
            );
        }
        self.changed.notify_one();
        self.wake.notify_one();
        true
    }

    fn is_empty(&self) -> bool {
        self.sources.lock().is_empty()
    }

    fn next_due(&self) -> Option<Instant> {
        self.sources.lock().values().map(|s| s.due).min()
    }

    fn take_due(&self, now: Instant, pending: &AtomicU32) -> Vec<QueuedSource> {
        let mut sources = self.sources.lock();
        let due: Vec<SocketAddrV4> = sources
            .iter()
            .filter(|(_, s)| s.due <= now)
            .map(|(addr, _)| *addr)
            .collect();
        let taken: Vec<QueuedSource> = due.iter().filter_map(|addr| sources.remove(addr)).collect();
        pending.fetch_add(taken.len() as u32, Ordering::Relaxed);
        taken
    }

    fn postpone(&self, mut source: QueuedSource, delay: Duration) {
        source.due = Instant::now() + delay;
        self.sources.lock().insert(source.candidate.addr, source);
    }

    pub(crate) fn asked(&self, addr: SocketAddrV4) -> Option<Instant> {
        let sources = self.sources.lock();
        sources.get(&addr)?.asked
    }

    pub(crate) fn hasten(&self, addr: SocketAddrV4) {
        match self.sources.lock().get_mut(&addr) {
            Some(source) => source.due = Instant::now(),
            None => return,
        }
        self.changed.notify_one();
    }
}

const VERIFY_RECHECK_DELAY: Duration = Duration::from_secs(30);

fn reask_delay() -> Duration {
    use rand::RngExt;
    FILE_REASK_INTERVAL + Duration::from_secs(rand::rng().random_range(0..=FILE_REASK_JITTER_SECS))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SourceState {
    Live { failures: u32 },
    Failed { failures: u32, retry_at: Instant },
    Done,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SessionEnd {
    Failed,
    Done,
    Requeued,
}

fn source_retry_delay(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(5);
    (SOURCE_RETRY_BASE * (1 << doublings)).min(SOURCE_RETRY_MAX)
}

// eMule bans a client at the fourth request for a file that came too soon after the last
#[derive(Debug, Clone, Copy, Default)]
struct SlotAsks {
    last: Option<Instant>,
    early: u32,
}

impl SlotAsks {
    fn admit(&mut self, now: Instant) -> bool {
        let too_soon = self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < SLOT_ASK_INTERVAL);
        let early = match too_soon {
            true => self.early + 1,
            false => self.early.saturating_sub(1),
        };
        if early > MAX_EARLY_SLOT_ASKS {
            return false;
        }
        *self = Self {
            last: Some(now),
            early,
        };
        true
    }
}

struct SourceBook {
    states: HashMap<SocketAddrV4, SourceState>,
    asks: HashMap<SocketAddrV4, SlotAsks>,
    limit: usize,
}

impl SourceBook {
    fn new(limit: usize) -> Self {
        Self {
            states: HashMap::new(),
            asks: HashMap::new(),
            limit,
        }
    }

    fn admit(&mut self, addr: SocketAddrV4, now: Instant) -> bool {
        let failures = match self.states.get(&addr).copied() {
            None => {
                if self.states.len() >= self.limit && !self.evict_one() {
                    return false;
                }
                0
            }
            Some(SourceState::Failed { failures, retry_at })
                if failures < MAX_SOURCE_ATTEMPTS && now >= retry_at =>
            {
                failures
            }
            Some(_) => return false,
        };
        self.states.insert(addr, SourceState::Live { failures });
        true
    }

    fn record_end(&mut self, addr: SocketAddrV4, end: SessionEnd, now: Instant) {
        let Some(state) = self.states.get_mut(&addr) else {
            return;
        };
        *state = match end {
            SessionEnd::Requeued => SourceState::Live { failures: 0 },
            SessionEnd::Done => SourceState::Done,
            SessionEnd::Failed => {
                let failures = match *state {
                    SourceState::Live { failures } | SourceState::Failed { failures, .. } => {
                        failures.saturating_add(1)
                    }
                    SourceState::Done => 1,
                };
                SourceState::Failed {
                    failures,
                    retry_at: now + source_retry_delay(failures),
                }
            }
        };
    }

    fn evict_one(&mut self) -> bool {
        let victim = self
            .states
            .iter()
            .filter_map(|(addr, state)| match *state {
                SourceState::Live { .. } => None,
                SourceState::Done => Some(((false, false, None), *addr)),
                SourceState::Failed { failures, retry_at } => Some((
                    (true, failures >= MAX_SOURCE_ATTEMPTS, Some(retry_at)),
                    *addr,
                )),
            })
            .max_by_key(|(rank, _)| *rank)
            .map(|(_, addr)| addr);
        victim.is_some_and(|addr| {
            self.asks.remove(&addr);
            self.states.remove(&addr).is_some()
        })
    }

    fn may_ask(&mut self, addr: SocketAddrV4, now: Instant) -> bool {
        self.asks.entry(addr).or_default().admit(now)
    }

    fn last_asked(&self, addr: SocketAddrV4) -> Option<Instant> {
        self.asks.get(&addr).and_then(|asks| asks.last)
    }
}

fn kad_relookup_due(finished: Instant, idle_since: Option<Instant>, now: Instant) -> bool {
    now >= finished + KAD_RELOOKUP_INTERVAL
        || idle_since.is_some_and(|since| now >= since.max(finished) + KAD_IDLE_RELOOKUP_DELAY)
}

struct SourceScheduler {
    sources: Arc<risuko_util::sync::Mutex<SourceBook>>,
    queued: Arc<QueuedSources>,
    candidates: mpsc::Sender<SourceCandidate>,
    cancel_token: CancellationToken,
    pending: Arc<AtomicU32>,
    wake: Arc<Notify>,
    allow_loopback_link: bool,
}

struct DownloadWorkerGuard(CancellationToken);

impl Drop for DownloadWorkerGuard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

async fn finish_kad_lookup(
    cancel: &CancellationToken,
    lookup_task: &mut Option<tokio::task::JoinHandle<()>>,
) {
    cancel.cancel();
    if let Some(task) = lookup_task.take() {
        let _ = task.await;
    }
}

fn fallback_wait(kad_lookup_running: bool) -> Duration {
    if kad_lookup_running {
        KAD_FALLBACK_WAIT
    } else {
        SERVER_FALLBACK_WAIT
    }
}

async fn collect_kad_sources(
    mut sources: mpsc::Receiver<super::kad::KadSource>,
    mut status: tokio::sync::watch::Receiver<KadLookupStatus>,
    completion: tokio::task::JoinHandle<Result<(), super::kad::KadError>>,
    scheduler: Arc<SourceScheduler>,
    kad_status: Arc<risuko_util::sync::Mutex<Option<KadLookupStatus>>>,
    local_client_hash: [u8; 16],
) {
    let mut sources_open = true;
    let mut status_open = true;
    while sources_open || status_open {
        tokio::select! {
            source = sources.recv(), if sources_open => match source {
                Some(source) => {
                    if source.client_hash == local_client_hash {
                        continue;
                    }
                    scheduler.submit(SourceCandidate {
                        addr: source.addr,
                        client_id: 0,
                        server_ip: 0,
                        server_port: 0,
                        origin: SourceOrigin::Kad,
                    });
                }
                None => sources_open = false,
            },
            changed = status.changed(), if status_open => {
                if changed.is_ok() {
                    *kad_status.lock() = Some(status.borrow().clone());
                } else {
                    status_open = false;
                }
            }
        }
    }
    let _ = completion.await;
    *kad_status.lock() = Some(status.borrow().clone());
}

async fn repeat_kad_lookups<L, F>(
    mut lookup: L,
    is_idle: impl Fn() -> bool,
    running: &AtomicBool,
    cancel: &CancellationToken,
) where
    L: FnMut() -> F,
    F: std::future::Future<Output = ()>,
{
    while !cancel.is_cancelled() {
        running.store(true, Ordering::Relaxed);
        lookup().await;
        running.store(false, Ordering::Relaxed);
        let finished = Instant::now();
        let mut idle_since = None;
        let mut check = interval(KAD_IDLE_CHECK_INTERVAL);
        check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = cancel.cancelled() => return,
                _ = check.tick() => {}
            }
            let now = Instant::now();
            idle_since = if is_idle() {
                idle_since.or(Some(now))
            } else {
                None
            };
            if kad_relookup_due(finished, idle_since, now) {
                break;
            }
        }
    }
}

fn kad_lookup_active(task: &Option<tokio::task::JoinHandle<()>>, running: &AtomicBool) -> bool {
    task.as_ref().is_some_and(|task| !task.is_finished()) && running.load(Ordering::Relaxed)
}

impl SourceScheduler {
    #[allow(clippy::too_many_arguments)]
    fn new(
        client_hash: [u8; 16],
        client_port: u16,
        file_hash: [u8; 16],
        chunks: Arc<Mutex<ChunkManager>>,
        completed: Arc<AtomicU64>,
        cancel_token: CancellationToken,
        peer_count: Arc<AtomicU32>,
        proxy: risuko_http::ProxyConnector,
        throttle: Throttle,
        allow_loopback_link: bool,
    ) -> Arc<Self> {
        let peer_cancel = cancel_token.clone();
        let peer_proxy = proxy.clone();
        let wake = Arc::new(Notify::new());
        let peer_wake = wake.clone();
        let queued = QueuedSources::new(MAX_PENDING_PEER_SOURCES, wake.clone());
        let peer_queued = queued.clone();
        let sources = Arc::new(risuko_util::sync::Mutex::new(SourceBook::new(
            MAX_TRACKED_SOURCES,
        )));
        let peer_sources = sources.clone();
        let parked = PARKED_PEERS.clone();
        let dispatcher: CandidateDispatcher = Arc::new(move |candidate, permit| {
            spawn_peer_task_with_permit(
                candidate,
                peer_queued.clone(),
                peer_sources.clone(),
                candidate.addr,
                client_hash,
                candidate.client_id,
                client_port,
                candidate.server_ip,
                candidate.server_port,
                file_hash,
                chunks.clone(),
                completed.clone(),
                peer_cancel.clone(),
                peer_count.clone(),
                permit,
                parked.clone(),
                peer_proxy.clone(),
                throttle.clone(),
                peer_wake.clone(),
            );
        });
        Self::with_dispatcher_and_wake(
            cancel_token,
            MAX_PENDING_PEER_SOURCES,
            MAX_ACTIVE_PEER_DIALS,
            dispatcher,
            wake,
            queued,
            sources,
            allow_loopback_link,
        )
    }

    #[cfg(test)]
    fn with_dispatcher(
        cancel_token: CancellationToken,
        queue_capacity: usize,
        max_active_dials: usize,
        dispatcher: CandidateDispatcher,
    ) -> Arc<Self> {
        let wake = Arc::new(Notify::new());
        let queued = QueuedSources::new(queue_capacity, wake.clone());
        Self::with_dispatcher_and_wake(
            cancel_token,
            queue_capacity,
            max_active_dials,
            dispatcher,
            wake,
            queued,
            Arc::new(risuko_util::sync::Mutex::new(SourceBook::new(
                MAX_TRACKED_SOURCES,
            ))),
            false,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn with_dispatcher_and_wake(
        cancel_token: CancellationToken,
        queue_capacity: usize,
        max_active_dials: usize,
        dispatcher: CandidateDispatcher,
        wake: Arc<Notify>,
        queued: Arc<QueuedSources>,
        sources: Arc<risuko_util::sync::Mutex<SourceBook>>,
        allow_loopback_link: bool,
    ) -> Arc<Self> {
        let permits = Arc::new(Semaphore::new(max_active_dials));
        let (candidates, mut pending_candidates) = mpsc::channel::<SourceCandidate>(queue_capacity);
        let dispatcher_permits = permits.clone();
        let dispatcher_cancel = cancel_token.clone();
        let pending = Arc::new(AtomicU32::new(0));
        let dispatcher_pending = pending.clone();
        let dispatcher_wake = wake.clone();
        tokio::spawn(async move {
            loop {
                let candidate = tokio::select! {
                    _ = dispatcher_cancel.cancelled() => break,
                    candidate = pending_candidates.recv() => candidate,
                };
                let Some(candidate) = candidate else {
                    break;
                };
                let permit = tokio::select! {
                    _ = dispatcher_cancel.cancelled() => {
                        dispatcher_pending.fetch_sub(1, Ordering::Relaxed);
                        break;
                    }
                    permit = dispatcher_permits.clone().acquire_owned() => match permit {
                        Ok(permit) => permit,
                        Err(_) => {
                            dispatcher_pending.fetch_sub(1, Ordering::Relaxed);
                            break;
                        }
                    },
                };
                if dispatcher_cancel.is_cancelled() {
                    drop(permit);
                    dispatcher_pending.fetch_sub(1, Ordering::Relaxed);
                    break;
                }
                dispatcher_pending.fetch_sub(1, Ordering::Relaxed);
                dispatcher(candidate, permit);
                dispatcher_wake.notify_one();
            }
        });

        let reask_candidates = candidates.clone();
        let reask_queued = queued.clone();
        let reask_cancel = cancel_token.clone();
        let reask_pending = pending.clone();
        tokio::spawn(async move {
            loop {
                let next = reask_queued.next_due();
                tokio::select! {
                    _ = reask_cancel.cancelled() => break,
                    _ = reask_queued.changed.notified() => continue,
                    _ = async {
                        match next {
                            Some(due) => tokio::time::sleep_until(due).await,
                            None => std::future::pending().await,
                        }
                    } => {}
                }
                for source in reask_queued.take_due(Instant::now(), &reask_pending) {
                    if reask_candidates.try_send(source.candidate).is_err() {
                        reask_queued.postpone(source, REASK_BACKOFF);
                        reask_pending.fetch_sub(1, Ordering::Relaxed);
                    } else {
                        tracing::debug!(
                            "[ed2k] Re-asking queued source {} (last rank {:?})",
                            source.candidate.addr,
                            source.rank
                        );
                    }
                }
            }
        });

        Arc::new(Self {
            sources,
            queued,
            candidates,
            cancel_token,
            pending,
            wake,
            allow_loopback_link,
        })
    }

    fn submit(&self, candidate: SourceCandidate) -> bool {
        self.submit_at(candidate, Instant::now())
    }

    fn submit_at(&self, candidate: SourceCandidate, now: Instant) -> bool {
        let usable_addr = usable_source_addr_for_origin(
            candidate.origin,
            candidate.addr,
            cfg!(test),
            self.allow_loopback_link,
        );
        if self.cancel_token.is_cancelled() || !usable_addr {
            return false;
        }
        let Ok(slot) = self.candidates.try_reserve() else {
            return false;
        };
        if !self.sources.lock().admit(candidate.addr, now) {
            return false;
        }
        self.pending.fetch_add(1, Ordering::Relaxed);
        slot.send(candidate);
        true
    }

    fn is_idle(&self) -> bool {
        self.queued.is_empty() && self.pending.load(Ordering::Relaxed) == 0
    }

    fn found_source(&self) -> bool {
        !self.sources.lock().states.is_empty()
    }
}

fn usable_source_addr(addr: SocketAddrV4) -> bool {
    addr.port() != 0 && is_public_ipv4(*addr.ip())
}

fn all_servers_loopback(ed2k_servers: &[String]) -> bool {
    !ed2k_servers.is_empty()
        && ed2k_servers.iter().all(|s| {
            s.trim()
                .parse::<std::net::SocketAddr>()
                .is_ok_and(|addr| addr.ip().is_loopback())
        })
}

fn usable_source_addr_for_origin(
    origin: SourceOrigin,
    addr: SocketAddrV4,
    allow_non_public_in_tests: bool,
    allow_loopback_link: bool,
) -> bool {
    if usable_source_addr(addr) {
        return true;
    }
    if origin == SourceOrigin::Link && allow_loopback_link && addr.port() != 0 {
        return addr.ip().is_loopback();
    }
    if origin != SourceOrigin::Kad && allow_non_public_in_tests {
        return addr.port() != 0;
    }
    false
}

fn is_foreign_high_id_source(ip: u32, port: u16, own_id: u32, own_port: u16) -> bool {
    is_high_id(ip) && (ip, port) != (own_id, own_port)
}

#[derive(Debug)]
pub struct Ed2kCompleted {
    pub path: PathBuf,
    pub hashset: Vec<[u8; 16]>,
    pub claim: partial::PathClaim,
}

pub async fn run_ed2k_download_with_proxy(
    file_link: &Ed2kFileLink,
    target: partial::PathClaim,
    auto_rename: bool,
    ed2k_servers: Vec<String>,
    client_port: u16,
    kad_udp_port: Option<u16>,
    kad: Option<Arc<KadService>>,
    kad_status: Arc<risuko_util::sync::Mutex<Option<KadLookupStatus>>>,
    total: Arc<AtomicU64>,
    completed: Arc<AtomicU64>,
    speed: Arc<AtomicU64>,
    connections: Arc<AtomicU32>,
    cancel_token: CancellationToken,
    proxy: risuko_http::ProxyConnector,
    throttle: Throttle,
    share: Option<ShareContext>,
) -> Result<Ed2kCompleted, String> {
    let part_map = PartMap::new(file_link.file_size);
    run_download(
        file_link,
        target.path(),
        ed2k_servers,
        client_port,
        kad_udp_port,
        kad,
        kad_status,
        total,
        completed,
        speed,
        connections,
        cancel_token,
        proxy,
        throttle,
        share,
        part_map.clone(),
    )
    .await?;
    let hashset = part_map.hashset().unwrap_or_default();
    let claim = tokio::task::spawn_blocking(move || partial::finalize(target, auto_rename))
        .await
        .map_err(|e| format!("Finalize task failed: {e}"))??;
    Ok(Ed2kCompleted {
        path: claim.path().to_path_buf(),
        hashset,
        claim,
    })
}

async fn run_download(
    file_link: &Ed2kFileLink,
    final_path: &Path,
    ed2k_servers: Vec<String>,
    client_port: u16,
    kad_udp_port: Option<u16>,
    kad: Option<Arc<KadService>>,
    kad_status: Arc<risuko_util::sync::Mutex<Option<KadLookupStatus>>>,
    total: Arc<AtomicU64>,
    completed: Arc<AtomicU64>,
    speed: Arc<AtomicU64>,
    connections: Arc<AtomicU32>,
    cancel_token: CancellationToken,
    proxy: risuko_http::ProxyConnector,
    throttle: Throttle,
    share: Option<ShareContext>,
    part_map: PartMap,
) -> Result<PathBuf, String> {
    let worker_cancel = cancel_token.child_token();
    let _worker_guard = DownloadWorkerGuard(worker_cancel.clone());
    let file_hash = file_link.file_hash_bytes;
    let file_path = partial::part_path(final_path);
    let met_path = partial::met_path(final_path);

    total.store(file_link.file_size, Ordering::Relaxed);

    let met = {
        let (met_path, link) = (met_path.clone(), file_link.clone());
        tokio::task::spawn_blocking(move || partial::load_met(&met_path, &link))
            .await
            .map_err(|e| format!("Sidecar load failed: {e}"))?
    };
    if met.is_none() {
        let (target, sidecar) = (final_path.to_path_buf(), met_path.clone());
        let owner = partial::Met::new(file_hash, file_link.file_size, None, Vec::new());
        tokio::task::spawn_blocking(move || {
            if partial::part_path(&target).exists() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "partial file belongs to another download",
                ));
            }
            partial::save_met(&sidecar, &owner)
        })
        .await
        .map_err(|e| format!("Cleanup task failed: {e}"))?
        .map_err(|e| format!("Failed to write {}: {e}", met_path.display()))?;
    }

    let mut chunks = ChunkManager::new(file_path.clone(), file_link.file_size)
        .with_file_hash(file_hash)
        .with_met(met_path, worker_cancel.clone())
        .with_part_map(part_map.clone());
    chunks.init_file().await?;
    if let Some(met) = &met {
        restore_verified_parts(&mut chunks, met, &worker_cancel).await;
    }
    let restored = chunks.completed_length();
    completed.store(restored, Ordering::Relaxed);

    let chunks = Arc::new(Mutex::new(chunks));
    let peer_count = Arc::new(AtomicU32::new(0));

    let client_hash = share
        .as_ref()
        .map_or_else(new_user_hash, |share| share.user_hash);
    let login_hash = new_user_hash();
    let _partial_share = share.as_ref().map(|share| {
        share.share(SharedFile::partial(
            file_hash,
            file_link.file_name.clone(),
            file_link.file_size,
            file_path.clone(),
            part_map,
        ))
    });
    let allow_loopback_link = all_servers_loopback(&ed2k_servers);
    let scheduler = SourceScheduler::new(
        client_hash,
        client_port,
        file_hash,
        chunks.clone(),
        completed.clone(),
        worker_cancel.clone(),
        peer_count.clone(),
        proxy.clone(),
        throttle,
        allow_loopback_link,
    );
    if let Some(share) = &share {
        share.registry.watch_offers(&scheduler.queued);
    }

    let servers = server_list(&ed2k_servers);

    let link_sources: Vec<(u32, u16)> = file_link
        .sources
        .iter()
        .filter_map(|s| {
            let ip: std::net::Ipv4Addr = s.ip.parse().ok()?;
            let octets = ip.octets();
            let ip_le = u32::from_le_bytes(octets);
            Some((ip_le, s.port))
        })
        .collect();

    for &(ip, port) in &link_sources {
        if is_high_id(ip) {
            let peer_addr = SocketAddrV4::new(client_id_to_ip(ip), port);
            scheduler.submit(SourceCandidate {
                addr: peer_addr,
                client_id: 0,
                server_ip: 0,
                server_port: 0,
                origin: SourceOrigin::Link,
            });
        }
    }

    let kad_cancel = worker_cancel.child_token();
    let kad_lookup_running = Arc::new(AtomicBool::new(kad.is_some()));
    let mut kad_task = kad.map(|service| {
        let file_size = file_link.file_size;
        let scheduler = scheduler.clone();
        let kad_status = kad_status.clone();
        let peer_count = peer_count.clone();
        let running = kad_lookup_running.clone();
        let cancel = kad_cancel.clone();
        tokio::spawn(async move {
            let lookup = || {
                let (sources, status, completion) = service
                    .lookup_sources_for_client(file_hash, file_size, client_hash, cancel.clone())
                    .into_parts();
                collect_kad_sources(
                    sources,
                    status,
                    completion,
                    scheduler.clone(),
                    kad_status.clone(),
                    client_hash,
                )
            };
            let is_idle = || peer_count.load(Ordering::Relaxed) == 0 && scheduler.is_idle();
            repeat_kad_lookups(lookup, is_idle, &running, &cancel).await;
        })
    });
    if kad_task.is_none() {
        let mut status = kad_status.lock();
        if status.is_none() {
            *status = Some(KadLookupStatus {
                state: KadState::Disabled,
                ..KadLookupStatus::default()
            });
        }
    }

    let mut progress_tick = interval(Duration::from_secs(1));
    progress_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut prev_completed: u64 = restored;

    let mut last_error = String::from("No servers available");
    let mut logged_in = false;
    let mut kept = false;
    let mut idle_passes = 0;

    for entry in servers.iter().map(Some).chain([None]).cycle() {
        let Some(entry) = entry else {
            if !logged_in {
                break;
            }
            let idle = !std::mem::take(&mut kept)
                && peer_count.load(Ordering::Relaxed) == 0
                && scheduler.is_idle();
            idle_passes = if idle { idle_passes + 1 } else { 0 };
            if idle_passes >= MAX_IDLE_PASSES {
                break;
            }
            tracing::info!("[ed2k] All servers tried, starting over later");
            serve_while(
                tokio::time::sleep(SERVER_PASS_PAUSE),
                &cancel_token,
                &scheduler,
                &chunks,
                &completed,
                &speed,
                &connections,
                &peer_count,
                &mut progress_tick,
                &mut prev_completed,
            )
            .await;
            continue;
        };
        if cancel_token.is_cancelled() {
            finish_kad_lookup(&kad_cancel, &mut kad_task).await;
            return Err("cancelled".to_string());
        }

        {
            let cm = chunks.lock().await;
            if cm.is_complete() {
                finish_kad_lookup(&kad_cancel, &mut kad_task).await;
                return Ok(file_path);
            }
        }

        let addr = match entry.to_socket_addr() {
            Some(a) => a,
            None => continue,
        };

        tracing::info!("[ed2k] Trying server {} ({})", entry.name, addr);
        let mut conn = ServerConnection::new_with_proxy(
            addr,
            login_hash,
            client_port,
            kad_udp_port,
            proxy.clone(),
        );
        let Some(connected) = serve_while(
            conn.connect(),
            &cancel_token,
            &scheduler,
            &chunks,
            &completed,
            &speed,
            &connections,
            &peer_count,
            &mut progress_tick,
            &mut prev_completed,
        )
        .await
        else {
            finish_kad_lookup(&kad_cancel, &mut kad_task).await;
            if cancel_token.is_cancelled() {
                return Err("cancelled".to_string());
            }
            return Ok(file_path);
        };
        let (event_rx, _packet_tx) = match connected {
            Ok(pair) => pair,
            Err(e) => {
                tracing::warn!("[ed2k] Failed to connect to {}: {}", entry.name, e);
                last_error = format!("Failed to connect to {}: {}", entry.name, e);
                continue;
            }
        };
        tracing::info!("[ed2k] Connected to server {}", entry.name);

        let server_ip = u32::from_le_bytes(addr.ip().octets());
        let server_port_val = addr.port();
        connections.store(1, Ordering::Relaxed);

        match run_server_session(
            &conn,
            event_rx,
            server_ip,
            server_port_val,
            client_port,
            file_hash,
            &file_path,
            &chunks,
            &completed,
            &speed,
            &worker_cancel,
            &peer_count,
            &connections,
            &scheduler,
            &mut progress_tick,
            &mut prev_completed,
            servers.len() > 1,
            &mut logged_in,
        )
        .await
        {
            Ok(path) => {
                finish_kad_lookup(&kad_cancel, &mut kad_task).await;
                return Ok(path);
            }
            Err(e) if e == "cancelled" => {
                finish_kad_lookup(&kad_cancel, &mut kad_task).await;
                return Err(e);
            }
            Err(e) => {
                tracing::warn!("[ed2k] Server {} session ended: {}", entry.name, e);
                kept |= e == NO_SOURCES;
                last_error = e;
            }
        }
    }

    tracing::info!("[ed2k] All servers tried, waiting for active peers to finish");
    let fallback_wait = fallback_wait(kad_lookup_active(&kad_task, &kad_lookup_running));
    let deadline = tokio::time::Instant::now() + fallback_wait;
    let mut deadline_passed = false;
    loop {
        if cancel_token.is_cancelled() {
            finish_kad_lookup(&kad_cancel, &mut kad_task).await;
            return Err("cancelled".to_string());
        }
        {
            let cm = chunks.lock().await;
            if cm.is_complete() {
                finish_kad_lookup(&kad_cancel, &mut kad_task).await;
                return Ok(file_path);
            }
        }
        let kad_finished = !kad_lookup_active(&kad_task, &kad_lookup_running);
        let no_work = peer_count.load(Ordering::Relaxed) == 0 && scheduler.is_idle();
        if no_work && (kad_finished || deadline_passed || tokio::time::Instant::now() >= deadline) {
            break;
        }
        tokio::select! {
            _ = cancel_token.cancelled() => {}
            _ = scheduler.wake.notified() => {}
            _ = tokio::time::sleep_until(deadline), if !deadline_passed => {
                deadline_passed = true;
            }
            _ = async {
                if let Some(task) = kad_task.as_mut() {
                    let _ = task.await;
                }
            }, if kad_task.is_some() => {
                kad_task = None;
            }
            _ = progress_tick.tick() => {
                publish_progress(&chunks, &completed, &speed, &connections, &peer_count, 0, &mut prev_completed).await;
            }
        }
    }

    {
        let cm = chunks.lock().await;
        if cm.is_complete() {
            finish_kad_lookup(&kad_cancel, &mut kad_task).await;
            return Ok(file_path);
        }
    }

    finish_kad_lookup(&kad_cancel, &mut kad_task).await;
    Err(last_error)
}

async fn run_server_session(
    server: &ServerConnection,
    mut event_rx: tokio::sync::mpsc::Receiver<ServerEvent>,
    server_ip: u32,
    server_port_val: u16,
    client_port: u16,
    file_hash: [u8; 16],
    file_path: &Path,
    chunks: &Arc<Mutex<ChunkManager>>,
    completed: &Arc<AtomicU64>,
    speed: &Arc<AtomicU64>,
    cancel_token: &CancellationToken,
    peer_count: &Arc<AtomicU32>,
    connections: &Arc<AtomicU32>,
    scheduler: &Arc<SourceScheduler>,
    progress_tick: &mut tokio::time::Interval,
    prev_completed: &mut u64,
    may_leave: bool,
    logged_in: &mut bool,
) -> Result<PathBuf, String> {
    let mut got_id = false;
    let mut sources_requested = false;
    let mut client_id: u32 = 0;
    let mut source_check = interval(SERVER_REASK_INTERVAL);
    source_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let login_deadline = tokio::time::sleep(SERVER_LOGIN_TIMEOUT);
    tokio::pin!(login_deadline);
    let dwell = tokio::time::sleep(SERVER_DWELL);
    tokio::pin!(dwell);

    loop {
        if cancel_token.is_cancelled() {
            return Err("cancelled".to_string());
        }

        {
            let cm = chunks.lock().await;
            if cm.is_complete() {
                return Ok(file_path.to_path_buf());
            }
        }

        tokio::select! {
            _ = cancel_token.cancelled() => {
                return Err("cancelled".to_string());
            }
            event = event_rx.recv() => {
                match event {
                    Some(ServerEvent::Connected { client_id: cid, .. }) => {
                        tracing::info!("[ed2k] Got client ID: {} ({})",
                            cid,
                            if is_high_id(cid) { "High" } else { "Low" }
                        );
                        got_id = true;
                        *logged_in = true;
                        client_id = cid;
                        server.request_sources(&file_hash).await?;
                        sources_requested = true;
                    }
                    Some(ServerEvent::FoundSources { file_hash: fh, sources }) => {
                        if fh == file_hash {
                            tracing::info!("[ed2k] Found {} sources", sources.len());
                            for &(ip, port) in &sources {
                                if !is_foreign_high_id_source(ip, port, client_id, client_port) {
                                    continue;
                                }
                                let peer_addr = SocketAddrV4::new(client_id_to_ip(ip), port);
                                scheduler.submit(SourceCandidate {
                                    addr: peer_addr,
                                    client_id,
                                    server_ip,
                                    server_port: server_port_val,
                                    origin: SourceOrigin::Server,
                                });
                            }
                        }
                    }
                    Some(ServerEvent::ServerMessage(msg)) => {
                        tracing::info!("[ed2k] Server message: {}", msg);
                    }
                    Some(ServerEvent::ServerStatus { users, files }) => {
                        tracing::info!("[ed2k] Server: {} users, {} files", users, files);
                    }
                    Some(ServerEvent::ServerList | ServerEvent::CallbackRequested(_)) => {}
                    Some(ServerEvent::Disconnected(reason)) => {
                        tracing::warn!("[ed2k] Server disconnected: {:?}", reason);
                        return Err(format!("Server disconnected: {:?}", reason));
                    }
                    None => {
                        return Err("Server event channel closed".to_string());
                    }
                }
            }
            _ = source_check.tick() => {
                if got_id && sources_requested {
                    let _ = server.request_sources(&file_hash).await;
                }
            }
            _ = &mut login_deadline, if !got_id => {
                return Err("Server login timed out".to_string());
            }
            _ = &mut dwell, if may_leave && !scheduler.found_source() => {
                return Err(NO_SOURCES.to_string());
            }
            _ = scheduler.wake.notified() => {}
            _ = progress_tick.tick() => {
                publish_progress(chunks, completed, speed, connections, peer_count, 1, prev_completed).await;
            }
        }
    }
}

async fn serve_while<T>(
    work: impl std::future::Future<Output = T>,
    cancel_token: &CancellationToken,
    scheduler: &SourceScheduler,
    chunks: &Arc<Mutex<ChunkManager>>,
    completed: &AtomicU64,
    speed: &AtomicU64,
    connections: &AtomicU32,
    peer_count: &AtomicU32,
    progress_tick: &mut tokio::time::Interval,
    prev_completed: &mut u64,
) -> Option<T> {
    tokio::pin!(work);
    while !chunks.lock().await.is_complete() {
        tokio::select! {
            _ = cancel_token.cancelled() => return None,
            done = &mut work => return Some(done),
            _ = scheduler.wake.notified() => {}
            _ = progress_tick.tick() => {
                publish_progress(chunks, completed, speed, connections, peer_count, 0, prev_completed).await;
            }
        }
    }
    None
}

async fn publish_progress(
    chunks: &Arc<Mutex<ChunkManager>>,
    completed: &AtomicU64,
    speed: &AtomicU64,
    connections: &AtomicU32,
    peer_count: &AtomicU32,
    server_connections: u32,
    prev_completed: &mut u64,
) {
    let comp = chunks.lock().await.completed_length();
    let delta = comp.saturating_sub(*prev_completed);
    *prev_completed = comp;
    completed.store(comp, Ordering::Relaxed);
    speed.store(delta, Ordering::Relaxed);
    connections.store(
        server_connections + peer_count.load(Ordering::Relaxed),
        Ordering::Relaxed,
    );
}

async fn restore_verified_parts(
    chunks: &mut ChunkManager,
    met: &partial::Met,
    cancel: &CancellationToken,
) {
    if let Some(hashes) = met.decoded_hashset() {
        chunks.set_chunk_hashes(hashes);
    }
    let jobs = chunks.restore_jobs(&met.verified);
    if jobs.is_empty() || cancel.is_cancelled() {
        return;
    }
    let cancel_bg = cancel.clone();
    let verified = tokio::task::spawn_blocking(move || -> Vec<usize> {
        let Ok(file) = std::fs::File::open(&jobs[0].path) else {
            return Vec::new();
        };
        let workers = std::thread::available_parallelism()
            .map_or(4, |n| n.get())
            .clamp(1, 8)
            .min(jobs.len());
        let next = std::sync::atomic::AtomicUsize::new(0);
        let verified_parts: risuko_util::sync::Mutex<Vec<usize>> =
            risuko_util::sync::Mutex::new(Vec::new());
        std::thread::scope(|s| {
            for _ in 0..workers {
                let file_ref = &file;
                let jobs_ref = &jobs;
                let next_ref = &next;
                let cancel_ref = &cancel_bg;
                let out_ref = &verified_parts;
                s.spawn(move || {
                    let mut buf = vec![0u8; 256 * 1024];
                    loop {
                        if cancel_ref.is_cancelled() {
                            break;
                        }
                        let i = next_ref.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some(job) = jobs_ref.get(i) else {
                            break;
                        };
                        if let Ok(hash) = crate::chunks::hash_part_from_file(
                            file_ref, job.start, job.end, &mut buf,
                        ) {
                            if hash == job.expected {
                                out_ref.lock().push(job.index);
                            }
                        }
                    }
                });
            }
        });
        let mut out = verified_parts.into_inner();
        out.sort_unstable();
        out
    })
    .await
    .unwrap_or_default();

    for index in verified {
        chunks.restore_verified(index);
    }
}

async fn persist_met_with_lock(
    chunks: &Arc<Mutex<ChunkManager>>,
    save_lock: Arc<Mutex<()>>,
    defer_if_verifying: bool,
) {
    let _save_guard = save_lock.lock().await;
    let pending = {
        let mut cm = chunks.lock().await;
        if defer_if_verifying && cm.has_active_verify() {
            return;
        }
        cm.take_met_save()
    };
    let Some((path, met)) = pending else {
        return;
    };
    match tokio::task::spawn_blocking(move || partial::save_met(&path, &met)).await {
        Ok(Ok(())) => {}
        Ok(Err(e)) => tracing::warn!("[ed2k] could not save resume state: {e}"),
        Err(e) => tracing::warn!("[ed2k] resume state task failed: {e}"),
    }
}

async fn persist_met(chunks: &Arc<Mutex<ChunkManager>>) {
    let save_lock = {
        let cm = chunks.lock().await;
        if !cm.has_pending_met_save() {
            return;
        }
        cm.met_save_lock()
    };
    persist_met_with_lock(chunks, save_lock, false).await;
}

async fn verify_ready_parts(
    chunks: &Arc<Mutex<ChunkManager>>,
    completed: &AtomicU64,
) -> Result<(), String> {
    let (jobs, save_lock) = {
        let mut cm = chunks.lock().await;
        if !cm.has_pending_work_for_verify_or_met() {
            return Ok(());
        }
        let jobs = cm.take_verify_jobs();
        let save_lock = if jobs.is_empty() && !cm.has_active_verify() && cm.has_pending_met_save() {
            Some(cm.met_save_lock())
        } else {
            None
        };
        (jobs, save_lock)
    };
    if let Some(save_lock) = save_lock {
        persist_met_with_lock(chunks, save_lock, true).await;
        return Ok(());
    }
    if jobs.is_empty() {
        return Ok(());
    }
    let mut jobs = jobs.into_iter();
    while let Some(job) = jobs.next() {
        let index = job.index;
        let expected = job.expected;
        let hashed = tokio::task::spawn_blocking(move || hash_part_from_disk(&job)).await;
        let failure = match &hashed {
            Ok(Ok(_)) => None,
            Ok(Err(e)) => Some(format!("Failed to hash part {}: {}", index, e)),
            Err(e) => Some(format!("Part hash task failed: {}", e)),
        };
        if let Some(failure) = failure {
            let save_lock = {
                let mut manager = chunks.lock().await;
                manager.finish_verify(index, false);
                completed.store(manager.completed_length(), Ordering::Relaxed);
                for skipped in jobs {
                    manager.requeue_verify(skipped.index);
                }
                manager
                    .has_pending_met_save()
                    .then(|| manager.met_save_lock())
            };
            if let Some(save_lock) = save_lock {
                persist_met_with_lock(chunks, save_lock, false).await;
            }
            return Err(failure);
        }
        let ok = matches!(hashed, Ok(Ok(hash)) if hash == expected);
        if !ok {
            tracing::warn!(
                "[ed2k] Part {} failed MD4 verification, re-downloading",
                index
            );
        }
        let mut cm = chunks.lock().await;
        cm.finish_verify(index, ok);
        completed.store(cm.completed_length(), Ordering::Relaxed);
    }
    persist_met(chunks).await;
    Ok(())
}

fn spawn_peer_task_with_permit(
    candidate: SourceCandidate,
    queued: Arc<QueuedSources>,
    sources: Arc<risuko_util::sync::Mutex<SourceBook>>,
    addr: SocketAddrV4,
    client_hash: [u8; 16],
    client_id: u32,
    client_port: u16,
    server_ip: u32,
    server_port: u16,
    file_hash: [u8; 16],
    chunks: Arc<Mutex<ChunkManager>>,
    completed: Arc<AtomicU64>,
    cancel_token: CancellationToken,
    peer_count: Arc<AtomicU32>,
    permit: OwnedSemaphorePermit,
    parked: Arc<Semaphore>,
    proxy: risuko_http::ProxyConnector,
    throttle: Throttle,
    wake: Arc<Notify>,
) {
    peer_count.fetch_add(1, Ordering::Relaxed);
    tokio::spawn(async move {
        let mut queue = SourceQueue {
            addr,
            permit,
            parked,
            sources: sources.clone(),
        };
        let result = run_peer_download(
            addr,
            client_hash,
            client_id,
            client_port,
            server_ip,
            server_port,
            &file_hash,
            &chunks,
            &completed,
            &cancel_token,
            proxy,
            &throttle,
            &mut queue,
        )
        .await;
        let requeued = match result {
            Ok(PeerOutcome::Queued(rank)) => {
                let asked = sources.lock().last_asked(addr);
                let added = queued.add(candidate, Some(rank), asked, reask_delay());
                if added {
                    tracing::debug!("[ed2k] Peer {} queued us at rank {}", addr, rank);
                }
                added
            }
            Ok(PeerOutcome::RateLimited) => queued.add(candidate, None, None, reask_delay()),
            Ok(PeerOutcome::Recheck) => queued.add(candidate, None, None, VERIFY_RECHECK_DELAY),
            Ok(PeerOutcome::NothingNeeded) => queued.add(candidate, None, None, reask_delay()),
            _ => false,
        };
        sources
            .lock()
            .record_end(addr, session_end(&result, requeued), Instant::now());
        peer_count.fetch_sub(1, Ordering::Relaxed);
        wake.notify_one();

        if let Err(e) = result {
            tracing::debug!("[ed2k] Peer {} finished: {}", addr, e);
        }
    });
}

pub(crate) trait SlotQueue: Send {
    fn may_ask(&mut self) -> bool {
        true
    }

    fn joined(&mut self) {}
}

#[cfg(test)]
impl SlotQueue for () {}

struct SourceQueue {
    addr: SocketAddrV4,
    permit: OwnedSemaphorePermit,
    parked: Arc<Semaphore>,
    sources: Arc<risuko_util::sync::Mutex<SourceBook>>,
}

impl SlotQueue for SourceQueue {
    fn may_ask(&mut self) -> bool {
        self.sources.lock().may_ask(self.addr, Instant::now())
    }

    fn joined(&mut self) {
        if let Ok(slot) = self.parked.clone().try_acquire_owned() {
            self.permit = slot;
        }
    }
}

fn session_end(result: &Result<PeerOutcome, String>, requeued: bool) -> SessionEnd {
    match (result, requeued) {
        (Err(error), _) if MISCONDUCT_ERRORS.contains(&error.as_str()) => SessionEnd::Done,
        (Err(_), _) => SessionEnd::Failed,
        (Ok(_), true) => SessionEnd::Requeued,
        (Ok(_), false) => SessionEnd::Done,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PeerOutcome {
    Finished,
    NothingNeeded,
    Queued(u16),
    RateLimited,
    Recheck,
}

async fn run_peer_download(
    addr: SocketAddrV4,
    client_hash: [u8; 16],
    client_id: u32,
    client_port: u16,
    server_ip: u32,
    server_port: u16,
    file_hash: &[u8; 16],
    chunks: &Arc<Mutex<ChunkManager>>,
    completed: &Arc<AtomicU64>,
    cancel_token: &CancellationToken,
    proxy: risuko_http::ProxyConnector,
    throttle: &Throttle,
    queue: &mut dyn SlotQueue,
) -> Result<PeerOutcome, String> {
    let peer_id = NEXT_PEER_ID.fetch_add(1, Ordering::Relaxed);
    let result = peer_session(
        PeerTimeouts::default(),
        peer_id,
        addr,
        client_hash,
        client_id,
        client_port,
        server_ip,
        server_port,
        file_hash,
        chunks,
        completed,
        cancel_token,
        proxy,
        throttle,
        queue,
    )
    .await;
    chunks.lock().await.release_peer(peer_id);
    result
}

async fn block_wanted(
    chunks: &Mutex<ChunkManager>,
    peer: u64,
    offset: u64,
    len: usize,
) -> Result<bool, String> {
    let manager = chunks.lock().await;
    manager.wants_block(peer, offset, len)
}

fn can_serve(file_size: u64, caps: &PeerCaps) -> bool {
    !is_large_file(file_size) || caps.large_files()
}

fn refill(
    chunks: &mut ChunkManager,
    peer_id: u64,
    peer_parts: &[bool],
) -> Result<Vec<(u64, u64)>, PeerOutcome> {
    if chunks.is_complete() {
        return Err(PeerOutcome::Finished);
    }
    let ranges = chunks.assign_blocks(peer_id, peer_parts, 3);
    if ranges.is_empty() && !chunks.awaits_data(peer_id) && !chunks.needs_any(peer_parts) {
        return Err(if chunks.awaits_verification(peer_parts) {
            PeerOutcome::Recheck
        } else {
            PeerOutcome::NothingNeeded
        });
    }
    Ok(ranges)
}

pub(crate) async fn peer_session(
    timeouts: PeerTimeouts,
    peer_id: u64,
    addr: SocketAddrV4,
    client_hash: [u8; 16],
    client_id: u32,
    client_port: u16,
    server_ip: u32,
    server_port: u16,
    file_hash: &[u8; 16],
    chunks: &Arc<Mutex<ChunkManager>>,
    completed: &Arc<AtomicU64>,
    cancel_token: &CancellationToken,
    proxy: risuko_http::ProxyConnector,
    throttle: &Throttle,
    queue: &mut dyn SlotQueue,
) -> Result<PeerOutcome, String> {
    let mut peer = PeerConnection::new_with_proxy(
        addr,
        client_hash,
        client_id,
        client_port,
        server_ip,
        server_port,
        proxy,
    );
    let (mut event_rx, _packet_tx) = tokio::select! {
        _ = cancel_token.cancelled() => return Err("cancelled".to_string()),
        result = peer.connect() => result?,
    };

    let mut got_hello = false;
    let mut large_file = false;
    let mut got_slot = false;
    let mut slot_requested = false;
    let mut peer_parts: Vec<bool> = Vec::new();
    let mut rejected: u32 = 0;
    let mut slot_retries: u32 = 0;
    let mut slot_lost = false;
    let mut queue_rank: Option<u16> = None;

    loop {
        let idle = if !got_hello {
            timeouts.handshake
        } else if got_slot {
            timeouts.transfer
        } else if slot_requested {
            timeouts.queue
        } else {
            timeouts.request
        };
        let event = tokio::select! {
            _ = cancel_token.cancelled() => return Err("cancelled".to_string()),
            event = tokio::time::timeout(idle, event_rx.recv()) => match event {
                Ok(event) => event,
                Err(_) => {
                    if std::mem::take(&mut slot_lost) {
                        if !queue.may_ask() {
                            return Ok(PeerOutcome::RateLimited);
                        }
                        slot_requested = true;
                        peer.request_slot(file_hash).await?;
                        continue;
                    }
                    let mut ranges = Vec::new();
                    if got_slot {
                        let mut cm = chunks.lock().await;
                        // a peer that still owes blocks has stalled
                        if !cm.awaits_data(peer_id) {
                            match refill(&mut cm, peer_id, &peer_parts) {
                                Ok(next) => ranges = next,
                                Err(outcome) => return Ok(outcome),
                            }
                        }
                    }
                    if let (false, Some(rank)) = (got_slot, queue_rank) {
                        return Ok(PeerOutcome::Queued(rank));
                    }
                    if ranges.is_empty() {
                        return Err("timed out waiting for peer".to_string());
                    }
                    peer.request_parts(file_hash, &ranges, large_file).await?;
                    continue;
                }
            },
        };
        match event {
            Some(PeerEvent::HelloAnswer(caps)) => {
                let file_size = chunks.lock().await.file_size();
                large_file = is_large_file(file_size);
                if !can_serve(file_size, &caps) {
                    return Ok(PeerOutcome::Finished);
                }
                got_hello = true;
                peer.request_file(file_hash).await?;
                peer.request_file_status(file_hash).await?;
                peer.request_hashset(file_hash).await?;
            }
            Some(PeerEvent::FileStatus {
                file_hash: fh,
                parts,
            }) => {
                if fh == *file_hash {
                    let (needs, verifying) = {
                        let manager = chunks.lock().await;
                        (
                            manager.needs_any(&parts),
                            manager.awaits_verification(&parts),
                        )
                    };
                    peer_parts = parts;
                    if needs && got_hello {
                        if !queue.may_ask() {
                            return Ok(PeerOutcome::RateLimited);
                        }
                        slot_requested = true;
                        peer.request_slot(file_hash).await?;
                    } else if verifying {
                        return Ok(PeerOutcome::Recheck);
                    } else {
                        return Ok(PeerOutcome::NothingNeeded);
                    }
                }
            }
            Some(PeerEvent::HashsetAnswer {
                file_hash: fh,
                hashes,
            }) => {
                if fh == *file_hash {
                    if !chunks.lock().await.set_chunk_hashes(hashes) {
                        return Err(BAD_HASHSET_ERROR.into());
                    }
                    verify_ready_parts(chunks, completed).await?;
                    if got_slot {
                        let next = refill(&mut *chunks.lock().await, peer_id, &peer_parts);
                        match next {
                            Ok(ranges) if ranges.is_empty() => {}
                            Ok(ranges) => {
                                peer.request_parts(file_hash, &ranges, large_file).await?
                            }
                            Err(outcome) => return Ok(outcome),
                        }
                    }
                }
            }
            Some(PeerEvent::SlotGiven) => {
                got_slot = true;
                slot_lost = false;
                queue_rank = None;
                let next = refill(&mut *chunks.lock().await, peer_id, &peer_parts);
                match next {
                    Ok(ranges) if ranges.is_empty() => {}
                    Ok(ranges) => peer.request_parts(file_hash, &ranges, large_file).await?,
                    Err(outcome) => return Ok(outcome),
                }
            }
            Some(PeerEvent::DataReceived {
                file_hash: fh,
                start,
                data,
            }) => {
                let wanted =
                    fh == *file_hash && block_wanted(chunks, peer_id, start, data.len()).await?;
                let accepted = if wanted {
                    tokio::select! {
                        _ = cancel_token.cancelled() => return Err("cancelled".to_string()),
                        _ = throttle.acquire(data.len()) => {}
                    }
                    write_block(chunks, peer_id, start, data).await?
                } else {
                    false
                };
                if accepted {
                    rejected = 0;
                    slot_retries = 0;
                } else {
                    rejected += 1;
                    if rejected > MAX_PEER_REJECTED_PACKETS {
                        return Err(UNREQUESTED_DATA_ERROR.into());
                    }
                }
                verify_ready_parts(chunks, completed).await?;

                let next = {
                    let mut cm = chunks.lock().await;
                    completed.store(cm.completed_length(), Ordering::Relaxed);
                    if cm.is_banned(peer_id) {
                        return Err(CORRUPT_DATA_ERROR.into());
                    }
                    if got_slot {
                        refill(&mut cm, peer_id, &peer_parts)
                    } else if cm.is_complete() {
                        Err(PeerOutcome::Finished)
                    } else {
                        Ok(Vec::new())
                    }
                };

                match next {
                    Ok(ranges) if ranges.is_empty() => {}
                    Ok(ranges) => peer.request_parts(file_hash, &ranges, large_file).await?,
                    Err(outcome) => return Ok(outcome),
                }
            }
            Some(PeerEvent::SlotTaken) => {
                got_slot = false;
                queue_rank = None;
                chunks.lock().await.release_peer(peer_id);
                slot_retries += 1;
                if slot_retries > MAX_SLOT_RETRIES {
                    return Err("peer keeps revoking the upload slot".into());
                }
                // eMule puts us back in its queue itself, only a peer that does not say so is asked
                slot_requested = false;
                slot_lost = true;
            }
            Some(PeerEvent::NoFile) => return Ok(PeerOutcome::Finished),
            Some(PeerEvent::QueueRanking(rank)) => {
                tracing::debug!("[ed2k] Peer {} queue rank: {}", addr, rank);
                if !got_slot {
                    slot_requested = true;
                    slot_lost = false;
                    queue_rank = Some(rank);
                    queue.joined();
                }
            }
            Some(PeerEvent::Disconnected(reason)) => {
                if let (false, Some(rank)) = (got_slot, queue_rank) {
                    return Ok(PeerOutcome::Queued(rank));
                }
                if slot_lost {
                    return Ok(PeerOutcome::Queued(u16::MAX));
                }
                return Err(format!("disconnected: {:?}", reason));
            }
            None => {
                return Ok(match (got_slot, queue_rank) {
                    (false, Some(rank)) => PeerOutcome::Queued(rank),
                    _ if slot_lost => PeerOutcome::Queued(u16::MAX),
                    _ => PeerOutcome::Finished,
                })
            }
        }
    }
}

#[cfg(test)]
mod tests {
    fn two_part_fixture() -> (Vec<u8>, Vec<[u8; 16]>, [u8; 16]) {
        let size = ED2K_CHUNK_SIZE as usize + 1000;
        let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        let hashes = vec![
            super::super::md4::md4(&data[..ED2K_CHUNK_SIZE as usize]),
            super::super::md4::md4(&data[ED2K_CHUNK_SIZE as usize..]),
        ];
        let concat: Vec<u8> = hashes.iter().flatten().copied().collect();
        (data, hashes, super::super::md4::md4(&concat))
    }

    async fn resumed(
        dir: &Path,
        data: &[u8],
        file_hash: [u8; 16],
        met: &partial::Met,
    ) -> ChunkManager {
        let fin = dir.join("f.bin");
        std::fs::write(partial::part_path(&fin), data).unwrap();
        let mut cm = ChunkManager::new(partial::part_path(&fin), data.len() as u64)
            .with_file_hash(file_hash);
        cm.init_file().await.unwrap();
        restore_verified_parts(&mut cm, met, &CancellationToken::new()).await;
        cm
    }

    #[tokio::test]
    async fn resume_restores_only_parts_listed_as_verified() {
        let (data, hashes, fh) = two_part_fixture();
        let dir = tempfile::tempdir().unwrap();
        let met = partial::Met::new(fh, data.len() as u64, Some(&hashes), vec![0]);
        let cm = resumed(dir.path(), &data, fh, &met).await;
        assert_eq!(cm.completed_length(), ED2K_CHUNK_SIZE);
        assert!(!cm.is_complete());
    }

    #[tokio::test]
    async fn resume_rehashes_and_drops_damaged_verified_parts() {
        let (mut data, hashes, fh) = two_part_fixture();
        data[10] ^= 0xff;
        let dir = tempfile::tempdir().unwrap();
        let met = partial::Met::new(fh, data.len() as u64, Some(&hashes), vec![0, 1]);
        let cm = resumed(dir.path(), &data, fh, &met).await;
        assert_eq!(cm.completed_length(), 1000);
    }

    #[tokio::test]
    async fn resume_with_all_parts_verified_is_complete() {
        let (data, hashes, fh) = two_part_fixture();
        let dir = tempfile::tempdir().unwrap();
        let met = partial::Met::new(fh, data.len() as u64, Some(&hashes), vec![0, 1, 7, 1]);
        let cm = resumed(dir.path(), &data, fh, &met).await;
        assert!(cm.is_complete());
        assert_eq!(cm.completed_length(), data.len() as u64);
    }

    #[tokio::test]
    async fn resume_ignores_a_hashset_that_does_not_chain() {
        let (data, mut hashes, fh) = two_part_fixture();
        hashes[0][0] ^= 1;
        let dir = tempfile::tempdir().unwrap();
        let met = partial::Met::new(fh, data.len() as u64, Some(&hashes), vec![0, 1]);
        let cm = resumed(dir.path(), &data, fh, &met).await;
        assert_eq!(cm.completed_length(), 0);
    }

    #[tokio::test]
    async fn verified_parts_are_persisted_and_survive_a_restart() {
        let (data, hashes, fh) = two_part_fixture();
        let dir = tempfile::tempdir().unwrap();
        let fin = dir.path().join("f.bin");
        let met_path = partial::met_path(&fin);
        let cancel = CancellationToken::new();
        let mut cm = ChunkManager::new(partial::part_path(&fin), data.len() as u64)
            .with_file_hash(fh)
            .with_met(met_path.clone(), cancel.clone());
        cm.init_file().await.unwrap();
        assert!(cm.set_chunk_hashes(hashes));
        cm.restore_verified(1);
        cm.finish_verify(0, true);
        let (path, met) = cm.take_met_save().unwrap();
        assert_eq!(path, met_path);
        assert_eq!(met.verified, vec![0, 1]);
        assert!(cm.take_met_save().is_none());
        cm.finish_verify(0, true);
        cancel.cancel();
        assert!(cm.take_met_save().is_none());
    }

    #[tokio::test]
    async fn verify_ready_parts_defers_met_save_while_verification_is_active() {
        let (data, hashes, fh) = two_part_fixture();
        let dir = tempfile::tempdir().unwrap();
        let fin = dir.path().join("f.bin");
        let part_path = partial::part_path(&fin);
        let met_path = partial::met_path(&fin);
        let cancel = CancellationToken::new();
        let mut cm = ChunkManager::new(part_path, data.len() as u64)
            .with_file_hash(fh)
            .with_met(met_path.clone(), cancel);
        cm.init_file().await.unwrap();
        assert!(cm.set_chunk_hashes(hashes));

        // Mark part 0 as already verified (met_dirty = true) and part 1 as actively verifying
        cm.finish_verify(0, true);
        let part1_ranges = cm.assign_blocks(1, &[false, true], 100);
        assert!(!part1_ranges.is_empty());
        let chunks = Arc::new(Mutex::new(cm));
        for (start, end) in part1_ranges {
            assert!(write_block(
                &chunks,
                1,
                start,
                data[start as usize..end as usize].to_vec()
            )
            .await
            .unwrap());
        }
        let jobs = chunks.lock().await.take_verify_jobs();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].index, 1);

        let completed = AtomicU64::new(0);
        verify_ready_parts(&chunks, &completed).await.unwrap();
        assert!(
            !met_path.exists(),
            "intermediate .met save must be deferred while part 1 is still verifying"
        );
        assert!(chunks.lock().await.has_pending_met_save());

        chunks.lock().await.finish_verify(1, true);
        verify_ready_parts(&chunks, &completed).await.unwrap();

        let link = Ed2kFileLink {
            file_name: "f.bin".into(),
            file_size: data.len() as u64,
            file_hash: hex::encode(fh),
            file_hash_bytes: fh,
            sources: Vec::new(),
        };
        let saved = partial::load_met(&met_path, &link).expect("met should be saved after verify");
        assert_eq!(saved.verified, vec![0, 1]);
    }

    #[tokio::test]
    async fn verify_ready_parts_rechecks_active_verify_after_waiting_for_save_lock() {
        let (data, hashes, fh) = two_part_fixture();
        let dir = tempfile::tempdir().unwrap();
        let fin = dir.path().join("f.bin");
        let part_path = partial::part_path(&fin);
        let met_path = partial::met_path(&fin);
        let cancel = CancellationToken::new();
        let mut cm = ChunkManager::new(part_path, data.len() as u64)
            .with_file_hash(fh)
            .with_met(met_path.clone(), cancel);
        cm.init_file().await.unwrap();
        assert!(cm.set_chunk_hashes(hashes));

        cm.finish_verify(0, true);
        let save_lock = cm.met_save_lock();
        let chunks = Arc::new(Mutex::new(cm));
        let completed = Arc::new(AtomicU64::new(0));

        let save_guard = save_lock.lock().await;
        let task = {
            let chunks = Arc::clone(&chunks);
            let completed = Arc::clone(&completed);
            tokio::spawn(async move { verify_ready_parts(&chunks, &completed).await })
        };
        timeout(Duration::from_secs(2), async {
            while Arc::strong_count(&save_lock) < 3 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("verify_ready_parts should acquire save_lock handle and wait");

        let part1_ranges = chunks.lock().await.assign_blocks(1, &[false, true], 100);
        assert!(!part1_ranges.is_empty());
        for (start, end) in part1_ranges {
            assert!(write_block(
                &chunks,
                1,
                start,
                data[start as usize..end as usize].to_vec()
            )
            .await
            .unwrap());
        }
        let jobs = chunks.lock().await.take_verify_jobs();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].index, 1);

        drop(save_guard);
        task.await.unwrap().unwrap();

        assert!(
            !met_path.exists(),
            "intermediate .met save must be deferred when verification starts while waiting for save_lock"
        );
        assert!(chunks.lock().await.has_pending_met_save());

        chunks.lock().await.finish_verify(1, true);
        verify_ready_parts(&chunks, &completed).await.unwrap();

        let link = Ed2kFileLink {
            file_name: "f.bin".into(),
            file_size: data.len() as u64,
            file_hash: hex::encode(fh),
            file_hash_bytes: fh,
            sources: Vec::new(),
        };
        let saved = partial::load_met(&met_path, &link).expect("met should be saved after verify");
        assert_eq!(saved.verified, vec![0, 1]);
    }

    #[tokio::test]
    async fn verify_ready_parts_flushes_pending_met_save_on_hash_error() {
        let (data, hashes, fh) = two_part_fixture();
        let dir = tempfile::tempdir().unwrap();
        let fin = dir.path().join("f.bin");
        let part_path = partial::part_path(&fin);
        let met_path = partial::met_path(&fin);
        let cancel = CancellationToken::new();
        let mut cm = ChunkManager::new(part_path.clone(), data.len() as u64)
            .with_file_hash(fh)
            .with_met(met_path.clone(), cancel);
        cm.init_file().await.unwrap();
        assert!(cm.set_chunk_hashes(hashes));

        cm.finish_verify(0, true);
        let part1_ranges = cm.assign_blocks(1, &[false, true], 100);
        assert!(!part1_ranges.is_empty());
        let chunks = Arc::new(Mutex::new(cm));
        for (start, end) in part1_ranges {
            assert!(write_block(
                &chunks,
                1,
                start,
                data[start as usize..end as usize].to_vec()
            )
            .await
            .unwrap());
        }

        // Truncate the .part file so hashing part 1 fails with UnexpectedEof across platforms
        std::fs::OpenOptions::new()
            .write(true)
            .open(&part_path)
            .unwrap()
            .set_len(0)
            .unwrap();

        let completed = AtomicU64::new(0);
        let err = verify_ready_parts(&chunks, &completed).await.unwrap_err();
        assert!(
            err.contains("Failed to hash part 1"),
            "unexpected error: {err}"
        );

        let link = Ed2kFileLink {
            file_name: "f.bin".into(),
            file_size: data.len() as u64,
            file_hash: hex::encode(fh),
            file_hash_bytes: fh,
            sources: Vec::new(),
        };
        let saved = partial::load_met(&met_path, &link)
            .expect("pending verified progress must be persisted even on a hash error");
        assert_eq!(saved.verified, vec![0]);
        assert!(!chunks.lock().await.has_pending_met_save());
        assert!(!chunks.lock().await.has_active_verify());
    }

    use super::super::protocol::{new_user_hash, Ed2kPacket};
    use super::super::share::ShareRegistry;
    use super::*;
    use std::collections::HashSet;
    use std::net::Ipv4Addr;
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::Semaphore as TestGate;
    use tokio::time::timeout;

    fn source_candidate(addr: SocketAddrV4, client_id: u32, server_ip: u32) -> SourceCandidate {
        source_candidate_from(SourceOrigin::Server, addr, client_id, server_ip)
    }

    fn source_candidate_from(
        origin: SourceOrigin,
        addr: SocketAddrV4,
        client_id: u32,
        server_ip: u32,
    ) -> SourceCandidate {
        SourceCandidate {
            addr,
            client_id,
            server_ip,
            server_port: 4661,
            origin,
        }
    }

    fn public_addr(index: usize) -> SocketAddrV4 {
        let third = (index / 254 + 1) as u8;
        let fourth = (index % 254 + 1) as u8;
        SocketAddrV4::new(Ipv4Addr::new(8, 8, third, fourth), 4000 + index as u16)
    }

    fn recording_dispatcher() -> (
        CandidateDispatcher,
        tokio::sync::mpsc::UnboundedReceiver<SourceCandidate>,
    ) {
        let (started_tx, started_rx) = mpsc::unbounded_channel();
        let dispatcher: CandidateDispatcher = Arc::new(move |candidate, permit| {
            let _ = started_tx.send(candidate);
            drop(permit);
        });
        (dispatcher, started_rx)
    }

    fn gated_dispatcher(
        gate: Arc<TestGate>,
        active: Arc<AtomicUsize>,
    ) -> (
        CandidateDispatcher,
        tokio::sync::mpsc::UnboundedReceiver<SourceCandidate>,
    ) {
        let (started_tx, started_rx) = mpsc::unbounded_channel();
        let dispatcher: CandidateDispatcher = Arc::new(move |candidate, permit| {
            active.fetch_add(1, Ordering::SeqCst);
            let _ = started_tx.send(candidate);
            let gate = gate.clone();
            let active = active.clone();
            tokio::spawn(async move {
                let _gate_permit = gate
                    .acquire_owned()
                    .await
                    .expect("test gate should remain open");
                active.fetch_sub(1, Ordering::SeqCst);
                drop(permit);
            });
        });
        (dispatcher, started_rx)
    }

    #[tokio::test]
    async fn finish_kad_lookup_cancels_and_joins_the_collector() {
        let cancel = CancellationToken::new();
        let task_cancel = cancel.clone();
        let (finished_tx, finished_rx) = tokio::sync::oneshot::channel();
        let mut task = Some(tokio::spawn(async move {
            task_cancel.cancelled().await;
            let _ = finished_tx.send(());
        }));

        finish_kad_lookup(&cancel, &mut task).await;

        assert!(cancel.is_cancelled());
        assert!(task.is_none());
        finished_rx.await.expect("collector completed");
    }

    #[test]
    fn server_sources_skip_low_ids_and_our_own_listener() {
        let own = u32::from_le_bytes([8, 8, 8, 8]);
        assert!(!is_foreign_high_id_source(own, 4662, own, 4662));
        assert!(is_foreign_high_id_source(own, 4663, own, 4662));
        assert!(is_foreign_high_id_source(own, 4662, 1234, 4662));
        assert!(!is_foreign_high_id_source(1234, 4662, own, 4662));
    }

    #[tokio::test]
    async fn kad_collector_drains_buffered_sources_after_status_closes() {
        let cancel = CancellationToken::new();
        let (dispatcher, mut started) = recording_dispatcher();
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 1, 1, dispatcher);
        let (source_tx, source_rx) = mpsc::channel(1);
        let (status_tx, status_rx) = tokio::sync::watch::channel(KadLookupStatus::default());
        let addr = public_addr(1);
        source_tx
            .send(super::super::kad::KadSource {
                client_hash: [1; 16],
                addr,
            })
            .await
            .expect("source receiver should be open");
        drop(source_tx);
        drop(status_tx);

        let completion = tokio::spawn(async { Ok::<(), super::super::kad::KadError>(()) });
        let kad_status = Arc::new(risuko_util::sync::Mutex::new(None));
        collect_kad_sources(
            source_rx, status_rx, completion, scheduler, kad_status, [9; 16],
        )
        .await;

        assert_eq!(
            timeout(Duration::from_secs(1), started.recv())
                .await
                .expect("buffered Kad source should be dispatched")
                .expect("dispatcher should stay open")
                .addr,
            addr
        );
        cancel.cancel();
    }

    #[test]
    fn download_worker_guard_cancels_only_its_child_scope() {
        let parent = CancellationToken::new();
        let child = parent.child_token();
        {
            let _guard = DownloadWorkerGuard(child.clone());
        }

        assert!(child.is_cancelled());
        assert!(!parent.is_cancelled());
    }

    async fn run_unreachable(
        link: &Ed2kFileLink,
        target: &Path,
        kad_status: Arc<risuko_util::sync::Mutex<Option<KadLookupStatus>>>,
    ) -> Result<Ed2kCompleted, String> {
        run_ed2k_download_with_proxy(
            link,
            partial::PathClaim::acquire(target).unwrap(),
            true,
            vec!["127.0.0.1:1".into()],
            4662,
            None,
            None,
            kad_status,
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU32::new(0)),
            CancellationToken::new(),
            risuko_http::ProxyConnector::direct(),
            Throttle::unlimited(),
            None,
        )
        .await
    }

    #[tokio::test]
    async fn a_new_partial_records_its_owner_before_any_part_verifies() {
        let directory = tempfile::tempdir().unwrap();
        let link = super::super::parse_ed2k_link(
            "ed2k://|file|test.bin|1|0123456789abcdef0123456789abcdef|/",
        )
        .unwrap();
        let fin = directory.path().join("test.bin");
        let kad_status = Arc::new(risuko_util::sync::Mutex::new(None));
        assert!(run_unreachable(&link, &fin, kad_status).await.is_err());
        assert!(partial::part_path(&fin).exists());
        assert!(partial::load_met(&partial::met_path(&fin), &link).is_some());
    }

    #[tokio::test]
    async fn a_partial_without_a_record_is_never_deleted() {
        let directory = tempfile::tempdir().unwrap();
        let link = super::super::parse_ed2k_link(
            "ed2k://|file|test.bin|1|0123456789abcdef0123456789abcdef|/",
        )
        .unwrap();
        let fin = directory.path().join("test.bin");
        std::fs::write(partial::part_path(&fin), b"foreign").unwrap();
        let kad_status = Arc::new(risuko_util::sync::Mutex::new(None));
        let error = run_unreachable(&link, &fin, kad_status).await.unwrap_err();
        assert!(error.contains("belongs to another download"));
        assert_eq!(std::fs::read(partial::part_path(&fin)).unwrap(), b"foreign");
        assert!(!partial::met_path(&fin).exists());
    }

    #[tokio::test]
    async fn unavailable_kad_preserves_the_initial_failure_diagnostic() {
        let directory = tempfile::tempdir().unwrap();
        let link = super::super::parse_ed2k_link(
            "ed2k://|file|test.bin|1|0123456789abcdef0123456789abcdef|/",
        )
        .unwrap();
        let kad_status = Arc::new(risuko_util::sync::Mutex::new(Some(KadLookupStatus {
            state: KadState::Error,
            queried_nodes: 0,
            discovered_sources: 0,
            contacts: 0,
            error: Some("UDP port is already in use".into()),
        })));

        let result = run_unreachable(
            &link,
            &directory.path().join("test.bin"),
            kad_status.clone(),
        )
        .await;

        assert!(result.is_err());
        let status = kad_status.lock();
        assert_eq!(
            status.as_ref().map(|status| status.state),
            Some(KadState::Error)
        );
        assert_eq!(
            status.as_ref().and_then(|status| status.error.as_deref()),
            Some("UDP port is already in use")
        );
    }

    #[tokio::test]
    async fn source_scheduler_deduplicates_link_server_and_kad_candidates() {
        let cancel = CancellationToken::new();
        let (dispatcher, mut started) = recording_dispatcher();
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 8, 64, dispatcher);
        let addr = public_addr(1);

        assert!(scheduler.submit(source_candidate_from(SourceOrigin::Link, addr, 0, 0)));
        assert!(!scheduler.submit(source_candidate_from(
            SourceOrigin::Server,
            addr,
            123,
            0x0102_0304,
        )));
        assert!(!scheduler.submit(source_candidate_from(SourceOrigin::Kad, addr, 0, 0)));

        let dispatched = timeout(Duration::from_secs(1), started.recv())
            .await
            .expect("link source should be dispatched")
            .expect("dispatcher should stay open");
        assert_eq!(dispatched.addr, addr);
        assert!(timeout(Duration::from_millis(25), started.recv())
            .await
            .is_err());

        cancel.cancel();
    }

    #[tokio::test]
    async fn source_scheduler_rejects_non_global_kad_endpoints_only() {
        let cancel = CancellationToken::new();
        let (dispatcher, mut started) = recording_dispatcher();
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 8, 64, dispatcher);
        let invalid = [
            SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, 4662),
            SocketAddrV4::new(Ipv4Addr::new(0, 1, 2, 3), 4662),
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4662),
            SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 4662),
            SocketAddrV4::new(Ipv4Addr::new(172, 16, 0, 1), 4662),
            SocketAddrV4::new(Ipv4Addr::new(192, 168, 0, 1), 4662),
            SocketAddrV4::new(Ipv4Addr::new(192, 0, 0, 1), 4662),
            SocketAddrV4::new(Ipv4Addr::new(192, 88, 99, 1), 4662),
            SocketAddrV4::new(Ipv4Addr::new(198, 18, 0, 1), 4662),
            SocketAddrV4::new(Ipv4Addr::new(198, 19, 0, 1), 4662),
            SocketAddrV4::new(Ipv4Addr::new(224, 0, 0, 1), 4662),
            SocketAddrV4::new(Ipv4Addr::new(240, 0, 0, 1), 4662),
            SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 0),
        ];

        for addr in invalid {
            assert!(
                !usable_source_addr(addr),
                "unexpected usable endpoint {addr}"
            );
            assert!(!scheduler.submit(source_candidate_from(SourceOrigin::Kad, addr, 0, 0)));
        }
        assert!(usable_source_addr(SocketAddrV4::new(
            Ipv4Addr::new(8, 8, 8, 8),
            4662,
        )));

        assert!(all_servers_loopback(&["127.0.0.1:4661".into()]));
        assert!(all_servers_loopback(&["[::1]:4661".into()]));
        assert!(!all_servers_loopback(&[]));
        assert!(!all_servers_loopback(&["127.example.com:4661".into()]));
        assert!(!all_servers_loopback(&["127.0.0.1".into()]));
        assert!(!all_servers_loopback(&[
            "127.0.0.1:4661".into(),
            "1.2.3.4:4661".into(),
        ]));
        assert!(!usable_source_addr_for_origin(
            SourceOrigin::Link,
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4662),
            false,
            all_servers_loopback(&["127.example.com:4661".into()]),
        ));
        assert!(usable_source_addr_for_origin(
            SourceOrigin::Link,
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4662),
            false,
            all_servers_loopback(&["127.0.0.1:1".into()]),
        ));

        let link_addr = SocketAddrV4::new(Ipv4Addr::new(10, 0, 0, 1), 4662);
        let server_addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, 4663);
        assert!(scheduler.submit(source_candidate_from(SourceOrigin::Link, link_addr, 0, 0,)));
        assert!(scheduler.submit(source_candidate_from(
            SourceOrigin::Server,
            server_addr,
            1,
            0x0102_0304,
        )));

        let dispatched = [
            timeout(Duration::from_secs(1), started.recv())
                .await
                .expect("link source should be dispatched")
                .expect("dispatcher should stay open")
                .addr,
            timeout(Duration::from_secs(1), started.recv())
                .await
                .expect("server source should be dispatched")
                .expect("dispatcher should stay open")
                .addr,
        ]
        .into_iter()
        .collect::<HashSet<_>>();
        assert_eq!(dispatched, HashSet::from([link_addr, server_addr]));
        cancel.cancel();
    }

    #[tokio::test]
    async fn source_scheduler_allows_retry_after_queue_full() {
        let cancel = CancellationToken::new();
        let gate = Arc::new(TestGate::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let (dispatcher, mut started) = gated_dispatcher(gate.clone(), active.clone());
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 1, 1, dispatcher);
        let first = source_candidate(public_addr(1), 0, 0);

        assert!(scheduler.submit(first));
        assert_eq!(
            timeout(Duration::from_secs(1), started.recv())
                .await
                .expect("first candidate should start")
                .expect("dispatcher should stay open")
                .addr,
            first.addr
        );
        let mut accepted = Vec::new();
        let rejected = loop {
            let candidate = source_candidate(public_addr(accepted.len() + 2), 0, 0);
            if scheduler.submit(candidate) {
                accepted.push(candidate);
            } else {
                break candidate;
            }
        };
        assert!(!accepted.is_empty());

        gate.add_permits(1);
        let accepted_addresses: HashSet<SocketAddrV4> =
            accepted.iter().map(|candidate| candidate.addr).collect();
        for _ in &accepted {
            let started_candidate = timeout(Duration::from_secs(1), started.recv())
                .await
                .expect("queued candidate should start after permit release")
                .expect("dispatcher should stay open");
            assert!(accepted_addresses.contains(&started_candidate.addr));
            gate.add_permits(1);
        }
        timeout(Duration::from_secs(1), async {
            while active.load(Ordering::SeqCst) != 0 {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("all accepted candidates should release their permits");

        assert!(scheduler.submit(rejected));
        gate.add_permits(1);
        assert_eq!(
            timeout(Duration::from_secs(1), started.recv())
                .await
                .expect("retried candidate should start")
                .expect("dispatcher should stay open")
                .addr,
            rejected.addr
        );
        gate.add_permits(1);
        cancel.cancel();
    }

    #[tokio::test]
    async fn source_scheduler_caps_active_dials_at_64() {
        let cancel = CancellationToken::new();
        let gate = Arc::new(TestGate::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let (dispatcher, mut started) = gated_dispatcher(gate.clone(), active.clone());
        let scheduler = SourceScheduler::with_dispatcher(
            cancel.clone(),
            MAX_ACTIVE_PEER_DIALS + 1,
            MAX_ACTIVE_PEER_DIALS,
            dispatcher,
        );

        for index in 0..=MAX_ACTIVE_PEER_DIALS {
            assert!(scheduler.submit(source_candidate(public_addr(index), 0, 0)));
        }
        for _ in 0..MAX_ACTIVE_PEER_DIALS {
            timeout(Duration::from_secs(1), started.recv())
                .await
                .expect("each of the first 64 candidates should start")
                .expect("dispatcher should stay open");
        }
        assert_eq!(active.load(Ordering::SeqCst), MAX_ACTIVE_PEER_DIALS);
        assert!(timeout(Duration::from_millis(25), started.recv())
            .await
            .is_err());

        gate.add_permits(MAX_ACTIVE_PEER_DIALS);
        let overflow = timeout(Duration::from_secs(1), started.recv())
            .await
            .expect("the 65th candidate should start after a permit releases")
            .expect("dispatcher should stay open");
        assert_eq!(overflow.addr, public_addr(MAX_ACTIVE_PEER_DIALS));
        gate.add_permits(1);
        cancel.cancel();
    }

    #[tokio::test]
    async fn source_scheduler_cancellation_drops_waiting_candidates() {
        let cancel = CancellationToken::new();
        let gate = Arc::new(TestGate::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let (dispatcher, mut started) = gated_dispatcher(gate.clone(), active);
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 2, 1, dispatcher);
        let first = source_candidate(public_addr(1), 0, 0);
        let waiting = source_candidate(public_addr(2), 0, 0);

        assert!(scheduler.submit(first));
        assert_eq!(
            timeout(Duration::from_secs(1), started.recv())
                .await
                .expect("first candidate should start")
                .expect("dispatcher should stay open")
                .addr,
            first.addr
        );
        assert!(scheduler.submit(waiting));

        tokio::task::yield_now().await;
        cancel.cancel();
        assert!(matches!(
            timeout(Duration::from_millis(100), started.recv()).await,
            Err(_) | Ok(None)
        ));
        gate.add_permits(1);
    }

    #[tokio::test]
    async fn source_scheduler_wakes_the_fallback_wait_after_dispatch() {
        let cancel = CancellationToken::new();
        let (dispatcher, _started) = recording_dispatcher();
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 1, 1, dispatcher);

        assert!(scheduler.submit(source_candidate(public_addr(1), 0, 0)));
        timeout(Duration::from_secs(1), scheduler.wake.notified())
            .await
            .expect("dispatching a source should wake the waiter");
        assert!(scheduler.is_idle());
        cancel.cancel();
    }

    #[tokio::test]
    async fn source_scheduler_keeps_queued_work_visible_until_dispatch() {
        let cancel = CancellationToken::new();
        let (dispatcher, _started) = recording_dispatcher();
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 1, 0, dispatcher);

        assert!(scheduler.submit(source_candidate(public_addr(1), 0, 0)));
        assert!(!scheduler.is_idle());
        tokio::task::yield_now().await;
        assert!(!scheduler.is_idle());

        cancel.cancel();
    }

    #[tokio::test]
    async fn source_scheduler_dispatches_server_and_kad_sources_in_parallel() {
        let cancel = CancellationToken::new();
        let gate = Arc::new(TestGate::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let (dispatcher, mut started) = gated_dispatcher(gate.clone(), active.clone());
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 2, 2, dispatcher);
        let server_source = source_candidate(public_addr(1), 0x0102_0304, 0x0506_0708);
        let kad_source = source_candidate(public_addr(2), 0, 0);

        let (server_accepted, kad_accepted) = tokio::join!(
            {
                let scheduler = scheduler.clone();
                async move { scheduler.submit(server_source) }
            },
            {
                let scheduler = scheduler.clone();
                async move { scheduler.submit(kad_source) }
            },
        );
        assert!(server_accepted);
        assert!(kad_accepted);

        let first = timeout(Duration::from_secs(1), started.recv())
            .await
            .expect("server/Kad candidates should be dispatched")
            .expect("dispatcher should stay open");
        let second = timeout(Duration::from_secs(1), started.recv())
            .await
            .expect("server/Kad candidates should be dispatched in parallel")
            .expect("dispatcher should stay open");
        let addresses = [first.addr, second.addr]
            .into_iter()
            .collect::<HashSet<_>>();
        assert_eq!(addresses.len(), 2);
        assert_eq!(active.load(Ordering::SeqCst), 2);

        gate.add_permits(2);
        cancel.cancel();
    }

    #[test]
    fn large_files_only_go_to_capable_peers() {
        let plain = PeerCaps::default();
        let capable = PeerCaps {
            misc_options2: MISC2_LARGE_FILES,
            ..PeerCaps::default()
        };
        let big = u64::from(u32::MAX) + 1;
        assert!(can_serve(OLD_MAX_FILE_SIZE, &plain));
        assert!(!can_serve(OLD_MAX_FILE_SIZE + 1, &plain));
        assert!(!can_serve(big, &plain));
        assert!(can_serve(big, &capable));
        assert!(can_serve(1000, &capable));
        assert!(!is_large_file(1000));
        assert!(is_large_file(big));
        let r = [(0u64, 100u64)];
        let a = super::super::protocol::build_request_parts(&[0; 16], &r, is_large_file(1000));
        let b = super::super::protocol::build_request_parts(&[0; 16], &r, is_large_file(big));
        assert_eq!(a.unwrap().opcode, OP_REQUEST_PARTS);
        assert_eq!(b.unwrap().opcode, OP_REQUEST_PARTS_I64);
    }

    fn queued_candidate(index: usize) -> SourceCandidate {
        source_candidate(public_addr(index), 0, 0)
    }

    #[tokio::test(start_paused = true)]
    async fn queued_source_is_reasked_after_the_delay_and_not_before() {
        let cancel = CancellationToken::new();
        let (dispatcher, mut started) = recording_dispatcher();
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 4, 4, dispatcher);
        let candidate = queued_candidate(1);
        assert!(scheduler.submit(candidate));
        started.recv().await.expect("first dial");
        assert!(scheduler.is_idle());

        assert!(scheduler.queued.add(
            candidate,
            Some(9),
            Some(Instant::now()),
            FILE_REASK_INTERVAL
        ));
        assert!(!scheduler.is_idle());
        assert!(!scheduler.submit(candidate));

        tokio::time::sleep(FILE_REASK_INTERVAL - Duration::from_secs(1)).await;
        assert!(started.try_recv().is_err());

        tokio::time::sleep(Duration::from_secs(2)).await;
        let again = started.recv().await.expect("re-ask dial");
        assert_eq!(again.addr, candidate.addr);
        assert!(scheduler.is_idle());
        cancel.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn a_source_with_nothing_needed_is_dialled_again_after_the_reask_delay() {
        let cancel = CancellationToken::new();
        let (dispatcher, mut started) = recording_dispatcher();
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 4, 4, dispatcher);
        let candidate = queued_candidate(1);
        assert!(scheduler.submit(candidate));
        started.recv().await.expect("first dial");

        let delay = reask_delay();
        let requeued = scheduler.queued.add(candidate, None, None, delay);
        let end = session_end(&Ok(PeerOutcome::NothingNeeded), requeued);
        assert_eq!(end, SessionEnd::Requeued);
        end_session(&scheduler, candidate.addr, end, Instant::now());
        assert!(!scheduler.submit(candidate));

        tokio::time::sleep(delay - Duration::from_secs(1)).await;
        assert!(started.try_recv().is_err());

        tokio::time::sleep(Duration::from_secs(2)).await;
        let again = started.recv().await.expect("re-ask dial");
        assert_eq!(again.addr, candidate.addr);
        cancel.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn queued_sources_are_capped_by_the_source_limit() {
        let cancel = CancellationToken::new();
        let (dispatcher, _started) = recording_dispatcher();
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 2, 2, dispatcher);
        let delay = Duration::from_secs(60);
        let now = Some(Instant::now());
        assert!(scheduler
            .queued
            .add(queued_candidate(1), Some(1), now, delay));
        assert!(scheduler
            .queued
            .add(queued_candidate(2), Some(2), now, delay));
        assert!(!scheduler
            .queued
            .add(queued_candidate(3), Some(3), now, delay));
        assert!(scheduler
            .queued
            .add(queued_candidate(1), Some(4), now, delay));
        assert_eq!(scheduler.queued.sources.lock().len(), 2);
        assert_eq!(
            scheduler.queued.sources.lock()[&public_addr(1)].rank,
            Some(4)
        );
        cancel.cancel();
    }

    #[tokio::test(start_paused = true)]
    async fn reask_waits_for_dial_queue_room_without_blocking() {
        let cancel = CancellationToken::new();
        let gate = Arc::new(TestGate::new(0));
        let active = Arc::new(AtomicUsize::new(0));
        let (dispatcher, mut started) = gated_dispatcher(gate.clone(), active);
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 1, 1, dispatcher);
        assert!(scheduler.submit(queued_candidate(1)));
        started.recv().await.expect("first dial");
        assert!(scheduler.submit(queued_candidate(2)));
        tokio::task::yield_now().await;
        assert!(scheduler.submit(queued_candidate(3)));

        assert!(scheduler.queued.add(
            queued_candidate(4),
            Some(1),
            Some(Instant::now()),
            Duration::from_secs(1)
        ));
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(scheduler.queued.sources.lock().len(), 1);

        gate.add_permits(8);
        tokio::time::sleep(REASK_BACKOFF + Duration::from_secs(1)).await;
        let mut dialled = Vec::new();
        while dialled.len() < 3 {
            match timeout(Duration::from_secs(1), started.recv()).await {
                Ok(Some(c)) => dialled.push(c.addr),
                _ => break,
            }
        }
        assert!(dialled.contains(&public_addr(4)));
        assert!(scheduler.queued.is_empty());
        cancel.cancel();
    }

    #[test]
    fn reask_delay_stays_within_emule_filereasktime_plus_jitter() {
        for _ in 0..64 {
            let d = reask_delay();
            assert!(d >= FILE_REASK_INTERVAL);
            assert!(d <= FILE_REASK_INTERVAL + Duration::from_secs(FILE_REASK_JITTER_SECS));
        }
    }

    fn end_session(scheduler: &SourceScheduler, addr: SocketAddrV4, end: SessionEnd, now: Instant) {
        scheduler.sources.lock().record_end(addr, end, now);
    }

    #[tokio::test]
    async fn failed_source_is_accepted_again_after_a_doubling_delay() {
        let cancel = CancellationToken::new();
        let (dispatcher, _started) = recording_dispatcher();
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 16, 16, dispatcher);
        let candidate = queued_candidate(1);
        let second = Duration::from_secs(1);
        let t0 = Instant::now();

        assert!(scheduler.submit_at(candidate, t0));
        end_session(&scheduler, candidate.addr, SessionEnd::Failed, t0);
        assert!(!scheduler.submit_at(candidate, t0));
        assert!(!scheduler.submit_at(candidate, t0 + SOURCE_RETRY_BASE - second));

        let t1 = t0 + SOURCE_RETRY_BASE;
        assert!(scheduler.submit_at(candidate, t1));
        end_session(&scheduler, candidate.addr, SessionEnd::Failed, t1);
        assert!(!scheduler.submit_at(candidate, t1));
        assert!(!scheduler.submit_at(candidate, t1 + 2 * SOURCE_RETRY_BASE - second));
        assert!(scheduler.submit_at(candidate, t1 + 2 * SOURCE_RETRY_BASE));
        cancel.cancel();
    }

    #[test]
    fn source_retry_delay_doubles_up_to_the_cap() {
        assert_eq!(source_retry_delay(1), SOURCE_RETRY_BASE);
        assert_eq!(source_retry_delay(2), SOURCE_RETRY_BASE * 2);
        assert_eq!(source_retry_delay(3), SOURCE_RETRY_BASE * 4);
        for failures in 0..=64 {
            assert!(source_retry_delay(failures) <= SOURCE_RETRY_MAX);
        }
        assert_eq!(source_retry_delay(u32::MAX), SOURCE_RETRY_MAX);
    }

    #[tokio::test]
    async fn source_is_refused_for_good_after_the_last_attempt_fails() {
        let cancel = CancellationToken::new();
        let (dispatcher, _started) = recording_dispatcher();
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 16, 16, dispatcher);
        let candidate = queued_candidate(1);
        let mut now = Instant::now();

        for _ in 0..MAX_SOURCE_ATTEMPTS {
            assert!(scheduler.submit_at(candidate, now));
            end_session(&scheduler, candidate.addr, SessionEnd::Failed, now);
            now += SOURCE_RETRY_MAX;
        }
        assert!(!scheduler.submit_at(candidate, now));
        assert!(!scheduler.submit_at(candidate, now + Duration::from_secs(7 * 24 * 3600)));
        cancel.cancel();
    }

    #[tokio::test]
    async fn a_successful_session_resets_the_failure_count() {
        let cancel = CancellationToken::new();
        let (dispatcher, _started) = recording_dispatcher();
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 16, 16, dispatcher);
        let candidate = queued_candidate(1);
        let mut now = Instant::now();

        for _ in 0..MAX_SOURCE_ATTEMPTS - 1 {
            assert!(scheduler.submit_at(candidate, now));
            end_session(&scheduler, candidate.addr, SessionEnd::Failed, now);
            now += SOURCE_RETRY_MAX;
        }
        assert!(scheduler.submit_at(candidate, now));
        end_session(&scheduler, candidate.addr, SessionEnd::Requeued, now);
        assert!(!scheduler.submit_at(candidate, now + SOURCE_RETRY_MAX));
        end_session(&scheduler, candidate.addr, SessionEnd::Failed, now);
        assert!(scheduler.submit_at(candidate, now + SOURCE_RETRY_BASE));
        end_session(
            &scheduler,
            candidate.addr,
            SessionEnd::Done,
            now + SOURCE_RETRY_BASE,
        );
        assert!(!scheduler.submit_at(candidate, now + SOURCE_RETRY_MAX * 4));
        cancel.cancel();
    }

    #[test]
    fn misconduct_ends_a_source_and_other_errors_count_as_failures() {
        for error in [
            BAD_HASHSET_ERROR,
            UNREQUESTED_DATA_ERROR,
            CORRUPT_DATA_ERROR,
        ] {
            assert_eq!(
                session_end(&Err(error.to_string()), false),
                SessionEnd::Done
            );
        }
        for error in [
            "timed out waiting for peer".to_string(),
            format!("disconnected: {:?}", Some("connection reset")),
            "peer keeps revoking the upload slot".to_string(),
            format!("{CORRUPT_DATA_ERROR} again"),
        ] {
            assert_eq!(session_end(&Err(error), false), SessionEnd::Failed);
        }
        assert_eq!(
            session_end(&Ok(PeerOutcome::Queued(3)), true),
            SessionEnd::Requeued
        );
        assert_eq!(
            session_end(&Ok(PeerOutcome::Queued(3)), false),
            SessionEnd::Done
        );
        assert_eq!(
            session_end(&Ok(PeerOutcome::Finished), false),
            SessionEnd::Done
        );
        assert_eq!(
            session_end(&Ok(PeerOutcome::NothingNeeded), true),
            SessionEnd::Requeued
        );
    }

    #[tokio::test]
    async fn a_misbehaving_source_is_refused_for_the_rest_of_the_download() {
        let cancel = CancellationToken::new();
        let (dispatcher, _started) = recording_dispatcher();
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 16, 16, dispatcher);
        let candidate = queued_candidate(1);
        let now = Instant::now();

        assert!(scheduler.submit_at(candidate, now));
        let end = session_end(&Err(CORRUPT_DATA_ERROR.to_string()), false);
        end_session(&scheduler, candidate.addr, end, now);
        assert!(!scheduler.submit_at(candidate, now + Duration::from_secs(7 * 24 * 3600)));
        cancel.cancel();
    }

    #[tokio::test]
    async fn pending_source_is_refused_however_late_it_is_offered_again() {
        let cancel = CancellationToken::new();
        let (dispatcher, _started) = recording_dispatcher();
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 16, 16, dispatcher);
        let candidate = queued_candidate(1);
        let now = Instant::now();

        assert!(scheduler.submit_at(candidate, now));
        assert!(!scheduler.submit_at(candidate, now + Duration::from_secs(365 * 24 * 3600)));
        cancel.cancel();
    }

    #[test]
    fn source_book_stays_within_its_cap_and_keeps_live_entries() {
        let mut book = SourceBook::new(4);
        let now = Instant::now();
        let [live, done, near, far] = [1, 2, 3, 4].map(public_addr);
        for addr in [live, done, near, far] {
            assert!(book.admit(addr, now));
        }
        book.record_end(done, SessionEnd::Done, now);
        book.record_end(near, SessionEnd::Failed, now);
        book.record_end(far, SessionEnd::Failed, now + Duration::from_secs(60));

        let newcomers = [5, 6, 7].map(public_addr);
        assert!(book.admit(newcomers[0], now));
        assert_eq!(book.states.len(), 4);
        assert!(!book.states.contains_key(&far));
        assert!(book.states.contains_key(&near));

        assert!(book.admit(newcomers[1], now));
        assert_eq!(book.states.len(), 4);
        assert!(!book.states.contains_key(&near));
        assert!(book.states.contains_key(&done));

        assert!(book.admit(newcomers[2], now));
        assert_eq!(book.states.len(), 4);
        assert!(!book.states.contains_key(&done));

        assert!(!book.admit(public_addr(8), now));
        assert_eq!(book.states.len(), 4);
        assert!(book.states.contains_key(&live));
        assert!(newcomers.iter().all(|addr| book.states.contains_key(addr)));
    }

    #[tokio::test]
    async fn a_full_dial_queue_refuses_a_source_without_evicting_another() {
        let cancel = CancellationToken::new();
        let (dispatcher, _started) = recording_dispatcher();
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 1, 0, dispatcher);
        let now = Instant::now();
        assert!(scheduler.submit_at(queued_candidate(1), now));
        {
            let mut book = scheduler.sources.lock();
            let failed = SourceState::Failed {
                failures: 1,
                retry_at: now + SOURCE_RETRY_BASE,
            };
            let mut index = 2;
            while book.states.len() < MAX_TRACKED_SOURCES {
                book.states.insert(public_addr(index), failed);
                index += 1;
            }
        }
        let before = scheduler.sources.lock().states.clone();

        assert!(!scheduler.submit_at(queued_candidate(MAX_TRACKED_SOURCES + 10), now));
        assert_eq!(scheduler.sources.lock().states, before);
        cancel.cancel();
    }

    #[test]
    fn kad_relookup_follows_the_interval_or_sustained_idleness() {
        let finished = Instant::now();
        let second = Duration::from_secs(1);
        let minute = Duration::from_secs(60);

        assert!(!kad_relookup_due(finished, None, finished));
        assert!(!kad_relookup_due(
            finished,
            None,
            finished + KAD_RELOOKUP_INTERVAL - second
        ));
        assert!(kad_relookup_due(
            finished,
            None,
            finished + KAD_RELOOKUP_INTERVAL
        ));

        assert!(!kad_relookup_due(
            finished,
            Some(finished),
            finished + KAD_IDLE_RELOOKUP_DELAY - second
        ));
        assert!(kad_relookup_due(
            finished,
            Some(finished),
            finished + KAD_IDLE_RELOOKUP_DELAY
        ));

        let idle = finished + 10 * minute;
        assert!(!kad_relookup_due(
            finished,
            Some(idle),
            idle + KAD_IDLE_RELOOKUP_DELAY - second
        ));
        assert!(kad_relookup_due(
            finished,
            Some(idle),
            idle + KAD_IDLE_RELOOKUP_DELAY
        ));
        assert!(!kad_relookup_due(
            finished,
            Some(finished - 10 * minute),
            finished + second
        ));
    }

    enum FakePeerEnd {
        Close,
        Hold,
    }

    async fn fake_queueing_peer(rank: u16, end: FakePeerEnd, file_hash: [u8; 16]) -> SocketAddrV4 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = match listener.local_addr().expect("addr") {
            std::net::SocketAddr::V4(a) => a,
            _ => unreachable!("bound to an IPv4 address"),
        };
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut buf = bytes::BytesMut::new();
            while stream.read_buf(&mut buf).await.is_ok_and(|n| n > 0) {
                while let Some(request) = Ed2kPacket::decode(&mut buf).expect("decode request") {
                    let reply = match (request.protocol, request.opcode) {
                        (PROTO_EDONKEY, OP_HELLO_CLIENT) => {
                            Ed2kPacket::new(PROTO_EDONKEY, OP_HELLO_ANSWER, vec![0; 26])
                        }
                        (PROTO_EDONKEY, OP_FILE_STATUS_REQUEST) if request.payload == file_hash => {
                            let mut status = file_hash.to_vec();
                            status.extend_from_slice(&2u16.to_le_bytes());
                            status.push(0b11);
                            Ed2kPacket::new(PROTO_EDONKEY, OP_FILE_STATUS, status)
                        }
                        (PROTO_EDONKEY, OP_SLOT_REQUEST) if request.payload == file_hash => {
                            Ed2kPacket::new(
                                PROTO_EMULE,
                                OP_EMULE_QUEUE_RANKING,
                                rank.to_le_bytes().to_vec(),
                            )
                        }
                        _ => continue,
                    };
                    if stream.write_all(&reply.encode()).await.is_err() {
                        return;
                    }
                    if request.opcode == OP_SLOT_REQUEST && matches!(end, FakePeerEnd::Close) {
                        return;
                    }
                }
            }
        });
        addr
    }

    async fn fake_sending_peer(file_hash: [u8; 16], blocks: Vec<(u64, Vec<u8>)>) -> SocketAddrV4 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = match listener.local_addr().expect("addr") {
            std::net::SocketAddr::V4(a) => a,
            _ => unreachable!("bound to an IPv4 address"),
        };
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut scratch = [0u8; 256];
            let _ = stream.read(&mut scratch).await;
            let mut status = file_hash.to_vec();
            status.extend_from_slice(&2u16.to_le_bytes());
            status.push(0b11);
            let mut packets = vec![
                Ed2kPacket::new(PROTO_EDONKEY, OP_HELLO_ANSWER, vec![0; 26]),
                Ed2kPacket::new(PROTO_EDONKEY, OP_FILE_STATUS, status),
                Ed2kPacket::new(PROTO_EDONKEY, OP_SLOT_GIVEN, Vec::new()),
            ];
            for (start, data) in blocks {
                let end = start + data.len() as u64;
                let mut payload = file_hash.to_vec();
                payload.extend_from_slice(&(start as u32).to_le_bytes());
                payload.extend_from_slice(&(end as u32).to_le_bytes());
                payload.extend_from_slice(&data);
                packets.push(Ed2kPacket::new(PROTO_EDONKEY, OP_SENDING_PART, payload));
            }
            packets.push(Ed2kPacket::new(
                PROTO_EDONKEY,
                OP_FILE_REQ_ANS_NOFILE,
                file_hash.to_vec(),
            ));
            for packet in packets {
                if stream.write_all(&packet.encode()).await.is_err() {
                    return;
                }
            }
            while stream
                .read(&mut scratch)
                .await
                .map(|n| n > 0)
                .unwrap_or(false)
            {}
        });
        addr
    }

    async fn fake_peer_offering(
        file_hash: [u8; 16],
        parts: u8,
        then: Vec<Ed2kPacket>,
    ) -> SocketAddrV4 {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = match listener.local_addr().expect("addr") {
            std::net::SocketAddr::V4(a) => a,
            _ => unreachable!("bound to an IPv4 address"),
        };
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut scratch = [0u8; 256];
            let _ = stream.read(&mut scratch).await;
            let mut status = file_hash.to_vec();
            status.extend_from_slice(&2u16.to_le_bytes());
            status.push(parts);
            let packets = [
                Ed2kPacket::new(PROTO_EDONKEY, OP_HELLO_ANSWER, vec![0; 26]),
                Ed2kPacket::new(PROTO_EDONKEY, OP_FILE_STATUS, status),
            ];
            for packet in packets.into_iter().chain(then) {
                if stream.write_all(&packet.encode()).await.is_err() {
                    return;
                }
            }
            while stream
                .read(&mut scratch)
                .await
                .map(|n| n > 0)
                .unwrap_or(false)
            {}
        });
        addr
    }

    async fn fixture_chunks(
        fixture_dir: &Path,
        size: u64,
        file_hash: [u8; 16],
    ) -> Arc<Mutex<ChunkManager>> {
        let fin = fixture_dir.join("f.bin");
        let mut cm = ChunkManager::new(partial::part_path(&fin), size).with_file_hash(file_hash);
        cm.init_file().await.expect("init file");
        Arc::new(Mutex::new(cm))
    }

    async fn session_with(
        addr: SocketAddrV4,
        chunks: &Arc<Mutex<ChunkManager>>,
        file_hash: [u8; 16],
        timeouts: PeerTimeouts,
        throttle: &Throttle,
    ) -> Result<PeerOutcome, String> {
        session_in_queue(addr, chunks, file_hash, timeouts, throttle, &mut ()).await
    }

    async fn session_in_queue(
        addr: SocketAddrV4,
        chunks: &Arc<Mutex<ChunkManager>>,
        file_hash: [u8; 16],
        timeouts: PeerTimeouts,
        throttle: &Throttle,
        queue: &mut dyn SlotQueue,
    ) -> Result<PeerOutcome, String> {
        let completed = Arc::new(AtomicU64::new(0));
        peer_session(
            timeouts,
            1,
            addr,
            [1; 16],
            0,
            4662,
            0,
            0,
            &file_hash,
            chunks,
            &completed,
            &CancellationToken::new(),
            risuko_http::ProxyConnector::direct(),
            throttle,
            queue,
        )
        .await
    }

    async fn session_against(
        addr: SocketAddrV4,
        fixture_dir: &Path,
        timeouts: PeerTimeouts,
    ) -> Result<PeerOutcome, String> {
        let (data, _hashes, file_hash) = two_part_fixture();
        let chunks = fixture_chunks(fixture_dir, data.len() as u64, file_hash).await;
        session_with(addr, &chunks, file_hash, timeouts, &Throttle::unlimited()).await
    }

    #[tokio::test]
    async fn unrequested_block_skips_the_limiter_and_requested_block_still_waits() {
        use super::super::chunks::ED2K_BLOCK_SIZE;
        use risuko_util::limiter::RateLimiter;
        let (data, _hashes, file_hash) = two_part_fixture();
        let rate = 32 * 1024;
        let requested = 8 * 1024;
        let unrequested = (4 * ED2K_BLOCK_SIZE, vec![0; ED2K_BLOCK_SIZE as usize]);
        let addr = fake_sending_peer(
            file_hash,
            vec![unrequested, (0, data[..requested].to_vec())],
        )
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let chunks = fixture_chunks(dir.path(), data.len() as u64, file_hash).await;
        let started = Instant::now();
        let throttle = Throttle::new(
            Arc::new(RateLimiter::new(rate)),
            Arc::new(RateLimiter::unlimited()),
        );
        throttle.acquire(rate as usize).await;

        let outcome = timeout(
            Duration::from_secs(3),
            session_with(addr, &chunks, file_hash, PeerTimeouts::default(), &throttle),
        )
        .await
        .expect("an unrequested block must not wait on the limiter");
        assert_eq!(outcome, Ok(PeerOutcome::Finished));
        assert_eq!(chunks.lock().await.completed_length(), requested as u64);
        assert!(started.elapsed() >= Duration::from_millis(240));
    }

    #[tokio::test]
    async fn queued_peer_that_disconnects_is_reported_as_queued_with_its_rank() {
        let (_data, _hashes, file_hash) = two_part_fixture();
        let addr = fake_queueing_peer(42, FakePeerEnd::Close, file_hash).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let outcome = timeout(
            Duration::from_secs(5),
            session_against(addr, dir.path(), PeerTimeouts::default()),
        )
        .await
        .expect("disconnect should end the session before the queue timeout");
        assert_eq!(outcome, Ok(PeerOutcome::Queued(42)));
    }

    #[tokio::test]
    async fn queued_peer_is_held_through_the_queue_window_then_released_as_queued() {
        let (_data, _hashes, file_hash) = two_part_fixture();
        let addr = fake_queueing_peer(3, FakePeerEnd::Hold, file_hash).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let timeouts = PeerTimeouts {
            queue: Duration::from_millis(300),
            ..PeerTimeouts::default()
        };
        let outcome = session_against(addr, dir.path(), timeouts).await;
        assert_eq!(outcome, Ok(PeerOutcome::Queued(3)));
    }

    struct CountedAsks {
        asked: u32,
        allowed: u32,
    }

    impl SlotQueue for CountedAsks {
        fn may_ask(&mut self) -> bool {
            self.asked += 1;
            self.asked <= self.allowed
        }
    }

    #[tokio::test]
    async fn a_peer_that_takes_its_slot_back_is_only_asked_again_when_it_forgot_us() {
        let taken = || {
            vec![
                Ed2kPacket::new(PROTO_EDONKEY, OP_SLOT_GIVEN, Vec::new()),
                Ed2kPacket::new(PROTO_EDONKEY, OP_SLOT_TAKEN, Vec::new()),
            ]
        };
        let ranked = [
            taken(),
            vec![super::super::protocol::build_queue_ranking(5)],
        ]
        .concat();
        for (then, allowed, asked, expected) in [
            (ranked, 9, 1, PeerOutcome::Queued(5)),
            (taken(), 1, 2, PeerOutcome::RateLimited),
            (Vec::new(), 0, 1, PeerOutcome::RateLimited),
        ] {
            let (data, _hashes, file_hash) = two_part_fixture();
            let addr = fake_peer_offering(file_hash, 0b11, then).await;
            let dir = tempfile::tempdir().expect("tempdir");
            let chunks = fixture_chunks(dir.path(), data.len() as u64, file_hash).await;
            let timeouts = PeerTimeouts {
                request: Duration::from_millis(300),
                queue: Duration::from_millis(300),
                ..PeerTimeouts::default()
            };
            let mut queue = CountedAsks { asked: 0, allowed };
            let throttle = Throttle::unlimited();
            let outcome = timeout(
                Duration::from_secs(5),
                session_in_queue(addr, &chunks, file_hash, timeouts, &throttle, &mut queue),
            )
            .await
            .expect("the session ends once the peer said nothing more");
            assert_eq!(outcome, Ok(expected));
            assert_eq!(queue.asked, asked, "{expected:?}");
        }
    }

    #[test]
    fn slot_requests_stay_below_the_count_that_gets_a_client_banned() {
        let start = Instant::now();
        let mut asks = SlotAsks::default();
        let admitted =
            |asks: &mut SlotAsks, minute: u64| asks.admit(start + Duration::from_secs(minute * 60));
        for (minute, ok) in [
            (0, true),
            (3, true),
            (8, true),
            (12, false),
            (18, false),
            (19, true),
            (22, true),
            (25, false),
        ] {
            assert_eq!(admitted(&mut asks, minute), ok, "minute {minute}");
        }
    }

    #[tokio::test]
    async fn a_peer_with_no_needed_part_is_asked_again_later() {
        let (data, _hashes, file_hash) = two_part_fixture();
        let addr = fake_peer_offering(file_hash, 0b01, Vec::new()).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let chunks = fixture_chunks(dir.path(), data.len() as u64, file_hash).await;
        chunks.lock().await.restore_verified(0);
        let outcome = timeout(
            Duration::from_secs(5),
            session_with(
                addr,
                &chunks,
                file_hash,
                PeerTimeouts::default(),
                &Throttle::unlimited(),
            ),
        )
        .await
        .expect("the session ends once the peer's parts are known");
        assert_eq!(outcome, Ok(PeerOutcome::NothingNeeded));
    }

    #[tokio::test]
    async fn a_slot_with_nothing_left_to_ask_for_is_given_up_at_once() {
        let (data, hashes, file_hash) = two_part_fixture();
        let start = ED2K_CHUNK_SIZE as u32;
        let mut part = file_hash.to_vec();
        part.extend_from_slice(&start.to_le_bytes());
        part.extend_from_slice(&(data.len() as u32).to_le_bytes());
        part.extend_from_slice(&data[start as usize..]);
        let addr = fake_peer_offering(
            file_hash,
            0b10,
            vec![
                Ed2kPacket::new(PROTO_EDONKEY, OP_SLOT_GIVEN, Vec::new()),
                Ed2kPacket::new(PROTO_EDONKEY, OP_SENDING_PART, part),
            ],
        )
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let chunks = fixture_chunks(dir.path(), data.len() as u64, file_hash).await;
        assert!(chunks.lock().await.set_chunk_hashes(hashes));
        let timeouts = PeerTimeouts {
            transfer: Duration::from_millis(500),
            ..PeerTimeouts::default()
        };
        let outcome = timeout(
            Duration::from_secs(5),
            session_with(addr, &chunks, file_hash, timeouts, &Throttle::unlimited()),
        )
        .await
        .expect("the session ends once the peer has nothing more");
        assert_eq!(outcome, Ok(PeerOutcome::NothingNeeded));
    }

    #[tokio::test]
    async fn a_queued_source_gives_its_dial_permit_to_the_next_one() {
        for (parked_limit, free) in [(1, 1), (0, 0)] {
            let (data, _hashes, file_hash) = two_part_fixture();
            let addr = fake_queueing_peer(7, FakePeerEnd::Hold, file_hash).await;
            let dir = tempfile::tempdir().expect("tempdir");
            let chunks = fixture_chunks(dir.path(), data.len() as u64, file_hash).await;
            let dials = Arc::new(TestGate::new(1));
            let cancel = CancellationToken::new();
            let wake = Arc::new(Notify::new());
            let peers = Arc::new(AtomicU32::new(0));
            spawn_peer_task_with_permit(
                source_candidate(addr, 0, 0),
                QueuedSources::new(1, wake.clone()),
                Arc::new(risuko_util::sync::Mutex::new(SourceBook::new(1))),
                addr,
                [1; 16],
                0,
                4662,
                0,
                0,
                file_hash,
                chunks,
                Arc::new(AtomicU64::new(0)),
                cancel.clone(),
                peers.clone(),
                dials.clone().try_acquire_owned().expect("a free permit"),
                Arc::new(TestGate::new(parked_limit)),
                risuko_http::ProxyConnector::direct(),
                Throttle::unlimited(),
                wake,
            );
            tokio::time::sleep(Duration::from_millis(500)).await;
            assert_eq!(peers.load(Ordering::Relaxed), 1, "the session stays open");
            assert_eq!(dials.available_permits(), free);
            cancel.cancel();
        }
    }

    #[tokio::test]
    async fn a_slot_offered_to_our_listener_is_taken_up_at_once() {
        use crate::upload::{Ed2kUploader, UploadConfig};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpStream;

        async fn ask(to: SocketAddrV4, user: [u8; 16], port: u16, hash: [u8; 16]) -> TcpStream {
            let mut stream = TcpStream::connect(to).await.expect("connect");
            for packet in [
                super::super::protocol::build_hello(false, &user, 0x0100_0007, port, 0, 0),
                super::super::protocol::build_slot_request(&hash),
            ] {
                stream.write_all(&packet.encode()).await.expect("send");
            }
            let mut buf = bytes::BytesMut::new();
            let mut seen = 0;
            while seen < 2 {
                assert!(stream.read_buf(&mut buf).await.expect("read") > 0);
                while Ed2kPacket::decode(&mut buf).expect("decode").is_some() {
                    seen += 1;
                }
            }
            stream
        }

        async fn uploader(user_hash: [u8; 16]) -> (Arc<Ed2kUploader>, Arc<ShareRegistry>) {
            let mut config = UploadConfig::new(user_hash, 0);
            config.bind_addr = Ipv4Addr::LOCALHOST;
            config.max_slots = 1;
            let registry = config.registry.clone();
            let up = Ed2kUploader::bind(config).await.expect("bind uploader");
            (up, registry)
        }

        let dir = tempfile::tempdir().expect("tempdir");
        let data = vec![9u8; 5000];
        let hash = super::super::md4::md4(&data);
        let shared = dir.path().join("shared.bin");
        std::fs::write(&shared, &data).expect("write");
        let (seeder, _) = uploader(new_user_hash()).await;
        let _share = seeder.share(SharedFile::complete(
            hash,
            "shared.bin",
            data.len() as u64,
            shared,
            Vec::new(),
        ));
        let user = new_user_hash();
        let (listener, registry) = uploader(user).await;
        let seeder_addr = SocketAddrV4::new(Ipv4Addr::LOCALHOST, seeder.port());

        let holder = ask(seeder_addr, new_user_hash(), 1, hash).await;
        drop(ask(seeder_addr, user, listener.port(), hash).await);

        let chunks = fixture_chunks(dir.path(), data.len() as u64, hash).await;
        let cancel = CancellationToken::new();
        let scheduler = SourceScheduler::new(
            user,
            listener.port(),
            hash,
            chunks.clone(),
            Arc::new(AtomicU64::new(0)),
            cancel.clone(),
            Arc::new(AtomicU32::new(0)),
            risuko_http::ProxyConnector::direct(),
            Throttle::unlimited(),
            false,
        );
        registry.watch_offers(&scheduler.queued);
        assert!(scheduler.queued.add(
            source_candidate(seeder_addr, 0, 0),
            Some(1),
            Some(Instant::now()),
            FILE_REASK_INTERVAL
        ));
        tokio::time::sleep(Duration::from_millis(100)).await;
        drop(holder);

        timeout(Duration::from_secs(10), async {
            while !chunks.lock().await.is_complete() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the offered slot delivers the file long before the next re-ask");
        cancel.cancel();
        seeder.shutdown().await;
        listener.shutdown().await;
    }

    #[tokio::test(start_paused = true)]
    async fn an_offered_slot_goes_to_the_download_that_asked_last() {
        let registry = ShareRegistry::new();
        let cancel = CancellationToken::new();
        let candidate = queued_candidate(1);
        let mut downloads = Vec::new();
        for rank in [Some(1), Some(1), None] {
            let (dispatcher, dials) = recording_dispatcher();
            let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 4, 4, dispatcher);
            registry.watch_offers(&scheduler.queued);
            tokio::time::sleep(Duration::from_secs(1)).await;
            let asked = rank.map(|_| Instant::now());
            assert!(scheduler
                .queued
                .add(candidate, rank, asked, FILE_REASK_INTERVAL));
            downloads.push((scheduler, dials));
        }
        registry.offer_slot(candidate.addr);
        tokio::time::sleep(Duration::from_secs(1)).await;
        let dialled: Vec<bool> = downloads
            .iter_mut()
            .map(|(_, dials)| dials.try_recv().is_ok())
            .collect();
        assert_eq!(dialled, [false, true, false]);
        cancel.cancel();
    }

    async fn wait_for_idle_peers(peers: &AtomicU32) {
        timeout(Duration::from_secs(5), async {
            while peers.load(Ordering::Relaxed) != 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("peer task should finish");
    }

    #[tokio::test]
    async fn rate_limited_download_does_not_steal_offered_slot() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (data, _hashes, file_hash) = two_part_fixture();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let peer_addr = match listener.local_addr().expect("addr") {
            std::net::SocketAddr::V4(a) => a,
            _ => unreachable!("bound to an IPv4 address"),
        };
        let server_task = tokio::spawn(async move {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                tokio::spawn(async move {
                    let mut buf = bytes::BytesMut::new();
                    while stream.read_buf(&mut buf).await.is_ok_and(|n| n > 0) {
                        while let Some(request) =
                            Ed2kPacket::decode(&mut buf).expect("decode request")
                        {
                            let reply = match (request.protocol, request.opcode) {
                                (PROTO_EDONKEY, OP_HELLO_CLIENT) => {
                                    Ed2kPacket::new(PROTO_EDONKEY, OP_HELLO_ANSWER, vec![0; 26])
                                }
                                (PROTO_EDONKEY, OP_FILE_STATUS_REQUEST)
                                    if request.payload == file_hash =>
                                {
                                    let mut status = file_hash.to_vec();
                                    status.extend_from_slice(&2u16.to_le_bytes());
                                    status.push(0b11);
                                    Ed2kPacket::new(PROTO_EDONKEY, OP_FILE_STATUS, status)
                                }
                                (PROTO_EDONKEY, OP_SLOT_REQUEST)
                                    if request.payload == file_hash =>
                                {
                                    Ed2kPacket::new(
                                        PROTO_EMULE,
                                        OP_EMULE_QUEUE_RANKING,
                                        4u16.to_le_bytes().to_vec(),
                                    )
                                }
                                _ => continue,
                            };
                            if stream.write_all(&reply.encode()).await.is_err() {
                                return;
                            }
                            if request.opcode == OP_SLOT_REQUEST {
                                return;
                            }
                        }
                    }
                });
            }
        });

        let registry = ShareRegistry::new();
        let cancel = CancellationToken::new();

        let (disp_a, mut dials_a) = recording_dispatcher();
        let sched_a = SourceScheduler::with_dispatcher(cancel.clone(), 4, 4, disp_a);
        registry.watch_offers(&sched_a.queued);

        let (disp_b, mut dials_b) = recording_dispatcher();
        let sched_b = SourceScheduler::with_dispatcher(cancel.clone(), 4, 4, disp_b);
        registry.watch_offers(&sched_b.queued);
        assert!(sched_b.sources.lock().admit(peer_addr, Instant::now()));

        let dir_a = tempfile::tempdir().expect("tempdir");
        let dir_b = tempfile::tempdir().expect("tempdir");
        let chunks_a = fixture_chunks(dir_a.path(), data.len() as u64, file_hash).await;
        let chunks_b = fixture_chunks(dir_b.path(), data.len() as u64, file_hash).await;
        let candidate = source_candidate(peer_addr, 0, 0);

        let peers_b = Arc::new(AtomicU32::new(0));
        let gate_b = Arc::new(TestGate::new(1));
        spawn_peer_task_with_permit(
            candidate,
            sched_b.queued.clone(),
            sched_b.sources.clone(),
            peer_addr,
            [2; 16],
            0,
            4662,
            0,
            0,
            file_hash,
            chunks_b,
            Arc::new(AtomicU64::new(0)),
            cancel.clone(),
            peers_b.clone(),
            gate_b.try_acquire_owned().expect("permit"),
            Arc::new(TestGate::new(1)),
            risuko_http::ProxyConnector::direct(),
            Throttle::unlimited(),
            sched_b.wake.clone(),
        );
        wait_for_idle_peers(&peers_b).await;
        assert!(sched_b.queued.asked(peer_addr).is_some());

        {
            let mut book = sched_a.sources.lock();
            let now = Instant::now();
            assert!(book.admit(peer_addr, now));
            for _ in 0..=MAX_EARLY_SLOT_ASKS {
                assert!(book.may_ask(peer_addr, now));
            }
        }

        let peers_a = Arc::new(AtomicU32::new(0));
        let gate_a = Arc::new(TestGate::new(1));
        spawn_peer_task_with_permit(
            candidate,
            sched_a.queued.clone(),
            sched_a.sources.clone(),
            peer_addr,
            [1; 16],
            0,
            4662,
            0,
            0,
            file_hash,
            chunks_a,
            Arc::new(AtomicU64::new(0)),
            cancel.clone(),
            peers_a.clone(),
            gate_a.try_acquire_owned().expect("permit"),
            Arc::new(TestGate::new(1)),
            risuko_http::ProxyConnector::direct(),
            Throttle::unlimited(),
            sched_a.wake.clone(),
        );
        wait_for_idle_peers(&peers_a).await;
        assert!(sched_a.queued.asked(peer_addr).is_none());
        assert!(!sched_a.queued.is_empty());

        registry.offer_slot(peer_addr);
        let chosen = timeout(Duration::from_secs(2), dials_b.recv())
            .await
            .expect("download B should receive the offered slot")
            .expect("channel open");
        assert_eq!(chosen.addr, peer_addr);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(dials_a.try_recv().is_err());

        cancel.cancel();
        server_task.abort();
    }

    #[tokio::test]
    async fn offer_slot_uses_last_ask_time_not_session_exit_time() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (data, _hashes, file_hash) = two_part_fixture();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let peer_addr = match listener.local_addr().expect("addr") {
            std::net::SocketAddr::V4(a) => a,
            _ => unreachable!("bound to an IPv4 address"),
        };
        let (a_asked_tx, a_asked_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_a_tx, release_a_rx) = tokio::sync::oneshot::channel::<()>();

        let server_task = tokio::spawn(async move {
            let mut first = Some((a_asked_tx, release_a_rx));
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept().await else {
                    return;
                };
                let hold = first.take();
                tokio::spawn(async move {
                    let mut buf = bytes::BytesMut::new();
                    while stream.read_buf(&mut buf).await.is_ok_and(|n| n > 0) {
                        while let Some(request) =
                            Ed2kPacket::decode(&mut buf).expect("decode request")
                        {
                            let reply = match (request.protocol, request.opcode) {
                                (PROTO_EDONKEY, OP_HELLO_CLIENT) => {
                                    Ed2kPacket::new(PROTO_EDONKEY, OP_HELLO_ANSWER, vec![0; 26])
                                }
                                (PROTO_EDONKEY, OP_FILE_STATUS_REQUEST)
                                    if request.payload == file_hash =>
                                {
                                    let mut status = file_hash.to_vec();
                                    status.extend_from_slice(&2u16.to_le_bytes());
                                    status.push(0b11);
                                    Ed2kPacket::new(PROTO_EDONKEY, OP_FILE_STATUS, status)
                                }
                                (PROTO_EDONKEY, OP_SLOT_REQUEST)
                                    if request.payload == file_hash =>
                                {
                                    Ed2kPacket::new(
                                        PROTO_EMULE,
                                        OP_EMULE_QUEUE_RANKING,
                                        5u16.to_le_bytes().to_vec(),
                                    )
                                }
                                _ => continue,
                            };
                            if stream.write_all(&reply.encode()).await.is_err() {
                                return;
                            }
                            if request.opcode == OP_SLOT_REQUEST {
                                if let Some((asked_tx, release_rx)) = hold {
                                    let _ = asked_tx.send(());
                                    let _ = release_rx.await;
                                }
                                return;
                            }
                        }
                    }
                });
            }
        });

        let registry = ShareRegistry::new();
        let cancel = CancellationToken::new();

        let (disp_a, mut dials_a) = recording_dispatcher();
        let sched_a = SourceScheduler::with_dispatcher(cancel.clone(), 4, 4, disp_a);
        registry.watch_offers(&sched_a.queued);
        assert!(sched_a.sources.lock().admit(peer_addr, Instant::now()));

        let (disp_b, mut dials_b) = recording_dispatcher();
        let sched_b = SourceScheduler::with_dispatcher(cancel.clone(), 4, 4, disp_b);
        registry.watch_offers(&sched_b.queued);
        assert!(sched_b.sources.lock().admit(peer_addr, Instant::now()));

        let dir_a = tempfile::tempdir().expect("tempdir");
        let dir_b = tempfile::tempdir().expect("tempdir");
        let chunks_a = fixture_chunks(dir_a.path(), data.len() as u64, file_hash).await;
        let chunks_b = fixture_chunks(dir_b.path(), data.len() as u64, file_hash).await;
        let candidate = source_candidate(peer_addr, 0, 0);

        let peers_a = Arc::new(AtomicU32::new(0));
        let gate_a = Arc::new(TestGate::new(1));
        spawn_peer_task_with_permit(
            candidate,
            sched_a.queued.clone(),
            sched_a.sources.clone(),
            peer_addr,
            [1; 16],
            0,
            4662,
            0,
            0,
            file_hash,
            chunks_a,
            Arc::new(AtomicU64::new(0)),
            cancel.clone(),
            peers_a.clone(),
            gate_a.try_acquire_owned().expect("permit"),
            Arc::new(TestGate::new(1)),
            risuko_http::ProxyConnector::direct(),
            Throttle::unlimited(),
            sched_a.wake.clone(),
        );
        timeout(Duration::from_secs(5), a_asked_rx)
            .await
            .expect("download A should ask for a slot")
            .unwrap();

        tokio::time::sleep(Duration::from_millis(20)).await;

        let peers_b = Arc::new(AtomicU32::new(0));
        let gate_b = Arc::new(TestGate::new(1));
        spawn_peer_task_with_permit(
            candidate,
            sched_b.queued.clone(),
            sched_b.sources.clone(),
            peer_addr,
            [2; 16],
            0,
            4662,
            0,
            0,
            file_hash,
            chunks_b,
            Arc::new(AtomicU64::new(0)),
            cancel.clone(),
            peers_b.clone(),
            gate_b.try_acquire_owned().expect("permit"),
            Arc::new(TestGate::new(1)),
            risuko_http::ProxyConnector::direct(),
            Throttle::unlimited(),
            sched_b.wake.clone(),
        );
        wait_for_idle_peers(&peers_b).await;

        tokio::time::sleep(Duration::from_millis(20)).await;
        let _ = release_a_tx.send(());
        wait_for_idle_peers(&peers_a).await;

        let asked_a = sched_a.queued.asked(peer_addr).expect("download A asked");
        let asked_b = sched_b.queued.asked(peer_addr).expect("download B asked");
        assert!(asked_b > asked_a);

        registry.offer_slot(peer_addr);
        let chosen = timeout(Duration::from_secs(2), dials_b.recv())
            .await
            .expect("download B should win the offered slot")
            .expect("channel open");
        assert_eq!(chosen.addr, peer_addr);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(dials_a.try_recv().is_err());

        cancel.cancel();
        server_task.abort();
    }

    async fn fake_server(stay: bool) -> (String, tokio::sync::mpsc::UnboundedReceiver<Instant>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = listener.local_addr().expect("addr").to_string();
        let (logins, seen) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                let _ = logins.send(Instant::now());
                let mut scratch = [0u8; 512];
                let _ = stream.read(&mut scratch).await;
                let id = Ed2kPacket::new(PROTO_EDONKEY, OP_ID_CHANGE, vec![1, 0, 0, 0]);
                let _ = stream.write_all(&id.encode()).await;
                if !stay {
                    let _ = stream.shutdown().await;
                }
                // closing with unread data resets the connection and can lose the login answer
                tokio::spawn(async move {
                    while stream.read(&mut scratch).await.is_ok_and(|n| n > 0) {}
                });
            }
        });
        (addr, seen)
    }

    struct RunningDownload {
        task: tokio::task::JoinHandle<Result<Ed2kCompleted, String>>,
        cancel: CancellationToken,
        connections: Arc<AtomicU32>,
        _dir: tempfile::TempDir,
    }

    fn start_download(
        servers: Vec<String>,
        sources: &str,
        proxy: risuko_http::ProxyConnector,
    ) -> RunningDownload {
        let dir = tempfile::tempdir().expect("tempdir");
        let link = super::super::parse_ed2k_link(&format!(
            "ed2k://|file|test.bin|1|0123456789abcdef0123456789abcdef|/{sources}"
        ))
        .expect("link");
        let target = partial::PathClaim::acquire(&dir.path().join("test.bin")).expect("claim");
        let cancel = CancellationToken::new();
        let connections = Arc::new(AtomicU32::new(7));
        let (token, shown) = (cancel.clone(), connections.clone());
        let task = tokio::spawn(async move {
            run_ed2k_download_with_proxy(
                &link,
                target,
                true,
                servers,
                4662,
                None,
                None,
                Arc::new(risuko_util::sync::Mutex::new(None)),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicU64::new(0)),
                shown,
                token,
                proxy,
                Throttle::unlimited(),
                None,
            )
            .await
        });
        RunningDownload {
            task,
            cancel,
            connections,
            _dir: dir,
        }
    }

    async fn next_login(logins: &mut tokio::sync::mpsc::UnboundedReceiver<Instant>) -> Instant {
        timeout(Duration::from_secs(5), logins.recv())
            .await
            .expect("a login in time")
            .expect("the fake server is running")
    }

    #[tokio::test]
    async fn a_server_without_sources_is_left_and_the_list_starts_over() {
        let (first, mut first_logins) = fake_server(true).await;
        let (second, mut second_logins) = fake_server(true).await;
        let download = start_download(
            vec![first, second],
            "",
            risuko_http::ProxyConnector::direct(),
        );
        let began = next_login(&mut first_logins).await;
        next_login(&mut second_logins).await;
        let again = next_login(&mut first_logins).await;
        assert!(again - began >= SERVER_DWELL + SERVER_PASS_PAUSE);
        download.cancel.cancel();
        assert_eq!(download.task.await.unwrap().unwrap_err(), "cancelled");
    }

    #[tokio::test]
    async fn a_server_is_kept_once_any_source_was_found() {
        let (first, mut first_logins) = fake_server(true).await;
        let (second, mut second_logins) = fake_server(true).await;
        let download = start_download(
            vec![first, second],
            "|sources,127.0.0.1:9|/",
            risuko_http::ProxyConnector::direct(),
        );
        next_login(&mut first_logins).await;
        tokio::time::sleep(SERVER_DWELL * 3).await;
        assert!(second_logins.try_recv().is_err());
        download.cancel.cancel();
        assert_eq!(download.task.await.unwrap().unwrap_err(), "cancelled");
    }

    #[tokio::test]
    async fn the_only_server_is_reconnected_after_a_pause_and_not_left_while_up() {
        let (dropping, mut logins) = fake_server(false).await;
        let download = start_download(vec![dropping], "", risuko_http::ProxyConnector::direct());
        let first = next_login(&mut logins).await;
        let second = next_login(&mut logins).await;
        assert!(second - first >= SERVER_PASS_PAUSE);
        download.cancel.cancel();
        assert_eq!(download.task.await.unwrap().unwrap_err(), "cancelled");

        let (staying, mut logins) = fake_server(true).await;
        let download = start_download(vec![staying], "", risuko_http::ProxyConnector::direct());
        next_login(&mut logins).await;
        tokio::time::sleep(SERVER_DWELL + SERVER_PASS_PAUSE * 2).await;
        assert!(logins.try_recv().is_err());
        download.cancel.cancel();
        assert_eq!(download.task.await.unwrap().unwrap_err(), "cancelled");
    }

    #[tokio::test]
    async fn a_download_nobody_has_ends_only_when_no_server_keeps_it() {
        let direct = risuko_http::ProxyConnector::direct;
        let (dropping, mut logins) = fake_server(false).await;
        let download = start_download(vec![dropping.clone()], "", direct());
        for _ in 0..MAX_IDLE_PASSES {
            next_login(&mut logins).await;
        }
        let ended = timeout(Duration::from_secs(5), download.task).await;
        assert!(ended.expect("the task ends").unwrap().is_err());
        assert!(logins.try_recv().is_err());

        let (staying, mut logins) = fake_server(true).await;
        let download = start_download(vec![dropping, staying], "", direct());
        for _ in 0..MAX_IDLE_PASSES + 2 {
            next_login(&mut logins).await;
        }
        assert!(!download.task.is_finished());
        download.cancel.cancel();
        assert_eq!(download.task.await.unwrap().unwrap_err(), "cancelled");
    }

    #[tokio::test]
    async fn progress_is_published_while_a_server_connect_hangs() {
        let proxy = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let url = format!("socks5://{}", proxy.local_addr().expect("addr"));
        let proxy_task = tokio::spawn(async move {
            let mut held = Vec::new();
            while let Ok((stream, _)) = proxy.accept().await {
                held.push(stream);
            }
        });
        let connector =
            risuko_http::ProxyConnector::from_proxy(risuko_http::Proxy::all(url).expect("proxy"));
        let download = start_download(vec!["127.0.0.1:1".into()], "", connector);
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(download.connections.load(Ordering::Relaxed), 0);
        download.cancel.cancel();
        assert_eq!(download.task.await.unwrap().unwrap_err(), "cancelled");
        proxy_task.abort();
    }

    #[tokio::test]
    async fn completion_ends_a_server_session_without_waiting_for_the_next_tick() {
        let dir = tempfile::tempdir().expect("tempdir");
        let chunks = fixture_chunks(dir.path(), 1000, [1; 16]).await;
        let cancel = CancellationToken::new();
        let (dispatcher, _started) = recording_dispatcher();
        let scheduler = SourceScheduler::with_dispatcher(cancel.clone(), 1, 1, dispatcher);
        let server = ServerConnection::new_with_proxy(
            public_addr(1),
            [0; 16],
            4662,
            None,
            risuko_http::ProxyConnector::direct(),
        );
        let (_events, event_rx) = mpsc::channel(1);
        let mut tick = interval(Duration::from_secs(3600));
        tick.tick().await;
        let (finisher, wake) = (chunks.clone(), scheduler.wake.clone());
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(100)).await;
            finisher.lock().await.restore_verified(0);
            wake.notify_one();
        });

        let (completed, speed) = (Arc::new(AtomicU64::new(0)), Arc::new(AtomicU64::new(0)));
        let (peers, connections) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
        let (mut previous, mut logged_in) = (0, false);
        let session = run_server_session(
            &server,
            event_rx,
            0,
            0,
            4662,
            [1; 16],
            dir.path(),
            &chunks,
            &completed,
            &speed,
            &cancel,
            &peers,
            &connections,
            &scheduler,
            &mut tick,
            &mut previous,
            false,
            &mut logged_in,
        );
        assert!(timeout(Duration::from_secs(2), session)
            .await
            .expect("completion is noticed at once")
            .is_ok());
        cancel.cancel();
    }

    #[tokio::test]
    async fn silent_peer_without_a_queue_rank_still_times_out_as_an_error() {
        use tokio::io::AsyncReadExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let addr = match listener.local_addr().expect("addr") {
            std::net::SocketAddr::V4(a) => a,
            _ => unreachable!("bound to an IPv4 address"),
        };
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let mut scratch = [0u8; 64];
                while stream
                    .read(&mut scratch)
                    .await
                    .map(|n| n > 0)
                    .unwrap_or(false)
                {}
            }
        });
        let dir = tempfile::tempdir().expect("tempdir");
        let timeouts = PeerTimeouts {
            handshake: Duration::from_millis(300),
            ..PeerTimeouts::default()
        };
        let outcome = session_against(addr, dir.path(), timeouts).await;
        assert!(outcome.is_err());
    }
}
