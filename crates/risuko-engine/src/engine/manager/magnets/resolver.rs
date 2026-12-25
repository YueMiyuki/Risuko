use super::*;
use crate::engine::torrent::{FoundMagnet, TorrentHandle, MAGNET_ROUTE_CHANGED};
use tokio::sync::Notify;

#[derive(Clone, Default)]
pub(in crate::engine::manager) struct Resolver {
    pub(in crate::engine::manager) cancel: CancellationToken,
    pub(in crate::engine::manager) retry: Arc<Notify>,
}

impl Resolver {
    pub(in crate::engine::manager) fn cancel(&self) {
        self.cancel.cancel();
    }
}

enum Attempt {
    Over,
    RetryLater,
}

struct Added {
    handle: TorrentHandle,
    torrent_file: Arc<[u8]>,
    options: Map<String, Value>,
}

struct Resolution {
    gid: String,
    uri: String,
    resolver: Resolver,
    tasks: Arc<RevLock>,
    options: Arc<RwLock<EngineOptions>>,
    torrent_ids: Arc<RwLock<HashMap<String, usize>>>,
    torrent_engine: Arc<RwLock<Option<TorrentEngine>>>,
    stamp_attempts: Arc<risuko_util::sync::Mutex<HashSet<String>>>,
    pending: Arc<RwLock<HashMap<String, Resolver>>>,
    events: EventBroadcaster,
    config_dir: PathBuf,
    paths: NewTorrentPaths,
    route_generation: Arc<AtomicU64>,
    generation: u64,
    // Cancelled when the P2P route the lookup started on is replaced
    route: Option<CancellationToken>,
}

impl Resolution {
    async fn run(mut self) {
        let mut failed_attempts: u32 = 0;
        while !self.is_outdated() {
            let Some(start) = self.current_start().await else {
                break;
            };
            if matches!(self.attempt(start).await, Attempt::Over) {
                break;
            }
            let delay = magnet_retry_delay(failed_attempts);
            failed_attempts = failed_attempts.saturating_add(1);
            if wait_to_retry(&self.resolver, self.route.as_ref(), delay).await {
                failed_attempts = 0;
            }
        }

        let mut pending = self.pending.write().await;
        // A cancelled entry is gone already, and a newer one may have its place
        if !self.resolver.cancel.is_cancelled() {
            pending.remove(&self.gid);
        }
    }

    fn is_outdated(&self) -> bool {
        self.resolver.cancel.is_cancelled()
            || self.route_generation.load(Ordering::Acquire) != self.generation
    }

    async fn current_start(&self) -> Option<TorrentStart> {
        let tasks = self.tasks.read().await;
        let task = tasks
            .iter()
            .find(|task| is_live_magnet(task, &self.gid, &self.uri))?;
        Some(TorrentStart::of(task, &*self.options.read().await))
    }

    async fn change_live_task(&self, change: impl FnOnce(&mut DownloadTask)) -> bool {
        let mut tasks = self.tasks.write().await;
        let task = tasks
            .iter_mut()
            .find(|task| is_live_magnet(task, &self.gid, &self.uri));
        task.map(change).is_some()
    }

    async fn fail(&self, change: impl FnOnce(&mut DownloadTask)) {
        if self.change_live_task(change).await {
            self.events.send(EngineEvent::DownloadError {
                gid: self.gid.clone(),
            });
        }
    }

    async fn attempt(&mut self, start: TorrentStart) -> Attempt {
        let engine = self.torrent_engine.read().await.clone();
        let (Some(engine), Some(route)) = (engine, self.route.clone()) else {
            self.fail(mark_engine_missing).await;
            return Attempt::Over;
        };
        if self.is_outdated() {
            return Attempt::Over;
        }
        let found = tokio::select! {
            biased;
            () = self.resolver.cancel.cancelled() => return Attempt::Over,
            found = engine.find_magnet(
                &self.uri,
                &start.options,
                MAGNET_METADATA_ATTEMPT_TIMEOUT_SECS,
                route,
            ) => found,
        };
        let added = match found {
            Ok(found) => self.add(&engine, found).await,
            Err(e) => Err(e),
        };
        if !matches!(added, Ok(Some(_))) {
            self.paths.release();
        }
        match added {
            Ok(added) => {
                if let Some(added) = added {
                    self.adopt(&engine, added).await;
                }
                Attempt::Over
            }
            Err(e) if self.resolver.cancel.is_cancelled() || e == MAGNET_ROUTE_CHANGED => {
                Attempt::Over
            }
            Err(e) if is_retryable_magnet_resolution_error(&e) => Attempt::RetryLater,
            Err(e) => {
                self.fail(|task| mark_failed(task, e)).await;
                Attempt::Over
            }
        }
    }

    // None when the task no longer wants the torrent
    async fn add(
        &mut self,
        engine: &TorrentEngine,
        found: FoundMagnet,
    ) -> Result<Option<Added>, String> {
        let torrent_file = found.torrent_file();
        self.paths.hold().await;
        let Some(start) = self.current_start().await else {
            return Ok(None);
        };
        self.paths.checks_files = start.checks_paths;
        let paths = Some(&mut self.paths);
        let handle = engine
            .add_found_magnet(&self.uri, &start.options, found, start.on_disk, paths)
            .await?;
        Ok(Some(Added {
            handle,
            torrent_file,
            options: start.options,
        }))
    }

    async fn adopt(&mut self, engine: &TorrentEngine, added: Added) {
        let Added {
            handle,
            torrent_file,
            options,
        } = added;
        let discard = async || {
            if !handle.already_managed {
                engine.remove(handle.id, false).await.ok();
            }
        };
        if self.route_generation.load(Ordering::Acquire) != self.generation {
            discard().await;
            return;
        }
        if handle.already_managed {
            let owner = owner_of_torrent(&self.torrent_ids, &self.tasks, &self.gid, handle.id);
            if owner.await.is_some() {
                let message = "InfoHash is already registered".to_string();
                self.fail(|task| mark_failed(task, message)).await;
                return;
            }
        }

        let stats = engine.get_torrent_stats(handle.id);
        let is_attached = self
            .change_live_task(|task| {
                if let Some(info_hash) = handle.info_hash.clone() {
                    task.info_hash = Some(info_hash);
                }
                task.info_hash_v2 = handle.info_hash_v2.clone();
                task.meta_version = handle.meta_version.clone();
                task.error_code = None;
                task.error_message = None;
                if let Some(selection) = handle.select_file.clone() {
                    task.options
                        .entry("select-file".to_string())
                        .or_insert(Value::String(selection));
                }
                task.forget_known_files();
                task.bt_paths_unchecked = false;
                describe_new_torrent(task, stats, &options);
            })
            .await;
        if !is_attached {
            discard().await;
            return;
        }
        self.stamp_attempts.lock().remove(&self.gid);
        // Saved before the torrent counts as loaded, the task may finish right then
        if let Some(info_hash) = handle.info_hash.as_deref() {
            persist_torrent_file_in(&self.config_dir, info_hash, &torrent_file).await;
        }
        let (ids, tasks) = (&self.torrent_ids, &self.tasks);
        if !settle_torrent(engine, ids, tasks, &self.gid, handle.id).await {
            if let Some(info_hash) = handle.info_hash.as_deref() {
                forget_saved_torrent_file_in(&self.config_dir, tasks, &self.gid, info_hash).await;
            }
            discard().await;
            return;
        }
        // Other torrents cannot be added while the paths are held
        self.paths.release();
        replay_magnet_trackers(engine, tasks, &self.gid, handle.id).await;
    }
}

// True when the task was resumed, which starts the delays over
pub(super) async fn wait_to_retry(
    resolver: &Resolver,
    route: Option<&CancellationToken>,
    delay: Duration,
) -> bool {
    let route = route.cloned().unwrap_or_default();
    tokio::select! {
        biased;
        () = resolver.cancel.cancelled() => false,
        () = resolver.retry.notified() => true,
        () = route.cancelled() => false,
        () = tokio::time::sleep(delay) => false,
    }
}

impl TaskManager {
    pub(in crate::engine::manager) async fn spawn_magnet_metadata_resolver(
        &self,
        gid: String,
        magnet_uri: String,
    ) {
        let resolver = Resolver::default();
        match self.pending_magnets.write().await.entry(gid.clone()) {
            Entry::Occupied(_) => return,
            Entry::Vacant(slot) => {
                slot.insert(resolver.clone());
            }
        }
        let generation = self.p2p_route_generation.load(Ordering::Acquire);
        let route = match self.torrent_engine.read().await.clone() {
            Some(engine) => Some(engine.current_magnet_route().await),
            None => None,
        };
        let resolution = Resolution {
            paths: self.new_torrent_paths(&gid),
            gid,
            uri: magnet_uri,
            resolver,
            tasks: self.tasks.clone(),
            options: self.options.clone(),
            torrent_ids: self.torrent_ids.clone(),
            torrent_engine: self.torrent_engine.clone(),
            stamp_attempts: self.stamp_attempts.clone(),
            pending: self.pending_magnets.clone(),
            events: self.events.clone(),
            config_dir: self.config_dir.clone(),
            route_generation: self.p2p_route_generation.clone(),
            generation,
            route,
        };
        tokio::spawn(resolution.run());
    }
}
