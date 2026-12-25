use super::*;
use futures_util::future::join_all;

impl TaskManager {
    pub async fn pause(&self, gid: &str) -> Result<(), String> {
        let _switch = self.torrent_switch.lock().await;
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
        let _switch = self.torrent_switch.lock().await;
        let mut torrents = HashSet::new();
        {
            let mut tasks = self.tasks.write().await;
            let now = crate::engine::util::now_ms();
            for task in tasks.iter_mut().filter(|t| t.can_pause()) {
                if task.kind == TaskKind::Torrent {
                    torrents.insert(task.gid.clone());
                }
                self.pause_task(task, now);
            }
        }
        self.pause_torrents(&torrents).await;
    }

    fn pause_task(&self, task: &mut DownloadTask, now_ms: u64) {
        task.halt(TaskStatus::Paused, now_ms);
        self.workers.stop(&task.gid);
        self.events.send(EngineEvent::DownloadPause {
            gid: task.gid.clone(),
        });
    }

    pub(super) async fn pause_torrents(&self, gids: &HashSet<String>) {
        if let Some((te, tids)) = self.torrent_targets(gids).await {
            join_all(tids.into_iter().map(|tid| {
                let te = te.clone();
                async move {
                    te.pause(tid).await.ok();
                }
            }))
            .await;
        }
    }

    pub(super) async fn unpause_torrents(&self, gids: &HashSet<String>) {
        if let Some((te, tids)) = self.torrent_targets(gids).await {
            join_all(tids.into_iter().map(|tid| {
                let te = te.clone();
                async move {
                    te.unpause(tid).await.ok();
                }
            }))
            .await;
        }
    }
}
