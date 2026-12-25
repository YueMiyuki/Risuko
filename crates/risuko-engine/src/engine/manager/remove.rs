use super::*;

impl TaskManager {
    pub async fn remove(&self, gid: &str) -> Result<(), String> {
        tracing::info!("[task:{gid}] Removing");
        let _turn = self.task_locks.lock(gid).await;
        let (kind, worker) = {
            let mut tasks = self.tasks.write().await;
            let task = tasks
                .iter_mut()
                .find(|t| t.gid == gid)
                .ok_or_else(|| format!("Task {gid} not found"))?;
            if task.status == TaskStatus::Complete {
                task.completed_before_remove = true;
            }
            task.halt(TaskStatus::Removed, crate::engine::util::now_ms());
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
            self.remove_leftovers(&HashSet::from([gid.to_string()]))
                .await;
        } else {
            tracing::warn!("[task:{gid}] worker still running; keeping its partial file");
        }
        self.signal_task_list_change();
        self.events.send(EngineEvent::DownloadStop {
            gid: gid.to_string(),
        });
        Ok(())
    }
}

#[cfg(test)]
mod tests;
