use super::*;
use futures_util::future::join_all;

impl TaskManager {
    pub async fn pause(&self, gid: &str) -> Result<(), String> {
        let _turn = self.torrent_turns.lock(gid).await;
        let result = {
            let mut tasks = self.tasks.write().await;
            match tasks.iter_mut().find(|t| t.gid == gid && t.can_pause()) {
                Some(task) => {
                    tracing::info!("[task:{gid}] Paused (was {:?})", task.status);
                    self.pause_task(task, crate::engine::util::now_ms());
                    Ok(())
                }
                None => Err(format!("Task {gid} not found or not active")),
            }
        };
        if let Some((te, tid)) = self.torrent_target(gid).await {
            te.pause(tid).await.ok();
        }
        result
    }

    pub async fn pause_all(&self) {
        let mut torrents = Vec::new();
        {
            let mut tasks = self.tasks.write().await;
            let now = crate::engine::util::now_ms();
            for task in tasks.iter_mut().filter(|t| t.can_pause()) {
                if task.kind == TaskKind::Torrent {
                    torrents.push(task.gid.clone());
                }
                self.pause_task(task, now);
            }
        }
        join_all(torrents.iter().map(|gid| self.stop_paused_torrent(gid))).await;
    }

    // Leaves a torrent alone that was resumed meanwhile
    async fn stop_paused_torrent(&self, gid: &str) {
        let _turn = self.torrent_turns.lock(gid).await;
        let status = self.read_task(gid, |task| task.status).await;
        if status != Some(TaskStatus::Paused) {
            return;
        }
        if let Some((te, tid)) = self.torrent_target(gid).await {
            te.pause(tid).await.ok();
        }
    }

    fn pause_task(&self, task: &mut DownloadTask, now_ms: u64) {
        task.halt(TaskStatus::Paused, now_ms);
        self.workers.stop(&task.gid);
        self.events.send(EngineEvent::DownloadPause {
            gid: task.gid.clone(),
        });
    }
}
