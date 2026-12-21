use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, LazyLock, Mutex as StdMutex, RwLock};
use std::time::{Duration, Instant};

use risuko_slsk::{
    flatten, sanitize_component, DownloadJob, DownloadPhase, SearchResponse, Session,
    SessionConfig, SharedIndex, UploadState,
};
use risuko_util::limiter::{RateLimiter, Throttle};
use serde_json::{json, Map, Value};
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::options::EngineOptions;

pub use risuko_slsk::{
    is_slsk_uri, parse_slsk_uri, BrowseStage, RemoteDir, RemoteFile, SlskTarget,
};

pub const CREDENTIALS_FILE: &str = "slsk-credentials.json";
const LOGIN_RETRY_DELAY: Duration = Duration::from_secs(30);
const SEARCH_MAX_WAIT: Duration = Duration::from_secs(60);
const SEARCH_MAX_FILES: usize = 2000;
const BROWSE_TIMEOUT: Duration = Duration::from_secs(45);
const SEARCH_RUN: Duration = Duration::from_secs(90);
const SEARCH_MAX_RESPONSES: usize = 6000;
const SEARCH_MAX_TOTAL_FILES: usize = 80_000;
const SEARCH_KEEP: usize = 6;
const POLL_BATCH: usize = 250;

pub trait SlskCredentialResolver: Send + Sync {
    fn password(&self) -> Option<String>;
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
    RESOLVER
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .and_then(|resolver| resolver.password())
        .filter(|password| !password.is_empty())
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
        value.get("password")?.as_str().map(str::to_string)
    }
}

static LOADING: LazyLock<tokio::sync::watch::Sender<bool>> =
    LazyLock::new(|| tokio::sync::watch::channel(false).0);

pub struct SecretsLoading(());

impl SecretsLoading {
    pub fn begin() -> Self {
        LOADING.send_replace(true);
        Self(())
    }
}

impl Drop for SecretsLoading {
    fn drop(&mut self) {
        LOADING.send_replace(false);
    }
}

async fn secrets_loaded() {
    let mut loading = LOADING.subscribe();
    let _ = tokio::time::timeout(
        Duration::from_secs(20),
        loading.wait_for(|loading| !*loading),
    )
    .await;
}

pub fn partial_path_for_uri(uri: &str, dir: &str) -> Option<PathBuf> {
    let target = parse_slsk_uri(uri).ok()?;
    Some(part_path(&out_path(dir, &target)))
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

fn out_path(dir: &str, target: &SlskTarget) -> PathBuf {
    Path::new(dir).join(sanitize_component(target.file_name()))
}

fn part_path(out: &Path) -> PathBuf {
    let mut name = out.as_os_str().to_os_string();
    name.push(".part");
    PathBuf::from(name)
}

fn unique_path(path: PathBuf) -> PathBuf {
    if !path.exists() {
        return path;
    }
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let extension = path
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    for n in 1..10_000 {
        let candidate = path.with_file_name(format!("{stem} ({n}){extension}"));
        if !candidate.exists() {
            return candidate;
        }
    }
    path
}

#[derive(Default)]
struct Live {
    session: Option<Session>,
    fingerprint: String,
    failed: Option<(Instant, String, String)>,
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

pub struct SlskRuntime {
    searches: StdMutex<SearchBook>,
    config_dir: PathBuf,
    shares: Arc<SharedIndex>,
    live: Mutex<Live>,
    phases: StdMutex<HashMap<String, Arc<StdMutex<DownloadPhase>>>>,
    upload_limiter: Arc<RateLimiter>,
    browse_cancels: StdMutex<HashMap<String, CancellationToken>>,
}

fn fingerprint(options: &EngineOptions, password: &str) -> String {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    password.hash(&mut hasher);
    format!(
        "{}|{}|{}|{}|{:?}|{:x}",
        options.slsk_server(),
        options.slsk_username(),
        options.slsk_port(),
        options.slsk_enabled(),
        options
            .p2p_proxy_connector()
            .map(|p| p.proxy().map(|p| format!("{p:?}"))),
        hasher.finish()
    )
}

impl SlskRuntime {
    pub fn new(config_dir: PathBuf, upload_limiter: Arc<RateLimiter>) -> Arc<Self> {
        Arc::new(Self {
            searches: StdMutex::new(SearchBook::default()),
            config_dir,
            shares: SharedIndex::new(),
            live: Mutex::new(Live::default()),
            phases: StdMutex::new(HashMap::new()),
            browse_cancels: StdMutex::new(HashMap::new()),
            upload_limiter,
        })
    }

    fn share_roots(&self, options: &EngineOptions) -> Result<Vec<PathBuf>, String> {
        if !options.slsk_share_enabled() {
            return Ok(Vec::new());
        }
        let config = self.config_dir.canonicalize().ok();
        let mut roots = Vec::new();
        for dir in options.slsk_share_dirs() {
            let root = risuko_slsk::validate_root(Path::new(&dir))?;
            if let Some(config) = &config {
                if root.starts_with(config) || config.starts_with(&root) {
                    return Err(format!(
                        "{dir} contains the app's settings and saved logins and cannot be shared"
                    ));
                }
            }
            roots.push(root);
        }
        Ok(roots)
    }

    pub async fn apply(&self, options: &EngineOptions) {
        let roots = match self.share_roots(options) {
            Ok(roots) => roots,
            Err(error) => {
                tracing::warn!("[slsk] Sharing disabled: {error}");
                Vec::new()
            }
        };
        let shares = self.shares.clone();
        let scanned = tokio::task::spawn_blocking(move || shares.rescan(&roots)).await;
        let live = self.live.lock().await;
        if let Some(session) = &live.session {
            if !options.slsk_enabled() {
                session.shutdown();
                return;
            }
            session.set_upload_slots(options.slsk_upload_slots());
            session.set_sharing(scanned.is_ok_and(|counts| counts.files > 0));
        }
    }

    pub async fn shutdown(&self) {
        let mut live = self.live.lock().await;
        if let Some(session) = live.session.take() {
            session.shutdown();
        }
    }

    pub async fn session(&self, options: &EngineOptions) -> Result<Session, String> {
        if !options.slsk_enabled() {
            return Err("Soulseek is turned off; enable it in Preferences > Soulseek".into());
        }
        let username = options.slsk_username();
        if username.is_empty() {
            return Err("Enter your Soulseek username and password in Preferences".into());
        }
        secrets_loaded().await;
        let password = tokio::task::spawn_blocking(resolved_password)
            .await
            .ok()
            .flatten()
            .ok_or_else(|| "Enter your Soulseek password in Preferences".to_string())?;
        let print = fingerprint(options, &password);
        let mut live = self.live.lock().await;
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
        let roots = self.share_roots(options).unwrap_or_else(|error| {
            tracing::warn!("[slsk] Sharing disabled: {error}");
            Vec::new()
        });
        let shares = self.shares.clone();
        let _ = tokio::task::spawn_blocking(move || shares.rescan(&roots)).await;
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
        match Session::connect(config).await {
            Ok(session) => {
                live.failed = None;
                live.fingerprint = print;
                live.session = Some(session.clone());
                Ok(session)
            }
            Err(error) => {
                let message = format!("Soulseek: {error}");
                live.failed = Some((Instant::now(), print, message.clone()));
                Err(message)
            }
        }
    }

    fn phase_for(&self, uri: &str) -> Arc<StdMutex<DownloadPhase>> {
        self.phases
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .entry(uri.to_string())
            .or_default()
            .clone()
    }

    fn forget_phase(&self, uri: &str) {
        self.phases
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .remove(uri);
    }

    #[allow(clippy::too_many_arguments)]
    pub async fn download(
        &self,
        uri: &str,
        dir: &str,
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
        let session = self.session(options).await?;
        let part = part_path(&out_path(dir, &target));
        let auto_rename = options.get_bool("auto-file-renaming").unwrap_or(true);
        let final_path = out_path(dir, &target);
        let final_path = if auto_rename {
            unique_path(final_path)
        } else {
            final_path
        };
        let phase = self.phase_for(uri);
        let job = DownloadJob {
            target,
            part_path: part,
            final_path,
            total,
            completed: completed.clone(),
            phase: phase.clone(),
            throttle,
            cancel,
        };
        connections.store(1, Ordering::Relaxed);
        let transfer = session.download(job);
        tokio::pin!(transfer);
        let mut interval = tokio::time::interval(Duration::from_secs(1));
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut previous = completed.load(Ordering::Relaxed);
        let result = loop {
            tokio::select! {
                result = &mut transfer => break result,
                _ = interval.tick() => {
                    let current = completed.load(Ordering::Relaxed);
                    speed.store(current.saturating_sub(previous), Ordering::Relaxed);
                    previous = current;
                }
            }
        };
        speed.store(0, Ordering::Relaxed);
        connections.store(0, Ordering::Relaxed);
        self.forget_phase(uri);
        result.map_err(|error| error.to_string())
    }

    pub async fn search(
        &self,
        options: &EngineOptions,
        query: &str,
        wait: Duration,
        limit: usize,
    ) -> Result<Value, String> {
        let session = self.session(options).await?;
        let mut stream = session.search(query).map_err(|error| error.to_string())?;
        let deadline = tokio::time::Instant::now() + wait.min(SEARCH_MAX_WAIT);
        let limit = limit.clamp(1, SEARCH_MAX_FILES);
        let mut results = Vec::new();
        let mut files = 0usize;
        while files < limit {
            let Ok(Some(response)) = tokio::time::timeout_at(deadline, stream.rx.recv()).await
            else {
                break;
            };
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

    pub async fn browse(&self, options: &EngineOptions, user: &str) -> Result<Value, String> {
        let dirs = self.browse_dirs(options, user).await?;
        Ok(dirs_json(user, &dirs))
    }

    pub async fn browse_dirs(
        &self,
        options: &EngineOptions,
        user: &str,
    ) -> Result<Vec<RemoteDir>, String> {
        let cancel = lock_std(&self.browse_cancels)
            .entry(user.to_string())
            .or_default()
            .clone();
        let browse = async {
            let session = self.session(options).await?;
            session
                .browse(user)
                .await
                .map_err(|error| error.to_string())
        };
        let result = tokio::select! {
            result = browse => result,
            () = cancel.cancelled() => Err("cancelled".to_string()),
        };
        if !cancel.is_cancelled() {
            lock_std(&self.browse_cancels).remove(user);
        }
        result
    }

    pub fn cancel_browse(&self, user: &str) -> bool {
        let token = lock_std(&self.browse_cancels).remove(user);
        token.inspect(CancellationToken::cancel).is_some()
    }

    pub fn browse_stage(&self, user: &str) -> Option<BrowseStage> {
        self.live
            .try_lock()
            .ok()?
            .session
            .as_ref()?
            .browse_stage(user)
    }

    pub async fn start_search(&self, options: &EngineOptions, query: &str) -> Result<u64, String> {
        let session = self.session(options).await?;
        let mut stream = session.search(query).map_err(|error| error.to_string())?;
        let cancel = CancellationToken::new();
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
                        let Some(response) = response else {
                            break SearchState::Finished;
                        };
                        let mut guard = lock_std(&run);
                        if guard.files >= SEARCH_MAX_TOTAL_FILES
                            || guard.responses.len() >= SEARCH_MAX_RESPONSES
                        {
                            break SearchState::Finished;
                        }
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
        options: &EngineOptions,
        user: &str,
        folder: &str,
    ) -> Result<Vec<RemoteFile>, String> {
        let prefix = format!("{folder}\\");
        let direct = self.folder(options, user, folder).await;
        if let Ok(files) = &direct {
            if files.iter().any(|file| file.path.starts_with(&prefix)) {
                return direct;
            }
        }
        let session = self.session(options).await?;
        let dirs = session.browse(user).await.map_err(|error| match &direct {
            Err(first) => format!("{first}; browsing the shares failed too: {error}"),
            Ok(_) => error.to_string(),
        })?;
        Ok(within_folder(flatten(&dirs), folder))
    }

    pub async fn folder(
        &self,
        options: &EngineOptions,
        user: &str,
        folder: &str,
    ) -> Result<Vec<RemoteFile>, String> {
        let session = self.session(options).await?;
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

    pub async fn status(&self, options: &EngineOptions) -> Value {
        let counts = self.shares.counts();
        let mut status = json!({
            "enabled": options.slsk_enabled(),
            "username": options.slsk_username(),
            "server": options.slsk_server(),
            "hasPassword": tokio::task::spawn_blocking(resolved_password).await.ok().flatten().is_some(),
            "sharing": options.slsk_share_enabled(),
            "sharedFiles": counts.files,
            "sharedFolders": counts.folders,
            "uploadSlots": options.slsk_upload_slots(),
            "state": if options.slsk_enabled() { "idle" } else { "disabled" },
            "uploads": [],
        });
        let Some(map) = status.as_object_mut() else {
            return status;
        };
        let Ok(live) = self.live.try_lock() else {
            if options.slsk_enabled() {
                map.insert("state".into(), "connecting".into());
            }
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
        let transfers: Vec<Value> = self
            .phases
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .iter()
            .map(|(uri, phase)| {
                let phase = *phase
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                json!({ "uri": uri, "phase": phase_name(phase), "queuePosition": match phase {
                    DownloadPhase::Queued(place) => json!(place),
                    _ => Value::Null,
                }})
            })
            .collect();
        map.insert("downloads".into(), transfers.into());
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

    #[test]
    fn part_and_unique_paths_keep_the_extension_last() {
        assert_eq!(
            part_path(Path::new("/d/song.flac")),
            PathBuf::from("/d/song.flac.part")
        );
        let dir = tempfile::tempdir().unwrap();
        let first = dir.path().join("a.mp3");
        std::fs::write(&first, b"x").unwrap();
        assert_eq!(unique_path(first), dir.path().join("a (1).mp3"));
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
    }

    #[test]
    fn colliding_names_keep_separate_partial_files_and_resume_paths() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().to_string_lossy().into_owned();
        let target = |path: &str| {
            SlskTarget {
                username: "bob".into(),
                path: path.into(),
                size: Some(1),
            }
            .to_uri()
        };
        let a = target("A\\Album\\01: Intro.mp3");
        let b = target("B\\Album\\01_ Intro.mp3");
        let one = partial_path_for_uri(&a, &base).unwrap();
        let two = partial_path_for_uri(&b, &base).unwrap();
        assert_eq!(one, two);
        std::fs::write(&one, b"partial").unwrap();
        assert_eq!(partial_path_for_uri(&a, &base).unwrap(), one);
        std::fs::write(dir.path().join("01_ Intro.mp3"), b"done").unwrap();
        assert_eq!(
            unique_path(dir.path().join("01_ Intro.mp3")),
            dir.path().join("01_ Intro (1).mp3")
        );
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
        let runtime =
            SlskRuntime::new(dir.path().to_path_buf(), Arc::new(RateLimiter::unlimited()));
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
    fn credential_file_resolver_reads_the_password_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(CREDENTIALS_FILE),
            r#"{"password":"pw","other":1}"#,
        )
        .unwrap();
        let resolver = FileCredentialResolver::new(dir.path());
        assert_eq!(resolver.password().as_deref(), Some("pw"));
        assert_eq!(FileCredentialResolver::new("/missing").password(), None);
    }
}
