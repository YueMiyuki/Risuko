use super::*;

impl TaskManager {
    pub async fn update_progress(&self) {
        self.enforce_result_cap().await;

        let needs_sync = {
            let tasks = self.tasks.read().await;
            let has_work = tasks.iter().any(|t| {
                matches!(
                    t.status,
                    TaskStatus::Active | TaskStatus::Waiting | TaskStatus::Scheduled
                )
            });
            if !has_work {
                return;
            }
            tasks
                .iter()
                .any(|t| t.status == TaskStatus::Active || t.seeding_since > 0)
        };

        if needs_sync {
            let (seed_goal, creates_subfolder) = {
                let options = self.options.read().await;
                (
                    options.seed_goal(),
                    options.get_bool("bt-create-subfolder").unwrap_or(true),
                )
            };
            let torrents = self.sync_workers(seed_goal).await;
            self.sync_torrents(torrents, seed_goal, creates_subfolder)
                .await;
        }
        self.ensure_active_magnet_resolvers().await;
        self.check_scheduled_tasks().await;
        self.reconcile_active_set().await;
    }

    // Copies what the workers count into their tasks and names the running torrents
    async fn sync_workers(&self, seed_goal: SeedGoal) -> Vec<String> {
        let mut tasks = self.tasks.write().await;
        let mut torrents = Vec::new();
        let now = crate::engine::util::now_ms();
        for task in tasks.iter_mut() {
            checkpoint_seed_clock(task, now);
            if task.status != TaskStatus::Active {
                continue;
            }
            if task.kind == TaskKind::Torrent {
                torrents.push(task.gid.clone());
                continue;
            }
            self.workers.show(task);
            if finish_seeding_if_due(task, seed_goal, &self.events) {
                self.workers.stop(&task.gid);
            }
        }
        torrents
    }

    pub(crate) fn has_unsaved_session(&self) -> bool {
        self.saved_rev.load(Ordering::Relaxed) != self.tasks.rev()
    }

    pub(crate) async fn has_progress_work(&self) -> bool {
        let tasks = self.tasks.read().await;
        let mut stopped = 0usize;
        for t in tasks.iter() {
            if matches!(t.status, TaskStatus::Active | TaskStatus::Waiting)
                || (t.status == TaskStatus::Scheduled && !t.schedule_missed)
            {
                return true;
            }
            if t.status.is_stopped() {
                stopped += 1;
                if stopped > Self::MAX_STOPPED_RESULTS {
                    return true;
                }
            }
        }
        false
    }

    pub(crate) async fn wait_for_save_request(&self) {
        self.save_requested.notified().await;
    }
}

#[cfg(test)]
mod tests;
