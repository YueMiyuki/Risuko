use super::*;

impl TaskManager {
    pub async fn read_tasks<R>(&self, read: impl FnOnce(&[DownloadTask]) -> R) -> R {
        read(&self.tasks.read().await)
    }

    pub async fn read_task<R>(
        &self,
        gid: &str,
        read: impl FnOnce(&DownloadTask) -> R,
    ) -> Option<R> {
        let tasks = self.tasks.read().await;
        self.tasks.find_task(&tasks, gid).map(read)
    }

    pub async fn active_gids(&self) -> HashSet<String> {
        self.read_tasks(|tasks| {
            let active = tasks.iter().filter(|t| t.status == TaskStatus::Active);
            active.map(|t| t.gid.clone()).collect()
        })
        .await
    }

    pub async fn tell_status(&self, gid: &str, keys: &[String]) -> Result<Value, String> {
        self.read_task(gid, |task| task.to_rpc_status(keys))
            .await
            .ok_or_else(|| format!("GID {gid} not found"))
    }

    pub async fn tell_active(&self, keys: &[String]) -> Value {
        let keys = StatusKeys::new(keys);
        self.read_tasks(|tasks| {
            let active = tasks.iter().filter(|t| t.status == TaskStatus::Active);
            active.map(|t| t.status_fields(&keys)).collect()
        })
        .await
    }

    pub async fn tell_waiting(&self, offset: i64, num: usize, keys: &[String]) -> Value {
        let waits = |t: &DownloadTask| matches!(t.status, TaskStatus::Waiting | TaskStatus::Paused);
        self.tell_newest_first(waits, offset, num, keys).await
    }

    pub async fn tell_stopped(&self, offset: i64, num: usize, keys: &[String]) -> Value {
        self.tell_newest_first(|t| t.status.is_stopped(), offset, num, keys)
            .await
    }

    async fn tell_newest_first(
        &self,
        belongs: impl Fn(&DownloadTask) -> bool,
        offset: i64,
        num: usize,
        keys: &[String],
    ) -> Value {
        let keys = StatusKeys::new(keys);
        let num = num.min(10_000);
        self.read_tasks(|tasks| {
            let listed: Vec<&DownloadTask> = tasks.iter().filter(|t| belongs(t)).collect();
            let distance = usize::try_from(offset.unsigned_abs()).unwrap_or(usize::MAX);
            let (start, end) = if offset >= 0 {
                let end = listed.len().saturating_sub(distance);
                (end.saturating_sub(num), end)
            } else {
                let start = listed.len().saturating_sub(distance);
                (start, start.saturating_add(num).min(listed.len()))
            };
            listed[start..end]
                .iter()
                .map(|t| t.status_fields(&keys))
                .collect()
        })
        .await
    }

    pub fn stat_of(&self, tasks: &[DownloadTask]) -> GlobalStat {
        let mut stat = GlobalStat::of(tasks);
        stat.upload_speed = stat.upload_speed.saturating_add(self.slsk.upload_speed());
        stat
    }

    pub async fn global_stat(&self) -> GlobalStat {
        self.read_tasks(|tasks| self.stat_of(tasks)).await
    }

    pub async fn get_global_stat(&self) -> Value {
        self.global_stat().await.to_rpc()
    }

    pub async fn bt_health_snapshot(&self) -> Option<super::torrent::BtHealthSnapshot> {
        let te_guard = self.torrent_engine.read().await;
        te_guard.as_ref().and_then(|te| te.health_snapshot())
    }

    pub async fn kad_health_snapshot(&self) -> KadHealthSnapshot {
        let runtime = self.kad_runtime.read().clone();
        match &runtime {
            KadRuntime::Running(service) => service.health_snapshot().await,
            KadRuntime::Disabled { port } => KadHealthSnapshot::disabled(*port),
            KadRuntime::Failed { port, error } => KadHealthSnapshot {
                enabled: true,
                bound: false,
                state: KadState::Error,
                udp_port: *port,
                node_id: String::new(),
                routing_contacts: 0,
                cached_contacts: 0,
                last_bootstrap_at_ms: None,
                last_lookup_at_ms: None,
                last_lookup_success: None,
                last_error: Some(error.clone()),
            },
        }
    }

    pub fn kad_service(&self) -> Option<Arc<KadService>> {
        self.kad_runtime.read().service()
    }

    pub fn kad_udp_port(&self) -> Option<u16> {
        self.kad_runtime.read().udp_port()
    }

    pub async fn list_active_tracker_urls(&self) -> Vec<String> {
        use std::collections::BTreeSet;
        let tasks = self.tasks.read().await;
        let mut seen: BTreeSet<String> = BTreeSet::new();
        for t in tasks.iter() {
            if !matches!(
                t.status,
                TaskStatus::Active | TaskStatus::Waiting | TaskStatus::Paused
            ) {
                continue;
            }
            for tier in &t.bt_announce_list {
                for url in tier {
                    let trimmed = url.trim();
                    if !trimmed.is_empty() {
                        seen.insert(trimmed.to_string());
                    }
                }
            }
        }
        seen.into_iter().collect()
    }

    pub async fn peers(&self, gid: &str) -> Vec<PeerInfo> {
        let is_running = |task: &DownloadTask| task.status == TaskStatus::Active;
        if self.read_task(gid, is_running).await != Some(true) {
            return Vec::new();
        }
        let running = self.torrent_target(gid).await;
        let peers = running.and_then(|(engine, id)| engine.peers(id));
        peers
            .iter()
            .flat_map(|p| p.iter())
            .map(PeerInfo::from)
            .collect()
    }

    pub async fn get_peers(&self, gid: &str) -> Value {
        serde_json::json!(self.peers(gid).await)
    }

    pub async fn pieces(&self, gid: &str) -> Option<Vec<u8>> {
        if let Some((engine, id)) = self.torrent_target(gid).await {
            return engine.pieces(id).await;
        }
        match self.read_task(gid, DownloadTask::known_files).await? {
            KnownFiles::Resumed(record) => Some(record.pieces),
            _ => None,
        }
    }

    pub async fn set_bt_peer_blocklist(
        &self,
        entries: Vec<String>,
    ) -> Result<risuko_bt::BlocklistApplyResult, String> {
        let Some(engine) = self.torrent_engine.read().await.clone() else {
            return Err("Torrent engine not initialized".to_string());
        };
        engine.set_peer_blocklist(entries).await
    }

    pub async fn get_uris(&self, gid: &str) -> Result<Value, String> {
        self.read_task(gid, |task| {
            if let Some(file) = task.files.first().filter(|f| !f.uris.is_empty()) {
                return serde_json::json!(file.uris);
            }
            let mut links: Vec<_> = task.uris.iter().cloned().map(FileUri::waiting).collect();
            if let Some(first) = links.first_mut() {
                first.status = UriStatus::Used;
            }
            serde_json::json!(links)
        })
        .await
        .ok_or_else(|| format!("GID {gid} not found"))
    }

    pub async fn get_files(&self, gid: &str) -> Result<Value, String> {
        self.read_task(gid, |task| serde_json::json!(task.files))
            .await
            .ok_or_else(|| format!("GID {gid} not found"))
    }

    pub async fn files_for_upload(
        &self,
        gid: &str,
    ) -> Option<(Vec<UploadFileSnapshot>, String, Option<String>)> {
        let tasks = self.tasks.read().await;
        let task = self.tasks.find_task(&tasks, gid)?;
        let kind = task.kind.as_str().to_string();
        let override_sink_id = task
            .options
            .get("upload-sink-id")
            .and_then(|v| v.as_str())
            .map(|s| s.to_string());

        let dir = std::path::Path::new(&task.dir);
        let snapshots = task
            .files
            .iter()
            .filter(|f| f.selected)
            .filter_map(|f| {
                let local = std::path::PathBuf::from(&f.path);
                let rel_path = local
                    .strip_prefix(dir)
                    .map(std::path::PathBuf::from)
                    .unwrap_or_else(|_| {
                        local
                            .file_name()
                            .map(std::path::PathBuf::from)
                            .unwrap_or_default()
                    });
                if rel_path
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
                {
                    tracing::warn!(
                        "Skipping upload entry with parent-directory segment: path={}",
                        f.path
                    );
                    return None;
                }
                let rel = rel_path.to_string_lossy().to_string();
                let rel = if std::path::MAIN_SEPARATOR != '/' {
                    rel.replace(std::path::MAIN_SEPARATOR, "/")
                } else {
                    rel
                };
                if rel.is_empty() {
                    return None;
                }
                let category = local
                    .file_name()
                    .and_then(|s| s.to_str())
                    .and_then(crate::engine::upload::resolve_category);
                Some(UploadFileSnapshot {
                    local_path: local,
                    remote_relative: rel,
                    category,
                })
            })
            .collect();
        Some((snapshots, kind, override_sink_id))
    }

    pub async fn get_servers(&self, gid: &str) -> Result<Value, String> {
        self.read_task(gid, |task| {
            let server = |link: &FileUri| {
                let mirror = task.mirror_progress.iter().find(|m| m.uri == link.uri);
                serde_json::json!({
                    "uri": link.uri,
                    "currentUri": link.uri,
                    "downloadSpeed": mirror.map_or(0, |m| m.speed).to_string(),
                })
            };
            let file = |file: &DownloadFile| {
                serde_json::json!({
                    "index": file.index.to_string(),
                    "servers": file.uris.iter().map(server).collect::<Vec<_>>(),
                })
            };
            task.files.iter().map(file).collect()
        })
        .await
        .ok_or_else(|| format!("GID {gid} not found"))
    }
}

#[cfg(test)]
mod tests;
