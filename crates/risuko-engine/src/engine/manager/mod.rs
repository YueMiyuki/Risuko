use super::cookie_store::CookieStore;
use super::counts::{GlobalStat, SCHEDULE_GRACE_SECS};
use super::ed2k::kad::{KadConfig, KadHealthSnapshot, KadLookupStatus, KadService, KadState};
use super::ed2k::share::{
    load_or_create_user_hash, remember_complete_file, verify_complete_file, ShareContext,
    ShareRegistry, SharedFile, UploadStats, VerifiedFile,
};
use super::ed2k::upload::{Ed2kUploader, UploadConfig};
use super::error_code::{classify_error, ErrorCode};
use super::events::{EngineEvent, EventBroadcaster};
use super::http;
use super::job::{Failure, Job, Progress};
use super::media;
use super::options::{json_bool, json_u64, parse_seed_ratio, EngineOptions, SeedGoal};
use super::part_claim::{claim_part, DeletedTasks, PartClaim, UsedPaths};
use super::routing::{resolve_routing, strip_part_suffix, TaskRoutingRule};
use super::session::SessionManager;
use super::speed_limiter::SpeedLimiter;
use super::task::{
    generate_gid, BeforeCheck, ChunkProgress, DownloadFile, DownloadTask, Ed2kKadTaskStatus,
    FileUri, PeerInfo, StatusKeys, TaskFileStamp, TaskKind, TaskPatch, TaskResumeRecord,
    TaskStatus, UpdateTaskOutcome,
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
use risuko_util::limiter::Throttle;
use serde_json::{Map, Value};
use std::collections::hash_map::Entry;
use std::collections::HashMap;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

mod add;
mod ed2k_tasks;
mod edit;
mod http_tasks;
mod lifecycle;
mod link;
mod load;
mod locks;
mod magnets;
mod media_tasks;
mod metalink_tasks;
mod order;
mod p2p_reload;
mod p2p_tasks;
mod partials;
mod pause;
mod rechecks;
mod remove;
mod results;
mod resume;
mod revlock;
mod runtimes;
mod schedule;
mod seeding;
mod settings;
mod slots;
mod soulseek;
mod state;
mod status;
#[cfg(test)]
mod test_support;
mod tick;
mod torrent_tick;
mod torrents;
mod usenet_tasks;
mod workers;

pub use link::{media_downloads_supported, uri_kind, UriKind};
pub(super) use revlock::RevLock;
pub(super) use torrents::saved_torrent_path_in;
pub use torrents::seeds_in_place;

use add::*;
use ed2k_tasks::*;
use edit::*;
use http_tasks::*;
use link::*;
use load::*;
use locks::*;
use magnets::*;
use media_tasks::*;
use metalink_tasks::*;
use p2p_tasks::*;
use partials::*;
use rechecks::*;
use runtimes::*;
use seeding::*;
use torrents::*;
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
    // Keeps the engine and the list in step while torrents are paused and resumed
    torrent_switch: tokio::sync::Mutex<()>,
    task_locks: TaskLocks,
    p2p_route_generation: Arc<AtomicU64>,
    torrent_resume_seq: AtomicU64,
    tasks: Arc<RevLock>,
    saved_rev: AtomicU64,
    workers: Workers,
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
    shutting_down: AtomicBool,
    torrent_engine: Arc<RwLock<Option<TorrentEngine>>>,
    global_speed_limiter: Arc<SpeedLimiter>,
    global_upload_limiter: Arc<SpeedLimiter>,
    cookie_store: Arc<CookieStore>,
    http_clients: Arc<http::ClientCache>,
    usenet_connection_capacity: Arc<ProviderConnectionCapacityRegistry>,
    kad_runtime: Arc<risuko_util::sync::RwLock<KadRuntime>>,
    ed2k_shares: Arc<ShareRegistry>,
    ed2k_user_hash: [u8; 16],
    ed2k_upload: risuko_util::sync::RwLock<UploadRuntime>,
    ed2k_port_mapper: Arc<risuko_util::sync::Mutex<Option<risuko_bt::session::PortMapper>>>,
    slsk: Arc<super::slsk::SlskRuntime>,
}

impl TaskManager {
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
        if self.tasks.find_task(&tasks, prefix).is_some() {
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
        match matches[..] {
            [] => Err(format!("Task {prefix} not found")),
            [only] => Ok(only.to_string()),
            _ => Err(format!(
                "Ambiguous GID prefix {prefix}, matches: {}",
                matches.join(", ")
            )),
        }
    }
}

#[cfg(test)]
mod tests;
