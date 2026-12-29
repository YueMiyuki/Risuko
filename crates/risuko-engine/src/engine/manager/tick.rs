use super::*;

pub(crate) const TICK: Duration = Duration::from_secs(1);
const SCHEDULE_TICK: Duration = Duration::from_secs(30);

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
            let seed_goal = self.options.read().await.seed_goal();
            let torrents = self.sync_workers(seed_goal).await;
            self.sync_torrents(torrents, seed_goal).await;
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
            let had_size = task.total_length > 0;
            self.workers.show(task);
            if !had_size && task.total_length > 0 {
                self.request_save();
            }
            if finish_seeding_if_due(task, seed_goal, &self.events) {
                self.workers.stop(&task.gid);
            }
        }
        torrents
    }

    pub(crate) fn has_unsaved_session(&self) -> bool {
        self.saved_rev.load(Ordering::Relaxed) != self.tasks.rev()
    }

    // How long the next look at the tasks can wait, None while none needs looking after
    pub(crate) async fn next_tick(&self) -> Option<Duration> {
        let tasks = self.tasks.read().await;
        let mut stopped = 0usize;
        let mut due: Option<u64> = None;
        for task in tasks.iter() {
            match task.status {
                TaskStatus::Active | TaskStatus::Waiting => return Some(TICK),
                TaskStatus::Scheduled if !task.schedule_missed => {
                    due = [due, task.start_at].into_iter().flatten().min();
                }
                status if status.is_stopped() => stopped += 1,
                _ => {}
            }
        }
        if stopped > Self::MAX_STOPPED_RESULTS {
            return Some(TICK);
        }
        // The clock can be set, and time does not pass here while the computer sleeps
        let wait = due?.saturating_sub(crate::engine::util::now_secs());
        Some(Duration::from_secs(wait).clamp(TICK, SCHEDULE_TICK))
    }

    pub(crate) async fn wait_for_save_request(&self) {
        self.save_requested.notified().await;
    }
}

#[cfg(test)]
mod tests;
