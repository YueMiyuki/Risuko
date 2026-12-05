use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use risuko_engine::config::ConfigManager;
use risuko_engine::engine;
use risuko_engine::engine::manager::{media_downloads_supported, uri_kind, UriKind};
use risuko_engine::engine::options::EngineOptions;
use risuko_engine::engine::stats::{DownloadStatsManager, DownloadStatsQuery, DownloadStatsView};
use risuko_engine::engine::task::TaskPatch;
use risuko_engine::engine::upload::{UploadRule, UploadSinkManager, UploadSinkRecord};
use risuko_engine::engine::usenet::{UsenetCredentials, UsenetProviderProfile};
use risuko_engine::traits::StorageBackend;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::broadcast;

use crate::cloud_auth::{
    AuthStateSnapshot, CloudAuthClient, LinkLoginOutcome, ServerAuthConfig, SyncUser,
    DEFAULT_SYNC_SERVER_URL,
};
use crate::cloud_sync::{
    keep_local_sync_secrets, merge_usenet_category_for_apply, pick_declared_keys,
    plan_category_sync, without_sync_secrets, CloudSyncHttp, SyncReport, SyncSide, SyncStep,
    STATS_CATEGORY,
};
use crate::completion_script::{run_script, ApprovalStore, ScriptPair, ScriptRunResult};
use crate::config_keys::{
    all_sync_category_ids, categories_for_key, is_startup_only_key, is_system_key, is_user_key,
    EFFECTIVE_SYNC_CATEGORIES,
};
use crate::cookie_ops::{self, CookieEntryView, ImportedCookies, RetryWithCookiesPayload};
use crate::health::{self, HealthPlatformContext, HealthReport};
use crate::i18n::I18n;
use crate::logging::{self, LogFileSummary, LogReadResult};
use crate::paths::AppPaths;
use crate::preferences::{
    merge_tracker_lists, p2p_profile_value, prepare_preference_patch, record_history_directory,
    toggle_favorite_directory, TrackerCache, LIVE_TASK_OPTION_KEYS,
};
use crate::runtime_policies::{
    parse_u64, task_display_name, CoreEvent, CoreEventSink, RuntimePolicies,
};
use crate::search_index::{search_preferences, PreferenceSearchEntry};
use crate::share_service::{ResolvedShareSession, ShareService, ShareTransfer};
use crate::storage::AppStorage;
use crate::torrent_ops::{
    self, CreateTorrentProgress, CreateTorrentRequest, CreateTorrentResult, ResolvedTorrentPayload,
    TorrentCreateState, TorrentSourceInfo, TEMP_DOWNLOAD_SUFFIX,
};
use crate::upload_ops;
use crate::usenet_ops::{self, VaultCredentialResolver};
use crate::utils::format::parse_bitfield_grid;
use crate::utils::speed_limit::{effective_global_speed_options, EngineMode};
use crate::utils::trash_targets::{empty_subdirs_for_task, trash_targets_for_task};
use crate::vault::VaultManager;

const LEGACY_SESSION_FILENAME: &str = "download.session";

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
    pub scheduled: usize,
    pub completed: usize,
    pub stopped: usize,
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
    runtime: tokio::runtime::Runtime,
    pub paths: AppPaths,
    pub log_dir: PathBuf,
    _log_guard: Option<tracing_appender::non_blocking::WorkerGuard>,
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
    pub is_quitting: AtomicBool,
    pub last_clipboard_self_write: Mutex<Option<String>>,
}

impl RisukoCore {
    pub fn boot_desktop() -> Result<Arc<Self>, String> {
        Self::boot_with_paths(AppPaths::resolve_desktop(), true)
    }

    pub fn boot_android(files_dir: PathBuf, cache_dir: PathBuf) -> Result<Arc<Self>, String> {
        Self::boot_with_paths(AppPaths::for_android(files_dir, cache_dir), true)
    }

    pub fn boot_with_paths(paths: AppPaths, init_log: bool) -> Result<Arc<Self>, String> {
        paths.ensure_dirs()?;
        let workers = std::thread::available_parallelism()
            .map(|n| n.get().clamp(2, 6))
            .unwrap_or(4);
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(workers)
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

        let (share, mut share_rx) = ShareService::new(paths.cache_dir.join("share"), || {});

        let pending_login_path = paths.config_dir.join("pending-login.json");
        let core = Arc::new(Self {
            runtime,
            paths,
            log_dir,
            _log_guard: log_guard,
            config,
            stats,
            upload_sinks,
            vault,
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
            is_quitting: AtomicBool::new(false),
            last_clipboard_self_write: Mutex::new(None),
        });

        let share_bg = share;
        let policies_bg = policies;
        core.runtime.spawn(async move {
            while let Some(env) = share_rx.recv().await {
                share_bg.apply_event(env);
                policies_bg.emit(CoreEvent::ShareUpdated);
            }
        });

        Ok(core)
    }

    pub fn runtime_handle(&self) -> tokio::runtime::Handle {
        self.runtime.handle().clone()
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CoreEvent> {
        self.policies.subscribe()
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
        let resolver = Arc::new(VaultCredentialResolver::with_config_dir(
            self.vault.clone(),
            self.paths.config_dir.clone(),
        ));
        engine::set_usenet_credential_resolver(resolver).await;

        let guard = engine::saved_login::SecretsLoading::begin();
        let sinks = self.upload_sinks.clone();
        let vault = self.vault.clone();
        self.runtime.spawn(async move {
            let _guard = guard;
            upload_ops::rehydrate_upload_sinks(&sinks, &vault).await;
        });

        let config_snapshot = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            ConfigManager::with_dir(cfg.config_dir().to_path_buf()).map_err(|e| e.to_string())?
        };
        let sink: Arc<dyn risuko_engine::traits::EventSink> = Arc::new(CoreEventSink::new(
            self.policies.clone(),
            self.runtime.handle().clone(),
        ));
        engine::start_engine(&config_snapshot, sink, Some(self.upload_sinks.clone()))
            .await
            .map_err(|e| e.to_string())?;

        let (resume_all, mode, system_cfg) = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            let resume = cfg
                .get_user_config()
                .get("resume-all-when-app-launched")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let mode = EngineMode::from_config(cfg.get_user_config());
            (resume, mode, cfg.get_system_config().clone())
        };
        if let Some(mgr) = engine::get_manager().await {
            let speed_opts = effective_global_speed_options(mode, &system_cfg);
            mgr.change_global_option(speed_opts).await;
            if resume_all {
                let _ = mgr.unpause_all().await;
            }
            let stat = mgr.get_global_stat().await;
            if parse_u64(stat.get("numActive")) > 0 || parse_u64(stat.get("numWaiting")) > 0 {
                self.policies.ensure_active_sampler(&self.runtime_handle());
            }
            let missed = self.get_missed_schedules().await.unwrap_or_default();
            if !missed.is_empty() {
                let gids = missed
                    .iter()
                    .filter_map(|t| t.get("gid").and_then(Value::as_str).map(str::to_string))
                    .collect();
                self.policies.emit(CoreEvent::MissedSchedules { gids });
            }
        }

        if self.auth.token().is_some() {
            let this = self.clone();
            self.runtime.spawn(async move {
                let _ = this.auth.fetch_server_config().await;
                if this.auth.fetch_me().await.is_ok() {
                    this.policies.emit(CoreEvent::AuthChanged);
                }
            });
        }
        Ok(())
    }

    pub async fn stop_engine(&self) -> Result<(), String> {
        self.policies.cancel_shutdown_countdown();
        self.policies.flush_stats().await;
        match tokio::time::timeout(Duration::from_secs(15), engine::stop_engine()).await {
            Ok(res) => res.map_err(|e| e.to_string()),
            Err(_) => {
                tracing::warn!("Timed out stopping engine");
                Ok(())
            }
        }
    }

    pub async fn restart_engine(self: &Arc<Self>) -> Result<(), String> {
        self.stop_engine().await?;
        tokio::time::sleep(Duration::from_millis(500)).await;
        self.start_engine().await
    }

    pub async fn reset_session(self: &Arc<Self>) -> Result<(), String> {
        self.stop_engine().await?;
        let _ = std::fs::remove_file(self.paths.config_dir.join(engine::SESSION_FILENAME));
        let _ = std::fs::remove_file(self.paths.config_dir.join(LEGACY_SESSION_FILENAME));
        let _ = std::fs::remove_dir_all(self.paths.config_dir.join("usenet-manifests"));
        self.start_engine().await
    }

    pub async fn factory_reset(self: &Arc<Self>) -> Result<(), String> {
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

        self.stop_engine().await?;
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
        for id in usenet_ids {
            let _ = usenet_ops::remove_credentials(&self.paths.config_dir, &self.vault, &id);
        }
        for sink in self.upload_sinks.list_sinks().await {
            let _ = upload_ops::remove_sink(&self.upload_sinks, &self.vault, &sink.id).await;
        }
        self.approvals.clear();
        let _ = self.stats.clear().await;
        self.auth.clear_local();
        if let Ok(mut i18n) = self.i18n.lock() {
            *i18n = I18n::new("auto");
        }
        self.start_engine().await
    }

    pub fn get_config(&self) -> Result<Value, String> {
        let cfg = self.config.lock().map_err(|e| e.to_string())?;
        let mut merged = cfg.get_merged_config();
        if let Some(map) = merged.as_object_mut() {
            map.insert(
                "app-log-path".into(),
                Value::String(self.log_dir.to_string_lossy().into_owned()),
            );
            map.insert("vault-enabled".into(), Value::Bool(self.vault.enabled()));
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

        let needs_restart = system_updates.keys().any(|k| is_startup_only_key(k))
            || user_updates.keys().any(|k| is_startup_only_key(k));

        let (prev_sys, prev_usr, p2p_changed, locale_changed, server_url_changed, token_changed) = {
            let mut cfg = self.config.lock().map_err(|e| e.to_string())?;
            let prev_sys = cfg.get_system_config().clone();
            let prev_usr = cfg.get_user_config().clone();
            let prev_p2p = p2p_profile_value(&prev_sys, &prev_usr);

            if !skip_sync {
                mark_dirty_keys(&mut user_updates, &prev_usr, &system_updates);
            }
            if !system_updates.is_empty() {
                cfg.set_system_config_map(&system_updates)?;
            }
            if !user_updates.is_empty() {
                cfg.set_user_config_map(&user_updates)?;
            }
            let p2p_changed =
                prev_p2p != p2p_profile_value(cfg.get_system_config(), cfg.get_user_config());
            let locale_changed = user_updates
                .get("locale")
                .and_then(Value::as_str)
                .map(str::to_string);
            let server_url_changed = user_updates
                .get("cloud-sync-server-url")
                .and_then(Value::as_str)
                .map(str::to_string);
            let token_changed = user_updates.get("cloud-sync-token").cloned();
            (
                prev_sys,
                prev_usr,
                p2p_changed,
                locale_changed,
                server_url_changed,
                token_changed,
            )
        };

        if let Some(locale) = locale_changed {
            if let Ok(mut guard) = self.i18n.lock() {
                *guard = I18n::new(&locale);
            }
        }
        if let Some(url) = server_url_changed {
            self.auth.set_server_url(Some(&url));
        }
        if let Some(tok) = token_changed {
            self.auth.set_token(tok.as_str().map(str::to_string));
        }

        if p2p_changed {
            let reload_cfg = ConfigManager::with_dir(self.paths.config_dir.clone())
                .map_err(|e| e.to_string())?;
            if let Err(e) = engine::reload_p2p_profile(&reload_cfg).await {
                if let Ok(mut cfg) = self.config.lock() {
                    let _ = cfg.replace_config_maps(&prev_sys, &prev_usr);
                }
                return Err(e.to_string());
            }
        }

        let mut live_global_updates = system_updates.clone();
        for key in ["task-routing-rules", "file-category-dirs"] {
            if let Some(val) = user_updates.get(key) {
                live_global_updates.insert(key.to_string(), val.clone());
            }
        }

        if needs_restart {
            self.restart_engine().await?;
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

        if user_updates.contains_key("engine-mode")
            || system_updates.contains_key("max-overall-download-limit")
            || system_updates.contains_key("max-overall-upload-limit")
        {
            self.apply_engine_mode().await?;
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
        let mut hist = self.string_list_user_pref("history-directories");
        record_history_directory(&mut hist, dir);
        self.save_preference(json!({ "history-directories": hist }), false)
            .await?;
        Ok(())
    }

    pub async fn toggle_favorite_directory(self: &Arc<Self>, dir: &str) -> Result<bool, String> {
        let mut favs = self.string_list_user_pref("favorite-directories");
        let added = toggle_favorite_directory(&mut favs, dir);
        self.save_preference(json!({ "favorite-directories": favs }), false)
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
            "files",
            "errorCode",
            "errorMessage",
            "createdAt",
            "startAt",
            "scheduleMissed",
            "seeder",
            "seedingTime",
            "infoHash",
            "bittorrent",
            "numSeeders",
            "numPeers",
            "ed2kLink",
            "m3u8Link",
            "usenetStage",
            "usenetWarning",
            "usenetRepairFailure",
        ]
        .into_iter()
        .map(String::from)
        .collect();
        let active = mgr
            .tell_active(&summary_keys)
            .await
            .as_array()
            .cloned()
            .unwrap_or_default();
        let waiting = mgr
            .tell_waiting(0, usize::MAX, &summary_keys)
            .await
            .as_array()
            .cloned()
            .unwrap_or_default();
        let stopped = mgr
            .tell_stopped(0, usize::MAX, &summary_keys)
            .await
            .as_array()
            .cloned()
            .unwrap_or_default();
        let scheduled = mgr
            .tell_scheduled(0, usize::MAX, &summary_keys)
            .await
            .as_array()
            .cloned()
            .unwrap_or_default();
        let stat = mgr.get_global_stat().await;

        let mut completed = Vec::new();
        let mut other_stopped = Vec::new();
        for task in &stopped {
            if task.get("status").and_then(Value::as_str) == Some("complete") {
                completed.push(task.clone());
            } else {
                other_stopped.push(task.clone());
            }
        }

        let mut all =
            Vec::with_capacity(active.len() + waiting.len() + scheduled.len() + stopped.len());
        all.extend(active.iter().cloned());
        all.extend(waiting.iter().cloned());
        all.extend(scheduled.iter().cloned());
        all.extend(stopped.iter().cloned());

        let counts = TaskCounts {
            all: all.len(),
            active: active.len(),
            waiting: waiting.len(),
            scheduled: scheduled.len(),
            completed: completed.len(),
            stopped: other_stopped.len(),
        };

        let mut tags = BTreeSet::new();
        for t in &all {
            if let Some(tag) = t
                .get("tag")
                .or_else(|| t.get("routingLabel"))
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                tags.insert(tag.to_string());
            }
        }

        let mut tasks = match view {
            TaskViewFilter::All => all,
            TaskViewFilter::Active => active.clone(),
            TaskViewFilter::Waiting => waiting,
            TaskViewFilter::Scheduled => scheduled,
            TaskViewFilter::Completed => completed,
            TaskViewFilter::Stopped => other_stopped,
        };

        let q = filter_text.trim().to_ascii_lowercase();
        let tag_q = filter_tag.trim();
        if !q.is_empty() || !tag_q.is_empty() {
            tasks.retain(|t| {
                if !tag_q.is_empty() {
                    let task_tag = t
                        .get("tag")
                        .or_else(|| t.get("routingLabel"))
                        .and_then(Value::as_str)
                        .unwrap_or("");
                    if task_tag != tag_q {
                        return false;
                    }
                }
                if !q.is_empty() {
                    let gid = t.get("gid").and_then(Value::as_str).unwrap_or("");
                    let name = task_display_name(t, gid).to_ascii_lowercase();
                    return name.contains(&q) || gid.to_ascii_lowercase().contains(&q);
                }
                true
            });
        }

        match sort_by {
            TaskSortBy::Default => {}
            TaskSortBy::Name => {
                tasks.sort_by(|a, b| {
                    let na = task_display_name(a, "").to_ascii_lowercase();
                    let nb = task_display_name(b, "").to_ascii_lowercase();
                    na.cmp(&nb)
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

        Ok(TaskListSnapshot {
            tasks,
            counts,
            tags: tags.into_iter().collect(),
            download_speed: parse_u64(stat.get("downloadSpeed")),
            upload_speed: parse_u64(stat.get("uploadSpeed")),
            overall_progress,
        })
    }

    pub async fn task_detail(&self, gid: &str) -> Result<TaskDetailSnapshot, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let task = mgr.tell_status(gid, &[]).await?;
        let peers = mgr
            .get_peers(gid)
            .await
            .as_array()
            .cloned()
            .unwrap_or_default();
        let options = mgr
            .get_option(gid)
            .await
            .unwrap_or(Value::Object(Map::new()));
        let (download_history, upload_history) = self.policies.get_speed_history(gid);
        let bitfield = task.get("bitfield").and_then(Value::as_str).unwrap_or("");
        let num_pieces = parse_u64(task.get("numPieces")) as usize;
        let piece_grid = parse_bitfield_grid(bitfield, num_pieces, 128);
        Ok(TaskDetailSnapshot {
            task,
            peers,
            options,
            download_history,
            upload_history,
            piece_grid,
        })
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

        let is_mirror_bundle = cleaned_uris.len() > 1
            && outs.as_ref().is_none_or(|o| o.len() <= 1)
            && cleaned_uris.iter().all(|u| {
                matches!(uri_kind(u, &base_opts), UriKind::Http)
                    && !u.to_ascii_lowercase().ends_with(".nzb")
            });
        if is_mirror_bundle {
            let mut opts = base_opts.clone();
            if let Some(first_out) = outs
                .as_ref()
                .and_then(|o| o.first())
                .filter(|s| !s.trim().is_empty())
            {
                opts.insert("out".into(), Value::String(append_part_suffix(first_out)));
            }
            let gid = mgr.add_http_task(cleaned_uris, opts).await?;
            self.policies.ensure_active_sampler(&self.runtime_handle());
            return Ok(vec![gid]);
        }

        let mut gids = Vec::with_capacity(cleaned_uris.len());
        for (idx, uri) in cleaned_uris.into_iter().enumerate() {
            let mut opts = base_opts.clone();
            if let Some(custom_out) = outs
                .as_ref()
                .and_then(|o| o.get(idx))
                .filter(|s| !s.trim().is_empty())
            {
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
            }

            let lower = uri.to_ascii_lowercase();
            let path_part = lower.split(['?', '#']).next().unwrap_or(&lower);
            let gid = if (lower.starts_with("http://") || lower.starts_with("https://"))
                && path_part.ends_with(".nzb")
            {
                let bytes = engine::http::fetch_for_nzb(&uri, &opts).await?;
                mgr.add_nzb_task(bytes, opts).await?
            } else {
                match uri_kind(&uri, &opts) {
                    UriKind::Magnet => mgr.add_magnet_task(&uri, opts).await?,
                    UriKind::M3u8 => mgr.add_m3u8_task(&uri, opts).await?,
                    UriKind::Ed2k => mgr.add_ed2k_task(&uri, opts).await?,
                    UriKind::Ftp => mgr.add_ftp_task(&uri, opts).await?,
                    UriKind::Media => mgr.add_media_task(&uri, opts).await?,
                    UriKind::LegacyP2p(kind) => mgr.add_legacy_p2p_task(kind, &uri, opts).await?,
                    UriKind::Http => mgr.add_http_task(vec![uri], opts).await?,
                }
            };
            gids.push(gid);
        }
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(gids)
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
        for path in paths {
            let mut opts = base_opts.clone();
            if multi {
                opts.remove("out");
            }
            let res = async {
                let bytes = tokio::fs::read(&path).await.map_err(|e| e.to_string())?;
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
                Ok(gid) => results.push(BatchAddResult {
                    path,
                    gid: Some(gid),
                    error: None,
                }),
                Err(e) => results.push(BatchAddResult {
                    path,
                    gid: None,
                    error: Some(e),
                }),
            }
        }
        self.policies.ensure_active_sampler(&self.runtime_handle());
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
        for path in paths {
            let mut opts = base_opts.clone();
            let name = Path::new(&path)
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("download.nzb")
                .to_string();
            opts.insert("usenet-source-name".into(), Value::String(name));
            let res = async {
                let bytes = tokio::fs::read(&path).await.map_err(|e| e.to_string())?;
                mgr.add_nzb_task(bytes, opts).await
            }
            .await;
            match res {
                Ok(gid) => results.push(BatchAddResult {
                    path,
                    gid: Some(gid),
                    error: None,
                }),
                Err(e) => results.push(BatchAddResult {
                    path,
                    gid: None,
                    error: Some(e),
                }),
            }
        }
        self.policies.ensure_active_sampler(&self.runtime_handle());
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
        for path in paths {
            let mut opts = base_opts.clone();
            opts.remove("out");
            let res = async {
                let bytes = tokio::fs::read(&path).await.map_err(|e| e.to_string())?;
                mgr.add_metalink_task(bytes, opts).await
            }
            .await;
            match res {
                Ok(gid) => results.push(BatchAddResult {
                    path,
                    gid: Some(gid),
                    error: None,
                }),
                Err(e) => results.push(BatchAddResult {
                    path,
                    gid: None,
                    error: Some(e),
                }),
            }
        }
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(results)
    }

    pub async fn get_media_info(&self, url: &str, options: Option<Value>) -> Result<Value, String> {
        if !media_downloads_supported() {
            return Err("Media downloads are not supported on this platform".to_string());
        }
        let opts = match options.unwrap_or(Value::Object(Map::new())) {
            Value::Object(m) => m,
            _ => Map::new(),
        };
        let info = tokio::time::timeout(
            Duration::from_secs(30),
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
        Ok(json!({
            "files": result_files,
            "fileCount": file_count,
        }))
    }

    pub async fn pause_task(&self, gid: &str) -> Result<String, String> {
        self.policies.mark_ui_pause(gid);
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.pause(gid).await?;
        Ok(gid.to_string())
    }

    pub async fn unpause_task(&self, gid: &str) -> Result<String, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.unpause(gid).await?;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(gid.to_string())
    }

    pub async fn restart_task(&self, gid: &str) -> Result<String, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.restart_task(gid).await?;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(gid.to_string())
    }

    pub async fn remove_task(&self, gid: &str, delete_files: bool) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let task = mgr.tell_status(gid, &[]).await.ok();
        let status = task
            .as_ref()
            .and_then(|t| t.get("status").and_then(Value::as_str))
            .unwrap_or("");
        if matches!(status, "complete" | "error" | "removed") {
            let _ = mgr.remove_download_result(gid).await;
        } else {
            let _ = mgr.remove(gid).await;
            let _ = mgr.remove_download_result(gid).await;
        }
        let _ = mgr.save_session().await;
        if delete_files {
            if let Some(ref t) = task {
                let is_torrent = t.get("bittorrent").is_some();
                let allow_clean = is_torrent || status == "complete";
                let targets = trash_targets_for_task(t);
                let mut busy_paths = std::collections::HashSet::new();
                for target in &targets {
                    let clean = torrent_ops::strip_temp_download_suffix(target)
                        .unwrap_or_else(|| target.clone());
                    let part = format!("{clean}{TEMP_DOWNLOAD_SUFFIX}");
                    if engine::is_part_claimed(Path::new(&part))
                        || mgr
                            .is_path_claimed_by_other_task(gid, Path::new(&part))
                            .await
                    {
                        busy_paths.insert(PathBuf::from(&part));
                    }
                    if mgr
                        .is_path_claimed_by_other_task(gid, Path::new(&clean))
                        .await
                    {
                        busy_paths.insert(PathBuf::from(&clean));
                    }
                }
                for target in &targets {
                    let _ = torrent_ops::trash_task_file(target, allow_clean, |p| {
                        busy_paths.contains(p) || engine::is_part_claimed(p)
                    });
                }
                if is_torrent || targets.len() > 1 {
                    torrent_ops::prune_empty_dirs(&empty_subdirs_for_task(t));
                }
                let _ = torrent_ops::cleanup_torrent_sidecars_for_task(t);
            }
        }
        self.policies.emit(CoreEvent::TaskListChanged);
        Ok(())
    }

    pub async fn batch_pause(&self, gids: &[String]) -> Result<(), String> {
        for gid in gids {
            let _ = self.pause_task(gid).await;
        }
        Ok(())
    }

    pub async fn batch_resume(&self, gids: &[String]) -> Result<(), String> {
        for gid in gids {
            let _ = self.unpause_task(gid).await;
        }
        Ok(())
    }

    pub async fn batch_remove(&self, gids: &[String], delete_files: bool) -> Result<(), String> {
        for gid in gids {
            let _ = self.remove_task(gid, delete_files).await;
        }
        Ok(())
    }

    pub async fn pause_all(&self) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let active = mgr.tell_active(&["gid".into()]).await;
        if let Some(arr) = active.as_array() {
            for t in arr {
                if let Some(gid) = t.get("gid").and_then(Value::as_str) {
                    self.policies.mark_ui_pause(gid);
                }
            }
        }
        mgr.pause_all().await;
        Ok(())
    }

    pub async fn unpause_all(&self) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        mgr.unpause_all().await;
        self.policies.ensure_active_sampler(&self.runtime_handle());
        Ok(())
    }

    pub async fn purge_download_result(&self) -> Result<(), String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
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

    pub async fn get_missed_schedules(&self) -> Result<Vec<Value>, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let scheduled = mgr
            .tell_scheduled(0, 500, &[])
            .await
            .as_array()
            .cloned()
            .unwrap_or_default();
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        Ok(scheduled
            .into_iter()
            .filter(|t| {
                let start = parse_u64(t.get("scheduledAt").or_else(|| t.get("startAt")));
                start > 0 && start <= now_secs
            })
            .collect())
    }

    pub async fn update_task(&self, gid: &str, patch: Value) -> Result<Value, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let parsed: TaskPatch = serde_json::from_value(patch).map_err(|e| e.to_string())?;
        let out = mgr.update_task(gid, parsed).await?;
        self.policies.emit(CoreEvent::TaskListChanged);
        serde_json::to_value(out).map_err(|e| e.to_string())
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

    pub fn resolve_torrent_path(
        &self,
        path: &str,
        force_preview: bool,
        parent_path: Option<&str>,
        offset: usize,
        limit: Option<usize>,
    ) -> Result<ResolvedTorrentPayload, String> {
        torrent_ops::resolve_torrent_path(path, force_preview, parent_path, offset, limit)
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

    pub async fn list_browsers(&self) -> Vec<risuko_cookies::BrowserInfo> {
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
        platform.vault_enabled = self.vault.enabled();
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

    pub async fn sync_now(self: &Arc<Self>, force_restore: bool) -> Result<SyncReport, String> {
        let remote = self.sync_http.fetch_remote(&self.auth).await?;
        let selected = self.selected_sync_categories();
        let mut pushed = Vec::new();
        let mut pulled = Vec::new();
        let mut merged = Vec::new();

        let (mut timestamps, mut revs, mut dirty_map, full_cfg) = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            let u = cfg.get_user_config();
            let ts = parse_u64_map(u.get("cloud-sync-category-timestamps"));
            let rv = parse_u64_map(u.get("cloud-sync-category-revs"));
            let dk = parse_string_vec_map(u.get("cloud-sync-dirty-keys"));
            let merged_cfg = cfg
                .get_merged_config()
                .as_object()
                .cloned()
                .unwrap_or_default();
            (ts, rv, dk, merged_cfg)
        };

        for cat_id in selected {
            let local_data = if cat_id == STATS_CATEGORY {
                self.stats
                    .export()
                    .await
                    .as_object()
                    .cloned()
                    .unwrap_or_default()
            } else {
                pick_declared_keys(&cat_id, &full_cfg)
            };
            let remote_raw = remote
                .settings
                .get(&cat_id)
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let remote_declared = pick_declared_keys(&cat_id, &remote_raw);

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
                        timestamp: timestamps.get(&cat_id).copied(),
                        rev: revs.get(&cat_id).copied(),
                    },
                    SyncSide {
                        has_data: !remote_declared.is_empty(),
                        timestamp: remote.timestamps.get(&cat_id).copied(),
                        rev: remote.revs.get(&cat_id).copied(),
                    },
                    dirty_map.get(&cat_id).map(Vec::as_slice),
                )
            };

            match step {
                SyncStep::Skip => {}
                SyncStep::Pull => {
                    self.apply_synced_category(
                        &cat_id,
                        &local_data,
                        &remote_declared,
                        dirty_map.get(&cat_id).map(Vec::as_slice),
                    )
                    .await?;
                    if let Some(ts) = remote.timestamps.get(&cat_id) {
                        timestamps.insert(cat_id.clone(), *ts);
                    }
                    if let Some(rv) = remote.revs.get(&cat_id) {
                        revs.insert(cat_id.clone(), *rv);
                    }
                    dirty_map.insert(cat_id.clone(), Vec::new());
                    pulled.push(cat_id);
                }
                SyncStep::Push => {
                    let base_rev = revs.get(&cat_id).copied().unwrap_or(0);
                    let dirty_slice = dirty_map.get(&cat_id).map(Vec::as_slice);
                    let (ts, rev, merged_data) = self
                        .sync_http
                        .push_category(
                            &self.auth,
                            &cat_id,
                            without_sync_secrets(&cat_id, &local_data),
                            dirty_slice,
                            base_rev,
                        )
                        .await?;
                    if let Some(merged_conflict) = merged_data {
                        self.apply_synced_category(
                            &cat_id,
                            &local_data,
                            &merged_conflict,
                            dirty_slice,
                        )
                        .await?;
                    }
                    timestamps.insert(cat_id.clone(), ts);
                    revs.insert(cat_id.clone(), rev);
                    dirty_map.insert(cat_id.clone(), Vec::new());
                    pushed.push(cat_id);
                }
                SyncStep::Merge => {
                    let dirty_slice = dirty_map.get(&cat_id).map(Vec::as_slice);
                    let combined = crate::cloud_sync::merge_sync_conflict(
                        &cat_id,
                        &local_data,
                        &remote_declared,
                        dirty_slice,
                    );
                    self.apply_synced_category(&cat_id, &local_data, &combined, dirty_slice)
                        .await?;
                    let base_rev = remote.revs.get(&cat_id).copied().unwrap_or(0);
                    let (ts, rev, merged_data) = self
                        .sync_http
                        .push_category(
                            &self.auth,
                            &cat_id,
                            without_sync_secrets(&cat_id, &combined),
                            dirty_slice,
                            base_rev,
                        )
                        .await?;
                    if let Some(merged_conflict) = merged_data {
                        self.apply_synced_category(
                            &cat_id,
                            &local_data,
                            &merged_conflict,
                            dirty_slice,
                        )
                        .await?;
                    }
                    timestamps.insert(cat_id.clone(), ts);
                    revs.insert(cat_id.clone(), rev);
                    dirty_map.insert(cat_id.clone(), Vec::new());
                    merged.push(cat_id);
                }
            }
        }

        let last_sync_at = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        self.save_preference(
            json!({
                "cloud-sync-category-timestamps": timestamps,
                "cloud-sync-category-revs": revs,
                "cloud-sync-dirty-keys": dirty_map,
                "cloud-sync-last-at": last_sync_at,
            }),
            true,
        )
        .await?;

        Ok(SyncReport {
            pushed,
            pulled,
            merged,
            last_sync_at,
        })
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
        let mut to_save = if matches!(cat_id, "network" | "engine" | "tracker") {
            keep_local_sync_secrets(cat_id, local_data, incoming)
        } else {
            incoming.clone()
        };
        if cat_id == "usenet" {
            to_save = merge_usenet_category_for_apply(local_data, &to_save, dirty_keys);
        }
        self.save_preference(Value::Object(to_save), true).await?;
        Ok(())
    }

    fn selected_sync_categories(&self) -> Vec<String> {
        let valid: std::collections::HashSet<String> =
            all_sync_category_ids().into_iter().collect();
        let chosen = self.string_list_user_pref("cloud-sync-categories");
        if chosen.is_empty() {
            EFFECTIVE_SYNC_CATEGORIES
                .iter()
                .map(|c| c.id.clone())
                .collect()
        } else {
            chosen.into_iter().filter(|id| valid.contains(id)).collect()
        }
    }

    pub fn share_list(&self) -> Vec<ShareTransfer> {
        self.share.list_transfers()
    }

    pub async fn share_start_send(&self, paths: Vec<PathBuf>) -> Result<ShareTransfer, String> {
        let t = self.share.start_send(&self.auth, paths).await?;
        self.policies.emit(CoreEvent::ShareUpdated);
        Ok(t)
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
        let t = self
            .share
            .start_receive(&self.auth, session, dest_dir)
            .await?;
        self.policies.emit(CoreEvent::ShareUpdated);
        Ok(t)
    }

    pub async fn share_cancel(&self, id: &str) {
        self.share.cancel(&self.auth, id).await;
        self.policies.emit(CoreEvent::ShareUpdated);
    }

    pub fn share_remove(&self, id: &str) {
        self.share.cancel_in_runtime(self.runtime.handle(), id);
        self.share.remove_transfer(id);
        self.policies.emit(CoreEvent::ShareUpdated);
    }

    pub fn approve_completion_script(&self, command: &str, args: &str) -> Result<(), String> {
        self.approvals.approve(&ScriptPair::new(command, args))
    }

    pub fn decline_completion_script(&self, command: &str, args: &str) {
        self.approvals.decline(&ScriptPair::new(command, args));
    }

    pub async fn test_completion_script(
        &self,
        command: &str,
        args: &str,
        timeout_ms: Option<u64>,
    ) -> ScriptRunResult {
        run_script(
            command,
            args,
            "/tmp/risuko-test-file.bin",
            "0000000000000000000000000000000000000000",
            "complete",
            timeout_ms,
        )
        .await
    }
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

fn mark_dirty_keys(
    user_updates: &mut Map<String, Value>,
    prev_user: &Map<String, Value>,
    system_updates: &Map<String, Value>,
) {
    let mut dirty = parse_string_vec_map(prev_user.get("cloud-sync-dirty-keys"));
    let mut timestamps = parse_u64_map(prev_user.get("cloud-sync-category-timestamps"));
    let now_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let mut changed = false;

    for key in user_updates.keys().chain(system_updates.keys()) {
        for cat_id in categories_for_key(key) {
            let entry = dirty.entry(cat_id.clone()).or_default();
            if !entry.iter().any(|k| k == key) {
                entry.push(key.clone());
            }
            timestamps.insert(cat_id, now_ms);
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
}
