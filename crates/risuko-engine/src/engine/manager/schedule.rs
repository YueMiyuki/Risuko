use super::*;

impl TaskManager {
    pub(crate) async fn try_start_next(&self) {
        let _p2p_reload_guard = self.p2p_reload_lock.lock().await;
        self.try_start_next_unlocked().await;
    }

    pub(super) async fn try_start_next_unlocked(&self) {
        if self.shutting_down.load(Ordering::Acquire) {
            return;
        }
        if !self.has_startable_task().await {
            return;
        }
        let options = self.options.read().await.clone();
        let mut tasks = self.tasks.write().await;
        if self.shutting_down.load(Ordering::Acquire) {
            return;
        }
        let (busy, mut free_slots) = self.busy_gids(&tasks, options.max_concurrent_downloads());
        for task in tasks.iter_mut() {
            let holds_slot = task.holds_download_slot();
            if busy.contains(&task.gid)
                || task.status != TaskStatus::Waiting
                || !task.can_be_started()
                || (holds_slot && free_slots == 0)
                || finish_seeding_if_due(task, options.seed_goal(), &self.events)
            {
                continue;
            }
            if self.start_worker(task, &options) && holds_slot {
                free_slots -= 1;
            }
        }
    }

    async fn has_startable_task(&self) -> bool {
        let max_concurrent = self.options.read().await.max_concurrent_downloads();
        let tasks = self.tasks.read().await;
        let (busy, free_slots) = self.busy_gids(&tasks, max_concurrent);
        tasks.iter().any(|task| {
            task.status == TaskStatus::Waiting
                && !busy.contains(&task.gid)
                && task.can_be_started()
                && (free_slots > 0 || !task.holds_download_slot())
        })
    }

    fn busy_gids(&self, tasks: &[DownloadTask], max_concurrent: usize) -> (HashSet<String>, usize) {
        let mut busy = self.workers.gids();
        let is_seeder =
            |task: &&DownloadTask| busy.contains(&task.gid) && !task.holds_download_slot();
        let seeders = tasks.iter().filter(is_seeder).count();
        let free_slots = (max_concurrent + seeders).saturating_sub(busy.len());
        busy.extend(self.updating_tasks.lock().iter().cloned());
        (busy, free_slots)
    }

    pub(super) async fn reconcile_active_set(&self) {
        let max_concurrent = self.options.read().await.max_concurrent_downloads();
        let to_preempt: Vec<String> = {
            let tasks = self.tasks.read().await;
            let mut rank = 0usize;
            let mut preempt = Vec::new();
            for task in tasks.iter() {
                if !task.holds_download_slot() {
                    continue;
                }
                match task.status {
                    TaskStatus::Waiting if !task.can_be_started() => {}
                    TaskStatus::Active | TaskStatus::Waiting => {
                        rank += 1;
                        if rank > max_concurrent && task.status == TaskStatus::Active {
                            preempt.push(task.gid.clone());
                        }
                    }
                    _ => {}
                }
            }
            preempt
        };
        for gid in &to_preempt {
            self.preempt(gid).await;
        }
        self.try_start_next().await;
    }

    async fn preempt(&self, gid: &str) {
        let mut tasks = self.tasks.write().await;
        let is_running =
            |task: &&mut DownloadTask| task.gid == gid && task.status == TaskStatus::Active;
        let Some(task) = tasks.iter_mut().find(is_running) else {
            return;
        };
        tracing::info!("[task:{gid}] Preempted, yielding download slot");
        task.status = TaskStatus::Waiting;
        task.download_speed = 0;
        task.upload_speed = 0;
        self.workers.stop(gid);
        self.events.send(EngineEvent::DownloadPause {
            gid: gid.to_string(),
        });
    }

    pub(super) async fn check_scheduled_tasks(&self) {
        let now = crate::engine::util::now_secs();
        {
            let tasks = self.tasks.read().await;
            let any_due = tasks.iter().any(|task| {
                task.status == TaskStatus::Scheduled
                    && !task.schedule_missed
                    && task.start_at.is_some_and(|ts| now >= ts)
            });
            if !any_due {
                return;
            }
        }
        let mut has_missed = false;
        let mut tasks = self.tasks.write().await;
        for task in tasks.iter_mut() {
            if task.status != TaskStatus::Scheduled || task.schedule_missed {
                continue;
            }
            let Some(ts) = task.start_at else { continue };
            if now < ts {
                continue;
            }
            if now - ts <= SCHEDULE_GRACE_SECS {
                tracing::info!(
                    "[task:{}] Scheduled task now due, promoting to Waiting (now={}, start_at={}, elapsed={}s)",
                    task.gid,
                    now,
                    ts,
                    now - ts
                );
                task.status = TaskStatus::Waiting;
                task.start_at = None;
            } else {
                tracing::warn!(
                    "[task:{}] Scheduled task missed (now={}, start_at={}, overdue by {}s)",
                    task.gid,
                    now,
                    ts,
                    now - ts
                );
                task.schedule_missed = true;
                has_missed = true;
            }
        }
        drop(tasks);
        if has_missed {
            self.signal_task_list_change();
        }
    }

    pub async fn set_task_schedule(&self, gid: &str, start_at: u64) -> Result<(), String> {
        let now = crate::engine::util::now_secs();
        if start_at <= now {
            return Err("Schedule time must be in the future".to_string());
        }
        tracing::info!(
            "[task:{}] set_task_schedule: start_at={}, now={}, delay={}s",
            gid,
            start_at,
            now,
            start_at.saturating_sub(now)
        );
        {
            let mut tasks = self.tasks.write().await;
            let task = tasks
                .iter_mut()
                .find(|t| t.gid == gid)
                .ok_or_else(|| format!("Task {} not found", gid))?;
            if task.kind == TaskKind::Torrent {
                return Err("Scheduling torrent tasks is not supported".to_string());
            }
            if task.status.is_stopped() {
                return Err(format!("Task {} is already finished", gid));
            }
            task.status = TaskStatus::Scheduled;
            task.start_at = Some(start_at);
            task.schedule_missed = false;
            task.download_speed = 0;
            task.upload_speed = 0;
            pause_seed_clock(task, crate::engine::util::now_ms());
            self.workers.stop(gid);
        }
        self.signal_task_list_change();
        self.reconcile_active_set().await;
        Ok(())
    }

    pub async fn start_task_now(&self, gid: &str) -> Result<(), String> {
        tracing::info!(
            "[task:{}] start_task_now: manually starting scheduled task",
            gid
        );
        {
            let mut tasks = self.tasks.write().await;
            let task = tasks
                .iter_mut()
                .find(|t| t.gid == gid)
                .ok_or_else(|| format!("Task {} not found", gid))?;
            if task.status != TaskStatus::Scheduled {
                return Err(format!("Task {} is not scheduled", gid));
            }
            task.status = TaskStatus::Waiting;
            task.start_at = None;
            task.schedule_missed = false;
        }
        self.signal_task_list_change();
        self.reconcile_active_set().await;
        Ok(())
    }

    pub async fn move_tasks(
        &self,
        gids: &[String],
        target_gid: &str,
        after: bool,
    ) -> Result<(), String> {
        fn reorder_group(status: TaskStatus) -> Option<u8> {
            match status {
                TaskStatus::Active => Some(0),
                TaskStatus::Waiting | TaskStatus::Paused => Some(1),
                TaskStatus::Scheduled => Some(2),
                TaskStatus::Complete | TaskStatus::Error | TaskStatus::Removed => None,
            }
        }
        {
            let mut guard = self.tasks.write().await;
            let move_set: std::collections::HashSet<&str> =
                gids.iter().map(|s| s.as_str()).collect();
            if move_set.is_empty() {
                return Err("no matching tasks to move".to_string());
            }
            let target_task = guard
                .iter()
                .find(|t| t.gid == target_gid && !move_set.contains(t.gid.as_str()))
                .ok_or_else(|| format!("target task {target_gid} not found"))?;
            let target_group = reorder_group(target_task.status)
                .ok_or_else(|| format!("target task {target_gid} cannot be reordered"))?;
            let mut matched = 0usize;
            for t in guard.iter() {
                if move_set.contains(t.gid.as_str()) {
                    if reorder_group(t.status) != Some(target_group) {
                        return Err("cannot reorder tasks across status groups".to_string());
                    }
                    matched += 1;
                }
            }
            if matched != move_set.len() {
                return Err("one or more tasks to move were not found".to_string());
            }
            let mut moved = Vec::new();
            let mut remaining = Vec::new();
            for t in std::mem::take(&mut *guard) {
                if move_set.contains(t.gid.as_str()) {
                    moved.push(t);
                } else {
                    remaining.push(t);
                }
            }
            let insert_at = remaining
                .iter()
                .position(|t| t.gid == target_gid)
                .map(|p| if after { p + 1 } else { p })
                .expect("target task was validated before splitting");
            let mut result = Vec::with_capacity(remaining.len() + moved.len());
            result.extend(remaining.drain(..insert_at));
            result.extend(moved);
            result.extend(remaining);
            *guard = result;
        }
        self.signal_task_list_change();
        self.reconcile_active_set().await;
        Ok(())
    }

    pub async fn change_position(&self, gid: &str, pos: i64, how: &str) -> Result<Value, String> {
        let mut tasks = self.tasks.write().await;
        let waiting: Vec<usize> = tasks
            .iter()
            .enumerate()
            .filter(|(_, t)| t.status == TaskStatus::Waiting || t.status == TaskStatus::Paused)
            .map(|(i, _)| i)
            .collect();

        let current_waiting_pos = waiting
            .iter()
            .position(|&idx| tasks[idx].gid == gid)
            .ok_or_else(|| format!("GID {} not in waiting queue", gid))?;

        let target_waiting_pos = match how {
            "POS_SET" => pos.max(0) as usize,
            "POS_CUR" => (current_waiting_pos as i64).saturating_add(pos).max(0) as usize,
            "POS_END" => {
                if pos >= 0 {
                    waiting.len().saturating_sub(1)
                } else {
                    (waiting.len() as i64 - 1).saturating_add(pos).max(0) as usize
                }
            }
            _ => return Err("Invalid position mode".to_string()),
        };

        let target_waiting_pos = target_waiting_pos.min(waiting.len().saturating_sub(1));

        if current_waiting_pos != target_waiting_pos {
            let task_idx = waiting[current_waiting_pos];
            let task = tasks.remove(task_idx);

            let waiting_after_remove: Vec<usize> = tasks
                .iter()
                .enumerate()
                .filter(|(_, t)| t.status == TaskStatus::Waiting || t.status == TaskStatus::Paused)
                .map(|(i, _)| i)
                .collect();

            let insert_idx = if target_waiting_pos < waiting_after_remove.len() {
                waiting_after_remove[target_waiting_pos]
            } else {
                tasks.len()
            };

            tasks.insert(insert_idx, task);
            self.signal_task_list_change();
        }

        Ok(Value::from(target_waiting_pos))
    }
}

#[cfg(test)]
mod tests;
