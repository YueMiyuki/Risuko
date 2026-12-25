use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use chrono::{Datelike, TimeZone};
use risuko_engine::config::ConfigManager;
use risuko_engine::engine;
use risuko_engine::engine::options::json_bool;
use risuko_engine::engine::stats::{
    DownloadStatsManager, DownloadStatsMinuteInput, DownloadStatsTaskInput,
};
use risuko_engine::traits::EventSink;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use tokio::sync::{broadcast, mpsc};

use crate::completion_script::{run_script, ApprovalStore, ScriptPair};
use crate::facade::into_array;
use crate::preferences::record_history_directory;
use crate::torrent_ops::rename_part_file;

const MAX_SPEED_SAMPLES: usize = 60;
const MAX_SPEED_HISTORY_GIDS: usize = 200;
const UI_PAUSE_TTL: Duration = Duration::from_secs(5);
const SHUTDOWN_COUNTDOWN_SECS: u32 = 60;
const LOW_SPEED_RECOVER_COOLDOWN_MS: u64 = 30_000;
const SESSION_SAVE_DEBOUNCE_MS: u64 = 250;
const TASK_END_SAVE_GAP: Duration = Duration::from_millis(200);
const PAUSE_NOTICE_COALESCE_MS: u64 = 400;
const LIST_CHANGE_COALESCE: Duration = Duration::from_millis(50);
const UPLOAD_LULL: Duration = Duration::from_secs(60);
const PEER_WAIT: Duration = Duration::from_secs(15 * 60);
const START_WAIT: Duration = Duration::from_secs(60);
const IDLE_RECHECK: Duration = Duration::from_millis(300);

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MissedScheduleItem {
    pub gid: String,
    pub name: String,
    pub start_at: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckedFiles {
    pub gid: String,
    pub name: String,
    pub missing: u64,
    pub paused: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum CoreEvent {
    TaskListChanged,
    GlobalStatUpdated {
        download_speed: u64,
        upload_speed: u64,
        num_active: u64,
        num_waiting: u64,
        #[serde(default)]
        num_paused: u64,
        num_stopped: u64,
        num_scheduled: u64,
        #[serde(default)]
        num_missed: u64,
        #[serde(default)]
        num_completed: u64,
        #[serde(default)]
        num_stopped_error: u64,
        #[serde(default)]
        num_retrying: u64,
        #[serde(default)]
        num_checking: u64,
        progress: f64,
    },
    DownloadStarted {
        gid: String,
        name: String,
    },
    DownloadStopped {
        gid: String,
        name: String,
    },
    DownloadComplete {
        gid: String,
        name: String,
        folder_path: Option<String>,
        seeded: bool,
        #[serde(default)]
        missing_parts: bool,
    },
    DownloadPaused {
        gid: String,
        name: String,
        user_initiated: bool,
        #[serde(default = "default_pause_count")]
        count: u64,
    },
    FilesChecked(CheckedFiles),
    DownloadError {
        gid: String,
        name: String,
        error_code: String,
        error_message: String,
        will_retry: bool,
        #[serde(default)]
        usenet_repair_failure: Option<Value>,
    },
    CloudflareChallenge {
        gid: String,
        host: String,
        url: String,
        task_name: String,
        retried: bool,
    },
    MissedSchedules {
        gids: Vec<String>,
        #[serde(default)]
        items: Vec<MissedScheduleItem>,
    },
    UploadChanged {
        event: String,
        payload: Value,
    },
    ShareUpdated,
    AuthChanged,
    ShutdownCountdown {
        seconds_left: Option<u32>,
    },
    ShutdownTriggered,
    ScriptApprovalRequired {
        command: String,
        args: String,
        gid: String,
        status: String,
    },
    DownloadActivityChanged {
        downloading: bool,
    },
}

fn default_pause_count() -> u64 {
    1
}

#[derive(Debug, Clone, Default)]
pub struct SpeedHistory {
    pub download: VecDeque<u64>,
    pub upload: VecDeque<u64>,
}

struct MinuteTaskAccum {
    kind: String,
    first_completed: u64,
    completed: u64,
    dl_speed_sum: u64,
    ul_speed_sum: u64,
    samples: u64,
    starts_over: bool,
}

#[derive(Default)]
struct StatsAccumState {
    current_minute: i64,
    current_month: String,
    tasks: HashMap<String, MinuteTaskAccum>,
    checked: HashSet<String>,
}

#[derive(Debug, Clone)]
struct PendingScriptRun {
    command: String,
    args: String,
    gid: String,
    path: String,
    hash: String,
    status: String,
    timeout_ms: Option<u64>,
}

pub struct RuntimePolicies {
    tx: broadcast::Sender<CoreEvent>,
    lossless: Mutex<Vec<mpsc::UnboundedSender<CoreEvent>>>,
    config: Arc<Mutex<ConfigManager>>,
    stats: Arc<DownloadStatsManager>,
    approvals: Arc<ApprovalStore>,
    ui_pauses: Mutex<HashMap<String, Instant>>,
    ui_pause_all_until: Mutex<Option<Instant>>,
    speed_history: Mutex<HashMap<String, SpeedHistory>>,
    speed_order: Mutex<VecDeque<String>>,
    stats_accum: Mutex<StatsAccumState>,
    retry_attempts: Mutex<HashMap<String, u32>>,
    retry_handles: Mutex<HashMap<String, tokio::task::JoinHandle<()>>>,
    retry_started_gids: Mutex<HashSet<String>>,
    low_speed_strikes: Mutex<HashMap<String, u32>>,
    low_speed_cooldown: Mutex<HashMap<String, u64>>,
    cloudflare_skip_hosts: Mutex<HashSet<String>>,
    cloudflare_retried_gids: Mutex<HashSet<String>>,
    seeding_notified_gids: Mutex<HashSet<String>>,
    pending_script_runs: Mutex<HashMap<ScriptPair, Vec<PendingScriptRun>>>,
    paused_elsewhere: Mutex<Vec<String>>,
    pause_notice_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    session_save_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    last_task_end_save: Mutex<Option<Instant>>,
    shutdown_cancel: Mutex<Option<Arc<AtomicBool>>>,
    upload_sinks: std::sync::OnceLock<Arc<risuko_engine::engine::upload::UploadSinkManager>>,
    on_stats_recorded: std::sync::OnceLock<Arc<dyn Fn() + Send + Sync>>,
    polling_active: AtomicBool,
    saw_active_task: AtomicBool,
    busy: AtomicBool,
    awake: Mutex<bool>,
    list_change_pending: AtomicBool,
}

impl RuntimePolicies {
    pub fn new(
        config: Arc<Mutex<ConfigManager>>,
        stats: Arc<DownloadStatsManager>,
        approvals: Arc<ApprovalStore>,
    ) -> Arc<Self> {
        let (tx, _) = broadcast::channel(256);
        Arc::new(Self {
            tx,
            lossless: Mutex::new(Vec::new()),
            config,
            stats,
            approvals,
            ui_pauses: Mutex::new(HashMap::new()),
            ui_pause_all_until: Mutex::new(None),
            speed_history: Mutex::new(HashMap::new()),
            speed_order: Mutex::new(VecDeque::new()),
            stats_accum: Mutex::new(StatsAccumState::default()),
            retry_attempts: Mutex::new(HashMap::new()),
            retry_handles: Mutex::new(HashMap::new()),
            retry_started_gids: Mutex::new(HashSet::new()),
            low_speed_strikes: Mutex::new(HashMap::new()),
            low_speed_cooldown: Mutex::new(HashMap::new()),
            cloudflare_skip_hosts: Mutex::new(HashSet::new()),
            cloudflare_retried_gids: Mutex::new(HashSet::new()),
            seeding_notified_gids: Mutex::new(HashSet::new()),
            pending_script_runs: Mutex::new(HashMap::new()),
            paused_elsewhere: Mutex::new(Vec::new()),
            pause_notice_handle: Mutex::new(None),
            session_save_handle: Mutex::new(None),
            last_task_end_save: Mutex::new(None),
            shutdown_cancel: Mutex::new(None),
            upload_sinks: std::sync::OnceLock::new(),
            on_stats_recorded: std::sync::OnceLock::new(),
            polling_active: AtomicBool::new(false),
            saw_active_task: AtomicBool::new(false),
            busy: AtomicBool::new(false),
            awake: Mutex::new(false),
            list_change_pending: AtomicBool::new(false),
        })
    }

    pub fn set_upload_sinks(&self, sinks: Arc<risuko_engine::engine::upload::UploadSinkManager>) {
        let _ = self.upload_sinks.set(sinks);
    }

    pub fn set_stats_recorded_hook(&self, hook: Arc<dyn Fn() + Send + Sync>) {
        let _ = self.on_stats_recorded.set(hook);
    }

    pub(crate) async fn has_pending_upload_jobs(&self) -> bool {
        match self.upload_sinks.get() {
            Some(sinks) => sinks.has_pending_jobs().await,
            None => false,
        }
    }

    pub fn subscribe(&self) -> broadcast::Receiver<CoreEvent> {
        self.tx.subscribe()
    }

    pub fn subscribe_lossless(&self) -> mpsc::UnboundedReceiver<CoreEvent> {
        let (feed, events) = mpsc::unbounded_channel();
        self.lossless
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(feed);
        events
    }

    pub fn emit(&self, event: CoreEvent) {
        self.lossless
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|feed| feed.send(event.clone()).is_ok());
        let _ = self.tx.send(event);
    }

    fn notify_task_list_changed(self: &Arc<Self>, rt: &tokio::runtime::Handle) {
        if self.list_change_pending.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = self.clone();
        rt.spawn(async move {
            tokio::time::sleep(LIST_CHANGE_COALESCE).await;
            // Cleared before the emit, so a change made during it gets its own event
            this.list_change_pending.store(false, Ordering::SeqCst);
            this.emit(CoreEvent::TaskListChanged);
        });
    }

    pub fn mark_ui_pause(&self, gid: &str) {
        if let Ok(mut map) = self.ui_pauses.lock() {
            map.insert(gid.to_string(), Instant::now());
        }
    }

    pub fn mark_all_ui_pauses(&self) {
        if let Ok(mut guard) = self.ui_pause_all_until.lock() {
            *guard = Some(Instant::now() + UI_PAUSE_TTL);
        }
    }

    fn take_ui_pause(&self, gid: &str) -> bool {
        let now = Instant::now();
        let all_active = self
            .ui_pause_all_until
            .lock()
            .ok()
            .is_some_and(|mut guard| {
                if let Some(until) = *guard {
                    if now <= until {
                        return true;
                    }
                    *guard = None;
                }
                false
            });
        let direct = self.ui_pauses.lock().ok().is_some_and(|mut map| {
            map.retain(|_, ts| now.duration_since(*ts) <= UI_PAUSE_TTL);
            map.remove(gid).is_some()
        });
        all_active || direct
    }

    pub fn skip_cloudflare_host(&self, host: &str) {
        if let Ok(mut set) = self.cloudflare_skip_hosts.lock() {
            set.insert(host.trim().to_ascii_lowercase());
        }
    }

    pub fn mark_cloudflare_retried(&self, gid: &str) {
        if let Ok(mut set) = self.cloudflare_retried_gids.lock() {
            set.insert(gid.to_string());
        }
    }

    pub fn clear_cloudflare_retried(&self, gid: &str) {
        if let Ok(mut set) = self.cloudflare_retried_gids.lock() {
            set.remove(gid);
        }
    }

    pub fn clear_seeding_notified(&self, gid: &str) {
        if let Ok(mut set) = self.seeding_notified_gids.lock() {
            set.remove(gid);
        }
    }

    pub fn evict_speed_history(&self, gid: &str) {
        if let Ok(mut map) = self.speed_history.lock() {
            map.remove(gid);
        }
        if let Ok(mut order) = self.speed_order.lock() {
            order.retain(|g| g != gid);
        }
    }

    pub fn clear_low_speed_state(&self) {
        if let Ok(mut s) = self.low_speed_strikes.lock() {
            s.clear();
        }
        if let Ok(mut c) = self.low_speed_cooldown.lock() {
            c.clear();
        }
    }

    pub fn cancel_all_retries(&self) {
        if let Ok(mut handles) = self.retry_handles.lock() {
            for (_, handle) in handles.drain() {
                handle.abort();
            }
        }
        if let Ok(mut attempts) = self.retry_attempts.lock() {
            attempts.clear();
        }
        if let Ok(mut started) = self.retry_started_gids.lock() {
            started.clear();
        }
        self.sync_sleep_inhibit();
    }

    pub fn prevent_sleep_enabled(&self) -> bool {
        self.config
            .lock()
            .ok()
            .and_then(|cfg| {
                cfg.get_user_config()
                    .get("prevent-sleep-while-downloading")
                    .and_then(json_bool)
            })
            .unwrap_or(true)
    }

    pub fn sync_sleep_inhibit(&self) {
        // Held until the event is out, or an older state could be the last one told
        let mut awake = self.awake.lock().unwrap_or_else(|e| e.into_inner());
        // The timer of a retry stands still while the device sleeps
        let busy = self.busy.load(Ordering::Relaxed) || self.pending_retries() > 0;
        let downloading = busy && self.prevent_sleep_enabled();
        if *awake != downloading {
            *awake = downloading;
            self.emit(CoreEvent::DownloadActivityChanged { downloading });
        }
    }

    pub async fn run_pending_scripts_for_pair(&self, pair: &ScriptPair) {
        let pending = self
            .pending_script_runs
            .lock()
            .ok()
            .and_then(|mut map| map.remove(pair))
            .unwrap_or_default();
        for item in pending {
            let res = run_script(
                &item.command,
                &item.args,
                &item.path,
                &item.hash,
                &item.status,
                item.timeout_ms,
            )
            .await;
            if !res.success {
                tracing::warn!(
                    "[completion-script] exited with {:?}: {}",
                    res.exit_code,
                    res.stderr
                );
            }
        }
    }

    pub fn discard_pending_scripts_for_pair(&self, pair: &ScriptPair) {
        if let Ok(mut map) = self.pending_script_runs.lock() {
            map.remove(pair);
        }
    }

    fn schedule_session_save(&self, rt: &tokio::runtime::Handle) {
        let handle = rt.spawn(async move {
            tokio::time::sleep(Duration::from_millis(SESSION_SAVE_DEBOUNCE_MS)).await;
            if let Some(mgr) = engine::get_manager().await {
                let _ = mgr.save_session().await;
            }
        });
        if let Ok(mut guard) = self.session_save_handle.lock() {
            if let Some(prev) = guard.replace(handle) {
                prev.abort();
            }
        }
    }

    fn book_task_end_save(&self, now: Instant) -> Instant {
        let mut last = self
            .last_task_end_save
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let slot = match *last {
            Some(at) if at >= now => at,
            Some(at) => now.max(at + TASK_END_SAVE_GAP),
            None => now,
        };
        *last = Some(slot);
        slot
    }

    // Tasks that finish close together wait for one save, since each writes the whole list
    async fn save_after_task_end(&self) {
        tokio::time::sleep_until(self.book_task_end_save(Instant::now()).into()).await;
        if let Some(mgr) = engine::get_manager().await {
            let _ = mgr.save_session().await;
        }
    }

    pub fn cancel_shutdown_countdown(&self) {
        if let Ok(mut guard) = self.shutdown_cancel.lock() {
            if let Some(flag) = guard.take() {
                flag.store(true, Ordering::Relaxed);
                self.emit(CoreEvent::ShutdownCountdown { seconds_left: None });
            }
        }
    }

    pub fn get_speed_history(&self, gid: &str) -> (Vec<u64>, Vec<u64>) {
        self.speed_history
            .lock()
            .ok()
            .and_then(|map| {
                map.get(gid).map(|h| {
                    (
                        h.download.iter().copied().collect(),
                        h.upload.iter().copied().collect(),
                    )
                })
            })
            .unwrap_or_default()
    }

    pub async fn flush_stats(&self) {
        let pending = {
            let Ok(mut st) = self.stats_accum.lock() else {
                return;
            };
            if st.tasks.is_empty() {
                return;
            }
            let tasks: Vec<DownloadStatsTaskInput> = st
                .tasks
                .drain()
                .map(|(gid, acc)| DownloadStatsTaskInput {
                    gid,
                    kind: acc.kind,
                    first_completed_length: Some(acc.first_completed),
                    completed_length: acc.completed,
                    download_speed_sum: acc.dl_speed_sum,
                    upload_speed_sum: acc.ul_speed_sum,
                    samples: acc.samples.max(1),
                    starts_over: acc.starts_over,
                })
                .collect();
            DownloadStatsMinuteInput {
                minute: st.current_minute,
                month: st.current_month.clone(),
                tasks,
            }
        };
        match self.stats.record_minute(pending).await {
            Ok(()) => {
                if let Some(hook) = self.on_stats_recorded.get() {
                    hook();
                }
            }
            Err(e) => {
                tracing::warn!("Failed to record download stats minute: {e}");
            }
        }
    }

    pub fn ensure_active_sampler(self: &Arc<Self>, rt: &tokio::runtime::Handle) {
        if self.polling_active.swap(true, Ordering::SeqCst) {
            return;
        }
        let this = self.clone();
        let rt_handle = rt.clone();
        rt.spawn(async move {
            let mut traffic = Traffic::default();
            let mut was_idle = false;
            loop {
                let Some(mgr) = engine::get_manager().await else {
                    this.busy.store(false, Ordering::Relaxed);
                    this.sync_sleep_inhibit();
                    this.polling_active.store(false, Ordering::SeqCst);
                    break;
                };
                let stat = mgr.get_global_stat().await;
                let num_active = parse_u64(stat.get("numActive"));
                let num_waiting = parse_u64(stat.get("numWaiting"));
                let num_stopped = parse_u64(stat.get("numStopped"));
                let num_scheduled = parse_u64(stat.get("numScheduled"));
                let num_paused = parse_u64(stat.get("numPaused"));
                let num_completed = parse_u64(stat.get("numCompleted"));
                let num_stopped_error = parse_u64(stat.get("numStoppedError"));
                let download_speed = parse_u64(stat.get("downloadSpeed"));
                let upload_speed = parse_u64(stat.get("uploadSpeed"));

                let active_tasks = if num_active > 0 {
                    into_array(
                        mgr.tell_active(&[
                            "gid".into(),
                            "status".into(),
                            "kind".into(),
                            "totalLength".into(),
                            "completedLength".into(),
                            "downloadSpeed".into(),
                            "uploadSpeed".into(),
                            "seeder".into(),
                            "usenetStage".into(),
                            "verifiedLength".into(),
                        ])
                        .await,
                    )
                } else {
                    Vec::new()
                };

                let mut total_bytes = 0u64;
                let mut completed_bytes = 0u64;
                for t in &active_tasks {
                    total_bytes = total_bytes.saturating_add(parse_u64(t.get("totalLength")));
                    completed_bytes =
                        completed_bytes.saturating_add(parse_u64(t.get("completedLength")));
                }
                let progress = if num_active == 0 || total_bytes == 0 {
                    -1.0
                } else {
                    (completed_bytes as f64 / total_bytes as f64).clamp(0.0, 1.0)
                };

                let num_checking =
                    active_tasks.iter().filter(|t| is_checking_files(t)).count() as u64;
                if active_tasks.len() as u64 > num_checking {
                    this.saw_active_task.store(true, Ordering::Relaxed);
                }
                let pending = num_waiting
                    .saturating_sub(num_paused)
                    .saturating_sub(num_scheduled);
                let uploading = this.has_pending_upload_jobs().await;
                let idle = num_active == 0 && pending == 0 && !uploading;
                // A failed download is there a moment before its retry is counted
                if idle && !std::mem::replace(&mut was_idle, true) {
                    tokio::time::sleep(IDLE_RECHECK).await;
                    continue;
                }
                was_idle = idle;
                let on_phone = cfg!(target_os = "android");
                let transferring =
                    traffic.is_moving(&active_tasks, pending, Instant::now(), on_phone);
                this.busy
                    .store(transferring || uploading, Ordering::Relaxed);
                this.sync_sleep_inhibit();

                this.record_active_samples(&active_tasks).await;
                this.evaluate_low_speed(&active_tasks, &mgr, &rt_handle)
                    .await;

                let num_retrying = this.pending_retries();
                this.emit(CoreEvent::GlobalStatUpdated {
                    download_speed,
                    upload_speed,
                    num_active,
                    num_waiting,
                    num_paused,
                    num_stopped,
                    num_scheduled,
                    num_missed: parse_u64(stat.get("numScheduleMissed")),
                    num_completed,
                    num_stopped_error,
                    num_retrying,
                    num_checking,
                    progress,
                });

                if num_active == 0 && pending == 0 {
                    this.flush_stats().await;
                    let finished_everything =
                        this.saw_active_task.swap(false, Ordering::Relaxed) && num_waiting == 0;
                    if finished_everything && this.is_shutdown_enabled() {
                        this.maybe_trigger_shutdown_countdown(&rt_handle).await;
                    }
                }
                if idle {
                    this.polling_active.store(false, Ordering::SeqCst);
                    if let Some(mgr) = engine::get_manager().await {
                        let stat = mgr.get_global_stat().await;
                        let next_active = parse_u64(stat.get("numActive"));
                        let next_pending = parse_u64(stat.get("numWaiting"))
                            .saturating_sub(parse_u64(stat.get("numPaused")))
                            .saturating_sub(parse_u64(stat.get("numScheduled")));
                        let uploading = this.has_pending_upload_jobs().await;
                        if (next_active > 0
                            || next_pending > 0
                            || uploading
                            || this.pending_retries() != num_retrying)
                            && !this.polling_active.swap(true, Ordering::SeqCst)
                        {
                            continue;
                        }
                    }
                    break;
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        });
    }

    // What a check finds on the disk was not downloaded now
    pub(crate) async fn count_anew_after_check(&self, gids: Vec<String>) {
        let was_sampled = self
            .stats_accum
            .lock()
            .is_ok_and(|st| gids.iter().any(|gid| st.tasks.contains_key(gid)));
        if was_sampled {
            self.flush_stats().await;
        }
        if let Ok(mut st) = self.stats_accum.lock() {
            st.checked.extend(gids);
        }
    }

    pub(crate) fn cancel_count_anew(&self, gid: &str) {
        if let Ok(mut st) = self.stats_accum.lock() {
            st.checked.remove(gid);
        }
    }

    pub(crate) async fn record_active_samples(&self, tasks: &[Value]) {
        if tasks.is_empty() {
            return;
        }
        let checked: Vec<String> = tasks
            .iter()
            .filter(|task| is_checking_files(task))
            .filter_map(|task| Some(task.get("gid")?.as_str()?.to_string()))
            .collect();
        if !checked.is_empty() {
            self.count_anew_after_check(checked).await;
        }
        let now_secs = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs() as i64;
        let minute = (now_secs / 60) * 60;
        let dt = chrono::Local
            .timestamp_opt(now_secs, 0)
            .single()
            .unwrap_or_else(chrono::Local::now);
        let month = format!("{:04}-{:02}", dt.year(), dt.month());

        let should_flush = {
            let Ok(st) = self.stats_accum.lock() else {
                return;
            };
            !st.tasks.is_empty() && st.current_minute != minute
        };
        if should_flush {
            self.flush_stats().await;
        }

        let mut hist_map = self.speed_history.lock().unwrap_or_else(|e| e.into_inner());
        let mut order = self.speed_order.lock().unwrap_or_else(|e| e.into_inner());
        let mut accum = self.stats_accum.lock().unwrap_or_else(|e| e.into_inner());
        accum.current_minute = minute;
        accum.current_month = month;
        let sampled: HashSet<&str> = tasks
            .iter()
            .filter_map(|task| task.get("gid").and_then(Value::as_str))
            .collect();

        for task in tasks {
            let Some(gid) = task.get("gid").and_then(Value::as_str) else {
                continue;
            };
            let is_seeder = task.get("seeder").and_then(Value::as_str) == Some("true")
                || task.get("seeder").and_then(Value::as_bool) == Some(true);
            let kind = infer_task_kind(task);
            let uploads = matches!(kind.as_str(), "torrent" | "bt" | "ed2k")
                || task.get("bittorrent").is_some();
            let dl = if is_seeder {
                0
            } else {
                parse_u64(task.get("downloadSpeed"))
            };
            let ul = if uploads {
                parse_u64(task.get("uploadSpeed"))
            } else {
                0
            };
            let completed = parse_u64(task.get("completedLength"));

            if !hist_map.contains_key(gid) {
                order.push_back(gid.to_string());
                while order.len() > MAX_SPEED_HISTORY_GIDS {
                    let idle = order.iter().position(|g| !sampled.contains(g.as_str()));
                    let Some(evicted) = idle.and_then(|at| order.remove(at)) else {
                        break;
                    };
                    hist_map.remove(&evicted);
                }
            }
            let hist = hist_map.entry(gid.to_string()).or_default();
            if hist.download.len() >= MAX_SPEED_SAMPLES {
                hist.download.pop_front();
                hist.upload.pop_front();
            }
            hist.download.push_back(dl);
            hist.upload.push_back(ul);

            let is_unread = kind == "torrent" && parse_u64(task.get("totalLength")) == 0;
            if is_unread || is_checking_files(task) {
                continue;
            }
            let starts_over = accum.checked.remove(gid);
            let entry = accum
                .tasks
                .entry(gid.to_string())
                .or_insert_with(|| MinuteTaskAccum {
                    kind: kind.clone(),
                    first_completed: completed,
                    completed,
                    dl_speed_sum: 0,
                    ul_speed_sum: 0,
                    samples: 0,
                    starts_over,
                });
            if !kind.is_empty() {
                entry.kind = kind;
            }
            entry.completed = entry.completed.max(completed);
            entry.dl_speed_sum = entry.dl_speed_sum.saturating_add(dl);
            entry.ul_speed_sum = entry.ul_speed_sum.saturating_add(ul);
            entry.samples += 1;
        }
    }

    async fn evaluate_low_speed(
        self: &Arc<Self>,
        tasks: &[Value],
        mgr: &Arc<risuko_engine::engine::manager::TaskManager>,
        rt: &tokio::runtime::Handle,
    ) {
        let (enabled, threshold_kb, strike_threshold) = {
            let Ok(cfg) = self.config.lock() else {
                return;
            };
            let u = cfg.get_user_config();
            let en = u
                .get("auto-detect-low-speed-tasks")
                .and_then(json_bool)
                .unwrap_or(false);
            let thr = u
                .get("low-speed-threshold")
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                })
                .unwrap_or(20)
                .clamp(1, 10240);
            let strikes = u
                .get("low-speed-strike-threshold")
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                })
                .unwrap_or(5)
                .clamp(1, 20) as u32;
            (en, thr, strikes)
        };
        if !enabled {
            self.clear_low_speed_state();
            return;
        }
        let eligible_any = tasks.iter().any(is_low_speed_eligible);
        if !eligible_any {
            self.clear_low_speed_state();
            return;
        }
        let threshold_bytes = threshold_kb.saturating_mul(1024);
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;

        let mut to_recover = Vec::new();
        {
            let mut strikes = self
                .low_speed_strikes
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut cooldown = self
                .low_speed_cooldown
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut active = HashSet::new();
            for task in tasks {
                let Some(gid) = task.get("gid").and_then(Value::as_str) else {
                    continue;
                };
                if !is_low_speed_eligible(task) {
                    continue;
                }
                active.insert(gid.to_string());
                let speed = parse_u64(task.get("downloadSpeed"));
                if speed >= threshold_bytes {
                    strikes.remove(gid);
                    cooldown.remove(gid);
                } else {
                    let count = strikes.get(gid).copied().unwrap_or(0).saturating_add(1);
                    strikes.insert(gid.to_string(), count);
                    if count >= strike_threshold
                        && cooldown.get(gid).copied().unwrap_or(0) <= now_ms
                    {
                        strikes.insert(gid.to_string(), 0);
                        cooldown.insert(
                            gid.to_string(),
                            now_ms.saturating_add(LOW_SPEED_RECOVER_COOLDOWN_MS),
                        );
                        to_recover.push(gid.to_string());
                    }
                }
            }
            strikes.retain(|g, _| active.contains(g));
            cooldown.retain(|g, _| active.contains(g));
        }
        for gid in to_recover {
            let this = self.clone();
            let mgr = mgr.clone();
            rt.spawn(async move {
                this.mark_ui_pause(&gid);
                if mgr.pause(&gid).await.is_err() {
                    return;
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
                let still_paused = mgr
                    .tell_status(&gid, &["status".into()])
                    .await
                    .ok()
                    .and_then(|t| t.get("status").and_then(Value::as_str).map(str::to_string))
                    .as_deref()
                    == Some("paused");
                if still_paused && mgr.unpause(&gid).await.is_ok() {
                    let _ = mgr.save_session().await;
                }
            });
        }
    }

    pub fn handle_engine_event(
        self: &Arc<Self>,
        rt: &tokio::runtime::Handle,
        event: &str,
        payload: Value,
    ) {
        if event.starts_with("engine:upload-") {
            self.emit(CoreEvent::UploadChanged {
                event: event.to_string(),
                payload,
            });
            if matches!(
                event,
                "engine:upload-complete" | "engine:upload-error" | "engine:upload-cancelled"
            ) {
                let this = self.clone();
                let rt_handle = rt.clone();
                rt.spawn(async move {
                    this.maybe_trigger_shutdown_countdown(&rt_handle).await;
                });
            } else {
                self.ensure_active_sampler(rt);
            }
            return;
        }

        let gid = payload
            .get("gid")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();

        match event {
            "engine:download-start" => {
                self.cancel_shutdown_countdown();
                self.saw_active_task.store(true, Ordering::Relaxed);
                self.schedule_session_save(rt);
                if !gid.is_empty() {
                    let self_started = self
                        .retry_started_gids
                        .lock()
                        .map(|mut set| set.remove(&gid))
                        .unwrap_or(false);
                    if self_started {
                        self.clear_retry_timer(&gid);
                    } else {
                        self.clear_retry_state(&gid);
                    }
                    let already_seeding = self
                        .seeding_notified_gids
                        .lock()
                        .map(|set| set.contains(&gid))
                        .unwrap_or(false);
                    if !already_seeding {
                        let this = self.clone();
                        rt.spawn(async move {
                            let Some(mgr) = engine::get_manager().await else {
                                return;
                            };
                            let Ok(task) = mgr
                                .tell_status(
                                    &gid,
                                    &[
                                        "dir".into(),
                                        "files".into(),
                                        "bittorrent".into(),
                                        "seeder".into(),
                                    ],
                                )
                                .await
                            else {
                                return;
                            };
                            if task["seeder"].as_str() == Some("true") {
                                return;
                            }
                            if task["bittorrent"].is_object()
                                && mgr.get_option(&gid).await.ok().is_some_and(|opts| {
                                    opts["risuko-seed-in-place"] == true
                                        || opts["risuko-seed-in-place"] == "true"
                                })
                            {
                                return;
                            }
                            if let Some(dir) = task
                                .get("dir")
                                .and_then(Value::as_str)
                                .map(str::trim)
                                .filter(|s| !s.is_empty())
                            {
                                this.record_history_dir_locally(dir);
                            }
                            let name = task_display_name(&task, &gid);
                            this.emit(CoreEvent::DownloadStarted { gid, name });
                        });
                    }
                }
                self.ensure_active_sampler(rt);
                self.notify_task_list_changed(rt);
            }
            "engine:download-pause" => {
                self.schedule_session_save(rt);
                let user_initiated = self.take_ui_pause(&gid);
                if user_initiated || gid.is_empty() {
                    let this = self.clone();
                    let gid_clone = gid.clone();
                    let rt_handle = rt.clone();
                    rt.spawn(async move {
                        let name = fetch_task_name(&gid_clone)
                            .await
                            .unwrap_or_else(|| gid_clone.clone());
                        this.emit(CoreEvent::DownloadPaused {
                            gid: gid_clone,
                            name,
                            user_initiated: true,
                            count: 1,
                        });
                        this.notify_task_list_changed(&rt_handle);
                    });
                } else {
                    self.notify_task_list_changed(rt);
                    if let Ok(mut list) = self.paused_elsewhere.lock() {
                        list.push(gid);
                    }
                    let should_spawn = self
                        .pause_notice_handle
                        .lock()
                        .ok()
                        .is_some_and(|g| g.is_none());
                    if should_spawn {
                        let this = self.clone();
                        let handle = rt.spawn(async move {
                            tokio::time::sleep(Duration::from_millis(PAUSE_NOTICE_COALESCE_MS))
                                .await;
                            let mut gids = {
                                if let Ok(mut g) = this.pause_notice_handle.lock() {
                                    *g = None;
                                }
                                this.paused_elsewhere
                                    .lock()
                                    .map(|mut v| std::mem::take(&mut *v))
                                    .unwrap_or_default()
                            };
                            if gids.is_empty() {
                                return;
                            }
                            let Some(mgr) = engine::get_manager().await else {
                                return;
                            };
                            if gids.len() > 1 {
                                let mut still_paused = Vec::new();
                                for id in gids {
                                    if mgr
                                        .tell_status(&id, &["status".into()])
                                        .await
                                        .ok()
                                        .and_then(|t| {
                                            t.get("status")
                                                .and_then(Value::as_str)
                                                .map(str::to_string)
                                        })
                                        .as_deref()
                                        == Some("paused")
                                    {
                                        still_paused.push(id);
                                    }
                                }
                                gids = still_paused;
                            }
                            if gids.len() > 1 {
                                this.emit(CoreEvent::DownloadPaused {
                                    gid: gids[0].clone(),
                                    name: String::new(),
                                    user_initiated: false,
                                    count: gids.len() as u64,
                                });
                            } else if let Some(first) = gids.into_iter().next() {
                                if let Ok(task) = mgr
                                    .tell_status(
                                        &first,
                                        &["status".into(), "bittorrent".into(), "files".into()],
                                    )
                                    .await
                                {
                                    if task.get("status").and_then(Value::as_str) == Some("paused")
                                    {
                                        let name = task_display_name(&task, &first);
                                        this.emit(CoreEvent::DownloadPaused {
                                            gid: first,
                                            name,
                                            user_initiated: false,
                                            count: 1,
                                        });
                                    }
                                }
                            }
                        });
                        if let Ok(mut g) = self.pause_notice_handle.lock() {
                            *g = Some(handle);
                        }
                    }
                }
            }
            "engine:download-stop" => {
                if !gid.is_empty() {
                    self.clear_retry_state(&gid);
                    self.clear_seeding_notified(&gid);
                    let this = self.clone();
                    rt.spawn(async move {
                        if let Some(mgr) = engine::get_manager().await {
                            let _ = mgr.save_session().await;
                        }
                        if let Some(name) = fetch_task_name(&gid).await {
                            this.emit(CoreEvent::DownloadStopped { gid, name });
                        }
                    });
                }
                self.notify_task_list_changed(rt);
            }
            "engine:download-complete" | "engine:bt-download-complete" => {
                let seeded = payload
                    .get("seeded")
                    .or_else(|| payload.get("seeding"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let is_bt_event = event == "engine:bt-download-complete";
                let this = self.clone();
                let rt_handle = rt.clone();
                rt.spawn(async move {
                    this.clear_retry_state(&gid);
                    if !is_bt_event {
                        this.clear_seeding_notified(&gid);
                        if seeded {
                            this.save_after_task_end().await;
                            this.notify_task_list_changed(&rt_handle);
                            this.maybe_trigger_shutdown_countdown(&rt_handle).await;
                            return;
                        }
                    } else {
                        if !seeded {
                            this.notify_task_list_changed(&rt_handle);
                            return;
                        }
                        let newly_inserted = this
                            .seeding_notified_gids
                            .lock()
                            .map(|mut set| set.insert(gid.clone()))
                            .unwrap_or(true);
                        if !newly_inserted {
                            this.notify_task_list_changed(&rt_handle);
                            return;
                        }
                    }
                    let finished = finalize_completed_task(&gid).await;
                    this.save_after_task_end().await;
                    this.spawn_completion_script(
                        &rt_handle,
                        gid.clone(),
                        finished.path,
                        finished.info_hash,
                        "complete",
                    );
                    this.emit(CoreEvent::DownloadComplete {
                        gid: gid.clone(),
                        name: finished.name,
                        folder_path: finished.folder,
                        seeded: is_bt_event && seeded,
                        missing_parts: finished.missing_parts,
                    });
                    this.notify_task_list_changed(&rt_handle);
                    if !is_bt_event {
                        this.maybe_trigger_shutdown_countdown(&rt_handle).await;
                    }
                });
            }
            "engine:bt-files-checked" => {
                let missing = parse_u64(payload.get("missing"));
                let paused = payload["paused"] == true;
                if missing > 0 {
                    self.clear_seeding_notified(&gid);
                    if !paused {
                        self.cancel_shutdown_countdown();
                        self.saw_active_task.store(true, Ordering::Relaxed);
                    }
                }
                self.schedule_session_save(rt);
                self.ensure_active_sampler(rt);
                let this = self.clone();
                let rt_handle = rt.clone();
                rt.spawn(async move {
                    let Some(task) = fetch_checked_task(&gid).await else {
                        return;
                    };
                    let name = task_display_name(&task, &gid);
                    this.count_anew_after_check(vec![gid.clone()]).await;
                    if paused {
                        this.record_active_samples(&[task]).await;
                        this.flush_stats().await;
                    }
                    this.emit(CoreEvent::FilesChecked(CheckedFiles {
                        gid,
                        name,
                        missing,
                        paused,
                    }));
                    this.notify_task_list_changed(&rt_handle);
                });
            }
            "engine:download-error" => {
                let this = self.clone();
                let rt_handle = rt.clone();
                rt.spawn(async move {
                    let (name, error_code, error_message, uri, path, hash, usenet_repair_failure) =
                        fetch_error_details(&gid).await;
                    // Before the save, or Android could stop its service with the retry not yet counted
                    let will_retry = this.maybe_schedule_auto_retry(
                        &gid,
                        &error_code,
                        &error_message,
                        &rt_handle,
                    );
                    this.save_after_task_end().await;
                    this.spawn_completion_script(&rt_handle, gid.clone(), path, hash, "error");
                    if error_code == "315" {
                        this.clear_retry_state(&gid);
                        let host = extract_cloudflare_host(&error_message, &uri);
                        let skipped = !host.is_empty()
                            && this
                                .cloudflare_skip_hosts
                                .lock()
                                .map(|s| s.contains(&host))
                                .unwrap_or(false);
                        if !skipped {
                            let retried = this
                                .cloudflare_retried_gids
                                .lock()
                                .map(|s| s.contains(&gid))
                                .unwrap_or(false);
                            this.emit(CoreEvent::CloudflareChallenge {
                                gid: gid.clone(),
                                host,
                                url: uri,
                                task_name: name,
                                retried,
                            });
                            this.notify_task_list_changed(&rt_handle);
                            return;
                        }
                        this.emit(CoreEvent::DownloadError {
                            gid,
                            name,
                            error_code,
                            error_message,
                            will_retry: false,
                            usenet_repair_failure,
                        });
                        this.notify_task_list_changed(&rt_handle);
                        return;
                    }
                    this.emit(CoreEvent::DownloadError {
                        gid,
                        name,
                        error_code,
                        error_message,
                        will_retry,
                        usenet_repair_failure,
                    });
                    this.notify_task_list_changed(&rt_handle);
                    if !will_retry {
                        this.maybe_trigger_shutdown_countdown(&rt_handle).await;
                    }
                });
            }
            _ => {
                // Android decides by the counts whether its service stays
                self.ensure_active_sampler(rt);
                self.notify_task_list_changed(rt);
            }
        }
    }

    fn record_history_dir_locally(&self, dir: &str) {
        let Ok(mut cfg) = self.config.lock() else {
            return;
        };
        let mut hist: Vec<String> = cfg
            .get_user_config()
            .get("history-directories")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        let before = hist.clone();
        record_history_directory(&mut hist, dir);
        if hist != before {
            let mut updates = Map::new();
            updates.insert(
                "history-directories".into(),
                Value::Array(hist.into_iter().map(Value::String).collect()),
            );
            let _ = cfg.set_user_config_map(&updates);
        }
    }

    pub fn pending_retries(&self) -> u64 {
        self.retry_handles.lock().map_or(0, |handles| {
            handles.values().filter(|h| !h.is_finished()).count() as u64
        })
    }

    fn clear_retry_timer(&self, gid: &str) {
        if let Ok(mut map) = self.retry_handles.lock() {
            if let Some(handle) = map.remove(gid) {
                handle.abort();
            }
        }
    }

    pub(crate) fn clear_all_retries(&self) {
        let gids: Vec<String> = self
            .retry_handles
            .lock()
            .map(|handles| handles.keys().cloned().collect())
            .unwrap_or_default();
        for gid in gids {
            self.clear_retry_state(&gid);
        }
    }

    pub(crate) fn clear_retry_state(&self, gid: &str) {
        self.clear_retry_timer(gid);
        if let Ok(mut map) = self.retry_attempts.lock() {
            map.remove(gid);
        }
        if let Ok(mut set) = self.retry_started_gids.lock() {
            set.remove(gid);
        }
        self.sync_sleep_inhibit();
    }

    fn auto_retry_enabled(&self) -> bool {
        self.config
            .lock()
            .ok()
            .and_then(|cfg| cfg.get_user_config().get("auto-retry").and_then(json_bool))
            .unwrap_or(false)
    }

    pub(crate) fn maybe_schedule_auto_retry(
        self: &Arc<Self>,
        gid: &str,
        error_code: &str,
        error_message: &str,
        rt: &tokio::runtime::Handle,
    ) -> bool {
        if engine::is_permanent_error(Some(error_code))
            || is_missing_yt_dlp(error_code, error_message)
        {
            return false;
        }
        let (enabled, strategy, interval_secs, max_attempts) = {
            let Ok(cfg) = self.config.lock() else {
                return false;
            };
            let u = cfg.get_user_config();
            let en = u.get("auto-retry").and_then(json_bool).unwrap_or(false);
            let strat = u
                .get("auto-retry-strategy")
                .and_then(Value::as_str)
                .unwrap_or("static")
                .to_string();
            let interval = u
                .get("auto-retry-interval")
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                })
                .unwrap_or(5)
                .clamp(1, 300);
            let max_att = u
                .get("auto-retry-max-attempts")
                .and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                })
                .unwrap_or(5)
                .clamp(0, 1000) as u32;
            (en, strat, interval, max_att)
        };
        if !enabled {
            return false;
        }
        let next_attempt = {
            let mut map = self
                .retry_attempts
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let next = map.get(gid).copied().unwrap_or(0).saturating_add(1);
            if max_attempts > 0 && next > max_attempts {
                return false;
            }
            map.insert(gid.to_string(), next);
            next
        };
        let delay_ms = retry_delay_ms(&strategy, interval_secs, next_attempt);
        self.clear_retry_timer(gid);
        let this = self.clone();
        let gid_owned = gid.to_string();
        let rt_handle = rt.clone();
        let handle = rt.spawn(async move {
            tokio::time::sleep(Duration::from_millis(delay_ms)).await;
            if !this.retry_now(&gid_owned).await {
                if let Ok(mut handles) = this.retry_handles.lock() {
                    handles.remove(&gid_owned);
                }
                this.sync_sleep_inhibit();
                this.ensure_active_sampler(&rt_handle);
                this.emit(CoreEvent::TaskListChanged);
            }
        });
        if let Ok(mut handles) = self.retry_handles.lock() {
            handles.insert(gid.to_string(), handle);
        }
        self.sync_sleep_inhibit();
        self.ensure_active_sampler(rt);
        true
    }

    async fn retry_now(&self, gid: &str) -> bool {
        if !self.auto_retry_enabled() {
            return false;
        }
        let Some(mgr) = engine::get_manager().await else {
            return false;
        };
        let status = mgr.tell_status(gid, &["status".into()]).await;
        if !status.is_ok_and(|task| task["status"] == "error") {
            return false;
        }
        if let Ok(mut started) = self.retry_started_gids.lock() {
            started.insert(gid.to_string());
        }
        let restarted = mgr.unpause(gid).await.is_ok();
        if !restarted {
            if let Ok(mut started) = self.retry_started_gids.lock() {
                started.remove(gid);
            }
        }
        restarted
    }

    fn spawn_completion_script(
        self: &Arc<Self>,
        rt: &tokio::runtime::Handle,
        gid: String,
        path: String,
        hash: String,
        status: &'static str,
    ) {
        let this = self.clone();
        rt.spawn(async move {
            this.maybe_run_completion_script(&gid, &path, &hash, status)
                .await;
        });
    }

    async fn maybe_run_completion_script(&self, gid: &str, path: &str, hash: &str, status: &str) {
        if cfg!(target_os = "android") {
            return;
        }
        let global = {
            let Ok(cfg) = self.config.lock() else {
                return;
            };
            let u = cfg.get_user_config();
            (
                u.get("completion-script-enabled")
                    .and_then(json_bool)
                    .unwrap_or(false),
                u.get("completion-script-command")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .trim()
                    .to_string(),
                u.get("completion-script-args")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_string(),
                u.get("completion-script-timeout-ms")
                    .and_then(parse_positive_timeout_ms),
            )
        };
        let (task_opts, task_status) = match engine::get_manager().await {
            Some(mgr) => (
                mgr.get_option(gid).await.ok(),
                mgr.tell_status(gid, &["status".into(), "seeder".into()])
                    .await
                    .ok(),
            ),
            None => (None, None),
        };
        let (enabled, command, args, timeout_ms) =
            resolve_completion_script_options(global, task_opts.as_ref());
        if !enabled || command.is_empty() {
            return;
        }
        if let Some(ref live) = task_status {
            if !completion_script_state_fits(live, status) {
                return;
            }
        }
        let pair = ScriptPair::new(&command, &args);
        if pair.too_long() || self.approvals.is_declined(&pair) {
            return;
        }
        if !self.approvals.is_approved_async(&pair).await {
            if let Ok(mut map) = self.pending_script_runs.lock() {
                let entry = map.entry(pair).or_default();
                if !entry
                    .iter()
                    .any(|item| item.gid == gid && item.status == status)
                {
                    entry.push(PendingScriptRun {
                        command: command.clone(),
                        args: args.clone(),
                        gid: gid.to_string(),
                        path: path.to_string(),
                        hash: hash.to_string(),
                        status: status.to_string(),
                        timeout_ms,
                    });
                }
            }
            self.emit(CoreEvent::ScriptApprovalRequired {
                command,
                args,
                gid: gid.to_string(),
                status: status.to_string(),
            });
            return;
        }
        // The finished state has to be on disk first, or a crash would run the script again
        if let Some(mgr) = engine::get_manager().await {
            let _ = mgr.save_session().await;
        }
        let res = run_script(&command, &args, path, hash, status, timeout_ms).await;
        if !res.success {
            tracing::warn!(
                "[completion-script] exited with {:?}: {}",
                res.exit_code,
                res.stderr
            );
        }
    }

    fn is_shutdown_enabled(&self) -> bool {
        self.config
            .lock()
            .ok()
            .and_then(|c| {
                c.get_user_config()
                    .get("shutdown-when-complete")
                    .and_then(json_bool)
            })
            .unwrap_or(false)
    }

    fn reset_shutdown_flag(&self) {
        if let Ok(mut cfg) = self.config.lock() {
            let mut updates = Map::new();
            updates.insert("shutdown-when-complete".into(), Value::Bool(false));
            let _ = cfg.set_user_config_map(&updates);
        }
    }

    async fn maybe_trigger_shutdown_countdown(self: &Arc<Self>, rt: &tokio::runtime::Handle) {
        if cfg!(target_os = "android") || !self.is_shutdown_enabled() {
            return;
        }
        let Some(mgr) = engine::get_manager().await else {
            return;
        };
        let stat = mgr.get_global_stat().await;
        if parse_u64(stat.get("numActive")) > 0
            || parse_u64(stat.get("numWaiting")) > 0
            || self.has_pending_upload_jobs().await
        {
            return;
        }
        let cancel = Arc::new(AtomicBool::new(false));
        if let Ok(mut guard) = self.shutdown_cancel.lock() {
            if let Some(prev) = guard.replace(cancel.clone()) {
                prev.store(true, Ordering::Relaxed);
            }
        }
        let this = self.clone();
        rt.spawn(async move {
            for secs in (1..=SHUTDOWN_COUNTDOWN_SECS).rev() {
                if cancel.load(Ordering::Relaxed) {
                    return;
                }
                if !this.is_shutdown_enabled() || this.has_pending_upload_jobs().await {
                    let is_current = this.shutdown_cancel.lock().ok().is_some_and(|mut g| {
                        if g.as_ref().is_some_and(|c| Arc::ptr_eq(c, &cancel)) {
                            *g = None;
                            true
                        } else {
                            false
                        }
                    });
                    if is_current {
                        this.emit(CoreEvent::ShutdownCountdown { seconds_left: None });
                    }
                    return;
                }
                this.emit(CoreEvent::ShutdownCountdown {
                    seconds_left: Some(secs),
                });
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
            if cancel.load(Ordering::Relaxed) {
                return;
            }
            let still_should_shutdown = this.is_shutdown_enabled()
                && !this.has_pending_upload_jobs().await
                && match engine::get_manager().await {
                    Some(mgr) => {
                        let stat = mgr.get_global_stat().await;
                        parse_u64(stat.get("numActive")) == 0
                            && parse_u64(stat.get("numWaiting")) == 0
                    }
                    None => true,
                };
            let is_current = this.shutdown_cancel.lock().ok().is_some_and(|mut g| {
                if g.as_ref().is_some_and(|c| Arc::ptr_eq(c, &cancel)) {
                    *g = None;
                    true
                } else {
                    false
                }
            });
            if is_current {
                this.emit(CoreEvent::ShutdownCountdown { seconds_left: None });
                if still_should_shutdown {
                    this.reset_shutdown_flag();
                    this.emit(CoreEvent::ShutdownTriggered);
                }
            }
        });
    }
}

pub struct CoreEventSink {
    policies: Arc<RuntimePolicies>,
    rt: tokio::runtime::Handle,
}

impl CoreEventSink {
    pub fn new(policies: Arc<RuntimePolicies>, rt: tokio::runtime::Handle) -> Self {
        Self { policies, rt }
    }
}

impl EventSink for CoreEventSink {
    fn emit(&self, event: &str, payload: Value) {
        self.policies.handle_engine_event(&self.rt, event, payload);
    }
}

pub fn parse_u64(v: Option<&Value>) -> u64 {
    match v {
        Some(Value::Number(n)) => n.as_u64().unwrap_or(0),
        Some(Value::String(s)) => s.trim().parse::<u64>().unwrap_or(0),
        _ => 0,
    }
}

fn infer_task_kind(task: &Value) -> String {
    if let Some(kind) = task
        .get("kind")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        return kind.to_ascii_lowercase();
    }
    if task.get("bittorrent").is_some() {
        return "torrent".to_string();
    }
    if let Some(uri) = task
        .get("files")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|f| f.get("uris"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|u| u.get("uri"))
        .and_then(Value::as_str)
    {
        let lower = uri.to_ascii_lowercase();
        if lower.starts_with("magnet:") {
            return "torrent".to_string();
        }
        if lower.starts_with("ed2k:") {
            return "ed2k".to_string();
        }
        if lower.starts_with("slsk:") {
            return "slsk".to_string();
        }
        if lower.starts_with("ftp:") || lower.starts_with("ftps:") || lower.starts_with("sftp:") {
            return "ftp".to_string();
        }
        if lower.contains(".m3u8") || lower.contains(".m3u") {
            return "m3u8".to_string();
        }
        if lower.contains(".nzb") {
            return "usenet".to_string();
        }
    }
    "http".to_string()
}

fn extract_cloudflare_host(error_message: &str, uri: &str) -> String {
    if let Some(idx) = error_message.find("host=") {
        let rest = &error_message[idx + 5..];
        let token = rest
            .split(|c: char| c.is_whitespace() || c == ',' || c == ';')
            .next()
            .unwrap_or("")
            .trim();
        if !token.is_empty() {
            return token.to_ascii_lowercase();
        }
    }
    risuko_http::Url::parse(uri)
        .ok()
        .and_then(|u| u.host_str().map(str::to_ascii_lowercase))
        .unwrap_or_default()
}

fn is_missing_yt_dlp(error_code: &str, error_message: &str) -> bool {
    if error_code == "540" {
        return true;
    }
    let lower = error_message.to_ascii_lowercase();
    lower.contains("yt-dlp is not available")
        || (lower.contains("yt-dlp") && lower.contains("command not found"))
}

fn parse_positive_timeout_ms(v: &Value) -> Option<u64> {
    if let Some(n) = v.as_u64() {
        return (n > 0).then_some(n);
    }
    if let Some(f) = v.as_f64() {
        if f.is_finite() && f >= 1.0 {
            return Some(f.floor() as u64);
        }
        return None;
    }
    v.as_str().and_then(|s| {
        let f = s.trim().parse::<f64>().ok()?;
        (f.is_finite() && f >= 1.0).then_some(f.floor() as u64)
    })
}

async fn fetch_checked_task(gid: &str) -> Option<Value> {
    let keys = [
        "gid",
        "kind",
        "totalLength",
        "completedLength",
        "bittorrent",
        "files",
    ];
    let mgr = engine::get_manager().await?;
    mgr.tell_status(gid, &keys.map(String::from)).await.ok()
}

async fn fetch_task_name(gid: &str) -> Option<String> {
    let task = engine::get_manager()
        .await?
        .tell_status(gid, &["bittorrent".into(), "files".into()])
        .await
        .ok()?;
    Some(task_display_name(&task, gid))
}

#[derive(Default)]
struct FinishedTask {
    name: String,
    folder: Option<String>,
    path: String,
    info_hash: String,
    missing_parts: bool,
}

async fn finalize_completed_task(gid: &str) -> FinishedTask {
    let unknown = || FinishedTask {
        name: gid.to_string(),
        ..Default::default()
    };
    let Some(mgr) = engine::get_manager().await else {
        return unknown();
    };
    let Ok(task) = mgr
        .tell_status(
            gid,
            &[
                "dir".into(),
                "files".into(),
                "bittorrent".into(),
                "infoHash".into(),
                "missingParts".into(),
            ],
        )
        .await
    else {
        return unknown();
    };
    let dir = task.get("dir").and_then(Value::as_str).map(str::to_string);
    let info_hash = task
        .get("infoHash")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();

    if let Some(files) = task.get("files").and_then(Value::as_array) {
        for file in files {
            if let Some(p) = file.get("path").and_then(Value::as_str) {
                let _ = rename_part_file(p);
            }
        }
    }
    let path = engine::task_path_from_status(&task, true);
    let folder = if path.is_empty() {
        dir
    } else {
        Some(path.clone())
    };
    FinishedTask {
        name: task_display_name(&task, gid),
        folder,
        path,
        info_hash,
        missing_parts: task.get("missingParts").and_then(Value::as_bool) == Some(true),
    }
}

async fn fetch_error_details(
    gid: &str,
) -> (
    String,
    String,
    String,
    String,
    String,
    String,
    Option<Value>,
) {
    let Some(mgr) = engine::get_manager().await else {
        return (
            gid.to_string(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            None,
        );
    };
    let Ok(task) = mgr
        .tell_status(
            gid,
            &[
                "errorCode".into(),
                "errorMessage".into(),
                "files".into(),
                "bittorrent".into(),
                "infoHash".into(),
                "dir".into(),
                "usenetRepairFailure".into(),
            ],
        )
        .await
    else {
        return (
            gid.to_string(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            String::new(),
            None,
        );
    };
    let name = task_display_name(&task, gid);
    let code = task
        .get("errorCode")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let msg = task
        .get("errorMessage")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let uri = task
        .get("files")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|f| f.get("uris"))
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(|u| u.get("uri"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let path = engine::task_path_from_status(&task, false);
    let hash = task
        .get("infoHash")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let usenet_repair_failure = task
        .get("usenetRepairFailure")
        .filter(|v| !v.is_null())
        .cloned();
    (name, code, msg, uri, path, hash, usenet_repair_failure)
}

pub fn task_display_name(task: &Value, fallback: &str) -> String {
    if let Some(name) = task
        .get("bittorrent")
        .and_then(|b| b.get("info"))
        .and_then(|i| i.get("name"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return name.to_string();
    }
    if let Some(path) = task
        .get("files")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|f| f.get("path"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        if let Some(file_name) = std::path::Path::new(path)
            .file_name()
            .and_then(|n| n.to_str())
        {
            let clean = crate::torrent_ops::strip_temp_download_suffix(file_name)
                .unwrap_or_else(|| file_name.to_string());
            if !clean.is_empty() {
                return clean;
            }
        }
    }
    if let Some(uri) = task
        .get("files")
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|f| f.get("uris"))
        .and_then(Value::as_array)
        .and_then(|arr| arr.first())
        .and_then(|u| u.get("uri"))
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty())
    {
        return uri.to_string();
    }
    fallback.to_string()
}

const MAX_RETRY_DELAY_MS: u64 = 900_000;

fn retry_delay_ms(strategy: &str, interval_secs: u64, next_attempt: u32) -> u64 {
    let base_ms = interval_secs.saturating_mul(1000).max(1_000);
    if strategy.eq_ignore_ascii_case("exponential") {
        let exp = next_attempt.saturating_sub(1).min(20);
        base_ms.saturating_mul(1u64 << exp).min(MAX_RETRY_DELAY_MS)
    } else {
        base_ms.min(MAX_RETRY_DELAY_MS)
    }
}

fn is_seeding(task: &Value) -> bool {
    task.get("seeder").and_then(json_bool) == Some(true)
}

pub(crate) fn is_checking_files(task: &Value) -> bool {
    task.get("verifiedLength").is_some()
}

fn waits_for_peers(task: &Value) -> bool {
    let kind = infer_task_kind(task);
    matches!(
        kind.as_str(),
        "torrent" | "ed2k" | "adc" | "gnutella" | "g2" | "slsk"
    ) && !is_checking_files(task)
        && parse_u64(task.get("downloadSpeed")) == 0
        && parse_u64(task.get("uploadSpeed")) == 0
}

#[derive(Default)]
struct Traffic {
    last_upload: Option<Instant>,
    quiet_since: HashMap<String, Instant>,
    held_up_since: Option<Instant>,
}

impl Traffic {
    fn is_moving(&mut self, tasks: &[Value], waiting: u64, now: Instant, on_phone: bool) -> bool {
        let (seeding, loading): (Vec<_>, Vec<_>) = tasks.iter().partition(|task| is_seeding(task));
        if seeding.is_empty() {
            self.last_upload = None;
        } else if seeding
            .iter()
            .any(|task| parse_u64(task.get("uploadSpeed")) > 0)
        {
            self.last_upload = Some(now);
        }
        // A torrent nobody shares would keep a phone awake until its battery is empty
        self.quiet_since = loading
            .iter()
            .filter(|task| on_phone && waits_for_peers(task))
            .filter_map(|task| task["gid"].as_str())
            .map(|gid| {
                let since = self.quiet_since.get(gid).copied().unwrap_or(now);
                (gid.to_string(), since)
            })
            .collect();
        let given_up = self
            .quiet_since
            .values()
            .filter(|since| now.duration_since(**since) >= PEER_WAIT)
            .count();
        let moving = loading.len() > given_up
            || self
                .last_upload
                .is_some_and(|at| now.duration_since(at) < UPLOAD_LULL);
        // A waiting download starts at once, unless downloads without peers take all the places
        self.held_up_since = if moving || waiting == 0 {
            None
        } else {
            self.held_up_since.or(Some(now))
        };
        moving
            || self
                .held_up_since
                .is_some_and(|since| now.duration_since(since) < START_WAIT)
    }
}

fn is_low_speed_eligible(task: &Value) -> bool {
    if task.get("status").and_then(Value::as_str) != Some("active") {
        return false;
    }
    if is_seeding(task) {
        return false;
    }
    if parse_u64(task.get("totalLength")) == 0 {
        return false;
    }
    if task
        .get("usenetStage")
        .and_then(Value::as_str)
        .is_some_and(|s| !s.is_empty())
    {
        return false;
    }
    let kind = infer_task_kind(task);
    matches!(kind.as_str(), "http" | "ftp" | "m3u8" | "media")
}

fn completion_script_state_fits(status: &Value, outcome: &str) -> bool {
    let state = status.get("status").and_then(Value::as_str);
    match (outcome, state) {
        ("error", Some("error" | "paused")) | ("complete", Some("complete")) => true,
        ("complete", Some("active")) => status.get("seeder").and_then(json_bool) == Some(true),
        _ => false,
    }
}

fn resolve_completion_script_options(
    global: (bool, String, String, Option<u64>),
    task_opts: Option<&Value>,
) -> (bool, String, String, Option<u64>) {
    let (mut enabled, mut command, mut args, mut timeout_ms) = global;
    if let Some(opts) = task_opts {
        let task_enabled = opts
            .get("risuko-completion-script-enabled")
            .and_then(json_bool);
        if let Some(en) = task_enabled {
            enabled = en;
        }
        if let Some(cmd) = opts
            .get("risuko-completion-script-command")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            command = cmd.to_string();
            if task_enabled.is_none() {
                enabled = true;
            }
        }
        if let Some(a) = opts
            .get("risuko-completion-script-args")
            .and_then(Value::as_str)
        {
            args = a.to_string();
        }
        if let Some(t) = opts
            .get("risuko-completion-script-timeout-ms")
            .and_then(parse_positive_timeout_ms)
        {
            timeout_ms = Some(t);
        }
    }
    (enabled, command, args, timeout_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Map};
    use std::collections::BTreeMap;

    fn make_policies(user_overrides: Value) -> (tempfile::TempDir, Arc<RuntimePolicies>) {
        let tmp = tempfile::tempdir().unwrap();
        let mut cfg = ConfigManager::with_dir(tmp.path().join("cfg")).unwrap();
        if let Value::Object(map) = user_overrides {
            cfg.set_user_config_map(&map).unwrap();
        }
        let storage: Arc<dyn risuko_engine::traits::StorageBackend> =
            Arc::new(crate::storage::AppStorage::new(tmp.path().join("data")));
        let stats = Arc::new(DownloadStatsManager::new(storage));
        let approvals = Arc::new(ApprovalStore::open_in(&tmp.path().join("cfg")));
        let policies = RuntimePolicies::new(Arc::new(Mutex::new(cfg)), stats, approvals);
        (tmp, policies)
    }

    #[test]
    fn a_seeding_task_keeps_the_computer_awake_only_while_it_uploads() {
        let start = Instant::now();
        let mut traffic = Traffic::default();
        let mut check = |task: Value, secs| {
            traffic.is_moving(&[task], 0, start + Duration::from_secs(secs), false)
        };
        let idle = json!({ "seeder": "true", "uploadSpeed": "0" });

        assert!(check(json!({ "downloadSpeed": "0" }), 0));
        assert!(check(json!({ "seeder": "false" }), 0));
        assert!(!check(idle.clone(), 1));
        assert!(check(json!({ "seeder": "true", "uploadSpeed": "9" }), 2));
        assert!(check(idle.clone(), 61));
        assert!(!check(idle, 62));

        assert!(check(json!({ "seeder": "true", "uploadSpeed": "9" }), 70));
        assert!(!traffic.is_moving(&[], 0, start + Duration::from_secs(71), false));
    }

    #[test]
    fn a_phone_may_sleep_when_a_download_finds_no_peers() {
        let start = Instant::now();
        let torrent = |speed| json!({ "gid": "t", "kind": "torrent", "downloadSpeed": speed });
        let check = |traffic: &mut Traffic, task: Value, minute: u64, on_phone| {
            let now = start + Duration::from_secs(minute * 60);
            traffic.is_moving(&[task], 0, now, on_phone)
        };

        let mut phone = Traffic::default();
        assert!(check(&mut phone, torrent("0"), 0, true));
        assert!(check(&mut phone, torrent("0"), 14, true));
        assert!(!check(&mut phone, torrent("0"), 15, true));
        assert!(check(&mut phone, torrent("9"), 16, true));
        assert!(check(&mut phone, torrent("0"), 17, true));
        assert!(check(&mut phone, torrent("0"), 31, true));
        assert!(!check(&mut phone, torrent("0"), 32, true));
        let checking = json!({ "gid": "t", "kind": "torrent", "verifiedLength": "0" });
        assert!(check(&mut phone, checking, 60, true));

        for (task, on_phone) in [
            (json!({ "gid": "h", "kind": "http" }), true),
            (torrent("0"), false),
        ] {
            let mut traffic = Traffic::default();
            assert!(check(&mut traffic, task.clone(), 0, on_phone));
            assert!(check(&mut traffic, task, 60, on_phone));
        }
    }

    #[test]
    fn a_waiting_download_counts_only_while_it_can_get_a_place() {
        let start = Instant::now();
        let stuck = [json!({ "gid": "e", "kind": "ed2k", "downloadSpeed": "0" })];
        let minute = |minute: u64| start + Duration::from_secs(minute * 60);

        let mut phone = Traffic::default();
        assert!(phone.is_moving(&stuck, 1, minute(0), true));
        assert!(phone.is_moving(&stuck, 1, minute(15), true));
        assert!(!phone.is_moving(&stuck, 1, minute(16), true));
        let running = [json!({ "gid": "h", "kind": "http" })];
        assert!(phone.is_moving(&running, 1, minute(17), true));
        assert!(phone.is_moving(&[], 1, minute(18), true));
        assert!(!phone.is_moving(&[], 1, minute(19), true));

        let mut computer = Traffic::default();
        assert!(computer.is_moving(&stuck, 1, minute(0), false));
        assert!(computer.is_moving(&stuck, 1, minute(60), false));
    }

    #[test]
    fn low_speed_eligibility_filters_seeding_zero_len_and_swarm_protocols() {
        assert!(is_low_speed_eligible(&json!({
            "status": "active",
            "kind": "http",
            "totalLength": "1024",
            "seeder": "false"
        })));
        assert!(is_low_speed_eligible(&json!({
            "status": "active",
            "kind": "media",
            "totalLength": "4096"
        })));
        assert!(!is_low_speed_eligible(&json!({
            "status": "active",
            "kind": "http",
            "totalLength": "0"
        })));
        assert!(!is_low_speed_eligible(&json!({
            "status": "active",
            "kind": "http",
            "totalLength": "1024",
            "seeder": "true"
        })));
        assert!(!is_low_speed_eligible(&json!({
            "status": "active",
            "kind": "torrent",
            "totalLength": "1024"
        })));
        assert!(!is_low_speed_eligible(&json!({
            "status": "active",
            "kind": "ed2k",
            "totalLength": "1024"
        })));
        assert!(!is_low_speed_eligible(&json!({
            "status": "active",
            "kind": "usenet",
            "totalLength": "1024",
            "usenetStage": "extracting"
        })));
    }

    #[test]
    fn tasks_that_finish_together_share_a_session_save() {
        let (_tmp, policies) = make_policies(json!({}));
        let start = Instant::now();
        let after = |ms| start + Duration::from_millis(ms);
        let slots = [0, 1, 150, 200, 250, 5_000].map(|ms| policies.book_task_end_save(after(ms)));
        assert_eq!(slots, [0, 200, 200, 200, 400, 5_000].map(after));
    }

    #[test]
    fn retry_delay_caps_exponential_at_fifteen_minutes() {
        assert_eq!(retry_delay_ms("exponential", 5, 1), 5_000);
        assert_eq!(retry_delay_ms("exponential", 5, 2), 10_000);
        assert_eq!(retry_delay_ms("exponential", 60, 10), 900_000);
        assert_eq!(retry_delay_ms("static", 60, 10), 60_000);
    }

    #[test]
    fn per_task_completion_script_command_enables_when_flag_unset() {
        let global = (false, String::new(), String::new(), None);
        let opts = json!({
            "risuko-completion-script-command": "/usr/local/bin/hook",
            "risuko-completion-script-args": "{path}"
        });
        let (en, cmd, args, _) = resolve_completion_script_options(global.clone(), Some(&opts));
        assert!(en);
        assert_eq!(cmd, "/usr/local/bin/hook");
        assert_eq!(args, "{path}");

        let disabled_opts = json!({
            "risuko-completion-script-enabled": false,
            "risuko-completion-script-command": "/usr/local/bin/hook"
        });
        let (en2, _, _, _) = resolve_completion_script_options(global, Some(&disabled_opts));
        assert!(!en2);
    }

    #[tokio::test]
    async fn a_burst_of_engine_events_changes_the_list_once_and_later_ones_still_arrive() {
        let _turn = crate::ENGINE_TESTS.lock().await;
        let (_tmp, policies) = make_policies(json!({}));
        let rt = tokio::runtime::Handle::current();
        let mut events = policies.subscribe();

        for _ in 0..2 {
            for _ in 0..100 {
                policies.handle_engine_event(&rt, "engine:task-list-changed", json!({}));
            }
            tokio::time::sleep(LIST_CHANGE_COALESCE * 4).await;
            assert!(matches!(events.try_recv(), Ok(CoreEvent::TaskListChanged)));
            assert!(events.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn a_lossless_feed_keeps_every_event_of_a_burst() {
        let (_tmp, policies) = make_policies(json!({}));
        let mut feed = policies.subscribe_lossless();
        let mut events = policies.subscribe();
        let paused = |count| CoreEvent::DownloadPaused {
            gid: "g".to_string(),
            name: "name".to_string(),
            user_initiated: true,
            count,
        };

        for count in 0..1000 {
            policies.emit(paused(count));
        }
        assert!(matches!(
            events.try_recv(),
            Err(broadcast::error::TryRecvError::Lagged(_))
        ));
        for expected in 0..1000 {
            let Ok(CoreEvent::DownloadPaused { count, .. }) = feed.try_recv() else {
                panic!("event {expected} is missing");
            };
            assert_eq!(count, expected);
        }

        drop(feed);
        policies.emit(paused(0));
        assert!(policies.lossless.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn only_a_check_that_starts_a_download_holds_off_the_shutdown() {
        let _turn = crate::ENGINE_TESTS.lock().await;
        let (_tmp, policies) = make_policies(json!({}));
        let rt = tokio::runtime::Handle::current();
        for (missing, paused, downloads) in [(0, false, false), (7, true, false), (7, false, true)]
        {
            let announced = &policies.seeding_notified_gids;
            announced.lock().unwrap().insert("g".into());
            let cancelled = Arc::new(AtomicBool::new(false));
            *policies.shutdown_cancel.lock().unwrap() = Some(cancelled.clone());

            let result = json!({ "gid": "g", "missing": missing, "paused": paused });
            policies.handle_engine_event(&rt, "engine:bt-files-checked", result);

            assert_eq!(announced.lock().unwrap().contains("g"), missing == 0);
            let saw_download = policies.saw_active_task.load(Ordering::Relaxed);
            assert_eq!(saw_download, downloads);
            assert_eq!(cancelled.load(Ordering::Relaxed), downloads);
        }
    }

    #[tokio::test]
    async fn files_found_by_a_check_do_not_count_as_downloaded() {
        let (_tmp, policies) = make_policies(json!({}));
        let task = |completed: u64| {
            let completed = completed.to_string();
            json!({ "gid": "g", "kind": "torrent", "totalLength": "1000", "completedLength": completed })
        };
        let received = async || {
            policies.flush_stats().await;
            let months = policies.stats.with_store(|store| store.monthly.clone());
            let months = months.await.into_values();
            months.flat_map(BTreeMap::into_values).sum::<u64>()
        };

        let mut magnet = task(0);
        magnet["totalLength"] = json!("0");
        policies.record_active_samples(&[magnet]).await;
        for completed in [100, 150] {
            policies.record_active_samples(&[task(completed)]).await;
        }
        assert_eq!(received().await, 50);

        policies.record_active_samples(&[task(170)]).await;
        for read in [0, 800] {
            let mut checked = task(read);
            checked["verifiedLength"] = json!(read.to_string());
            policies.record_active_samples(&[checked]).await;
        }
        for completed in [800, 830] {
            policies.record_active_samples(&[task(completed)]).await;
        }
        assert_eq!(received().await, 50 + 20 + 30);

        // Over before the next sample
        policies.count_anew_after_check(vec!["g".into()]).await;
        for completed in [900, 910] {
            policies.record_active_samples(&[task(completed)]).await;
        }
        assert_eq!(received().await, 100 + 10);

        policies.count_anew_after_check(vec!["g".into()]).await;
        policies.cancel_count_anew("g");
        assert!(!policies.stats_accum.lock().unwrap().checked.contains("g"));
        policies.record_active_samples(&[task(940)]).await;
        assert_eq!(received().await, 100 + 10 + 30);
    }

    #[tokio::test]
    async fn speed_history_builds_up_for_more_tasks_than_the_cap() {
        let (_tmp, policies) = make_policies(json!({}));
        let tasks: Vec<Value> = (0..MAX_SPEED_HISTORY_GIDS + 50)
            .map(|i| json!({ "gid": format!("g{i}"), "kind": "http", "downloadSpeed": "1" }))
            .collect();

        policies.record_active_samples(&tasks).await;
        policies.record_active_samples(&tasks).await;
        for i in 0..tasks.len() {
            assert_eq!(policies.get_speed_history(&format!("g{i}")).0.len(), 2);
        }

        let newcomer = [json!({ "gid": "new", "kind": "http" })];
        policies.record_active_samples(&newcomer).await;
        assert_eq!(
            policies.speed_history.lock().unwrap().len(),
            MAX_SPEED_HISTORY_GIDS
        );
        assert_eq!(policies.get_speed_history("new").0.len(), 1);
    }

    #[tokio::test]
    async fn auto_retry_skips_permanent_codes_and_resets_on_user_start() {
        let (_tmp, policies) = make_policies(json!({
            "auto-retry": true,
            "auto-retry-interval": 60,
            "auto-retry-max-attempts": 2,
            "auto-retry-strategy": "static"
        }));
        let rt = tokio::runtime::Handle::current();

        assert!(!policies.maybe_schedule_auto_retry("g1", "401", "", &rt));
        assert!(!policies.maybe_schedule_auto_retry("g1", "550", "", &rt));
        assert!(!policies.maybe_schedule_auto_retry("g1", "315", "", &rt));
        assert!(!policies.maybe_schedule_auto_retry("g1", "540", "", &rt));
        assert!(!policies.maybe_schedule_auto_retry("g1", "503", "yt-dlp is not available", &rt));
        assert_eq!(policies.pending_retries(), 0);

        assert!(policies.maybe_schedule_auto_retry("g1", "503", "", &rt));
        assert!(policies.maybe_schedule_auto_retry("g1", "503", "", &rt));
        assert!(!policies.maybe_schedule_auto_retry("g1", "503", "", &rt));
        assert_eq!(policies.pending_retries(), 1);

        policies
            .retry_started_gids
            .lock()
            .unwrap()
            .insert("g1".into());
        policies.handle_engine_event(&rt, "engine:download-start", json!({ "gid": "g1" }));
        assert!(!policies.maybe_schedule_auto_retry("g1", "503", "", &rt));

        policies.handle_engine_event(&rt, "engine:download-start", json!({ "gid": "g1" }));
        assert!(policies.maybe_schedule_auto_retry("g1", "503", "", &rt));
        policies.clear_retry_state("g1");
        assert_eq!(policies.pending_retries(), 0);
        let _ = Map::new();
    }

    #[tokio::test(start_paused = true)]
    async fn a_retry_that_finds_no_task_stops_counting() {
        let _turn = crate::ENGINE_TESTS.lock().await;
        let (_tmp, policies) = make_policies(json!({ "auto-retry": true }));
        let mut events = policies.subscribe();
        let mut next = async || {
            let event = tokio::time::timeout(Duration::from_secs(60), events.recv()).await;
            event.unwrap().unwrap()
        };
        let awake = |event| match event {
            CoreEvent::DownloadActivityChanged { downloading } => Some(downloading),
            _ => None,
        };
        let rt = tokio::runtime::Handle::current();
        assert!(policies.maybe_schedule_auto_retry("gone", "503", "", &rt));
        assert_eq!(policies.pending_retries(), 1);
        assert_eq!(awake(next().await), Some(true));
        assert_eq!(awake(next().await), Some(false));
        assert!(matches!(next().await, CoreEvent::TaskListChanged));
        assert_eq!(policies.pending_retries(), 0);

        let purge = RuntimePolicies::clear_all_retries;
        let switch_off = RuntimePolicies::cancel_all_retries;
        for end_all in [purge as fn(&RuntimePolicies), switch_off] {
            assert!(policies.maybe_schedule_auto_retry("waiting", "503", "", &rt));
            assert_eq!(awake(next().await), Some(true));
            end_all(&policies);
            assert_eq!(policies.pending_retries(), 0);
            assert_eq!(awake(next().await), Some(false));
        }
    }

    #[test]
    fn cloudflare_host_prefers_error_message_over_uri() {
        assert_eq!(
            extract_cloudflare_host(
                "Cloudflare challenge host=cdn.Example.com reason=403",
                "https://other.example.com/file"
            ),
            "cdn.example.com"
        );
        assert_eq!(
            extract_cloudflare_host("Cloudflare challenge", "https://Files.Example.org/a.zip"),
            "files.example.org"
        );
    }

    #[test]
    fn completion_script_options_accept_numeric_and_ignore_non_positive_timeout() {
        let global = (false, String::new(), String::new(), Some(60_000));
        let opts = json!({
            "risuko-completion-script-enabled": 1,
            "risuko-completion-script-command": "/bin/echo",
            "risuko-completion-script-timeout-ms": 0
        });
        let (en, cmd, _, timeout) = resolve_completion_script_options(global, Some(&opts));
        assert!(en);
        assert_eq!(cmd, "/bin/echo");
        assert_eq!(timeout, Some(60_000));
    }

    #[test]
    fn multi_file_torrent_path_uses_torrent_subfolder() {
        let task = json!({
            "dir": "/downloads",
            "bittorrent": { "info": { "name": "MyAlbum" } },
            "files": [
                { "path": "/downloads/MyAlbum/01.flac" },
                { "path": "/downloads/MyAlbum/02.flac" }
            ]
        });
        assert_eq!(
            engine::task_path_from_status(&task, true),
            "/downloads/MyAlbum"
        );
        assert_eq!(
            engine::task_path_from_status(&task, false),
            "/downloads/MyAlbum"
        );
    }
}
