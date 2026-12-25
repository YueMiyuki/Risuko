use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use risuko_engine::config::ConfigManager;
use risuko_engine::engine;
use risuko_engine::engine::manager::{media_downloads_supported, uri_kind, UriKind};
use risuko_engine::engine::options::{json_bool, EngineOptions};
use risuko_engine::engine::rpc::ALLOW_ORIGIN_ALL_KEY;
use risuko_engine::engine::stats::{DownloadStatsManager, DownloadStatsQuery, DownloadStatsView};
use risuko_engine::engine::task::TaskPatch;
use risuko_engine::engine::upload::{UploadRule, UploadSinkManager, UploadSinkRecord};
use risuko_engine::engine::usenet::{UsenetCredentials, UsenetProviderProfile};
use risuko_engine::traits::StorageBackend;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use sha2::{Digest, Sha256};
use tokio::sync::{broadcast, mpsc};

use crate::cloud_auth::{
    normalize_sync_server_url, AuthStateSnapshot, CloudAuthClient, LinkLoginOutcome,
    ServerAuthConfig, SyncUser, DEFAULT_SYNC_SERVER_URL,
};
use crate::cloud_sync::{
    keep_local_sync_secrets, merge_usenet_category_for_apply, pick_declared_keys,
    plan_category_sync, profile_dirty_key, push_retry_delay_ms, remote_needs_scrub,
    sanitize_incoming_category, shared_stats, without_sync_secrets, CloudSyncHttp, SyncReport,
    SyncSide, SyncStep, PUSH_DELAY_MS, STATS_CATEGORY, USENET_PROFILES_KEY,
};
use crate::completion_script::{run_script, ApprovalStore, ScriptPair, ScriptRunResult};
use crate::config_keys::{
    all_sync_category_ids, categories_for_key, is_startup_only_key, is_system_key, is_user_key,
    SYNC_REGISTRY,
};
use crate::cookie_ops::{self, CookieEntryView, ImportedCookies, RetryWithCookiesPayload};
use crate::health::{self, HealthPlatformContext, HealthReport};
use crate::i18n::I18n;
use crate::logging::{self, LogFileSummary, LogReadResult};
use crate::paths::AppPaths;
use crate::preferences::{
    merge_tracker_lists, p2p_profile_value, prepare_preference_patch, record_history_directory,
    remove_history_directory, TrackerCache, LIVE_TASK_OPTION_KEYS, MAX_HISTORY_DIRECTORIES,
    P2P_RUNTIME_OPTION_KEYS,
};
use crate::runtime_policies::{
    is_checking_files, parse_u64, task_display_name, CoreEvent, CoreEventSink, MissedScheduleItem,
    RuntimePolicies,
};
use crate::search_index::{normalize_search_text, search_preferences, PreferenceSearchEntry};
use crate::share_service::{ResolvedShareSession, ShareService, ShareTransfer};
use crate::slsk_ops;
use crate::slsk_view;
use crate::storage::AppStorage;
use crate::torrent_ops::{
    self, CreateTorrentProgress, CreateTorrentRequest, CreateTorrentResult, TorrentCreateState,
    TorrentSourceInfo, MAX_TORRENT_FILE_BYTES, TEMP_DOWNLOAD_SUFFIX,
};
use crate::upload_ops;
use crate::usenet_ops::{self, VaultCredentialResolver};
use crate::utils::format::build_task_piece_grid;
use crate::utils::saved_login::saved_login_fits;
use crate::utils::speed_limit::{effective_global_speed_options, EngineMode};
use crate::utils::trash_targets::{
    empty_subdirs_for_task, torrent_trash_targets, trash_targets_for_task,
};
use crate::vault::VaultManager;

const LEGACY_SESSION_FILENAME: &str = "download.session";
const ENGINE_VERSION: &str = concat!("risuko-engine/", env!("CARGO_PKG_VERSION"));
const TASK_PAGE_SIZE: usize = 5_000;
const MAX_TASK_SCAN: usize = 50_000;
const MAX_NZB_FILE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_METALINK_FILE_BYTES: u64 = 4 * 1024 * 1024;
const MEDIA_INFO_TIMEOUT_SECS: u64 = 30;
const AUTO_SYNC_TRACKER_INTERVAL_MS: u64 = 12 * 60 * 60 * 1000;
const RUNTIME_STOP_LIMIT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 10 });

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RemoveTaskOutcome {
    pub file_cleanup_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskViewFilter {
    All,
    Active,
    Waiting,
    Scheduled,
    Completed,
    Stopped,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskSortBy {
    Default,
    Name,
    Size,
    Time,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskCounts {
    pub all: usize,
    pub active: usize,
    pub waiting: usize,
    #[serde(default)]
    pub paused: usize,
    pub scheduled: usize,
    #[serde(default)]
    pub missed: usize,
    pub completed: usize,
    pub stopped: usize,
    #[serde(default)]
    pub checking: usize,
}

impl TaskCounts {
    pub fn pending_waiting(&self) -> usize {
        self.waiting.saturating_sub(self.paused)
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskListSnapshot {
    pub tasks: Vec<Value>,
    pub counts: TaskCounts,
    pub tags: Vec<String>,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub overall_progress: f64,
    #[serde(default)]
    pub tab_total_bytes: u64,
    #[serde(default)]
    pub tab_completed_bytes: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDetailSnapshot {
    pub task: Value,
    pub peers: Vec<Value>,
    pub options: Value,
    pub download_history: Vec<u64>,
    pub upload_history: Vec<u64>,
    pub piece_grid: Vec<u8>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BatchAddResult {
    pub path: String,
    pub gid: Option<String>,
    pub error: Option<String>,
}

pub struct RisukoCore {
    runtime: Option<tokio::runtime::Runtime>,
    pub paths: AppPaths,
    pub log_dir: PathBuf,
    _log_guard: Option<crate::logging::LogGuard>,
    pub config: Arc<Mutex<ConfigManager>>,
    pub stats: Arc<DownloadStatsManager>,
    pub upload_sinks: Arc<UploadSinkManager>,
    pub vault: Arc<VaultManager>,
    pub approvals: Arc<ApprovalStore>,
    pub torrent_create: Arc<TorrentCreateState>,
    pub tracker_cache: Arc<TrackerCache>,
    pub auth: Arc<CloudAuthClient>,
    pub sync_http: Arc<CloudSyncHttp>,
    pub share: Arc<ShareService>,
    pub policies: Arc<RuntimePolicies>,
    i18n: Mutex<I18n>,
    pub last_clipboard_self_write: Mutex<Option<String>>,
    sync_generation: AtomicU64,
    sync_in_progress: AtomicBool,
    auto_sync_pending: Mutex<BTreeSet<String>>,
    auto_sync_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    auto_sync_attempt: AtomicU32,
    scrubbed_revs: Mutex<HashMap<String, u64>>,
    purged_retired: Mutex<HashSet<String>>,
    engine_changes: tokio::sync::Mutex<()>,
    // An alarm can start the app with nobody there, and resuming waits for someone to open it
    resume_held: AtomicBool,
}

impl Drop for RisukoCore {
    fn drop(&mut self) {
        let Some(rt) = self.runtime.take() else {
            return;
        };
        if tokio::runtime::Handle::try_current().is_ok() {
            rt.shutdown_background();
        } else {
            // A drive that does not answer would hold up the end of the app for good
            rt.shutdown_timeout(RUNTIME_STOP_LIMIT);
        }
    }
}

impl RisukoCore {
    fn runtime(&self) -> &tokio::runtime::Runtime {
        self.runtime.as_ref().expect("runtime active")
    }

    pub fn boot_desktop() -> Result<Arc<Self>, String> {
        Self::boot_with_paths(AppPaths::resolve_desktop(), true)
    }

    pub fn boot_android_with_default_dir(
        files_dir: PathBuf,
        cache_dir: PathBuf,
        default_download_dir: Option<PathBuf>,
    ) -> Result<Arc<Self>, String> {
        let paths = AppPaths::for_android(files_dir, cache_dir);
        let had_system_cfg = paths.config_dir.join("system.json").exists();
        let core = Self::boot_with_paths(paths, true)?;
        if !had_system_cfg {
            if let Some(dir) = default_download_dir
                .map(|p| p.to_string_lossy().trim().to_string())
                .filter(|s| !s.is_empty())
            {
                let mut map = Map::new();
                map.insert("dir".into(), Value::String(dir));
                let mut cfg = core.config.lock().map_err(|e| e.to_string())?;
                cfg.set_system_config_map(&map)?;
            }
        }
        Ok(core)
    }

    pub fn boot_with_paths(paths: AppPaths, init_log: bool) -> Result<Arc<Self>, String> {
        paths.ensure_dirs()?;
        let workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 6))
            .unwrap_or(4);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
            // Each HTTP range parks a blocking thread, and 32-bit cannot hold this many stacks
            .max_blocking_threads(if cfg!(target_pointer_width = "64") {
                2048
            } else {
                512
            })
            .enable_all()
            .thread_name("risuko-core")
            .build()
            .map_err(|e| format!("Failed to build Tokio runtime: {e}"))?;

        let provider = paths.config_provider();
        let config_mgr = ConfigManager::new(&provider).map_err(|e| e.to_string())?;
        let (log_dir, log_guard) = if init_log {
            logging::init_logging(&config_mgr, &paths.log_dir)
        } else {
            (paths.log_dir.clone(), None)
        };

        let locale_pref = config_mgr
            .get_user_config()
            .get("locale")
            .and_then(Value::as_str)
            .unwrap_or("auto")
            .to_string();
        let sync_server = config_mgr
            .get_user_config()
            .get("cloud-sync-server-url")
            .and_then(Value::as_str)
            .unwrap_or(DEFAULT_SYNC_SERVER_URL)
            .to_string();
        let sync_token = config_mgr
            .get_user_config()
            .get("cloud-sync-token")
            .and_then(Value::as_str)
            .map(str::to_string);

        let storage: Arc<dyn StorageBackend> = Arc::new(AppStorage::new(paths.data_dir.clone()));
        let stats = Arc::new(DownloadStatsManager::new(storage.clone()));
        if let Err(e) = stats.load() {
            tracing::warn!("Failed to load download stats: {e}");
        }
        let options = EngineOptions::from_config(
            config_mgr.get_system_config(),
            config_mgr.get_user_config(),
        );
        if options.purge_record_on_start() {
            let _ = stats.clear_sync();
        }

        let legacy_saved_creds = config_mgr
            .get_user_config()
            .get("saved-credentials")
            .cloned();

        let approvals = Arc::new(ApprovalStore::open_in(&paths.config_dir));
        let config = Arc::new(Mutex::new(config_mgr));
        let policies = RuntimePolicies::new(config.clone(), stats.clone(), approvals.clone());
        let event_sink: Arc<dyn risuko_engine::traits::EventSink> = Arc::new(CoreEventSink::new(
            policies.clone(),
            runtime.handle().clone(),
        ));
        let upload_sinks = Arc::new(UploadSinkManager::new(storage, event_sink));
        policies.set_upload_sinks(upload_sinks.clone());
        if let Err(e) = upload_sinks.load() {
            tracing::warn!("Failed to load upload sinks: {e}");
        }

        let vault = Arc::new(VaultManager::new());
        vault.warm_up();
        std::thread::spawn(|| {
            risuko_http::tls_roots();
        });

        let (share, mut share_rx) = ShareService::new(paths.cache_dir.join("share"));

        let pending_login_path = paths.config_dir.join("pending-login.json");
        let core = Arc::new(Self {
            runtime: Some(runtime),
            paths,
            log_dir,
            _log_guard: log_guard,
            config,
            stats,
            upload_sinks,
            vault: vault.clone(),
            approvals,
            torrent_create: Arc::new(TorrentCreateState::default()),
            tracker_cache: Arc::new(TrackerCache::default()),
            auth: Arc::new(CloudAuthClient::with_pending_file(
                sync_server,
                sync_token,
                pending_login_path,
            )),
            sync_http: Arc::new(CloudSyncHttp::new()),
            share: share.clone(),
            policies: policies.clone(),
            i18n: Mutex::new(I18n::new(&locale_pref)),
            last_clipboard_self_write: Mutex::new(None),
            sync_generation: AtomicU64::new(0),
            sync_in_progress: AtomicBool::new(false),
            auto_sync_pending: Mutex::new(BTreeSet::new()),
            auto_sync_handle: Mutex::new(None),
            auto_sync_attempt: AtomicU32::new(0),
            scrubbed_revs: Mutex::new(HashMap::new()),
            purged_retired: Mutex::new(HashSet::new()),
            engine_changes: tokio::sync::Mutex::new(()),
            resume_held: AtomicBool::new(false),
        });

        if let Some(legacy_list) = legacy_saved_creds {
            let vault_retire = vault;
            let cfg_retire = core.config.clone();
            core.runtime().spawn_blocking(move || {
                let ids: Vec<String> = legacy_list
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|entry| entry.get("vaulted").and_then(Value::as_bool) == Some(true))
                    .filter_map(|entry| entry.get("id")?.as_str().map(str::to_string))
                    .collect();
                let pending = vault_retire.retire_legacy_saved_credentials(&ids);
                if let Ok(mut cfg) = cfg_retire.lock() {
                    if pending.is_empty() {
                        if let Err(e) = cfg.remove_user_config_key("saved-credentials") {
                            tracing::warn!("Could not remove retired saved-credentials key: {e}");
                        }
                    } else {
                        let kept = Value::Array(
                            pending
                                .iter()
                                .map(|id| json!({ "id": id, "vaulted": true }))
                                .collect(),
                        );
                        if kept != legacy_list {
                            let mut entry = Map::new();
                            entry.insert("saved-credentials".into(), kept);
                            if let Err(e) = cfg.set_user_config_map(&entry) {
                                tracing::warn!(
                                    "Could not rewrite retired saved-credentials key: {e}"
                                );
                            }
                        }
                    }
                }
            });
        }

        let core_weak = Arc::downgrade(&core);
        policies.set_stats_recorded_hook(Arc::new(move || {
            if let Some(c) = core_weak.upgrade() {
                c.mark_stats_changed_for_sync();
            }
        }));

        let share_bg = share;
        let policies_bg = policies;
        core.runtime().spawn(async move {
            while let Some(env) = share_rx.recv().await {
                share_bg.apply_event(env);
                policies_bg.emit(CoreEvent::ShareUpdated);
            }
        });

        Ok(core)
    }

    pub fn runtime_handle(&self) -> tokio::runtime::Handle {
        self.runtime().handle().clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CoreEvent> {
        self.policies.subscribe()
    }

    pub fn subscribe_lossless(&self) -> mpsc::UnboundedReceiver<CoreEvent> {
        self.policies.subscribe_lossless()
    }

    pub fn i18n(&self) -> I18n {
        self.i18n.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn refresh_i18n(&self) {
        let locale_pref = self
            .config
            .lock()
            .ok()
            .and_then(|cfg| {
                cfg.get_user_config()
                    .get("locale")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .unwrap_or_else(|| "auto".to_string());
        if let Ok(mut guard) = self.i18n.lock() {
            *guard = I18n::new(&locale_pref);
        }
    }

    pub fn clipboard_watch_enabled(&self) -> bool {
        self.config
            .lock()
            .ok()
            .and_then(|cfg| {
                cfg.get_user_config()
                    .get("clipboard-watch")
                    .and_then(Value::as_bool)
            })
            .unwrap_or(true)
    }

    pub fn mark_clipboard_self_write(&self, text: String) {
        if let Ok(mut g) = self.last_clipboard_self_write.lock() {
            *g = Some(text);
        }
    }

    pub fn take_if_clipboard_self_write(&self, text: &str) -> bool {
        let Ok(mut g) = self.last_clipboard_self_write.lock() else {
            return false;
        };
        if g.as_deref() == Some(text) {
            *g = None;
            true
        } else {
            false
        }
    }

    pub async fn start_engine(self: &Arc<Self>) -> Result<(), String> {
        let _turn = self.engine_changes.lock().await;
        self.start_engine_locked().await
    }

    async fn start_engine_locked(self: &Arc<Self>) -> Result<(), String> {
        if engine::get_manager().await.is_some() {
            return Ok(());
        }
        let resolver = Arc::new(VaultCredentialResolver::with_config_dir(
            self.vault.clone(),
            self.paths.config_dir.clone(),
        ));
        engine::set_usenet_credential_resolver(resolver).await;
        engine::slsk::set_credential_resolver(Some(Arc::new(slsk_ops::VaultSlskResolver::new(
            self.vault.clone(),
            self.paths.config_dir.clone(),
        ))));

        let guard = engine::saved_login::SecretsLoading::begin();
        let sinks = self.upload_sinks.clone();
        let vault = self.vault.clone();
        self.runtime().spawn(async move {
            let _guard = guard;
            upload_ops::rehydrate_upload_sinks(&sinks, &vault).await;
        });

        let config_snapshot = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            ConfigManager::with_dir(cfg.config_dir().to_path_buf()).map_err(|e| e.to_string())?
        };
        let sink: Arc<dyn risuko_engine::traits::EventSink> = Arc::new(CoreEventSink::new(
            self.policies.clone(),
            self.runtime().handle().clone(),
        ));
        engine::start_engine(&config_snapshot, sink, Some(self.upload_sinks.clone()))
            .await
            .map_err(|e| e.to_string())?;

        let (mode, system_cfg) = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            let mode = EngineMode::from_config(cfg.get_user_config());
            (mode, cfg.get_system_config().clone())
        };
        if let Some(mgr) = engine::get_manager().await {
            let speed_opts = effective_global_speed_options(mode, &system_cfg);
            mgr.change_global_option(speed_opts).await;
            if !self.resume_held.load(Ordering::SeqCst) && self.resumes_at_launch() {
                let _ = mgr.unpause_all().await;
            }
            let stat = mgr.get_global_stat().await;
            let pending = parse_u64(stat.get("numWaiting"))
                .saturating_sub(parse_u64(stat.get("numPaused")))
                .saturating_sub(parse_u64(stat.get("numScheduled")));
            if parse_u64(stat.get("numActive")) > 0
                || pending > 0
                || self.policies.has_pending_upload_jobs().await
            {
                self.policies.ensure_active_sampler(&self.runtime_handle());
            }
            let missed = self.get_missed_schedules().await.unwrap_or_default();
            if !missed.is_empty() {
                let items: Vec<MissedScheduleItem> = missed
                    .iter()
                    .filter_map(|t| {
                        let gid = t.get("gid").and_then(Value::as_str)?.to_string();
                        let name = task_display_name(t, &gid);
                        let start_at = parse_u64(t.get("scheduledAt").or_else(|| t.get("startAt")));
                        Some(MissedScheduleItem {
                            gid,
                            name,
                            start_at,
                        })
                    })
                    .collect();
                let gids = items.iter().map(|i| i.gid.clone()).collect();
                self.policies
                    .emit(CoreEvent::MissedSchedules { gids, items });
            }
        }

        let cloud_sync_auto = self.is_cloud_sync_auto_pref();
        let startup_token = self.auth.token();
        if startup_token.is_some() || cloud_sync_auto || self.auth.has_pending_login() {
            let core_arc = Arc::clone(self);
            self.runtime().spawn(async move {
                let _ = core_arc.auth.fetch_server_config().await;
                if let Some(token) = startup_token {
                    match core_arc.auth.fetch_me().await {
                        Ok(Some(_)) => {
                            core_arc.policies.emit(CoreEvent::AuthChanged);
                            if core_arc.is_auto_sync_enabled() {
                                let _ = core_arc.sync_on_startup().await;
                            }
                        }
                        Ok(None) => {
                            if core_arc.auth.token().is_none() {
                                clear_persisted_token_if_matches(
                                    &core_arc.config,
                                    &core_arc.policies,
                                    &token,
                                );
                            }
                        }
                        Err(_) => {}
                    }
                }
            });
        }
        self.policies.emit(CoreEvent::TaskListChanged);
        Ok(())
    }

    fn resumes_at_launch(&self) -> bool {
        self.config.lock().is_ok_and(|cfg| {
            cfg.get_user_config()
                .get("resume-all-when-app-launched")
                .and_then(Value::as_bool)
                .unwrap_or(false)
        })
    }

    pub fn hold_resume(&self) {
        self.resume_held.store(true, Ordering::SeqCst);
    }

    pub async fn release_resume(self: &Arc<Self>) -> Result<(), String> {
        let _turn = self.engine_changes.lock().await;
        let was_held = self.resume_held.swap(false, Ordering::SeqCst);
        if engine::get_manager().await.is_none() {
            return self.start_engine_locked().await;
        }
        if was_held && self.resumes_at_launch() {
            self.unpause_all().await?;
        }
        Ok(())
    }

    pub fn engine_version(&self) -> Value {
        json!({
            "version": ENGINE_VERSION,
            "enabledFeatures": risuko_engine::engine::rpc::enabled_features(),
        })
    }

    pub async fn stop_engine(&self) -> Result<(), String> {
        self.policies.cancel_shutdown_countdown();
        self.policies.flush_stats().await;
        match tokio::time::timeout(Duration::from_secs(15), engine::stop_engine()).await {
            Ok(res) => res.map_err(|e| e.to_string()),
            Err(_) => {
                tracing::warn!("Timed out stopping engine");
                Err("Timed out stopping engine".to_string())
            }
        }
    }

    pub async fn restart_engine(self: &Arc<Self>) -> Result<(), String> {
        let _turn = self.engine_changes.lock().await;
        self.restart_engine_locked().await
    }

    fn restart_engine_locked<'a>(
        self: &'a Arc<Self>,
    ) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<(), String>> + Send + 'a>> {
        Box::pin(async move {
            let stop_res = self.stop_engine().await;
            tokio::time::sleep(Duration::from_millis(500)).await;
            let start_res = self.start_engine_locked().await;
            match (stop_res, start_res) {
                (Ok(()), Ok(())) => Ok(()),
                (Err(stop_err), Ok(())) => Err(stop_err),
                (Ok(()), Err(start_err)) => Err(start_err),
                (Err(stop_err), Err(start_err)) => Err(format!("{stop_err}; {start_err}")),
            }
        })
    }

    pub async fn reset_session(self: &Arc<Self>) -> Result<(), String> {
        let _turn = self.engine_changes.lock().await;
        if let Some(mgr) = engine::get_manager().await {
            self.policies.mark_all_ui_pauses();
            mgr.pause_all().await;
            mgr.purge_download_result().await;
        }
        if let Err(err) = self.stop_engine().await {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let _ = self.start_engine_locked().await;
            return Err(err);
        }
        let _ = std::fs::remove_file(self.paths.config_dir.join(engine::SESSION_FILENAME));
        let _ = std::fs::remove_file(self.paths.config_dir.join(LEGACY_SESSION_FILENAME));
        let _ = std::fs::remove_dir_all(self.paths.config_dir.join("usenet-manifests"));
        self.start_engine_locked().await
    }

    pub async fn factory_reset(self: &Arc<Self>) -> Result<(), String> {
        let _turn = self.engine_changes.lock().await;
        let usenet_ids: Vec<String> = self
            .config
            .lock()
            .ok()
            .and_then(|cfg| {
                cfg.get_user_config()
                    .get("usenet-profiles")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|p| p.get("id").and_then(Value::as_str).map(str::to_string))
                            .collect()
                    })
            })
            .unwrap_or_default();

        if let Err(err) = self.stop_engine().await {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let _ = self.start_engine_locked().await;
            return Err(err);
        }
        {
            let mut cfg = self.config.lock().map_err(|e| e.to_string())?;
            cfg.reset().map_err(|e| e.to_string())?;
        }
        let _ = std::fs::remove_file(self.paths.config_dir.join(engine::SESSION_FILENAME));
        let _ = std::fs::remove_file(self.paths.config_dir.join(LEGACY_SESSION_FILENAME));
        let _ = std::fs::remove_dir_all(self.paths.config_dir.join("usenet-manifests"));
        let _ = std::fs::remove_file(self.paths.config_dir.join("cookies.json"));
        let _ = std::fs::remove_file(self.paths.config_dir.join("pending-login.json"));
        let _ = std::fs::remove_file(engine::usenet_credential_fallback_path(
            &self.paths.config_dir,
        ));
        if !usenet_ids.is_empty() {
            let config_dir = self.paths.config_dir.clone();
            let vault = self.vault.clone();
            let _ = tokio::task::spawn_blocking(move || {
                for id in usenet_ids {
                    let _ = usenet_ops::remove_credentials(&config_dir, &vault, &id);
                }
            })
            .await;
        }
        for sink in self.upload_sinks.list_sinks().await {
            let _ = upload_ops::remove_sink(&self.upload_sinks, &self.vault, &sink.id).await;
        }
        let slsk_password = {
            let config_dir = self.paths.config_dir.clone();
            let vault = self.vault.clone();
            tokio::task::spawn_blocking(move || slsk_ops::clear_password(&config_dir, &vault))
                .await
                .map_err(|error| error.to_string())
                .and_then(|cleared| cleared)
        };
        self.approvals.clear();
        let _ = self.stats.clear().await;
        self.auth.set_server_url(None);
        self.auth.clear_local();
        self.policies.emit(CoreEvent::AuthChanged);
        if let Ok(mut i18n) = self.i18n.lock() {
            *i18n = I18n::new("auto");
        }
        self.start_engine_locked().await?;
        slsk_password.map_err(|error| {
            format!(
                "Settings were reset, but not the saved Soulseek password: {error}. Restart Risuko"
            )
        })
    }

    pub fn get_config(&self) -> Result<Value, String> {
        let cfg = self.config.lock().map_err(|e| e.to_string())?;
        let mut merged = cfg.get_merged_config();
        if let Some(map) = merged.as_object_mut() {
            map.insert(
                "app-log-path".into(),
                Value::String(self.log_dir.to_string_lossy().into_owned()),
            );
            map.insert(
                "vault-enabled".into(),
                Value::Bool(self.vault.enabled_if_ready().unwrap_or(false)),
            );
        }
        Ok(merged)
    }

    pub async fn save_preference(
        self: &Arc<Self>,
        patch: Value,
        skip_sync: bool,
    ) -> Result<bool, String> {
        let prepared = prepare_preference_patch(patch)?;
        let Some(obj) = prepared.as_object() else {
            return Ok(false);
        };

        let mut user_updates = Map::new();
        let mut system_updates = Map::new();
        for (k, v) in obj {
            if is_user_key(k) {
                user_updates.insert(k.clone(), v.clone());
            } else if is_system_key(k) {
                system_updates.insert(k.clone(), v.clone());
            }
        }
        if let Some(proxy) = user_updates.get("proxy").cloned() {
            user_updates.insert(
                "proxy".into(),
                risuko_engine::config::normalize_proxy_config(&proxy),
            );
        }

        // Without this, a save could report success while an engine started from older settings is still coming up
        let _turn = self.engine_changes.lock().await;
        let (
            prev_sys,
            prev_usr,
            needs_restart,
            p2p_changed,
            locale_changed,
            server_url_changed,
            token_changed,
        ) = {
            let mut cfg = self.config.lock().map_err(|e| e.to_string())?;
            let prev_sys = cfg.get_system_config().clone();
            let prev_usr = cfg.get_user_config().clone();
            if user_updates.contains_key("rpc-host") || system_updates.contains_key("rpc-secret") {
                let effective_host = user_updates
                    .get("rpc-host")
                    .or_else(|| prev_usr.get("rpc-host"))
                    .and_then(Value::as_str)
                    .unwrap_or("127.0.0.1");
                let effective_secret = system_updates
                    .get("rpc-secret")
                    .or_else(|| prev_sys.get("rpc-secret"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !risuko_engine::engine::rpc::is_loopback_host(effective_host)
                    && effective_secret.trim().is_empty()
                {
                    return Err(
                        "rpc-secret must be non-empty when rpc-host is not a loopback address"
                            .to_string(),
                    );
                }
            }
            let prev_p2p = p2p_profile_value(&prev_sys, &prev_usr);

            let server_url_changed = if user_updates.contains_key("cloud-sync-server-url") {
                let prev_url = normalize_sync_server_url(
                    prev_usr
                        .get("cloud-sync-server-url")
                        .and_then(Value::as_str),
                );
                let next_url = normalize_sync_server_url(
                    user_updates
                        .get("cloud-sync-server-url")
                        .and_then(Value::as_str),
                );
                if prev_url != next_url {
                    user_updates.insert("cloud-sync-token".into(), Value::Null);
                    user_updates.insert("cloud-sync-category-timestamps".into(), json!({}));
                    user_updates.insert("cloud-sync-category-revs".into(), json!({}));
                    user_updates.insert("cloud-sync-dirty-keys".into(), json!({}));
                    user_updates.insert("cloud-sync-last-at".into(), json!(0));
                    Some(next_url)
                } else {
                    None
                }
            } else {
                None
            };

            if !skip_sync {
                mark_dirty_keys(&mut user_updates, &prev_usr, &system_updates);
            }
            if !system_updates.is_empty() {
                cfg.set_system_config_map(&system_updates)?;
            }
            if !user_updates.is_empty() {
                if let Err(e) = cfg.set_user_config_map(&user_updates) {
                    if !system_updates.is_empty() {
                        let _ = cfg.replace_config_maps(&prev_sys, &prev_usr);
                    }
                    return Err(e);
                }
            }
            let needs_restart = system_updates.keys().any(|k| {
                is_startup_only_key(k)
                    && !config_values_equal(prev_sys.get(k), cfg.get_system_config().get(k))
            }) || user_updates.keys().any(|k| {
                is_startup_only_key(k)
                    && !config_values_equal(prev_usr.get(k), cfg.get_user_config().get(k))
            });
            let p2p_changed =
                prev_p2p != p2p_profile_value(cfg.get_system_config(), cfg.get_user_config());
            let locale_changed = user_updates
                .get("locale")
                .and_then(Value::as_str)
                .map(str::to_string);
            let token_changed = user_updates.get("cloud-sync-token").cloned();
            (
                prev_sys,
                prev_usr,
                needs_restart,
                p2p_changed,
                locale_changed,
                server_url_changed,
                token_changed,
            )
        };

        if server_url_changed.is_some() {
            self.reset_sync_state();
            if self.auth.token().is_some() {
                self.auth.logout().await;
            }
        }

        if p2p_changed {
            let reload_cfg =
                ConfigManager::with_dir(self.paths.config_dir.clone()).map_err(|e| e.to_string());
            let reload_res = match reload_cfg {
                Ok(reload_cfg) => engine::reload_p2p_profile(&reload_cfg)
                    .await
                    .map_err(|e| e.to_string()),
                Err(e) => Err(e),
            };
            if let Err(e) = reload_res {
                if let Ok(mut cfg) = self.config.lock() {
                    let _ = cfg.replace_config_maps(&prev_sys, &prev_usr);
                }
                if let Some(mgr) = engine::get_manager().await {
                    let restore_opts = EngineOptions::from_config(&prev_sys, &prev_usr).global;
                    if !restore_opts.is_empty() {
                        mgr.change_global_option(restore_opts).await;
                    }
                }
                return Err(e);
            }
        }

        let mut live_global_updates = system_updates.clone();
        for key in P2P_RUNTIME_OPTION_KEYS {
            live_global_updates.remove(*key);
        }
        for key in [
            "task-routing-rules",
            "file-category-dirs",
            "usenet-profiles",
            "usenet-archive-limits",
            "usenet-cleanup-mode",
            "enable-seeding",
            "keep-seeding",
            "m3u8-output-format",
        ] {
            if let Some(val) = user_updates.get(key) {
                live_global_updates.insert(key.to_string(), val.clone());
            }
        }

        if needs_restart {
            if let Err(e) = self.restart_engine_locked().await {
                if let Ok(mut cfg) = self.config.lock() {
                    let restored = keep_websites_out(prev_sys, cfg.get_system_config());
                    let _ = cfg.replace_config_maps(&restored, &prev_usr);
                }
                let _ = self.restart_engine_locked().await;
                return Err(e);
            }
        } else if !live_global_updates.is_empty() {
            if let Some(mgr) = engine::get_manager().await {
                mgr.change_global_option(live_global_updates).await;
                let mut live_task_opts = Map::new();
                for key in LIVE_TASK_OPTION_KEYS {
                    if let Some(val) = system_updates.get(*key) {
                        live_task_opts.insert((*key).to_string(), val.clone());
                    }
                }
                if !live_task_opts.is_empty() {
                    let active = mgr.tell_active(&["gid".into()]).await;
                    if let Some(arr) = active.as_array() {
                        for item in arr {
                            if let Some(gid) = item.get("gid").and_then(Value::as_str) {
                                let _ = mgr.change_option(gid, live_task_opts.clone()).await;
                            }
                        }
                    }
                }
            }
        }

        if let Some(locale) = locale_changed {
            if let Ok(mut guard) = self.i18n.lock() {
                *guard = I18n::new(&locale);
            }
        }
        if user_updates.contains_key("prevent-sleep-while-downloading") {
            self.policies.sync_sleep_inhibit();
        }
        if user_updates.get("auto-retry").and_then(json_bool) == Some(false) {
            self.policies.cancel_all_retries();
            self.policies.ensure_active_sampler(&self.runtime_handle());
        }
        if user_updates
            .get("auto-detect-low-speed-tasks")
            .and_then(json_bool)
            == Some(false)
        {
            self.policies.clear_low_speed_state();
        }
        let mut emit_auth_changed = false;
        if let Some(url) = server_url_changed {
            self.auth.set_server_url(Some(&url));
            emit_auth_changed = true;
        }
        if let Some(tok) = token_changed {
            self.auth.set_token(tok.as_str().map(str::to_string));
        }
        if emit_auth_changed {
            self.policies.emit(CoreEvent::AuthChanged);
        }

        if user_updates.contains_key("engine-mode")
            || system_updates.contains_key("max-overall-download-limit")
            || system_updates.contains_key("max-overall-upload-limit")
            || system_updates.contains_key("bt-upload-rate-limit")
        {
            self.apply_engine_mode().await?;
        }

        if !skip_sync && self.is_auto_sync_enabled() {
            let changed_keys: Vec<String> = user_updates
                .keys()
                .chain(system_updates.keys())
                .cloned()
                .collect();
            self.schedule_auto_sync_for_keys(&changed_keys);
        }

        Ok(needs_restart)
    }

    pub async fn apply_engine_mode(&self) -> Result<EngineMode, String> {
        let (mode, sys) = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            (
                EngineMode::from_config(cfg.get_user_config()),
                cfg.get_system_config().clone(),
            )
        };
        if let Some(mgr) = engine::get_manager().await {
            mgr.change_global_option(effective_global_speed_options(mode, &sys))
                .await;
        }
        Ok(mode)
    }

    pub async fn toggle_engine_mode(self: &Arc<Self>) -> Result<EngineMode, String> {
        let next = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            EngineMode::from_config(cfg.get_user_config()).toggled()
        };
        self.save_preference(json!({ "engine-mode": next.as_str() }), false)
            .await?;
        Ok(next)
    }

    pub async fn record_history_directory(self: &Arc<Self>, dir: &str) -> Result<(), String> {
        let trimmed = dir.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let favs = self.string_list_user_pref("favorite-directories");
        if favs.iter().any(|d| d == trimmed) {
            return Ok(());
        }
        let mut hist = self.string_list_user_pref("history-directories");
        let before = hist.clone();
        record_history_directory(&mut hist, trimmed);
        if hist == before {
            return Ok(());
        }
        self.save_preference(json!({ "history-directories": hist }), false)
            .await?;
        Ok(())
    }

    pub async fn remove_history_directory(self: &Arc<Self>, dir: &str) -> Result<(), String> {
        let mut hist = self.string_list_user_pref("history-directories");
        let mut favs = self.string_list_user_pref("favorite-directories");
        remove_history_directory(&mut hist, dir);
        remove_history_directory(&mut favs, dir);
        self.save_preference(
            json!({
                "history-directories": hist,
                "favorite-directories": favs,
            }),
            false,
        )
        .await?;
        Ok(())
    }

    pub async fn toggle_favorite_directory(self: &Arc<Self>, dir: &str) -> Result<bool, String> {
        let trimmed = dir.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let mut hist = self.string_list_user_pref("history-directories");
        let mut favs = self.string_list_user_pref("favorite-directories");
        let added = if let Some(pos) = favs.iter().position(|d| d == trimmed) {
            favs.remove(pos);
            record_history_directory(&mut hist, trimmed);
            false
        } else {
            if favs.len() >= MAX_HISTORY_DIRECTORIES {
                return Ok(false);
            }
            favs.insert(0, trimmed.to_string());
            favs.truncate(MAX_HISTORY_DIRECTORIES);
            remove_history_directory(&mut hist, trimmed);
            true
        };
        self.save_preference(
            json!({
                "history-directories": hist,
                "favorite-directories": favs,
            }),
            false,
        )
        .await?;
        Ok(added)
    }

    fn string_list_user_pref(&self, key: &str) -> Vec<String> {
        self.config
            .lock()
            .ok()
            .and_then(|c| {
                c.get_user_config()
                    .get(key)
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
            })
            .unwrap_or_default()
    }

    pub async fn sync_trackers(self: &Arc<Self>, urls: Vec<String>) -> Result<String, String> {
        let (user, system) = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            (
                cfg.get_user_config().clone(),
                cfg.get_system_config().clone(),
            )
        };
        let lists = self.tracker_cache.fetch(&user, &system, urls).await?;
        let merged = merge_tracker_lists(&lists);
        if merged.is_empty() {
            return Err("No tracker URLs found in sources".to_string());
        }
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        self.save_preference(
            json!({
                "bt-tracker": merged,
                "last-sync-tracker-time": now_ms,
            }),
            false,
        )
        .await?;
        Ok(merged)
    }

    pub async fn auto_sync_trackers_if_due(self: &Arc<Self>) -> Result<bool, String> {
        let (enabled, last_ms, sources) = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            let u = cfg.get_user_config();
            let en = u
                .get("auto-sync-tracker")
                .and_then(json_bool)
                .unwrap_or(true);
            let last = parse_u64(u.get("last-sync-tracker-time"));
            let srcs: Vec<String> = u
                .get("tracker-source")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            (en, last, srcs)
        };
        if !enabled || sources.is_empty() {
            return Ok(false);
        }
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        if last_ms > 0 && now_ms.saturating_sub(last_ms) < AUTO_SYNC_TRACKER_INTERVAL_MS {
            return Ok(false);
        }
        self.sync_trackers(sources).await?;
        Ok(true)
    }

    pub fn search_preferences(&self, query: &str, is_desktop: bool) -> Vec<PreferenceSearchEntry> {
        let i18n = self.i18n();
        search_preferences(query, &i18n, is_desktop)
    }

    pub async fn list_tasks(
        &self,
        view: TaskViewFilter,
        filter_text: &str,
        filter_tag: &str,
        sort_by: TaskSortBy,
        sort_desc: bool,
    ) -> Result<TaskListSnapshot, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let summary_keys: Vec<String> = [
            "gid",
            "status",
            "kind",
            "totalLength",
            "completedLength",
            "downloadSpeed",
            "uploadSpeed",
            "uploadLength",
            "connections",
            "dir",
            "tag",
            "routingLabel",
            "files",
            "mirrors",
            "errorCode",
            "errorMessage",
            "missingParts",
            "createdAt",
            "completedAt",
            "startAt",
            "scheduleMissed",
            "seeder",
            "seedingTime",
            "infoHash",
            "infoHashV2",
            "metaVersion",
            "pieceLength",
            "numPieces",
            "bittorrent",
            "numSeeders",
            "numPeers",
            "ed2kLink",
            "ed2kKad",
            "m3u8Link",
            "chunkProgress",
            "usenetStage",
            "usenetWarning",
            "usenetRepairFailure",
            "verifiedLength",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let active = into_array(mgr.tell_active(&summary_keys).await);
        let waiting = collect_paginated_tasks(|offset, num| {
            let mgr = &mgr;
            let keys = &summary_keys;
            async move { mgr.tell_waiting(offset as i64, num, keys).await }
        })
        .await;
        let stopped = collect_paginated_tasks(|offset, num| {
            let mgr = &mgr;
            let keys = &summary_keys;
            async move { mgr.tell_stopped(offset as i64, num, keys).await }
        })
        .await;
        let scheduled = collect_paginated_tasks(|offset, num| {
            let mgr = &mgr;
            let keys = &summary_keys;
            async move { mgr.tell_scheduled(offset as i64, num, keys).await }
        })
        .await;
        let stat = mgr.get_global_stat().await;

        let mut total_bytes = 0u64;
        let mut completed_bytes = 0u64;
        for t in &active {
            total_bytes = total_bytes.saturating_add(parse_u64(t.get("totalLength")));
            completed_bytes = completed_bytes.saturating_add(parse_u64(t.get("completedLength")));
        }
        let overall_progress = if active.is_empty() || total_bytes == 0 {
            -1.0
        } else {
            (completed_bytes as f64 / total_bytes as f64).clamp(0.0, 1.0)
        };

        let (counts, mut tasks) = arrange_task_view(view, active, waiting, scheduled, stopped);

        let mut tags = BTreeSet::new();
        let mut tab_total_bytes = 0u64;
        let mut tab_completed_bytes = 0u64;
        for t in &tasks {
            if let Some(tag) = t
                .get("tag")
                .or_else(|| t.get("routingLabel"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                tags.insert(tag.to_lowercase());
            }
            if t.get("status").and_then(Value::as_str) != Some("scheduled") {
                tab_total_bytes = tab_total_bytes.saturating_add(parse_u64(t.get("totalLength")));
                tab_completed_bytes =
                    tab_completed_bytes.saturating_add(parse_u64(t.get("completedLength")));
            }
        }

        let q = filter_text.trim().to_lowercase();
        let tag_q = filter_tag.trim().to_lowercase();
        if !q.is_empty() || !tag_q.is_empty() {
            tasks.retain(|t| {
                if !tag_q.is_empty() {
                    let task_tag = t
                        .get("tag")
                        .or_else(|| t.get("routingLabel"))
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .unwrap_or("")
                        .to_lowercase();
                    if task_tag != tag_q {
                        return false;
                    }
                }
                if !q.is_empty() {
                    let gid = t.get("gid").and_then(Value::as_str).unwrap_or("");
                    let name = task_display_name(t, gid).to_lowercase();
                    return name.contains(&q) || gid.to_lowercase().contains(&q);
                }
                true
            });
        }

        match sort_by {
            TaskSortBy::Default => {}
            TaskSortBy::Name => {
                tasks.sort_by_cached_key(|t| {
                    let name = task_display_name(t, "");
                    (normalize_search_text(&name), name.to_lowercase())
                });
            }
            TaskSortBy::Size => {
                tasks.sort_by_key(|t| parse_u64(t.get("totalLength")));
            }
            TaskSortBy::Time => {
                tasks.sort_by_key(|t| {
                    parse_u64(t.get("completedAt").or_else(|| t.get("createdAt")))
                });
            }
        }
        if sort_desc && sort_by != TaskSortBy::Default {
            tasks.reverse();
        }

        Ok(TaskListSnapshot {
            tasks,
            counts,
            tags: tags.into_iter().collect(),
            download_speed: parse_u64(stat.get("downloadSpeed")),
            upload_speed: parse_u64(stat.get("uploadSpeed")),
            overall_progress,
            tab_total_bytes,
            tab_completed_bytes,
        })
    }

    pub async fn task_detail(&self, gid: &str) -> Result<TaskDetailSnapshot, String> {
        self.task_detail_with_scopes(gid, true, true).await
    }

    pub async fn task_detail_with_scopes(
        &self,
        gid: &str,
        include_peers: bool,
        include_options: bool,
    ) -> Result<TaskDetailSnapshot, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let task = mgr.tell_status_detail(gid).await?;
        let peers = if include_peers {
            mgr.get_peers(gid)
                .await
                .as_array()
                .cloned()
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let options = if include_options {
            mgr.get_option(gid)
                .await
                .unwrap_or(Value::Object(Map::new()))
        } else {
            Value::Object(Map::new())
        };
        let (download_history, upload_history) = self.policies.get_speed_history(gid);
        let default_split = self
            .config
            .lock()
            .ok()
            .and_then(|c| {
                c.get_system_config().get("split").and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                })
            })
            .filter(|&v| v > 0)
            .unwrap_or(32) as usize;
        let task_split = options
            .get("split")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
            })
            .filter(|&v| v > 0)
            .map(|v| v as usize)
            .unwrap_or(default_split);
        let piece_grid = build_task_piece_grid(&task, task_split);
        Ok(TaskDetailSnapshot {
            task,
            peers,
            options,
            download_history,
            upload_history,
            piece_grid,
        })
    }

    pub async fn add_batch<T>(&self, adds: impl Future<Output = T>) -> T {
        let out = ADD_BATCH.scope((), adds).await;
        if let Some(mgr) = engine::get_manager().await {
            let _ = mgr.save_session().await;
        }
        out
    }

    pub async fn add_uri(
        &self,
        uris: Vec<String>,
        outs: Option<Vec<String>>,
        options: Option<Value>,
    ) -> Result<Vec<String>, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let base_opts = match options.unwrap_or(Value::Object(Map::new())) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let cleaned_uris: Vec<String> = uris
            .into_iter()
            .map(|u| {
                let t = u.trim();
                engine::torrent::decode_thunder_uri(t).unwrap_or_else(|| t.to_string())
            })
            .filter(|u| !u.is_empty())
            .collect();
        if cleaned_uris.is_empty() {
            return Err("No valid URIs provided".to_string());
        }

        let saved_login_sink = if let Some(login_id) = base_opts
            .get("saved-login")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            self.upload_sinks
                .list_sinks()
                .await
                .into_iter()
                .find(|s| s.id == login_id)
        } else {
            None
        };

        let mut gids = Vec::with_capacity(cleaned_uris.len());
        let mut first_err: Option<String> = None;
        for (idx, uri) in cleaned_uris.into_iter().enumerate() {
            let mut opts = base_opts.clone();
            if opts.contains_key("saved-login") {
                let fits = saved_login_sink
                    .as_ref()
                    .is_some_and(|sink| saved_login_fits(&sink.config, &uri));
                if !fits {
                    opts.remove("saved-login");
                }
            }
            let lower = uri.to_ascii_lowercase();
            let path_part = lower.split(['?', '#']).next().unwrap_or(&lower);
            let is_nzb = (lower.starts_with("http://") || lower.starts_with("https://"))
                && path_part.ends_with(".nzb");
            let kind = uri_kind(&uri, &opts);
            let should_append_part =
                is_nzb || !matches!(kind, UriKind::M3u8 | UriKind::Media | UriKind::LegacyP2p(_));

            if let Some(custom_out) = outs
                .as_ref()
                .and_then(|o| o.get(idx))
                .filter(|s| !s.trim().is_empty())
            {
                let out_name = if should_append_part {
                    append_part_suffix(custom_out)
                } else {
                    custom_out.trim().to_string()
                };
                opts.insert("out".into(), Value::String(out_name));
            } else if let Some(existing_out) = opts
                .get("out")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_string)
            {
                let out_name = if should_append_part {
                    append_part_suffix(&existing_out)
                } else {
                    existing_out.trim().to_string()
                };
                opts.insert("out".into(), Value::String(out_name));
            } else if !is_nzb && matches!(kind, UriKind::Http | UriKind::Ftp) {
                let inferred = infer_out_from_uri(&uri);
                if !inferred.is_empty() {
                    opts.insert("out".into(), Value::String(append_part_suffix(&inferred)));
                }
            }

            let add_res = if is_nzb {
                if !opts.contains_key("usenet-source-name") {
                    if let Some(src_name) = nzb_source_name_from_url(&uri) {
                        opts.insert("usenet-source-name".into(), Value::String(src_name));
                    }
                }
                let fetch_opts = merge_global_and_task_opts(&mgr, &opts).await;
                match engine::http::fetch_for_nzb(&uri, &fetch_opts).await {
                    Ok(bytes) => mgr.add_nzb_task(bytes, opts).await,
                    Err(e) => Err(e),
                }
            } else {
                match kind {
                    UriKind::Magnet => mgr.add_magnet_task(&uri, opts).await,
                    UriKind::M3u8 => mgr.add_m3u8_task(&uri, opts).await,
                    UriKind::Ed2k => mgr.add_ed2k_task(&uri, opts).await,
                    UriKind::Ftp => mgr.add_ftp_task(&uri, opts).await,
                    UriKind::Media => mgr.add_media_task(&uri, opts).await,
                    UriKind::LegacyP2p(kind) => mgr.add_legacy_p2p_task(kind, &uri, opts).await,
                    UriKind::Http => mgr.add_http_task(vec![uri], opts).await,
                }
            };
            match add_res {
                Ok(gid) => gids.push(gid),
                Err(e) => {
                    first_err.get_or_insert(e);
                }
            }
        }
        if gids.is_empty() {
            return Err(first_err.unwrap_or_else(|| "Failed to add URI".to_string()));
        }
        save_after_add(&mgr).await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(gids)
    }

    pub async fn add_mirror_uri(
        &self,
        uris: Vec<String>,
        out: Option<String>,
        options: Option<Value>,
    ) -> Result<String, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let mut opts = match options.unwrap_or(Value::Object(Map::new())) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let cleaned_uris: Vec<String> = uris
            .into_iter()
            .map(|u| {
                let t = u.trim();
                engine::torrent::decode_thunder_uri(t).unwrap_or_else(|| t.to_string())
            })
            .filter(|u| !u.is_empty())
            .collect();
        if cleaned_uris.is_empty() {
            return Err("No valid URIs provided".to_string());
        }
        for uri in &cleaned_uris {
            let lower = uri.to_ascii_lowercase();
            let path_part = lower.split(['?', '#']).next().unwrap_or(&lower);
            if !matches!(uri_kind(uri, &opts), UriKind::Http) || path_part.ends_with(".nzb") {
                return Err(format!(
                    "Mirror URI must be a plain HTTP/HTTPS file URL: {uri}"
                ));
            }
        }
        if let Some(custom_out) = out.as_deref().filter(|s| !s.trim().is_empty()) {
            opts.insert("out".into(), Value::String(append_part_suffix(custom_out)));
        } else if let Some(existing_out) = opts
            .get("out")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_string)
        {
            opts.insert(
                "out".into(),
                Value::String(append_part_suffix(&existing_out)),
            );
        } else if let Some(first_uri) = cleaned_uris.first() {
            let inferred = infer_out_from_uri(first_uri);
            if !inferred.is_empty() {
                opts.insert("out".into(), Value::String(append_part_suffix(&inferred)));
            }
        }
        let gid = mgr.add_http_task(cleaned_uris, opts).await?;
        save_after_add(&mgr).await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(gid)
    }

    pub async fn add_torrent_files(
        &self,
        paths: Vec<String>,
        options: Option<Value>,
    ) -> Result<Vec<BatchAddResult>, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let base_opts = match options.unwrap_or(Value::Object(Map::new())) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let multi = paths.len() > 1;
        let mut results = Vec::with_capacity(paths.len());
        let mut added_any = false;
        for path in paths {
            let mut opts = base_opts.clone();
            if multi {
                opts.remove("out");
            }
            let res = async {
                let bytes = read_validated_task_file(
                    &path,
                    &["torrent"],
                    MAX_TORRENT_FILE_BYTES,
                    "torrent",
                )
                .await?;
                let fallback = Path::new(&path)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("download");
                let (is_multi, root_name) = torrent_ops::inspect_torrent_metadata(&bytes, fallback)
                    .unwrap_or_else(|_| (false, fallback.to_string()));
                if is_multi {
                    opts.remove("out");
                } else {
                    let current = opts
                        .get("out")
                        .and_then(Value::as_str)
                        .filter(|s| !s.trim().is_empty())
                        .unwrap_or(&root_name)
                        .to_string();
                    opts.insert("out".into(), Value::String(append_part_suffix(&current)));
                }
                mgr.add_torrent_task(bytes, opts).await
            }
            .await;
            match res {
                Ok(gid) => {
                    added_any = true;
                    results.push(BatchAddResult {
                        path,
                        gid: Some(gid),
                        error: None,
                    });
                }
                Err(e) => results.push(BatchAddResult {
                    path,
                    gid: None,
                    error: Some(e),
                }),
            }
        }
        if added_any {
            save_after_add(&mgr).await;
            self.policies.ensure_active_sampler(&self.runtime_handle());
        }
        Ok(results)
    }

    pub async fn add_nzb_files(
        &self,
        paths: Vec<String>,
        options: Option<Value>,
    ) -> Result<Vec<BatchAddResult>, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let base_opts = match options.unwrap_or(Value::Object(Map::new())) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let mut results = Vec::with_capacity(paths.len());
        let mut added_any = false;
        for path in paths {
            let mut opts = base_opts.clone();
            let name = Path::new(&path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("download.nzb")
                .to_string();
            opts.insert("usenet-source-name".into(), Value::String(name));
            let res = async {
                let bytes =
                    read_validated_task_file(&path, &["nzb"], MAX_NZB_FILE_BYTES, "NZB").await?;
                mgr.add_nzb_task(bytes, opts).await
            }
            .await;
            match res {
                Ok(gid) => {
                    added_any = true;
                    results.push(BatchAddResult {
                        path,
                        gid: Some(gid),
                        error: None,
                    });
                }
                Err(e) => results.push(BatchAddResult {
                    path,
                    gid: None,
                    error: Some(e),
                }),
            }
        }
        if added_any {
            save_after_add(&mgr).await;
            self.policies.ensure_active_sampler(&self.runtime_handle());
        }
        Ok(results)
    }

    pub async fn add_metalink_files(
        &self,
        paths: Vec<String>,
        options: Option<Value>,
    ) -> Result<Vec<BatchAddResult>, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let base_opts = match options.unwrap_or(Value::Object(Map::new())) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let mut results = Vec::with_capacity(paths.len());
        let mut added_any = false;
        for path in paths {
            let mut opts = base_opts.clone();
            opts.remove("out");
            let res = async {
                let bytes = read_validated_task_file(
                    &path,
                    &["meta4", "metalink"],
                    MAX_METALINK_FILE_BYTES,
                    "metalink",
                )
                .await?;
                mgr.add_metalink_task(bytes, opts).await
            }
            .await;
            match res {
                Ok(gid) => {
                    added_any = true;
                    results.push(BatchAddResult {
                        path,
                        gid: Some(gid),
                        error: None,
                    });
                }
                Err(e) => results.push(BatchAddResult {
                    path,
                    gid: None,
                    error: Some(e),
                }),
            }
        }
        if added_any {
            save_after_add(&mgr).await;
            self.policies.ensure_active_sampler(&self.runtime_handle());
        }
        Ok(results)
    }

    pub async fn get_media_info(&self, url: &str, options: Option<Value>) -> Result<Value, String> {
        if !media_downloads_supported() {
            return Err("Media downloads are not supported on this platform".to_string());
        }
        let task_opts = match options.unwrap_or(Value::Object(Map::new())) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let force_ytdlp = task_opts
            .get("force-ytdlp")
            .or_else(|| task_opts.get("forceYtdlp"))
            .and_then(json_bool)
            .unwrap_or(false);
        if !force_ytdlp && !engine::media::is_media_uri(url) {
            return Err("Not a supported media URL".to_string());
        }
        let opts = if let Some(mgr) = engine::get_manager().await {
            merge_global_and_task_opts(&mgr, &task_opts).await
        } else {
            let mut merged = {
                let cfg = self.config.lock().map_err(|e| e.to_string())?;
                EngineOptions::from_config(cfg.get_system_config(), cfg.get_user_config()).global
            };
            for (k, v) in task_opts {
                merged.insert(k, v);
            }
            merged
        };
        let info = tokio::time::timeout(
            Duration::from_secs(MEDIA_INFO_TIMEOUT_SECS),
            engine::media::get_media_info(url, &opts),
        )
        .await
        .map_err(|_| "Timed out fetching media info".to_string())??;
        serde_json::to_value(info).map_err(|e| e.to_string())
    }

    pub async fn resolve_magnet(&self, uri: &str, options: Option<Value>) -> Result<Value, String> {
        let magnet_uri = uri.trim();
        if !engine::torrent::is_magnet_uri(magnet_uri) {
            return Err("Not a valid magnet URI".to_string());
        }
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let opts = match options.unwrap_or(Value::Object(Map::new())) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let files = tokio::time::timeout(
            Duration::from_secs(60),
            mgr.resolve_magnet_metadata(magnet_uri, opts, 60),
        )
        .await
        .map_err(|_| "Timed out resolving magnet metadata".to_string())??;
        let file_count = files.len();
        let result_files: Vec<Value> = files
            .iter()
            .map(|f| {
                let name = Path::new(&f.path)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or_else(|| f.path.clone());
                json!({
                    "path": f.path,
                    "length": f.length,
                    "name": name,
                    "index": f.index + 1,
                })
            })
            .collect();
        let mut payload = Map::new();
        if let Some(name) = infer_magnet_name(magnet_uri, &files) {
            payload.insert("name".into(), Value::String(name));
        }
        payload.insert("files".into(), Value::Array(result_files));
        payload.insert("fileCount".into(), Value::from(file_count));
        Ok(Value::Object(payload))
    }

    pub async fn pause_task(&self, gid: &str) -> Result<String, String> {
        self.policies.mark_ui_pause(gid);
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.pause(gid).await?;
        let _ = mgr.save_session().await;
        Ok(gid.to_string())
    }

    pub async fn stop_seeding(&self, gid: &str) -> Result<String, String> {
        self.policies.mark_ui_pause(gid);
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.pause(gid).await?;
        let mut opts = Map::new();
        crate::utils::seeding_rule::SeedingRule::NoSeed.apply_to_options(&mut opts);
        mgr.change_option(gid, opts).await?;
        let _ = mgr.save_session().await;
        self.policies.clear_seeding_notified(gid);
        self.policies.emit(CoreEvent::TaskListChanged);
        Ok(gid.to_string())
    }

    pub async fn unpause_task(&self, gid: &str) -> Result<String, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.unpause(gid).await?;
        let _ = mgr.save_session().await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(gid.to_string())
    }

    pub async fn restart_task(&self, gid: &str) -> Result<String, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.restart_task(gid).await?;
        let _ = mgr.save_session().await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(gid.to_string())
    }

    pub async fn check_task_files(&self, gid: &str) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        self.policies
            .count_anew_after_check(vec![gid.to_string()])
            .await;
        if let Err(e) = mgr.check_files_again(gid).await {
            self.policies.cancel_count_anew(gid);
            return Err(e);
        }
        self.policies.cancel_shutdown_countdown();
        self.policies.clear_retry_state(gid);
        let _ = mgr.save_session().await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        self.policies.emit(CoreEvent::TaskListChanged);
        Ok(())
    }

    pub async fn remove_task(&self, gid: &str, delete_files: bool) -> Result<(), String> {
        let outcome = self.remove_task_detailed(gid, delete_files).await?;
        if let Some(err) = outcome.file_cleanup_error {
            return Err(err);
        }
        Ok(())
    }

    pub async fn remove_task_detailed(
        &self,
        gid: &str,
        delete_files: bool,
    ) -> Result<RemoveTaskOutcome, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let cleanup = self.remove_task_internal(gid, delete_files).await?;
        let _ = mgr.save_session().await;
        let file_cleanup_error =
            delete_task_files(mgr, &[gid.to_string()], cleanup.into_iter().collect()).await;
        self.policies.emit(CoreEvent::TaskListChanged);
        Ok(RemoveTaskOutcome { file_cleanup_error })
    }

    async fn remove_task_internal(
        &self,
        gid: &str,
        delete_files: bool,
    ) -> Result<Option<FileCleanup>, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let mut task = mgr.tell_status_detail(gid).await.ok();
        let status = task
            .as_ref()
            .and_then(|t| t.get("status").and_then(Value::as_str))
            .unwrap_or("");
        if !matches!(status, "complete" | "error" | "removed") {
            let _ = mgr.remove(gid).await;
            // Until the download has stopped, its files can still get their final names
            let stopped = mgr.tell_status_detail(gid).await.ok();
            if let (Some(task), Some(stopped)) = (&mut task, stopped) {
                merge_stopped_task_detail(task, stopped);
            }
        }
        let _ = mgr.remove_download_result(gid).await;
        self.policies.evict_speed_history(gid);
        self.policies.clear_cloudflare_retried(gid);
        self.policies.clear_seeding_notified(gid);
        self.policies.clear_retry_state(gid);
        Ok(task.filter(|_| delete_files).map(plan_file_cleanup))
    }

    pub async fn batch_pause(&self, gids: &[String]) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let mut first_err: Option<String> = None;
        for gid in &running_last(gids, &mgr.tell_active(&["gid".into()]).await) {
            self.policies.mark_ui_pause(gid);
            if let Err(e) = mgr.pause(gid).await {
                first_err.get_or_insert(e);
            }
        }
        let _ = mgr.save_session().await;
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    pub async fn batch_resume(&self, gids: &[String]) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let mut first_err: Option<String> = None;
        for gid in gids {
            if let Err(e) = mgr.unpause(gid).await {
                first_err.get_or_insert(e);
            }
        }
        let _ = mgr.save_session().await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        match first_err {
            Some(e) => Err(e),
            None => Ok(()),
        }
    }

    pub async fn batch_remove(&self, gids: &[String], delete_files: bool) -> Result<(), String> {
        let outcome = self.batch_remove_detailed(gids, delete_files).await?;
        if let Some(err) = outcome.file_cleanup_error {
            return Err(err);
        }
        Ok(())
    }

    pub async fn batch_remove_detailed(
        &self,
        gids: &[String],
        delete_files: bool,
    ) -> Result<RemoveTaskOutcome, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let mut first_task_err: Option<String> = None;
        let mut cleanups = Vec::new();
        for gid in &running_last(gids, &mgr.tell_active(&["gid".into()]).await) {
            match self.remove_task_internal(gid, delete_files).await {
                Ok(cleanup) => cleanups.extend(cleanup),
                Err(e) => {
                    first_task_err.get_or_insert(e);
                }
            }
        }
        let _ = mgr.save_session().await;
        let file_cleanup_error = delete_task_files(mgr, gids, cleanups).await;
        self.policies.emit(CoreEvent::TaskListChanged);
        if let Some(e) = first_task_err {
            return Err(e);
        }
        Ok(RemoveTaskOutcome { file_cleanup_error })
    }

    pub async fn pause_all(&self) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        self.policies.mark_all_ui_pauses();
        let active = mgr.tell_active(&["gid".into()]).await;
        if let Some(arr) = active.as_array() {
            for t in arr {
                if let Some(gid) = t.get("gid").and_then(Value::as_str) {
                    self.policies.mark_ui_pause(gid);
                }
            }
        }
        mgr.pause_all().await;
        let _ = mgr.save_session().await;
        Ok(())
    }

    pub async fn unpause_all(&self) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.unpause_all().await;
        let _ = mgr.save_session().await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(())
    }

    pub async fn purge_download_result(&self) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        self.policies.clear_all_retries();
        mgr.purge_download_result().await;
        let _ = self.stats.clear().await;
        let _ = mgr.save_session().await;
        self.policies.emit(CoreEvent::TaskListChanged);
        Ok(())
    }

    pub async fn reorder_tasks(
        &self,
        gids: Vec<String>,
        target_gid: String,
        after: bool,
    ) -> Result<(), String> {
        if gids.is_empty() || target_gid.trim().is_empty() || gids.contains(&target_gid) {
            return Ok(());
        }
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.move_tasks(&gids, &target_gid, after).await?;
        let _ = mgr.save_session().await;
        self.policies.emit(CoreEvent::TaskListChanged);
        Ok(())
    }

    pub async fn set_task_schedule(&self, gid: &str, start_at: u64) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.set_task_schedule(gid, start_at).await?;
        let _ = mgr.save_session().await;
        self.policies.emit(CoreEvent::TaskListChanged);
        Ok(())
    }

    pub async fn start_task_now(&self, gid: &str) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.start_task_now(gid).await?;
        let _ = mgr.save_session().await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        self.policies.emit(CoreEvent::TaskListChanged);
        Ok(())
    }

    async fn scheduled_tasks(&self, keys: &[String]) -> Result<Vec<Value>, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        Ok(collect_paginated_tasks(|offset, num| {
            let mgr = &mgr;
            async move { mgr.tell_scheduled(offset as i64, num, keys).await }
        })
        .await)
    }

    pub async fn get_missed_schedules(&self) -> Result<Vec<Value>, String> {
        let now_secs = risuko_util::now_secs();
        let mut scheduled = self.scheduled_tasks(&[]).await?;
        scheduled.retain(|t| is_missed_schedule_task(t, now_secs));
        Ok(scheduled)
    }

    pub async fn scheduled_starts(&self) -> Result<Vec<u64>, String> {
        let keys = ["startAt", "scheduleMissed"].map(String::from);
        let scheduled = self.scheduled_tasks(&keys).await?;
        Ok(pending_starts(&scheduled, risuko_util::now_secs()))
    }

    pub async fn update_task(&self, gid: &str, patch: Value) -> Result<Value, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let parsed: TaskPatch = serde_json::from_value(patch).map_err(|e| e.to_string())?;
        let out = mgr.update_task(gid, parsed).await?;
        self.policies.emit(CoreEvent::TaskListChanged);
        serde_json::to_value(out).map_err(|e| e.to_string())
    }

    pub async fn get_task_option(&self, gid: &str) -> Result<Value, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.get_option(gid).await
    }

    pub async fn change_task_option(
        &self,
        gid: &str,
        options: Map<String, Value>,
    ) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.change_option(gid, options).await?;
        let _ = mgr.save_session().await;
        Ok(())
    }

    pub async fn inspect_torrent_source(&self, path: String) -> Result<TorrentSourceInfo, String> {
        torrent_ops::inspect_torrent_source(path).await
    }

    pub async fn create_torrent<F>(
        &self,
        id: String,
        req: CreateTorrentRequest,
        on_progress: F,
    ) -> Result<CreateTorrentResult, String>
    where
        F: Fn(CreateTorrentProgress) + Send + Sync + 'static,
    {
        self.torrent_create
            .create_torrent(id, req, on_progress)
            .await
    }

    pub fn cancel_create_torrent(&self, id: &str) {
        self.torrent_create.cancel(id);
    }

    pub async fn list_browsers(&self) -> Vec<crate::cookie_ops::BrowserInfo> {
        cookie_ops::available_browsers().await
    }

    pub async fn import_browser_cookies(
        &self,
        browser: &str,
        url: &str,
        persist: bool,
        user_agent: Option<String>,
    ) -> Result<ImportedCookies, String> {
        cookie_ops::import_browser_cookies(browser, url, persist, user_agent).await
    }

    pub async fn list_cookie_entries(&self) -> Result<Vec<CookieEntryView>, String> {
        cookie_ops::list_cookie_entries().await
    }

    pub async fn delete_cookie_entry(&self, host: &str) -> Result<bool, String> {
        cookie_ops::delete_cookie_entry(host).await
    }

    pub async fn clear_cookie_entries(&self) -> Result<(), String> {
        cookie_ops::clear_cookie_entries().await
    }

    pub async fn retry_with_cookies(
        &self,
        gid: &str,
        payload: RetryWithCookiesPayload,
    ) -> Result<(), String> {
        self.policies.mark_cloudflare_retried(gid);
        cookie_ops::retry_with_cookies(gid, payload).await
    }

    pub async fn capture_user_agent(&self) -> Result<String, String> {
        cookie_ops::capture_user_agent().await
    }

    pub fn skip_cloudflare_host(&self, host: &str) {
        self.policies.skip_cloudflare_host(host);
    }

    pub fn clear_cloudflare_retried(&self, gid: &str) {
        self.policies.clear_cloudflare_retried(gid);
    }

    pub async fn slsk_status(&self) -> Result<slsk_view::Status, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        slsk_view::decode(mgr.slsk_status().await)
    }

    pub async fn slsk_search(&self, query: &str) -> Result<Value, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.slsk_search(query, std::time::Duration::from_secs(8), 400)
            .await
    }

    pub async fn slsk_search_start(&self, query: &str) -> Result<u64, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.slsk_search_start(query).await
    }

    pub async fn slsk_search_poll(
        &self,
        id: u64,
        cursor: usize,
    ) -> Result<slsk_view::SearchPoll, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        slsk_view::decode(mgr.slsk_search_poll(id, cursor)?)
    }

    pub async fn slsk_search_stop(&self, id: u64, remove: bool) -> bool {
        match engine::get_manager().await {
            Some(mgr) => mgr.slsk_search_stop(id, remove),
            None => false,
        }
    }

    pub async fn slsk_download_files(
        &self,
        user: &str,
        files: Vec<(String, u64)>,
        folder: Option<&str>,
    ) -> Result<usize, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let gids = mgr
            .slsk_download_files(user, files, folder, Map::new())
            .await?;
        let _ = mgr.save_session().await;
        if !gids.is_empty() {
            self.policies.ensure_active_sampler(&self.runtime_handle());
        }
        Ok(gids.len())
    }

    pub async fn slsk_browse(
        &self,
        user: &str,
        request: u64,
    ) -> Result<Vec<engine::slsk::RemoteDir>, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.slsk_browse_dirs(user, request).await
    }

    pub async fn slsk_browse_stage(&self, user: &str) -> Option<engine::slsk::BrowseStage> {
        engine::get_manager().await?.slsk_browse_stage(user)
    }

    pub async fn slsk_cancel_browse(&self, user: &str, request: u64) {
        if let Some(mgr) = engine::get_manager().await {
            mgr.slsk_cancel_browse(user, request);
        }
    }

    pub async fn slsk_download(&self, user: &str, path: &str, size: u64) -> Result<String, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let uri = engine::slsk::SlskTarget {
            username: user.to_string(),
            path: path.to_string(),
            size: Some(size),
        }
        .to_uri();
        let gid = mgr
            .add_legacy_p2p_task(engine::task::TaskKind::Slsk, &uri, Map::new())
            .await?;
        let _ = mgr.save_session().await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(gid)
    }

    pub async fn slsk_download_folder(&self, user: &str, folder: &str) -> Result<usize, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let gids = mgr.slsk_download_folder(user, folder, Map::new()).await?;
        let _ = mgr.save_session().await;
        if !gids.is_empty() {
            self.policies.ensure_active_sampler(&self.runtime_handle());
        }
        Ok(gids.len())
    }

    pub async fn slsk_cancel_upload(&self, user: &str, path: &str) -> bool {
        match engine::get_manager().await {
            Some(mgr) => mgr.slsk_cancel_upload(user, path).await,
            None => false,
        }
    }

    pub async fn slsk_save_password(
        &self,
        password: &str,
    ) -> Result<slsk_ops::PasswordStore, String> {
        let config_dir = self.paths.config_dir.clone();
        let vault = self.vault.clone();
        let password = password.to_string();
        let saved = tokio::task::spawn_blocking(move || {
            slsk_ops::save_password(&config_dir, &vault, &password)
        })
        .await
        .map_err(|error| error.to_string())??;
        if let Some(mgr) = engine::get_manager().await {
            mgr.slsk_apply().await;
        }
        Ok(saved)
    }

    pub async fn slsk_forget_password(&self) -> Result<(), String> {
        let config_dir = self.paths.config_dir.clone();
        let vault = self.vault.clone();
        let cleared =
            tokio::task::spawn_blocking(move || slsk_ops::clear_password(&config_dir, &vault))
                .await
                .map_err(|error| error.to_string())
                .and_then(|res| res);
        if let Some(mgr) = engine::get_manager().await {
            mgr.slsk_disconnect().await;
        }
        cleared
    }

    pub fn slsk_clear_password(&self) -> Result<(), String> {
        slsk_ops::clear_password(&self.paths.config_dir, &self.vault)
    }

    pub fn slsk_has_password(&self) -> bool {
        slsk_ops::has_password(&self.paths.config_dir, &self.vault)
    }

    pub async fn slsk_has_password_async(&self) -> bool {
        let config_dir = self.paths.config_dir.clone();
        let vault = self.vault.clone();
        tokio::task::spawn_blocking(move || slsk_ops::has_password(&config_dir, &vault))
            .await
            .unwrap_or(false)
    }

    pub fn usenet_save_credentials(
        &self,
        profile_id: &str,
        username: Option<String>,
        password: Option<String>,
    ) -> Result<(), String> {
        usenet_ops::save_credentials(
            &self.paths.config_dir,
            &self.vault,
            profile_id,
            username,
            password,
        )
    }

    pub fn usenet_remove_credentials(&self, profile_id: &str) -> Result<(), String> {
        usenet_ops::remove_credentials(&self.paths.config_dir, &self.vault, profile_id)
    }

    pub fn usenet_has_credentials(&self, profile_id: &str) -> Result<bool, String> {
        usenet_ops::has_credentials(&self.paths.config_dir, &self.vault, profile_id)
    }

    pub async fn usenet_test_profile(
        &self,
        profile: UsenetProviderProfile,
        inline_credentials: Option<UsenetCredentials>,
    ) -> Result<String, String> {
        usenet_ops::test_profile(&self.config, &self.vault, profile, inline_credentials).await
    }

    pub async fn list_upload_sinks(&self) -> Vec<UploadSinkRecord> {
        self.upload_sinks.list_sinks().await
    }

    pub async fn add_upload_sink(
        &self,
        record: UploadSinkRecord,
        login_from: Option<String>,
    ) -> Result<UploadSinkRecord, String> {
        upload_ops::add_sink(&self.upload_sinks, &self.vault, record, login_from).await
    }

    pub async fn update_upload_sink(&self, record: UploadSinkRecord) -> Result<(), String> {
        upload_ops::update_sink(&self.upload_sinks, &self.vault, record).await
    }

    pub async fn remove_upload_sink(&self, id: &str) -> Result<(), String> {
        upload_ops::remove_sink(&self.upload_sinks, &self.vault, id).await
    }

    pub async fn test_upload_sink(&self, id: &str) -> Result<(), String> {
        self.upload_sinks.test_sink(id).await
    }

    pub async fn get_default_upload_sink(&self) -> Option<String> {
        self.upload_sinks.default_sink_id().await
    }

    pub async fn set_default_upload_sink(&self, id: Option<String>) -> Result<(), String> {
        self.upload_sinks.set_default_sink(id).await
    }

    pub async fn list_upload_rules(&self) -> Vec<UploadRule> {
        self.upload_sinks.list_rules().await
    }

    pub async fn add_upload_rule(&self, rule: UploadRule) -> Result<UploadRule, String> {
        upload_ops::add_rule(&self.upload_sinks, rule).await
    }

    pub async fn update_upload_rule(&self, rule: UploadRule) -> Result<(), String> {
        self.upload_sinks.update_rule(rule).await
    }

    pub async fn remove_upload_rule(&self, id: &str) -> Result<(), String> {
        self.upload_sinks.remove_rule(id).await
    }

    pub async fn list_upload_jobs(&self) -> Value {
        serde_json::to_value(self.upload_sinks.list_jobs().await).unwrap_or(json!([]))
    }

    pub async fn cancel_upload_job(&self, id: &str) -> Result<(), String> {
        self.upload_sinks.cancel_job(id).await
    }

    pub async fn clear_upload_history(&self) {
        self.upload_sinks.clear_history().await;
    }

    pub async fn get_download_stats(
        &self,
        query: DownloadStatsQuery,
    ) -> Result<DownloadStatsView, String> {
        self.policies.flush_stats().await;
        self.stats.query(query).await
    }

    pub async fn get_stats_timeline(
        &self,
        preset: crate::stats_timeline::StatsPreset,
    ) -> Result<crate::stats_timeline::StatsTimelineView, String> {
        self.policies.flush_stats().await;
        let now = chrono::Local::now();
        let query = crate::stats_timeline::query_for_preset_at(preset, now);
        let raw = self.stats.query(query).await?;
        Ok(crate::stats_timeline::build_stats_timeline_at(
            &raw, preset, now,
        ))
    }

    pub async fn run_health_checks(
        &self,
        categories: Option<&[String]>,
        slow_probes: bool,
        mut platform: HealthPlatformContext,
    ) -> Result<HealthReport, String> {
        let vault = self.vault.clone();
        platform.vault_enabled = tokio::task::spawn_blocking(move || vault.enabled())
            .await
            .unwrap_or(false);
        let (sys, usr) = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            (
                cfg.get_system_config().clone(),
                cfg.get_user_config().clone(),
            )
        };
        Ok(
            health::run_health_checks(&sys, &usr, &self.log_dir, categories, slow_probes, platform)
                .await,
        )
    }

    pub fn list_log_files(&self) -> Result<Vec<LogFileSummary>, String> {
        logging::list_log_files(&self.log_dir)
    }

    pub fn read_log_file(
        &self,
        name: &str,
        levels: Option<&[String]>,
        query: Option<&str>,
    ) -> Result<LogReadResult, String> {
        logging::read_log_file(&self.log_dir, name, levels, query)
    }

    pub fn auth_snapshot(&self) -> AuthStateSnapshot {
        self.auth.snapshot()
    }

    pub async fn fetch_server_config(&self) -> Result<ServerAuthConfig, String> {
        self.auth.fetch_server_config().await
    }

    pub async fn request_otp(&self, email: &str) -> Result<bool, String> {
        let locale = self.i18n().locale().to_string();
        self.auth.request_otp(email, &locale).await
    }

    pub async fn verify_otp(self: &Arc<Self>, email: &str, code: &str) -> Result<SyncUser, String> {
        let (token, user) = self.auth.verify_otp(email, code).await?;
        self.save_preference(json!({ "cloud-sync-token": token }), true)
            .await?;
        self.policies.emit(CoreEvent::AuthChanged);
        Ok(user)
    }

    pub fn github_oauth_url(&self) -> String {
        self.auth.github_oauth_url()
    }

    pub async fn complete_github_login(self: &Arc<Self>, code: &str) -> LinkLoginOutcome {
        let (outcome, token) = self.auth.complete_github_login(code).await;
        if let Some(tok) = token {
            let _ = self
                .save_preference(json!({ "cloud-sync-token": tok }), true)
                .await;
            self.policies.emit(CoreEvent::AuthChanged);
        }
        outcome
    }

    pub async fn logout(self: &Arc<Self>) -> Result<(), String> {
        self.reset_sync_state();
        self.auth.logout().await;
        self.save_preference(
            json!({
                "cloud-sync-token": Value::Null,
                "cloud-sync-category-timestamps": {},
                "cloud-sync-category-revs": {},
                "cloud-sync-dirty-keys": {},
                "cloud-sync-last-at": 0,
            }),
            true,
        )
        .await?;
        self.policies.emit(CoreEvent::AuthChanged);
        Ok(())
    }

    fn reset_sync_state(&self) {
        self.sync_generation.fetch_add(1, Ordering::SeqCst);
        self.sync_http.reset_stats_pacing();
        if let Ok(mut pending) = self.auto_sync_pending.lock() {
            pending.clear();
        }
        if let Ok(mut handle) = self.auto_sync_handle.lock() {
            if let Some(h) = handle.take() {
                h.abort();
            }
        }
        self.auto_sync_attempt.store(0, Ordering::Relaxed);
        if let Ok(mut m) = self.scrubbed_revs.lock() {
            m.clear();
        }
        if let Ok(mut s) = self.purged_retired.lock() {
            s.clear();
        }
    }

    fn is_cloud_sync_auto_pref(&self) -> bool {
        self.config
            .lock()
            .ok()
            .and_then(|c| {
                c.get_user_config()
                    .get("cloud-sync-auto")
                    .and_then(json_bool)
            })
            .unwrap_or(false)
    }

    pub fn is_auto_sync_enabled(&self) -> bool {
        self.is_cloud_sync_auto_pref() && self.auth.token().is_some()
    }

    fn mark_stats_changed_for_sync(self: &Arc<Self>) {
        if !self.is_auto_sync_enabled() {
            return;
        }
        if !self
            .selected_sync_categories()
            .iter()
            .any(|c| c == STATS_CATEGORY)
        {
            return;
        }
        if let Ok(mut cfg) = self.config.lock() {
            let mut timestamps =
                parse_u64_map(cfg.get_user_config().get("cloud-sync-category-timestamps"));
            let now_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            timestamps.insert(STATS_CATEGORY.to_string(), now_secs);
            let mut updates = Map::new();
            updates.insert(
                "cloud-sync-category-timestamps".into(),
                serde_json::to_value(timestamps).unwrap_or(json!({})),
            );
            let _ = cfg.set_user_config_map(&updates);
        }
        self.queue_auto_sync_category(STATS_CATEGORY.to_string());
    }

    fn schedule_auto_sync_for_keys(self: &Arc<Self>, keys: &[String]) {
        if !self.is_auto_sync_enabled() {
            return;
        }
        let selected = self.selected_sync_categories();
        for key in keys {
            for cat in categories_for_key(key) {
                if selected.iter().any(|s| s == &cat) {
                    self.queue_auto_sync_category(cat);
                }
            }
        }
    }

    fn queue_auto_sync_category(self: &Arc<Self>, category_id: String) {
        if let Ok(mut pending) = self.auto_sync_pending.lock() {
            pending.insert(category_id);
        }
        self.schedule_auto_sync_push(PUSH_DELAY_MS);
    }

    fn schedule_auto_sync_push(self: &Arc<Self>, mut delay_ms: u64) {
        let only_stats = self
            .auto_sync_pending
            .lock()
            .is_ok_and(|pending| pending.iter().all(|id| id == STATS_CATEGORY));
        if only_stats {
            delay_ms = delay_ms.max(self.sync_http.stats_push_wait().as_millis() as u64 + 1);
        }
        let this = Arc::clone(self);
        let handle = self.runtime().spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            if let Ok(mut guard) = this.auto_sync_handle.lock() {
                *guard = None;
            }
            if !this.is_auto_sync_enabled() {
                if let Ok(mut p) = this.auto_sync_pending.lock() {
                    p.clear();
                }
                this.auto_sync_attempt.store(0, Ordering::Relaxed);
                return;
            }
            let generation = this.sync_generation.load(Ordering::SeqCst);
            let hold_stats = !this.sync_http.stats_push_wait().is_zero();
            let categories: Vec<String> = this
                .auto_sync_pending
                .lock()
                .map(|mut pending| {
                    let mut due = std::mem::take(&mut *pending);
                    if hold_stats {
                        pending.extend(due.take(STATS_CATEGORY));
                    }
                    due.into_iter().collect()
                })
                .unwrap_or_default();
            if categories.is_empty() {
                this.push_what_is_still_pending();
                return;
            }
            let mut failed_retry = Vec::new();
            let mut sent = false;
            let active_token = this.auth.token();
            for cat_id in categories {
                if this.sync_generation.load(Ordering::SeqCst) != generation {
                    return;
                }
                match this.push_single_category(&cat_id, generation).await {
                    Ok(done) => sent |= done,
                    Err(err) => {
                        tracing::warn!("[sync] auto push {cat_id} failed: {err}");
                        this.reconcile_auth_expiry(active_token.as_deref());
                        if this.auth.token().is_some() {
                            failed_retry.push(cat_id);
                        }
                    }
                }
            }
            if this.sync_generation.load(Ordering::SeqCst) != generation {
                return;
            }
            if !failed_retry.is_empty() {
                if let Ok(mut pending) = this.auto_sync_pending.lock() {
                    for cat in failed_retry {
                        pending.insert(cat);
                    }
                }
                let attempt = this.auto_sync_attempt.fetch_add(1, Ordering::Relaxed) + 1;
                this.schedule_auto_sync_push(push_retry_delay_ms(attempt));
                return;
            }
            this.auto_sync_attempt.store(0, Ordering::Relaxed);
            this.push_what_is_still_pending();
            if !sent {
                return;
            }
            let now_ms = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis() as u64;
            if let Ok(mut cfg) = this.config.lock() {
                let mut m = Map::new();
                m.insert("cloud-sync-last-at".into(), Value::from(now_ms));
                let _ = cfg.set_user_config_map(&m);
            }
        });
        if let Ok(mut guard) = self.auto_sync_handle.lock() {
            if let Some(prev) = guard.replace(handle) {
                prev.abort();
            }
        }
    }

    fn push_what_is_still_pending(self: &Arc<Self>) {
        let is_done = self
            .auto_sync_pending
            .lock()
            .is_ok_and(|pending| pending.is_empty());
        if !is_done {
            self.schedule_auto_sync_push(PUSH_DELAY_MS);
        }
    }

    async fn push_single_category(
        self: &Arc<Self>,
        cat_id: &str,
        generation: u64,
    ) -> Result<bool, String> {
        if self.sync_generation.load(Ordering::SeqCst) != generation {
            return Err("Sync was reset".to_string());
        }
        if cat_id == STATS_CATEGORY {
            // Flushing here would record stats and queue this push again
            let (local_rev, synced_dirty) = self.read_category_sync_meta(STATS_CATEGORY)?;
            let base_rev = local_rev.unwrap_or(0);
            let Some((ts, rev)) = self
                .sync_http
                .push_stats(&self.auth, &self.stats, base_rev)
                .await?
            else {
                return Ok(false);
            };
            if self.sync_generation.load(Ordering::SeqCst) != generation {
                return Err("Sync was reset".to_string());
            }
            self.persist_category_sync_meta(STATS_CATEGORY, Some(ts), Some(rev), &synced_dirty)?;
            return Ok(true);
        }
        let (local_rev, dirty_vec, local_data) = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            let u = cfg.get_user_config();
            let rv = parse_u64_map(u.get("cloud-sync-category-revs"))
                .get(cat_id)
                .copied();
            let dk = parse_string_vec_map(u.get("cloud-sync-dirty-keys"))
                .get(cat_id)
                .cloned();
            let merged_cfg = cfg
                .get_merged_config()
                .as_object()
                .cloned()
                .unwrap_or_default();
            (rv, dk, pick_declared_keys(cat_id, &merged_cfg))
        };
        if local_data.is_empty() {
            return Ok(true);
        }
        let dirty_slice = dirty_vec.as_deref();
        let synced_dirty = dirty_slice.unwrap_or(&[]);
        let (ts, rev, merged_data) = self
            .sync_http
            .push_category(
                &self.auth,
                cat_id,
                without_sync_secrets(cat_id, &local_data),
                dirty_slice,
                local_rev.unwrap_or(0),
            )
            .await?;
        if self.sync_generation.load(Ordering::SeqCst) != generation {
            return Err("Sync was reset".to_string());
        }
        if let Some(merged_conflict) = merged_data {
            self.apply_synced_category(cat_id, &local_data, &merged_conflict, dirty_slice)
                .await?;
        }
        self.persist_category_sync_meta(cat_id, Some(ts), Some(rev), synced_dirty)?;
        Ok(true)
    }

    pub async fn sync_on_startup(self: &Arc<Self>) -> Result<(), String> {
        if !self.is_auto_sync_enabled() {
            return Ok(());
        }
        if let Err(err) = self.sync_now(false).await {
            tracing::warn!("[sync] sync_on_startup failed: {err}");
            return Err(err);
        }
        Ok(())
    }

    pub async fn sync_now(self: &Arc<Self>, force_restore: bool) -> Result<SyncReport, String> {
        if self.sync_in_progress.swap(true, Ordering::SeqCst) {
            return Err("Sync already in progress".to_string());
        }
        struct SyncGuard<'a>(&'a AtomicBool);
        impl Drop for SyncGuard<'_> {
            fn drop(&mut self) {
                self.0.store(false, Ordering::SeqCst);
            }
        }
        let _guard = SyncGuard(&self.sync_in_progress);
        let generation = self.sync_generation.load(Ordering::SeqCst);
        let assert_gen = || {
            if self.sync_generation.load(Ordering::SeqCst) != generation {
                Err("Sync was reset".to_string())
            } else {
                Ok(())
            }
        };

        let active_token = self.auth.token();
        let remote = match self.sync_http.fetch_remote(&self.auth).await {
            Ok(r) => r,
            Err(e) => {
                self.reconcile_auth_expiry(active_token.as_deref());
                return Err(e);
            }
        };
        assert_gen()?;
        let selected = self.selected_sync_categories();
        let mut pushed = Vec::new();
        let mut pulled = Vec::new();
        let mut merged = Vec::new();
        let mut to_scrub: Vec<(String, u64)> = Vec::new();
        let mut stats_error = None;

        for cat_id in selected {
            assert_gen()?;
            if cat_id == STATS_CATEGORY {
                self.policies.flush_stats().await;
                let remote_raw = remote
                    .settings
                    .get(STATS_CATEGORY)
                    .and_then(Value::as_object)
                    .cloned()
                    .unwrap_or_default();
                let remote_has_data = stats_has_data(&remote_raw);
                let (local_rev, synced_dirty) = self.read_category_sync_meta(STATS_CATEGORY)?;

                if force_restore {
                    if remote_has_data {
                        assert_gen()?;
                        if let Err(e) = self.stats.merge(Value::Object(remote_raw)).await {
                            stats_error = Some(e);
                            continue;
                        }
                        assert_gen()?;
                        self.persist_category_sync_meta(
                            STATS_CATEGORY,
                            remote.timestamps.get(STATS_CATEGORY).copied(),
                            remote.revs.get(STATS_CATEGORY).copied(),
                            &synced_dirty,
                        )?;
                        pulled.push(cat_id);
                    }
                    continue;
                }

                let mut changed = false;
                if remote_has_data {
                    assert_gen()?;
                    match self.stats.merge(Value::Object(remote_raw.clone())).await {
                        Ok(merged_changes) => changed = merged_changes,
                        Err(e) => {
                            stats_error = Some(e);
                            continue;
                        }
                    }
                }
                let shared = self
                    .stats
                    .with_store(|store| serde_json::to_value(shared_stats(store).ok()??).ok())
                    .await;
                let differs_from_remote = match &shared {
                    Some(Value::Object(shared)) => {
                        stats_has_data(shared) && (!remote_has_data || *shared != remote_raw)
                    }
                    _ => true,
                };

                let mut sent = None;
                if differs_from_remote {
                    assert_gen()?;
                    let base_rev = remote
                        .revs
                        .get(STATS_CATEGORY)
                        .copied()
                        .or(local_rev)
                        .unwrap_or(0);
                    match self
                        .sync_http
                        .push_stats(&self.auth, &self.stats, base_rev)
                        .await
                    {
                        Ok(Some(res)) => sent = Some(res),
                        Ok(None) => stats_error = Some("Payload too large".to_string()),
                        Err(e) => {
                            self.reconcile_auth_expiry(active_token.as_deref());
                            if self.auth.token().is_none() {
                                return Err(e);
                            }
                            stats_error = Some(e);
                        }
                    }
                }

                if let Some((ts, rev)) = sent {
                    assert_gen()?;
                    self.persist_category_sync_meta(
                        STATS_CATEGORY,
                        Some(ts),
                        Some(rev),
                        &synced_dirty,
                    )?;
                    if remote_has_data {
                        merged.push(cat_id);
                    } else {
                        pushed.push(cat_id);
                    }
                } else if remote_has_data
                    && (changed || remote.revs.get(STATS_CATEGORY).copied() != local_rev)
                {
                    assert_gen()?;
                    self.persist_category_sync_meta(
                        STATS_CATEGORY,
                        remote.timestamps.get(STATS_CATEGORY).copied(),
                        remote.revs.get(STATS_CATEGORY).copied(),
                        &synced_dirty,
                    )?;
                    pulled.push(cat_id);
                }
                continue;
            }

            let (local_ts, local_rev, dirty_vec, local_data) = {
                let cfg = self.config.lock().map_err(|e| e.to_string())?;
                let u = cfg.get_user_config();
                let ts = parse_u64_map(u.get("cloud-sync-category-timestamps"))
                    .get(&cat_id)
                    .copied();
                let rv = parse_u64_map(u.get("cloud-sync-category-revs"))
                    .get(&cat_id)
                    .copied();
                let dk = parse_string_vec_map(u.get("cloud-sync-dirty-keys"))
                    .get(&cat_id)
                    .cloned();
                let merged_cfg = cfg
                    .get_merged_config()
                    .as_object()
                    .cloned()
                    .unwrap_or_default();
                (ts, rv, dk, pick_declared_keys(&cat_id, &merged_cfg))
            };
            let dirty_slice = dirty_vec.as_deref();
            let synced_dirty = dirty_slice.unwrap_or(&[]);

            let remote_raw = remote
                .settings
                .get(&cat_id)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let remote_declared = sanitize_incoming_category(&cat_id, &remote_raw);
            let remote_rev = remote.revs.get(&cat_id).copied().unwrap_or(0);
            let already_scrubbed = self
                .scrubbed_revs
                .lock()
                .ok()
                .and_then(|m| m.get(&cat_id).copied())
                == Some(remote_rev);
            let needs_scrub = !remote_raw.is_empty()
                && !already_scrubbed
                && remote_needs_scrub(&cat_id, &remote_raw);

            let step = if force_restore {
                if !remote_declared.is_empty() {
                    SyncStep::Pull
                } else {
                    SyncStep::Skip
                }
            } else {
                plan_category_sync(
                    SyncSide {
                        has_data: !local_data.is_empty(),
                        timestamp: local_ts,
                        rev: local_rev,
                    },
                    SyncSide {
                        has_data: !remote_declared.is_empty(),
                        timestamp: remote.timestamps.get(&cat_id).copied(),
                        rev: remote.revs.get(&cat_id).copied(),
                    },
                    dirty_slice,
                )
            };

            if !force_restore && needs_scrub && matches!(step, SyncStep::Skip | SyncStep::Pull) {
                to_scrub.push((cat_id.clone(), remote_rev));
            }

            match step {
                SyncStep::Skip => {}
                SyncStep::Pull => {
                    assert_gen()?;
                    self.apply_synced_category(&cat_id, &local_data, &remote_declared, dirty_slice)
                        .await?;
                    assert_gen()?;
                    self.persist_category_sync_meta(
                        &cat_id,
                        remote.timestamps.get(&cat_id).copied(),
                        remote.revs.get(&cat_id).copied(),
                        synced_dirty,
                    )?;
                    pulled.push(cat_id);
                }
                SyncStep::Push => {
                    assert_gen()?;
                    let base_rev = remote_rev;
                    let (ts, rev, merged_data) = match self
                        .sync_http
                        .push_category(
                            &self.auth,
                            &cat_id,
                            without_sync_secrets(&cat_id, &local_data),
                            dirty_slice,
                            base_rev,
                        )
                        .await
                    {
                        Ok(res) => res,
                        Err(e) => {
                            self.reconcile_auth_expiry(active_token.as_deref());
                            return Err(e);
                        }
                    };
                    assert_gen()?;
                    if let Some(merged_conflict) = merged_data {
                        self.apply_synced_category(
                            &cat_id,
                            &local_data,
                            &merged_conflict,
                            dirty_slice,
                        )
                        .await?;
                    }
                    assert_gen()?;
                    self.persist_category_sync_meta(&cat_id, Some(ts), Some(rev), synced_dirty)?;
                    pushed.push(cat_id);
                }
                SyncStep::Merge => {
                    assert_gen()?;
                    let combined = crate::cloud_sync::merge_sync_conflict(
                        &cat_id,
                        &local_data,
                        &remote_declared,
                        dirty_slice,
                    );
                    self.apply_synced_category(&cat_id, &local_data, &combined, dirty_slice)
                        .await?;
                    assert_gen()?;
                    let base_rev = remote_rev;
                    let (ts, rev, merged_data) = match self
                        .sync_http
                        .push_category(
                            &self.auth,
                            &cat_id,
                            without_sync_secrets(&cat_id, &combined),
                            dirty_slice,
                            base_rev,
                        )
                        .await
                    {
                        Ok(res) => res,
                        Err(e) => {
                            self.reconcile_auth_expiry(active_token.as_deref());
                            return Err(e);
                        }
                    };
                    assert_gen()?;
                    if let Some(merged_conflict) = merged_data {
                        self.apply_synced_category(
                            &cat_id,
                            &local_data,
                            &merged_conflict,
                            dirty_slice,
                        )
                        .await?;
                    }
                    assert_gen()?;
                    self.persist_category_sync_meta(&cat_id, Some(ts), Some(rev), synced_dirty)?;
                    merged.push(cat_id);
                }
            }
        }

        if !force_restore {
            for (cat_id, _rev) in to_scrub {
                assert_gen()?;
                if self.push_single_category(&cat_id, generation).await.is_ok() {
                    if let Ok((Some(new_rev), _)) = self.read_category_sync_meta(&cat_id) {
                        if let Ok(mut map) = self.scrubbed_revs.lock() {
                            map.insert(cat_id, new_rev);
                        }
                    }
                }
            }

            for retired_id in &SYNC_REGISTRY.retired_sync_categories {
                let has_stale = remote
                    .settings
                    .get(retired_id)
                    .and_then(Value::as_object)
                    .is_some_and(|m| !m.is_empty());
                if !has_stale {
                    continue;
                }
                let newly_marked = self
                    .purged_retired
                    .lock()
                    .map(|mut s| s.insert(retired_id.clone()))
                    .unwrap_or(false);
                if !newly_marked {
                    continue;
                }
                assert_gen()?;
                let base_rev = remote.revs.get(retired_id).copied().unwrap_or(0);
                if let Err(err) = self
                    .sync_http
                    .purge_retired_category(&self.auth, retired_id, base_rev)
                    .await
                {
                    tracing::warn!("[sync] purge retired category {retired_id} failed: {err}");
                }
            }
        }

        assert_gen()?;
        if let Some(e) = stats_error {
            return Err(e);
        }
        let last_sync_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        {
            let mut cfg = self.config.lock().map_err(|e| e.to_string())?;
            let mut m = Map::new();
            m.insert("cloud-sync-last-at".into(), Value::from(last_sync_at));
            cfg.set_user_config_map(&m)?;
        }

        Ok(SyncReport {
            pushed,
            pulled,
            merged,
            last_sync_at,
        })
    }

    fn reconcile_auth_expiry(&self, expected_token: Option<&str>) {
        if let Some(tok) = expected_token {
            if self.auth.token().is_none() {
                clear_persisted_token_if_matches(&self.config, &self.policies, tok);
            }
        }
    }

    fn read_category_sync_meta(&self, cat_id: &str) -> Result<(Option<u64>, Vec<String>), String> {
        let cfg = self.config.lock().map_err(|e| e.to_string())?;
        let u = cfg.get_user_config();
        let rev = parse_u64_map(u.get("cloud-sync-category-revs"))
            .get(cat_id)
            .copied();
        let dirty = parse_string_vec_map(u.get("cloud-sync-dirty-keys"))
            .remove(cat_id)
            .unwrap_or_default();
        Ok((rev, dirty))
    }

    fn persist_category_sync_meta(
        &self,
        cat_id: &str,
        ts: Option<u64>,
        rev: Option<u64>,
        synced_dirty_keys: &[String],
    ) -> Result<(), String> {
        let mut cfg = self.config.lock().map_err(|e| e.to_string())?;
        let u = cfg.get_user_config();
        let mut timestamps = parse_u64_map(u.get("cloud-sync-category-timestamps"));
        let mut revs = parse_u64_map(u.get("cloud-sync-category-revs"));
        let mut dirty_map = parse_string_vec_map(u.get("cloud-sync-dirty-keys"));

        let entry = dirty_map.entry(cat_id.to_string()).or_default();
        entry.retain(|k| !synced_dirty_keys.iter().any(|sk| sk == k));
        let still_dirty = !entry.is_empty();

        if let Some(t) = ts {
            if still_dirty {
                let cur = timestamps.get(cat_id).copied().unwrap_or(0);
                timestamps.insert(cat_id.to_string(), cur.max(t));
            } else {
                timestamps.insert(cat_id.to_string(), t);
            }
        }
        if let Some(r) = rev {
            revs.insert(cat_id.to_string(), r);
        }

        let mut updates = Map::new();
        updates.insert(
            "cloud-sync-category-timestamps".into(),
            serde_json::to_value(timestamps).unwrap_or(json!({})),
        );
        updates.insert(
            "cloud-sync-category-revs".into(),
            serde_json::to_value(revs).unwrap_or(json!({})),
        );
        updates.insert(
            "cloud-sync-dirty-keys".into(),
            serde_json::to_value(dirty_map).unwrap_or(json!({})),
        );
        cfg.set_user_config_map(&updates)
    }

    async fn apply_synced_category(
        self: &Arc<Self>,
        cat_id: &str,
        local_data: &Map<String, Value>,
        incoming: &Map<String, Value>,
        dirty_keys: Option<&[String]>,
    ) -> Result<(), String> {
        if cat_id == STATS_CATEGORY {
            self.stats
                .merge(Value::Object(incoming.clone()))
                .await
                .map_err(|e| e.to_string())?;
            return Ok(());
        }
        let filtered = sanitize_incoming_category(cat_id, incoming);
        let mut to_save = if matches!(cat_id, "network" | "engine" | "tracker") {
            keep_local_sync_secrets(cat_id, local_data, &filtered)
        } else {
            filtered
        };
        if cat_id == "usenet" {
            to_save = merge_usenet_category_for_apply(local_data, &to_save, dirty_keys);
        }
        if to_save.is_empty() {
            return Ok(());
        }
        self.save_preference(Value::Object(to_save), true).await?;
        Ok(())
    }

    fn selected_sync_categories(&self) -> Vec<String> {
        let valid: std::collections::HashSet<String> =
            all_sync_category_ids().into_iter().collect();
        self.config
            .lock()
            .ok()
            .and_then(|c| {
                c.get_user_config()
                    .get("cloud-sync-categories")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .filter(|id| valid.contains(*id))
                            .map(str::to_string)
                            .collect::<Vec<_>>()
                    })
            })
            .unwrap_or_default()
    }

    pub fn share_list(&self) -> Vec<ShareTransfer> {
        self.share.list_transfers()
    }

    pub async fn share_start_send(&self, paths: Vec<PathBuf>) -> Result<ShareTransfer, String> {
        let announce = || self.policies.emit(CoreEvent::ShareUpdated);
        let res = self.share.start_send(&self.auth, paths, announce).await;
        self.policies.emit(CoreEvent::ShareUpdated);
        res
    }

    pub async fn share_lookup_code(&self, input: &str) -> Result<ResolvedShareSession, String> {
        self.share.resolve_by_code(&self.auth, input).await
    }

    pub async fn share_resolve_id(&self, share_id: &str) -> Result<ResolvedShareSession, String> {
        self.share.resolve_by_id(&self.auth, share_id).await
    }

    pub async fn share_start_receive(
        &self,
        session: ResolvedShareSession,
        dest_dir: PathBuf,
    ) -> Result<ShareTransfer, String> {
        let res = self
            .share
            .start_receive(&self.auth, session, dest_dir)
            .await;
        self.policies.emit(CoreEvent::ShareUpdated);
        res
    }

    pub async fn share_cancel(&self, id: &str) -> Result<(), String> {
        let res = self.share.cancel(&self.auth, id).await;
        self.policies.emit(CoreEvent::ShareUpdated);
        res
    }

    pub fn share_cancel_pending_receive(&self, share_id: &str) {
        self.share.cancel_pending_receive(share_id);
        self.policies.emit(CoreEvent::ShareUpdated);
    }

    pub fn share_remove(&self, id: &str) {
        self.share.cancel_in_runtime(self.runtime().handle(), id);
        self.share.remove_transfer(id);
        self.policies.emit(CoreEvent::ShareUpdated);
    }

    pub async fn is_completion_script_approved(&self, command: &str, args: &str) -> bool {
        let pair = ScriptPair::new(command, args);
        !pair.command.is_empty()
            && !pair.too_long()
            && self.approvals.is_approved_async(&pair).await
    }

    pub fn approve_completion_script(&self, command: &str, args: &str) -> Result<(), String> {
        self.approvals.approve(&ScriptPair::new(command, args))
    }

    pub async fn approve_and_run_completion_script(
        &self,
        command: &str,
        args: &str,
    ) -> Result<(), String> {
        let pair = ScriptPair::new(command, args);
        self.approvals.approve(&pair)?;
        self.policies.run_pending_scripts_for_pair(&pair).await;
        Ok(())
    }

    pub fn decline_completion_script(&self, command: &str, args: &str) {
        let pair = ScriptPair::new(command, args);
        self.approvals.decline(&pair);
        self.policies.discard_pending_scripts_for_pair(&pair);
    }

    pub async fn test_completion_script(
        &self,
        command: &str,
        args: &str,
        timeout_ms: Option<u64>,
    ) -> ScriptRunResult {
        let pair = ScriptPair::new(command, args);
        if pair.command.is_empty() {
            return ScriptRunResult {
                success: false,
                exit_code: None,
                stdout: String::new(),
                stderr: "command is empty".to_string(),
                duration_ms: 0,
                timed_out: false,
                message: Some("command is empty".to_string()),
            };
        }
        if pair.too_long() || !self.approvals.is_approved_async(&pair).await {
            return ScriptRunResult {
                success: false,
                exit_code: None,
                stdout: String::new(),
                stderr: "Completion script is not approved".to_string(),
                duration_ms: 0,
                timed_out: false,
                message: Some("Completion script is not approved".to_string()),
            };
        }
        run_script(
            &pair.command,
            &pair.args,
            "/tmp/risuko-test-file",
            "0000000000000000000000000000000000000000",
            "complete",
            timeout_ms,
        )
        .await
    }
}

tokio::task_local! {
    static ADD_BATCH: ();
}

async fn save_after_add(mgr: &engine::manager::TaskManager) {
    if ADD_BATCH.try_with(|()| ()).is_err() {
        let _ = mgr.save_session().await;
    }
}

struct CleanupTarget {
    path: String,
    final_name: FinalName,
}

enum FinalName {
    Own,
    OwnIfAsLong(u64),
    NotOwn,
}

impl CleanupTarget {
    fn owns_final_name(&self) -> bool {
        match self.final_name {
            FinalName::Own => true,
            FinalName::OwnIfAsLong(length) => {
                std::fs::metadata(&self.path).is_ok_and(|file| file.len() == length)
            }
            FinalName::NotOwn => false,
        }
    }
}

struct FileCleanup {
    replaces_files: bool,
    created_at: u64,
    info_hash: Option<String>,
    sidecars: Vec<PathBuf>,
    targets: Vec<CleanupTarget>,
    usenet_files: Vec<PathBuf>,
    root_folder: Option<String>,
    empty_subdirs: Vec<PathBuf>,
}

fn has_all_bytes(file: &Value) -> bool {
    let length = parse_u64(file.get("length"));
    length > 0 && parse_u64(file.get("completedLength")) >= length
}

fn merge_stopped_task_detail(task: &mut Value, mut stopped: Value) {
    for key in ["files", "completedLength"] {
        task[key] = stopped[key].take();
    }
    for key in ["seeder", "completedBeforeRemove", "btFilesInitialized"] {
        if stopped.get(key).and_then(json_bool) == Some(true) {
            task[key] = Value::Bool(true);
        }
    }
}

fn plan_file_cleanup(t: Value) -> FileCleanup {
    let is_torrent = t.get("bittorrent").is_some_and(|v| !v.is_null());
    let is_seeder = t.get("seeder").and_then(json_bool) == Some(true);
    let status = t.get("status").and_then(Value::as_str).unwrap_or("");
    let kind = t.get("kind").and_then(Value::as_str).unwrap_or("");
    let completed_before_remove = t.get("completedBeforeRemove").and_then(json_bool) == Some(true);
    let bt_files_initialized = t
        .get("btFilesInitialized")
        .and_then(json_bool)
        .unwrap_or(true);
    let seed_in_place = t.get("seedInPlace").and_then(json_bool).unwrap_or(false);
    let bt_uninitialized = (is_torrent || kind == "torrent") && !bt_files_initialized;
    let finished = status == "complete" || is_seeder || completed_before_remove;
    let has_begun = parse_u64(t.get("completedLength")) > 0;
    // Most kinds take the final name only when they finish, so until then that file is not theirs
    let final_name = |file: &Value| match kind {
        _ if bt_uninitialized => FinalName::NotOwn,
        _ if finished || is_torrent => FinalName::Own,
        "torrent" => FinalName::Own,
        "media" if has_begun => FinalName::Own,
        "usenet" if has_all_bytes(file) => FinalName::Own,
        // A list of v2.1.0 can name a file of the user that was there before
        "metalink" if has_all_bytes(file) => FinalName::OwnIfAsLong(parse_u64(file.get("length"))),
        _ => FinalName::NotOwn,
    };
    let dir = t
        .get("dir")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let bt_info = t.get("bittorrent").and_then(|b| b.get("info"));
    let bt_folder_name = bt_info
        .and_then(|i| {
            i.get("dirName")
                .or_else(|| i.get("name"))
                .and_then(Value::as_str)
        })
        .unwrap_or_default()
        .trim();
    let all_file_paths: Vec<String> = t
        .get("files")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|f| f.get("path").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let root_folder = if is_torrent
        && bt_files_initialized
        && !bt_folder_name.is_empty()
        && all_file_paths.len() > 1
    {
        torrent_trash_targets(dir, bt_folder_name, &all_file_paths).folder
    } else {
        None
    };
    let paths = trash_targets_for_task(&t);
    let empty_subdirs = if !bt_uninitialized && (is_torrent || paths.len() > 1) {
        empty_subdirs_for_task(&t)
    } else {
        Vec::new()
    };
    let mut final_names: HashMap<&str, FinalName> = t
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|file| {
            let path = file.get("path").and_then(Value::as_str)?;
            Some((path.trim(), final_name(file)))
        })
        .collect();
    let usenet_files: Vec<PathBuf> = if kind == "usenet" {
        paths.iter().map(PathBuf::from).collect()
    } else {
        Vec::new()
    };
    let usenet_parts = usenet_files.iter().map(|path| CleanupTarget {
        path: engine::usenet_partial_path(path)
            .to_string_lossy()
            .into_owned(),
        final_name: FinalName::NotOwn,
    });
    let targets = paths
        .iter()
        .map(|path| CleanupTarget {
            path: path.clone(),
            final_name: (final_names.remove(path.as_str())).unwrap_or(FinalName::NotOwn),
        })
        .chain(usenet_parts)
        .collect();
    FileCleanup {
        // yt-dlp, Usenet, and seed-in-place torrents reuse files that are already there
        replaces_files: finished
            && !seed_in_place
            && !bt_uninitialized
            && !matches!(kind, "media" | "usenet"),
        created_at: parse_u64(t.get("createdAt")),
        info_hash: t
            .get("infoHash")
            .and_then(Value::as_str)
            .map(str::to_string),
        sidecars: torrent_ops::torrent_sidecar_candidates(&t),
        targets,
        usenet_files,
        root_folder,
        empty_subdirs,
    }
}

async fn delete_task_files(
    mgr: Arc<engine::manager::TaskManager>,
    gids: &[String],
    cleanups: Vec<FileCleanup>,
) -> Option<String> {
    if cleanups.is_empty() {
        return None;
    }
    let deleted = engine::DeletedTasks {
        gids: gids.to_vec(),
        downloads: cleanups
            .iter()
            .map(|c| engine::DeletedDownload {
                replaces_files: c.replaces_files,
                created_at: c.created_at,
                info_hash: c.info_hash.clone(),
                paths: (c.targets.iter().map(|target| &target.path))
                    .chain(&c.root_folder)
                    .cloned()
                    .collect(),
            })
            .collect(),
    };
    let rt = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let others = || rt.block_on(mgr.paths_still_used(&deleted));
        trash_deleted_files(others, &cleanups, torrent_ops::remove_paths)
    })
    .await
    .unwrap_or_else(|err| Some(err.to_string()))
}

fn trash_deleted_files(
    others: impl Fn() -> engine::UsedPaths,
    cleanups: &[FileCleanup],
    mut remove: impl FnMut(&[PathBuf]) -> Result<(), String>,
) -> Option<String> {
    let latest = RefCell::new(None);
    let claims = |check: fn(&engine::PathClaims, &Path) -> bool, path: &Path| {
        let mut latest = latest.borrow_mut();
        check(
            latest.get_or_insert_with(|| engine::PathClaims::new(others())),
            path,
        )
    };
    let mut remove = |paths: &[PathBuf]| {
        let removed = remove(paths);
        // A task added in the meantime may use the paths that are next
        latest.take();
        removed
    };
    let in_use =
        |path: &Path| engine::is_part_claimed(path) || claims(engine::PathClaims::claims, path);
    let shared = |target: &CleanupTarget| {
        let clean = torrent_ops::strip_temp_download_suffix(&target.path)
            .unwrap_or_else(|| target.path.clone());
        in_use(Path::new(&format!("{clean}{TEMP_DOWNLOAD_SUFFIX}"))) || in_use(Path::new(&clean))
    };
    let folders: Vec<(usize, &str)> = cleanups
        .iter()
        .enumerate()
        .filter_map(|(index, cleanup)| Some((index, cleanup.root_folder.as_deref()?)))
        .filter(|&(index, _)| !cleanups[index].targets.iter().any(shared))
        .collect();

    let mut folder_trashed = vec![false; cleanups.len()];
    let targets: Vec<&str> = folders.iter().map(|&(_, folder)| folder).collect();
    let results = torrent_ops::trash_exact_paths(
        &targets,
        |folder| {
            engine::is_part_claimed_within(folder)
                || claims(engine::PathClaims::claims_within, folder)
        },
        &mut remove,
    );
    for (&(index, _), result) in folders.iter().zip(results) {
        match result {
            Ok(trashed) => folder_trashed[index] = trashed,
            Err(e) => {
                tracing::warn!("trash torrent folder failed, falling back to files: {e}");
            }
        }
    }

    let by_file = || {
        cleanups
            .iter()
            .zip(&folder_trashed)
            .filter(|(_, trashed)| !**trashed)
            .map(|(cleanup, _)| cleanup)
    };
    let targets: Vec<_> = by_file()
        .flat_map(|c| &c.targets)
        .map(|target| (target.path.as_str(), target.owns_final_name()))
        .collect();
    let first_err = torrent_ops::trash_task_files(&targets, in_use, &mut remove)
        .into_iter()
        .find_map(Result::err);
    for file in cleanups.iter().flat_map(|c| &c.usenet_files) {
        if !file.exists() && !engine::usenet_partial_path(file).exists() {
            let _ = std::fs::remove_file(engine::usenet_resume_path(file));
        }
    }
    for cleanup in by_file() {
        torrent_ops::prune_empty_dirs(&cleanup.empty_subdirs);
    }
    let sidecars: Vec<_> = cleanups.iter().flat_map(|c| c.sidecars.clone()).collect();
    torrent_ops::trash_torrent_sidecars(&sidecars, remove);
    first_err
}

pub(crate) fn into_array(value: Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items,
        _ => Vec::new(),
    }
}

fn arrange_task_view(
    view: TaskViewFilter,
    active: Vec<Value>,
    waiting: Vec<Value>,
    scheduled: Vec<Value>,
    stopped: Vec<Value>,
) -> (TaskCounts, Vec<Value>) {
    let has_status =
        |task: &Value, status: &str| task.get("status").and_then(Value::as_str) == Some(status);
    let completed = stopped.iter().filter(|t| has_status(t, "complete")).count();
    let now_secs = risuko_util::now_secs();
    let counts = TaskCounts {
        all: active.len() + waiting.len() + scheduled.len() + stopped.len(),
        active: active.len(),
        waiting: waiting.len(),
        paused: waiting.iter().filter(|t| has_status(t, "paused")).count(),
        scheduled: scheduled.len(),
        missed: scheduled
            .iter()
            .filter(|t| is_missed_schedule_task(t, now_secs))
            .count(),
        completed,
        stopped: stopped.len() - completed,
        checking: active.iter().filter(|t| is_checking_files(t)).count(),
    };
    let tasks = match view {
        TaskViewFilter::All => {
            let mut all = active;
            all.reserve(counts.all - all.len());
            all.extend(waiting);
            all.extend(scheduled);
            all.extend(stopped);
            all
        }
        TaskViewFilter::Active => active,
        TaskViewFilter::Waiting => waiting,
        TaskViewFilter::Scheduled => scheduled,
        TaskViewFilter::Completed => stopped
            .into_iter()
            .filter(|t| has_status(t, "complete"))
            .collect(),
        TaskViewFilter::Stopped => stopped
            .into_iter()
            .filter(|t| !has_status(t, "complete"))
            .collect(),
    };
    (counts, tasks)
}

// A slot freed by a running task would start a queued one that is next in the same batch
fn running_last(gids: &[String], active: &Value) -> Vec<String> {
    let running: HashSet<&str> = active
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|task| task.get("gid").and_then(Value::as_str))
        .collect();
    let mut ordered = gids.to_vec();
    ordered.sort_by_key(|gid| running.contains(gid.as_str()));
    ordered
}

async fn collect_paginated_tasks<F, Fut>(mut fetch_page: F) -> Vec<Value>
where
    F: FnMut(usize, usize) -> Fut,
    Fut: std::future::Future<Output = Value>,
{
    let mut out = Vec::new();
    let mut offset = 0usize;
    while offset < MAX_TASK_SCAN {
        let limit = TASK_PAGE_SIZE.min(MAX_TASK_SCAN - offset);
        let page = into_array(fetch_page(offset, limit).await);
        let len = page.len();
        out.extend(page);
        if len < limit {
            break;
        }
        offset += len;
    }
    out
}

async fn read_validated_task_file(
    path: &str,
    allowed_exts: &[&str],
    max_bytes: u64,
    label: &str,
) -> Result<Vec<u8>, String> {
    let ext = Path::new(path)
        .extension()
        .and_then(|s| s.to_str())
        .map(str::to_ascii_lowercase)
        .unwrap_or_default();
    if !allowed_exts.iter().any(|e| *e == ext) {
        return Err(format!("Unsupported {label} file extension"));
    }
    let meta = tokio::fs::metadata(path)
        .await
        .map_err(|e| format!("Failed to inspect {label} file: {e}"))?;
    if !meta.is_file() {
        return Err(format!("Path is not a {label} file"));
    }
    if meta.len() == 0 {
        return Err(format!("{label} file is empty"));
    }
    if meta.len() > max_bytes {
        return Err(format!("{label} file exceeds size limit"));
    }
    tokio::fs::read(path)
        .await
        .map_err(|e| format!("Failed to read {label} file: {e}"))
}

fn nzb_source_name_from_url(uri: &str) -> Option<String> {
    let parsed = risuko_http::Url::parse(uri).ok()?;
    let seg = parsed.path_segments()?.rfind(|s| !s.is_empty())?;
    let decoded = percent_encoding::percent_decode_str(seg)
        .decode_utf8_lossy()
        .trim()
        .to_string();
    if decoded.is_empty() {
        None
    } else {
        Some(decoded)
    }
}

fn infer_out_from_uri(uri: &str) -> String {
    let raw = uri.trim();
    if raw.is_empty() {
        return String::new();
    }
    let without_hash = raw.split('#').next().unwrap_or(raw);
    let without_query = without_hash.split('?').next().unwrap_or(without_hash);
    let candidate = without_query.rsplit('/').next().unwrap_or("").trim();
    let decoded = percent_encoding::percent_decode_str(candidate)
        .decode_utf8_lossy()
        .trim()
        .to_string();
    if decoded.is_empty()
        || !decoded.contains('.')
        || decoded.contains('/')
        || decoded.contains('\\')
        || decoded.starts_with('.')
        || decoded.ends_with('.')
    {
        let mut hasher = Sha256::new();
        hasher.update(raw.as_bytes());
        let digest = hasher.finalize();
        let hex: String = digest.iter().take(4).map(|b| format!("{b:02x}")).collect();
        return format!("download-{hex}");
    }
    decoded
}

fn append_part_suffix(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.to_ascii_lowercase().ends_with(TEMP_DOWNLOAD_SUFFIX) {
        trimmed.to_string()
    } else {
        format!("{trimmed}{TEMP_DOWNLOAD_SUFFIX}")
    }
}

fn parse_u64_map(val: Option<&Value>) -> HashMap<String, u64> {
    let mut out = HashMap::new();
    if let Some(obj) = val.and_then(Value::as_object) {
        for (k, v) in obj {
            if let Some(n) = v.as_u64() {
                out.insert(k.clone(), n);
            }
        }
    }
    out
}

fn parse_string_vec_map(val: Option<&Value>) -> HashMap<String, Vec<String>> {
    let mut out = HashMap::new();
    if let Some(obj) = val.and_then(Value::as_object) {
        for (k, v) in obj {
            if let Some(arr) = v.as_array() {
                out.insert(
                    k.clone(),
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect(),
                );
            }
        }
    }
    out
}

fn clear_persisted_token_if_matches(
    config: &Mutex<ConfigManager>,
    policies: &RuntimePolicies,
    expected_token: &str,
) {
    if let Ok(mut cfg) = config.lock() {
        let matches = cfg
            .get_user_config()
            .get("cloud-sync-token")
            .and_then(Value::as_str)
            == Some(expected_token);
        if matches {
            let mut m = Map::new();
            m.insert("cloud-sync-token".into(), Value::Null);
            let _ = cfg.set_user_config_map(&m);
        }
    }
    policies.emit(CoreEvent::AuthChanged);
}

// Undoing a failed save must not reopen RPC access the user just closed
fn keep_websites_out(
    mut previous: Map<String, Value>,
    current: &Map<String, Value>,
) -> Map<String, Value> {
    let open = |system: &Map<String, Value>| {
        let secret = system.get("rpc-secret").and_then(Value::as_str);
        let allowed = system.get(ALLOW_ORIGIN_ALL_KEY).and_then(json_bool);
        allowed.unwrap_or(false) && secret.unwrap_or("").is_empty()
    };
    if open(&previous) && !open(current) {
        previous.insert(ALLOW_ORIGIN_ALL_KEY.into(), json!(false));
    }
    previous
}

fn config_values_equal(a: Option<&Value>, b: Option<&Value>) -> bool {
    if a == b {
        return true;
    }
    match (a, b) {
        (None, Some(Value::Object(m))) | (Some(Value::Object(m)), None) if m.is_empty() => true,
        (Some(va), Some(vb)) => {
            let parse_i64 = |v: &Value| {
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
            };
            if let (Some(na), Some(nb)) = (parse_i64(va), parse_i64(vb)) {
                return na == nb;
            }
            let parse_u64 = |v: &Value| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            };
            if let (Some(na), Some(nb)) = (parse_u64(va), parse_u64(vb)) {
                return na == nb;
            }
            let parse_bool = |v: &Value| risuko_engine::engine::options::json_bool(v);
            if let (Some(ba), Some(bb)) = (parse_bool(va), parse_bool(vb)) {
                return ba == bb;
            }
            va == vb
        }
        _ => false,
    }
}

async fn merge_global_and_task_opts(
    mgr: &engine::manager::TaskManager,
    opts: &Map<String, Value>,
) -> Map<String, Value> {
    let mut merged = mgr
        .get_global_option()
        .await
        .as_object()
        .cloned()
        .unwrap_or_default();
    for (k, v) in opts {
        merged.insert(k.clone(), v.clone());
    }
    merged
}

fn is_missed_schedule_task(task: &Value, now_secs: u64) -> bool {
    if let Some(flag) = task.get("scheduleMissed").and_then(Value::as_bool) {
        return flag;
    }
    let start = parse_u64(task.get("scheduledAt").or_else(|| task.get("startAt")));
    start > 0 && now_secs.saturating_sub(start) > 300
}

fn pending_starts(tasks: &[Value], now_secs: u64) -> Vec<u64> {
    let mut starts: Vec<u64> = tasks
        .iter()
        .filter(|t| !is_missed_schedule_task(t, now_secs))
        .map(|t| parse_u64(t.get("startAt")))
        .filter(|&start| start > 0)
        .collect();
    starts.sort_unstable();
    starts
}

fn infer_magnet_name(
    magnet_uri: &str,
    files: &[engine::torrent::TorrentFileInfo],
) -> Option<String> {
    if files.len() == 1 {
        let p = files[0].path.trim();
        if !p.is_empty() && !p.contains(['/', '\\']) {
            return Some(p.to_string());
        }
    }
    if let Some(dn) = risuko_bt::Magnet::parse(magnet_uri)
        .ok()
        .and_then(|m| m.display_name)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
    {
        return Some(dn);
    }
    if !files.is_empty() {
        let first_root = files[0]
            .path
            .split(['/', '\\'])
            .next()
            .map(str::trim)
            .filter(|s| !s.is_empty());
        if let Some(root) = first_root {
            if files.len() == 1
                || files.iter().all(|f| {
                    f.path.contains(['/', '\\'])
                        && f.path.split(['/', '\\']).next().map(str::trim) == Some(root)
                })
            {
                return Some(root.to_string());
            }
        }
    }
    files
        .first()
        .and_then(|f| Path::new(&f.path).file_name())
        .map(|n| n.to_string_lossy().into_owned())
        .filter(|s| !s.trim().is_empty())
}

fn stats_has_data(obj: &Map<String, Value>) -> bool {
    let non_empty = |key: &str| {
        obj.get(key)
            .and_then(Value::as_object)
            .is_some_and(|m| !m.is_empty())
    };
    non_empty("monthly") || non_empty("speed") || non_empty("baselines")
}

fn diff_usenet_profile_ids(prev: Option<&Value>, next: Option<&Value>) -> Vec<String> {
    fn collect(val: Option<&Value>) -> HashMap<&str, &Value> {
        let mut map = HashMap::new();
        if let Some(arr) = val.and_then(Value::as_array) {
            for item in arr {
                if let Some(id) = item
                    .get("id")
                    .and_then(Value::as_str)
                    .filter(|s| !s.is_empty())
                {
                    map.insert(id, item);
                }
            }
        }
        map
    }
    let prev_map = collect(prev);
    let next_map = collect(next);
    let mut ids = BTreeSet::new();
    for (id, next_val) in &next_map {
        if prev_map.get(id) != Some(next_val) {
            ids.insert((*id).to_string());
        }
    }
    for id in prev_map.keys() {
        if !next_map.contains_key(id) {
            ids.insert((*id).to_string());
        }
    }
    ids.into_iter().collect()
}

fn mark_dirty_keys(
    user_updates: &mut Map<String, Value>,
    prev_user: &Map<String, Value>,
    system_updates: &Map<String, Value>,
) {
    let mut dirty = parse_string_vec_map(prev_user.get("cloud-sync-dirty-keys"));
    let mut timestamps = parse_u64_map(prev_user.get("cloud-sync-category-timestamps"));
    let now_secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let mut changed = false;

    let keys: Vec<String> = user_updates
        .keys()
        .chain(system_updates.keys())
        .cloned()
        .collect();
    for key in &keys {
        if key == USENET_PROFILES_KEY {
            let changed_ids = diff_usenet_profile_ids(
                prev_user.get(USENET_PROFILES_KEY),
                user_updates.get(USENET_PROFILES_KEY),
            );
            for cat_id in categories_for_key(key) {
                if !changed_ids.is_empty() {
                    let entry = dirty.entry(cat_id.clone()).or_default();
                    for id in &changed_ids {
                        let pk = profile_dirty_key(id);
                        if !entry.iter().any(|k| k == &pk) {
                            entry.push(pk);
                        }
                    }
                    timestamps.insert(cat_id, now_secs);
                    changed = true;
                } else if prev_user.get(USENET_PROFILES_KEY)
                    != user_updates.get(USENET_PROFILES_KEY)
                {
                    let entry = dirty.entry(cat_id.clone()).or_default();
                    if !entry.iter().any(|k| k == key) {
                        entry.push(key.clone());
                    }
                    timestamps.insert(cat_id, now_secs);
                    changed = true;
                }
            }
            continue;
        }
        for cat_id in categories_for_key(key) {
            let entry = dirty.entry(cat_id.clone()).or_default();
            if !entry.iter().any(|k| k == key) {
                entry.push(key.clone());
            }
            timestamps.insert(cat_id, now_secs);
            changed = true;
        }
    }

    if changed {
        user_updates.insert(
            "cloud-sync-dirty-keys".into(),
            serde_json::to_value(dirty).unwrap_or(json!({})),
        );
        user_updates.insert(
            "cloud-sync-category-timestamps".into(),
            serde_json::to_value(timestamps).unwrap_or(json!({})),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ENGINE_TESTS;
    use risuko_engine::engine::stats::DownloadStatsStore;

    #[test]
    fn task_views_move_the_tasks_and_keep_their_order() {
        let task = |gid: &str, status: &str| json!({ "gid": gid, "status": status });
        let gids = |tasks: &[Value]| -> Vec<String> {
            tasks
                .iter()
                .map(|t| t["gid"].as_str().unwrap().to_string())
                .collect()
        };
        let lists = || {
            (
                vec![task("a", "active")],
                vec![task("w", "waiting"), task("p", "paused")],
                vec![json!({ "gid": "s", "status": "scheduled", "startAt": "1" })],
                vec![task("c", "complete"), task("e", "error")],
            )
        };
        for (view, expected) in [
            (TaskViewFilter::All, vec!["a", "w", "p", "s", "c", "e"]),
            (TaskViewFilter::Active, vec!["a"]),
            (TaskViewFilter::Waiting, vec!["w", "p"]),
            (TaskViewFilter::Scheduled, vec!["s"]),
            (TaskViewFilter::Completed, vec!["c"]),
            (TaskViewFilter::Stopped, vec!["e"]),
        ] {
            let (active, waiting, scheduled, stopped) = lists();
            let before: Vec<*const u8> = [&active, &waiting, &scheduled, &stopped]
                .into_iter()
                .flatten()
                .map(|t| t["gid"].as_str().unwrap().as_ptr())
                .collect();
            let (counts, tasks) = arrange_task_view(view, active, waiting, scheduled, stopped);
            assert_eq!(gids(&tasks), expected);
            assert!(tasks
                .iter()
                .all(|t| before.contains(&t["gid"].as_str().unwrap().as_ptr())));
            assert_eq!(
                [
                    counts.all,
                    counts.active,
                    counts.waiting,
                    counts.paused,
                    counts.scheduled,
                    counts.missed,
                    counts.completed,
                    counts.stopped
                ],
                [6, 1, 2, 1, 1, 1, 1, 1]
            );
        }
    }

    #[test]
    fn deleting_keeps_a_torrent_folder_that_holds_another_tasks_file() {
        let dir = tempfile::tempdir().unwrap();
        let pack = dir.path().join("Pack");
        std::fs::create_dir(&pack).unwrap();
        let file = |name: &str| {
            let path = pack.join(name);
            std::fs::write(&path, b"data").unwrap();
            path.to_string_lossy().into_owned()
        };
        let (mine, more, theirs) = (file("a.bin"), file("c.bin"), file("b.bin"));
        let task = json!({
            "dir": dir.path().to_string_lossy(),
            "kind": "torrent",
            "status": "active",
            "bittorrent": { "info": { "name": "Pack" } },
            "files": [{ "path": mine }, { "path": more }],
        });

        let mut handed_over = Vec::new();
        let others = || engine::UsedPaths {
            unfinished: vec![theirs.clone()],
            ..Default::default()
        };
        let error = trash_deleted_files(others, &[plan_file_cleanup(task)], |paths| {
            handed_over.push(paths.to_vec());
            for path in paths {
                std::fs::remove_file(path).unwrap();
            }
            Ok(())
        });

        assert_eq!(error, None);
        assert_eq!(
            handed_over,
            vec![vec![PathBuf::from(&mine), PathBuf::from(&more)]]
        );
        assert!(Path::new(&theirs).exists());
    }

    #[test]
    fn an_unfinished_download_does_not_delete_the_file_whose_name_it_wants() {
        let dir = tempfile::tempdir().unwrap();
        let [file, part] = ["film.mkv", "film.mkv.part"].map(|name| dir.path().join(name));
        for path in [&file, &part] {
            std::fs::write(path, b"0123456789").unwrap();
        }
        let deleted = |kind: &str, status: &str, bytes: u64| {
            let plan = plan_file_cleanup(json!({
                "dir": dir.path().to_string_lossy(),
                "kind": kind,
                "status": status,
                "completedLength": bytes.to_string(),
                "files": [{
                    "path": file.to_string_lossy(),
                    "length": "10",
                    "completedLength": bytes.to_string(),
                }],
            }));
            let mut handed_over = Vec::new();
            trash_deleted_files(engine::UsedPaths::default, &[plan], |paths| {
                handed_over.extend_from_slice(paths);
                Ok(())
            });
            handed_over
        };
        let only_part = vec![part.clone()];
        let both = vec![file.clone(), part.clone()];
        let single = ["http", "ftp", "ed2k", "m3u8", "adc", "gnutella", "g2"];
        for kind in single.into_iter().chain(["metalink", "usenet", "media"]) {
            let has_own_file = |bytes| match kind {
                "media" => bytes > 0,
                "metalink" | "usenet" => bytes == 10,
                _ => false,
            };
            for bytes in [0, 5, 10] {
                let expected = if has_own_file(bytes) {
                    &both
                } else {
                    &only_part
                };
                assert_eq!(&deleted(kind, "error", bytes), expected, "{kind} {bytes}");
            }
            assert_eq!(deleted(kind, "complete", 10), both, "{kind}");
        }

        std::fs::write(&file, b"another file").unwrap();
        assert_eq!(deleted("metalink", "error", 10), only_part);
        assert_eq!(deleted("metalink", "complete", 10), both);
    }

    fn own_final_names(plan: &FileCleanup) -> Vec<PathBuf> {
        let own = plan
            .targets
            .iter()
            .filter(|target| target.owns_final_name());
        own.map(|target| PathBuf::from(&target.path)).collect()
    }

    #[tokio::test]
    async fn deleting_includes_a_file_that_finished_just_before_the_stop() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (core, _) = core_open_to_websites(&tmp).await;
        core.start_engine().await.unwrap();
        let mgr = engine::get_manager().await.unwrap();
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = server.local_addr().unwrap();
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = server.accept().await {
                tokio::spawn(async move {
                    let mut head = [0u8; 2048];
                    let read = stream.read(&mut head).await.unwrap_or(0);
                    let is_done = head[..read].starts_with(b"GET /done.bin");
                    let length = if is_done { 4 } else { 1000 };
                    let answer = format!("HTTP/1.1 200 OK\r\nContent-Length: {length}\r\n\r\ndata");
                    let _ = stream.write_all(answer.as_bytes()).await;
                    std::future::pending::<()>().await;
                });
            }
        });
        let file =
            |name: &str| format!("<file name=\"{name}\"><url>http://{address}/{name}</url></file>");
        let metalink = format!(
            "<metalink xmlns=\"urn:ietf:params:xml:ns:metalink\">{}{}</metalink>",
            file("done.bin"),
            file("slow.bin"),
        );
        let folder = json!(tmp.path().to_string_lossy());
        let options = [("dir", folder), ("split", json!("1"))];
        let options = options.map(|(key, value)| (key.to_string(), value));
        let gid = mgr
            .add_metalink_task(metalink.into_bytes(), Map::from_iter(options))
            .await
            .unwrap();
        let done = tmp.path().join("done.bin");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        while !done.exists() {
            assert!(tokio::time::Instant::now() < deadline, "never finished");
            tokio::time::sleep(Duration::from_millis(2)).await;
        }

        let plan = core.remove_task_internal(&gid, true).await.unwrap();

        assert_eq!(own_final_names(&plan.unwrap()), [done]);
        assert!(mgr.tell_status_detail(&gid).await.is_err());
        let _ = core.stop_engine().await;
    }

    #[tokio::test]
    async fn deleting_an_nzb_that_was_added_again_keeps_the_files_of_the_first_one() {
        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (core, _) = core_open_to_websites(&tmp).await;
        core.start_engine().await.unwrap();
        let mgr = engine::get_manager().await.unwrap();
        let nzb = r#"<?xml version="1.0"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><file poster="p" date="1" subject="&quot;done.bin&quot; yEnc (1/1)"><groups><group>a.b</group></groups><segments><segment bytes="9" number="1">done@t</segment></segments></file></nzb>"#;
        let options = [
            ("pause", "true".into()),
            ("dir", tmp.path().to_string_lossy()),
        ];
        let options = options.map(|(key, value)| (key.to_string(), json!(value)));
        let gid = mgr
            .add_nzb_task(nzb.into(), Map::from_iter(options))
            .await
            .unwrap();
        let done = tmp.path().join("done.bin");
        std::fs::write(&done, b"data").unwrap();
        let listed = [&1u32.to_be_bytes()[..], &9u64.to_be_bytes(), b"done@t\0"].concat();
        let hash = Sha256::digest(listed);
        let hash: String = hash.iter().map(|byte| format!("{byte:02x}")).collect();
        let record = json!({
            "version": 2,
            "manifestSha256": hash,
            "completedBytes": 4,
            "expectedSize": 4,
        });
        std::fs::write(engine::usenet_resume_path(&done), record.to_string()).unwrap();

        let plan = core.remove_task_internal(&gid, true).await.unwrap();

        assert_eq!(own_final_names(&plan.unwrap()), [] as [PathBuf; 0]);
        let _ = core.stop_engine().await;
    }

    #[test]
    fn deleting_a_usenet_download_leaves_no_partial_files_or_records() {
        let dir = tempfile::tempdir().unwrap();
        let path = |name: &str| dir.path().join(name).to_string_lossy().into_owned();
        for name in [
            "README.download.part",
            "README.part.resume.json",
            "film.mkv",
            "film.mkv.resume.json",
        ] {
            std::fs::write(path(name), b"data").unwrap();
        }
        let delete = |used: &[String]| {
            let plan = plan_file_cleanup(json!({
                "dir": dir.path().to_string_lossy(),
                "kind": "usenet",
                "status": "error",
                "files": [
                    { "path": path("README"), "length": "10", "completedLength": "0" },
                    { "path": path("film.mkv"), "length": "10", "completedLength": "10" },
                ],
            }));
            let others = || engine::UsedPaths {
                finished: used.to_vec(),
                ..Default::default()
            };
            let error = trash_deleted_files(others, &[plan], |paths| {
                for path in paths {
                    std::fs::remove_file(path).unwrap();
                }
                Ok(())
            });
            assert_eq!(error, None);
            let left = std::fs::read_dir(dir.path()).unwrap();
            let mut left: Vec<_> = left.map(|entry| entry.unwrap().file_name()).collect();
            left.sort();
            left
        };
        assert_eq!(
            delete(&[path("film.mkv")]),
            ["film.mkv", "film.mkv.resume.json"]
        );
        assert!(delete(&[]).is_empty());
    }

    #[test]
    fn a_cleanup_plan_knows_how_old_its_task_is() {
        let plan = plan_file_cleanup(json!({
            "kind": "torrent", "status": "active", "seeder": "true",
            "infoHash": "ab", "createdAt": "1700000000000",
        }));
        assert!(plan.replaces_files);
        assert_eq!(plan.created_at, 1_700_000_000_000);
        assert_eq!(plan.info_hash.as_deref(), Some("ab"));
        for (kind, status, replaces_files) in [
            ("http", "complete", true),
            ("http", "error", false),
            ("media", "complete", false),
            ("usenet", "complete", false),
        ] {
            let plan = plan_file_cleanup(json!({ "kind": kind, "status": status }));
            assert_eq!(plan.replaces_files, replaces_files, "{kind} {status}");
        }
    }

    #[test]
    fn deleting_many_tasks_keeps_the_files_of_one_added_meanwhile() {
        let dir = tempfile::tempdir().unwrap();
        let files_of = |name: &str| -> [String; 2] {
            let folder = dir.path().join(name);
            std::fs::create_dir(&folder).unwrap();
            ["a.bin", "b.bin"].map(|file| {
                std::fs::write(folder.join(file), b"data").unwrap();
                folder.join(file).to_string_lossy().into_owned()
            })
        };
        let plan = |name: &str, files: &[String]| {
            plan_file_cleanup(json!({
                "dir": dir.path().to_string_lossy(),
                "kind": "torrent",
                "status": "active",
                "bittorrent": { "info": { "name": name } },
                "files": files.iter().map(|path| json!({ "path": path })).collect::<Vec<_>>(),
            }))
        };
        let packs: Vec<(String, [String; 2])> = (0..=200)
            .map(|i| format!("Pack{i}"))
            .map(|name| (name.clone(), files_of(&name)))
            .collect();
        let [single, _] = files_of("Single");
        let mut cleanups: Vec<_> = packs.iter().map(|(name, f)| plan(name, f)).collect();
        cleanups.push(plan("Single", std::slice::from_ref(&single)));

        let (_, last_pack) = packs.last().unwrap();
        let added = RefCell::new(Vec::new());
        let error = trash_deleted_files(
            || engine::UsedPaths {
                unfinished: added.borrow().clone(),
                ..Default::default()
            },
            &cleanups,
            |paths| {
                added.replace(vec![last_pack[0].clone(), single.clone()]);
                for path in paths {
                    if path.is_dir() {
                        std::fs::remove_dir_all(path).unwrap();
                    } else {
                        std::fs::remove_file(path).unwrap();
                    }
                }
                Ok(())
            },
        );

        assert_eq!(error, None);
        let left = |path: &String| Path::new(path).exists();
        assert!(packs[..200].iter().all(|(_, files)| !left(&files[0])));
        assert!(left(&last_pack[0]) && left(&single));
        assert!(!left(&last_pack[1]));
    }

    #[tokio::test]
    async fn a_batch_of_adds_shares_session_saves() {
        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (core, _) = core_open_to_websites(&tmp).await;
        core.start_engine().await.unwrap();
        let session = core.paths.config_dir.join(engine::SESSION_FILENAME);
        let saved = || std::fs::read_to_string(&session).unwrap_or_default();
        let options = json!({ "pause": "true", "dir": tmp.path().to_string_lossy() });

        let add = |name: &str| {
            let uri = format!("http://127.0.0.1:1/{name}");
            core.add_uri(vec![uri], None, Some(options.clone()))
        };
        core.add_batch(async {
            add("first.bin").await.unwrap();
            assert!(!saved().contains("first.bin"));
            // A slow batch must not lose what it has added if the app is killed
            while !saved().contains("first.bin") {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            add("second.bin").await.unwrap();
        })
        .await;

        assert!(saved().contains("first.bin") && saved().contains("second.bin"));
        let _ = core.stop_engine().await;
    }

    #[test]
    fn boots_with_temp_paths_and_reads_config_and_i18n() {
        let tmp = tempfile::tempdir().unwrap();
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false)
                .unwrap();
        let cfg = core.get_config().unwrap();
        assert!(cfg.get("rpc-secret").and_then(Value::as_str).is_some());
        assert!(!core.i18n().t("app:yes").is_empty());
        assert!(!core.search_preferences("proxy", true).is_empty());
    }

    #[tokio::test]
    async fn seeding_switches_preserve_saved_limits_across_restarts() {
        use risuko_engine::engine::options::SeedGoal;

        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(tmp.path().to_path_buf());
        let core = RisukoCore::boot_with_paths(paths.clone(), false).unwrap();
        let saved_goal = || {
            let cfg = ConfigManager::with_dir(paths.config_dir.clone()).unwrap();
            EngineOptions::from_config(cfg.get_system_config(), cfg.get_user_config()).seed_goal()
        };
        assert_eq!(saved_goal(), SeedGoal::Off);
        for (patch, expected) in [
            (
                json!({ "enable-seeding": true }),
                SeedGoal::Limited {
                    ratio: 1.0,
                    minutes: 0,
                },
            ),
            (
                json!({ "keep-seeding": true, "seed-ratio": 2.5, "seed-time": 45 }),
                SeedGoal::Forever,
            ),
            (json!({ "enable-seeding": false }), SeedGoal::Off),
            (json!({ "enable-seeding": true }), SeedGoal::Forever),
            (
                json!({ "keep-seeding": false }),
                SeedGoal::Limited {
                    ratio: 2.5,
                    minutes: 45,
                },
            ),
        ] {
            core.save_preference(patch, true).await.unwrap();
            assert_eq!(saved_goal(), expected);
        }
    }

    #[tokio::test]
    async fn a_send_shows_up_at_once_and_again_when_it_failed() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(tmp.path().to_path_buf());
        let core = RisukoCore::boot_with_paths(paths, false).unwrap();
        core.auth.set_token(Some("tok".into()));
        let mut events = core.subscribe();

        core.share_start_send(Vec::new()).await.unwrap_err();

        let updates = std::iter::from_fn(|| events.try_recv().ok())
            .filter(|event| matches!(event, CoreEvent::ShareUpdated))
            .count();
        assert_eq!(updates, 2);
        let status = core.share_list()[0].status;
        assert_eq!(status, crate::share_service::ShareStatus::Error);
    }

    #[test]
    fn dropping_last_arc_on_own_tokio_worker_does_not_panic() {
        let tmp = tempfile::tempdir().unwrap();
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false)
                .unwrap();
        let handle = core.runtime_handle();
        let (tx, rx) = std::sync::mpsc::channel();
        let moved = core.clone();
        drop(core);
        handle.spawn(async move {
            drop(moved);
            let _ = tx.send(());
        });
        rx.recv_timeout(Duration::from_secs(5)).unwrap();
    }

    #[test]
    fn boot_android_with_default_dir_sets_dir_only_on_first_boot() {
        let tmp = tempfile::tempdir().unwrap();
        let files = tmp.path().join("files");
        let cache = tmp.path().join("cache");
        let dl = tmp.path().join("Downloads");

        let core1 = RisukoCore::boot_android_with_default_dir(
            files.clone(),
            cache.clone(),
            Some(dl.clone()),
        )
        .unwrap();
        assert_eq!(
            core1.get_config().unwrap()["dir"].as_str(),
            Some(dl.to_string_lossy().as_ref())
        );
        drop(core1);

        let dl2 = tmp.path().join("OtherDownloads");
        let core2 = RisukoCore::boot_android_with_default_dir(files, cache, Some(dl2)).unwrap();
        assert_eq!(
            core2.get_config().unwrap()["dir"].as_str(),
            Some(dl.to_string_lossy().as_ref())
        );
    }

    #[test]
    fn selected_sync_categories_defaults_empty_and_filters_invalid() {
        let tmp = tempfile::tempdir().unwrap();
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false)
                .unwrap();
        assert!(core.selected_sync_categories().is_empty());

        let mut updates = Map::new();
        updates.insert("cloud-sync-categories".into(), json!([]));
        core.config
            .lock()
            .unwrap()
            .set_user_config_map(&updates)
            .unwrap();
        assert!(core.selected_sync_categories().is_empty());

        updates.insert(
            "cloud-sync-categories".into(),
            json!(["appearance", "invalid"]),
        );
        core.config
            .lock()
            .unwrap()
            .set_user_config_map(&updates)
            .unwrap();
        assert_eq!(core.selected_sync_categories(), vec!["appearance"]);
    }

    #[test]
    fn mark_dirty_keys_uses_unix_seconds_and_diffs_usenet_profiles() {
        let mut prev = Map::new();
        prev.insert(
            USENET_PROFILES_KEY.into(),
            json!([
                {"id": "p1", "host": "a.example", "port": 563},
                {"id": "p2", "host": "b.example", "port": 563},
                {"id": "p3", "host": "c.example", "port": 563}
            ]),
        );
        let mut updates = Map::new();
        updates.insert(
            USENET_PROFILES_KEY.into(),
            json!([
                {"id": "p1", "host": "a.example", "port": 563},
                {"id": "p2", "host": "b2.example", "port": 563},
                {"id": "p4", "host": "d.example", "port": 563}
            ]),
        );
        let before = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        mark_dirty_keys(&mut updates, &prev, &Map::new());
        let after = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();

        let ts = updates["cloud-sync-category-timestamps"]["usenet"]
            .as_u64()
            .unwrap();
        assert!(ts >= before && ts <= after, "ts={ts} should be seconds");

        let dirty: Vec<String> = updates["cloud-sync-dirty-keys"]["usenet"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert!(dirty.contains(&profile_dirty_key("p2")));
        assert!(dirty.contains(&profile_dirty_key("p3")));
        assert!(dirty.contains(&profile_dirty_key("p4")));
        assert!(!dirty.contains(&profile_dirty_key("p1")));
    }

    #[tokio::test]
    async fn apply_synced_category_strips_blocked_keys_and_server_url_change_clears_auth() {
        let tmp = tempfile::tempdir().unwrap();
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false)
                .unwrap();
        let orig_secret = core.get_config().unwrap()["rpc-secret"]
            .as_str()
            .unwrap()
            .to_string();

        let mut malicious = Map::new();
        malicious.insert("log-level".into(), json!("debug"));
        malicious.insert("log-dir-override".into(), json!("/tmp/evil"));
        malicious.insert("rpc-allow-any-dir".into(), json!(true));
        malicious.insert("rpc-host".into(), json!("0.0.0.0"));
        malicious.insert("rpc-secret".into(), json!("hacked"));
        malicious.insert("completion-script-command".into(), json!("/bin/sh"));

        core.apply_synced_category("logs", &Map::new(), &malicious, None)
            .await
            .unwrap();

        let cfg = core.get_config().unwrap();
        assert_eq!(cfg["log-level"], json!("debug"));
        assert_eq!(cfg["log-dir-override"], json!(""));
        assert_eq!(cfg["rpc-host"], json!("127.0.0.1"));
        assert_eq!(cfg["rpc-secret"], json!(orig_secret));
        assert_ne!(cfg.get("rpc-allow-any-dir"), Some(&json!(true)));
        assert!(cfg.get("completion-script-command").is_none());

        let unchanged_restart = core
            .save_preference(json!({ "rpc-listen-port": "16800" }), true)
            .await
            .unwrap();
        assert!(!unchanged_restart);

        core.save_preference(
            json!({
                "cloud-sync-token": "secret-tok",
                "cloud-sync-category-revs": { "appearance": 3 },
                "cloud-sync-last-at": 999
            }),
            true,
        )
        .await
        .unwrap();
        assert_eq!(core.auth.token().as_deref(), Some("secret-tok"));

        let mut rx = core.subscribe();
        core.save_preference(
            json!({ "cloud-sync-server-url": "https://selfhost.example.com" }),
            true,
        )
        .await
        .unwrap();
        assert_eq!(core.auth.token(), None);
        let cfg2 = core.get_config().unwrap();
        assert!(cfg2["cloud-sync-token"].is_null());
        assert_eq!(cfg2["cloud-sync-category-revs"], json!({}));
        assert_eq!(cfg2["cloud-sync-last-at"], json!(0));
        assert!(matches!(rx.try_recv(), Ok(CoreEvent::AuthChanged)));
    }

    #[test]
    fn a_batch_handles_running_tasks_after_the_queued_ones() {
        let gids = ["run1", "wait1", "run2", "wait2"].map(String::from);
        let active = json!([{ "gid": "run1" }, { "gid": "run2" }, { "gid": "other" }]);
        assert_eq!(
            running_last(&gids, &active),
            ["wait1", "wait2", "run1", "run2"]
        );
    }

    #[test]
    fn missed_schedules_respects_flag_and_five_minute_grace_window() {
        let now = 1_700_000_500u64;
        assert!(is_missed_schedule_task(
            &json!({ "scheduleMissed": true, "startAt": (now - 10).to_string() }),
            now
        ));
        assert!(!is_missed_schedule_task(
            &json!({ "scheduleMissed": false, "startAt": (now - 600).to_string() }),
            now
        ));
        assert!(!is_missed_schedule_task(
            &json!({ "startAt": (now - 120).to_string() }),
            now
        ));
        assert!(!is_missed_schedule_task(
            &json!({ "startAt": (now + 120).to_string() }),
            now
        ));
        assert!(is_missed_schedule_task(
            &json!({ "startAt": (now - 301).to_string() }),
            now
        ));
    }

    #[test]
    fn pending_starts_leave_out_only_missed_schedules() {
        let now = 1_700_000_500u64;
        let tasks = [
            json!({ "startAt": (now + 7200).to_string() }),
            json!({ "startAt": (now - 120).to_string() }),
            json!({ "startAt": (now - 60).to_string(), "scheduleMissed": true }),
            json!({ "startAt": (now + 3600).to_string() }),
            json!({}),
        ];
        assert_eq!(
            pending_starts(&tasks, now),
            [now - 120, now + 3600, now + 7200]
        );
    }

    #[test]
    fn infer_magnet_name_uses_metadata_or_display_name() {
        let single = vec![engine::torrent::TorrentFileInfo {
            index: 0,
            torrent_index: 0,
            path: "ubuntu.iso".into(),
            length: 100,
        }];
        assert_eq!(
            infer_magnet_name(
                "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
                &single
            )
            .as_deref(),
            Some("ubuntu.iso")
        );

        let multi = vec![
            engine::torrent::TorrentFileInfo {
                index: 0,
                torrent_index: 0,
                path: "Album/01.flac".into(),
                length: 10,
            },
            engine::torrent::TorrentFileInfo {
                index: 1,
                torrent_index: 1,
                path: "Album/02.flac".into(),
                length: 10,
            },
        ];
        assert_eq!(
            infer_magnet_name(
                "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=My%20Release",
                &multi
            )
            .as_deref(),
            Some("My Release")
        );
        assert_eq!(
            infer_magnet_name(
                "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
                &multi
            )
            .as_deref(),
            Some("Album")
        );
    }

    #[tokio::test]
    async fn sync_now_clears_persisted_token_on_401_and_persists_meta_incrementally() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 2048];
            let _ = s.read(&mut buf).await;
            let body = r#"{"error":"Unauthorized"}"#;
            let resp = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = s.write_all(resp.as_bytes()).await;
            let _ = s.shutdown().await;
        });

        let tmp = tempfile::tempdir().unwrap();
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false)
                .unwrap();
        core.save_preference(
            json!({ "cloud-sync-server-url": format!("http://{addr}") }),
            true,
        )
        .await
        .unwrap();
        core.save_preference(json!({ "cloud-sync-token": "expired-tok" }), true)
            .await
            .unwrap();
        assert_eq!(core.auth.token().as_deref(), Some("expired-tok"));
        assert_eq!(
            core.get_config().unwrap()["cloud-sync-token"],
            json!("expired-tok")
        );
        let mut rx = core.subscribe();

        let err = core.sync_now(false).await.unwrap_err();
        server.await.unwrap();
        assert_eq!(err, "Authentication expired");
        assert_eq!(core.auth.token(), None);
        assert!(core.get_config().unwrap()["cloud-sync-token"].is_null());
        assert!(matches!(rx.try_recv(), Ok(CoreEvent::AuthChanged)));
    }

    #[tokio::test]
    async fn persist_category_sync_meta_preserves_concurrent_dirty_keys() {
        let tmp = tempfile::tempdir().unwrap();
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false)
                .unwrap();
        core.save_preference(json!({ "theme": "dark" }), false)
            .await
            .unwrap();
        let synced_dirty = vec!["theme".to_string()];
        core.save_preference(json!({ "font-size": "large" }), false)
            .await
            .unwrap();
        core.persist_category_sync_meta("appearance", Some(1_700_000_100), Some(4), &synced_dirty)
            .unwrap();

        let cfg = core.get_config().unwrap();
        let dirty: Vec<&str> = cfg["cloud-sync-dirty-keys"]["appearance"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert_eq!(dirty, vec!["font-size"]);
        assert_eq!(cfg["cloud-sync-category-revs"]["appearance"], json!(4));
    }

    #[tokio::test]
    async fn sync_now_merges_and_pushes_stats_when_local_differs_from_remote() {
        use risuko_engine::engine::stats::{DownloadStatsMinuteInput, DownloadStatsTaskInput};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut s1, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = s1.read(&mut buf).await;
            let get_body = json!({
                "settings": {
                    "stats": {
                        "version": 2,
                        "baselines": {},
                        "monthly": { "2026-10": { "http": 500 } },
                        "speed": {}
                    }
                },
                "timestamps": { "stats": 1_700_000_000u64 },
                "revs": { "stats": 2u64 }
            })
            .to_string();
            let r1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{get_body}",
                get_body.len()
            );
            s1.write_all(r1.as_bytes()).await.unwrap();
            let _ = s1.shutdown().await;

            let (mut s2, _) = listener.accept().await.unwrap();
            let mut req2 = Vec::new();
            let mut tmp = [0u8; 4096];
            let mut cl = 0usize;
            let mut he = None;
            loop {
                let n = s2.read(&mut tmp).await.unwrap();
                if n == 0 {
                    break;
                }
                req2.extend_from_slice(&tmp[..n]);
                if he.is_none() {
                    if let Some(pos) = req2.windows(4).position(|w| w == b"\r\n\r\n") {
                        let end = pos + 4;
                        he = Some(end);
                        for line in String::from_utf8_lossy(&req2[..end]).lines() {
                            if let Some((k, v)) = line.split_once(':') {
                                if k.eq_ignore_ascii_case("content-length") {
                                    cl = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                    }
                }
                if let Some(end) = he {
                    if req2.len() >= end + cl {
                        break;
                    }
                }
            }
            let put_body = json!({ "rev": 3u64, "updatedAt": 1_700_000_200u64 }).to_string();
            let r2 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{put_body}",
                put_body.len()
            );
            s2.write_all(r2.as_bytes()).await.unwrap();
            let _ = s2.shutdown().await;
            String::from_utf8_lossy(&req2).into_owned()
        });

        let tmp = tempfile::tempdir().unwrap();
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false)
                .unwrap();
        core.save_preference(
            json!({
                "cloud-sync-server-url": format!("http://{addr}"),
                "cloud-sync-categories": ["stats"]
            }),
            true,
        )
        .await
        .unwrap();
        core.save_preference(json!({ "cloud-sync-token": "tok-stats" }), true)
            .await
            .unwrap();
        core.stats
            .record_minute(DownloadStatsMinuteInput {
                minute: 1_700_000_040,
                month: "2026-12".into(),
                tasks: vec![DownloadStatsTaskInput {
                    gid: "g-stat".into(),
                    kind: "bt".into(),
                    first_completed_length: Some(0),
                    completed_length: 900,
                    download_speed_sum: 900,
                    upload_speed_sum: 0,
                    samples: 1,
                    starts_over: false,
                }],
            })
            .await
            .unwrap();

        let report = core.sync_now(false).await.unwrap();
        let put_req = server.await.unwrap();

        assert_eq!(report.merged, vec!["stats"]);
        assert!(put_req.contains("2026-10"));
        assert!(put_req.contains("2026-12"));
        let exported = core.stats.export().await;
        assert_eq!(exported["monthly"]["2026-10"]["http"], json!(500));
        assert_eq!(exported["monthly"]["2026-12"]["bt"], json!(900));
        let cfg = core.get_config().unwrap();
        assert_eq!(cfg["cloud-sync-category-revs"]["stats"], json!(3));
        assert_eq!(
            cfg["cloud-sync-category-timestamps"]["stats"],
            json!(1_700_000_200u64)
        );
    }

    async fn sync_server(
        stats_status: u16,
    ) -> (std::net::SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = seen.clone();
        tokio::spawn(async move {
            let mut stored = Map::new();
            loop {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut request = Vec::new();
                let mut chunk = vec![0u8; 256 * 1024];
                let body = loop {
                    let n = stream.read(&mut chunk).await.unwrap();
                    request.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&request);
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .lines()
                            .filter_map(|line| line.split_once(':'))
                            .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                            .and_then(|(_, value)| value.trim().parse().ok())
                            .unwrap_or(0);
                        if body.len() >= length || n == 0 {
                            break body.to_string();
                        }
                    }
                };
                let mut body = serde_json::from_str::<Value>(&body).unwrap_or_default();
                let category = body["category"].as_str().map(str::to_string);
                if category.as_deref() == Some(STATS_CATEGORY) {
                    stored.insert(STATS_CATEGORY.into(), body["data"].take());
                }
                let status = match category.as_deref() {
                    Some(STATS_CATEGORY) => stats_status,
                    _ => 200,
                };
                log.lock().unwrap().push(match &category {
                    Some(category) => format!("PUT {category}"),
                    None => "GET".to_string(),
                });
                let reply = if category.is_some() {
                    json!({ "rev": 3, "updatedAt": 1_700_000_200u64 })
                } else {
                    json!({ "settings": stored, "timestamps": {}, "revs": {} })
                }
                .to_string();
                let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                stream.write_all(response.as_bytes()).await.unwrap();
                let _ = stream.shutdown().await;
            }
        });
        (addr, seen)
    }

    async fn core_syncing(
        tmp: &tempfile::TempDir,
        addr: std::net::SocketAddr,
        categories: Value,
    ) -> Arc<RisukoCore> {
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false)
                .unwrap();
        core.save_preference(
            json!({
                "cloud-sync-server-url": format!("http://{addr}"),
                "cloud-sync-categories": categories,
                "cloud-sync-auto": true
            }),
            true,
        )
        .await
        .unwrap();
        core.save_preference(json!({ "cloud-sync-token": "tok-stats" }), true)
            .await
            .unwrap();
        core
    }

    #[tokio::test]
    async fn one_stats_flush_pushes_once() {
        let (addr, seen) = sync_server(200).await;
        let tmp = tempfile::tempdir().unwrap();
        let core = core_syncing(&tmp, addr, json!(["stats"])).await;
        let task = [json!({ "gid": "a", "downloadSpeed": "5", "completedLength": "10" })];

        core.policies.record_active_samples(&task).await;
        core.policies.flush_stats().await;
        // Samples gathered before the push runs, as the one second sampler leaves them
        core.policies.record_active_samples(&task).await;
        tokio::time::timeout(Duration::from_secs(20), async {
            while seen.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(PUSH_DELAY_MS * 3)).await;

        assert_eq!(*seen.lock().unwrap(), ["PUT stats"]);
    }

    #[tokio::test]
    async fn a_failed_stats_push_does_not_stop_the_other_categories() {
        let (addr, seen) = sync_server(500).await;
        let tmp = tempfile::tempdir().unwrap();
        let core = core_syncing(&tmp, addr, json!(["stats", "appearance"])).await;
        core.stats
            .merge(json!({
                "version": 2,
                "baselines": {},
                "monthly": { "2026-12": { "http": 1 } },
                "speed": {}
            }))
            .await
            .unwrap();

        assert!(core.sync_now(false).await.is_err());

        assert_eq!(
            *seen.lock().unwrap(),
            ["GET", "PUT stats", "PUT appearance"]
        );
        let cfg = core.get_config().unwrap();
        assert_eq!(cfg["cloud-sync-category-revs"]["appearance"], json!(3));
    }

    #[tokio::test]
    async fn stats_over_the_server_limit_upload_their_newest_part_once() {
        let (addr, seen) = sync_server(200).await;
        let tmp = tempfile::tempdir().unwrap();
        let core = core_syncing(&tmp, addr, json!(["stats"])).await;
        let bucket = json!({
            "month": "2026-12",
            "protocols": {
                "http": { "downloadSum": 1, "uploadSum": 1, "samples": 1, "receivedBytes": 1 }
            }
        });
        let speed: Map<String, Value> = (0..20_000u64)
            .map(|i| ((1_700_000_040 + i * 60).to_string(), bucket.clone()))
            .collect();
        core.stats
            .merge(json!({ "version": 2, "baselines": {}, "monthly": {}, "speed": speed }))
            .await
            .unwrap();

        core.sync_now(false).await.unwrap();
        core.sync_now(false).await.unwrap();
        assert_eq!(*seen.lock().unwrap(), ["GET", "PUT stats", "GET"]);
        core.stats
            .with_store(|store| assert_eq!(store.speed.len(), 20_000))
            .await;

        // A large history waits before the next automatic upload
        core.mark_stats_changed_for_sync();
        tokio::time::sleep(Duration::from_millis(PUSH_DELAY_MS * 3)).await;
        assert_eq!(seen.lock().unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_failed_stats_upload_waits_as_long_as_a_finished_one() {
        let (addr, seen) = sync_server(500).await;
        let tmp = tempfile::tempdir().unwrap();
        let core = core_syncing(&tmp, addr, json!(["stats", "appearance"])).await;
        let baselines: Map<String, Value> = (0..2_000u64)
            .map(|i| {
                let baseline = json!({ "completedLength": i, "kind": "http", "seenMinute": 1 });
                (format!("{i:016x}"), baseline)
            })
            .collect();
        core.stats
            .merge(json!({ "version": 2, "baselines": baselines, "monthly": {}, "speed": {} }))
            .await
            .unwrap();

        core.mark_stats_changed_for_sync();
        while seen.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(core.sync_http.stats_push_wait() > Duration::from_secs(30));
        core.mark_stats_changed_for_sync();
        core.queue_auto_sync_category("appearance".to_string());
        tokio::time::sleep(Duration::from_millis(PUSH_DELAY_MS * 3)).await;
        assert_eq!(*seen.lock().unwrap(), ["PUT stats", "PUT appearance"]);
        let pending = core.auto_sync_pending.lock().unwrap().clone();
        assert_eq!(pending, BTreeSet::from([STATS_CATEGORY.to_string()]));
        assert!(core.auto_sync_handle.lock().unwrap().is_some());
    }

    #[tokio::test]
    async fn stats_that_cannot_be_shortened_enough_are_not_uploaded() {
        let (addr, seen) = sync_server(200).await;
        let tmp = tempfile::tempdir().unwrap();
        let core = core_syncing(&tmp, addr, json!(["stats", "appearance"])).await;
        let baselines: Map<String, Value> = (0..40_000u64)
            .map(|i| {
                let baseline = json!({ "completedLength": i, "kind": "http", "seenMinute": 1 });
                (format!("{i:016x}"), baseline)
            })
            .collect();
        core.stats
            .merge(json!({ "version": 2, "baselines": baselines, "monthly": {}, "speed": {} }))
            .await
            .unwrap();

        let err = core.sync_now(false).await.unwrap_err();

        assert_eq!(err, "Payload too large");
        assert_eq!(*seen.lock().unwrap(), ["GET", "PUT appearance"]);

        core.mark_stats_changed_for_sync();
        tokio::time::sleep(Duration::from_millis(PUSH_DELAY_MS * 3)).await;
        assert_eq!(seen.lock().unwrap().len(), 2);
        assert!(core.get_config().unwrap()["cloud-sync-last-at"]
            .as_u64()
            .is_none_or(|at| at == 0));
    }

    #[tokio::test]
    async fn an_unchanged_directory_history_writes_nothing() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(tmp.path().to_path_buf());
        let user = paths.config_dir.join("user.json");
        let core = RisukoCore::boot_with_paths(paths, false).unwrap();
        core.record_history_directory("/srv/a").await.unwrap();

        let mut marked = std::fs::read(&user).unwrap();
        marked.push(b'\n');
        std::fs::write(&user, &marked).unwrap();
        core.record_history_directory("/srv/a").await.unwrap();
        assert_eq!(std::fs::read(&user).unwrap(), marked);

        core.record_history_directory("/srv/b").await.unwrap();
        assert_eq!(
            core.string_list_user_pref("history-directories")[..2],
            ["/srv/b", "/srv/a"]
        );
    }

    async fn core_open_to_websites(tmp: &tempfile::TempDir) -> (Arc<RisukoCore>, u16) {
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false)
                .unwrap();
        let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let free_port = free.local_addr().unwrap().port();
        drop(free);
        let opened = json!({
            "rpc-secret": "",
            "rpc-allow-origin-all": true,
            "rpc-listen-port": free_port,
        });
        core.save_preference(opened, true).await.unwrap();
        (core, free_port)
    }

    #[tokio::test]
    async fn a_changed_task_list_reports_its_counts_while_nothing_runs() {
        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (core, _) = core_open_to_websites(&tmp).await;
        // The round at the start of the engine is over by then
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let mut events = core.subscribe();

        core.policies.handle_engine_event(
            &tokio::runtime::Handle::current(),
            "engine:task-list-changed",
            json!({}),
        );
        let counted = async {
            while !matches!(events.recv().await, Ok(CoreEvent::GlobalStatUpdated { .. })) {}
        };
        let counted = tokio::time::timeout(Duration::from_secs(5), counted).await;
        let _ = core.stop_engine().await;
        assert!(counted.is_ok());
    }

    #[tokio::test]
    async fn a_cloud_upload_after_the_last_download_keeps_the_computer_awake() {
        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (core, _) = core_open_to_websites(&tmp).await;
        let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", silent.local_addr().unwrap());
        let sink = json!({
            "id": "nas",
            "label": "NAS",
            "createdAt": 0,
            "config": { "kind": "webdav", "endpoint": endpoint },
        });
        let sink = serde_json::from_value(sink).unwrap();
        core.add_upload_sink(sink, None).await.unwrap();
        let movie = tmp.path().join("movie.bin");
        std::fs::write(&movie, b"done").unwrap();
        let mut events = core.subscribe();
        let mut awake = async || {
            let changed = async {
                loop {
                    if let CoreEvent::DownloadActivityChanged { downloading } =
                        events.recv().await.unwrap()
                    {
                        break downloading;
                    }
                }
            };
            tokio::time::timeout(Duration::from_secs(10), changed).await
        };

        core.upload_sinks
            .enqueue_for_file("g", movie, "movie.bin".into(), None, "http", None, true)
            .await;
        assert_eq!(awake().await, Ok(true));
        core.stop_engine().await.unwrap();
        assert_eq!(awake().await, Ok(false));
        core.start_engine().await.unwrap();
        assert_eq!(awake().await, Ok(true));
        let jobs = core.list_upload_jobs().await;
        core.cancel_upload_job(jobs[0]["id"].as_str().unwrap())
            .await
            .unwrap();
        assert_eq!(awake().await, Ok(false));
        let _ = core.stop_engine().await;
    }

    #[tokio::test]
    async fn an_alarm_starts_only_what_is_due() {
        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (core, _) = core_open_to_websites(&tmp).await;
        let options = json!({ "pause": "true", "dir": tmp.path().to_string_lossy() });
        let uri = "http://127.0.0.1:1/a.bin".to_string();
        let later = "http://127.0.0.1:1/b.bin".to_string();
        core.add_uri(vec![uri], None, Some(options.clone()))
            .await
            .unwrap();
        let scheduled = core
            .add_uri(vec![later], None, Some(options))
            .await
            .unwrap();
        let start = risuko_util::now_secs() + 3600;
        core.set_task_schedule(&scheduled[0], start).await.unwrap();
        core.save_preference(json!({ "resume-all-when-app-launched": true }), false)
            .await
            .unwrap();
        let paused = || async {
            let mgr = engine::get_manager().await.unwrap();
            parse_u64(mgr.get_global_stat().await.get("numPaused"))
        };

        core.stop_engine().await.unwrap();
        core.hold_resume();
        core.start_engine().await.unwrap();
        assert_eq!(core.scheduled_starts().await.unwrap(), [start]);
        assert_eq!(paused().await, 1);

        core.release_resume().await.unwrap();
        assert_eq!(paused().await, 0);

        core.stop_engine().await.unwrap();
        core.hold_resume();
        core.release_resume().await.unwrap();
        assert_eq!(paused().await, 0);
        let _ = core.stop_engine().await;
    }

    #[tokio::test]
    async fn a_check_of_the_files_reports_what_it_found() {
        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (core, _) = core_open_to_websites(&tmp).await;
        let movie = tmp.path().join("movie.bin");
        let content = vec![7u8; 300_000];
        std::fs::write(&movie, &content).unwrap();
        let request = json!({
            "path": movie,
            "outputDir": tmp.path(),
            "version": "v1",
            "pieceLength": 16_384,
        });
        let request = serde_json::from_value(request).unwrap();
        let torrent = core.create_torrent("made".into(), request, |_| {});
        let torrent = torrent.await.unwrap().output;
        let options = json!({ "pause": "true", "dir": tmp.path(), "keep-seeding": "false" });
        let added = core.add_torrent_files(vec![torrent], Some(options)).await;
        let gid = added.unwrap().remove(0).gid.unwrap();
        let mut events = core.subscribe();
        let mut result = async || {
            core.check_task_files(&gid).await.unwrap();
            let result = async {
                loop {
                    match events.recv().await.unwrap() {
                        CoreEvent::FilesChecked(found) => {
                            break (found.name, found.missing, found.paused)
                        }
                        CoreEvent::DownloadComplete { .. } => break ("done".into(), 0, false),
                        _ => {}
                    }
                }
            };
            let result = tokio::time::timeout(Duration::from_secs(20), result).await;
            result.expect("the check said nothing")
        };
        let mut damaged = content.clone();
        damaged[40_000] = 0;
        let name = || "movie.bin".to_string();

        std::fs::write(&movie, &damaged).unwrap();
        assert_eq!(result().await, (name(), 16_384, true));
        let found = |store: &DownloadStatsStore| store.baselines[&gid].completed_length;
        assert_eq!(core.stats.with_store(found).await, 300_000 - 16_384);
        std::fs::write(&movie, &content).unwrap();
        assert_eq!(result().await, ("done".into(), 0, false));
        assert_eq!(result().await, (name(), 0, false));
        std::fs::write(&movie, &damaged).unwrap();
        assert_eq!(result().await, (name(), 16_384, false));
        let _ = core.stop_engine().await;
    }

    #[tokio::test]
    async fn save_preference_requires_secret_for_non_loopback_rpc_host() {
        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false)
                .unwrap();
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let free_port = listener.local_addr().unwrap().port();
        drop(listener);
        {
            let mut cfg = core.config.lock().unwrap();
            let mut sys = Map::new();
            sys.insert("rpc-listen-port".into(), json!(free_port));
            cfg.set_system_config_map(&sys).unwrap();
        }
        core.save_preference(json!({ "rpc-secret": "" }), true)
            .await
            .unwrap();
        let err = core
            .save_preference(json!({ "rpc-host": "0.0.0.0" }), true)
            .await
            .unwrap_err();
        assert!(err.contains("rpc-secret"), "{err}");
        assert_eq!(core.get_config().unwrap()["rpc-host"], json!("127.0.0.1"));

        core.save_preference(
            json!({ "rpc-host": "0.0.0.0", "rpc-secret": "lan-secret" }),
            true,
        )
        .await
        .unwrap();
        assert_eq!(core.get_config().unwrap()["rpc-host"], json!("0.0.0.0"));

        let err = core
            .save_preference(json!({ "rpc-secret": "" }), true)
            .await
            .unwrap_err();
        assert!(err.contains("rpc-secret"), "{err}");
        assert_eq!(
            core.get_config().unwrap()["rpc-secret"],
            json!("lan-secret")
        );
        let _ = core.stop_engine().await;
    }

    #[tokio::test]
    async fn a_repeated_save_waits_for_the_restart_it_depends_on() {
        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (core, _) = core_open_to_websites(&tmp).await;

        let closed = json!({ "rpc-allow-origin-all": false });
        let restarted = AtomicBool::new(false);
        tokio::join!(
            async {
                assert!(core.save_preference(closed.clone(), true).await.unwrap());
                restarted.store(true, Ordering::SeqCst);
            },
            async {
                assert!(!core.save_preference(closed.clone(), true).await.unwrap());
                assert!(restarted.load(Ordering::SeqCst));
            }
        );
        let _ = core.stop_engine().await;
    }

    #[tokio::test]
    async fn a_save_during_an_engine_start_still_closes_website_access() {
        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (core, _) = core_open_to_websites(&tmp).await;
        core.stop_engine().await.unwrap();

        let closed = json!({ "rpc-allow-origin-all": false });
        let (started, saved) =
            tokio::join!(core.start_engine(), core.save_preference(closed, true));
        started.unwrap();
        assert!(saved.unwrap());

        let live = engine::startup_snapshot().unwrap();
        assert_eq!(live[ALLOW_ORIGIN_ALL_KEY], json!(false));
        let _ = core.stop_engine().await;
    }

    #[tokio::test]
    async fn a_failed_restart_does_not_reopen_website_access() {
        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (core, free_port) = core_open_to_websites(&tmp).await;

        let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let taken_port = taken.local_addr().unwrap().port();
        let closed = json!({ "rpc-allow-origin-all": false, "rpc-listen-port": taken_port });
        core.save_preference(closed, true).await.unwrap_err();

        let cfg = core.get_config().unwrap();
        assert_eq!(cfg["rpc-listen-port"], json!(free_port));
        assert_eq!(cfg["rpc-allow-origin-all"], json!(false));
        let _ = core.stop_engine().await;
    }

    #[tokio::test]
    async fn history_and_favorite_directories_stay_disjoint_and_removable() {
        let tmp = tempfile::tempdir().unwrap();
        let core =
            RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false)
                .unwrap();
        core.record_history_directory("/tmp/dir-a").await.unwrap();
        core.record_history_directory("/tmp/dir-b").await.unwrap();
        assert!(core.toggle_favorite_directory("/tmp/dir-a").await.unwrap());
        let cfg = core.get_config().unwrap();
        assert_eq!(cfg["favorite-directories"], json!(["/tmp/dir-a"]));
        assert_eq!(cfg["history-directories"], json!(["/tmp/dir-b"]));

        core.record_history_directory("/tmp/dir-a").await.unwrap();
        let cfg = core.get_config().unwrap();
        assert_eq!(cfg["history-directories"], json!(["/tmp/dir-b"]));

        core.remove_history_directory("/tmp/dir-a").await.unwrap();
        let cfg = core.get_config().unwrap();
        assert_eq!(cfg["favorite-directories"], json!([]));

        assert!(core.toggle_favorite_directory("/tmp/dir-b").await.unwrap());
        assert!(!core.toggle_favorite_directory("/tmp/dir-b").await.unwrap());
        let cfg = core.get_config().unwrap();
        assert_eq!(cfg["favorite-directories"], json!([]));
        assert_eq!(cfg["history-directories"], json!(["/tmp/dir-b"]));
    }

    #[test]
    fn infers_out_name_from_uri() {
        assert_eq!(
            infer_out_from_uri("https://example.com/files/my%20archive.zip?token=1"),
            "my archive.zip"
        );
        let fallback = infer_out_from_uri("https://example.com/download?id=42");
        assert!(fallback.starts_with("download-"));
        assert_eq!(fallback.len(), "download-".len() + 8);
    }

    #[test]
    fn a_job_that_hangs_does_not_hold_up_the_end() {
        let tmp = tempfile::tempdir().unwrap();
        let paths = AppPaths::with_root(tmp.path().to_path_buf());
        let core = RisukoCore::boot_with_paths(paths, false).unwrap();
        let (started, has_started) = std::sync::mpsc::channel();
        core.runtime_handle().spawn_blocking(move || {
            started.send(()).unwrap();
            std::thread::sleep(Duration::from_secs(60));
        });
        has_started.recv().unwrap();
        let dropped = std::time::Instant::now();
        drop(core);
        assert!(dropped.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn uninitialized_torrent_cleanup_keeps_preexisting_files_and_folders() {
        let dir = tempfile::tempdir().unwrap();
        let single = dir.path().join("existing.iso");
        std::fs::write(&single, b"keep single").unwrap();
        let pack = dir.path().join("Pack");
        let empty = pack.join("empty");
        std::fs::create_dir_all(&empty).unwrap();
        let a = pack.join("a.bin");
        let b = pack.join("b.bin");
        std::fs::write(&a, b"keep a").unwrap();
        std::fs::write(&b, b"keep b").unwrap();

        let single_plan = plan_file_cleanup(json!({
            "dir": dir.path().to_string_lossy(),
            "kind": "torrent",
            "status": "error",
            "btFilesInitialized": false,
            "bittorrent": { "info": { "name": "existing.iso" } },
            "files": [{ "path": single.to_string_lossy() }],
        }));
        let multi_plan = plan_file_cleanup(json!({
            "dir": dir.path().to_string_lossy(),
            "kind": "torrent",
            "status": "error",
            "btFilesInitialized": false,
            "bittorrent": { "info": { "name": "Pack" } },
            "files": [
                { "path": a.to_string_lossy() },
                { "path": b.to_string_lossy() },
            ],
        }));

        assert!(own_final_names(&single_plan).is_empty());
        assert!(!single_plan.replaces_files);
        assert!(own_final_names(&multi_plan).is_empty());
        assert!(multi_plan.root_folder.is_none());
        assert!(multi_plan.empty_subdirs.is_empty());
        assert!(!multi_plan.replaces_files);

        let mut removed = Vec::new();
        let err = trash_deleted_files(
            engine::UsedPaths::default,
            &[single_plan, multi_plan],
            |paths| {
                removed.extend_from_slice(paths);
                Ok(())
            },
        );
        assert_eq!(err, None);
        assert!(removed.is_empty());
        assert!(single.exists());
        assert!(a.exists() && b.exists() && empty.exists() && pack.exists());
    }

    #[tokio::test]
    async fn seed_in_place_torrent_protects_earlier_completed_download() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let seed_plan = plan_file_cleanup(json!({
            "kind": "torrent",
            "status": "active",
            "seeder": "true",
            "seedInPlace": true,
            "btFilesInitialized": true,
            "infoHash": "abcd",
            "createdAt": "2000",
        }));
        assert!(!seed_plan.replaces_files);

        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (core, _) = core_open_to_websites(&tmp).await;
        let content = vec![5u8; 32_768];
        let payload = content.clone();
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = server.accept().await {
                let mut req = [0u8; 1024];
                let _ = stream.read(&mut req).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&payload).await;
                let _ = stream.shutdown().await;
            }
        });

        let dl_dir = tmp.path().join("dl");
        std::fs::create_dir_all(&dl_dir).unwrap();
        let http_opts = json!({
            "dir": dl_dir.to_string_lossy(),
            "out": "movie.bin",
            "split": "1",
        });
        let http_gid = core
            .add_uri(
                vec![format!("http://{addr}/movie.bin")],
                None,
                Some(http_opts),
            )
            .await
            .unwrap()
            .remove(0);
        let mgr = engine::get_manager().await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let st = mgr.tell_status_detail(&http_gid).await.unwrap();
            if st["status"] == "complete" {
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "http never finished"
            );
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let movie = dl_dir.join("movie.bin");
        assert!(movie.exists());

        let torrent_out = tmp.path().join("torrents");
        std::fs::create_dir_all(&torrent_out).unwrap();
        let request = serde_json::from_value(json!({
            "path": movie,
            "outputDir": torrent_out,
            "version": "v1",
            "pieceLength": 16_384,
        }))
        .unwrap();
        let torrent = core
            .create_torrent("seed-in-place".into(), request, |_| {})
            .await
            .unwrap()
            .output;
        tokio::time::sleep(Duration::from_millis(5)).await;
        let bt_opts = json!({
            "dir": dl_dir.to_string_lossy(),
            "risuko-seed-in-place": true,
            "keep-seeding": "true",
        });
        let bt_gid = core
            .add_torrent_files(vec![torrent], Some(bt_opts))
            .await
            .unwrap()
            .remove(0)
            .gid
            .unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
        loop {
            let st = mgr.tell_status_detail(&bt_gid).await.unwrap();
            if st["btFilesInitialized"] == json!(true)
                && (st["seeder"] == "true" || st["status"] == "complete")
            {
                assert_eq!(st["seedInPlace"], json!(true));
                break;
            }
            assert!(
                tokio::time::Instant::now() < deadline,
                "bt never seeded: {st}"
            );
            tokio::time::sleep(Duration::from_millis(15)).await;
        }

        core.remove_task(&bt_gid, true).await.unwrap();
        assert!(movie.exists());
        assert_eq!(std::fs::read(&movie).unwrap(), content);
        let _ = core.stop_engine().await;
    }

    #[test]
    fn deleting_torrent_named_with_part_suffix_keeps_unrelated_stem() {
        let dir = tempfile::tempdir().unwrap();
        let unrelated = dir.path().join("Release");
        std::fs::create_dir(&unrelated).unwrap();
        std::fs::write(unrelated.join("keep.txt"), b"user").unwrap();
        let folder = dir.path().join("Release.part");
        std::fs::create_dir(&folder).unwrap();
        let a = folder.join("a.bin");
        let b = folder.join("b.bin");
        std::fs::write(&a, b"1").unwrap();
        std::fs::write(&b, b"2").unwrap();

        let plan = plan_file_cleanup(json!({
            "dir": dir.path().to_string_lossy(),
            "kind": "torrent",
            "status": "complete",
            "bittorrent": { "info": { "name": "Release.part" } },
            "files": [
                { "path": a.to_string_lossy() },
                { "path": b.to_string_lossy() },
            ],
        }));

        let err = trash_deleted_files(engine::UsedPaths::default, &[plan], |paths| {
            for path in paths {
                if path.is_dir() {
                    std::fs::remove_dir_all(path).unwrap();
                } else {
                    std::fs::remove_file(path).unwrap();
                }
            }
            Ok(())
        });

        assert_eq!(err, None);
        assert!(!folder.exists());
        assert!(unrelated.exists());
        assert!(unrelated.join("keep.txt").exists());
    }

    #[test]
    fn busy_torrent_folder_keeps_unrelated_part_sibling_and_deletes_own_files() {
        let dir = tempfile::tempdir().unwrap();
        let pack = dir.path().join("Pack");
        std::fs::create_dir(&pack).unwrap();
        let pack_part = dir.path().join("Pack.part");
        std::fs::write(&pack_part, b"unrelated sibling").unwrap();
        let mine1 = pack.join("mine1.bin");
        let mine2 = pack.join("mine2.bin");
        let theirs = pack.join("theirs.bin");
        for path in [&mine1, &mine2, &theirs] {
            std::fs::write(path, b"data").unwrap();
        }

        let plan = plan_file_cleanup(json!({
            "dir": dir.path().to_string_lossy(),
            "kind": "torrent",
            "status": "complete",
            "bittorrent": { "info": { "name": "Pack" } },
            "files": [
                { "path": mine1.to_string_lossy() },
                { "path": mine2.to_string_lossy() },
            ],
        }));
        let others = || engine::UsedPaths {
            unfinished: vec![theirs.to_string_lossy().into_owned()],
            ..Default::default()
        };
        let err = trash_deleted_files(others, &[plan], |paths| {
            for path in paths {
                if path.is_dir() {
                    std::fs::remove_dir_all(path).unwrap();
                } else {
                    std::fs::remove_file(path).unwrap();
                }
            }
            Ok(())
        });

        assert_eq!(err, None);
        assert!(pack.exists());
        assert!(pack_part.exists());
        assert!(theirs.exists());
        assert!(!mine1.exists());
        assert!(!mine2.exists());
    }

    #[tokio::test]
    async fn active_part_claim_inside_torrent_folder_protects_folder_from_whole_trash() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (core, _) = core_open_to_websites(&tmp).await;
        let pack = tmp.path().join("Pack");
        std::fs::create_dir_all(&pack).unwrap();
        let mine1 = pack.join("mine1.bin");
        let mine2 = pack.join("mine2.bin");
        std::fs::write(&mine1, b"1").unwrap();
        std::fs::write(&mine2, b"2").unwrap();

        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        let server_task = tokio::spawn(async move {
            if let Ok((mut stream, _)) = server.accept().await {
                let mut req = [0u8; 1024];
                let _ = stream.read(&mut req).await;
                let answer = "HTTP/1.1 200 OK\r\nContent-Length: 1000\r\n\r\ndata";
                let _ = stream.write_all(answer.as_bytes()).await;
                std::future::pending::<()>().await;
            }
        });

        let opts = json!({
            "dir": pack.to_string_lossy(),
            "out": "other.bin",
            "split": "1",
        });
        let http_gid = core
            .add_uri(vec![format!("http://{addr}/other.bin")], None, Some(opts))
            .await
            .unwrap()
            .remove(0);

        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !engine::is_part_claimed_within(&pack) {
            assert!(tokio::time::Instant::now() < deadline, "part never claimed");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }

        let plan = plan_file_cleanup(json!({
            "dir": tmp.path().to_string_lossy(),
            "kind": "torrent",
            "status": "complete",
            "bittorrent": { "info": { "name": "Pack" } },
            "files": [
                { "path": mine1.to_string_lossy() },
                { "path": mine2.to_string_lossy() },
            ],
        }));
        let err = trash_deleted_files(engine::UsedPaths::default, &[plan], |paths| {
            for path in paths {
                if path.is_dir() {
                    std::fs::remove_dir_all(path).unwrap();
                } else {
                    std::fs::remove_file(path).unwrap();
                }
            }
            Ok(())
        });

        assert_eq!(err, None);
        assert!(pack.exists());
        assert!(pack.join("other.bin.part").exists());
        assert!(!mine1.exists());
        assert!(!mine2.exists());

        let _ = core.remove_task(&http_gid, false).await;
        server_task.abort();
        let _ = core.stop_engine().await;
    }

    #[tokio::test]
    async fn single_file_task_finishing_before_remove_deletes_final_file() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let dir = tempfile::tempdir().unwrap();
        let synthetic = dir.path().join("raced.bin");
        std::fs::write(&synthetic, b"0123456789").unwrap();
        let mut active_task = json!({
            "dir": dir.path().to_string_lossy(),
            "kind": "http",
            "status": "active",
            "completedLength": "0",
            "files": [{
                "path": format!("{}.part", synthetic.to_string_lossy()),
                "length": "10",
                "completedLength": "0",
            }],
        });
        let stopped_task = json!({
            "status": "removed",
            "completedBeforeRemove": true,
            "completedLength": "10",
            "files": [{
                "path": synthetic.to_string_lossy(),
                "length": "10",
                "completedLength": "10",
            }],
        });
        merge_stopped_task_detail(&mut active_task, stopped_task);
        let plan = plan_file_cleanup(active_task);
        assert_eq!(own_final_names(&plan), std::slice::from_ref(&synthetic));
        assert!(plan.replaces_files);
        let err = trash_deleted_files(engine::UsedPaths::default, &[plan], |paths| {
            for path in paths {
                std::fs::remove_file(path).unwrap();
            }
            Ok(())
        });
        assert_eq!(err, None);
        assert!(!synthetic.exists());

        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (core, _) = core_open_to_websites(&tmp).await;
        let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = server.local_addr().unwrap();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = server.accept().await {
                let mut req = [0u8; 1024];
                let _ = stream.read(&mut req).await;
                let answer =
                    "HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\ndone";
                let _ = stream.write_all(answer.as_bytes()).await;
                let _ = stream.shutdown().await;
            }
        });
        let opts = json!({
            "dir": tmp.path().to_string_lossy(),
            "out": "done.bin",
            "split": "1",
        });
        let gid = core
            .add_uri(vec![format!("http://{addr}/done.bin")], None, Some(opts))
            .await
            .unwrap()
            .remove(0);
        let mgr = engine::get_manager().await.unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let st = mgr.tell_status_detail(&gid).await.unwrap();
            if st["status"] == "complete" {
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "never completed");
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        let done = tmp.path().join("done.bin");
        assert!(done.exists());

        mgr.remove(&gid).await.unwrap();
        assert_eq!(
            mgr.tell_status_detail(&gid).await.unwrap()["completedBeforeRemove"],
            json!(true)
        );
        core.remove_task(&gid, true).await.unwrap();
        assert!(!done.exists());
        let _ = core.stop_engine().await;
    }

    #[tokio::test]
    async fn auto_retry_transitions_emit_global_stat_updates() {
        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (core, _) = core_open_to_websites(&tmp).await;
        core.save_preference(
            json!({
                "auto-retry": true,
                "auto-retry-interval": 1,
                "auto-retry-max-attempts": 5,
            }),
            true,
        )
        .await
        .unwrap();
        tokio::time::sleep(Duration::from_millis(1200)).await;
        let mut events = core.subscribe_lossless();
        let wait_retrying = async |events: &mut tokio::sync::mpsc::UnboundedReceiver<CoreEvent>,
                                   expected: u64| {
            tokio::time::timeout(Duration::from_secs(8), async {
                loop {
                    if let Some(CoreEvent::GlobalStatUpdated { num_retrying, .. }) =
                        events.recv().await
                    {
                        if num_retrying == expected {
                            break;
                        }
                    }
                }
            })
            .await
        };

        assert!(core.policies.maybe_schedule_auto_retry(
            "gone-1",
            "503",
            "",
            &core.runtime_handle(),
        ));
        assert!(wait_retrying(&mut events, 1).await.is_ok());
        assert!(wait_retrying(&mut events, 0).await.is_ok());

        core.save_preference(json!({ "auto-retry-interval": 60 }), true)
            .await
            .unwrap();
        assert!(core.policies.maybe_schedule_auto_retry(
            "gone-2",
            "503",
            "",
            &core.runtime_handle(),
        ));
        assert!(wait_retrying(&mut events, 1).await.is_ok());

        core.save_preference(json!({ "auto-retry": false }), true)
            .await
            .unwrap();
        assert!(wait_retrying(&mut events, 0).await.is_ok());
        let _ = core.stop_engine().await;
    }

    #[tokio::test]
    async fn fast_paused_check_does_not_count_disk_bytes_or_leave_stale_checked_entry() {
        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (core, _) = core_open_to_websites(&tmp).await;
        let movie = tmp.path().join("movie.bin");
        let content = vec![7u8; 300_000];
        std::fs::write(&movie, &content).unwrap();
        let request = serde_json::from_value(json!({
            "path": movie,
            "outputDir": tmp.path(),
            "version": "v1",
            "pieceLength": 16_384,
        }))
        .unwrap();
        let torrent = core
            .create_torrent("fast-check".into(), request, |_| {})
            .await
            .unwrap()
            .output;
        let options = json!({ "pause": "true", "dir": tmp.path(), "keep-seeding": "false" });
        let gid = core
            .add_torrent_files(vec![torrent], Some(options))
            .await
            .unwrap()
            .remove(0)
            .gid
            .unwrap();

        let mut damaged = content.clone();
        damaged[40_000] = 0;
        std::fs::write(&movie, &damaged).unwrap();

        let mut events = core.subscribe_lossless();
        core.check_task_files(&gid).await.unwrap();
        let checked = tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                if let Some(CoreEvent::FilesChecked(found)) = events.recv().await {
                    if found.gid == gid {
                        break found;
                    }
                }
            }
        })
        .await
        .expect("check event missing");
        assert!(checked.paused);
        assert_eq!(checked.missing, 16_384);

        let monthly_total = async || {
            core.stats
                .with_store(|store| {
                    store
                        .monthly
                        .values()
                        .flat_map(std::collections::BTreeMap::values)
                        .copied()
                        .sum::<u64>()
                })
                .await
        };
        assert_eq!(monthly_total().await, 0);
        let baseline = core
            .stats
            .with_store(|store| store.baselines[&gid].completed_length)
            .await;
        assert_eq!(baseline, 300_000 - 16_384);

        core.policies
            .record_active_samples(&[json!({
                "gid": gid,
                "kind": "torrent",
                "totalLength": "300000",
                "completedLength": "300000",
            })])
            .await;
        core.policies.flush_stats().await;
        assert_eq!(monthly_total().await, 16_384);

        core.policies
            .record_active_samples(&[json!({
                "gid": "missing-gid",
                "kind": "http",
                "totalLength": "100",
                "completedLength": "50",
            })])
            .await;
        core.policies.flush_stats().await;
        assert!(core.check_task_files("missing-gid").await.is_err());
        core.policies
            .record_active_samples(&[json!({
                "gid": "missing-gid",
                "kind": "http",
                "totalLength": "100",
                "completedLength": "80",
            })])
            .await;
        core.policies.flush_stats().await;
        assert_eq!(monthly_total().await, 16_384 + 30);

        core.stats.clear().await.unwrap();
        core.policies
            .record_active_samples(&[json!({
                "gid": gid,
                "kind": "torrent",
                "totalLength": "300000",
                "completedLength": "100000",
            })])
            .await;
        core.policies.flush_stats().await;
        assert_eq!(monthly_total().await, 0);
        core.policies.handle_engine_event(
            &core.runtime_handle(),
            "engine:bt-files-checked",
            json!({ "gid": gid, "missing": 16_384, "paused": true }),
        );
        let checked_again = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Some(CoreEvent::FilesChecked(found)) = events.recv().await {
                    if found.gid == gid {
                        break found;
                    }
                }
            }
        })
        .await
        .expect("rpc check event missing");
        assert!(checked_again.paused);
        assert_eq!(monthly_total().await, 0);
        let _ = core.stop_engine().await;
    }

    #[tokio::test]
    async fn start_engine_is_idempotent_when_already_running() {
        let _turn = ENGINE_TESTS.lock().await;
        let tmp = tempfile::tempdir().unwrap();
        let (core, _) = core_open_to_websites(&tmp).await;
        let mgr_before = engine::get_manager().await.unwrap();
        let options = json!({ "pause": "true", "dir": tmp.path().to_string_lossy() });
        core.add_uri(vec!["http://127.0.0.1:1/a.bin".into()], None, Some(options))
            .await
            .unwrap();
        core.save_preference(json!({ "resume-all-when-app-launched": true }), true)
            .await
            .unwrap();
        let mut events = core.subscribe_lossless();

        core.start_engine().await.unwrap();

        let mgr_after = engine::get_manager().await.unwrap();
        assert!(Arc::ptr_eq(&mgr_before, &mgr_after));
        assert_eq!(
            parse_u64(mgr_after.get_global_stat().await.get("numPaused")),
            1
        );
        while let Ok(ev) = events.try_recv() {
            assert!(!matches!(
                ev,
                CoreEvent::TaskListChanged | CoreEvent::MissedSchedules { .. }
            ));
        }
        let _ = core.stop_engine().await;
    }

    #[tokio::test]
    async fn reset_sync_state_clears_stats_pacing() {
        let (addr, seen) = sync_server(500).await;
        let tmp = tempfile::tempdir().unwrap();
        let core = core_syncing(&tmp, addr, json!(["stats"])).await;
        let baselines: Map<String, Value> = (0..2_000u64)
            .map(|i| {
                let baseline = json!({ "completedLength": i, "kind": "http", "seenMinute": 1 });
                (format!("{i:016x}"), baseline)
            })
            .collect();
        core.stats
            .merge(json!({ "version": 2, "baselines": baselines, "monthly": {}, "speed": {} }))
            .await
            .unwrap();

        core.mark_stats_changed_for_sync();
        tokio::time::timeout(Duration::from_secs(10), async {
            while seen.lock().unwrap().is_empty() {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap();
        assert!(core.sync_http.stats_push_wait() > Duration::ZERO);

        core.reset_sync_state();
        assert_eq!(core.sync_http.stats_push_wait(), Duration::ZERO);
    }
}
