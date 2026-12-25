use super::*;

enum RetryCookies {
    Given(Option<String>),
    Stored,
}

impl TaskManager {
    pub async fn pause(&self, gid: &str) -> Result<(), String> {
        let result = {
            let mut tasks = self.tasks.write().await;
            match tasks.iter_mut().find(|t| t.gid == gid) {
                Some(task)
                    if task.status == TaskStatus::Active || task.status == TaskStatus::Waiting =>
                {
                    tracing::info!("[task:{}] Paused (was {:?})", gid, task.status);
                    task.status = TaskStatus::Paused;
                    task.download_speed = 0;
                    task.upload_speed = 0;
                    pause_seed_clock(task, crate::engine::util::now_ms());
                    self.workers.stop(gid);
                    self.events.send(EngineEvent::DownloadPause {
                        gid: gid.to_string(),
                    });
                    Ok(())
                }
                _ => Err(format!("Task {} not found or not active", gid)),
            }
        };

        if let Some((te, tid)) = self.torrent_target(gid).await {
            te.pause(tid).await.ok();
        }
        result
    }

    pub async fn retry(&self, gid: &str) -> bool {
        let status = self.read_task(gid, |task| task.status).await;
        if status != Some(TaskStatus::Error) {
            return false;
        }
        let resumed = self.unpause(gid).await;
        match &resumed {
            Ok(()) => tracing::info!("[auto-retry] resuming {gid}"),
            Err(e) => tracing::warn!("[auto-retry] resuming {gid} failed: {e}"),
        }
        resumed.is_ok()
    }

    pub async fn unpause(&self, gid: &str) -> Result<(), String> {
        tracing::info!("[task:{}] Resuming", gid);
        let resumable =
            |status: &TaskStatus| matches!(status, TaskStatus::Paused | TaskStatus::Error);
        let global_seed_goal = self.options.read().await.seed_goal();
        let is_torrent = {
            let mut tasks = self.tasks.write().await;
            let task = tasks
                .iter_mut()
                .find(|t| t.gid == gid && resumable(&t.status))
                .ok_or_else(|| format!("Task {} not found or not paused", gid))?;
            if task.status == TaskStatus::Paused
                && finish_resumed_seeding_if_due(task, global_seed_goal, &self.events)
            {
                return Ok(());
            }
            task.kind == TaskKind::Torrent
        };

        let mut has_torrent = false;
        if is_torrent {
            let tid = self.torrent_ids.read().await.get(gid).copied();
            if let Some(tid) = tid {
                has_torrent = true;
                let te = self.torrent_engine.read().await.clone();
                if let Some(te) = te {
                    te.unpause(tid).await.ok();
                }
            }
            self.torrent_resume_seq.fetch_add(1, Ordering::SeqCst);
        }

        {
            let mut tasks = self.tasks.write().await;
            let Some(task) = tasks
                .iter_mut()
                .find(|t| t.gid == gid && resumable(&t.status))
            else {
                let finished = tasks
                    .iter()
                    .any(|t| t.gid == gid && t.status == TaskStatus::Complete);
                drop(tasks);
                if has_torrent && finished {
                    self.pause_finished_torrents(&HashSet::from([gid.to_string()]))
                        .await;
                }
                return Err(format!("Task {} not found or not paused", gid));
            };
            task.error_code = None;
            task.error_message = None;
            task.usenet_repair_failure = None;
            task.usenet_warning = None;
            task.status = if is_torrent {
                TaskStatus::Active
            } else {
                TaskStatus::Waiting
            };
            if is_torrent {
                resume_seed_clock(task, crate::engine::util::now_ms());
                task.resume_check();
            }
        }
        self.signal_task_list_change();

        if is_torrent {
            if !has_torrent {
                self.retry_pending_magnets([gid]).await;
                self.ensure_active_magnet_resolvers().await;
            }
            self.announce_running_torrent(gid).await;
        } else {
            self.try_start_next().await;
        }

        Ok(())
    }

    pub async fn restart_task(&self, gid: &str) -> Result<(), String> {
        tracing::info!("[task:{gid}] Restarting");
        let (status, is_torrent, articles_gone) = {
            let tasks = self.tasks.read().await;
            let task = tasks
                .iter()
                .find(|t| t.gid == gid)
                .ok_or_else(|| format!("Task {gid} not found"))?;
            (
                task.status,
                task.kind == TaskKind::Torrent,
                task.kind == TaskKind::Usenet && task.usenet_articles_dropped(),
            )
        };
        match status {
            TaskStatus::Error => return self.unpause(gid).await,
            TaskStatus::Removed if articles_gone => {
                return Err(format!(
                    "Task {gid} cannot be restarted: its article list is gone; add the NZB again"
                ))
            }
            TaskStatus::Removed => {}
            TaskStatus::Complete => {
                return Err(format!(
                    "Task {gid} is complete; add it again to download another copy"
                ))
            }
            _ => return Err(format!("Task {gid} is not stopped")),
        }

        let rebuilt_magnet = if is_torrent {
            self.removed_torrent_magnet(gid).await?
        } else {
            None
        };

        if is_torrent {
            self.torrent_resume_seq.fetch_add(1, Ordering::SeqCst);
        }

        {
            let mut tasks = self.tasks.write().await;
            let task = tasks
                .iter_mut()
                .find(|t| t.gid == gid && t.status == TaskStatus::Removed)
                .ok_or_else(|| format!("Task {gid} is not stopped"))?;
            if let Some(magnet) = rebuilt_magnet {
                task.uris = vec![magnet];
            }
            task.bt_recheck = None;
            task.verified_length = None;
            // Another torrent may have taken its files since it was removed
            task.bt_paths_unchecked = is_torrent;
            task.completed_before_remove = false;
            task.error_code = None;
            task.error_message = None;
            task.usenet_repair_failure = None;
            task.usenet_warning = None;
            task.download_speed = 0;
            task.upload_speed = 0;
            task.status = if is_torrent {
                TaskStatus::Active
            } else {
                TaskStatus::Waiting
            };
            if is_torrent {
                resume_seed_clock(task, crate::engine::util::now_ms());
            }
        }
        self.signal_task_list_change();

        if is_torrent {
            self.ensure_active_magnet_resolvers().await;
            self.announce_running_torrent(gid).await;
        } else {
            self.try_start_next().await;
        }

        Ok(())
    }

    pub async fn retry_with_cookies(
        &self,
        gid: &str,
        cookie: Option<String>,
        user_agent: Option<String>,
    ) -> Result<(), String> {
        tracing::info!("[task:{}] Retrying with imported cookies", gid);
        self.retry_http_task(gid, RetryCookies::Given(cookie), user_agent)
            .await
    }

    pub async fn retry_with_stored_cookies(
        &self,
        gid: &str,
        user_agent: Option<String>,
    ) -> Result<(), String> {
        tracing::info!("[task:{}] Retrying with stored cookies", gid);
        self.retry_http_task(gid, RetryCookies::Stored, user_agent)
            .await
    }

    async fn retry_http_task(
        &self,
        gid: &str,
        cookies: RetryCookies,
        user_agent: Option<String>,
    ) -> Result<(), String> {
        {
            let mut tasks = self.tasks.write().await;
            let task = tasks
                .iter_mut()
                .find(|t| t.gid == gid)
                .ok_or_else(|| format!("Task {} not found", gid))?;
            if task.kind != TaskKind::Http {
                return Err(format!("Task {} is not an HTTP task", gid));
            }
            if matches!(task.status, TaskStatus::Complete | TaskStatus::Removed) {
                return Err(format!("Task {} has already finished", gid));
            }
            match cookies {
                RetryCookies::Given(Some(c)) if !c.is_empty() => {
                    task.options.insert("cookie".to_string(), Value::String(c));
                }
                RetryCookies::Given(_) => {}
                RetryCookies::Stored => {
                    task.options.remove("cookie");
                    task.options.remove(super::http::COOKIE_HOST_OPTION);
                }
            }
            if let Some(ua) = user_agent {
                if !ua.is_empty() {
                    task.options
                        .insert("user-agent".to_string(), Value::String(ua));
                }
            }
            task.error_code = None;
            task.error_message = None;
            task.status = TaskStatus::Waiting;
            self.workers.stop(gid);
        }
        self.try_start_next().await;
        Ok(())
    }

    pub async fn remove(&self, gid: &str) -> Result<(), String> {
        tracing::info!("[task:{}] Removing", gid);
        let (kind, worker) = {
            let mut tasks = self.tasks.write().await;
            let task = tasks
                .iter_mut()
                .find(|t| t.gid == gid)
                .ok_or_else(|| format!("Task {gid} not found"))?;
            if task.status == TaskStatus::Complete {
                task.completed_before_remove = true;
            }
            task.status = TaskStatus::Removed;
            task.download_speed = 0;
            task.upload_speed = 0;
            pause_seed_clock(task, crate::engine::util::now_ms());
            (task.kind, self.workers.stop(gid))
        };

        self.forget_saved_torrent_file(gid).await;
        if let Some((te, tid)) = self.torrent_target(gid).await {
            te.remove(tid, false).await.ok();
        }
        self.torrent_ids.write().await.remove(gid);
        self.torrent_upload_bases.lock().remove(gid);
        if let Some(resolver) = self.pending_magnets.write().await.remove(gid) {
            resolver.cancel();
        }
        let has_left = match worker {
            Some(worker) => worker.within(WORKER_EXIT_TIMEOUT).await,
            None => true,
        };
        if has_left || kind == TaskKind::M3u8 {
            self.remove_leftovers(&[gid.to_string()]).await;
        } else {
            tracing::warn!("[task:{gid}] worker still running; keeping its partial file");
        }
        self.signal_task_list_change();
        self.events.send(EngineEvent::DownloadStop {
            gid: gid.to_string(),
        });
        Ok(())
    }

    pub(super) const MAX_STOPPED_RESULTS: usize = 1000;

    pub(super) async fn enforce_result_cap(&self) {
        let to_evict: Vec<String> = {
            let tasks = self.tasks.read().await;
            let stopped = tasks.iter().filter(|t| t.status.is_stopped()).count();
            if stopped <= Self::MAX_STOPPED_RESULTS {
                return;
            }
            let mut excess = stopped - Self::MAX_STOPPED_RESULTS;
            let mut gids = Vec::with_capacity(excess);
            for t in tasks.iter() {
                if excess == 0 {
                    break;
                }
                if t.status.is_stopped() {
                    gids.push(t.gid.clone());
                    excess -= 1;
                }
            }
            gids
        };

        self.drop_results(&to_evict).await;
    }

    async fn drop_results(&self, gids: &[String]) -> bool {
        self.remove_leftovers(gids).await;
        let gids: HashSet<&String> = gids.iter().collect();
        let torrents: Vec<String> = {
            let tasks = self.tasks.read().await;
            let torrents = tasks.iter().filter(|t| t.kind == TaskKind::Torrent);
            let dropped = torrents.filter(|t| gids.contains(&t.gid));
            dropped.map(|t| t.gid.clone()).collect()
        };
        for gid in &torrents {
            self.forget_saved_torrent_file(gid).await;
            self.drop_torrent_engine_entry(gid).await;
        }
        let mut tasks = self.tasks.write().await;
        let count = tasks.len();
        tasks.retain(|t| !(t.status.is_stopped() && gids.contains(&t.gid)));
        let has_dropped = tasks.len() < count;
        drop(tasks);
        if has_dropped {
            self.signal_task_list_change();
        }
        has_dropped
    }

    async fn remove_leftovers(&self, gids: &[String]) {
        self.remove_hls_folders(gids).await;
        self.cleanup_ed2k_partials(gids).await;
        self.cleanup_p2p_partials(gids).await;
    }

    async fn remove_hls_folders(&self, gids: &[String]) {
        let gids: HashSet<&String> = gids.iter().collect();
        let mut folders: HashMap<String, Vec<String>> = HashMap::new();
        for task in self.tasks.read().await.iter() {
            if task.kind == TaskKind::M3u8 && gids.contains(&task.gid) {
                let in_dir = folders.entry(task.dir.clone()).or_default();
                in_dir.push(task.gid.clone());
            }
        }
        if folders.is_empty() {
            return;
        }
        let removal = move || {
            for (dir, gids) in &folders {
                crate::engine::m3u8::remove_folders(Path::new(dir), gids);
            }
        };
        let _ = tokio::task::spawn_blocking(removal).await;
    }

    async fn cleanup_ed2k_partials(&self, gids: &[String]) {
        let live = self.workers.gids();
        let targets: Vec<_> = {
            let tasks = self.tasks.read().await;
            let users = ed2k_partial_users(&tasks, gids, &live);
            tasks
                .iter()
                .filter(|t| t.kind == TaskKind::Ed2k && gids.contains(&t.gid))
                .filter_map(ed2k_target)
                .map(|(path, link)| {
                    let users = users.get(&path).cloned();
                    (path, link, users)
                })
                .collect()
        };
        if targets.is_empty() {
            return;
        }
        let config_dir = self.config_dir.clone();
        let _ = tokio::task::spawn_blocking(move || {
            for (path, link, users) in targets {
                remove_ed2k_leftovers(&config_dir, &path, &link, users.as_ref());
            }
        })
        .await;
    }

    async fn cleanup_p2p_partials(&self, gids: &[String]) {
        if gids.is_empty() {
            return;
        }
        let target_set: HashSet<&str> = gids.iter().map(String::as_str).collect();
        let targets: Vec<(String, PathBuf)> = {
            let tasks = self.tasks.read().await;
            tasks
                .iter()
                .filter(|t| {
                    target_set.contains(t.gid.as_str())
                        && t.status != TaskStatus::Complete
                        && matches!(
                            t.kind,
                            TaskKind::Adc | TaskKind::Gnutella | TaskKind::G2 | TaskKind::Slsk
                        )
                })
                .filter_map(|t| {
                    let uri = t.uris.first()?;
                    Some((t.gid.clone(), legacy_partial_path(uri, &t.dir)?))
                })
                .collect()
        };
        if targets.is_empty() {
            return;
        }
        let other_parts: Vec<PathBuf> = {
            let tasks = self.tasks.read().await;
            tasks
                .iter()
                .filter(|task| {
                    !target_set.contains(task.gid.as_str())
                        && !matches!(task.status, TaskStatus::Complete | TaskStatus::Removed)
                })
                .filter_map(|task| {
                    let uri = task.uris.first()?;
                    let part = match task.kind {
                        TaskKind::Http | TaskKind::Metalink if task.completed_length > 0 => {
                            http::initial_part_path(&task.dir, &task.out, uri)
                        }
                        TaskKind::Ftp if task.completed_length > 0 => {
                            crate::engine::ftp::initial_part_path(&task.dir, &task.out, uri)?
                        }
                        TaskKind::Ed2k => {
                            crate::engine::ed2k::partial::part_path(&ed2k_target(task)?.0)
                        }
                        TaskKind::Adc | TaskKind::Gnutella | TaskKind::G2 | TaskKind::Slsk => {
                            legacy_partial_path(uri, &task.dir)?
                        }
                        _ => return None,
                    };
                    Some(crate::engine::part_claim::normalized_path_key(&part))
                })
                .collect()
        };
        for (gid, path) in targets {
            let key = crate::engine::part_claim::normalized_path_key(&path);
            if crate::engine::part_claim::is_part_claimed(&path) || other_parts.contains(&key) {
                tracing::warn!(
                    "[task:{gid}] keeping {}: another unfinished download owns it",
                    path.display()
                );
                continue;
            }
            if let Err(e) = tokio::fs::remove_file(&path).await {
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!("could not delete {}: {e}", path.display());
                }
            }
            let _ =
                tokio::fs::remove_file(crate::engine::gnutella::swarm::map_path_for(&path)).await;
        }
    }

    pub async fn purge_download_result(&self) {
        let stopped: Vec<String> = {
            let tasks = self.tasks.read().await;
            let stopped = tasks.iter().filter(|t| t.status.is_stopped());
            stopped.map(|t| t.gid.clone()).collect()
        };
        self.drop_results(&stopped).await;
    }

    pub async fn remove_download_result(&self, gid: &str) -> Result<(), String> {
        let is_stopped = self.read_task(gid, |task| task.status.is_stopped()).await;
        if is_stopped == Some(true) && self.drop_results(&[gid.to_string()]).await {
            return Ok(());
        }
        Err(format!("GID {gid} not found or not stopped"))
    }

    pub async fn pause_all(&self) {
        let mut torrent_gids = Vec::new();
        {
            let mut tasks = self.tasks.write().await;
            let now = crate::engine::util::now_ms();
            for task in tasks.iter_mut() {
                if task.status == TaskStatus::Active || task.status == TaskStatus::Waiting {
                    if task.kind == TaskKind::Torrent {
                        torrent_gids.push(task.gid.clone());
                    }
                    task.status = TaskStatus::Paused;
                    task.download_speed = 0;
                    task.upload_speed = 0;
                    pause_seed_clock(task, now);
                    self.events.send(EngineEvent::DownloadPause {
                        gid: task.gid.clone(),
                    });
                }
            }
        }
        self.workers.stop_all();
        if let Some((te, tids)) = self.torrent_targets(&torrent_gids).await {
            futures_util::future::join_all(tids.into_iter().map(|tid| {
                let te = te.clone();
                async move {
                    te.pause(tid).await.ok();
                }
            }))
            .await;
        }
    }

    pub async fn unpause_all(&self) {
        self.unpause_all_but(None).await;
    }

    pub(crate) async fn unpause_all_but(&self, skipped: Option<TaskKind>) {
        let global_seed_goal = self.options.read().await.seed_goal();
        let torrent_gids = {
            let mut tasks = self.tasks.write().await;
            let mut gids = HashSet::new();
            for task in tasks.iter_mut().filter(|t| t.status == TaskStatus::Paused) {
                if !finish_resumed_seeding_if_due(task, global_seed_goal, &self.events)
                    && task.kind == TaskKind::Torrent
                {
                    gids.insert(task.gid.clone());
                }
            }
            gids
        };
        if let Some((te, tids)) = self.torrent_targets(&torrent_gids).await {
            futures_util::future::join_all(tids.into_iter().map(|tid| {
                let te = te.clone();
                async move {
                    te.unpause(tid).await.ok();
                }
            }))
            .await;
        }
        self.torrent_resume_seq.fetch_add(1, Ordering::SeqCst);
        let mut finished = HashSet::new();
        {
            let mut tasks = self.tasks.write().await;
            let now = crate::engine::util::now_ms();
            for task in tasks.iter_mut() {
                if task.status == TaskStatus::Complete && torrent_gids.contains(&task.gid) {
                    finished.insert(task.gid.clone());
                }
                if task.status != TaskStatus::Paused || Some(task.kind) == skipped {
                    continue;
                }
                if task.kind != TaskKind::Torrent {
                    task.status = TaskStatus::Waiting;
                } else if torrent_gids.contains(&task.gid) {
                    task.status = TaskStatus::Active;
                    resume_seed_clock(task, now);
                    task.resume_check();
                    if task.rechecks_finished_files() {
                        self.signal_task_list_change();
                    } else {
                        self.send_download_start(&task.gid);
                    }
                } else {
                    continue;
                }
                task.error_code = None;
                task.error_message = None;
                task.usenet_repair_failure = None;
                task.usenet_warning = None;
            }
        }
        self.retry_pending_magnets(torrent_gids.iter().map(String::as_str))
            .await;
        self.pause_finished_torrents(&finished).await;
        self.signal_task_list_change();
        self.try_start_next().await;
    }

    async fn pause_finished_torrents(&self, gids: &HashSet<String>) {
        if let Some((te, tids)) = self.torrent_targets(gids).await {
            futures_util::future::join_all(tids.into_iter().map(|tid| {
                let te = te.clone();
                async move {
                    te.pause(tid).await.ok();
                }
            }))
            .await;
        }
    }
}

#[cfg(test)]
mod tests;
