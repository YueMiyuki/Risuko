use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex, RwLock};
use std::time::{Duration, Instant};

use risuko_slsk::{
    flatten, sanitize_component, DownloadJob, DownloadPhase, SearchResponse, Session,
    SessionConfig, SharedIndex, SlskError, UploadState,
};
use risuko_util::limiter::{RateLimiter, Throttle};
use serde_json::{json, Map, Value};
use sha1::Sha1;
use sha2::{Digest, Sha256};
use tokio::sync::{Mutex, Notify, RwLock as AsyncRwLock};
use tokio_util::sync::CancellationToken;

use super::options::{EngineOptions, TASK_P2P_PROXY_OVERRIDE_KEY};

pub use risuko_slsk::{
    is_slsk_uri, parse_slsk_uri, BrowseStage, RemoteDir, RemoteFile, SlskTarget,
};

pub const CREDENTIALS_FILE: &str = "slsk-credentials.json";
const LOGIN_RETRY_DELAY: Duration = Duration::from_secs(30);
const SHARE_RETRY: Duration = Duration::from_secs(30);
const SHARE_RETRY_MAX: Duration = Duration::from_secs(600);
const SEARCH_MAX_WAIT: Duration = Duration::from_secs(60);
const SEARCH_MAX_FILES: usize = 2000;
const BROWSE_TIMEOUT: Duration = Duration::from_secs(45);
const SEARCH_RUN: Duration = Duration::from_secs(90);
const SEARCH_MAX_RESPONSES: usize = 6000;
const SEARCH_MAX_TOTAL_FILES: usize = 80_000;
const SEARCH_KEEP: usize = 6;
const POLL_BATCH: usize = 250;
const MAX_BROWSE_CANCELS: usize = 256;
const MAX_LOCAL_DEPTH: usize = 16;

pub trait SlskCredentialResolver: Send + Sync {
    fn password(&self) -> Option<String>;

    fn has_password_hint(&self) -> Option<bool> {
        None
    }
}

static RESOLVER: RwLock<Option<Arc<dyn SlskCredentialResolver>>> = RwLock::new(None);

pub fn set_credential_resolver(resolver: Option<Arc<dyn SlskCredentialResolver>>) {
    *RESOLVER
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = resolver;
}

pub(crate) fn ensure_file_credential_resolver(config_dir: &Path) {
    let mut guard = RESOLVER
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if guard.is_none() {
        *guard = Some(Arc::new(FileCredentialResolver::new(config_dir)));
    }
}

fn resolved_password() -> Option<String> {
    let resolver = RESOLVER
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    resolver
        .and_then(|resolver| resolver.password())
        .filter(|password| !password.is_empty())
}

fn has_password_fast() -> bool {
    let resolver = RESOLVER
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone();
    match resolver {
        Some(resolver) => resolver
            .has_password_hint()
            .unwrap_or_else(|| resolver.password().is_some_and(|p| !p.is_empty())),
        None => false,
    }
}

pub struct FileCredentialResolver {
    path: PathBuf,
}

impl FileCredentialResolver {
    pub fn new(config_dir: impl AsRef<Path>) -> Self {
        Self {
            path: config_dir.as_ref().join(CREDENTIALS_FILE),
        }
    }
}

impl SlskCredentialResolver for FileCredentialResolver {
    fn password(&self) -> Option<String> {
        let data = std::fs::read_to_string(&self.path).ok()?;
        let value: Value = serde_json::from_str(&data).ok()?;
        value
            .get("password")?
            .as_str()
            .filter(|password| !password.is_empty())
            .map(str::to_string)
    }

    fn has_password_hint(&self) -> Option<bool> {
        Some(self.password().is_some())
    }
}

pub fn partial_path_for_uri(uri: &str, dir: &str) -> Option<PathBuf> {
    let target = parse_slsk_uri(uri).ok()?;
    Some(part_path(dir, &target))
}

pub(crate) fn partial_stem(uri: &str) -> String {
    partial_path_for_uri(uri, "")
        .and_then(|part| Some(part.file_stem()?.to_string_lossy().into_owned()))
        .unwrap_or_default()
}

pub fn file_name_for_uri(uri: &str) -> Option<String> {
    parse_slsk_uri(uri)
        .ok()
        .map(|target| sanitize_component(target.file_name()))
}

pub fn size_hint_for_uri(uri: &str) -> u64 {
    parse_slsk_uri(uri)
        .ok()
        .and_then(|target| target.size)
        .unwrap_or(0)
}

fn out_path(dir: &str, target: &SlskTarget, out: &str) -> PathBuf {
    let name = match out.trim() {
        "" => target.file_name(),
        renamed => renamed,
    };
    Path::new(dir).join(sanitize_component(name))
}

// Named after the remote file, so equal names never share it and a rename keeps the resume data
fn part_path(dir: &str, target: &SlskTarget) -> PathBuf {
    let digest = Sha1::digest(format!("{}\0{}", target.username, target.path).as_bytes());
    let id: String = digest[..4]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let name = sanitize_component(target.file_name());
    // Also sanitised the way relocation does it, so a folder change finds the same file
    Path::new(dir).join(super::http::sanitize_filename(&format!("{name}.{id}.part")))
}

// The one shared session cannot take a different proxy for a single download
fn wants_other_proxy(task: &EngineOptions, global: &EngineOptions) -> bool {
    let route = |options: &EngineOptions| {
        ["p2p-proxy", "p2p-no-proxy"]
            .map(|key| options.get_str(key).unwrap_or("").trim().to_string())
    };
    let [proxy, bypass] = route(task);
    task.get_bool(TASK_P2P_PROXY_OVERRIDE_KEY).unwrap_or(false)
        && !proxy.is_empty()
        && [proxy, bypass] != route(global)
}

#[derive(Default)]
struct Live {
    session: Option<Session>,
    fingerprint: String,
    failed: Option<(Instant, String, String)>,
    rejected: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum SearchState {
    Running,
    Finished,
    Stopped,
}

struct SearchRun {
    query: String,
    state: SearchState,
    responses: Vec<SearchResponse>,
    files: usize,
    started: Instant,
    cancel: CancellationToken,
}

#[derive(Default)]
struct SearchBook {
    next: u64,
    runs: Vec<(u64, Arc<StdMutex<SearchRun>>)>,
}

fn lock_std<T>(mutex: &StdMutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

pub struct Suspended<'a> {
    _live: tokio::sync::MutexGuard<'a, Live>,
}

type PhaseMap = HashMap<String, (String, Arc<StdMutex<DownloadPhase>>)>;

pub struct SlskRuntime {
    options: Arc<AsyncRwLock<EngineOptions>>,
    searches: StdMutex<SearchBook>,
    config_dir: PathBuf,
    shares: Arc<SharedIndex>,
    live: Mutex<Live>,
    connect_cancel: StdMutex<CancellationToken>,
    phases: StdMutex<PhaseMap>,
    upload_limiter: Arc<RateLimiter>,
    browse_cancels: StdMutex<HashMap<(String, u64), CancellationToken>>,
    next_browse_id: AtomicU64,
    closed: CancellationToken,
    share_now: Notify,
    keeping_share: AtomicBool,
    share_retry: Duration,
}

fn fingerprint(options: &EngineOptions, password: &str) -> String {
    let mut hasher = Sha256::new();
    for field in [
        options.slsk_server(),
        options.slsk_username(),
        options.slsk_port().to_string(),
        options.slsk_enabled().to_string(),
        options
            .get_str("p2p-proxy")
            .unwrap_or("")
            .trim()
            .to_string(),
        options
            .get_str("p2p-no-proxy")
            .unwrap_or("")
            .trim()
            .to_string(),
        password.to_string(),
    ] {
        hasher.update((field.len() as u64).to_le_bytes());
        hasher.update(field.as_bytes());
    }
    hex::encode(hasher.finalize())
}

struct PhaseGuard<'a> {
    runtime: &'a SlskRuntime,
    gid: String,
}

impl Drop for PhaseGuard<'_> {
    fn drop(&mut self) {
        lock_std(&self.runtime.phases).remove(&self.gid);
    }
}

impl SlskRuntime {
    pub fn new(
        config_dir: PathBuf,
        upload_limiter: Arc<RateLimiter>,
        options: Arc<AsyncRwLock<EngineOptions>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            options,
            searches: StdMutex::new(SearchBook::default()),
            config_dir,
            shares: SharedIndex::new(),
            live: Mutex::new(Live::default()),
            connect_cancel: StdMutex::new(CancellationToken::new()),
            phases: StdMutex::new(HashMap::new()),
            browse_cancels: StdMutex::new(HashMap::new()),
            next_browse_id: AtomicU64::new(1 << 62),
            upload_limiter,
            closed: CancellationToken::new(),
            share_now: Notify::new(),
            keeping_share: AtomicBool::new(false),
            share_retry: SHARE_RETRY,
        })
    }

    fn share_roots(&self, options: &EngineOptions) -> Vec<PathBuf> {
        if !options.slsk_enabled() || !options.slsk_share_enabled() {
            return Vec::new();
        }
        let config = self.config_dir.canonicalize().ok();
        let mut roots = Vec::new();
        for dir in options.slsk_share_dirs() {
            let path = PathBuf::from(&dir);
            if let (Some(config), Ok(canonical)) = (&config, path.canonicalize()) {
                if canonical.starts_with(config) || config.starts_with(&canonical) {
                    tracing::warn!(
                        "[slsk] Skipping shared folder {dir}: contains app settings and saved logins"
                    );
                    continue;
                }
            }
            roots.push(path);
        }
        roots
    }

    async fn rescan(&self) -> risuko_slsk::ShareCounts {
        // The ticket comes first, so a later one always carries settings at least as new
        let ticket = self.shares.ticket();
        let options = self.options.read().await.clone();
        let roots = self.share_roots(&options);
        let shares = self.shares.clone();
        let counts = tokio::task::spawn_blocking(move || shares.rescan_as(ticket, &roots))
            .await
            .unwrap_or_default();
        if counts.unreadable > 0 {
            tracing::warn!(
                "[slsk] {} shared files or folders could not be read",
                counts.unreadable
            );
        }
        counts
    }

    async fn password() -> Option<String> {
        tokio::task::spawn_blocking(resolved_password)
            .await
            .ok()
            .flatten()
    }

    pub async fn apply(self: &Arc<Self>) {
        let _ = self.rescan().await;
        let mut live = self.live.lock().await;
        let options = self.options.read().await.clone();
        if !options.slsk_enabled() {
            if let Some(session) = live.session.take() {
                session.shutdown();
            }
            live.failed = None;
            live.rejected = false;
            return;
        }
        if let Some(session) = live.session.clone() {
            let unchanged = Self::password()
                .await
                .is_some_and(|password| live.fingerprint == fingerprint(&options, &password));
            if session.is_alive() && unchanged {
                session.set_upload_slots(options.slsk_upload_slots());
                session.set_max_queued_per_user(options.slsk_queue_per_user());
                session.set_sharing(options.slsk_share_enabled() && !self.shares.is_empty());
            } else {
                session.shutdown();
                live.session = None;
            }
        }
        drop(live);
        self.sign_in_to_share().await;
    }

    pub async fn sign_in_to_share(self: &Arc<Self>) {
        if !self.wants_sharing().await {
            return;
        }
        if !self.keeping_share.swap(true, Ordering::SeqCst) {
            tokio::spawn(self.clone().keep_sharing());
        }
        self.share_now.notify_one();
    }

    async fn wants_sharing(&self) -> bool {
        let options = self.options.read().await;
        options.slsk_enabled() && options.slsk_share_enabled()
    }

    // Shared files are only reachable while signed in, so this does not wait for a search
    async fn keep_sharing(self: Arc<Self>) {
        let mut delay = self.share_retry;
        loop {
            let asked = tokio::select! {
                () = self.closed.cancelled() => return,
                () = self.share_now.notified() => true,
                () = tokio::time::sleep(delay) => false,
            };
            if !self.needs_session(asked).await {
                delay = self.share_retry;
                continue;
            }
            match self.session().await {
                Ok(_) => delay = self.share_retry,
                Err(error) => {
                    tracing::warn!("[slsk] could not sign in to share files: {error}");
                    delay = (delay * 2).min(SHARE_RETRY_MAX);
                }
            }
        }
    }

    async fn needs_session(&self, asked: bool) -> bool {
        if !self.wants_sharing().await {
            return false;
        }
        let live = self.live.lock().await;
        if let Some(session) = &live.session {
            // Signing in again would kick the other client, which would then kick this one
            return !session.is_alive() && !session.signed_in_elsewhere();
        }
        match &live.failed {
            // A rejected login is not repeated until something about it changes
            Some((_, rejected, _)) if live.rejected && !asked => {
                let options = self.options.read().await.clone();
                Self::password()
                    .await
                    .is_none_or(|password| *rejected != fingerprint(&options, &password))
            }
            _ => true,
        }
    }

    // Ends the session for good, including a sign-in that is still in flight
    pub async fn close(&self) {
        self.closed.cancel();
        self.shutdown().await;
    }

    pub async fn shutdown(&self) {
        drop(self.suspend().await);
    }

    // Nothing signs in while the guard lives, for changes to the route a session would take
    pub async fn suspend(&self) -> Suspended<'_> {
        lock_std(&self.connect_cancel).cancel();
        let mut live = self.live.lock().await;
        if let Some(session) = live.session.take() {
            session.shutdown();
        }
        Suspended { _live: live }
    }

    pub fn upload_speed(&self) -> u64 {
        let Ok(live) = self.live.try_lock() else {
            return 0;
        };
        live.session
            .as_ref()
            .filter(|session| session.is_alive())
            .map_or(0, Session::upload_speed)
    }

    pub async fn session(&self) -> Result<Session, String> {
        const STOPPING: &str = "Soulseek: the engine is stopping";
        const INTERRUPTED: &str = "Soulseek: sign-in was interrupted";
        let mut live = self.live.lock().await;
        if self.closed.is_cancelled() {
            return Err(STOPPING.into());
        }
        // Read under the lock: a session must never be built from settings or a password
        // that were replaced or forgotten while this call was waiting
        let options = self.options.read().await.clone();
        if !options.slsk_enabled() {
            return Err("Soulseek is turned off; enable it in Preferences > Soulseek".into());
        }
        let username = options.slsk_username();
        if username.is_empty() {
            return Err("Enter your Soulseek username and password in Preferences".into());
        }
        let password = Self::password()
            .await
            .ok_or_else(|| "Enter your Soulseek password in Preferences".to_string())?;
        let print = fingerprint(&options, &password);
        if let Some(session) = &live.session {
            if session.is_alive() && live.fingerprint == print {
                return Ok(session.clone());
            }
            session.shutdown();
            live.session = None;
        }
        if let Some((when, failed_print, message)) = &live.failed {
            if *failed_print == print && when.elapsed() < LOGIN_RETRY_DELAY {
                return Err(message.clone());
            }
        }
        let attempt = CancellationToken::new();
        *lock_std(&self.connect_cancel) = attempt.clone();
        tokio::select! {
            biased;
            () = self.closed.cancelled() => return Err(STOPPING.into()),
            () = attempt.cancelled() => return Err(INTERRUPTED.into()),
            _ = self.rescan() => {}
        }
        let proxy = options.p2p_proxy_connector()?;
        let config = SessionConfig {
            username,
            password,
            server: options.slsk_server(),
            listen_port: Some(options.slsk_port()),
            proxy,
            shares: self.shares.clone(),
            upload_slots: options.slsk_upload_slots(),
            max_queued_per_user: options.slsk_queue_per_user(),
            browse_timeout: BROWSE_TIMEOUT,
            upload_throttle: Some(Arc::new(Throttle::new(
                self.upload_limiter.clone(),
                Arc::new(RateLimiter::unlimited()),
            ))),
        };
        let connected = tokio::select! {
            biased;
            () = self.closed.cancelled() => return Err(STOPPING.into()),
            () = attempt.cancelled() => return Err(INTERRUPTED.into()),
            connected = Session::connect(config) => connected,
        };
        match connected {
            Ok(session) => {
                live.failed = None;
                live.rejected = false;
                live.fingerprint = print;
                live.session = Some(session.clone());
                Ok(session)
            }
            Err(error) => {
                let message = format!("Soulseek: {error}");
                live.rejected = matches!(error, SlskError::LoginRejected(_));
                live.failed = Some((Instant::now(), print, message.clone()));
                Err(message)
            }
        }
    }

    fn register_phase(
        &self,
        gid: &str,
        uri: &str,
    ) -> (Arc<StdMutex<DownloadPhase>>, PhaseGuard<'_>) {
        let phase = Arc::new(StdMutex::new(DownloadPhase::default()));
        lock_std(&self.phases).insert(gid.to_string(), (uri.to_string(), phase.clone()));
        (
            phase,
            PhaseGuard {
                runtime: self,
                gid: gid.to_string(),
            },
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn download(
        &self,
        gid: &str,
        uri: &str,
        dir: &str,
        out: &str,
        options: &EngineOptions,
        total: Arc<AtomicU64>,
        completed: Arc<AtomicU64>,
        speed: Arc<AtomicU64>,
        connections: Arc<AtomicU32>,
        throttle: Option<Arc<Throttle>>,
        cancel: CancellationToken,
    ) -> Result<PathBuf, String> {
        let target = parse_slsk_uri(uri).map_err(|error| error.to_string())?;
        if let Some(size) = target.size {
            total.store(size, Ordering::Relaxed);
        }
        if wants_other_proxy(options, &*self.options.read().await) {
            return Err(
                "Soulseek uses one shared connection, so a download cannot have its own proxy"
                    .into(),
            );
        }
        let session = tokio::select! {
            () = cancel.cancelled() => return Err(SlskError::Cancelled.to_string()),
            session = self.session() => session?,
        };
        let part = part_path(dir, &target);
        let keep_existing = options.get_bool("auto-file-renaming").unwrap_or(true);
        let final_path = out_path(dir, &target, out);
        let (phase, _phase_guard) = self.register_phase(gid, uri);
        let received = Arc::new(AtomicU64::new(0));
        let job = DownloadJob {
            target,
            part_path: part,
            final_path,
            keep_existing,
            total,
            completed,
            phase,
            throttle,
            cancel,
        };
        connections.store(1, Ordering::Relaxed);
        let transfer = session.download_with_received(job, Some(received.clone()));
        tokio::pin!(transfer);
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut previous = 0u64;
        let result = loop {
            tokio::select! {
                result = &mut transfer => break result,
                _ = interval.tick() => {
                    let current = received.load(Ordering::Relaxed);
                    speed.store(current.saturating_sub(previous), Ordering::Relaxed);
                    previous = current;
                }
            }
        };
        speed.store(0, Ordering::Relaxed);
        connections.store(0, Ordering::Relaxed);
        result.map_err(|error| error.to_string())
    }

    pub async fn search(&self, query: &str, wait: Duration, limit: usize) -> Result<Value, String> {
        let session = self.session().await?;
        let mut stream = session.search(query).map_err(|error| error.to_string())?;
        let deadline = tokio::time::Instant::now() + wait.min(SEARCH_MAX_WAIT);
        let limit = limit.clamp(1, SEARCH_MAX_FILES);
        let mut results = Vec::new();
        let mut files = 0usize;
        while files < limit {
            let next = tokio::select! {
                biased;
                () = self.closed.cancelled() => break,
                res = tokio::time::timeout_at(deadline, stream.rx.recv()) => res,
            };
            let Ok(Some(mut response)) = next else {
                break;
            };
            response.files.truncate(limit - files);
            files += response.files.len();
            results.push(json!({
                "username": response.username,
                "slotFree": response.slot_free,
                "uploadSpeed": response.upload_speed,
                "queueLength": response.queue_length,
                "files": response.files.iter().map(|file| file_json(&response.username, file)).collect::<Vec<_>>(),
            }));
        }
        Ok(json!({ "query": query, "results": results, "files": files }))
    }

    pub async fn browse(&self, user: &str) -> Result<Value, String> {
        let request = self.next_browse_id.fetch_add(1, Ordering::Relaxed);
        let dirs = self.browse_dirs(user, request).await?;
        Ok(dirs_json(user, &dirs))
    }

    fn browse_token(&self, user: &str, request: u64) -> CancellationToken {
        let mut cancels = lock_std(&self.browse_cancels);
        if cancels.len() >= MAX_BROWSE_CANCELS
            && !cancels.contains_key(&(user.to_string(), request))
        {
            cancels.retain(|_, token| !token.is_cancelled());
            if cancels.len() >= MAX_BROWSE_CANCELS {
                let oldest = cancels.keys().min_by_key(|(_, id)| *id).cloned();
                if let Some(key) = oldest {
                    cancels.remove(&key);
                }
            }
        }
        cancels
            .entry((user.to_string(), request))
            .or_default()
            .clone()
    }

    pub async fn browse_dirs(&self, user: &str, request: u64) -> Result<Vec<RemoteDir>, String> {
        let cancel = self.browse_token(user, request);
        let browse = async {
            let session = self.session().await?;
            session
                .browse(user)
                .await
                .map_err(|error| error.to_string())
        };
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => Err("cancelled".to_string()),
            () = self.closed.cancelled() => Err("Soulseek: the engine is stopping".to_string()),
            result = browse => result,
        };
        lock_std(&self.browse_cancels).remove(&(user.to_string(), request));
        result
    }

    // The request may not have started yet, so the cancelled token waits for it
    pub fn cancel_browse(&self, user: &str, request: u64) {
        self.browse_token(user, request).cancel();
    }

    pub fn browse_stage(&self, user: &str) -> Option<BrowseStage> {
        self.live
            .try_lock()
            .ok()?
            .session
            .as_ref()?
            .browse_stage(user)
    }

    pub async fn start_search(&self, query: &str) -> Result<u64, String> {
        let session = self.session().await?;
        let mut stream = session.search(query).map_err(|error| error.to_string())?;
        let cancel = self.closed.child_token();
        let run = Arc::new(StdMutex::new(SearchRun {
            query: query.trim().to_string(),
            state: SearchState::Running,
            responses: Vec::new(),
            files: 0,
            started: Instant::now(),
            cancel: cancel.clone(),
        }));
        let id = {
            let mut book = lock_std(&self.searches);
            book.next += 1;
            let id = book.next;
            book.runs.push((id, run.clone()));
            while book.runs.len() > SEARCH_KEEP {
                let (_, old) = book.runs.remove(0);
                lock_std(&old).cancel.cancel();
            }
            id
        };
        tokio::spawn(async move {
            let deadline = tokio::time::sleep(SEARCH_RUN);
            tokio::pin!(deadline);
            let end = loop {
                tokio::select! {
                    () = &mut deadline => break SearchState::Finished,
                    () = cancel.cancelled() => break SearchState::Stopped,
                    response = stream.rx.recv() => {
                        let Some(mut response) = response else {
                            break SearchState::Finished;
                        };
                        let mut guard = lock_std(&run);
                        if guard.files >= SEARCH_MAX_TOTAL_FILES
                            || guard.responses.len() >= SEARCH_MAX_RESPONSES
                        {
                            break SearchState::Finished;
                        }
                        response.files.truncate(SEARCH_MAX_TOTAL_FILES - guard.files);
                        guard.files += response.files.len();
                        guard.responses.push(response);
                    }
                }
            };
            lock_std(&run).state = end;
        });
        Ok(id)
    }

    pub fn poll_search(&self, id: u64, cursor: usize) -> Result<Value, String> {
        let run = lock_std(&self.searches)
            .runs
            .iter()
            .find(|(run_id, _)| *run_id == id)
            .map(|(_, run)| run.clone())
            .ok_or_else(|| "That search is no longer available".to_string())?;
        let guard = lock_std(&run);
        let start = cursor.min(guard.responses.len());
        let end = (start + POLL_BATCH).min(guard.responses.len());
        let results: Vec<Value> = guard.responses[start..end]
            .iter()
            .map(|response| {
                json!({
                    "username": response.username,
                    "slotFree": response.slot_free,
                    "uploadSpeed": response.upload_speed,
                    "queueLength": response.queue_length,
                    "files": response.files.iter().map(compact_file).collect::<Vec<_>>(),
                })
            })
            .collect();
        Ok(json!({
            "id": id,
            "query": guard.query,
            "state": match guard.state {
                SearchState::Running => "running",
                SearchState::Finished => "finished",
                SearchState::Stopped => "stopped",
            },
            "elapsed": guard.started.elapsed().as_secs(),
            "responses": guard.responses.len(),
            "files": guard.files,
            "next": end,
            "results": results,
        }))
    }

    pub fn stop_search(&self, id: u64, remove: bool) -> bool {
        let mut book = lock_std(&self.searches);
        let Some(position) = book.runs.iter().position(|(run_id, _)| *run_id == id) else {
            return false;
        };
        lock_std(&book.runs[position].1).cancel.cancel();
        if remove {
            book.runs.remove(position);
        }
        true
    }

    pub async fn folder_with_fallback(
        &self,
        user: &str,
        folder: &str,
    ) -> Result<Vec<RemoteFile>, String> {
        let folder = folder.trim_end_matches('\\');
        let prefix = format!("{folder}\\");
        let direct = self.folder(user, folder).await;
        if let Ok(files) = &direct {
            if files.iter().any(|file| file.path.starts_with(&prefix)) {
                return direct;
            }
        }
        let session = self.session().await?;
        let dirs = session.browse(user).await.map_err(|error| match &direct {
            Err(first) => format!("{first}; browsing the shares failed too: {error}"),
            Ok(_) => error.to_string(),
        })?;
        Ok(within_folder(flatten(&dirs), folder))
    }

    pub async fn folder(&self, user: &str, folder: &str) -> Result<Vec<RemoteFile>, String> {
        let session = self.session().await?;
        let dirs = session
            .folder_contents(user, folder)
            .await
            .map_err(|error| error.to_string())?;
        Ok(flatten(&dirs))
    }

    pub async fn cancel_upload(&self, user: &str, path: &str) -> bool {
        let live = self.live.lock().await;
        live.session
            .as_ref()
            .is_some_and(|session| session.cancel_upload(user, path))
    }

    fn download_phases_json(&self) -> Vec<Value> {
        let mut items: Vec<(String, String, DownloadPhase)> = lock_std(&self.phases)
            .iter()
            .map(|(gid, (uri, phase))| {
                let phase = *lock_std(phase);
                (gid.clone(), uri.clone(), phase)
            })
            .collect();
        items.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
        items
            .into_iter()
            .map(|(_, uri, phase)| {
                json!({ "uri": uri, "phase": phase_name(phase), "queuePosition": match phase {
                    DownloadPhase::Queued(place) => json!(place),
                    _ => Value::Null,
                }})
            })
            .collect()
    }

    pub async fn status(&self, options: &EngineOptions) -> Value {
        let counts = self.shares.counts();
        let enabled = options.slsk_enabled();
        let transfers = self.download_phases_json();
        let has_password = tokio::task::spawn_blocking(has_password_fast)
            .await
            .unwrap_or(false);
        let mut status = json!({
            "enabled": enabled,
            "username": options.slsk_username(),
            "server": options.slsk_server(),
            "hasPassword": has_password,
            "sharing": enabled && options.slsk_share_enabled(),
            "sharedFiles": if enabled { counts.files } else { 0 },
            "sharedFolders": if enabled { counts.folders } else { 0 },
            "unreadableShares": if enabled { counts.unreadable } else { 0 },
            "uploadSlots": options.slsk_upload_slots(),
            "state": if enabled { "idle" } else { "disabled" },
            "uploads": [],
            "downloads": transfers,
        });
        if !enabled {
            return status;
        }
        let Some(map) = status.as_object_mut() else {
            return status;
        };
        let Ok(live) = self.live.try_lock() else {
            map.insert("state".into(), "connecting".into());
            return status;
        };
        if let Some((_, _, message)) = &live.failed {
            map.insert("state".into(), "error".into());
            map.insert("error".into(), message.clone().into());
        }
        if let Some(session) = live.session.as_ref().filter(|session| session.is_alive()) {
            map.insert("state".into(), "online".into());
            map.remove("error");
            map.insert("listenPort".into(), json!(session.listening_port()));
            map.insert("listenError".into(), json!(session.listen_error()));
            let uploads: Vec<Value> = session
                .uploads()
                .into_iter()
                .map(|upload| {
                    json!({
                        "username": upload.username,
                        "path": upload.path,
                        "size": upload.size,
                        "sent": upload.sent,
                        "speed": upload.speed,
                        "queuePosition": match upload.state {
                            UploadState::Queued(place) => json!(place),
                            UploadState::Active => Value::Null,
                        },
                    })
                })
                .collect();
            map.insert("uploads".into(), uploads.into());
        } else if let Some(session) = &live.session {
            map.insert("state".into(), "error".into());
            map.insert(
                "error".into(),
                json!(session
                    .close_reason()
                    .unwrap_or_else(|| "disconnected".into())),
            );
        }
        status
    }
}

fn phase_name(phase: DownloadPhase) -> &'static str {
    match phase {
        DownloadPhase::Connecting => "connecting",
        DownloadPhase::Queued(_) => "queued",
        DownloadPhase::Transferring => "transferring",
        DownloadPhase::Unreachable => "unreachable",
        DownloadPhase::Offline => "offline",
        DownloadPhase::Retrying => "retrying",
    }
}

fn file_json(user: &str, file: &RemoteFile) -> Value {
    let target = SlskTarget {
        username: user.to_string(),
        path: file.path.clone(),
        size: Some(file.size),
    };
    let mut attributes = Map::new();
    for (code, value) in &file.attributes {
        let key = match code {
            0 => "bitrate",
            1 => "duration",
            2 => "vbr",
            4 => "sampleRate",
            5 => "bitDepth",
            _ => continue,
        };
        attributes.insert(key.into(), json!(value));
    }
    json!({
        "path": file.path,
        "name": file.name(),
        "folder": file.folder(),
        "size": file.size,
        "attributes": attributes,
        "uri": target.to_uri(),
    })
}

pub fn within_folder(files: Vec<RemoteFile>, folder: &str) -> Vec<RemoteFile> {
    let folder = folder.trim_end_matches('\\');
    let prefix = format!("{folder}\\");
    files
        .into_iter()
        .filter(|file| file.path.starts_with(&prefix))
        .collect()
}

fn compact_file(file: &RemoteFile) -> Value {
    let mut entry = Map::new();
    entry.insert("path".into(), json!(file.path));
    entry.insert("size".into(), json!(file.size));
    for (code, value) in &file.attributes {
        let key = match code {
            0 => "bitrate",
            1 => "duration",
            2 => "vbr",
            4 => "sampleRate",
            5 => "bitDepth",
            _ => continue,
        };
        entry.insert(key.into(), json!(value));
    }
    Value::Object(entry)
}

fn dirs_json(user: &str, dirs: &[RemoteDir]) -> Value {
    let folders: Vec<Value> = dirs
        .iter()
        .map(|dir| {
            json!({
                "path": dir.path,
                "files": dir.files.iter().map(|file| {
                    let mut entry = compact_file(file);
                    if let Some(map) = entry.as_object_mut() {
                        map.remove("path");
                        map.insert("name".into(), json!(file.name()));
                    }
                    entry
                }).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({ "username": user, "folders": folders })
}

const PATH_BUDGET: usize = if cfg!(windows) { 240 } else { 4000 };
const PATH_SLACK: usize = 16;

pub fn local_dir(
    base_dir: &str,
    file_path: &str,
    folder: Option<&str>,
    parent_folder: bool,
) -> PathBuf {
    local_dir_within(base_dir, file_path, folder, parent_folder, PATH_BUDGET)
}

fn local_dir_within(
    base_dir: &str,
    file_path: &str,
    folder: Option<&str>,
    parent_folder: bool,
    budget: usize,
) -> PathBuf {
    let mut parts: Vec<&str> = file_path.split('\\').collect();
    let name = parts.pop().unwrap_or(file_path);
    let components: Vec<&str> = match folder {
        Some(folder) => {
            let folder = folder.trim_end_matches('\\');
            let top = folder.rsplit('\\').next().unwrap_or(folder);
            let below = file_path
                .strip_prefix(folder)
                .and_then(|rest| rest.strip_prefix('\\'))
                .map_or(Vec::new(), |rest| {
                    let mut inner: Vec<&str> = rest.split('\\').collect();
                    inner.pop();
                    inner
                });
            std::iter::once(top).chain(below).collect()
        }
        None if parent_folder => parts.last().copied().into_iter().collect(),
        None => Vec::new(),
    };
    let mut sanitized: Vec<String> = components.into_iter().map(sanitize_component).collect();
    let used = base_dir.len() + sanitize_component(name).len() + PATH_SLACK;
    let max_depth = ((budget.saturating_sub(used)) / 9).clamp(1, MAX_LOCAL_DEPTH);
    if sanitized.len() > max_depth {
        let head = sanitized[..max_depth - 1].to_vec();
        let tail = sanitized[max_depth - 1..].join("_");
        sanitized = head;
        sanitized.push(sanitize_component(&tail));
    }
    let spent: usize = sanitized.iter().map(|part| part.len() + 1).sum();
    if used + spent > budget && !sanitized.is_empty() {
        let each = (budget.saturating_sub(used) / sanitized.len())
            .saturating_sub(1)
            .max(8);
        for part in &mut sanitized {
            *part = risuko_slsk::cap_length(part, each);
        }
    }
    let mut dir = PathBuf::from(base_dir);
    dir.extend(sanitized);
    dir
}

pub fn single_file_dir(base_dir: &str, uri: &str, parent_folder: bool) -> String {
    match parse_slsk_uri(uri) {
        Ok(target) => local_dir(base_dir, &target.path, None, parent_folder)
            .to_string_lossy()
            .into_owned(),
        Err(_) => base_dir.to_string(),
    }
}

pub fn folder_download_plan(
    user: &str,
    folder: &str,
    files: &[RemoteFile],
    base_dir: &str,
) -> Vec<(String, String, String)> {
    let folder = folder.trim_end_matches('\\');
    let prefix = format!("{folder}\\");
    files
        .iter()
        .filter(|file| file.path.starts_with(&prefix))
        .map(|file| {
            let dir = local_dir(base_dir, &file.path, Some(folder), false);
            let target = SlskTarget {
                username: user.to_string(),
                path: file.path.clone(),
                size: Some(file.size),
            };
            (
                target.to_uri(),
                dir.to_string_lossy().into_owned(),
                file.name().to_string(),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::LazyLock;

    static RESOLVER_TEST_LOCK: LazyLock<tokio::sync::Mutex<()>> =
        LazyLock::new(|| tokio::sync::Mutex::new(()));

    struct ResolverGuard {
        prev: Option<Arc<dyn SlskCredentialResolver>>,
    }

    impl ResolverGuard {
        fn install(next: Option<Arc<dyn SlskCredentialResolver>>) -> Self {
            let mut guard = RESOLVER
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let prev = std::mem::replace(&mut *guard, next);
            Self { prev }
        }
    }

    impl Drop for ResolverGuard {
        fn drop(&mut self) {
            *RESOLVER
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner()) = self.prev.take();
        }
    }

    fn target_of(user: &str, path: &str) -> SlskTarget {
        SlskTarget {
            username: user.into(),
            path: path.into(),
            size: Some(1),
        }
    }

    fn options_with(pairs: &[(&str, Value)]) -> EngineOptions {
        EngineOptions {
            global: pairs
                .iter()
                .map(|(key, value)| (key.to_string(), value.clone()))
                .collect(),
        }
    }

    #[test]
    fn fingerprint_reflects_proxy_credential_changes() {
        let a = options_with(&[("p2p-proxy", json!("socks5://user:pass1@127.0.0.1:1080"))]);
        let b = options_with(&[("p2p-proxy", json!("socks5://user:pass2@127.0.0.1:1080"))]);
        assert_ne!(fingerprint(&a, "pw"), fingerprint(&b, "pw"));
    }

    #[test]
    fn a_rename_names_the_output_but_keeps_the_partial_file() {
        let target = target_of("bob", "Music\\song.flac");
        assert_eq!(out_path("/d", &target, ""), Path::new("/d/song.flac"));
        assert_eq!(
            out_path("/d", &target, "mine.flac"),
            Path::new("/d/mine.flac")
        );
        assert_eq!(out_path("/d", &target, "../x"), Path::new("/d/.._x"));
        let part = part_path("/d", &target);
        let name = part.file_name().unwrap().to_string_lossy().into_owned();
        assert!(
            name.starts_with("song.flac.") && name.ends_with(".part"),
            "{name}"
        );
    }

    #[test]
    fn a_task_cannot_move_the_shared_session_to_its_own_proxy() {
        let global = options_with(&[("p2p-proxy", json!("socks5://a:1"))]);
        let task = |proxy: &str, marked: bool| {
            options_with(&[
                ("p2p-proxy", json!(proxy)),
                (TASK_P2P_PROXY_OVERRIDE_KEY, json!(marked)),
            ])
        };
        assert!(wants_other_proxy(&task("socks5://b:2", true), &global));
        assert!(!wants_other_proxy(&task("socks5://a:1", true), &global));
        assert!(!wants_other_proxy(&task("", true), &global));
        assert!(!wants_other_proxy(&task("socks5://b:2", false), &global));
        let bypassing = options_with(&[
            ("p2p-proxy", json!("socks5://a:1")),
            ("p2p-no-proxy", json!("peer.example")),
        ]);
        assert!(wants_other_proxy(&task("socks5://a:1", true), &bypassing));
    }

    struct FixedPassword;

    impl SlskCredentialResolver for FixedPassword {
        fn password(&self) -> Option<String> {
            Some("pw".into())
        }
    }

    // A server that accepts and never answers, so a sign-in stays in flight
    async fn silent_server(
        dir: &Path,
    ) -> (tokio::net::TcpListener, Arc<SlskRuntime>, ResolverGuard) {
        let guard = ResolverGuard::install(Some(Arc::new(FixedPassword)));
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = server.local_addr().unwrap().to_string();
        let options = options_with(&[
            ("slsk-enable", json!(true)),
            ("slsk-share-enable", json!(true)),
            ("slsk-username", json!("someone")),
            ("slsk-server", json!(address)),
        ]);
        let runtime = SlskRuntime::new(
            dir.to_path_buf(),
            Arc::new(RateLimiter::unlimited()),
            Arc::new(AsyncRwLock::new(options)),
        );
        (server, runtime, guard)
    }

    #[tokio::test]
    async fn sharing_signs_in_again_when_no_session_is_left() {
        let _lock = RESOLVER_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let (server, runtime, _guard) = silent_server(dir.path()).await;
        runtime.apply().await;
        tokio::time::timeout(Duration::from_secs(5), server.accept())
            .await
            .expect("no sign-in was attempted")
            .unwrap();
        runtime.close().await;
    }

    // Answers the login and sends the given messages; dropping the stream ends the connection
    async fn accept_login(server: &tokio::net::TcpListener, then: &[u32]) -> tokio::net::TcpStream {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (mut stream, _) = tokio::time::timeout(Duration::from_secs(5), server.accept())
            .await
            .expect("no sign-in was attempted")
            .unwrap();
        let mut length = [0u8; 4];
        stream.read_exact(&mut length).await.unwrap();
        let mut login = vec![0u8; u32::from_le_bytes(length) as usize];
        stream.read_exact(&mut login).await.unwrap();
        let mut reply = Vec::new();
        for word in [13u32, 1] {
            reply.extend_from_slice(&word.to_le_bytes());
        }
        reply.push(1);
        reply.extend_from_slice(&[0; 8]);
        for code in then {
            reply.extend_from_slice(&4u32.to_le_bytes());
            reply.extend_from_slice(&code.to_le_bytes());
        }
        stream.write_all(&reply).await.unwrap();
        stream
    }

    async fn retrying_server(
        dir: &Path,
    ) -> (tokio::net::TcpListener, Arc<SlskRuntime>, ResolverGuard) {
        let (server, mut runtime, guard) = silent_server(dir).await;
        Arc::get_mut(&mut runtime).unwrap().share_retry = Duration::from_millis(100);
        (server, runtime, guard)
    }

    #[tokio::test]
    async fn sharing_comes_back_after_the_connection_is_lost() {
        let _lock = RESOLVER_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let (server, runtime, _guard) = retrying_server(dir.path()).await;
        runtime.sign_in_to_share().await;
        drop(accept_login(&server, &[]).await);
        let _second = accept_login(&server, &[]).await;
        runtime.close().await;
    }

    #[tokio::test]
    async fn sharing_stays_off_after_signing_in_from_another_location() {
        let _lock = RESOLVER_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let (server, runtime, _guard) = retrying_server(dir.path()).await;
        runtime.sign_in_to_share().await;
        let _connection = accept_login(&server, &[41]).await;
        assert!(
            tokio::time::timeout(Duration::from_millis(600), server.accept())
                .await
                .is_err()
        );
        runtime.close().await;
    }

    #[tokio::test]
    async fn closing_abandons_a_sign_in_that_is_still_waiting() {
        let _lock = RESOLVER_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let (server, runtime, _guard) = silent_server(dir.path()).await;
        let signing_in = tokio::spawn({
            let runtime = runtime.clone();
            async move { runtime.session().await.map(drop) }
        });
        let _connection = server.accept().await.unwrap();
        tokio::time::timeout(Duration::from_secs(2), runtime.close())
            .await
            .expect("closing waited for the sign-in");
        let error = signing_in.await.unwrap().unwrap_err();
        assert!(error.contains("stopping"), "{error}");
        assert!(runtime.session().await.is_err());
        assert!(runtime.live.lock().await.session.is_none());
    }

    #[tokio::test]
    async fn suspending_interrupts_an_in_flight_sign_in() {
        let _lock = RESOLVER_TEST_LOCK.lock().await;
        let dir = tempfile::tempdir().unwrap();
        let (server, runtime, _guard) = silent_server(dir.path()).await;
        let signing_in = tokio::spawn({
            let runtime = runtime.clone();
            async move { runtime.session().await.map(drop) }
        });
        let _connection = server.accept().await.unwrap();
        let route = tokio::time::timeout(Duration::from_secs(2), runtime.suspend())
            .await
            .expect("suspend waited for the sign-in");
        drop(route);
        let error = signing_in.await.unwrap().unwrap_err();
        assert!(error.contains("interrupted"), "{error}");
        assert!(runtime.live.lock().await.failed.is_none());
        runtime.close().await;
    }

    #[tokio::test]
    async fn nothing_signs_in_while_the_route_is_being_replaced() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = runtime(dir.path());
        let route = runtime.suspend().await;
        let mut signing_in = Box::pin(runtime.session());
        assert!(
            tokio::time::timeout(Duration::from_millis(200), &mut signing_in)
                .await
                .is_err()
        );
        drop(route);
        assert!(signing_in.await.is_err(), "turned off in this test");
    }

    #[tokio::test]
    async fn a_browse_cancelled_before_it_starts_never_runs() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = runtime(dir.path());
        runtime.cancel_browse("bob", 1);
        assert_eq!(
            runtime.browse_dirs("bob", 1).await.unwrap_err(),
            "cancelled"
        );
        assert_ne!(
            runtime.browse_dirs("bob", 2).await.unwrap_err(),
            "cancelled"
        );
        assert!(lock_std(&runtime.browse_cancels).is_empty());
    }

    #[tokio::test]
    async fn a_delayed_older_browse_stays_cancelled_after_a_newer_one() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = runtime(dir.path());
        runtime.cancel_browse("bob", 1);
        let _ = runtime.browse_dirs("bob", 2).await;
        assert_eq!(
            runtime.browse_dirs("bob", 1).await.unwrap_err(),
            "cancelled"
        );
    }

    #[tokio::test]
    async fn disabled_status_never_surfaces_a_stale_error() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = runtime(dir.path());
        runtime.live.lock().await.failed = Some((Instant::now(), "fp".into(), "old error".into()));
        let status = runtime
            .status(&options_with(&[("slsk-enable", json!(false))]))
            .await;
        assert_eq!(status["state"], "disabled");
        assert!(status.get("error").is_none());
    }

    fn runtime(dir: &Path) -> Arc<SlskRuntime> {
        SlskRuntime::new(
            dir.to_path_buf(),
            Arc::new(RateLimiter::unlimited()),
            Arc::new(AsyncRwLock::new(options_with(&[]))),
        )
    }

    #[test]
    fn uri_helpers_sanitize_the_remote_file_name() {
        let uri = "slsk://bob/Music%2F..%2F/..%2Fevil%3A.mp3?size=7";
        assert_eq!(size_hint_for_uri(uri), 7);
        let name = file_name_for_uri(uri).unwrap();
        assert!(!name.contains(['/', '\\', ':']));
        let path = partial_path_for_uri(uri, "/downloads").unwrap();
        assert!(path.starts_with("/downloads"));
    }

    fn dir_of(base: &str, path: &str, folder: Option<&str>, parent: bool) -> PathBuf {
        local_dir_within(base, path, folder, parent, 4000)
    }

    #[test]
    fn folder_downloads_keep_the_selected_hierarchy() {
        let base = "/dl";
        let folder = Some("Music\\Artist\\Album");
        assert_eq!(
            dir_of(base, "Music\\Artist\\Album\\01.mp3", folder, false),
            Path::new("/dl/Album")
        );
        assert_eq!(
            dir_of(
                base,
                "Music\\Artist\\Album\\CD2\\Bonus\\09.mp3",
                folder,
                false
            ),
            Path::new("/dl/Album/CD2/Bonus")
        );
        assert_eq!(
            dir_of(base, "Music\\Artist\\Album\\01.mp3", folder, true),
            Path::new("/dl/Album")
        );
    }

    #[test]
    fn single_files_go_to_the_base_or_their_parent_folder() {
        let path = "@@share\\Music\\Some Album\\01.mp3";
        assert_eq!(dir_of("/dl", path, None, false), Path::new("/dl"));
        assert_eq!(dir_of("/dl", path, None, true), Path::new("/dl/Some Album"));
        assert_eq!(dir_of("/dl", "root.mp3", None, true), Path::new("/dl"));
        let uri = SlskTarget {
            username: "bob".into(),
            path: path.into(),
            size: Some(1),
        }
        .to_uri();
        let on = PathBuf::from(single_file_dir("/dl", &uri, true));
        assert_eq!(on, Path::new("/dl/Some Album"));
        assert_eq!(single_file_dir("/dl", &uri, false), "/dl");
        assert_eq!(single_file_dir("/dl", "slsk://broken", true), "/dl");
    }

    #[test]
    fn hostile_remote_paths_cannot_leave_the_download_directory() {
        let hostile = [
            "..\\..\\..\\etc\\passwd",
            "Album\\..\\..\\x.mp3",
            "C:\\Windows\\System32\\evil.dll",
            "\\\\server\\share\\a.mp3",
            "/abs/olute/a.mp3",
            "Album\\\\\\\\a.mp3",
            "CON\\NUL\\a.mp3",
        ];
        for path in hostile {
            for (folder, parent) in [
                (None, false),
                (None, true),
                (path.rsplit_once('\\').map(|x| x.0), false),
            ] {
                let dir = dir_of("/dl", path, folder, parent);
                assert!(dir.starts_with("/dl"), "{path}: {dir:?}");
                assert!(
                    dir.components()
                        .all(|part| !matches!(part, std::path::Component::ParentDir)),
                    "{path}: {dir:?}"
                );
                let rel = dir.strip_prefix("/dl").unwrap();
                for part in rel.components() {
                    let name = part.as_os_str().to_string_lossy();
                    assert!(
                        !name.contains([':', '*', '?', '"', '<', '>', '|']),
                        "{name}"
                    );
                    assert!(!name.eq_ignore_ascii_case("con") && !name.eq_ignore_ascii_case("nul"));
                }
            }
        }
    }

    #[test]
    fn very_deep_and_long_paths_are_shortened_to_fit_the_budget() {
        let long = "x".repeat(110);
        let path = format!("{long}\\{long}\\{long}\\{long}\\song.flac");
        let folder = format!("{long}\\{long}");
        let base = "C:\\Users\\someone\\Downloads";
        let dir = local_dir_within(base, &path, Some(&folder), false, 240);
        let total = dir.to_string_lossy().len() + 1 + "song.flac.part".len() + 7;
        assert!(total <= 240, "{total}: {dir:?}");
        assert!(dir.to_string_lossy().starts_with(base));
        let relative = dir.strip_prefix(base).unwrap();
        assert_eq!(relative.components().count(), 3);
        let again = local_dir_within(base, &path, Some(&folder), false, 240);
        assert_eq!(dir, again);

        let deep = format!("{}\\song.flac", vec!["sub"; 40].join("\\"));
        let deep_dir = local_dir_within(base, &deep, Some("sub"), false, 240);
        assert!(deep_dir.to_string_lossy().len() + 20 <= 240, "{deep_dir:?}");
    }

    #[test]
    fn the_partial_name_survives_the_relocation_sanitiser() {
        let name = format!("a\u{202e}b{}.flac", "é".repeat(150));
        let part = part_path("/d", &target_of("bob", &name));
        let stem = part.file_stem().unwrap().to_string_lossy().into_owned();
        let again = super::super::http::sanitize_filename(&stem);
        assert_eq!(Path::new("/d").join(format!("{again}.part")), part);
    }

    #[test]
    fn equal_names_from_different_files_keep_separate_partial_files() {
        let part = |user: &str, path: &str| {
            partial_path_for_uri(&target_of(user, path).to_uri(), "/d").unwrap()
        };
        let first = part("bob", "A\\Album\\01: Intro.mp3");
        assert_ne!(first, part("bob", "B\\Album\\01_ Intro.mp3"));
        assert_ne!(first, part("alice", "A\\Album\\01: Intro.mp3"));
        assert_eq!(first, part("bob", "A\\Album\\01: Intro.mp3"));
    }

    #[test]
    fn folder_plans_stay_inside_the_chosen_directory() {
        let files = vec![
            RemoteFile {
                path: "Music\\Album\\CD1\\01.mp3".into(),
                size: 3,
                attributes: vec![],
            },
            RemoteFile {
                path: "Music\\Album\\02.mp3".into(),
                size: 4,
                attributes: vec![],
            },
            RemoteFile {
                path: "Music\\Other\\03.mp3".into(),
                size: 5,
                attributes: vec![],
            },
        ];
        let plan = folder_download_plan("bob", "Music\\Album", &files, "/dl");
        assert_eq!(plan.len(), 2);
        assert!(Path::new(&plan[0].1).ends_with(Path::new("Album").join("CD1")));
        assert!(Path::new(&plan[1].1).ends_with("Album"));
        assert!(plan.iter().all(|(uri, ..)| parse_slsk_uri(uri).is_ok()));
    }

    fn remote(path: &str, size: u64, attributes: Vec<(u32, u32)>) -> RemoteFile {
        RemoteFile {
            path: path.into(),
            size,
            attributes,
        }
    }

    #[test]
    fn compact_results_keep_only_the_fields_the_ui_needs() {
        let file = remote(
            "Music\\a.flac",
            9,
            vec![(0, 320), (1, 200), (4, 44100), (5, 16), (9, 1)],
        );
        let value = compact_file(&file);
        assert_eq!(value["path"], "Music\\a.flac");
        assert_eq!(value["size"], 9);
        assert_eq!(value["bitrate"], 320);
        assert_eq!(value["duration"], 200);
        assert_eq!(value["sampleRate"], 44100);
        assert_eq!(value["bitDepth"], 16);
        assert!(value.get("uri").is_none() && value.get("1").is_none());
    }

    #[test]
    fn browse_results_send_names_not_repeated_paths() {
        let dirs = vec![RemoteDir {
            path: "Music\\Album".into(),
            files: vec![remote("Music\\Album\\01.mp3", 5, vec![])],
        }];
        let value = dirs_json("bob", &dirs);
        let file = &value["folders"][0]["files"][0];
        assert_eq!(file["name"], "01.mp3");
        assert!(file.get("path").is_none());
        assert_eq!(value["folders"][0]["path"], "Music\\Album");
    }

    #[test]
    fn folder_requests_keep_only_files_below_the_folder() {
        let files = vec![
            remote("Music\\Album\\01.mp3", 1, vec![]),
            remote("Music\\Album\\CD2\\02.mp3", 1, vec![]),
            remote("Music\\Album2\\03.mp3", 1, vec![]),
            remote("Music\\Album", 1, vec![]),
        ];
        let kept = within_folder(files, "Music\\Album");
        let paths: Vec<_> = kept.iter().map(|file| file.path.as_str()).collect();
        assert_eq!(paths, ["Music\\Album\\01.mp3", "Music\\Album\\CD2\\02.mp3"]);
    }

    #[tokio::test]
    async fn unknown_searches_are_reported_not_invented() {
        let dir = tempfile::tempdir().unwrap();
        let runtime = runtime(dir.path());
        assert!(runtime.poll_search(42, 0).is_err());
        assert!(!runtime.stop_search(42, true));
    }

    #[test]
    fn every_download_phase_has_a_distinct_name() {
        let names: std::collections::HashSet<_> = [
            DownloadPhase::Connecting,
            DownloadPhase::Queued(Some(3)),
            DownloadPhase::Transferring,
            DownloadPhase::Unreachable,
            DownloadPhase::Offline,
            DownloadPhase::Retrying,
        ]
        .into_iter()
        .map(phase_name)
        .collect();
        assert_eq!(names.len(), 6);
    }

    #[test]
    fn credential_file_resolver_reads_non_empty_password_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(CREDENTIALS_FILE),
            r#"{"password":"pw","other":1}"#,
        )
        .unwrap();
        let resolver = FileCredentialResolver::new(dir.path());
        assert_eq!(resolver.password().as_deref(), Some("pw"));
        std::fs::write(dir.path().join(CREDENTIALS_FILE), r#"{"password":""}"#).unwrap();
        assert_eq!(resolver.password(), None);
        assert_eq!(FileCredentialResolver::new("/missing").password(), None);
    }
}
