use super::*;

impl TaskManager {
    pub async fn tell_status(&self, gid: &str, keys: &[String]) -> Result<Value, String> {
        let mask = crate::engine::task::RpcKeyMask::from_keys(keys);
        self.tell_status_masked(gid, mask).await
    }

    pub async fn tell_status_detail(&self, gid: &str) -> Result<Value, String> {
        let mask = crate::engine::task::RpcKeyMask::without_usenet_articles();
        let tasks = self.tasks.read().await;
        let task = self
            .tasks
            .find_task(&tasks, gid)
            .ok_or_else(|| format!("GID {} not found", gid))?;
        let mut value = task.to_rpc_status_masked(mask);
        if let Value::Object(ref mut map) = value {
            if task.kind == TaskKind::Torrent {
                map.insert(
                    "btFilesInitialized".into(),
                    Value::Bool(task.has_initialized_bt_files()),
                );
                map.insert(
                    "seedInPlace".into(),
                    Value::Bool(seeds_in_place(&task.options)),
                );
            }
            if task.completed_before_remove {
                map.insert("completedBeforeRemove".into(), Value::Bool(true));
            }
        }
        Ok(value)
    }

    async fn tell_status_masked(
        &self,
        gid: &str,
        mask: crate::engine::task::RpcKeyMask,
    ) -> Result<Value, String> {
        let tasks = self.tasks.read().await;
        self.tasks
            .find_task(&tasks, gid)
            .map(|t| t.to_rpc_status_masked(mask))
            .ok_or_else(|| format!("GID {} not found", gid))
    }

    pub async fn tell_statuses(&self, gids: &[String], keys: &[String]) -> Value {
        if gids.is_empty() {
            return Value::Array(Vec::new());
        }
        let mask = crate::engine::task::RpcKeyMask::from_keys(keys);
        let tasks = self.tasks.read().await;
        if self.tasks.has_duplicates(&tasks) {
            let wanted: HashSet<&str> = gids.iter().map(String::as_str).collect();
            return Value::Array(
                tasks
                    .iter()
                    .filter(|t| wanted.contains(t.gid.as_str()))
                    .map(|t| t.to_rpc_status_masked(mask))
                    .collect(),
            );
        }
        let mut indices: Vec<usize> = gids
            .iter()
            .filter_map(|gid| self.tasks.find_index(&tasks, gid))
            .collect();
        indices.sort_unstable();
        indices.dedup();
        Value::Array(
            indices
                .into_iter()
                .map(|idx| tasks[idx].to_rpc_status_masked(mask))
                .collect(),
        )
    }

    pub async fn tell_active(&self, keys: &[String]) -> Value {
        let mask = crate::engine::task::RpcKeyMask::from_keys(keys);
        let tasks = self.tasks.read().await;
        let active: Vec<Value> = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Active)
            .map(|t| t.to_rpc_status_masked(mask))
            .collect();
        Value::Array(active)
    }

    pub async fn tell_waiting(&self, offset: i64, num: usize, keys: &[String]) -> Value {
        let tasks = self.tasks.read().await;
        let waiting: Vec<&DownloadTask> = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Waiting || t.status == TaskStatus::Paused)
            .collect();
        let num = num.min(10_000);
        Value::Array(Self::paginate_newest_first(&waiting, offset, num, keys))
    }

    pub async fn tell_stopped(&self, offset: i64, num: usize, keys: &[String]) -> Value {
        let tasks = self.tasks.read().await;
        let stopped: Vec<&DownloadTask> = tasks.iter().filter(|t| t.status.is_stopped()).collect();
        let num = num.min(10_000);
        Value::Array(Self::paginate_newest_first(&stopped, offset, num, keys))
    }

    pub async fn tell_scheduled(&self, offset: i64, num: usize, keys: &[String]) -> Value {
        let tasks = self.tasks.read().await;
        let scheduled: Vec<&DownloadTask> = tasks
            .iter()
            .filter(|t| t.status == TaskStatus::Scheduled)
            .collect();
        let num = num.min(10_000);
        Value::Array(Self::paginate_newest_first(&scheduled, offset, num, keys))
    }

    fn paginate_newest_first(
        items: &[&DownloadTask],
        offset: i64,
        num: usize,
        keys: &[String],
    ) -> Vec<Value> {
        let mask = crate::engine::task::RpcKeyMask::from_keys(keys);
        let len = items.len();
        let (start, end) = if offset >= 0 {
            let end = len.saturating_sub(offset as usize);
            let start = end.saturating_sub(num);
            (start, end)
        } else {
            let back = usize::try_from(offset.unsigned_abs()).unwrap_or(usize::MAX);
            let start = len.saturating_sub(back);
            let end = start.saturating_add(num).min(len);
            (start, end)
        };
        items[start..end]
            .iter()
            .map(|t| t.to_rpc_status_masked(mask))
            .collect()
    }

    pub async fn get_global_stat(&self) -> Value {
        let now = crate::engine::util::now_secs();
        let tasks = self.tasks.read().await;
        let mut num_active = 0u64;
        let mut num_waiting = 0u64;
        let mut num_stopped = 0u64;
        let mut num_completed = 0u64;
        let mut num_scheduled = 0u64;
        let mut num_missed = 0u64;
        let mut num_paused = 0u64;
        let mut dl_speed = 0u64;
        let mut ul_speed = 0u64;

        for task in tasks.iter() {
            match task.status {
                TaskStatus::Active => {
                    num_active += 1;
                    dl_speed += task.download_speed;
                    ul_speed += task.upload_speed;
                }
                TaskStatus::Waiting => num_waiting += 1,
                TaskStatus::Paused => {
                    num_waiting += 1;
                    num_paused += 1;
                }
                TaskStatus::Scheduled => {
                    num_waiting += 1;
                    num_scheduled += 1;
                    let overdue = task
                        .start_at
                        .is_some_and(|ts| now.saturating_sub(ts) > SCHEDULE_GRACE_SECS);
                    num_missed += u64::from(task.schedule_missed || overdue);
                }
                TaskStatus::Complete => {
                    num_stopped += 1;
                    num_completed += 1;
                }
                _ => num_stopped += 1,
            }
        }

        ul_speed = ul_speed.saturating_add(self.slsk.upload_speed());

        serde_json::json!({
            "numActive": num_active.to_string(),
            "numWaiting": num_waiting.to_string(),
            "numStopped": num_stopped.to_string(),
            "numStoppedTotal": num_stopped.to_string(),
            "numCompleted": num_completed.to_string(),
            "numStoppedError": (num_stopped - num_completed).to_string(),
            "numScheduled": num_scheduled.to_string(),
            "numScheduleMissed": num_missed.to_string(),
            "numPaused": num_paused.to_string(),
            "downloadSpeed": dl_speed.to_string(),
            "uploadSpeed": ul_speed.to_string(),
        })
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

    pub async fn get_peers(&self, gid: &str) -> Value {
        let tasks = self.tasks.read().await;
        if let Some(task) = self.tasks.find_task(&tasks, gid) {
            let peers: Vec<Value> = task
                .peers
                .iter()
                .filter_map(|p| match serde_json::to_value(p) {
                    Ok(mut v) => {
                        if let Some(obj) = v.as_object_mut() {
                            obj.insert(
                                "bitfield".into(),
                                Value::String(hex::encode(p.raw_bitfield.as_ref())),
                            );
                        }
                        Some(v)
                    }
                    Err(e) => {
                        tracing::warn!("[task:{}] failed to serialize peer entry: {e}", gid);
                        None
                    }
                })
                .collect();
            Value::Array(peers)
        } else {
            Value::Array(Vec::new())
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
        let tasks = self.tasks.read().await;
        let task = self
            .tasks
            .find_task(&tasks, gid)
            .ok_or_else(|| format!("GID {} not found", gid))?;
        let uris: Vec<Value> = match task.files.first().filter(|f| !f.uris.is_empty()) {
            Some(file) => file
                .uris
                .iter()
                .map(|u| {
                    serde_json::json!({
                        "uri": u.uri,
                        "status": u.status,
                    })
                })
                .collect(),
            None => task
                .uris
                .iter()
                .enumerate()
                .map(|(i, u)| {
                    serde_json::json!({
                        "uri": u,
                        "status": if i == 0 { "used" } else { "waiting" },
                    })
                })
                .collect(),
        };
        Ok(Value::Array(uris))
    }

    pub async fn get_files(&self, gid: &str) -> Result<Value, String> {
        let tasks = self.tasks.read().await;
        let task = self
            .tasks
            .find_task(&tasks, gid)
            .ok_or_else(|| format!("GID {} not found", gid))?;
        let files: Vec<Value> = task
            .files
            .iter()
            .filter_map(|f| match serde_json::to_value(f) {
                Ok(v) => Some(v),
                Err(e) => {
                    tracing::warn!("[task:{}] failed to serialize file entry: {e}", gid);
                    None
                }
            })
            .collect();
        Ok(Value::Array(files))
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
            .filter(|f| f.selected != "false")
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
        let tasks = self.tasks.read().await;
        let task = tasks
            .iter()
            .find(|t| t.gid == gid)
            .ok_or_else(|| format!("GID {} not found", gid))?;
        let servers: Vec<Value> = task
            .files
            .iter()
            .map(|f| {
                let svrs: Vec<Value> = f
                    .uris
                    .iter()
                    .map(|u| {
                        let speed = task
                            .mirror_progress
                            .iter()
                            .find(|m| m.uri == u.uri)
                            .map(|m| m.speed)
                            .unwrap_or(0);
                        serde_json::json!({
                            "uri": u.uri,
                            "currentUri": u.uri,
                            "downloadSpeed": speed.to_string(),
                        })
                    })
                    .collect();
                serde_json::json!({
                    "index": f.index,
                    "servers": svrs,
                })
            })
            .collect();
        Ok(Value::Array(servers))
    }
}

#[cfg(test)]
mod tests;
