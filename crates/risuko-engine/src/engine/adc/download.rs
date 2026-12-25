use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::task::JoinSet;
use tokio::time::{timeout, Instant};
use tokio_util::sync::CancellationToken;

use super::hub::{Hub, HubError, HubEvent, Identity, MAX_HOLD_SECS, PLAIN, SECURE};
use super::net::Security;
use super::peer::{Peer, PeerError};
use super::proto;
use super::types::{
    is_adc_uri, parse_adc_hub_uri, parse_dchub_file_uri, AdcError, HubDialect, HubInfo,
};
use crate::engine::blockcheck::{self, BlockChecks, PartFile};
use crate::engine::gnutella::peer::{finalize_part, part_path_for};
use crate::engine::gnutella::swarm::{map_path_for, prepare, rate_since, write_map, Plan};
use crate::engine::options::EngineOptions;

const MAX_WORKERS: usize = 4;
const MAX_FAILURES: u32 = 3;
const MAX_SEARCHES: u32 = 3;
const MAX_HUB_RECONNECTS: u32 = 3;
const STEADY_SESSION: Duration = Duration::from_secs(60);
const KICK_WAIT: Duration = Duration::from_secs(120);
const MAX_NICK_TRIES: u32 = 4;

#[derive(Clone, Copy)]
pub(super) struct Tuning {
    pub segment: u64,
    pub result_wait: Duration,
    pub request_wait: Duration,
    pub slot_retry: Duration,
    pub retry_base: Duration,
    pub body_timeout: Duration,
    pub tick: Duration,
    pub steady_session: Duration,
    pub kick_wait: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            segment: 4 * 1024 * 1024,
            result_wait: Duration::from_secs(30),
            request_wait: Duration::from_secs(30),
            slot_retry: Duration::from_secs(60),
            retry_base: Duration::from_secs(5),
            body_timeout: Duration::from_secs(60),
            tick: Duration::from_millis(500),
            steady_session: STEADY_SESSION,
            kick_wait: KICK_WAIT,
        }
    }
}

pub(super) struct Job<'a> {
    pub hub: HubInfo,
    pub tth: String,
    pub size: u64,
    pub out_path: &'a Path,
    pub auto_rename: bool,
    pub identity: Identity,
    pub tuning: Tuning,
}

#[cfg(test)]
static TREES_ACCEPTED: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

struct Shared {
    plan: Mutex<Plan>,
    checks: BlockChecks,
    completed: Arc<AtomicU64>,
    cancel: CancellationToken,
    proxy: risuko_http::ProxyConnector,
    part_path: PathBuf,
    tth: String,
    cid: String,
    size: u64,
    segment: AtomicU64,
    suspect: AtomicBool,
    body_timeout: Duration,
}

impl Shared {
    fn segment(&self) -> u64 {
        self.segment.load(Ordering::Relaxed)
    }

    fn finished(&self) -> bool {
        if !self.plan().complete() {
            return false;
        }
        if self.checks.known() {
            self.checks.all_verified()
        } else {
            !self.suspect.load(Ordering::Relaxed)
        }
    }

    fn part_file(&self) -> PartFile<'_> {
        PartFile {
            plan: &self.plan,
            part_path: &self.part_path,
            size: self.size,
            completed: &self.completed,
        }
    }

    fn has_work(&self) -> bool {
        self.plan().find(self.segment(), None, None).is_some()
            || (self.suspect.load(Ordering::Relaxed) && !self.checks.known())
    }

    fn offer_leaves(&self, bytes: &[u8]) {
        let Some(root) = proto::base32_hash(&self.tth) else {
            return;
        };
        let Some(leaves) = blockcheck::parse_leaves(bytes, self.size, &root) else {
            return;
        };
        let count = leaves.hashes.len();
        let Some(block) = self.checks.offer(leaves, &self.part_file()) else {
            return;
        };
        let base = self.segment();
        if base >= block {
            self.segment.store(base - base % block, Ordering::Relaxed);
        }
        tracing::debug!(
            blocks = count,
            block_bytes = block,
            "ADC hash tree accepted"
        );
        #[cfg(test)]
        TREES_ACCEPTED.fetch_add(1, Ordering::Relaxed);
    }

    fn plan(&self) -> MutexGuard<'_, Plan> {
        self.plan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

enum State {
    Idle(Instant),
    Requested {
        token: String,
        since: Instant,
        secure: bool,
    },
    Active,
    Dead,
}

struct Source {
    state: State,
    failures: u32,
    plain_only: bool,
    rate: Option<u64>,
}

impl Source {
    fn fail(&mut self, base: Duration) {
        self.failures += 1;
        self.state = if self.failures >= MAX_FAILURES {
            State::Dead
        } else {
            State::Idle(Instant::now() + base * 2u32.pow(self.failures - 1))
        };
    }
}

enum Exit {
    Idle,
    SlotsFull,
    Corrupt,
    Gone(String),
    Failed(String),
    Fatal(String),
    Cancelled,
}

struct Report {
    sid: String,
    exit: Exit,
    served: bool,
    rate: Option<u64>,
}

struct Target {
    sender: u32,
    sid: String,
    host: String,
    port: u16,
    security: Security,
    token: String,
    rate: Option<u64>,
}

async fn work(shared: Arc<Shared>, target: Target) -> Report {
    let mut served = false;
    let mut rate = target.rate;
    let exit = serve(&shared, &target, &mut served, &mut rate).await;
    Report {
        sid: target.sid,
        exit,
        served,
        rate,
    }
}

async fn serve(
    shared: &Shared,
    target: &Target,
    served: &mut bool,
    rate: &mut Option<u64>,
) -> Exit {
    let opened = tokio::select! {
        _ = shared.cancel.cancelled() => return Exit::Cancelled,
        opened = Peer::open(
            &shared.proxy,
            &target.host,
            target.port,
            &target.security,
            &shared.cid,
            &target.token,
        ) => opened,
    };
    let mut peer = match opened {
        Ok(peer) => peer,
        Err(error) => return exit_for(error),
    };
    let file = tokio::fs::OpenOptions::new()
        .write(true)
        .open(&shared.part_path)
        .await;
    let mut file = match file {
        Ok(file) => tokio::io::BufWriter::with_capacity(256 * 1024, file),
        Err(error) => return Exit::Fatal(error.to_string()),
    };
    if !shared.checks.known() {
        let fetched = tokio::select! {
            _ = shared.cancel.cancelled() => return Exit::Cancelled,
            fetched = peer.leaves(&shared.tth, blockcheck::MAX_TREE_BYTES) => fetched,
        };
        match fetched {
            Ok(bytes) => shared.offer_leaves(&bytes),
            Err(PeerError::NotAvailable | PeerError::Refused(_)) => {}
            Err(error) => return exit_for(error),
        }
        if let Err(error) = verify_blocks(shared).await {
            return if shared.cancel.is_cancelled() {
                Exit::Cancelled
            } else {
                Exit::Fatal(error)
            };
        }
        // a finished file that fails its hash and has no tree to locate the damage starts over
        if !shared.checks.known() && shared.suspect.swap(false, Ordering::Relaxed) {
            shared.plan().unsettle(0, shared.size);
            shared.completed.store(0, Ordering::Relaxed);
        }
    }
    let mut buf = vec![0u8; 64 * 1024];
    loop {
        if shared.cancel.is_cancelled() {
            return Exit::Cancelled;
        }
        let claimed = shared
            .plan()
            .claim_paced(*rate, shared.segment(), None, None);
        let Some(claim) = claimed else {
            return Exit::Idle;
        };
        let mut received = 0u64;
        let started = Instant::now();
        let result = fetch(shared, &mut peer, &mut file, claim, &mut buf, &mut received).await;
        if received > 0 {
            *rate = Some(rate_since(received, started));
        }
        let flushed = file.flush().await;
        if flushed.is_err() {
            shared.completed.fetch_sub(received, Ordering::Relaxed);
            received = 0;
        }
        shared.plan().settle(claim, received);
        if let Err(error) = flushed {
            return Exit::Fatal(error.to_string());
        }
        shared
            .checks
            .settled(target.sender, claim.0, claim.0 + received);
        if !shared.cancel.is_cancelled() {
            if let Err(error) = verify_blocks(shared).await {
                return if shared.cancel.is_cancelled() {
                    Exit::Cancelled
                } else {
                    Exit::Fatal(error)
                };
            }
        }
        if shared.checks.banned(target.sender) {
            return Exit::Corrupt;
        }
        if let Err(exit) = result {
            return exit;
        }
        *served = true;
    }
}

async fn verify_blocks(shared: &Shared) -> Result<(), String> {
    shared
        .checks
        .verify(&shared.part_file(), &shared.cancel)
        .await
}

fn exit_for(error: PeerError) -> Exit {
    match error {
        PeerError::SlotsFull => Exit::SlotsFull,
        PeerError::NotAvailable => Exit::Gone("the user no longer shares this file".into()),
        PeerError::Refused(reason) | PeerError::Failed(reason) => Exit::Failed(reason),
    }
}

async fn fetch(
    shared: &Shared,
    peer: &mut Peer,
    file: &mut tokio::io::BufWriter<tokio::fs::File>,
    claim: (u64, u64),
    buf: &mut [u8],
    received: &mut u64,
) -> Result<(), Exit> {
    let (start, end) = claim;
    let granted = tokio::select! {
        _ = shared.cancel.cancelled() => return Err(Exit::Cancelled),
        granted = peer.request(&shared.tth, start, end - start) => granted.map_err(exit_for)?,
    };
    file.seek(std::io::SeekFrom::Start(start))
        .await
        .map_err(|error| Exit::Fatal(error.to_string()))?;
    let mut left = granted;
    while left > 0 {
        let take = buf.len().min(left as usize);
        let n = tokio::select! {
            _ = shared.cancel.cancelled() => return Err(Exit::Cancelled),
            read = timeout(shared.body_timeout, peer.body().read(&mut buf[..take])) => match read {
                Ok(Ok(n)) => n,
                Ok(Err(error)) => return Err(Exit::Failed(error.to_string())),
                Err(_) => return Err(Exit::Failed("the peer stopped sending".into())),
            },
        };
        if n == 0 {
            return Err(Exit::Failed(
                "the peer closed the connection mid-file".into(),
            ));
        }
        file.write_all(&buf[..n])
            .await
            .map_err(|error| Exit::Fatal(error.to_string()))?;
        left -= n as u64;
        *received += n as u64;
        shared.completed.fetch_add(n as u64, Ordering::Relaxed);
    }
    Ok(())
}

async fn connect_hub(
    info: &HubInfo,
    identity: &mut Identity,
    proxy: &risuko_http::ProxyConnector,
    cancel: &CancellationToken,
) -> Result<Hub, HubError> {
    for _ in 0..MAX_NICK_TRIES {
        let connected = tokio::select! {
            _ = cancel.cancelled() => return Err(HubError::Cancelled),
            connected = Hub::connect(info, identity, proxy) => connected,
        };
        match connected {
            Ok(hub) => return Ok(hub),
            Err(HubError::NickTaken) => *identity = identity.renamed(),
            Err(error) => return Err(error),
        }
    }
    Err(HubError::NickTaken)
}

fn kick_wait(hold: Option<i64>, default: Duration) -> Option<Duration> {
    match hold {
        Some(secs @ 0..=MAX_HOLD_SECS) => Some(Duration::from_secs(secs as u64)),
        Some(_) => None,
        None => Some(default),
    }
}

async fn next_event(hub: &mut Option<Hub>) -> Result<HubEvent, HubError> {
    match hub {
        Some(hub) => hub.next_event().await,
        None => std::future::pending().await,
    }
}

async fn tree_root(path: &Path, cancel: &CancellationToken) -> Result<String, String> {
    let root = blockcheck::whole_file_root(path, cancel).await?;
    Ok(proto::base32(&root))
}

pub(super) async fn download(
    mut job: Job<'_>,
    completed: Arc<AtomicU64>,
    connections: Arc<AtomicU32>,
    cancel: CancellationToken,
    proxy: risuko_http::ProxyConnector,
) -> Result<PathBuf, String> {
    let tuning = job.tuning;
    let part_path = part_path_for(job.out_path);
    let map_id = map_id(&job.tth);
    let done = prepare(&part_path, job.size, &map_id)
        .await
        .map_err(|error| error.to_string())?;
    write_map(&part_path, job.size, &map_id, &done).await;
    completed.store(done.total(), Ordering::Relaxed);
    let mut saved_total = done.total();
    let shared = Arc::new(Shared {
        plan: Mutex::new(Plan::new(job.size, done)),
        checks: BlockChecks::default(),
        completed,
        cancel: cancel.clone(),
        proxy: proxy.clone(),
        part_path: part_path.clone(),
        tth: job.tth.clone(),
        cid: job.identity.cid_text(),
        size: job.size,
        segment: AtomicU64::new(tuning.segment.max(1)),
        suspect: AtomicBool::new(false),
        body_timeout: tuning.body_timeout,
    });

    let mut checked_whole = false;
    if shared.plan().complete() {
        checked_whole = tree_root(&part_path, &cancel)
            .await?
            .eq_ignore_ascii_case(&job.tth);
        shared.suspect.store(!checked_whole, Ordering::Relaxed);
    }
    let mut hub = None;
    let mut reconnect_at = Instant::now();
    let mut last_error: Option<String> = None;
    let mut ban: Option<String> = None;
    if !checked_whole {
        match connect_hub(&job.hub, &mut job.identity, &proxy, &cancel).await {
            Ok(connected) => hub = Some(connected),
            Err(error) => {
                let hold = error.hold();
                let Some(wait) = hold.and_then(|_| kick_wait(hold, tuning.kick_wait)) else {
                    return Err(error.to_string());
                };
                reconnect_at = Instant::now() + wait.max(tuning.retry_base);
                last_error = Some(error.to_string());
            }
        }
    }
    let mut sources: HashMap<String, Source> = HashMap::new();
    let mut senders: HashMap<String, u32> = HashMap::new();
    let mut running: JoinSet<Report> = JoinSet::new();
    let mut next_token: u32 = rand::random::<u32>() >> 1;
    let mut search_token = String::new();
    let mut searches = 0u32;
    let mut last_search: Option<Instant> = None;
    let mut reconnects = 0u32;
    let mut joined = hub.is_some().then(Instant::now);
    let mut unreachable = false;
    let mut tick = tokio::time::interval(tuning.tick);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let outcome: Result<(), String> = loop {
        if shared.finished() {
            break Ok(());
        }
        if running.is_empty() && shared.plan().complete() && shared.checks.known() {
            if let Err(error) = verify_blocks(&shared).await {
                break Err(error);
            }
            continue;
        }
        let now = Instant::now();

        // judged when the session is lost, so a hub that drops every login still runs out
        if hub.is_none()
            && joined
                .take()
                .is_some_and(|at| now.duration_since(at) >= tuning.steady_session)
        {
            reconnects = 0;
        }
        if hub.is_none() && reconnects < MAX_HUB_RECONNECTS && now >= reconnect_at {
            reconnects += 1;
            match connect_hub(&job.hub, &mut job.identity, &proxy, &cancel).await {
                Ok(connected) => {
                    hub = Some(connected);
                    joined = Some(Instant::now());
                    sources.retain(|_, source| matches!(source.state, State::Active));
                    last_search = None;
                    searches = searches.min(MAX_SEARCHES - 1);
                }
                Err(error) => {
                    let backoff = tuning.retry_base * 2u32.pow(reconnects - 1);
                    last_error = Some(error.to_string());
                    match error.hold() {
                        None if reconnects == MAX_HUB_RECONNECTS => {}
                        None => reconnect_at = now + backoff,
                        hold => match kick_wait(hold, tuning.kick_wait) {
                            Some(wait) => reconnect_at = Instant::now() + wait.max(backoff),
                            None => {
                                reconnects = MAX_HUB_RECONNECTS;
                                ban.clone_from(&last_error);
                            }
                        },
                    }
                }
            }
        }
        // A retry of the whole download must not come back before the hub allows it
        let out_of_tries = reconnects >= MAX_HUB_RECONNECTS && now >= reconnect_at;
        if hub.is_none() && running.is_empty() && out_of_tries {
            break Err(ban
                .or(last_error)
                .unwrap_or_else(|| "the connection to the hub was lost".into()));
        }

        let mut lost: Option<HubError> = None;
        if let Some(session) = hub.as_mut() {
            let live = sources
                .values()
                .any(|source| !matches!(source.state, State::Dead));
            let waited = last_search.is_none_or(|at| now.duration_since(at) >= tuning.result_wait);
            if !live && running.is_empty() && waited {
                if searches >= MAX_SEARCHES {
                    break Err(match (unreachable, last_error.take()) {
                        (true, _) => "the users who have this file cannot accept incoming connections, and neither can Risuko".into(),
                        (false, Some(reason)) => reason,
                        (false, None) => AdcError::NoSource.to_string(),
                    });
                }
                searches += 1;
                last_search = Some(now);
                next_token = next_token.wrapping_add(1);
                search_token = next_token.to_string();
                sources.clear();
                if let Err(error) = session.search(&job.tth, &search_token).await {
                    lost = Some(error);
                }
            }

            let has_work = shared.has_work();
            let mut in_flight = sources
                .values()
                .filter(|source| matches!(source.state, State::Requested { .. } | State::Active))
                .count();
            if has_work && lost.is_none() {
                let ready: Vec<String> = sources
                    .iter()
                    .filter(|(_, source)| matches!(source.state, State::Idle(at) if at <= now))
                    .map(|(sid, _)| sid.clone())
                    .collect();
                for sid in ready {
                    if in_flight >= MAX_WORKERS {
                        break;
                    }
                    let user = session.user(&sid);
                    let banned = user
                        .and_then(|user| senders.get(&user.cid))
                        .is_some_and(|sender| shared.checks.banned(*sender));
                    let reachable = user
                        .filter(|user| user.tcp4 && user.ip4.is_some())
                        .map(|user| user.tls);
                    let source = sources.get_mut(&sid).expect("listed above");
                    if banned {
                        source.state = State::Dead;
                        continue;
                    }
                    let Some(peer_tls) = reachable else {
                        source.state = State::Dead;
                        unreachable = true;
                        continue;
                    };
                    let secure = peer_tls && !source.plain_only;
                    next_token = next_token.wrapping_add(1);
                    let token = next_token.to_string();
                    let protocol = if secure { SECURE } else { PLAIN };
                    if let Err(error) = session.request_connection(&sid, protocol, &token).await {
                        lost = Some(error);
                        break;
                    }
                    source.state = State::Requested {
                        token,
                        since: now,
                        secure,
                    };
                    in_flight += 1;
                }
            }
        }
        if let Some(error) = lost {
            hub = None;
            last_error = Some(error.to_string());
            continue;
        }
        connections.store(running.len() as u32, Ordering::Relaxed);

        tokio::select! {
            _ = cancel.cancelled() => break Err("cancelled".into()),
            _ = tick.tick() => {
                let snapshot = shared.plan().done().clone();
                if snapshot.total() != saved_total {
                    saved_total = snapshot.total();
                    write_map(&part_path, job.size, &map_id, &snapshot).await;
                }
                let now = Instant::now();
                for source in sources.values_mut() {
                    let expired = matches!(
                        &source.state,
                        State::Requested { since, .. } if now.duration_since(*since) >= tuning.request_wait
                    );
                    if expired {
                        source.fail(tuning.retry_base);
                        last_error = Some("a user with the file did not open a connection".into());
                    }
                }
            }
            event = next_event(&mut hub) => match event {
                Ok(HubEvent::Result { sid, token, size, tth }) => {
                    let wanted = token == search_token
                        && size == job.size
                        && tth.is_none_or(|tth| tth.eq_ignore_ascii_case(&job.tth));
                    if wanted {
                        sources.entry(sid).or_insert(Source {
                            state: State::Idle(Instant::now()),
                            failures: 0,
                            plain_only: false,
                            rate: None,
                        });
                    }
                }
                Ok(HubEvent::ConnectToMe { sid, protocol, port, token }) => {
                    let user = hub.as_ref().and_then(|hub| hub.user(&sid)).cloned();
                    let source = sources.get_mut(&sid);
                    if let (Some(user), Some(source)) = (user, source) {
                        let expected = matches!(&source.state, State::Requested { token: asked, .. } if *asked == token);
                        if let (true, Some(host)) = (expected, user.ip4) {
                            let security = if protocol == SECURE {
                                Security::Tls { keyprint: user.keyprint }
                            } else {
                                Security::Plain
                            };
                            source.state = State::Active;
                            let fresh = senders.len() as u32;
                            let sender = *senders.entry(user.cid).or_insert(fresh);
                            let rate = source.rate;
                            running.spawn(work(shared.clone(), Target { sender, sid, host, port, security, token, rate }));
                        }
                    }
                }
                Ok(HubEvent::Refused { sid, code, text, token }) => {
                    if let Some(source) = sources.get_mut(&sid) {
                        let asked = match &source.state {
                            State::Requested { token: asked, secure, .. }
                                if token.as_ref().is_none_or(|token| token == asked) => Some(*secure),
                            _ => None,
                        };
                        match asked {
                            Some(true) if code % 100 == 41 => {
                                source.plain_only = true;
                                source.state = State::Idle(Instant::now());
                            }
                            Some(_) => {
                                source.fail(tuning.retry_base);
                                last_error = Some(format!("a user with the file refused the connection: {text}"));
                            }
                            None => {}
                        }
                    }
                }
                Ok(HubEvent::Left { sid }) => {
                    if let Some(source) = sources.get_mut(&sid) {
                        if !matches!(source.state, State::Active) {
                            source.state = State::Dead;
                        }
                    }
                }
                Err(error) => {
                    hub = None;
                    last_error = Some(error.to_string());
                    reconnect_at = Instant::now();
                    if let HubError::Rejected { hold, .. } = error {
                        // Coming straight back after a kick gets a client banned
                        joined = None;
                        match kick_wait(hold, tuning.kick_wait) {
                            Some(wait) => reconnect_at += wait,
                            None => {
                                reconnects = MAX_HUB_RECONNECTS;
                                ban.clone_from(&last_error);
                            }
                        }
                    }
                }
            },
            joined = running.join_next(), if !running.is_empty() => {
                let report = match joined {
                    Some(Ok(report)) => report,
                    Some(Err(error)) => break Err(format!("worker stopped: {error}")),
                    None => continue,
                };
                let Some(source) = sources.get_mut(&report.sid) else {
                    if let Exit::Fatal(reason) = report.exit {
                        break Err(reason);
                    }
                    continue;
                };
                source.rate = report.rate;
                if report.served {
                    source.failures = 0;
                }
                match report.exit {
                    Exit::Idle | Exit::Cancelled => source.state = State::Idle(Instant::now()),
                    Exit::SlotsFull => {
                        source.state = State::Idle(Instant::now() + tuning.slot_retry);
                        last_error = Some("every user with the file has all upload slots in use".into());
                    }
                    Exit::Gone(reason) => {
                        source.state = State::Dead;
                        last_error = Some(reason);
                    }
                    Exit::Corrupt => {
                        source.state = State::Dead;
                        last_error = Some("a user sent data that does not match the file's hash (TTH)".into());
                    }
                    Exit::Failed(reason) => {
                        source.fail(tuning.retry_base);
                        last_error = Some(reason);
                    }
                    Exit::Fatal(reason) => break Err(reason),
                }
            }
        }
    };

    if cancel.is_cancelled() {
        let _ = timeout(Duration::from_secs(5), async {
            while running.join_next().await.is_some() {}
        })
        .await;
    }
    running.shutdown().await;
    connections.store(0, Ordering::Relaxed);
    if let Err(error) = outcome {
        let snapshot = shared.plan().done().clone();
        write_map(&part_path, job.size, &map_id, &snapshot).await;
        return Err(error);
    }

    let checked = checked_whole || shared.checks.known();
    if !checked
        && !tree_root(&part_path, &cancel)
            .await?
            .eq_ignore_ascii_case(&job.tth)
    {
        let _ = tokio::fs::remove_file(&part_path).await;
        let _ = tokio::fs::remove_file(map_path_for(&part_path)).await;
        return Err("the downloaded data does not match the file's hash (TTH)".into());
    }
    let path = finalize_part(&part_path, job.out_path, job.auto_rename)
        .await
        .map_err(|error| error.to_string())?;
    let _ = tokio::fs::remove_file(map_path_for(&part_path)).await;
    Ok(path)
}

fn out_path(dir: &str, name: &str, tth: &str) -> PathBuf {
    let name = if name.is_empty() { tth } else { name };
    PathBuf::from(dir).join(crate::engine::util::safe_filename(name, "adc-download"))
}

fn map_id(tth: &str) -> String {
    format!("urn:tree:tiger:{tth}")
}

pub(crate) fn content_for_uri(uri: &str) -> Option<(u64, String)> {
    let file = parse_dchub_file_uri(uri)?;
    Some((file.file_size, map_id(&file.tth?)))
}

pub(crate) fn partial_path_for_uri(uri: &str, dir: &str) -> Option<PathBuf> {
    let file = parse_dchub_file_uri(uri)?;
    let tth = file.tth?;
    Some(part_path_for(&out_path(dir, &file.file_name, &tth)))
}

#[allow(clippy::too_many_arguments)]
pub async fn run_adc_download(
    uri: &str,
    dir: &str,
    opts: &EngineOptions,
    total: Arc<AtomicU64>,
    completed: Arc<AtomicU64>,
    speed: Arc<AtomicU64>,
    connections: Arc<AtomicU32>,
    cancel_token: CancellationToken,
) -> Result<PathBuf, String> {
    if !is_adc_uri(uri) {
        return Err(format!("not an ADC/DC URI: {uri}"));
    }
    let hub = parse_adc_hub_uri(uri).map_err(|e| e.to_string())?;
    let file = parse_dchub_file_uri(uri).ok_or_else(|| {
        "the link names a hub but no file; it needs TTH, xl (size) and dn (name)".to_string()
    })?;
    let Some(tth) = file.tth else {
        return Err("ADC/DC URI missing TTH parameter".to_string());
    };
    if file.file_size == 0 {
        return Err("ADC/DC URI missing xl/size parameter".to_string());
    }
    total.store(file.file_size, Ordering::Relaxed);
    if hub.dialect == HubDialect::Nmdc {
        return Err(
            "this hub address uses the older NMDC protocol (dchub://, nmdc://), which is not supported; use the hub's adc:// or adcs:// address".to_string(),
        );
    }
    if cancel_token.is_cancelled() {
        return Err("cancelled".into());
    }
    let proxy = opts.p2p_proxy_connector()?;
    let target = out_path(dir, &file.file_name, &tth);
    let job = Job {
        hub,
        tth,
        size: file.file_size,
        out_path: &target,
        auto_rename: opts.get_bool("auto-file-renaming").unwrap_or(true),
        identity: Identity::new(rand::random()),
        tuning: Tuning::default(),
    };
    let transfer = download(job, completed.clone(), connections, cancel_token, proxy);
    tokio::pin!(transfer);
    let mut interval = tokio::time::interval(Duration::from_secs(1));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut prev = completed.load(Ordering::Relaxed);
    let result = loop {
        tokio::select! {
            result = &mut transfer => break result,
            _ = interval.tick() => {
                let current = completed.load(Ordering::Relaxed);
                speed.store(current.saturating_sub(prev), Ordering::Relaxed);
                prev = current;
            }
        }
    };
    speed.store(0, Ordering::Relaxed);
    result
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use tokio::net::{TcpListener, TcpStream};

    use super::*;

    #[derive(Clone)]
    struct MockUser {
        sid: &'static str,
        port: u16,
        active: bool,
        secure: bool,
        has: bool,
    }

    #[derive(Clone, Default)]
    struct HubBehaviour {
        nick_taken: usize,
        password: bool,
        refuse_secure: bool,
        silent: bool,
        drops: usize,
        stay: Duration,
        farewell: &'static str,
        greeting: &'static str,
        refused: std::ops::Range<usize>,
        refusal: &'static str,
        ends_after_request: bool,
    }

    struct MockHub {
        port: u16,
        logins: Arc<AtomicUsize>,
        searches: Arc<AtomicUsize>,
        protocols: Arc<Mutex<Vec<String>>>,
        ids: Arc<Mutex<Vec<String>>>,
    }

    #[derive(Clone, Default)]
    struct PeerBehaviour {
        slots_full: usize,
        slots_full_at: Option<usize>,
        not_available: bool,
        cut_after: Option<usize>,
        corrupt: bool,
        corrupt_block: Option<u64>,
        no_leaves: bool,
        delay: Duration,
    }

    struct MockPeer {
        port: u16,
        connections: Arc<AtomicUsize>,
        requests: Arc<Mutex<Vec<(u64, u64)>>>,
    }

    impl MockPeer {
        fn requests(&self) -> Vec<(u64, u64)> {
            self.requests.lock().unwrap().clone()
        }
    }

    async fn read_line(sock: &mut TcpStream) -> Option<String> {
        let mut line = Vec::new();
        let mut byte = [0u8; 1];
        loop {
            if sock.read(&mut byte).await.ok()? == 0 {
                return None;
            }
            if byte[0] == b'\n' {
                return Some(String::from_utf8_lossy(&line).into_owned());
            }
            line.push(byte[0]);
        }
    }

    fn sample(len: usize) -> Arc<Vec<u8>> {
        Arc::new((0..len).map(|i| (i * 13 + 5) as u8).collect())
    }

    fn tth_of(data: &[u8]) -> String {
        proto::base32(&blockcheck::block_hash(data))
    }

    async fn hub(users: Vec<MockUser>, tth: String, size: u64, behaviour: HubBehaviour) -> MockHub {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock = MockHub {
            port: listener.local_addr().unwrap().port(),
            logins: Arc::new(AtomicUsize::new(0)),
            searches: Arc::new(AtomicUsize::new(0)),
            protocols: Arc::new(Mutex::new(Vec::new())),
            ids: Arc::new(Mutex::new(Vec::new())),
        };
        let ids = mock.ids.clone();
        let (logins, searches, protocols) = (
            mock.logins.clone(),
            mock.searches.clone(),
            mock.protocols.clone(),
        );
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                let (users, tth, behaviour) = (users.clone(), tth.clone(), behaviour.clone());
                let (logins, searches, protocols) =
                    (logins.clone(), searches.clone(), protocols.clone());
                let ids = ids.clone();
                tokio::spawn(async move {
                    let Some(hello) = read_line(&mut sock).await else {
                        return;
                    };
                    assert_eq!(hello, "HSUP ADBASE ADTIGR");
                    let _ = sock
                        .write_all(b"ISUP ADBASE ADTIGR\nISID AAAB\nIINF CT32 NIhub\n")
                        .await;
                    let Some(info) = read_line(&mut sock).await else {
                        return;
                    };
                    assert!(info.starts_with("BINF AAAB ID"), "{info}");
                    assert!(
                        info.contains(" PD") && info.contains(" NIRisuko-"),
                        "{info}"
                    );
                    let login = logins.fetch_add(1, Ordering::Relaxed);
                    let id = info.split(' ').find_map(|word| word.strip_prefix("ID"));
                    ids.lock().unwrap().push(id.unwrap().to_string());
                    if login < behaviour.nick_taken {
                        let _ = sock.write_all(b"ISTA 222 Nick\\staken\n").await;
                        return;
                    }
                    if behaviour.password {
                        let _ = sock.write_all(b"IGPA AAAAAAAAAAAAAAAA\n").await;
                        tokio::time::sleep(Duration::from_millis(200)).await;
                        return;
                    }
                    if behaviour.refused.contains(&login) {
                        tokio::time::sleep(behaviour.stay).await;
                        let _ = sock.write_all(behaviour.refusal.as_bytes()).await;
                        return;
                    }
                    let _ = sock.write_all(behaviour.greeting.as_bytes()).await;
                    for user in &users {
                        let mut line =
                            format!("BINF {} ID{}CID NIuser\\s{}", user.sid, user.sid, user.sid);
                        if user.active {
                            line.push_str(" I4127.0.0.1");
                        }
                        let features: Vec<&str> = [(user.active, "TCP4"), (user.secure, "ADC0")]
                            .into_iter()
                            .filter(|(on, _)| *on)
                            .map(|(_, name)| name)
                            .collect();
                        line.push_str(&format!(" SU{}\n", features.join(",")));
                        let _ = sock.write_all(line.as_bytes()).await;
                    }
                    let _ = sock.write_all(format!("{info}\n").as_bytes()).await;
                    if login < behaviour.drops {
                        tokio::time::sleep(behaviour.stay).await;
                        let _ = sock.write_all(behaviour.farewell.as_bytes()).await;
                        // Windows drops the farewell when the socket closes with something unread
                        let _ = sock.shutdown().await;
                        while read_line(&mut sock).await.is_some() {}
                        return;
                    }
                    while let Some(line) = read_line(&mut sock).await {
                        let words: Vec<&str> = line.split(' ').collect();
                        if words[0] == "FSCH" {
                            searches.fetch_add(1, Ordering::Relaxed);
                            assert!(
                                words.contains(&"+TCP4")
                                    && words.contains(&format!("TR{tth}").as_str()),
                                "{line}"
                            );
                            let token = words
                                .iter()
                                .find_map(|word| word.strip_prefix("TO"))
                                .unwrap();
                            for user in users.iter().filter(|user| user.has) {
                                let reply = format!(
                                    "DRES {} AAAB FN/share/a\\sfile.bin SI{size} SL1 TO{token} TR{tth}\n",
                                    user.sid
                                );
                                let _ = sock.write_all(reply.as_bytes()).await;
                            }
                        } else if words[0] == "DRCM" {
                            let (sid, protocol, token) = (words[2], words[3], words[4]);
                            protocols.lock().unwrap().push(protocol.to_string());
                            if behaviour.silent {
                                continue;
                            }
                            let user = users.iter().find(|user| user.sid == sid).unwrap();
                            let reply = if behaviour.refuse_secure && protocol == SECURE {
                                format!("DSTA {sid} AAAB 141 Protocol\\sunsupported PR{protocol} TO{token}\n")
                            } else {
                                format!("DCTM {sid} AAAB {protocol} {} {token}\n", user.port)
                            };
                            let _ = sock.write_all(reply.as_bytes()).await;
                            if behaviour.ends_after_request {
                                break;
                            }
                        }
                    }
                    let _ = sock.write_all(behaviour.farewell.as_bytes()).await;
                });
            }
        });
        mock
    }

    async fn peer(data: Arc<Vec<u8>>, behaviour: PeerBehaviour) -> MockPeer {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let mock = MockPeer {
            port: listener.local_addr().unwrap().port(),
            connections: Arc::new(AtomicUsize::new(0)),
            requests: Arc::new(Mutex::new(Vec::new())),
        };
        let (connections, requests) = (mock.connections.clone(), mock.requests.clone());
        let asked = Arc::new(AtomicUsize::new(0));
        tokio::spawn(async move {
            loop {
                let Ok((mut sock, _)) = listener.accept().await else {
                    return;
                };
                connections.fetch_add(1, Ordering::Relaxed);
                let (data, behaviour) = (data.clone(), behaviour.clone());
                let (requests, asked) = (requests.clone(), asked.clone());
                tokio::spawn(async move {
                    if read_line(&mut sock).await.as_deref() != Some("CSUP ADBASE ADTIGR") {
                        return;
                    }
                    let _ = sock.write_all(b"CSUP ADBASE ADTIGR\n").await;
                    let Some(info) = read_line(&mut sock).await else {
                        return;
                    };
                    assert!(
                        info.starts_with("CINF ID") && info.contains(" TO"),
                        "{info}"
                    );
                    let _ = sock.write_all(b"CINF IDPEERCID\n").await;
                    while let Some(line) = read_line(&mut sock).await {
                        let words: Vec<&str> = line.split(' ').collect();
                        if words[1] == "tthl" {
                            assert_eq!(&words[3..], ["0", "-1"], "{line}");
                            if behaviour.no_leaves {
                                let _ = sock.write_all(b"CSTA 151 File\\snot\\savailable\n").await;
                                continue;
                            }
                            let leaves: Vec<u8> =
                                data.chunks(1024).flat_map(blockcheck::block_hash).collect();
                            let head = format!("CSND tthl {} 0 {}\n", words[2], leaves.len());
                            let _ = sock.write_all(head.as_bytes()).await;
                            let _ = sock.write_all(&leaves).await;
                            continue;
                        }
                        assert_eq!((words[0], words[1]), ("CGET", "file"), "{line}");
                        let start: u64 = words[3].parse().unwrap();
                        let len: u64 = words[4].parse().unwrap();
                        let turn = asked.fetch_add(1, Ordering::Relaxed);
                        if turn < behaviour.slots_full || behaviour.slots_full_at == Some(turn) {
                            let _ = sock.write_all(b"CSTA 153 Slots\\sfull\n").await;
                            continue;
                        }
                        if behaviour.not_available {
                            let _ = sock.write_all(b"CSTA 151 File\\snot\\savailable\n").await;
                            continue;
                        }
                        requests.lock().unwrap().push((start, start + len));
                        tokio::time::sleep(behaviour.delay).await;
                        let mut body = data[start as usize..(start + len) as usize].to_vec();
                        for (offset, byte) in body.iter_mut().enumerate() {
                            let block = (start + offset as u64) / 1024;
                            if behaviour.corrupt || behaviour.corrupt_block == Some(block) {
                                *byte ^= 0xff;
                            }
                        }
                        let head = format!("CSND file {} {start} {len}\n", words[2]);
                        let _ = sock.write_all(head.as_bytes()).await;
                        match behaviour.cut_after {
                            Some(keep) if turn == behaviour.slots_full => {
                                let _ = sock.write_all(&body[..keep.min(body.len())]).await;
                                return;
                            }
                            _ => {
                                let _ = sock.write_all(&body).await;
                            }
                        }
                    }
                });
            }
        });
        mock
    }

    fn user(sid: &'static str, peer: &MockPeer) -> MockUser {
        MockUser {
            sid,
            port: peer.port,
            active: true,
            secure: false,
            has: true,
        }
    }

    fn fast() -> Tuning {
        Tuning {
            segment: 16,
            result_wait: Duration::from_millis(150),
            request_wait: Duration::from_millis(300),
            slot_retry: Duration::from_millis(30),
            retry_base: Duration::from_millis(10),
            body_timeout: Duration::from_secs(2),
            tick: Duration::from_millis(20),
            steady_session: Duration::from_secs(60),
            kick_wait: Duration::from_millis(10),
        }
    }

    async fn run(
        hub: &MockHub,
        data: &[u8],
        out: &Path,
        tuning: Tuning,
    ) -> Result<PathBuf, String> {
        let job = Job {
            hub: HubInfo {
                host: "127.0.0.1".into(),
                port: hub.port,
                tls: false,
                dialect: HubDialect::Adc,
                keyprint: None,
            },
            tth: tth_of(data),
            size: data.len() as u64,
            out_path: out,
            auto_rename: true,
            identity: Identity::new([1u8; 24]),
            tuning,
        };
        download(
            job,
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU32::new(0)),
            CancellationToken::new(),
            risuko_http::ProxyConnector::direct(),
        )
        .await
    }

    fn covered(ranges: &[(u64, u64)]) -> u64 {
        ranges.iter().map(|(a, b)| b - a).sum()
    }

    #[tokio::test]
    async fn downloads_a_file_from_a_user_found_by_its_hash() {
        let data = sample(100);
        let source = peer(data.clone(), PeerBehaviour::default()).await;
        let hub = hub(
            vec![user("AAAC", &source)],
            tth_of(&data),
            100,
            HubBehaviour::default(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let saved = run(&hub, &data, &out, fast()).await.unwrap();
        assert_eq!(std::fs::read(saved).unwrap(), *data);
        assert_eq!(covered(&source.requests()), 100);
        assert_eq!(hub.searches.load(Ordering::Relaxed), 1);
        assert_eq!(*hub.protocols.lock().unwrap(), vec![PLAIN.to_string()]);
        assert!(!part_path_for(&out).exists());
        assert!(!map_path_for(&part_path_for(&out)).exists());
    }

    #[tokio::test]
    async fn two_users_share_the_file() {
        let data = sample(160);
        let slow = PeerBehaviour {
            delay: Duration::from_millis(10),
            ..PeerBehaviour::default()
        };
        let (a, b) = (
            peer(data.clone(), slow.clone()).await,
            peer(data.clone(), slow).await,
        );
        let hub = hub(
            vec![user("AAAC", &a), user("AAAD", &b)],
            tth_of(&data),
            160,
            HubBehaviour::default(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        run(&hub, &data, &out, fast()).await.unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        assert!(!a.requests().is_empty() && !b.requests().is_empty());
        assert_eq!(covered(&a.requests()) + covered(&b.requests()), 160);
    }

    #[tokio::test]
    async fn a_user_with_no_free_slot_is_asked_again() {
        let data = sample(40);
        let source = peer(
            data.clone(),
            PeerBehaviour {
                slots_full: 2,
                ..PeerBehaviour::default()
            },
        )
        .await;
        let hub = hub(
            vec![user("AAAC", &source)],
            tth_of(&data),
            40,
            HubBehaviour::default(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        run(&hub, &data, &out, fast()).await.unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        assert_eq!(source.connections.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn a_file_nobody_has_is_reported_after_a_few_searches() {
        let data = sample(40);
        let source = peer(data.clone(), PeerBehaviour::default()).await;
        let mut absent = user("AAAC", &source);
        absent.has = false;
        let hub = hub(vec![absent], tth_of(&data), 40, HubBehaviour::default()).await;
        let dir = tempfile::tempdir().unwrap();
        let err = run(&hub, &data, &dir.path().join("f.bin"), fast())
            .await
            .unwrap_err();
        assert_eq!(err, AdcError::NoSource.to_string());
        assert_eq!(hub.searches.load(Ordering::Relaxed), 3);
    }

    #[tokio::test]
    async fn users_who_cannot_accept_connections_are_reported_as_such() {
        let data = sample(40);
        let source = peer(data.clone(), PeerBehaviour::default()).await;
        let mut passive = user("AAAC", &source);
        passive.active = false;
        let hub = hub(vec![passive], tth_of(&data), 40, HubBehaviour::default()).await;
        let dir = tempfile::tempdir().unwrap();
        let err = run(&hub, &data, &dir.path().join("f.bin"), fast())
            .await
            .unwrap_err();
        assert!(err.contains("cannot accept incoming connections"), "{err}");
        assert!(hub.protocols.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_taken_nickname_is_replaced_and_a_password_hub_is_explained() {
        let data = sample(24);
        let source = peer(data.clone(), PeerBehaviour::default()).await;
        let crowded = hub(
            vec![user("AAAC", &source)],
            tth_of(&data),
            24,
            HubBehaviour {
                nick_taken: 2,
                ..HubBehaviour::default()
            },
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        run(&crowded, &data, &dir.path().join("f.bin"), fast())
            .await
            .unwrap();
        assert_eq!(crowded.logins.load(Ordering::Relaxed), 3);

        let private = hub(
            vec![user("AAAC", &source)],
            tth_of(&data),
            24,
            HubBehaviour {
                password: true,
                ..HubBehaviour::default()
            },
        )
        .await;
        let err = run(&private, &data, &dir.path().join("g.bin"), fast())
            .await
            .unwrap_err();
        assert!(err.contains("registered users"), "{err}");
    }

    #[tokio::test]
    async fn without_a_hash_tree_bad_data_is_caught_at_the_end_and_thrown_away() {
        let data = sample(40);
        let source = peer(
            data.clone(),
            PeerBehaviour {
                corrupt: true,
                no_leaves: true,
                ..PeerBehaviour::default()
            },
        )
        .await;
        let hub = hub(
            vec![user("AAAC", &source)],
            tth_of(&data),
            40,
            HubBehaviour::default(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let err = run(&hub, &data, &out, fast()).await.unwrap_err();
        assert!(err.contains("does not match"), "{err}");
        assert!(!out.exists());
        assert!(!part_path_for(&out).exists());
        assert!(!map_path_for(&part_path_for(&out)).exists());
    }

    fn blocks_tuning() -> Tuning {
        Tuning {
            segment: 1024,
            ..fast()
        }
    }

    #[tokio::test]
    async fn a_user_sending_bad_data_is_dropped_and_the_file_still_completes() {
        let data = sample(8 * 1024);
        let liar = peer(
            data.clone(),
            PeerBehaviour {
                corrupt: true,
                ..PeerBehaviour::default()
            },
        )
        .await;
        let honest = peer(
            data.clone(),
            PeerBehaviour {
                delay: Duration::from_millis(5),
                ..PeerBehaviour::default()
            },
        )
        .await;
        let hub = hub(
            vec![user("AAAC", &liar), user("AAAD", &honest)],
            tth_of(&data),
            data.len() as u64,
            HubBehaviour::default(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        run(&hub, &data, &out, blocks_tuning()).await.unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        assert_eq!(liar.requests().len(), 1, "{:?}", liar.requests());
        assert_eq!(covered(&honest.requests()), 8 * 1024);
        assert_eq!(hub.searches.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn one_bad_block_costs_only_that_block_and_the_rest_is_kept_for_the_next_run() {
        let data = sample(4 * 1024);
        let flawed = peer(
            data.clone(),
            PeerBehaviour {
                corrupt_block: Some(2),
                ..PeerBehaviour::default()
            },
        )
        .await;
        let first = hub(
            vec![user("AAAC", &flawed)],
            tth_of(&data),
            data.len() as u64,
            HubBehaviour::default(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let quick = Tuning {
            result_wait: Duration::from_millis(40),
            ..blocks_tuning()
        };
        let err = run(&first, &data, &out, quick).await.unwrap_err();
        assert!(err.contains("does not match"), "{err}");
        let part = part_path_for(&out);
        let saved: serde_json::Value =
            serde_json::from_slice(&std::fs::read(map_path_for(&part)).unwrap()).unwrap();
        assert_eq!(saved["done"], serde_json::json!([[0, 2048]]));

        let clean = peer(data.clone(), PeerBehaviour::default()).await;
        let second = hub(
            vec![user("AAAC", &clean)],
            tth_of(&data),
            data.len() as u64,
            HubBehaviour::default(),
        )
        .await;
        run(&second, &data, &out, blocks_tuning()).await.unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        assert_eq!(clean.requests(), vec![(2048, 3072), (3072, 4096)]);
    }

    #[tokio::test]
    async fn a_block_damaged_on_disk_is_found_and_fetched_again() {
        let data = sample(4 * 1024);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let part = part_path_for(&out);
        let mut on_disk = data.to_vec();
        on_disk[1024..2048].fill(0);
        std::fs::write(&part, &on_disk).unwrap();
        let id = format!("urn:tree:tiger:{}", tth_of(&data));
        std::fs::write(
            map_path_for(&part),
            serde_json::json!({ "size": 4096, "urn": id, "done": [[0, 4096]] }).to_string(),
        )
        .unwrap();
        let source = peer(data.clone(), PeerBehaviour::default()).await;
        let hub = hub(
            vec![user("AAAC", &source)],
            tth_of(&data),
            4096,
            HubBehaviour::default(),
        )
        .await;
        run(&hub, &data, &out, blocks_tuning()).await.unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        assert_eq!(source.requests(), vec![(1024, 2048)]);
    }

    #[tokio::test]
    async fn a_finished_file_that_is_already_right_needs_no_hub() {
        let data = sample(3000);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let part = part_path_for(&out);
        std::fs::write(&part, &*data).unwrap();
        let id = format!("urn:tree:tiger:{}", tth_of(&data));
        std::fs::write(
            map_path_for(&part),
            serde_json::json!({ "size": 3000, "urn": id, "done": [[0, 3000]] }).to_string(),
        )
        .unwrap();
        let source = peer(data.clone(), PeerBehaviour::default()).await;
        let hub = hub(
            vec![user("AAAC", &source)],
            tth_of(&data),
            3000,
            HubBehaviour::default(),
        )
        .await;
        run(&hub, &data, &out, blocks_tuning()).await.unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        assert_eq!(hub.logins.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn a_damaged_finished_file_starts_over_when_nobody_has_the_hash_tree() {
        let data = sample(3000);
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let part = part_path_for(&out);
        std::fs::write(&part, vec![0u8; 3000]).unwrap();
        let id = format!("urn:tree:tiger:{}", tth_of(&data));
        std::fs::write(
            map_path_for(&part),
            serde_json::json!({ "size": 3000, "urn": id, "done": [[0, 3000]] }).to_string(),
        )
        .unwrap();
        let source = peer(
            data.clone(),
            PeerBehaviour {
                no_leaves: true,
                ..PeerBehaviour::default()
            },
        )
        .await;
        let hub = hub(
            vec![user("AAAC", &source)],
            tth_of(&data),
            3000,
            HubBehaviour::default(),
        )
        .await;
        run(&hub, &data, &out, blocks_tuning()).await.unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        assert_eq!(covered(&source.requests()), 3000);
    }

    #[tokio::test]
    async fn a_refused_encrypted_connection_is_retried_in_plain() {
        let data = sample(40);
        let source = peer(data.clone(), PeerBehaviour::default()).await;
        let mut secure = user("AAAC", &source);
        secure.secure = true;
        let hub = hub(
            vec![secure],
            tth_of(&data),
            40,
            HubBehaviour {
                refuse_secure: true,
                ..HubBehaviour::default()
            },
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        run(&hub, &data, &out, fast()).await.unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        assert_eq!(
            *hub.protocols.lock().unwrap(),
            vec![SECURE.to_string(), PLAIN.to_string()]
        );
    }

    #[tokio::test]
    async fn a_dropped_connection_continues_where_it_stopped() {
        let data = sample(48);
        let source = peer(
            data.clone(),
            PeerBehaviour {
                cut_after: Some(5),
                ..PeerBehaviour::default()
            },
        )
        .await;
        let hub = hub(
            vec![user("AAAC", &source)],
            tth_of(&data),
            48,
            HubBehaviour::default(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        run(&hub, &data, &out, fast()).await.unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), *data);
        let requests = source.requests();
        assert_eq!(requests[0], (0, 16));
        assert_eq!(requests[1].0, 5);
        assert_eq!(covered(&requests), 16 + 43);
    }

    #[tokio::test]
    async fn users_who_never_connect_or_stopped_sharing_end_the_download_with_a_reason() {
        let data = sample(24);
        let source = peer(data.clone(), PeerBehaviour::default()).await;
        let silent = hub(
            vec![user("AAAC", &source)],
            tth_of(&data),
            24,
            HubBehaviour {
                silent: true,
                ..HubBehaviour::default()
            },
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let quick = Tuning {
            request_wait: Duration::from_millis(40),
            result_wait: Duration::from_millis(60),
            ..fast()
        };
        let err = run(&silent, &data, &dir.path().join("f.bin"), quick)
            .await
            .unwrap_err();
        assert!(err.contains("did not open a connection"), "{err}");

        let gone = peer(
            data.clone(),
            PeerBehaviour {
                not_available: true,
                ..PeerBehaviour::default()
            },
        )
        .await;
        let hub = hub(
            vec![user("AAAC", &gone)],
            tth_of(&data),
            24,
            HubBehaviour::default(),
        )
        .await;
        let err = run(&hub, &data, &dir.path().join("g.bin"), quick)
            .await
            .unwrap_err();
        assert!(err.contains("no longer shares"), "{err}");
    }

    async fn start(uri: &str) -> (Result<PathBuf, String>, u64) {
        let total = Arc::new(AtomicU64::new(0));
        let dir = tempfile::tempdir().unwrap();
        let result = run_adc_download(
            uri,
            dir.path().to_str().unwrap(),
            &EngineOptions::from_config(&serde_json::Map::new(), &serde_json::Map::new()),
            total.clone(),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU32::new(0)),
            CancellationToken::new(),
        )
        .await;
        (result, total.load(Ordering::Relaxed))
    }

    #[tokio::test]
    async fn links_that_cannot_work_are_refused_with_the_reason() {
        let tth = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567ABCDEFG";
        assert!(start("magnet:?xt=urn:btih:abcd").await.0.is_err());
        let (hub_only, _) = start("adc://hub.example.com:411").await;
        assert!(hub_only.unwrap_err().contains("names a hub but no file"));
        let (no_hash, _) = start("adc://hub.example.com:411/?dn=a.bin&xl=5").await;
        assert!(no_hash.unwrap_err().contains("missing TTH"));
        let (no_size, _) = start(&format!("adc://hub.example.com:411/?TTH={tth}&dn=a.bin")).await;
        assert!(no_size.unwrap_err().contains("missing xl/size"));
        let (old, total) = start(&format!(
            "dchub://hub.example.com:411/?TTH={tth}&xl=42&dn=a.bin"
        ))
        .await;
        assert!(old.unwrap_err().contains("NMDC"));
        assert_eq!(total, 42);
    }

    #[tokio::test]
    async fn downloads_from_one_hub_log_in_with_their_own_identity() {
        let data = sample(40);
        let source = peer(data.clone(), PeerBehaviour::default()).await;
        let hub = hub(
            vec![user("AAAC", &source)],
            tth_of(&data),
            40,
            HubBehaviour::default(),
        )
        .await;
        let uri = format!(
            "adc://127.0.0.1:{}/?TTH={}&xl=40&dn=a.bin",
            hub.port,
            tth_of(&data)
        );
        let opts = EngineOptions::from_config(&serde_json::Map::new(), &serde_json::Map::new());
        for _ in 0..2 {
            let dir = tempfile::tempdir().unwrap();
            run_adc_download(
                &uri,
                dir.path().to_str().unwrap(),
                &opts,
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicU64::new(0)),
                Arc::new(AtomicU32::new(0)),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        }
        let ids = hub.ids.lock().unwrap().clone();
        assert_eq!(ids.len(), 2);
        assert_ne!(ids[0], ids[1]);
    }

    #[tokio::test]
    async fn a_hub_session_that_lasted_does_not_use_up_the_reconnects() {
        let data = sample(40);
        let source = peer(data.clone(), PeerBehaviour::default()).await;
        let flaky = hub(
            vec![user("AAAC", &source)],
            tth_of(&data),
            40,
            HubBehaviour {
                drops: 5,
                stay: Duration::from_millis(80),
                ..HubBehaviour::default()
            },
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let tuning = Tuning {
            steady_session: Duration::from_millis(40),
            ..fast()
        };
        run(&flaky, &data, &dir.path().join("f.bin"), tuning)
            .await
            .unwrap();
        assert_eq!(flaky.logins.load(Ordering::Relaxed), 6);
    }

    #[tokio::test]
    async fn a_hub_that_drops_every_login_is_given_up_on() {
        let data = sample(40);
        let hub = hub(
            Vec::new(),
            tth_of(&data),
            40,
            HubBehaviour {
                drops: usize::MAX,
                ..HubBehaviour::default()
            },
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path().join("f.bin");
        let err = timeout(Duration::from_secs(5), run(&hub, &data, &out, fast()))
            .await
            .expect("the reconnects run out")
            .unwrap_err();
        assert!(err.contains("hub"), "{err}");
        assert_eq!(hub.logins.load(Ordering::Relaxed), 4);
    }

    #[tokio::test]
    async fn a_kicked_session_waits_before_it_comes_back_and_stays_away_when_told() {
        for (farewell, logins) in [
            ("IQUI AAAB MSspam\n", 4),
            ("IQUI AAAB TL0 MSspam\n", 4),
            ("IQUI AAAB TL-1 MSspam\n", 1),
            ("ISTA 231 banned TL86400\n", 1),
        ] {
            let data = sample(40);
            let behaviour = HubBehaviour {
                drops: usize::MAX,
                stay: Duration::from_millis(80),
                farewell,
                ..HubBehaviour::default()
            };
            let hub = hub(Vec::new(), tth_of(&data), 40, behaviour).await;
            let dir = tempfile::tempdir().unwrap();
            let out = dir.path().join("f.bin");
            let tuning = Tuning {
                steady_session: Duration::from_millis(40),
                result_wait: Duration::from_secs(5),
                ..fast()
            };
            let err = timeout(Duration::from_secs(5), run(&hub, &data, &out, tuning))
                .await
                .expect("kicks use up the reconnects")
                .unwrap_err();
            assert!(err.contains("spam") || err.contains("banned"), "{err}");
            assert_eq!(hub.logins.load(Ordering::Relaxed), logins, "{farewell}");
        }

        let secs = |secs| Some(Duration::from_secs(secs));
        assert_eq!(kick_wait(None, KICK_WAIT), secs(120));
        assert_eq!(kick_wait(Some(30), KICK_WAIT), secs(30));
        assert_eq!(kick_wait(Some(600), KICK_WAIT), secs(600));
        assert_eq!(kick_wait(Some(601), KICK_WAIT), None);
    }

    fn is_a_ban(error: &str) -> bool {
        let code = crate::engine::error_code::classify_error(error, "adc").to_string();
        code == "560" && crate::engine::policy::is_permanent_error(Some(&code))
    }

    #[tokio::test]
    async fn a_refused_login_waits_as_long_as_the_hub_says() {
        let data = sample(40);
        let source = peer(data.clone(), PeerBehaviour::default()).await;
        let slow_login = Duration::from_millis(500);
        for drops in [0, 1] {
            let behaviour = HubBehaviour {
                drops,
                refused: drops..drops + 1,
                refusal: "ISTA 232 banned TL1\n",
                stay: slow_login,
                greeting: "IQUI ZZZZ MSbye\n",
                ..HubBehaviour::default()
            };
            let hub = hub(vec![user("AAAC", &source)], tth_of(&data), 40, behaviour).await;
            let dir = tempfile::tempdir().unwrap();
            let tuning = Tuning {
                result_wait: Duration::from_secs(5),
                ..fast()
            };
            let started = Instant::now();
            run(&hub, &data, &dir.path().join("f.bin"), tuning)
                .await
                .unwrap();
            let waits = slow_login * (drops as u32 + 1) + Duration::from_secs(1);
            assert!(started.elapsed() >= waits, "{drops}");
            assert_eq!(hub.logins.load(Ordering::Relaxed), drops + 2);
        }
    }

    #[tokio::test]
    async fn the_download_does_not_end_before_the_hub_may_be_asked_again() {
        let data = sample(40);
        let last = MAX_HUB_RECONNECTS as usize;
        let behaviour = HubBehaviour {
            drops: last,
            refused: last..usize::MAX,
            refusal: "ISTA 232 full TL1\n",
            ..HubBehaviour::default()
        };
        let hub = hub(Vec::new(), tth_of(&data), 40, behaviour).await;
        let dir = tempfile::tempdir().unwrap();
        let started = Instant::now();
        let err = run(&hub, &data, &dir.path().join("f.bin"), fast())
            .await
            .unwrap_err();
        assert!(err.contains("full"), "{err}");
        assert!(started.elapsed() >= Duration::from_secs(1));
        assert_eq!(hub.logins.load(Ordering::Relaxed), last + 1);
    }

    #[tokio::test]
    async fn a_hub_that_wants_to_be_left_alone_is_not_asked_again() {
        for (refused, refusal, farewell, logins) in [
            (0..usize::MAX, "ISTA 231 banned\n", "", 1),
            (0..usize::MAX, "ISTA 232 no\\sproxy TL86400\n", "", 1),
            (0..usize::MAX, "IQUI AAAB TL-1 MSbanned\n", "", 1),
            (
                1..usize::MAX,
                "ISTA 232 banned TL-1\n",
                "IQUI AAAB TL0\n",
                2,
            ),
        ] {
            let data = sample(40);
            let behaviour = HubBehaviour {
                drops: usize::MAX,
                farewell,
                refused,
                refusal,
                ..HubBehaviour::default()
            };
            let hub = hub(Vec::new(), tth_of(&data), 40, behaviour).await;
            let dir = tempfile::tempdir().unwrap();
            let err = run(&hub, &data, &dir.path().join("f.bin"), fast())
                .await
                .unwrap_err();
            assert!(is_a_ban(&err), "{err}");
            assert_eq!(hub.logins.load(Ordering::Relaxed), logins, "{refusal}");
        }
    }

    #[tokio::test]
    async fn a_ban_during_a_transfer_is_still_the_reason_after_the_transfer_failed() {
        let data = sample(40);
        let source = peer(
            data.clone(),
            PeerBehaviour {
                cut_after: Some(4),
                ..PeerBehaviour::default()
            },
        )
        .await;
        let behaviour = HubBehaviour {
            ends_after_request: true,
            farewell: "IQUI AAAB TL-1 MSspam\n",
            ..HubBehaviour::default()
        };
        let hub = hub(vec![user("AAAC", &source)], tth_of(&data), 40, behaviour).await;
        let dir = tempfile::tempdir().unwrap();
        let err = run(&hub, &data, &dir.path().join("f.bin"), fast())
            .await
            .unwrap_err();
        assert_eq!(source.requests().len(), 1);
        assert!(is_a_ban(&err), "{err}");
    }

    #[tokio::test]
    async fn waiting_for_the_hub_can_be_cancelled() {
        let data = sample(40);
        let behaviour = HubBehaviour {
            refused: 0..usize::MAX,
            refusal: "ISTA 232 banned TL600\n",
            ..HubBehaviour::default()
        };
        let hub = hub(Vec::new(), tth_of(&data), 40, behaviour).await;
        let dir = tempfile::tempdir().unwrap();
        let uri = format!(
            "adc://127.0.0.1:{}/?TTH={}&xl=40&dn=a.bin",
            hub.port,
            tth_of(&data)
        );
        let options = EngineOptions::from_config(&serde_json::Map::new(), &serde_json::Map::new());
        let cancel = CancellationToken::new();
        let waiting = run_adc_download(
            &uri,
            dir.path().to_str().unwrap(),
            &options,
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU32::new(0)),
            cancel.clone(),
        );
        tokio::pin!(waiting);
        while hub.logins.load(Ordering::Relaxed) == 0 {
            let step = timeout(Duration::from_millis(20), &mut waiting).await;
            assert!(step.is_err(), "{step:?}");
        }
        assert!(timeout(Duration::from_millis(200), &mut waiting)
            .await
            .is_err());
        assert_eq!(hub.logins.load(Ordering::Relaxed), 1);
        cancel.cancel();
        let stopped = timeout(Duration::from_secs(5), waiting).await.unwrap();
        assert_eq!(stopped.unwrap_err(), "cancelled");
    }

    #[tokio::test]
    async fn a_user_starts_with_a_small_piece_and_keeps_its_pace_when_asked_again() {
        const HALF: u64 = 512 * 1024;
        let data = sample(6 * 1024 * 1024);
        let source = peer(
            data.clone(),
            PeerBehaviour {
                slots_full_at: Some(1),
                ..PeerBehaviour::default()
            },
        )
        .await;
        let hub = hub(
            vec![user("AAAC", &source)],
            tth_of(&data),
            data.len() as u64,
            HubBehaviour::default(),
        )
        .await;
        let dir = tempfile::tempdir().unwrap();
        let tuning = Tuning {
            segment: 4 * 1024 * 1024,
            body_timeout: Duration::from_secs(30),
            ..fast()
        };
        run(&hub, &data, &dir.path().join("f.bin"), tuning)
            .await
            .unwrap();
        assert_eq!(
            source.requests(),
            vec![(0, HALF), (HALF, 9 * HALF), (9 * HALF, 12 * HALF)]
        );
    }

    #[tokio::test]
    async fn a_partial_names_its_file_before_the_hub_is_reached() {
        let port = {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            listener.local_addr().unwrap().port()
        };
        let data = sample(40);
        let dir = tempfile::tempdir().unwrap();
        let uri = format!(
            "adc://127.0.0.1:{port}/?TTH={}&xl=40&dn=a.bin",
            tth_of(&data)
        );
        run_adc_download(
            &uri,
            dir.path().to_str().unwrap(),
            &EngineOptions::from_config(&serde_json::Map::new(), &serde_json::Map::new()),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU32::new(0)),
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        let map = std::fs::read(map_path_for(&dir.path().join("a.bin.part"))).unwrap();
        let (size, urn) = content_for_uri(&uri).unwrap();
        let done = crate::engine::gnutella::swarm::read_map(&map, size, &urn).unwrap();
        assert_eq!(done.total(), 0);
    }

    #[tokio::test]
    #[ignore = "needs a live hub: set ADC_INTEROP_HUB and ADC_INTEROP_FILE"]
    async fn interop_download_from_a_live_hub() {
        let hub = std::env::var("ADC_INTEROP_HUB").expect("ADC_INTEROP_HUB");
        let file = std::env::var("ADC_INTEROP_FILE").expect("ADC_INTEROP_FILE");
        let data = std::fs::read(&file).unwrap();
        let separator = if hub.contains('?') { '&' } else { '?' };
        let uri = format!(
            "{hub}{separator}TTH={}&xl={}&dn=copy.bin",
            tth_of(&data),
            data.len()
        );
        let dir = tempfile::tempdir().unwrap();
        let completed = Arc::new(AtomicU64::new(0));
        let saved = run_adc_download(
            &uri,
            dir.path().to_str().unwrap(),
            &EngineOptions::from_config(&serde_json::Map::new(), &serde_json::Map::new()),
            Arc::new(AtomicU64::new(0)),
            completed.clone(),
            Arc::new(AtomicU64::new(0)),
            Arc::new(AtomicU32::new(0)),
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(std::fs::read(saved).unwrap(), data);
        assert_eq!(completed.load(Ordering::Relaxed), data.len() as u64);
        assert_eq!(
            TREES_ACCEPTED.load(Ordering::Relaxed),
            1,
            "the live peer should have supplied a usable hash tree"
        );
    }

    #[test]
    fn the_partial_file_is_named_after_the_link() {
        let tth = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567ABCDEFG";
        assert_eq!(
            partial_path_for_uri(&format!("adc://h:411/?TTH={tth}&xl=5&dn=a%2Fb.bin"), "/d"),
            Some(PathBuf::from("/d/a_b.bin.part"))
        );
        assert_eq!(
            partial_path_for_uri(&format!("adc://h:411/?TTH={tth}&xl=5"), "/d"),
            Some(PathBuf::from(format!("/d/{tth}.part")))
        );
        assert_eq!(partial_path_for_uri("adc://h:411/?dn=a.bin", "/d"), None);
        assert_eq!(partial_path_for_uri("adc://h:411", "/d"), None);
    }
}
