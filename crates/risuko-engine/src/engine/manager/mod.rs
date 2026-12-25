use super::cookie_store::CookieStore;
use super::counts::{GlobalStat, SCHEDULE_GRACE_SECS};
use super::ed2k::kad::{KadConfig, KadHealthSnapshot, KadLookupStatus, KadService, KadState};
use super::ed2k::share::{
    load_or_create_user_hash, remember_complete_file, verify_complete_file, ShareContext,
    ShareRegistry, SharedFile, UploadStats, VerifiedFile,
};
use super::ed2k::upload::{Ed2kUploader, UploadConfig};
use super::error_code::classify_error;
use super::events::{EngineEvent, EventBroadcaster};
use super::http;
use super::media;
use super::options::{json_bool, json_u64, parse_seed_ratio, EngineOptions, SeedGoal};
use super::part_claim::{claim_part, DeletedTasks, PartClaim, UsedPaths, RESERVED_PARTS_OPTION};
use super::routing::{resolve_routing, strip_part_suffix, TaskRoutingRule};
use super::session::SessionManager;
use super::speed_limiter::{parse_speed_limit, SpeedLimiter};
use super::task::{
    generate_gid, BeforeCheck, ChunkProgress, DownloadFile, DownloadTask, Ed2kKadTaskStatus,
    FileUri, M3u8StagingMigration, MirrorStat, PeerInfo, StatusKeys, TaskFileStamp, TaskKind,
    TaskPatch, TaskResumeRecord, TaskStatus, UpdateTaskOutcome, UriStatus,
};
use super::task::{
    UsenetRepairFailure, UsenetTaskData, UsenetTaskFile, UsenetTaskOptions, UsenetTaskSegment,
};
use super::torrent::{self, TorrentEngine};
use super::torrent_paths::{
    is_being_checked, known_metadata, NewTorrentPaths, ALREADY_REGISTERED, PATH_CONFLICT,
};
use super::upload::UploadFileSnapshot;
use super::usenet::UsenetProviderProfile;
use super::usenet_transport::{ProviderConnectionCapacityRegistry, ProviderConnectionLease};
use super::usenet_worker::UsenetEvent;
use risuko_bt::{FileScan, KnownFiles};
use serde_json::{Map, Value};
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

mod add;
mod ed2k_tasks;
mod edit;
mod load;
mod magnets;
mod metalink_tasks;
mod partials;
mod rechecks;
mod remove;
mod revlock;
mod schedule;
mod seeding;
mod soulseek;
mod status;
#[cfg(test)]
mod test_support;
mod tick;
mod torrents;
mod usenet_tasks;
mod workers;

pub use add::{media_downloads_supported, uri_kind, UriKind};
pub(super) use revlock::RevLock;
pub(super) use torrents::saved_torrent_path_in;
pub use torrents::seeds_in_place;

use add::*;
use ed2k_tasks::*;
use edit::*;
use load::*;
use magnets::*;
use metalink_tasks::*;
use partials::*;
use rechecks::*;
use remove::*;
use revlock::*;
use seeding::*;
use torrents::*;
#[cfg(test)]
use usenet_tasks::*;
use workers::*;

const MAGNET_METADATA_ATTEMPT_TIMEOUT_SECS: u64 = 60;

const MAGNET_METADATA_RETRY_DELAY_SECS: u64 = 15;

const MAGNET_METADATA_RETRY_MAX_DELAY_SECS: u64 = 600;

const P2P_RELOAD_CANCEL_TIMEOUT: Duration = Duration::from_secs(10);

const SEED_IN_PLACE_KEY: &str = "risuko-seed-in-place";

const WORKER_EXIT_TIMEOUT: Duration = Duration::from_secs(5);

const SHUTDOWN_WORKER_WAIT: Duration = Duration::from_secs(3);

pub struct TaskManager {
    config_dir: PathBuf,
    p2p_reload_lock: tokio::sync::Mutex<()>,
    torrent_adds: Arc<tokio::sync::Mutex<()>>,
    p2p_route_generation: Arc<AtomicU64>,
    torrent_resume_seq: AtomicU64,
    tasks: Arc<RevLock>,
    saved_rev: AtomicU64,
    active_downloads: Arc<RwLock<HashMap<String, ActiveDownload>>>,
    starting_workers: Arc<StartingWorkers>,
    m3u8_staging_leases: Arc<super::m3u8::M3u8StagingLeases>,
    updating_tasks: Arc<risuko_util::sync::Mutex<HashSet<String>>>,
    stamp_attempts: Arc<risuko_util::sync::Mutex<HashSet<String>>>,
    torrent_upload_bases: risuko_util::sync::Mutex<HashMap<String, TorrentUploadBase>>,
    torrent_ids: Arc<RwLock<HashMap<String, usize>>>,
    pending_magnets: Arc<RwLock<HashMap<String, CancellationToken>>>,
    retry_magnets: Arc<risuko_util::sync::Mutex<HashSet<String>>>,
    torrent_finished: Arc<tokio::sync::Notify>,
    options: Arc<RwLock<EngineOptions>>,
    events: EventBroadcaster,
    session: Arc<SessionManager>,
    save_gate: Arc<tokio::sync::Mutex<()>>,
    save_requested: tokio::sync::Notify,
    task_list_changed: tokio::sync::Notify,
    shutting_down: std::sync::atomic::AtomicBool,
    torrent_engine: Arc<RwLock<Option<TorrentEngine>>>,
    global_speed_limiter: Arc<SpeedLimiter>,
    global_upload_limiter: Arc<SpeedLimiter>,
    task_limiters: Arc<risuko_util::sync::Mutex<HashMap<String, Arc<SpeedLimiter>>>>,
    cookie_store: Arc<CookieStore>,
    http_clients: Arc<http::ClientCache>,
    usenet_connection_capacity: Arc<ProviderConnectionCapacityRegistry>,
    kad_runtime: Arc<risuko_util::sync::RwLock<KadRuntime>>,
    ed2k_shares: Arc<ShareRegistry>,
    ed2k_user_hash: [u8; 16],
    ed2k_upload: risuko_util::sync::RwLock<UploadRuntime>,
    ed2k_port_mapper: Arc<risuko_util::sync::Mutex<Option<risuko_bt::session::PortMapper>>>,
    slsk: Arc<super::slsk::SlskRuntime>,
    task_upload_limiters: Arc<risuko_util::sync::Mutex<HashMap<String, Arc<SpeedLimiter>>>>,
}

#[derive(Clone)]
enum UploadRuntime {
    Disabled,
    Running(Arc<Ed2kUploader>),
    Failed(String),
}

impl UploadRuntime {
    fn uploader(&self) -> Option<Arc<Ed2kUploader>> {
        match self {
            Self::Running(uploader) => Some(uploader.clone()),
            Self::Disabled | Self::Failed(_) => None,
        }
    }

    async fn build(
        user_hash: [u8; 16],
        options: &EngineOptions,
        kad: Option<Arc<KadService>>,
        registry: Arc<ShareRegistry>,
        upload_limit: Arc<SpeedLimiter>,
    ) -> Self {
        if !options.ed2k_enable_upload() {
            return Self::Disabled;
        }
        let proxy = match options.p2p_proxy_connector() {
            Ok(proxy) => proxy,
            Err(error) => {
                tracing::warn!("[ed2k] Uploads disabled, invalid P2P proxy: {error}");
                return Self::Failed(format!("invalid P2P proxy: {error}"));
            }
        };
        let mut config = UploadConfig::new(user_hash, options.ed2k_port());
        config.servers = super::ed2k::server_list::server_list(&options.ed2k_servers());
        config.kad = kad;
        config.proxy = proxy;
        config.upload_limit = upload_limit;
        config.registry = registry;
        match Ed2kUploader::bind(config).await {
            Ok(uploader) => Self::Running(uploader),
            Err(error) => {
                let reason = format!("cannot listen on TCP port {}: {error}", options.ed2k_port());
                tracing::warn!("[ed2k] Uploads disabled, {reason}");
                Self::Failed(reason)
            }
        }
    }

    fn port_mapper(
        &self,
        options: &EngineOptions,
        kad: &KadRuntime,
        previous: Option<risuko_bt::session::PortMapper>,
    ) -> Option<risuko_bt::session::PortMapper> {
        let uploader = self.uploader()?;
        if !options.bt_enable_upnp() {
            return None;
        }
        let mut ports = vec![(uploader.port(), risuko_bt::upnp::MapProto::Tcp)];
        if let Some(port) = kad.udp_port() {
            ports.push((port, risuko_bt::upnp::MapProto::Udp));
        }
        Some(risuko_bt::session::PortMapper::spawn(
            ports,
            options.bt_upnp_lease(),
            previous,
        ))
    }
}

#[derive(Clone)]
enum KadRuntime {
    Disabled { port: u16 },
    Running(Arc<KadService>),
    Failed { port: u16, error: String },
}

impl KadRuntime {
    fn service(&self) -> Option<Arc<KadService>> {
        match self {
            Self::Running(service) => Some(service.clone()),
            Self::Disabled { .. } | Self::Failed { .. } => None,
        }
    }

    fn udp_port(&self) -> Option<u16> {
        match self {
            Self::Running(service) => service.advertised_udp_port(),
            Self::Disabled { .. } | Self::Failed { .. } => None,
        }
    }
}

impl TaskManager {
    pub async fn new(
        config_dir: &Path,
        options: EngineOptions,
        events: EventBroadcaster,
    ) -> Result<Self, String> {
        let session = SessionManager::new(config_dir);
        let (mut saved_tasks, mut clean_session) = session.load_with_clean_flag();

        if options.purge_record_on_start() {
            let before_purge = saved_tasks.len();
            let mut purged_hashes: HashSet<String> = saved_tasks
                .iter()
                .filter(|t| t.status.is_stopped() && t.kind == TaskKind::Torrent)
                .filter_map(|t| t.info_hash.as_deref())
                .map(str::to_ascii_lowercase)
                .collect();
            let purged_m3u8: Vec<_> = saved_tasks
                .iter()
                .filter(|t| t.status.is_stopped() && t.kind == TaskKind::M3u8)
                .map(|t| {
                    plan_m3u8_temp_cleanup(t, |other| !other.status.is_stopped(), &saved_tasks)
                })
                .collect();
            let purged_ed2k: Vec<_> = saved_tasks
                .iter()
                .filter(|t| t.status.is_stopped() && t.kind == TaskKind::Ed2k)
                .filter_map(ed2k_target)
                .collect();
            saved_tasks.retain(|t| !t.status.is_stopped());
            if saved_tasks.len() != before_purge {
                clean_session = false;
            }
            for task in saved_tasks.iter().filter(|t| t.kind == TaskKind::Torrent) {
                if let Some(hash) = task.info_hash.as_deref() {
                    purged_hashes.remove(&hash.to_ascii_lowercase());
                }
            }
            for path in purged_hashes
                .iter()
                .filter_map(|hash| saved_torrent_path_in(config_dir, hash))
            {
                if let Err(e) = std::fs::remove_file(&path) {
                    if e.kind() != std::io::ErrorKind::NotFound {
                        tracing::warn!("could not delete {}: {e}", path.display());
                    }
                }
            }
            for cleanup in purged_m3u8 {
                cleanup.execute();
            }
            let users = ed2k_partial_users(&saved_tasks, &[], &HashSet::new());
            for (path, link) in &purged_ed2k {
                remove_ed2k_leftovers(config_dir, path, link, users.get(path));
            }
        }
        if forget_failed_flushes_from_earlier_boots(&mut saved_tasks, super::boot_id::current()) {
            clean_session = false;
        }
        let (repaired_session, completed_migration_markers) =
            deduplicate_session_gids_with_markers(&mut saved_tasks);
        if repaired_session {
            clean_session = false;
        }
        for task in &mut saved_tasks {
            if task.kind == TaskKind::Usenet
                && task.status == TaskStatus::Complete
                && !task.usenet_articles_dropped()
            {
                task.drop_usenet_articles();
                clean_session = false;
            }
        }

        let output_dir = options.dir();
        let p2p_proxy_result = super::torrent::p2p_proxy_from_options(&options.global);
        let p2p_proxy_invalid = p2p_proxy_result.is_err();
        let p2p_proxy = match p2p_proxy_result {
            Ok(proxy) => proxy,
            Err(error) => {
                tracing::warn!("Invalid global P2P proxy (torrent engine disabled): {error}");
                None
            }
        };
        let global_speed_limiter =
            Arc::new(SpeedLimiter::new(options.max_overall_download_limit()));
        let global_upload_limiter =
            Arc::new(SpeedLimiter::new(options.effective_bt_upload_limit()));
        let torrent_finished = Arc::new(tokio::sync::Notify::new());
        let mut tuning = super::torrent::BtTuning::from_options(
            &options,
            global_speed_limiter.clone(),
            global_upload_limiter.clone(),
            p2p_proxy,
        )
        .with_config_dir(config_dir);
        tuning.finished_signal = Some(torrent_finished.clone());
        let torrent_engine = if p2p_proxy_invalid {
            None
        } else {
            TorrentEngine::new_with_tuning(Path::new(&output_dir), tuning)
                .await
                .map_err(|e| {
                    tracing::warn!("Torrent engine init failed (non-fatal): {}", e);
                    e
                })
                .ok()
        };

        super::dns::apply_from_options(&options.global);

        let kad_runtime = match options.ed2k_kad_port_checked() {
            Err(error) => KadRuntime::Failed {
                port: options.ed2k_kad_port(),
                error,
            },
            Ok(port) if !options.ed2k_enable_kad() => KadRuntime::Disabled { port },
            Ok(port) => match options.p2p_proxy_connector() {
                Err(error) => KadRuntime::Failed { port, error },
                Ok(connector) => {
                    let kad_config =
                        KadConfig::new(config_dir.to_path_buf(), port, options.ed2k_port())
                            .with_proxy(connector.has_proxy().then_some(connector));
                    match KadService::bind(kad_config).await {
                        Ok(service) => KadRuntime::Running(service),
                        Err(error) => KadRuntime::Failed {
                            port,
                            error: error.to_string(),
                        },
                    }
                }
            },
        };

        let shared_options = Arc::new(RwLock::new(options.clone()));
        let slsk = super::slsk::SlskRuntime::new(
            config_dir.to_path_buf(),
            global_upload_limiter.clone(),
            shared_options.clone(),
        );
        let ed2k_shares = ShareRegistry::new();
        let ed2k_user_hash = {
            let dir = config_dir.to_path_buf();
            tokio::task::spawn_blocking(move || load_or_create_user_hash(&dir))
                .await
                .map_err(std::io::Error::other)
                .and_then(|loaded| loaded)
                .unwrap_or_else(|error| {
                    tracing::warn!("[ed2k] Cannot persist the user hash: {error}");
                    super::ed2k::protocol::new_user_hash()
                })
        };
        let ed2k_upload = UploadRuntime::build(
            ed2k_user_hash,
            &options,
            kad_runtime.service(),
            ed2k_shares.clone(),
            global_upload_limiter.clone(),
        )
        .await;
        let ed2k_port_mapper = None;

        super::ssh_known_hosts::init_known_hosts_dir(config_dir).await;

        let manager = Self {
            tasks: Arc::new(RevLock::new(saved_tasks)),
            saved_rev: AtomicU64::new(if clean_session { 0 } else { u64::MAX }),
            active_downloads: Arc::new(RwLock::new(HashMap::new())),
            starting_workers: Arc::new(risuko_util::sync::Mutex::new(HashMap::new())),
            m3u8_staging_leases: Arc::new(crate::engine::m3u8::M3u8StagingLeases::default()),
            updating_tasks: Arc::new(risuko_util::sync::Mutex::new(HashSet::new())),
            stamp_attempts: Arc::new(risuko_util::sync::Mutex::new(HashSet::new())),
            torrent_upload_bases: risuko_util::sync::Mutex::new(HashMap::new()),
            torrent_ids: Arc::new(RwLock::new(HashMap::new())),
            pending_magnets: Arc::new(RwLock::new(HashMap::new())),
            retry_magnets: Arc::new(risuko_util::sync::Mutex::new(HashSet::new())),
            torrent_finished,
            options: shared_options,
            events,
            session: Arc::new(session),
            save_gate: Arc::new(tokio::sync::Mutex::new(())),
            save_requested: tokio::sync::Notify::new(),
            task_list_changed: tokio::sync::Notify::new(),
            shutting_down: std::sync::atomic::AtomicBool::new(false),
            torrent_engine: Arc::new(RwLock::new(torrent_engine)),
            global_speed_limiter,
            global_upload_limiter,
            task_limiters: Arc::new(risuko_util::sync::Mutex::new(HashMap::new())),
            cookie_store: Arc::new(CookieStore::new(config_dir)),
            http_clients: Arc::default(),
            usenet_connection_capacity: Arc::new(ProviderConnectionCapacityRegistry::default()),
            config_dir: config_dir.to_path_buf(),
            p2p_reload_lock: tokio::sync::Mutex::new(()),
            torrent_adds: Arc::default(),
            p2p_route_generation: Arc::new(AtomicU64::new(0)),
            torrent_resume_seq: AtomicU64::new(0),
            kad_runtime: Arc::new(risuko_util::sync::RwLock::new(kad_runtime)),
            ed2k_shares,
            ed2k_user_hash,
            ed2k_upload: risuko_util::sync::RwLock::new(ed2k_upload),
            ed2k_port_mapper: Arc::new(risuko_util::sync::Mutex::new(ed2k_port_mapper)),
            slsk,
            task_upload_limiters: Arc::new(risuko_util::sync::Mutex::new(HashMap::new())),
        };

        if repaired_session {
            match manager.save_session().await {
                Ok(()) => {
                    for (dir, dirs) in completed_migration_markers {
                        super::m3u8::clear_migration_markers(&dir, &dirs);
                    }
                }
                Err(e) => {
                    tracing::warn!(
                        "Failed to persist repaired session after GID deduplication: {e}"
                    );
                }
            }
        }

        Ok(manager)
    }

    pub fn try_acquire_usenet_profile_connection(
        &self,
        profile: &super::usenet::UsenetProviderProfile,
    ) -> Result<Option<ProviderConnectionLease>, String> {
        self.usenet_connection_capacity
            .try_acquire(profile)
            .map_err(|error| error.to_string())
    }

    pub fn cookie_store(&self) -> &Arc<CookieStore> {
        &self.cookie_store
    }

    fn apply_global_limits(&self, options: &EngineOptions) {
        self.global_speed_limiter
            .set_limit(options.max_overall_download_limit());
        self.global_upload_limiter
            .set_limit(options.effective_bt_upload_limit());
    }

    async fn worker_epoch_and_cancel(&self, gid: &str) -> Option<(u64, CancellationToken)> {
        let starting = self.starting_workers.lock().get(gid).cloned();
        if let Some(entry) = starting {
            return Some(entry);
        }
        self.active_downloads
            .read()
            .await
            .get(gid)
            .map(|ad| (ad.epoch, ad.cancel_token.clone()))
    }

    async fn wait_for_worker_epoch_exit(&self, gid: &str, epoch: u64) -> bool {
        let deadline = tokio::time::Instant::now() + WORKER_EXIT_TIMEOUT;
        loop {
            let in_active = self
                .active_downloads
                .read()
                .await
                .get(gid)
                .map(|ad| ad.epoch)
                == Some(epoch);
            let in_starting = self.starting_workers.lock().get(gid).map(|(e, _)| *e) == Some(epoch);
            if !in_active && !in_starting {
                return true;
            }
            if tokio::time::Instant::now() >= deadline {
                return false;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    fn is_p2p_task_kind(kind: TaskKind) -> bool {
        matches!(
            kind,
            TaskKind::Torrent
                | TaskKind::Ed2k
                | TaskKind::Adc
                | TaskKind::Gnutella
                | TaskKind::G2
                | TaskKind::Slsk
        )
    }

    pub async fn reload_p2p_profile(&self, new_options: EngineOptions) -> Result<(), String> {
        let _reload_guard = self.p2p_reload_lock.lock().await;
        let result = self.swap_p2p_profile(new_options).await;
        // A failed swap has already closed the session, which sharing needs back
        if result.is_err() {
            self.slsk.apply().await;
        }
        result
    }

    async fn swap_p2p_profile(&self, new_options: EngineOptions) -> Result<(), String> {
        let (old_proxy, old_bypass, old_udp_proxy, old_udp_bypass, old_route, old_route_available) = {
            let options = self.options.read().await.clone();
            let (old_route, old_route_available) = match options.p2p_proxy_connector() {
                Ok(connector) => (connector.has_proxy().then_some(connector), true),
                Err(error) => {
                    tracing::warn!("previous P2P proxy was invalid during reload: {error}");
                    (None, false)
                }
            };
            (
                options
                    .get_str("p2p-proxy")
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                options.get_str("p2p-no-proxy").unwrap_or("").to_string(),
                options
                    .get_str("p2p-udp-proxy")
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                options
                    .get_str("p2p-udp-no-proxy")
                    .unwrap_or("")
                    .to_string(),
                old_route,
                old_route_available,
            )
        };
        let (new_proxy, new_bypass, new_udp_proxy, new_udp_bypass) = (
            new_options
                .get_str("p2p-proxy")
                .unwrap_or("")
                .trim()
                .to_string(),
            new_options
                .get_str("p2p-no-proxy")
                .unwrap_or("")
                .to_string(),
            new_options
                .get_str("p2p-udp-proxy")
                .unwrap_or("")
                .trim()
                .to_string(),
            new_options
                .get_str("p2p-udp-no-proxy")
                .unwrap_or("")
                .to_string(),
        );
        if old_proxy == new_proxy
            && old_bypass == new_bypass
            && old_udp_proxy == new_udp_proxy
            && old_udp_bypass == new_udp_bypass
        {
            return Ok(());
        }

        self.p2p_route_generation.fetch_add(1, Ordering::AcqRel);
        let slsk_route = self.slsk.suspend().await;

        let active_p2p: Vec<(String, TaskKind)> = {
            let mut tasks = self.tasks.write().await;
            let mut active = Vec::new();
            let now = crate::engine::util::now_ms();
            for task in tasks.iter_mut() {
                if task.status == TaskStatus::Active && Self::is_p2p_task_kind(task.kind) {
                    active.push((task.gid.clone(), task.kind));
                    task.status = TaskStatus::Paused;
                    task.download_speed = 0;
                    task.upload_speed = 0;
                    pause_seed_clock(task, now);
                    self.events.send(EngineEvent::DownloadPause {
                        gid: task.gid.clone(),
                    });
                }
            }
            active
        };
        let active_gids: HashSet<String> = active_p2p.iter().map(|(gid, _)| gid.clone()).collect();

        if let Some(engine) = self.torrent_engine.read().await.clone() {
            engine.invalidate_magnet_resolutions().await;
        }

        let deadline = tokio::time::Instant::now() + P2P_RELOAD_CANCEL_TIMEOUT;
        loop {
            let still_running = {
                let active = self.active_downloads.read().await;
                for gid in &active_gids {
                    if let Some(download) = active.get(gid) {
                        download.cancel_token.cancel();
                    }
                    cancel_starting_worker(&self.starting_workers, gid);
                }
                let starting = self.starting_workers.lock();
                active.keys().any(|gid| active_gids.contains(gid))
                    || starting.keys().any(|gid| active_gids.contains(gid))
            };
            if !still_running || tokio::time::Instant::now() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let still_active = {
            let active = self.active_downloads.read().await;
            let starting = self.starting_workers.lock();
            active.keys().any(|gid| active_gids.contains(gid))
                || starting.keys().any(|gid| active_gids.contains(gid))
        };
        if still_active {
            self.mark_p2p_reload_failed(
                &active_gids,
                "timed out stopping the previous P2P runtime",
            )
            .await;
            return Err("Timed out stopping active P2P tasks for proxy reload".to_string());
        }

        let connector = match new_options.p2p_proxy_connector() {
            Ok(connector) => connector,
            Err(error) => {
                self.mark_p2p_reload_failed(&active_gids, &error).await;
                return Err(error);
            }
        };
        let proxy = connector.has_proxy().then_some(connector);

        let torrent_gids: Vec<String> = active_p2p
            .iter()
            .filter(|(_, kind)| *kind == TaskKind::Torrent)
            .map(|(gid, _)| gid.clone())
            .collect();
        let torrent_targets = {
            let ids = self.torrent_ids.read().await;
            torrent_gids
                .iter()
                .filter_map(|gid| ids.get(gid).copied().map(|id| (gid.clone(), id)))
                .collect::<Vec<_>>()
        };
        let torrent_engine = self.torrent_engine.read().await.clone();
        if let Some(engine) = torrent_engine.as_ref() {
            for (_, id) in torrent_targets {
                if let Err(error) = engine.pause(id).await {
                    self.mark_p2p_reload_failed(
                        &active_gids,
                        &format!("failed to pause torrent runtime: {error}"),
                    )
                    .await;
                    return Err(error);
                }
            }
        }

        let old_dht = risuko_bt::dht::Dht::current_shared().await;

        let engine_was_missing = self.torrent_engine.read().await.is_none();
        let dht_options = self.bt_tuning(&new_options, proxy.clone()).dht_options();
        let mut dht_swap = match risuko_bt::dht::Dht::prepare_shared_with_proxy(
            proxy.clone(),
            dht_options,
        )
        .await
        {
            Ok(swap) => Some(swap),
            Err(error) => {
                self.mark_p2p_reload_failed(&active_gids, &error).await;
                return Err(format!("failed to rebuild BitTorrent DHT: {error}"));
            }
        };
        let dht = dht_swap.as_ref().and_then(|swap| swap.next());

        if engine_was_missing {
            if let Err(error) = self
                .initialize_torrent_engine(&new_options, proxy.clone())
                .await
            {
                if let Some(swap) = dht_swap.take() {
                    let _ = swap.rollback().await;
                }
                self.mark_p2p_reload_failed(&active_gids, &error).await;
                return Err(error);
            }
        }

        let next_kad = self.build_kad_runtime(&new_options, proxy.clone()).await;
        if let KadRuntime::Failed { error, .. } = &next_kad {
            if let Some(swap) = dht_swap.take() {
                let _ = swap.rollback().await;
            }
            if engine_was_missing {
                self.discard_torrent_engine().await;
            }
            self.mark_p2p_reload_failed(&active_gids, error).await;
            return Err(format!("failed to rebuild Kad runtime: {error}"));
        }
        let old_kad = {
            let mut guard = self.kad_runtime.write();
            std::mem::replace(&mut *guard, next_kad)
        };
        let old_kad_for_rollback = old_kad.clone();

        let torrent_engine = self.torrent_engine.read().await.clone();
        if let Some(engine) = torrent_engine.as_ref() {
            if let Err(error) = engine.reconfigure_p2p_proxy(proxy.clone(), dht).await {
                if engine_was_missing {
                    self.discard_torrent_engine().await;
                }
                let error = self
                    .rollback_p2p_reload(
                        &active_gids,
                        &error,
                        dht_swap.take(),
                        old_kad_for_rollback.clone(),
                        old_route.clone(),
                        old_dht.clone(),
                        old_route_available,
                        &old_proxy,
                        &old_bypass,
                        &old_udp_proxy,
                        &old_udp_bypass,
                    )
                    .await;
                return Err(error);
            }
        }

        {
            let mut options = self.options.write().await;
            options.set("p2p-proxy".to_string(), Value::String(new_proxy));
            options.set("p2p-no-proxy".to_string(), Value::String(new_bypass));
            options.set("p2p-udp-proxy".to_string(), Value::String(new_udp_proxy));
            options.set(
                "p2p-udp-no-proxy".to_string(),
                Value::String(new_udp_bypass),
            );
        }

        let mut torrent_to_resume = Vec::new();
        {
            let mut tasks = self.tasks.write().await;
            for (gid, kind) in &active_p2p {
                let Some(task) = tasks.iter_mut().find(|task| task.gid == *gid) else {
                    continue;
                };
                if task.status != TaskStatus::Paused {
                    continue;
                }
                task.error_code = None;
                task.error_message = None;
                if *kind == TaskKind::Torrent {
                    task.status = TaskStatus::Active;
                    resume_seed_clock(task, crate::engine::util::now_ms());
                    torrent_to_resume.push((gid.clone(), task.bt_recheck.is_some()));
                } else {
                    task.status = TaskStatus::Waiting;
                }
            }
        }
        let torrent_engine = self.torrent_engine.read().await.clone();
        let torrent_ids = self.torrent_ids.read().await.clone();
        if !torrent_to_resume.is_empty() && torrent_engine.is_none() {
            let error = "torrent engine unavailable after P2P proxy reload".to_string();
            if engine_was_missing {
                self.discard_torrent_engine().await;
            }
            let error = self
                .rollback_p2p_reload(
                    &active_gids,
                    &error,
                    dht_swap.take(),
                    old_kad_for_rollback.clone(),
                    old_route.clone(),
                    old_dht.clone(),
                    old_route_available,
                    &old_proxy,
                    &old_bypass,
                    &old_udp_proxy,
                    &old_udp_bypass,
                )
                .await;
            return Err(error);
        }
        if let Some(engine) = torrent_engine.as_ref() {
            for (gid, is_checked) in torrent_to_resume {
                if let Some(id) = torrent_ids.get(&gid) {
                    if let Err(error) = engine.unpause(*id).await {
                        if engine_was_missing {
                            self.discard_torrent_engine().await;
                        }
                        let error = self
                            .rollback_p2p_reload(
                                &active_gids,
                                &error,
                                dht_swap.take(),
                                old_kad_for_rollback.clone(),
                                old_route.clone(),
                                old_dht.clone(),
                                old_route_available,
                                &old_proxy,
                                &old_bypass,
                                &old_udp_proxy,
                                &old_udp_bypass,
                            )
                            .await;
                        return Err(error);
                    }
                } else {
                    self.ensure_active_magnet_resolvers_unlocked().await;
                }
                if is_checked {
                    self.signal_task_list_change();
                } else {
                    self.send_download_start(&gid);
                }
            }
        }
        if let Some(swap) = dht_swap.take() {
            swap.commit().await;
        }
        if let KadRuntime::Running(service) = old_kad {
            service.shutdown().await;
        }
        self.rebuild_upload_runtime(&new_options).await;
        drop(slsk_route);
        self.slsk.apply().await;
        self.try_start_next_unlocked().await;
        Ok(())
    }

    async fn stop_uploader(&self) -> Option<risuko_bt::session::PortMapper> {
        let mapper = self.ed2k_port_mapper.lock().take();
        let old = std::mem::replace(&mut *self.ed2k_upload.write(), UploadRuntime::Disabled);
        if let UploadRuntime::Running(uploader) = old {
            uploader.shutdown().await;
        }
        mapper
    }

    async fn rebuild_upload_runtime(&self, options: &EngineOptions) {
        let previous_mapper = self.stop_uploader().await;
        let kad = self.kad_runtime.read().clone();
        let next = UploadRuntime::build(
            self.ed2k_user_hash,
            options,
            kad.service(),
            self.ed2k_shares.clone(),
            self.global_upload_limiter.clone(),
        )
        .await;
        *self.ed2k_port_mapper.lock() = if previous_mapper.is_some() || !self.ed2k_shares.is_empty()
        {
            next.port_mapper(options, &kad, previous_mapper)
        } else {
            None
        };
        *self.ed2k_upload.write() = next;
    }

    async fn initialize_torrent_engine(
        &self,
        options: &EngineOptions,
        proxy: Option<risuko_http::ProxyConnector>,
    ) -> Result<(), String> {
        let output_dir = options.dir();
        let tuning = self.bt_tuning(options, proxy);
        let engine = TorrentEngine::new_with_tuning(Path::new(&output_dir), tuning).await?;
        *self.torrent_engine.write().await = Some(engine);
        Ok(())
    }

    fn bt_tuning(
        &self,
        options: &EngineOptions,
        proxy: Option<risuko_http::ProxyConnector>,
    ) -> super::torrent::BtTuning {
        let mut tuning = super::torrent::BtTuning::from_options(
            options,
            self.global_speed_limiter.clone(),
            self.global_upload_limiter.clone(),
            proxy,
        )
        .with_config_dir(&self.config_dir);
        tuning.finished_signal = Some(self.torrent_finished.clone());
        tuning
    }

    async fn mark_p2p_reload_failed(&self, gids: &HashSet<String>, error: &str) {
        let mut tasks = self.tasks.write().await;
        for task in tasks.iter_mut() {
            if gids.contains(&task.gid)
                && matches!(
                    task.status,
                    TaskStatus::Active | TaskStatus::Waiting | TaskStatus::Paused
                )
            {
                task.status = TaskStatus::Paused;
                task.download_speed = 0;
                task.upload_speed = 0;
                pause_seed_clock(task, crate::engine::util::now_ms());
                task.error_code =
                    Some(super::error_code::ErrorCode::PROXY_CONNECTION_FAILED.to_string());
                task.error_message = Some(format!("P2P proxy reload failed: {error}"));
            }
        }
    }

    async fn rollback_p2p_reload(
        &self,
        gids: &HashSet<String>,
        error: &str,
        dht_swap: Option<risuko_bt::dht::DhtRouteSwap>,
        old_kad: KadRuntime,
        old_route: Option<risuko_http::ProxyConnector>,
        old_dht: Option<Arc<risuko_bt::dht::Dht>>,
        restore_session: bool,
        old_proxy: &str,
        old_bypass: &str,
        old_udp_proxy: &str,
        old_udp_bypass: &str,
    ) -> String {
        let mut surfaced = error.to_string();

        self.mark_p2p_reload_failed(gids, &surfaced).await;
        {
            let active = self.active_downloads.read().await;
            for gid in gids {
                if let Some(download) = active.get(gid) {
                    download.cancel_token.cancel();
                }
                cancel_starting_worker(&self.starting_workers, gid);
            }
        }
        if let Some(engine) = self.torrent_engine.read().await.clone() {
            let torrent_ids = self.torrent_ids.read().await.clone();
            for gid in gids {
                if let Some(id) = torrent_ids.get(gid) {
                    if let Err(pause_error) = engine.pause(*id).await {
                        surfaced.push_str(&format!(
                            "; failed to pause torrent while rolling back: {pause_error}"
                        ));
                    }
                }
            }
        }

        let failed_kad = {
            let mut guard = self.kad_runtime.write();
            std::mem::replace(&mut *guard, old_kad)
        };
        if let KadRuntime::Running(service) = failed_kad {
            service.shutdown().await;
        }

        if restore_session {
            if let Some(engine) = self.torrent_engine.read().await.clone() {
                if let Err(restore_error) = engine
                    .reconfigure_p2p_proxy(old_route, old_dht.clone())
                    .await
                {
                    surfaced.push_str(&format!(
                        "; failed to restore the previous P2P route: {restore_error}"
                    ));
                }
            }
        } else if !old_proxy.trim().is_empty() || !old_udp_proxy.trim().is_empty() {
            self.discard_torrent_engine().await;
        }

        if let Some(swap) = dht_swap {
            let _ = swap.rollback().await;
        }

        {
            let mut options = self.options.write().await;
            options.set(
                "p2p-proxy".to_string(),
                Value::String(old_proxy.to_string()),
            );
            options.set(
                "p2p-no-proxy".to_string(),
                Value::String(old_bypass.to_string()),
            );
            options.set(
                "p2p-udp-proxy".to_string(),
                Value::String(old_udp_proxy.to_string()),
            );
            options.set(
                "p2p-udp-no-proxy".to_string(),
                Value::String(old_udp_bypass.to_string()),
            );
        }

        surfaced
    }

    async fn build_kad_runtime(
        &self,
        options: &EngineOptions,
        connector: Option<risuko_http::ProxyConnector>,
    ) -> KadRuntime {
        let port = match options.ed2k_kad_port_checked() {
            Ok(port) => port,
            Err(error) => {
                return KadRuntime::Failed {
                    port: options.ed2k_kad_port(),
                    error,
                }
            }
        };
        if !options.ed2k_enable_kad() {
            return KadRuntime::Disabled { port };
        }
        let config = KadConfig::new(self.config_dir.clone(), port, options.ed2k_port())
            .with_proxy(connector.filter(|value| value.has_proxy()));
        match KadService::bind(config).await {
            Ok(service) => KadRuntime::Running(service),
            Err(error) => KadRuntime::Failed {
                port,
                error: error.to_string(),
            },
        }
    }

    pub async fn change_global_option(&self, opts: Map<String, Value>) {
        // Only an RPC caller is ever refused
        let _ = self.write_global_options(opts, false).await;
    }

    pub async fn change_global_option_over_rpc(
        &self,
        opts: Map<String, Value>,
    ) -> Result<(), &'static str> {
        self.write_global_options(opts, true).await
    }

    async fn write_global_options(
        &self,
        opts: Map<String, Value>,
        keep_slsk_route: bool,
    ) -> Result<(), &'static str> {
        let touches_limits = [
            "max-overall-download-limit",
            "max-overall-upload-limit",
            "bt-upload-rate-limit",
        ]
        .iter()
        .any(|key| opts.contains_key(*key));

        let touches_doh = opts.keys().any(|k| k.starts_with("doh-"));
        let touches_proxy = ["all-proxy", "no-proxy"]
            .iter()
            .any(|key| opts.contains_key(*key));

        let touches_conns = opts.contains_key("bt-max-connections");
        let touches_ed2k_servers = opts.contains_key("ed2k-server");
        let touches_slsk = opts
            .keys()
            .any(|key| key.starts_with("slsk-") || key.starts_with("p2p-"));
        let mut max_connections = None;
        {
            let mut options = self.options.write().await;
            // Checked under the lock that writes, so Soulseek cannot be set up in between
            if let Some(key) = keep_slsk_route
                .then(|| moved_slsk_route(&options, &opts))
                .flatten()
            {
                return Err(key);
            }
            for (k, v) in opts {
                options.set(k, v);
            }
            if touches_conns {
                max_connections = Some(options.bt_max_connections());
            }
            if touches_ed2k_servers {
                if let Some(uploader) = self.ed2k_upload.read().uploader() {
                    uploader.set_servers(super::ed2k::server_list::server_list(
                        &options.ed2k_servers(),
                    ));
                }
            }
            if touches_doh {
                super::dns::apply_from_options(&options.global);
            }
            // Pooled connections were opened under the old resolver or proxy
            if touches_doh || touches_proxy {
                self.http_clients.clear();
            }
            if touches_limits {
                self.apply_global_limits(&options);
            }
        }
        if touches_slsk {
            self.slsk.apply().await;
        }
        if let Some(max) = max_connections {
            if let Some(engine) = self.torrent_engine.read().await.as_ref() {
                engine.set_max_connections(Some(max));
            }
        }
        Ok(())
    }

    pub async fn get_option(&self, gid: &str) -> Result<Value, String> {
        let tasks = self.tasks.read().await;
        self.tasks
            .find_task(&tasks, gid)
            .map(|t| Value::Object(t.options.clone()))
            .ok_or_else(|| format!("GID {} not found", gid))
    }

    pub async fn effective_options(&self, options: &Map<String, Value>) -> Map<String, Value> {
        self.options.read().await.merge_task_options(options)
    }

    pub async fn get_global_option(&self) -> Value {
        Value::Object(self.options.read().await.global.clone())
    }

    pub(crate) fn subscribe_events(&self) -> tokio::sync::broadcast::Receiver<EngineEvent> {
        self.events.subscribe()
    }

    fn request_save(&self) {
        self.save_requested.notify_one();
    }

    pub(crate) fn task_mutation_notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.tasks.notified()
    }

    pub(crate) fn slot_freed(&self) -> tokio::sync::futures::Notified<'_> {
        self.tasks.slot_freed.notified()
    }

    pub(crate) fn torrent_finished(&self) -> tokio::sync::futures::Notified<'_> {
        self.torrent_finished.notified()
    }

    fn signal_task_list_change(&self) {
        self.request_save();
        self.task_list_changed.notify_one();
    }

    pub(crate) async fn wait_for_task_list_change(&self) {
        self.task_list_changed.notified().await;
    }

    pub async fn resolve_gid(&self, prefix: &str) -> Result<String, String> {
        let tasks = self.tasks.read().await;

        if self.tasks.find_index(&tasks, prefix).is_some() {
            return Ok(prefix.to_string());
        }

        if prefix.len() < 4 {
            return Err(format!("GID prefix too short: {prefix} (minimum 4 chars)"));
        }

        let matches: Vec<&str> = tasks
            .iter()
            .filter(|t| t.gid.starts_with(prefix))
            .map(|t| t.gid.as_str())
            .collect();

        match matches.len() {
            0 => Err(format!("Task {prefix} not found")),
            1 => Ok(matches[0].to_string()),
            _ => Err(format!(
                "Ambiguous GID prefix {prefix}, matches: {}",
                matches.join(", ")
            )),
        }
    }

    pub async fn shutdown(&self) {
        tracing::info!("Engine shutting down");
        self.shutting_down.store(true, Ordering::Release);
        // Workers are published under this lock, so none can appear after it
        drop(self.tasks.write().await);
        cancel_all_starting_workers(&self.starting_workers);
        let active = self.active_downloads.read().await;
        for ad in active.values() {
            ad.cancel_token.cancel();
        }
        drop(active);

        let deadline = tokio::time::Instant::now() + SHUTDOWN_WORKER_WAIT;
        while tokio::time::Instant::now() < deadline {
            let idle = self.active_downloads.read().await.is_empty()
                && self.starting_workers.lock().is_empty();
            if idle {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }

        {
            let now = crate::engine::util::now_ms();
            for task in self.tasks.write().await.iter_mut() {
                pause_seed_clock(task, now);
            }
        }
        if let Err(e) = self.save_session().await {
            tracing::error!("Failed to save session on shutdown: {}", e);
        }

        // Taken first, the tick waits for the engine while it holds the ids
        let torrent_ids = self.torrent_ids.read().await.clone();
        let recorded: HashSet<usize> = {
            let tasks = self.tasks.read().await;
            let recorded = tasks.iter().filter(|task| takes_resume_record(task));
            recorded
                .filter_map(|task| torrent_ids.get(&task.gid).copied())
                .collect()
        };
        let te = self.torrent_engine.write().await.take();
        if let Some(mut te) = te {
            let stopped = te.shutdown(|tid| recorded.contains(&tid)).await;
            self.remember_stopped_torrents(stopped, &torrent_ids).await;
        }

        drop(self.stop_uploader().await);
        // Uploads run without any task, so the workers above say nothing about them
        if tokio::time::timeout(SHUTDOWN_WORKER_WAIT, self.slsk.close())
            .await
            .is_err()
        {
            tracing::warn!("[slsk] still signing in while the engine stops");
        }

        let runtime = self.kad_runtime.read().clone();
        if let KadRuntime::Running(service) = &runtime {
            service.shutdown().await;
        }
    }
}

#[cfg(test)]
mod tests;
