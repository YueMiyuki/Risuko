use super::*;

mod resolver;

pub(super) use resolver::Resolver;

async fn replay_magnet_trackers(
    engine: &TorrentEngine,
    tasks: &Arc<RevLock>,
    gid: &str,
    torrent_id: usize,
) {
    let tracker_urls = {
        let guard = tasks.read().await;
        guard
            .iter()
            .find(|task| task.gid == gid)
            .map(|task| unique_tracker_urls(&task.bt_announce_list))
            .unwrap_or_default()
    };
    if let Some(announced) = engine.private_tracker_tiers(torrent_id) {
        if !tracker_urls.is_empty() {
            tracing::warn!(
                "[task:{gid}] Private torrent: not replaying {} added trackers",
                tracker_urls.len()
            );
        }
        let mut guard = tasks.write().await;
        if let Some(task) = guard.iter_mut().find(|task| task.gid == gid) {
            task.options.insert(
                "bt-tracker".into(),
                Value::String(unique_tracker_urls(&announced).join("\n")),
            );
            task.bt_announce_list = announced;
        }
    } else if !tracker_urls.is_empty() {
        if let Err(e) = engine.add_trackers(torrent_id, tracker_urls).await {
            tracing::warn!("[task:{gid}] Failed to replay persisted magnet trackers: {e}");
        }
    }
}

pub(super) fn unique_tracker_urls(tiers: &[Vec<String>]) -> Vec<String> {
    let mut seen = HashSet::new();
    tiers
        .iter()
        .flatten()
        .filter(|url| seen.insert(url.as_str()))
        .cloned()
        .collect()
}

fn magnet_retry_delay(attempt: u32) -> Duration {
    let secs = MAGNET_METADATA_RETRY_DELAY_SECS
        .saturating_mul(1u64 << attempt.min(16))
        .min(MAGNET_METADATA_RETRY_MAX_DELAY_SECS);
    Duration::from_secs(secs)
}

fn is_live_magnet(task: &DownloadTask, gid: &str, uri: &str) -> bool {
    task.gid == gid
        && task.kind == TaskKind::Torrent
        && task.status == TaskStatus::Active
        && task.uris.iter().any(|u| u == uri)
}

fn magnet_for_torrent(task: &DownloadTask) -> Option<String> {
    const QUERY_SAFE: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
        .remove(b'-')
        .remove(b'.')
        .remove(b'_')
        .remove(b'~');
    const MAX_TRACKERS: usize = 20;
    fn is_hex(hash: &str, len: usize) -> bool {
        hash.len() == len && hash.bytes().all(|b| b.is_ascii_hexdigit())
    }
    let topic = if task.meta_version.as_deref() == Some("v2") {
        let v2 = task.info_hash_v2.as_deref().filter(|h| is_hex(h, 64))?;
        format!("urn:btmh:1220{}", v2.to_ascii_lowercase())
    } else {
        let v1 = task.info_hash.as_deref().filter(|h| is_hex(h, 40))?;
        format!("urn:btih:{}", v1.to_ascii_lowercase())
    };
    let mut magnet = format!("magnet:?xt={topic}");
    if let Some(name) = task.bt_name.as_deref().filter(|n| !n.is_empty()) {
        magnet.push_str("&dn=");
        magnet.extend(percent_encoding::utf8_percent_encode(name, QUERY_SAFE));
    }
    let mut seen = HashSet::new();
    for tracker in task.bt_announce_list.iter().flatten().map(|t| t.trim()) {
        if seen.len() == MAX_TRACKERS {
            break;
        }
        if tracker.is_empty() || !seen.insert(tracker) {
            continue;
        }
        magnet.push_str("&tr=");
        magnet.extend(percent_encoding::utf8_percent_encode(tracker, QUERY_SAFE));
    }
    Some(magnet)
}

fn is_retryable_magnet_resolution_error(err: &str) -> bool {
    let lower = err.to_ascii_lowercase();
    !err.contains(PATH_CONFLICT)
        && (lower.contains("failed to fetch metadata")
            || lower.contains("timed out")
            || lower.contains("timeout")
            || lower.contains("no peers")
            || lower.contains("no seeds"))
}

impl TaskManager {
    pub async fn add_magnet_task(
        &self,
        magnet_uri: &str,
        mut options: Map<String, Value>,
    ) -> Result<String, String> {
        let _p2p_reload_guard = self.p2p_reload_lock.lock().await;
        let inspected = torrent::inspect_magnet(magnet_uri);
        if let Ok(info) = &inspected {
            self.refuse_paused_copy(&info.info_hash).await?;
        }
        let filename_hint = options
            .get("out")
            .and_then(Value::as_str)
            .filter(|out| !out.is_empty())
            .unwrap_or("download.magnet")
            .to_string();
        let (mut task, _) = self
            .prepare_torrent_task(&mut options, &filename_hint)
            .await;
        task.uris = vec![magnet_uri.to_string()];
        match inspected {
            Ok(info) => {
                task.info_hash = Some(info.info_hash);
                task.info_hash_v2 = info.info_hash_v2;
                task.bt_name = info.display_name;
                task.status = if task_requests_pause(&options) {
                    TaskStatus::Paused
                } else {
                    TaskStatus::Active
                };
            }
            Err(e) => mark_failed(&mut task, e),
        }
        let needs_lookup = task.status == TaskStatus::Active;
        let gid = self.publish_torrent_task(task).await;
        if needs_lookup {
            self.spawn_magnet_metadata_resolver(gid.clone(), magnet_uri.to_string())
                .await;
        }
        Ok(gid)
    }

    pub async fn resolve_magnet_metadata(
        &self,
        magnet_uri: &str,
        options: Map<String, Value>,
        timeout_secs: u64,
    ) -> Result<torrent::TorrentContent, String> {
        let (engine, merged, generation) = {
            let _p2p_reload_guard = self.p2p_reload_lock.lock().await;
            let merged = self.options.read().await.merge_task_options(&options);
            let Some(engine) = self.torrent_engine.read().await.clone() else {
                return Err("Torrent engine not available".to_string());
            };
            let generation = engine.magnet_route_generation().await;
            (engine, merged, generation)
        };
        engine
            .resolve_magnet_at_generation(magnet_uri, &merged, timeout_secs, generation)
            .await
    }

    pub(super) async fn ensure_active_magnet_resolvers(&self) {
        let _p2p_reload_guard = self.p2p_reload_lock.lock().await;
        self.ensure_active_magnet_resolvers_unlocked().await;
    }

    pub(super) async fn ensure_active_magnet_resolvers_unlocked(&self) {
        let jobs = {
            // Same lock order as remove() (torrent_ids -> pending_magnets -> tasks) to avoid deadlock
            let torrent_ids = self.torrent_ids.read().await;
            let pending = self.pending_magnets.read().await;
            let tasks = self.tasks.read().await;
            let updating = self.updating_tasks.lock();

            tasks
                .iter()
                .filter(|task| {
                    task.kind == TaskKind::Torrent
                        && task.status == TaskStatus::Active
                        && !torrent_ids.contains_key(&task.gid)
                        && !pending.contains_key(&task.gid)
                        && !updating.contains(&task.gid)
                })
                .filter_map(|task| {
                    let uri = task
                        .uris
                        .iter()
                        .find(|uri| torrent::is_magnet_uri(uri))?
                        .clone();
                    Some((task.gid.clone(), uri))
                })
                .collect::<Vec<_>>()
        };

        for (gid, uri) in jobs {
            self.spawn_magnet_metadata_resolver(gid, uri).await;
        }

        self.restore_saved_torrent_files().await;
    }

    pub(super) async fn retry_pending_magnets<'a>(&self, gids: impl IntoIterator<Item = &'a str>) {
        let pending = self.pending_magnets.read().await;
        for resolver in gids.into_iter().filter_map(|gid| pending.get(gid)) {
            resolver.retry.notify_one();
        }
    }

    pub(super) async fn removed_torrent_magnet(&self, gid: &str) -> Result<Option<String>, String> {
        let (has_magnet, info_hash, rebuilt) = {
            let tasks = self.tasks.read().await;
            let task = tasks
                .iter()
                .find(|t| t.gid == gid)
                .ok_or_else(|| format!("Task {gid} not found"))?;
            let info_hash = task.info_hash.clone().filter(|h| !h.is_empty());
            if let Some(hash) = info_hash.as_deref() {
                let duplicate = tasks.iter().any(|t| {
                    t.gid != gid
                        && t.status != TaskStatus::Removed
                        && t.info_hash
                            .as_deref()
                            .is_some_and(|other| other.eq_ignore_ascii_case(hash))
                });
                if duplicate {
                    return Err(format!(
                        "Task {gid} cannot be restarted: the same torrent is already in the list"
                    ));
                }
            }
            (
                task.uris.iter().any(|uri| torrent::is_magnet_uri(uri)),
                info_hash,
                magnet_for_torrent(task),
            )
        };
        if has_magnet {
            return Ok(None);
        }
        if let Some(path) = info_hash
            .as_deref()
            .and_then(|h| self.saved_torrent_path(h))
        {
            if tokio::fs::try_exists(&path).await.unwrap_or(false) {
                return Ok(None);
            }
        }
        rebuilt.map(Some).ok_or_else(|| {
            format!(
                "Task {gid} cannot be restarted: its torrent data is gone; add the torrent again"
            )
        })
    }
}

#[cfg(test)]
mod tests;
