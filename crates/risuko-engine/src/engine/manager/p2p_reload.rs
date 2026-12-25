use super::*;
use risuko_bt::dht::{Dht, DhtRouteSwap};
use risuko_http::ProxyConnector;

const ROUTE_KEYS: [&str; 4] = [
    "p2p-proxy",
    "p2p-no-proxy",
    "p2p-udp-proxy",
    "p2p-udp-no-proxy",
];

#[derive(PartialEq, Eq)]
struct Route([String; 4]);

impl Route {
    fn of(options: &EngineOptions) -> Self {
        Self(ROUTE_KEYS.map(|key| {
            let value = options.get_str(key).unwrap_or("");
            if key.ends_with("no-proxy") {
                value.to_string()
            } else {
                value.trim().to_string()
            }
        }))
    }

    fn store(&self, options: &mut EngineOptions) {
        for (key, value) in ROUTE_KEYS.iter().zip(&self.0) {
            options.set(key.to_string(), Value::String(value.clone()));
        }
    }

    fn uses_a_proxy(&self) -> bool {
        let [proxy, _, udp_proxy, _] = &self.0;
        !proxy.is_empty() || !udp_proxy.is_empty()
    }
}

// What has been changed so far, so that a failure can put it back
struct Swap {
    old_route: Route,
    old_connector: Result<Option<ProxyConnector>, ()>,
    old_dht: Option<Arc<Dht>>,
    old_kad: Option<KadRuntime>,
    dht: Option<DhtRouteSwap>,
    has_built_engine: bool,
    active: HashMap<String, TaskKind>,
}

impl TaskManager {
    pub async fn reload_p2p_profile(&self, new_options: EngineOptions) -> Result<(), String> {
        let _reload_guard = self.p2p_reload_lock.lock().await;
        let result = self.change_p2p_route(new_options).await;
        // A failed swap has already closed the session, which sharing needs back
        if result.is_err() {
            self.slsk.apply().await;
        }
        result
    }

    async fn change_p2p_route(&self, new_options: EngineOptions) -> Result<(), String> {
        let options = self.options.read().await.clone();
        let old_route = Route::of(&options);
        let new_route = Route::of(&new_options);
        if old_route == new_route {
            return Ok(());
        }
        let old_connector = match options.p2p_proxy_connector() {
            Ok(connector) => Ok(connector.has_proxy().then_some(connector)),
            Err(error) => {
                tracing::warn!("previous P2P proxy was invalid during reload: {error}");
                Err(())
            }
        };

        self.p2p_route_generation.fetch_add(1, Ordering::AcqRel);
        let slsk_route = self.slsk.suspend().await;
        let mut swap = Swap {
            old_route,
            old_connector,
            old_dht: None,
            old_kad: None,
            dht: None,
            has_built_engine: false,
            active: self.pause_p2p_tasks().await,
        };

        if let Err(error) = self.switch_route(&new_options, &new_route, &mut swap).await {
            return Err(self.undo_route(swap, error).await);
        }

        if let Some(dht) = swap.dht.take() {
            dht.commit().await;
        }
        if let Some(KadRuntime::Running(service)) = swap.old_kad {
            service.shutdown().await;
        }
        self.rebuild_upload_runtime(&new_options).await;
        drop(slsk_route);
        self.slsk.apply().await;
        self.try_start_next_unlocked().await;
        Ok(())
    }

    async fn pause_p2p_tasks(&self) -> HashMap<String, TaskKind> {
        let mut active = HashMap::new();
        let mut tasks = self.tasks.write().await;
        let now = crate::engine::util::now_ms();
        for task in tasks.iter_mut() {
            if task.status == TaskStatus::Active && task.kind.is_p2p() {
                active.insert(task.gid.clone(), task.kind);
                task.halt(TaskStatus::Paused, now);
                self.events.send(EngineEvent::DownloadPause {
                    gid: task.gid.clone(),
                });
            }
        }
        active
    }

    async fn switch_route(
        &self,
        new_options: &EngineOptions,
        new_route: &Route,
        swap: &mut Swap,
    ) -> Result<(), String> {
        if let Some(engine) = self.torrent_engine.read().await.clone() {
            engine.invalidate_magnet_resolutions().await;
        }
        let leaving: Vec<_> = swap
            .active
            .keys()
            .filter_map(|gid| self.workers.stop(gid))
            .collect();
        if !all_leave_within(&leaving, P2P_RELOAD_CANCEL_TIMEOUT).await {
            return Err("Timed out stopping active P2P tasks for proxy reload".to_string());
        }

        let connector = new_options.p2p_proxy_connector()?;
        let proxy = connector.has_proxy().then(|| connector.clone());
        let torrents = swap.active.iter();
        let torrents: HashSet<String> = torrents
            .filter(|(_, kind)| **kind == TaskKind::Torrent)
            .map(|(gid, _)| gid.clone())
            .collect();
        if let Some((engine, ids)) = self.torrent_targets(&torrents).await {
            for id in ids {
                engine
                    .pause(id)
                    .await
                    .map_err(|e| format!("failed to pause torrent runtime: {e}"))?;
            }
        }

        swap.old_dht = Dht::current_shared().await;
        let dht_options = self.bt_tuning(new_options, proxy.clone()).dht_options();
        let dht = Dht::prepare_shared_with_proxy(proxy.clone(), dht_options)
            .await
            .map_err(|e| format!("failed to rebuild BitTorrent DHT: {e}"))?;
        let next_dht = swap.dht.insert(dht).next();

        if self.torrent_engine.read().await.is_none() {
            self.initialize_torrent_engine(new_options, proxy.clone())
                .await?;
            swap.has_built_engine = true;
        }

        match KadRuntime::start(&self.config_dir, new_options, Ok(connector)).await {
            KadRuntime::Failed { error, .. } => {
                return Err(format!("failed to rebuild Kad runtime: {error}"))
            }
            next => {
                swap.old_kad = Some(std::mem::replace(&mut *self.kad_runtime.write(), next));
            }
        }

        if let Some(engine) = self.torrent_engine.read().await.clone() {
            engine.reconfigure_p2p_proxy(proxy, next_dht).await?;
        }
        new_route.store(&mut *self.options.write().await);
        self.resume_p2p_tasks(&swap.active).await
    }

    async fn resume_p2p_tasks(&self, paused: &HashMap<String, TaskKind>) -> Result<(), String> {
        let mut torrents = Vec::new();
        {
            let mut tasks = self.tasks.write().await;
            for task in tasks.iter_mut() {
                if task.status != TaskStatus::Paused || !paused.contains_key(&task.gid) {
                    continue;
                }
                task.error_code = None;
                task.error_message = None;
                if task.kind == TaskKind::Torrent {
                    task.status = TaskStatus::Active;
                    resume_seed_clock(task, crate::engine::util::now_ms());
                    torrents.push((task.gid.clone(), task.bt_recheck.is_some()));
                } else {
                    task.status = TaskStatus::Waiting;
                }
            }
        }
        if torrents.is_empty() {
            return Ok(());
        }
        let engine = self.torrent_engine.read().await.clone();
        let engine = engine.ok_or("torrent engine unavailable after P2P proxy reload")?;
        let ids = self.torrent_ids.read().await.clone();
        for (gid, is_checked) in torrents {
            match ids.get(&gid) {
                Some(&id) => engine.unpause(id).await?,
                None => self.ensure_active_magnet_resolvers_unlocked().await,
            }
            if is_checked {
                self.signal_task_list_change();
            } else {
                self.send_download_start(&gid);
            }
        }
        Ok(())
    }

    async fn undo_route(&self, swap: Swap, error: String) -> String {
        let gids: HashSet<String> = swap.active.keys().cloned().collect();
        self.mark_p2p_reload_failed(&gids, &error).await;
        let mut surfaced = error;

        // Past this point the engine and the tasks may already use the new route
        if let Some(old_kad) = swap.old_kad {
            for gid in &gids {
                self.workers.stop(gid);
            }
            if let Some((engine, ids)) = self.torrent_targets(&gids).await {
                for id in ids {
                    if let Err(e) = engine.pause(id).await {
                        surfaced.push_str(&format!(
                            "; failed to pause torrent while rolling back: {e}"
                        ));
                    }
                }
            }
            let failed_kad = std::mem::replace(&mut *self.kad_runtime.write(), old_kad);
            if let KadRuntime::Running(service) = failed_kad {
                service.shutdown().await;
            }
            if swap.has_built_engine {
                self.discard_torrent_engine().await;
            }
            match swap.old_connector {
                Ok(old_route) => {
                    if let Some(engine) = self.torrent_engine.read().await.clone() {
                        let old_dht = swap.old_dht.clone();
                        if let Err(e) = engine.reconfigure_p2p_proxy(old_route, old_dht).await {
                            surfaced.push_str(&format!(
                                "; failed to restore the previous P2P route: {e}"
                            ));
                        }
                    }
                }
                Err(()) if swap.old_route.uses_a_proxy() => self.discard_torrent_engine().await,
                Err(()) => {}
            }
            swap.old_route.store(&mut *self.options.write().await);
        } else if swap.has_built_engine {
            self.discard_torrent_engine().await;
        }

        if let Some(dht) = swap.dht {
            let _ = dht.rollback().await;
        }
        surfaced
    }

    pub(super) async fn initialize_torrent_engine(
        &self,
        options: &EngineOptions,
        proxy: Option<ProxyConnector>,
    ) -> Result<(), String> {
        let output_dir = options.dir();
        let tuning = self.bt_tuning(options, proxy);
        let engine = TorrentEngine::new_with_tuning(Path::new(&output_dir), tuning).await?;
        *self.torrent_engine.write().await = Some(engine);
        Ok(())
    }

    pub(super) fn bt_tuning(
        &self,
        options: &EngineOptions,
        proxy: Option<risuko_http::ProxyConnector>,
    ) -> crate::engine::torrent::BtTuning {
        let mut tuning = crate::engine::torrent::BtTuning::from_options(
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
                task.halt(TaskStatus::Paused, crate::engine::util::now_ms());
                task.error_code =
                    Some(crate::engine::error_code::ErrorCode::PROXY_CONNECTION_FAILED.to_string());
                task.error_message = Some(format!("P2P proxy reload failed: {error}"));
            }
        }
    }
}
