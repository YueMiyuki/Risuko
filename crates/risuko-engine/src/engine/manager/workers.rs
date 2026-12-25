use super::*;

static WORKER_EPOCH: AtomicU64 = AtomicU64::new(1);

pub(super) fn register_task_limiter(
    registry: &risuko_util::sync::Mutex<HashMap<String, Arc<SpeedLimiter>>>,
    gid: &str,
    limit: u64,
) -> Arc<SpeedLimiter> {
    let limiter = Arc::new(SpeedLimiter::new(limit));
    let mut registry = registry.lock();
    registry.retain(|_, l| Arc::strong_count(l) > 1);
    registry.insert(gid.to_string(), limiter.clone());
    limiter
}

pub(super) type StartingWorkers =
    risuko_util::sync::Mutex<HashMap<String, (u64, CancellationToken)>>;

pub(super) fn next_worker_epoch() -> u64 {
    WORKER_EPOCH.fetch_add(1, Ordering::Relaxed)
}

fn clear_starting_worker(starting: &StartingWorkers, gid: &str, epoch: u64) {
    let mut guard = starting.lock();
    if guard.get(gid).map(|(e, _)| *e) == Some(epoch) {
        guard.remove(gid);
    }
}

pub(super) async fn register_active_download(
    active: &Arc<RwLock<HashMap<String, ActiveDownload>>>,
    starting: &StartingWorkers,
    gid: String,
    ad: ActiveDownload,
) {
    let epoch = ad.epoch;
    active.write().await.insert(gid.clone(), ad);
    clear_starting_worker(starting, &gid, epoch);
}

pub(super) fn cancel_starting_worker(starting: &StartingWorkers, gid: &str) {
    if let Some((_, token)) = starting.lock().get(gid).cloned() {
        token.cancel();
    }
}

pub(super) fn cancel_all_starting_workers(starting: &StartingWorkers) {
    let tokens: Vec<_> = starting
        .lock()
        .values()
        .map(|(_, token)| token.clone())
        .collect();
    for token in tokens {
        token.cancel();
    }
}

pub(super) async fn worker_startup_aborted(
    tasks: &Arc<RevLock>,
    gid: &str,
    cancel_token: &CancellationToken,
) -> bool {
    if cancel_token.is_cancelled() {
        return true;
    }
    let still_active = tasks
        .read()
        .await
        .iter()
        .any(|task| task.gid == gid && task.status == TaskStatus::Active);
    if still_active {
        false
    } else {
        cancel_token.cancel();
        true
    }
}

pub(super) async fn finish_if_startup_aborted(
    tasks: &Arc<RevLock>,
    active: &Arc<RwLock<HashMap<String, ActiveDownload>>>,
    events: &EventBroadcaster,
    gid: &str,
    worker_epoch: u64,
    proto_label: &'static str,
    counters: &Counters,
) -> bool {
    if !worker_startup_aborted(tasks, gid, &counters.cancel_token).await {
        return false;
    }
    finish_task(
        tasks,
        active,
        events,
        gid,
        worker_epoch,
        proto_label,
        counters,
        Err("cancelled".to_string()),
        |_| {},
        |task, _| task.total_length,
        |_, e| classify_error(e, proto_label),
    )
    .await;
    true
}

pub(super) enum RetryCookies {
    Given(Option<String>),
    Stored,
}

pub(super) struct ActiveDownload {
    pub(super) epoch: u64,
    pub(super) cancel_token: CancellationToken,
    pub(super) total: Arc<AtomicU64>,
    pub(super) completed: Arc<AtomicU64>,
    pub(super) speed: Arc<AtomicU64>,
    pub(super) connections: Arc<AtomicU32>,
    pub(super) chunk_completed: Vec<Arc<AtomicU64>>,
    pub(super) adopted_filename: Arc<risuko_util::sync::Mutex<Option<String>>>,
    pub(super) metalink_files: Vec<MetalinkWorkerFile>,
    pub(super) kad_status: Arc<risuko_util::sync::Mutex<Option<KadLookupStatus>>>,
    pub(super) ed2k_upload: Option<Arc<UploadStats>>,
    pub(super) mirrors: Option<Arc<http::MirrorTracker>>,
}

#[derive(Clone)]
pub(super) struct Counters {
    pub(super) cancel_token: CancellationToken,
    pub(super) total: Arc<AtomicU64>,
    pub(super) completed: Arc<AtomicU64>,
    pub(super) speed: Arc<AtomicU64>,
    pub(super) connections: Arc<AtomicU32>,
}

impl Counters {
    pub(super) fn new(total: u64, connections: u32) -> Self {
        Self {
            cancel_token: CancellationToken::new(),
            total: Arc::new(AtomicU64::new(total)),
            completed: Arc::new(AtomicU64::new(0)),
            speed: Arc::new(AtomicU64::new(0)),
            connections: Arc::new(AtomicU32::new(connections)),
        }
    }

    pub(super) fn resuming(total: u64, completed: u64, connections: u32) -> Self {
        let counters = Self::new(total, connections);
        counters.completed.store(completed, Ordering::Relaxed);
        counters
    }

    pub(super) fn to_active_plain(&self, epoch: u64) -> ActiveDownload {
        self.to_active(
            epoch,
            Vec::new(),
            Arc::new(risuko_util::sync::Mutex::new(None)),
        )
    }

    pub(super) fn to_active(
        &self,
        epoch: u64,
        chunk_completed: Vec<Arc<AtomicU64>>,
        adopted_filename: Arc<risuko_util::sync::Mutex<Option<String>>>,
    ) -> ActiveDownload {
        ActiveDownload {
            epoch,
            cancel_token: self.cancel_token.clone(),
            total: self.total.clone(),
            completed: self.completed.clone(),
            speed: self.speed.clone(),
            connections: self.connections.clone(),
            chunk_completed,
            adopted_filename,
            metalink_files: Vec::new(),
            kad_status: Arc::new(risuko_util::sync::Mutex::new(None)),
            ed2k_upload: None,
            mirrors: None,
        }
    }
}

pub(super) fn mirror_progress(
    task: &DownloadTask,
    tracker: &http::MirrorTracker,
) -> Vec<MirrorStat> {
    if task.uris.len() < 2 {
        return Vec::new();
    }
    tracker.snapshot()
}

fn settle_mirror_progress(
    task: &mut DownloadTask,
    worker_uris: &[String],
    tracker: &http::MirrorTracker,
) {
    if task.uris == worker_uris {
        task.mirror_progress = mirror_progress(task, tracker);
    }
}

pub(super) fn chunk_progress(chunks: &[Arc<AtomicU64>], total: u64) -> Vec<ChunkProgress> {
    if chunks.is_empty() {
        return Vec::new();
    }
    let split_count = chunks.len() as u64;
    let chunk_size = total / split_count;
    chunks
        .iter()
        .enumerate()
        .map(|(i, cc)| {
            let baseline = if i as u64 == split_count - 1 {
                total - chunk_size * (split_count - 1)
            } else {
                chunk_size
            };
            let completed = cc.load(Ordering::Relaxed);
            ChunkProgress {
                completed,
                total: completed.max(baseline),
            }
        })
        .collect()
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn finish_task(
    tasks: &Arc<RevLock>,
    active: &Arc<RwLock<HashMap<String, ActiveDownload>>>,
    events: &EventBroadcaster,
    gid: &str,
    worker_epoch: u64,
    proto_label: &str,
    counters: &Counters,
    result: Result<std::path::PathBuf, String>,
    on_found: impl FnOnce(&mut DownloadTask) + Send,
    on_ok: impl FnOnce(&mut DownloadTask, &Path) -> u64 + Send,
    on_err: impl FnOnce(&mut DownloadTask, &str) -> crate::engine::error_code::ErrorCode + Send,
) {
    finish_task_boxed(
        tasks,
        active,
        events,
        gid,
        worker_epoch,
        proto_label,
        counters,
        result,
        Box::new(on_found),
        Box::new(on_ok),
        Box::new(on_err),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn finish_task_boxed(
    tasks: &Arc<RevLock>,
    active: &Arc<RwLock<HashMap<String, ActiveDownload>>>,
    events: &EventBroadcaster,
    gid: &str,
    worker_epoch: u64,
    proto_label: &str,
    counters: &Counters,
    result: Result<std::path::PathBuf, String>,
    on_found: Box<dyn FnOnce(&mut DownloadTask) + Send + '_>,
    on_ok: Box<dyn FnOnce(&mut DownloadTask, &Path) -> u64 + Send + '_>,
    on_err: Box<
        dyn FnOnce(&mut DownloadTask, &str) -> crate::engine::error_code::ErrorCode + Send + '_,
    >,
) {
    let (is_current, final_kad_status) = {
        let active_guard = active.read().await;
        match active_guard.get(gid) {
            Some(active_download) if active_download.epoch == worker_epoch => {
                (true, active_download.kad_status.lock().clone())
            }
            _ => (false, None),
        }
    };
    let mut ended = false;
    let mut tasks_guard = tasks.write().await;
    if let Some(task) = tasks_guard
        .iter_mut()
        .find(|t| t.gid == gid)
        .filter(|_| is_current)
    {
        task.total_length = counters.total.load(Ordering::Relaxed);
        task.completed_length = counters.completed.load(Ordering::Relaxed);
        task.download_speed = 0;
        task.upload_speed = 0;
        if let Some(status) = final_kad_status
            .as_ref()
            .filter(|_| task.kind == TaskKind::Ed2k)
        {
            task.ed2k_kad = Some(ed2k_kad_task_status(status));
        }
        on_found(task);

        match result {
            Ok(path) => {
                if task.status == TaskStatus::Removed {
                    let file_completed = on_ok(task, &path);
                    task.completed_length = task.completed_length.max(file_completed);
                    task.completed_before_remove = true;
                    if task.kind != TaskKind::Usenet {
                        task.files = single_file(task, &path, file_completed);
                    }
                    tracing::debug!(
                        "[task:{}] {} worker finished after removal; recorded final file {}",
                        gid,
                        proto_label,
                        path.display()
                    );
                } else if task.status != TaskStatus::Active {
                    tracing::debug!(
                        "[task:{}] {} worker finished after status became {:?}; ignoring result",
                        gid,
                        proto_label,
                        task.status
                    );
                } else {
                    let file_completed = on_ok(task, &path);
                    tracing::info!(
                        "[task:{}] {} download complete: {}",
                        gid,
                        proto_label,
                        path.display()
                    );
                    task.status = TaskStatus::Complete;
                    if task.kind != TaskKind::Usenet {
                        task.files = single_file(task, &path, file_completed);
                    }
                    events.send(EngineEvent::DownloadComplete {
                        gid: gid.to_string(),
                        seeded: false,
                    });
                }
            }
            Err(e) => {
                if task.status != TaskStatus::Active {
                    tracing::debug!(
                        "[task:{}] {} worker failed after status became {:?}; ignoring error",
                        gid,
                        proto_label,
                        task.status
                    );
                } else if counters.cancel_token.is_cancelled() && e.contains("cancelled") {
                    task.status = TaskStatus::Paused;
                    events.send(EngineEvent::DownloadPause {
                        gid: gid.to_string(),
                    });
                } else {
                    tracing::error!("[{}] Download failed for {}: {}", proto_label, gid, e);
                    task.status = TaskStatus::Error;
                    task.error_code = Some(on_err(task, &e).to_string());
                    task.error_message = Some(e);
                    events.send(EngineEvent::DownloadError {
                        gid: gid.to_string(),
                    });
                }
            }
        }
        pause_seed_clock(task, crate::engine::util::now_ms());
        ended = matches!(task.status, TaskStatus::Complete | TaskStatus::Error);
    }
    drop(tasks_guard);

    let mut active_guard = active.write().await;
    if active_guard.get(gid).map(|ad| ad.epoch) == Some(worker_epoch) {
        active_guard.remove(gid);
    }
    drop(active_guard);
    // A task stopped for an edit or a restart wants its slot back
    if ended {
        tasks.signal_slot_freed();
    }
}

pub(super) fn single_file(task: &DownloadTask, path: &Path, completed: u64) -> Vec<DownloadFile> {
    vec![DownloadFile {
        index: "1".to_string(),
        path: path.to_string_lossy().to_string(),
        length: task.total_length.to_string(),
        completed_length: completed.to_string(),
        selected: "true".to_string(),
        uris: task
            .uris
            .iter()
            .map(|u| FileUri {
                uri: u.clone(),
                status: "used".to_string(),
            })
            .collect(),
    }]
}

impl TaskManager {
    pub(super) fn spawn_legacy_p2p_download(&self, task: &DownloadTask) {
        let gid = task.gid.clone();
        let uri = task.uris.first().cloned().unwrap_or_default();
        let dir = task.dir.clone();
        let kind = task.kind;
        let out = task.out.clone();
        let task_options = task.options.clone();
        let events = self.events.clone();
        let tasks = self.tasks.clone();
        let active = self.active_downloads.clone();
        let options = self.options.clone();
        let slsk = self.slsk.clone();
        let global_speed = self.global_speed_limiter.clone();
        let task_limiters = self.task_limiters.clone();

        let proto_label = match kind {
            TaskKind::Adc => "adc",
            TaskKind::Gnutella => "gnutella",
            TaskKind::G2 => "g2",
            TaskKind::Slsk => "slsk",
            _ => "p2p",
        };

        let counters = Counters::resuming(task.total_length, task.completed_length, 0);
        let (worker_epoch, starting) =
            self.publish_starting_worker(&gid, counters.cancel_token.clone());
        tokio::spawn(async move {
            register_active_download(
                &active,
                &starting,
                gid.clone(),
                counters.to_active_plain(worker_epoch),
            )
            .await;

            let still_active = tasks
                .read()
                .await
                .iter()
                .any(|task| task.gid == gid && task.status == TaskStatus::Active);
            if !still_active {
                counters.cancel_token.cancel();
                finish_task(
                    &tasks,
                    &active,
                    &events,
                    &gid,
                    worker_epoch,
                    proto_label,
                    &counters,
                    Err("cancelled during P2P proxy reload".to_string()),
                    |_| {},
                    |task, _| task.total_length,
                    |_, e| classify_error(e, proto_label),
                )
                .await;
                return;
            }

            let opts_snapshot = {
                let runtime_opts = options.read().await.clone();
                let merged = runtime_opts.merge_task_options(&task_options);
                EngineOptions { global: merged }
            };

            let claim = claim_legacy_part(&tasks, &gid, &uri, &dir, &counters.cancel_token).await;
            let c = counters.clone();
            let download_result = match claim {
                Err(error) => Err(error),
                Ok(_claim) => match kind {
                    TaskKind::Adc => {
                        crate::engine::adc::run_adc_download(
                            &uri,
                            &dir,
                            &opts_snapshot,
                            c.total,
                            c.completed,
                            c.speed,
                            c.connections,
                            c.cancel_token,
                        )
                        .await
                    }
                    TaskKind::Gnutella => {
                        crate::engine::gnutella::run_gnutella_download(
                            &uri,
                            &dir,
                            &opts_snapshot,
                            c.total,
                            c.completed,
                            c.speed,
                            c.connections,
                            c.cancel_token,
                        )
                        .await
                    }
                    TaskKind::Slsk => {
                        let throttle = risuko_util::limiter::Throttle::new(
                            global_speed.clone(),
                            register_task_limiter(
                                &task_limiters,
                                &gid,
                                super::torrent::task_limit(
                                    &opts_snapshot.global,
                                    "max-download-limit",
                                ),
                            ),
                        );
                        slsk.download(
                            &gid,
                            &uri,
                            &dir,
                            &out,
                            &opts_snapshot,
                            c.total,
                            c.completed,
                            c.speed,
                            c.connections,
                            Some(Arc::new(throttle)),
                            c.cancel_token,
                        )
                        .await
                    }
                    TaskKind::G2 => crate::engine::g2::run_g2_download(
                        &uri,
                        &dir,
                        &opts_snapshot,
                        c.total,
                        c.completed,
                        c.speed,
                        c.connections,
                        c.cancel_token,
                    )
                    .await
                    .map_err(|e| e.to_string()),
                    _ => Err("Unsupported protocol".to_string()),
                },
            };

            finish_task(
                &tasks,
                &active,
                &events,
                &gid,
                worker_epoch,
                proto_label,
                &counters,
                download_result,
                |_| {},
                |task, path| {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        task.out = name.to_string();
                    }
                    task.total_length
                },
                |_, e| classify_error(e, proto_label),
            )
            .await;
        });
    }

    pub(super) fn apply_stored_cookies(&self, uris: &[String], merged: &mut Map<String, Value>) {
        Self::apply_stored_cookies_from(&self.cookie_store, uris, merged);
    }

    pub(super) fn apply_stored_cookies_from(
        store: &CookieStore,
        uris: &[String],
        merged: &mut Map<String, Value>,
    ) {
        if merged
            .get("risuko-rpc-untrusted")
            .and_then(crate::engine::options::json_bool)
            .unwrap_or(false)
        {
            return;
        }
        let Some(primary) = uris.first() else {
            return;
        };
        let has_cookie = merged
            .get("cookie")
            .and_then(|v| v.as_str())
            .is_some_and(|s| !s.is_empty())
            || merged
                .get("header")
                .map(header_contains_cookie)
                .unwrap_or(false);

        let mut matched_hosts: Vec<String> = Vec::new();
        let mut primary_entry: Option<crate::engine::cookie_store::CookieEntry> = None;
        let mut per_uri = Map::new();
        let mut any_uri_cookie = false;

        for (idx, uri) in uris.iter().enumerate() {
            let entry = store.find_for_url(uri).filter(|e| !e.cookies.is_empty());
            if let Some(entry) = entry {
                if !matched_hosts.iter().any(|h| h == &entry.host) {
                    matched_hosts.push(entry.host.clone());
                }
                if !has_cookie {
                    let is_https = uri
                        .split_once("://")
                        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"));
                    let header = crate::engine::cookie_store::cookies_to_header_for(
                        &entry.cookies,
                        is_https,
                    );
                    if !header.is_empty() {
                        any_uri_cookie = true;
                    }
                    per_uri.insert(uri.clone(), Value::String(header));
                }
                if idx == 0 {
                    primary_entry = Some(entry);
                }
            } else if !has_cookie {
                per_uri.insert(uri.clone(), Value::String(String::new()));
            }
        }

        if let Some(entry) = primary_entry.as_ref() {
            tracing::debug!(
                "apply_stored_cookies: matched stored entry (browser={}, {} cookie(s))",
                entry.browser_id,
                entry.cookies.len(),
            );
            if !has_cookie {
                let is_https = primary
                    .split_once("://")
                    .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"));
                let cookie_header =
                    crate::engine::cookie_store::cookies_to_header_for(&entry.cookies, is_https);
                if !cookie_header.is_empty() {
                    tracing::debug!(
                        "apply_stored_cookies: injecting cookie header ({} bytes)",
                        cookie_header.len(),
                    );
                    if is_https {
                        let plain = crate::engine::cookie_store::cookies_to_header_for(
                            &entry.cookies,
                            false,
                        );
                        if plain != cookie_header {
                            merged.insert(
                                super::http::COOKIE_HTTP_OPTION.to_string(),
                                Value::String(plain),
                            );
                        }
                    }
                    merged.insert("cookie".to_string(), Value::String(cookie_header));
                    merged.insert(
                        super::http::COOKIE_HOST_OPTION.to_string(),
                        Value::String(entry.host.clone()),
                    );
                }
            } else {
                tracing::debug!(
                    "apply_stored_cookies: cookie already set on task, leaving stored entry untouched"
                );
            }

            let has_ua = merged
                .get("user-agent")
                .and_then(|v| v.as_str())
                .is_some_and(|s| !s.is_empty());
            if !has_ua && !entry.user_agent.is_empty() {
                merged.insert(
                    "user-agent".to_string(),
                    Value::String(entry.user_agent.clone()),
                );
            }
        } else if !any_uri_cookie {
            tracing::debug!("apply_stored_cookies: no entry for uri={primary}");
            return;
        }

        if !has_cookie && uris.len() > 1 && any_uri_cookie {
            merged.insert(
                super::http::COOKIE_MIRRORS_OPTION.to_string(),
                Value::Object(per_uri),
            );
        }

        for host in matched_hosts {
            store.touch(&host);
        }
    }

    pub(super) fn publish_starting_worker(
        &self,
        gid: &str,
        token: CancellationToken,
    ) -> (u64, Arc<StartingWorkers>) {
        let epoch = next_worker_epoch();
        self.starting_workers
            .lock()
            .insert(gid.to_string(), (epoch, token));
        (epoch, self.starting_workers.clone())
    }

    pub(super) fn task_download_limiter(&self, gid: &str, limit: u64) -> Arc<SpeedLimiter> {
        register_task_limiter(&self.task_limiters, gid, limit)
    }

    pub(super) fn spawn_http_download(
        &self,
        task: &DownloadTask,
        merged_options: Map<String, Value>,
    ) {
        let gid = task.gid.clone();
        let uris: Vec<String> = task.uris.clone();
        let dir = task.dir.clone();
        let out = task.out.clone();
        let events = self.events.clone();
        let tasks = self.tasks.clone();
        let active = self.active_downloads.clone();
        let cookie_store = self.cookie_store.clone();
        let http_clients = self.http_clients.clone();

        let split: u32 = merged_options
            .get("split")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            })
            .unwrap_or(1)
            .max(1) as u32;

        let per_task_limit = merged_options
            .get("max-download-limit")
            .map(parse_speed_limit)
            .unwrap_or(0);
        let task_speed_limiter = self.task_download_limiter(&gid, per_task_limit);
        let global_limiter = self.global_speed_limiter.clone();

        let counters = Counters::resuming(task.total_length, task.completed_length, split);
        let chunk_completed: Vec<Arc<AtomicU64>> =
            (0..split).map(|_| Arc::new(AtomicU64::new(0))).collect();
        let adopted_filename: Arc<risuko_util::sync::Mutex<Option<String>>> =
            Arc::new(risuko_util::sync::Mutex::new(None));
        let mirror_tracker = Arc::new(http::MirrorTracker::default());

        let (worker_epoch, starting) =
            self.publish_starting_worker(&gid, counters.cancel_token.clone());
        tokio::spawn(async move {
            let mut active_download = counters.to_active(
                worker_epoch,
                chunk_completed.clone(),
                adopted_filename.clone(),
            );
            active_download.mirrors = Some(Arc::clone(&mirror_tracker));
            register_active_download(&active, &starting, gid.clone(), active_download).await;

            if finish_if_startup_aborted(
                &tasks,
                &active,
                &events,
                &gid,
                worker_epoch,
                "http",
                &counters,
            )
            .await
            {
                return;
            }

            let mut merged_options = merged_options;
            let reserved =
                reserved_part_paths(&tasks, &gid, uris.first().map(String::as_str)).await;
            if !reserved.is_empty() {
                merged_options.insert(RESERVED_PARTS_OPTION.into(), Value::Array(reserved));
            }

            let c = counters.clone();
            let download_result = http::run_http_download_tracked(
                &uris,
                &dir,
                &out,
                &merged_options,
                c.total,
                c.completed,
                c.speed,
                c.connections,
                c.cancel_token,
                global_limiter,
                task_speed_limiter,
                chunk_completed.clone(),
                adopted_filename,
                &mirror_tracker,
                &http_clients,
            )
            .await;

            finish_task(
                &tasks,
                &active,
                &events,
                &gid,
                worker_epoch,
                "http",
                &counters,
                download_result,
                |task| {
                    let conns = counters.connections.load(Ordering::Relaxed);
                    if chunk_completed.len() > 1 && task.total_length > 0 && conns > 1 {
                        task.chunk_progress = chunk_progress(&chunk_completed, task.total_length);
                    } else {
                        task.chunk_progress.clear();
                    }
                    settle_mirror_progress(task, &uris, &mirror_tracker);
                },
                |task, path| {
                    if let Some(name) = path.file_name().and_then(|n| n.to_str()) {
                        task.out = name.to_string();
                    }
                    task.total_length
                },
                |task, e| {
                    let code = classify_error(e, "http");
                    if code == crate::engine::error_code::ErrorCode::CLOUDFLARE_CHALLENGE {
                        let lookup_url = parse_cf_host(e)
                            .map(|h| format!("https://{h}/"))
                            .unwrap_or_else(|| {
                                task.uris
                                    .first()
                                    .map(|u| u.as_str().to_owned())
                                    .unwrap_or_default()
                            });
                        if let Some(entry) = cookie_store.find_for_url(&lookup_url) {
                            if let Err(err) = cookie_store.remove(&entry.host) {
                                tracing::warn!(
                                    "[task:{gid}] cookie store remove({}) failed: {err}",
                                    entry.host
                                );
                            }
                        }
                    }
                    code
                },
            )
            .await;
        });
    }

    pub(super) fn spawn_media_download(
        &self,
        task: &DownloadTask,
        merged_options: Map<String, Value>,
    ) {
        let gid = task.gid.clone();
        let uri = task.uris.first().cloned().unwrap_or_default();
        let dir = task.dir.clone();
        let out = task.out.clone();
        let events = self.events.clone();
        let tasks = self.tasks.clone();
        let active = self.active_downloads.clone();
        let global_limiter = self.global_speed_limiter.clone();

        let counters = Counters::resuming(task.total_length, task.completed_length, 1);

        let (state_tx, mut state_rx) = tokio::sync::watch::channel(media::MediaState::default());

        let tasks_state = tasks.clone();
        let gid_state = gid.clone();
        let state_writer = tokio::spawn(async move {
            while state_rx.changed().await.is_ok() {
                let state = state_rx.borrow().clone();
                let mut guard = tasks_state.write().await;
                let Some(task) = guard.iter_mut().find(|t| t.gid == gid_state) else {
                    continue;
                };
                // Kept across a pause: yt-dlp does not report the part again when it resumes
                task.missing_parts |= state.missing_parts;
                if !state.destination.is_empty() {
                    if let Some(f) = task.files.get_mut(0) {
                        f.path = state.destination;
                    }
                }
            }
        });

        let (worker_epoch, starting) =
            self.publish_starting_worker(&gid, counters.cancel_token.clone());
        tokio::spawn(async move {
            register_active_download(
                &active,
                &starting,
                gid.clone(),
                counters.to_active_plain(worker_epoch),
            )
            .await;

            if finish_if_startup_aborted(
                &tasks,
                &active,
                &events,
                &gid,
                worker_epoch,
                "media",
                &counters,
            )
            .await
            {
                return;
            }

            let global_rate_limit = global_limiter.limit_bps();

            let c = counters.clone();
            let download_result = media::run_media_download(
                &uri,
                &dir,
                &out,
                &merged_options,
                global_rate_limit,
                c.total,
                c.completed,
                c.speed,
                c.connections,
                c.cancel_token,
                state_tx,
            )
            .await;
            let _ = state_writer.await;

            finish_task(
                &tasks,
                &active,
                &events,
                &gid,
                worker_epoch,
                "media",
                &counters,
                download_result,
                |_| {},
                |task, path| {
                    // yt-dlp only estimates the size of a stream
                    if let Some(file) = std::fs::metadata(path).ok().filter(|m| m.is_file()) {
                        task.completed_length = file.len();
                        task.total_length = file.len();
                    }
                    task.completed_length
                },
                |_, e| classify_error(e, "media"),
            )
            .await;
        });
    }

    pub(super) fn spawn_m3u8_download(
        &self,
        task: &DownloadTask,
        merged_options: Map<String, Value>,
    ) {
        let gid = task.gid.clone();
        let uri = task.uris.first().cloned().unwrap_or_default();
        let dir = task.dir.clone();
        let out = task.out.clone();
        let staging_migration = task.m3u8_staging_migration.clone();
        let has_data = task.completed_length > 0;
        let counters = Counters::resuming(task.total_length, task.completed_length, 0);
        let events = self.events.clone();
        let tasks = self.tasks.clone();
        let active = self.active_downloads.clone();

        let per_task_limit = merged_options
            .get("max-download-limit")
            .map(parse_speed_limit)
            .unwrap_or(0);
        let task_speed_limiter = self.task_download_limiter(&gid, per_task_limit);
        let global_limiter = self.global_speed_limiter.clone();

        let (worker_epoch, starting) =
            self.publish_starting_worker(&gid, counters.cancel_token.clone());
        let resolved_dir: Arc<
            risuko_util::sync::Mutex<Option<crate::engine::m3u8::ResolvedM3u8TempDir>>,
        > = Arc::new(risuko_util::sync::Mutex::new(None));
        let m3u8_leases = self.m3u8_staging_leases.clone();
        tokio::spawn(async move {
            register_active_download(
                &active,
                &starting,
                gid.clone(),
                counters.to_active_plain(worker_epoch),
            )
            .await;

            if finish_if_startup_aborted(
                &tasks,
                &active,
                &events,
                &gid,
                worker_epoch,
                "m3u8",
                &counters,
            )
            .await
            {
                return;
            }

            let staging_resume = match staging_migration {
                Some(mig) => {
                    let variant = merged_options
                        .get("m3u8-variant-url")
                        .and_then(Value::as_str);
                    let can_adopt_source = if mig.shared_with_owner {
                        let tasks_guard = tasks.read().await;
                        can_adopt_shared_m3u8_source(
                            &tasks_guard,
                            &gid,
                            &mig.source_gid,
                            &dir,
                            &uri,
                            &out,
                            variant,
                        )
                    } else {
                        true
                    };
                    Some(crate::engine::m3u8::M3u8StagingResume {
                        source_gid: Some(mig.source_gid),
                        blocked_dirs: mig.blocked_dirs,
                        can_adopt_source,
                        leases: Some(m3u8_leases),
                        resolved_dir: Some(resolved_dir.clone()),
                        has_data,
                    })
                }
                None => Some(crate::engine::m3u8::M3u8StagingResume {
                    leases: Some(m3u8_leases),
                    has_data,
                    ..Default::default()
                }),
            };

            let c = counters.clone();
            let download_result = crate::engine::m3u8::run_m3u8_download_with_resume(
                &gid,
                &uri,
                &dir,
                &out,
                &merged_options,
                c.total,
                c.completed,
                c.speed,
                c.connections,
                c.cancel_token,
                global_limiter,
                task_speed_limiter,
                staging_resume,
            )
            .await;

            let resolved_snapshot = resolved_dir.lock().clone();
            let resolved_for_ok = resolved_snapshot.clone();
            finish_task(
                &tasks,
                &active,
                &events,
                &gid,
                worker_epoch,
                "m3u8",
                &counters,
                download_result,
                move |task| {
                    let Some(resolved) = resolved_snapshot else {
                        return;
                    };
                    if let Some(mig) = task.m3u8_staging_migration.as_mut() {
                        if resolved.used_own_gid {
                            if !mig.migrated_dirs.contains(&resolved.dir_name) {
                                mig.migrated_dirs.push(resolved.dir_name.clone());
                                mig.migrated_dirs.sort();
                            }
                            mig.blocked_dirs.retain(|d| d != &resolved.dir_name);
                            if mig.shared_with_owner
                                && resolved.adopted_from_source
                                && mig.blocked_dirs.is_empty()
                            {
                                task.m3u8_staging_migration = None;
                            }
                        }
                    }
                },
                move |task, _| {
                    if let Some(mig) = task.m3u8_staging_migration.as_mut() {
                        if let Some(resolved) = resolved_for_ok {
                            mig.migrated_dirs.retain(|d| d != &resolved.dir_name);
                        }
                        if mig.shared_with_owner && mig.blocked_dirs.is_empty() {
                            task.m3u8_staging_migration = None;
                        }
                    }
                    task.total_length
                },
                |_, e| classify_error(e, "m3u8"),
            )
            .await;
        });
    }

    pub(super) fn spawn_ftp_download(
        &self,
        task: &DownloadTask,
        mut merged_options: Map<String, Value>,
    ) {
        let gid = task.gid.clone();
        let uri = task.uris.first().cloned().unwrap_or_default();
        let dir = task.dir.clone();
        let out = task.out.clone();
        let events = self.events.clone();
        let tasks = self.tasks.clone();
        let active = self.active_downloads.clone();

        let per_task_limit = merged_options
            .get("max-download-limit")
            .map(parse_speed_limit)
            .unwrap_or(0);
        let task_speed_limiter = self.task_download_limiter(&gid, per_task_limit);
        let global_limiter = self.global_speed_limiter.clone();

        let counters = Counters::resuming(task.total_length, task.completed_length, 1);
        let (worker_epoch, starting) =
            self.publish_starting_worker(&gid, counters.cancel_token.clone());
        let adopted_filename: Arc<risuko_util::sync::Mutex<Option<String>>> =
            Arc::new(risuko_util::sync::Mutex::new(None));
        tokio::spawn(async move {
            register_active_download(
                &active,
                &starting,
                gid.clone(),
                counters.to_active(worker_epoch, Vec::new(), adopted_filename.clone()),
            )
            .await;

            if finish_if_startup_aborted(
                &tasks,
                &active,
                &events,
                &gid,
                worker_epoch,
                "ftp",
                &counters,
            )
            .await
            {
                return;
            }

            let reserved = reserved_part_paths(&tasks, &gid, Some(&uri)).await;
            if !reserved.is_empty() {
                merged_options.insert(RESERVED_PARTS_OPTION.into(), Value::Array(reserved));
            }

            let c = counters.clone();
            let download_result = crate::engine::ftp::run_ftp_download(
                &uri,
                &dir,
                &out,
                &merged_options,
                c.total,
                c.completed,
                c.speed,
                c.connections,
                c.cancel_token,
                global_limiter,
                task_speed_limiter,
                adopted_filename,
            )
            .await;

            finish_task(
                &tasks,
                &active,
                &events,
                &gid,
                worker_epoch,
                "ftp",
                &counters,
                download_result,
                |_| {},
                |task, _| task.total_length,
                |_, e| classify_error(e, "ftp"),
            )
            .await;
        });
    }
}

#[cfg(test)]
mod tests;
