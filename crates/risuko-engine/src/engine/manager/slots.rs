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
            // Hashing the gid comes late, a long queue passes here for every task that ends
            if task.status != TaskStatus::Waiting
                || (holds_slot && free_slots == 0)
                || !task.can_be_started()
                || busy.contains(&task.gid)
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
                && (free_slots > 0 || !task.holds_download_slot())
                && task.can_be_started()
                && !busy.contains(&task.gid)
        })
    }

    fn busy_gids(&self, tasks: &[DownloadTask], max_concurrent: usize) -> (HashSet<String>, usize) {
        let mut busy = self.workers.gids();
        let is_seeder =
            |task: &&DownloadTask| !task.holds_download_slot() && busy.contains(&task.gid);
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
        task.halt(TaskStatus::Waiting, crate::engine::util::now_ms());
        self.workers.stop(gid);
        self.events.send(EngineEvent::DownloadPause {
            gid: gid.to_string(),
        });
    }
}
