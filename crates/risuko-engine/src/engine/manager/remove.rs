use super::*;

pub(super) struct M3u8TempCleanup {
    gid_prefixes: Vec<String>,
    exact_owner: Option<(String, Vec<String>)>,
    include_legacy: bool,
    dir: String,
    uri: String,
    out: String,
}

impl M3u8TempCleanup {
    pub(super) fn execute(self) {
        let exact = self
            .exact_owner
            .as_ref()
            .map(|(gid, dirs)| (gid.as_str(), dirs.as_slice()));
        if self.gid_prefixes.is_empty() && exact.is_none() && !self.include_legacy {
            return;
        }
        crate::engine::m3u8::remove_temp_dirs_for(
            &self.dir,
            &self.uri,
            &self.out,
            &self.gid_prefixes,
            exact,
            self.include_legacy,
        );
    }
}

pub(super) fn plan_m3u8_temp_cleanup(
    task: &DownloadTask,
    mut is_live: impl FnMut(&DownloadTask) -> bool,
    all_tasks: &[DownloadTask],
) -> M3u8TempCleanup {
    let mut live_uses_own_gid = false;
    let mut live_uses_source_gid = false;
    let mut live_shares_legacy = false;
    let migration = task.m3u8_staging_migration.as_ref();
    let source_gid = migration.map(|m| m.source_gid.as_str());
    for other in all_tasks {
        if std::ptr::eq(other, task) || !is_live(other) || other.kind != TaskKind::M3u8 {
            continue;
        }
        if task_uses_m3u8_gid(other, task, &task.gid) {
            live_uses_own_gid = true;
        }
        if let Some(src) = source_gid {
            if task_uses_m3u8_gid(other, task, src) {
                live_uses_source_gid = true;
            }
        }
        if same_m3u8_legacy_namespace(other, task) {
            live_shares_legacy = true;
        }
    }
    let mut gid_prefixes = Vec::new();
    let mut exact_owner = None;
    if !live_uses_own_gid {
        if let Some(mig) = migration.filter(|m| !m.shared_with_owner || !m.blocked_dirs.is_empty())
        {
            if !mig.migrated_dirs.is_empty() {
                exact_owner = Some((task.gid.clone(), mig.migrated_dirs.clone()));
            }
        } else {
            gid_prefixes.push(task.gid.clone());
        }
    }
    if let Some(src) = source_gid {
        if !src.is_empty() && src != task.gid && !live_uses_source_gid {
            gid_prefixes.push(src.to_string());
        }
    }
    M3u8TempCleanup {
        gid_prefixes,
        exact_owner,
        include_legacy: !live_shares_legacy,
        dir: task.dir.clone(),
        uri: task.uris.first().cloned().unwrap_or_default(),
        out: task.out.clone(),
    }
}

impl TaskManager {
    pub async fn pause(&self, gid: &str) -> Result<(), String> {
        if let Some((_, token)) = self.worker_epoch_and_cancel(gid).await {
            token.cancel();
        }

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
        let was_active;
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
            was_active = task.status == TaskStatus::Active;
            task.status = TaskStatus::Waiting;
        }

        if was_active {
            let active = self.active_downloads.read().await;
            if let Some(ad) = active.get(gid) {
                ad.cancel_token.cancel();
            }
        }
        self.try_start_next().await;
        Ok(())
    }

    pub async fn remove(&self, gid: &str) -> Result<(), String> {
        tracing::info!("[task:{}] Removing", gid);
        let worker = self.worker_epoch_and_cancel(gid).await;
        if let Some((_, token)) = &worker {
            token.cancel();
        }

        let (found, is_ed2k, m3u8_cleanup) = {
            let mut tasks = self.tasks.write().await;
            match tasks.iter().position(|t| t.gid == gid) {
                Some(idx) => {
                    let task = &mut tasks[idx];
                    if task.status == TaskStatus::Complete {
                        task.completed_before_remove = true;
                    }
                    task.status = TaskStatus::Removed;
                    task.download_speed = 0;
                    task.upload_speed = 0;
                    pause_seed_clock(task, crate::engine::util::now_ms());
                    let is_ed2k = task.kind == TaskKind::Ed2k;
                    let m3u8_cleanup = (tasks[idx].kind == TaskKind::M3u8).then(|| {
                        plan_m3u8_temp_cleanup(
                            &tasks[idx],
                            |other| {
                                !matches!(other.status, TaskStatus::Complete | TaskStatus::Removed)
                            },
                            &tasks,
                        )
                    });
                    (true, is_ed2k, m3u8_cleanup)
                }
                None => (false, false, None),
            }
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
        if let Some(cleanup) = m3u8_cleanup {
            let _ = tokio::task::spawn_blocking(move || cleanup.execute()).await;
        }
        let mut worker_exited = true;
        if let Some((epoch, _)) = worker {
            worker_exited = self.wait_for_worker_epoch_exit(gid, epoch).await;
            if !worker_exited && is_ed2k {
                tracing::warn!("[task:{gid}] eD2K worker still running; keeping its partial file");
            }
        }
        if worker_exited {
            self.cleanup_p2p_partial(gid).await;
        }
        self.cleanup_ed2k_partials(&[gid.to_string()]).await;

        if found {
            self.signal_task_list_change();
            self.events.send(EngineEvent::DownloadStop {
                gid: gid.to_string(),
            });
            return Ok(());
        }
        Err(format!("Task {} not found", gid))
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

        for gid in &to_evict {
            self.forget_saved_torrent_file(gid).await;
            self.drop_torrent_engine_entry(gid).await;
        }
        self.cleanup_m3u8_temps(&to_evict, false).await;
        self.cleanup_ed2k_partials(&to_evict).await;
        self.cleanup_p2p_partials(&to_evict).await;

        let evict: std::collections::HashSet<&str> = to_evict.iter().map(String::as_str).collect();
        let mut tasks = self.tasks.write().await;
        let len_before = tasks.len();
        tasks.retain(|t| !(t.status.is_stopped() && evict.contains(t.gid.as_str())));
        if tasks.len() < len_before {
            self.signal_task_list_change();
        }
    }

    async fn cleanup_m3u8_temps(&self, target_gids: &[String], purge_all_stopped: bool) {
        if target_gids.is_empty() {
            return;
        }
        let targets: Vec<_> = {
            let target_set: HashSet<&str> = target_gids.iter().map(String::as_str).collect();
            let tasks = self.tasks.read().await;
            tasks
                .iter()
                .filter(|t| {
                    t.kind == TaskKind::M3u8
                        && t.status.is_stopped()
                        && target_set.contains(t.gid.as_str())
                })
                .map(|t| {
                    plan_m3u8_temp_cleanup(
                        t,
                        |other| {
                            if purge_all_stopped {
                                !other.status.is_stopped()
                            } else {
                                !target_set.contains(other.gid.as_str())
                                    && !matches!(
                                        other.status,
                                        TaskStatus::Complete | TaskStatus::Removed
                                    )
                            }
                        },
                        &tasks,
                    )
                })
                .collect()
        };
        if !targets.is_empty() {
            let _ = tokio::task::spawn_blocking(move || {
                for cleanup in targets {
                    cleanup.execute();
                }
            })
            .await;
        }
    }

    pub(super) async fn live_worker_gids(&self) -> HashSet<String> {
        let mut live: HashSet<String> =
            self.active_downloads.read().await.keys().cloned().collect();
        live.extend(self.starting_workers.lock().keys().cloned());
        live
    }

    async fn cleanup_ed2k_partials(&self, gids: &[String]) {
        let live = self.live_worker_gids().await;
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

    async fn cleanup_p2p_partial(&self, gid: &str) {
        self.cleanup_p2p_partials(&[gid.to_string()]).await;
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
        let stopped_torrent_gids: Vec<String> = {
            let tasks = self.tasks.read().await;
            tasks
                .iter()
                .filter(|t| t.status.is_stopped() && t.kind == TaskKind::Torrent)
                .map(|t| t.gid.clone())
                .collect()
        };
        for gid in &stopped_torrent_gids {
            self.forget_saved_torrent_file(gid).await;
            self.drop_torrent_engine_entry(gid).await;
        }
        let stopped_m3u8_gids: Vec<String> = {
            let tasks = self.tasks.read().await;
            tasks
                .iter()
                .filter(|t| t.status.is_stopped() && t.kind == TaskKind::M3u8)
                .map(|t| t.gid.clone())
                .collect()
        };
        self.cleanup_m3u8_temps(&stopped_m3u8_gids, true).await;
        let stopped_ed2k_gids: Vec<String> = {
            let tasks = self.tasks.read().await;
            tasks
                .iter()
                .filter(|t| t.status.is_stopped() && t.kind == TaskKind::Ed2k)
                .map(|t| t.gid.clone())
                .collect()
        };
        self.cleanup_ed2k_partials(&stopped_ed2k_gids).await;
        let stopped_p2p_gids: Vec<String> = {
            let tasks = self.tasks.read().await;
            tasks
                .iter()
                .filter(|t| {
                    t.status.is_stopped()
                        && t.status != TaskStatus::Complete
                        && matches!(
                            t.kind,
                            TaskKind::Adc | TaskKind::Gnutella | TaskKind::G2 | TaskKind::Slsk
                        )
                })
                .map(|t| t.gid.clone())
                .collect()
        };
        self.cleanup_p2p_partials(&stopped_p2p_gids).await;
        let mut tasks = self.tasks.write().await;
        let len_before = tasks.len();
        tasks.retain(|t| !t.status.is_stopped());
        if tasks.len() < len_before {
            self.signal_task_list_change();
        }
    }

    pub async fn remove_download_result(&self, gid: &str) -> Result<(), String> {
        let is_stopped_torrent = {
            let tasks = self.tasks.read().await;
            tasks
                .iter()
                .any(|t| t.gid == gid && t.status.is_stopped() && t.kind == TaskKind::Torrent)
        };
        if is_stopped_torrent {
            self.forget_saved_torrent_file(gid).await;
            self.drop_torrent_engine_entry(gid).await;
        }
        let is_stopped_m3u8 = {
            let tasks = self.tasks.read().await;
            tasks
                .iter()
                .any(|t| t.gid == gid && t.status.is_stopped() && t.kind == TaskKind::M3u8)
        };
        if is_stopped_m3u8 {
            self.cleanup_m3u8_temps(&[gid.to_string()], false).await;
        }
        let is_stopped_ed2k = {
            let tasks = self.tasks.read().await;
            tasks
                .iter()
                .any(|t| t.gid == gid && t.status.is_stopped() && t.kind == TaskKind::Ed2k)
        };
        if is_stopped_ed2k {
            self.cleanup_ed2k_partials(&[gid.to_string()]).await;
        }
        let is_stopped_p2p = {
            let tasks = self.tasks.read().await;
            tasks.iter().any(|t| {
                t.gid == gid
                    && t.status.is_stopped()
                    && t.status != TaskStatus::Complete
                    && matches!(
                        t.kind,
                        TaskKind::Adc | TaskKind::Gnutella | TaskKind::G2 | TaskKind::Slsk
                    )
            })
        };
        if is_stopped_p2p {
            self.cleanup_p2p_partial(gid).await;
        }
        let mut tasks = self.tasks.write().await;
        let len_before = tasks.len();
        tasks.retain(|t| !(t.gid == gid && t.status.is_stopped()));
        if tasks.len() < len_before {
            self.signal_task_list_change();
            Ok(())
        } else {
            Err(format!("GID {} not found or not stopped", gid))
        }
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
        let active = self.active_downloads.read().await;
        for ad in active.values() {
            ad.cancel_token.cancel();
        }
        drop(active);
        cancel_all_starting_workers(&self.starting_workers);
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
