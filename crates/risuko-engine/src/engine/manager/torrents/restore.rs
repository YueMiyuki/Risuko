use super::*;

pub(super) fn adopt_earlier_layout(
    meta: &risuko_bt::TorrentMeta,
    options: &Map<String, Value>,
) -> usize {
    if seeds_in_place(options) {
        return 0;
    }
    torrent::adopt_legacy_disk_names(meta, options)
        + torrent::adopt_stripped_v2_layout(meta, options)
}

impl TaskManager {
    pub(crate) async fn restore_saved_torrent_files(&self) {
        let candidates: Vec<(String, String)> = {
            let torrent_ids = self.torrent_ids.read().await;
            let tasks = self.tasks.read().await;
            let updating = self.updating_tasks.lock();
            tasks
                .iter()
                .filter(|task| {
                    task.kind == TaskKind::Torrent
                        && task.status == TaskStatus::Active
                        && task.info_hash.as_ref().is_some_and(|h| !h.is_empty())
                        && !torrent_ids.contains_key(&task.gid)
                        && !updating.contains(&task.gid)
                        && !task.uris.iter().any(|uri| torrent::is_magnet_uri(uri))
                })
                .map(|task| (task.gid.clone(), task.info_hash.clone().unwrap_or_default()))
                .collect()
        };
        for (gid, info_hash) in candidates {
            let Some(path) = self.saved_torrent_path(&info_hash) else {
                continue;
            };
            let data = match tokio::fs::read(&path).await {
                Ok(data) => data,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    self.fail_torrent_restore(
                        &gid,
                        "Saved torrent file is missing; add the torrent again".to_string(),
                    )
                    .await;
                    continue;
                }
                Err(_) => continue,
            };
            let Some(engine) = self.torrent_engine.read().await.clone() else {
                return;
            };
            let started = match torrent::parse_torrent_file(&data) {
                Ok(meta) => {
                    self.start_known_torrent(&gid, &engine, Arc::new(meta))
                        .await
                }
                Err(e) => Err(e),
            };
            if let Err(e) = started {
                self.fail_torrent_restore(&gid, e).await;
            }
        }
    }

    pub(crate) async fn start_known_torrent(
        &self,
        gid: &str,
        engine: &TorrentEngine,
        meta: Arc<risuko_bt::TorrentMeta>,
    ) -> Result<(), String> {
        let current_start = async || {
            let tasks = self.tasks.read().await;
            let task = tasks.iter().find(|t| t.gid == gid)?;
            matches!(task.status, TaskStatus::Active | TaskStatus::Paused).then_some(())?;
            Some(TorrentStart::of(task, &*self.options.read().await))
        };
        let Some(start) = current_start().await else {
            return Ok(());
        };
        let earlier = meta.clone();
        let moved =
            tokio::task::spawn_blocking(move || adopt_earlier_layout(&earlier, &start.options))
                .await
                .ok();
        if let Some(moved) = moved.filter(|moved| *moved > 0) {
            tracing::info!("[task:{gid}] moved {moved} file(s) out of an earlier layout");
        }

        let mut paths = self.new_torrent_paths(gid);
        paths.hold().await;
        let Some(start) = current_start().await else {
            return Ok(());
        };
        if self
            .is_loaded_elsewhere(gid, &meta.info_hash.to_hex())
            .await
        {
            return Err("InfoHash is already registered".to_string());
        }
        let mut on_disk = start.on_disk;
        if moved != Some(0) {
            on_disk.known_files = KnownFiles::Unchecked;
        }
        let handle = engine
            .add(
                Arc::unwrap_or_clone(meta).into(),
                &start.options,
                on_disk,
                start.checks_paths.then_some(&mut paths),
            )
            .await?;
        tracing::info!("[task:{gid}] re-added saved torrent as id={}", handle.id);
        self.attach_torrent(gid, engine, handle.id).await;
        Ok(())
    }

    // The engine would take a finished torrent away from the task that has it
    async fn is_loaded_elsewhere(&self, gid: &str, info_hash: &str) -> bool {
        let torrent_ids = self.torrent_ids.read().await;
        let tasks = self.tasks.read().await;
        let updating = self.updating_tasks.lock();
        tasks.iter().any(|t| {
            t.gid != gid
                && (torrent_ids.contains_key(&t.gid) || is_being_checked(t, &updating))
                && has_info_hash(t, info_hash)
        })
    }

    pub(super) async fn attach_torrent(
        &self,
        gid: &str,
        engine: &TorrentEngine,
        torrent_id: usize,
    ) {
        self.stamp_attempts.lock().remove(gid);
        if let Some(task) = self.tasks.write().await.iter_mut().find(|t| t.gid == gid) {
            task.forget_known_files();
            task.bt_paths_unchecked = false;
        }
        if !settle_torrent(engine, &self.torrent_ids, &self.tasks, gid, torrent_id).await {
            engine.remove(torrent_id, false).await.ok();
        }
    }

    pub(crate) async fn fail_torrent_restore(&self, gid: &str, error: String) {
        tracing::warn!("[task:{gid}] re-adding saved torrent failed: {error}");
        let mut tasks = self.tasks.write().await;
        if let Some(task) = tasks
            .iter_mut()
            .find(|t| t.gid == gid && t.status == TaskStatus::Active)
        {
            mark_failed(task, error);
            task.download_speed = 0;
            pause_seed_clock(task, crate::engine::util::now_ms());
            self.events.send(EngineEvent::DownloadError {
                gid: gid.to_string(),
            });
        }
    }
}
