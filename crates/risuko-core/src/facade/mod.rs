use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use risuko_engine::config::ConfigManager;
use risuko_engine::engine;
use risuko_engine::engine::options::EngineOptions;
use risuko_engine::engine::stats::DownloadStatsManager;
use risuko_engine::engine::upload::UploadSinkManager;
use risuko_engine::traits::StorageBackend;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::{broadcast, mpsc};

use self::sync::clear_persisted_token_if_matches;
use crate::cloud_auth::{CloudAuthClient, DEFAULT_SYNC_SERVER_URL};
use crate::cloud_sync::CloudSyncHttp;
use crate::completion_script::ApprovalStore;
use crate::i18n::I18n;
use crate::logging;
use crate::paths::AppPaths;
use crate::preferences::TrackerCache;
use crate::runtime_policies::{
    parse_u64, task_display_name, CoreEvent, CoreEventSink, MissedScheduleItem, RuntimePolicies,
};
use crate::share_service::ShareService;
use crate::storage::AppStorage;
use crate::torrent_ops::TorrentCreateState;
use crate::usenet_ops::VaultCredentialResolver;
use crate::utils::speed_limit::{effective_global_speed_options, EngineMode};
use crate::vault::VaultManager;
use crate::{slsk_ops, upload_ops};

mod cleanup;
mod detail;
mod services;
mod settings;
mod sync;
mod tasks;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;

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
}

pub(crate) fn into_array(value: Value) -> Vec<Value> {
    match value {
        Value::Array(items) => items,
        _ => Vec::new(),
    }
}
