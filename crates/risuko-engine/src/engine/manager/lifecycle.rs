use super::*;

impl TaskManager {
    pub async fn new(
        config_dir: &Path,
        options: EngineOptions,
        events: EventBroadcaster,
    ) -> Result<Self, String> {
        let session = SessionManager::new(config_dir);
        let (tasks, is_clean) = load_saved_tasks(&session, config_dir, &options);
        let manager = Self::assemble(config_dir, options.clone(), events, session, tasks);
        // A repaired list is written out again
        if !is_clean {
            manager.saved_rev.store(u64::MAX, Ordering::Relaxed);
        }

        match crate::engine::torrent::p2p_proxy_from_options(&options.global) {
            Ok(proxy) => {
                if let Err(e) = manager.initialize_torrent_engine(&options, proxy).await {
                    tracing::warn!("Torrent engine init failed (non-fatal): {e}");
                }
            }
            Err(error) => {
                tracing::warn!("Invalid global P2P proxy (torrent engine disabled): {error}")
            }
        }
        crate::engine::dns::apply_from_options(&options.global);

        let connector = options.p2p_proxy_connector();
        let kad = KadRuntime::start(config_dir, &options, connector).await;
        *manager.kad_runtime.write() = kad;
        manager.rebuild_upload_runtime(&options).await;
        crate::engine::ssh_known_hosts::init_known_hosts_dir(config_dir).await;
        Ok(manager)
    }

    // Everything that needs no socket, so tests build the same manager
    pub(super) fn assemble(
        config_dir: &Path,
        options: EngineOptions,
        events: EventBroadcaster,
        session: SessionManager,
        tasks: Vec<DownloadTask>,
    ) -> Self {
        let global_speed_limiter =
            Arc::new(SpeedLimiter::new(options.max_overall_download_limit()));
        let global_upload_limiter =
            Arc::new(SpeedLimiter::new(options.effective_bt_upload_limit()));
        let kad_port = options.ed2k_kad_port();
        let options = Arc::new(RwLock::new(options));
        let slsk = crate::engine::slsk::SlskRuntime::new(
            config_dir.to_path_buf(),
            global_upload_limiter.clone(),
            options.clone(),
        );
        let ed2k_user_hash = load_or_create_user_hash(config_dir).unwrap_or_else(|error| {
            tracing::warn!("[ed2k] Cannot persist the user hash: {error}");
            crate::engine::ed2k::protocol::new_user_hash()
        });
        Self {
            config_dir: config_dir.to_path_buf(),
            p2p_reload_lock: tokio::sync::Mutex::new(()),
            torrent_adds: Arc::default(),
            torrent_turns: TaskLocks::default(),
            task_locks: TaskLocks::default(),
            p2p_route_generation: Arc::default(),
            torrent_resume_seq: AtomicU64::new(0),
            tasks: Arc::new(RevLock::new(tasks)),
            saved_rev: AtomicU64::new(0),
            workers: Workers::default(),
            updating_tasks: Arc::default(),
            stamp_attempts: Arc::default(),
            torrent_upload_bases: Default::default(),
            torrent_ids: Arc::default(),
            pending_magnets: Arc::default(),
            torrent_finished: Arc::default(),
            options,
            events,
            session: Arc::new(session),
            save_gate: Arc::default(),
            save_requested: tokio::sync::Notify::new(),
            task_list_changed: tokio::sync::Notify::new(),
            shutting_down: AtomicBool::new(false),
            torrent_engine: Arc::default(),
            global_speed_limiter,
            global_upload_limiter,
            cookie_store: Arc::new(CookieStore::new(config_dir)),
            http_clients: Arc::default(),
            usenet_connection_capacity: Arc::default(),
            kad_runtime: Arc::new(risuko_util::sync::RwLock::new(KadRuntime::Disabled {
                port: kad_port,
            })),
            ed2k_shares: ShareRegistry::new(),
            ed2k_user_hash,
            ed2k_upload: risuko_util::sync::RwLock::new(UploadRuntime::Disabled),
            ed2k_port_mapper: Arc::default(),
            slsk,
        }
    }

    pub async fn shutdown(&self) {
        tracing::info!("Engine shutting down");
        self.shutting_down.store(true, Ordering::Release);
        // Workers are published under this lock, so none can appear after it
        drop(self.tasks.write().await);
        all_leave_within(&self.workers.stop_all(), SHUTDOWN_WORKER_WAIT).await;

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
        let stop_torrents = async {
            let te = self.torrent_engine.write().await.take();
            if let Some(te) = te {
                // The records do not wait for a router that answers late
                let stop = async {
                    let stopped = te.shutdown(|tid| recorded.contains(&tid)).await;
                    self.remember_stopped_torrents(stopped, &torrent_ids).await;
                };
                tokio::join!(stop, te.release_ports());
            }
        };
        let stop_ed2k = async {
            if let Some(ports) = self.stop_uploader().await {
                ports.close().await;
            }
        };
        tokio::join!(stop_torrents, stop_ed2k);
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
