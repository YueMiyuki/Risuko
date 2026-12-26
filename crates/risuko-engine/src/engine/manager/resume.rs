use super::*;
use futures_util::future::join_all;

enum RetryCookies {
    Given(Option<String>),
    Stored,
}

impl TaskManager {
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
        tracing::info!("[task:{gid}] Resuming");
        let not_paused = || format!("Task {gid} not found or not paused");
        let global_seed_goal = self.options.read().await.seed_goal();
        let turn = self.torrent_turns.lock(gid).await;
        let leaving = {
            let mut tasks = self.tasks.write().await;
            let task = tasks
                .iter_mut()
                .find(|t| t.gid == gid && t.can_resume())
                .ok_or_else(not_paused)?;
            if task.status == TaskStatus::Paused
                && finish_resumed_seeding_if_due(task, global_seed_goal, &self.events)
            {
                return Ok(());
            }
            if task.kind == TaskKind::Torrent {
                drop(tasks);
                if !self.unpause_torrent(gid, turn).await? {
                    self.retry_pending_magnets([gid]).await;
                    self.ensure_active_magnet_resolvers().await;
                }
                return Ok(());
            }
            // Queued before the wait, so that a pause arriving meanwhile holds
            task.clear_failure();
            task.run_again();
            self.workers.stop(gid)
        };
        drop(turn);
        self.signal_task_list_change();
        // Its slot is taken until the worker of the pause has left
        if let Some(leaving) = leaving {
            leaving.within(WORKER_EXIT_TIMEOUT).await;
        }
        self.try_start_next().await;
        Ok(())
    }

    // Says whether the engine knows the torrent, a magnet still has to be looked up
    async fn unpause_torrent(&self, gid: &str, turn: Turn) -> Result<bool, String> {
        let target = self.torrent_target(gid).await;
        if let Some((engine, id)) = &target {
            engine.unpause(*id).await.ok();
        }
        self.torrent_resume_seq.fetch_add(1, Ordering::SeqCst);

        let has_finished = {
            let mut tasks = self.tasks.write().await;
            match tasks.iter_mut().find(|t| t.gid == gid) {
                Some(task) if task.can_resume() => {
                    task.clear_failure();
                    task.run_again();
                    None
                }
                task => Some(task.is_some_and(|t| t.status == TaskStatus::Complete)),
            }
        };
        if let Some(has_finished) = has_finished {
            if let Some((engine, id)) = target.filter(|_| has_finished) {
                engine.pause(id).await.ok();
            }
            return Err(format!("Task {gid} not found or not paused"));
        }
        drop(turn);
        self.signal_task_list_change();
        self.announce_running_torrent(gid).await;
        Ok(target.is_some())
    }

    pub async fn unpause_all(&self) {
        self.unpause_all_but(None).await;
    }

    pub(crate) async fn unpause_all_but(&self, skipped: Option<TaskKind>) {
        let global_seed_goal = self.options.read().await.seed_goal();
        let mut torrents = Vec::new();
        let mut leaving = Vec::new();
        {
            let mut tasks = self.tasks.write().await;
            for task in tasks.iter_mut().filter(|t| t.status == TaskStatus::Paused) {
                if finish_resumed_seeding_if_due(task, global_seed_goal, &self.events)
                    || Some(task.kind) == skipped
                {
                    continue;
                }
                if task.kind == TaskKind::Torrent {
                    torrents.push(task.gid.clone());
                    continue;
                }
                task.clear_failure();
                task.run_again();
                leaving.extend(self.workers.stop(&task.gid));
            }
        }
        self.signal_task_list_change();
        let resume_torrents = async {
            let resume = async |gid: &String| {
                let turn = self.torrent_turns.lock(gid).await;
                let _ = self.unpause_torrent(gid, turn).await;
            };
            join_all(torrents.iter().map(resume)).await;
            self.retry_pending_magnets(torrents.iter().map(String::as_str))
                .await;
        };
        let start_others = async {
            all_leave_within(&leaving, WORKER_EXIT_TIMEOUT).await;
            self.try_start_next().await;
        };
        tokio::join!(resume_torrents, start_others);
    }

    pub async fn restart_task(&self, gid: &str) -> Result<(), String> {
        tracing::info!("[task:{gid}] Restarting");
        let turn = self.task_locks.lock(gid).await;
        let (status, is_torrent, has_lost_articles) = self
            .read_task(gid, |task| {
                let is_usenet = task.kind == TaskKind::Usenet;
                let is_torrent = task.kind == TaskKind::Torrent;
                (
                    task.status,
                    is_torrent,
                    is_usenet && task.usenet_articles_dropped(),
                )
            })
            .await
            .ok_or_else(|| format!("Task {gid} not found"))?;
        let not_stopped = || format!("Task {gid} is not stopped");
        match status {
            TaskStatus::Error => return self.unpause(gid).await,
            TaskStatus::Removed if has_lost_articles => {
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
            _ => return Err(not_stopped()),
        }

        let rebuilt_magnet = if is_torrent {
            let magnet = self.removed_torrent_magnet(gid).await?;
            self.torrent_resume_seq.fetch_add(1, Ordering::SeqCst);
            magnet
        } else {
            None
        };

        {
            let mut tasks = self.tasks.write().await;
            let task = tasks
                .iter_mut()
                .find(|t| t.gid == gid && t.status == TaskStatus::Removed)
                .ok_or_else(not_stopped)?;
            if let Some(magnet) = rebuilt_magnet {
                task.uris = vec![magnet];
            }
            task.bt_recheck = None;
            task.verified_length = None;
            // Another torrent may have taken its files since it was removed
            task.bt_paths_unchecked = is_torrent;
            task.completed_before_remove = false;
            task.clear_failure();
            task.download_speed = 0;
            task.upload_speed = 0;
            task.run_again();
        }
        drop(turn);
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
        tracing::info!("[task:{gid}] Retrying with imported cookies");
        self.retry_http_task(gid, RetryCookies::Given(cookie), user_agent)
            .await
    }

    pub async fn retry_with_stored_cookies(
        &self,
        gid: &str,
        user_agent: Option<String>,
    ) -> Result<(), String> {
        tracing::info!("[task:{gid}] Retrying with stored cookies");
        self.retry_http_task(gid, RetryCookies::Stored, user_agent)
            .await
    }

    async fn retry_http_task(
        &self,
        gid: &str,
        cookies: RetryCookies,
        user_agent: Option<String>,
    ) -> Result<(), String> {
        let leaving = {
            let mut tasks = self.tasks.write().await;
            let task = tasks
                .iter_mut()
                .find(|t| t.gid == gid)
                .ok_or_else(|| format!("Task {gid} not found"))?;
            if task.kind != TaskKind::Http {
                return Err(format!("Task {gid} is not an HTTP task"));
            }
            if matches!(task.status, TaskStatus::Complete | TaskStatus::Removed) {
                return Err(format!("Task {gid} has already finished"));
            }
            match cookies {
                RetryCookies::Given(Some(c)) if !c.is_empty() => {
                    task.options.insert("cookie".to_string(), Value::String(c));
                }
                RetryCookies::Given(_) => {}
                RetryCookies::Stored => {
                    task.options.remove("cookie");
                    task.options.remove(http::COOKIE_HOST_OPTION);
                }
            }
            if let Some(ua) = user_agent.filter(|ua| !ua.is_empty()) {
                task.options
                    .insert("user-agent".to_string(), Value::String(ua));
            }
            task.clear_failure();
            task.halt(TaskStatus::Waiting, crate::engine::util::now_ms());
            self.workers.stop(gid)
        };
        if let Some(leaving) = leaving {
            leaving.within(WORKER_EXIT_TIMEOUT).await;
        }
        self.try_start_next().await;
        Ok(())
    }
}
