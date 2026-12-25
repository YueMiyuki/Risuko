use super::*;

impl TaskManager {
    pub(super) async fn check_scheduled_tasks(&self) {
        let now = crate::engine::util::now_secs();
        let is_due = |task: &DownloadTask| {
            task.status == TaskStatus::Scheduled
                && !task.schedule_missed
                && task.start_at.is_some_and(|ts| now >= ts)
        };
        if !self.tasks.read().await.iter().any(is_due) {
            return;
        }
        let mut has_missed = false;
        let mut tasks = self.tasks.write().await;
        for task in tasks.iter_mut().filter(|task| is_due(task)) {
            let late = now.saturating_sub(task.start_at.unwrap_or(now));
            if late <= SCHEDULE_GRACE_SECS {
                tracing::info!(
                    "[task:{}] Scheduled task now due, {late}s after its time",
                    task.gid
                );
                task.status = TaskStatus::Waiting;
                task.start_at = None;
            } else {
                tracing::warn!(
                    "[task:{}] Scheduled task missed, overdue by {late}s",
                    task.gid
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
            "[task:{gid}] set_task_schedule: start_at={start_at}, delay={}s",
            start_at - now
        );
        {
            let mut tasks = self.tasks.write().await;
            let task = tasks
                .iter_mut()
                .find(|t| t.gid == gid)
                .ok_or_else(|| format!("Task {gid} not found"))?;
            if task.kind == TaskKind::Torrent {
                return Err("Scheduling torrent tasks is not supported".to_string());
            }
            if task.status.is_stopped() {
                return Err(format!("Task {gid} is already finished"));
            }
            task.halt(TaskStatus::Scheduled, crate::engine::util::now_ms());
            task.start_at = Some(start_at);
            task.schedule_missed = false;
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
}

#[cfg(test)]
mod tests;
