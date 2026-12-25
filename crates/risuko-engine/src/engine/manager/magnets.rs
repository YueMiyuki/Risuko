use super::*;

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

async fn wait_out_magnet_backoff(
    delay: Duration,
    tasks: &RevLock,
    gid: &str,
    magnet_uri: &str,
    retry: &risuko_util::sync::Mutex<HashSet<String>>,
    route_generation: &AtomicU64,
    expected_generation: u64,
) -> bool {
    let deadline = tokio::time::Instant::now() + delay;
    while tokio::time::Instant::now() < deadline {
        tokio::time::sleep(Duration::from_secs(5)).await;
        if retry.lock().remove(gid) {
            return true;
        }
        if route_generation.load(Ordering::Acquire) != expected_generation
            || !tasks
                .read()
                .await
                .iter()
                .any(|task| is_live_magnet(task, gid, magnet_uri))
        {
            break;
        }
    }
    false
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
        let gid = generate_gid();
        let out = options
            .get("out")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let filename_hint = if out.is_empty() {
            "download.magnet".to_string()
        } else {
            out.clone()
        };

        let (dir, tag) = self
            .resolve_routing_for_task(&options, &filename_hint)
            .await;
        options.insert("dir".into(), Value::String(dir.clone()));
        normalize_seed_limits(&mut options, None);
        let merged = self.options.read().await.merge_task_options(&options);
        let create_subfolder = merged
            .get("bt-create-subfolder")
            .and_then(json_bool)
            .unwrap_or(true);
        options.insert("bt-create-subfolder".into(), Value::Bool(create_subfolder));

        let mut task = DownloadTask::new_torrent(gid.clone(), dir.clone(), tag, options.clone());
        task.uris = vec![magnet_uri.to_string()];

        let should_spawn_resolver = match torrent::inspect_magnet(magnet_uri) {
            Ok(info) => {
                task.info_hash = Some(info.info_hash);
                task.info_hash_v2 = info.info_hash_v2;
                task.bt_name = info.display_name;
                task.status = if task_requests_pause(&options) {
                    TaskStatus::Paused
                } else {
                    TaskStatus::Active
                };
                true
            }
            Err(e) => {
                task.status = TaskStatus::Error;
                task.error_code = Some(classify_error(&e, "torrent").to_string());
                task.error_message = Some(e);
                false
            }
        };

        let should_start_resolver = should_spawn_resolver && task.status == TaskStatus::Active;
        let failed = task.status == TaskStatus::Error;
        self.tasks.write().await.push(task);
        self.request_save();
        self.signal_task_list_change();
        if should_start_resolver {
            self.spawn_magnet_metadata_resolver(gid.clone(), magnet_uri.to_string())
                .await;
        }
        if !failed {
            self.send_download_start(&gid);
        }

        Ok(gid)
    }

    pub async fn resolve_magnet_metadata(
        &self,
        magnet_uri: &str,
        options: Map<String, Value>,
        timeout_secs: u64,
    ) -> Result<Vec<torrent::TorrentFileInfo>, String> {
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

    pub(super) async fn spawn_magnet_metadata_resolver(&self, gid: String, magnet_uri: String) {
        let resolver = CancellationToken::new();
        match self.pending_magnets.write().await.entry(gid.clone()) {
            Entry::Occupied(_) => return,
            Entry::Vacant(slot) => {
                slot.insert(resolver.clone());
            }
        }
        self.retry_magnets.lock().remove(&gid);

        let pending = self.pending_magnets.clone();
        let retry_magnets = self.retry_magnets.clone();
        let tasks = self.tasks.clone();
        let options = self.options.clone();
        let torrent_ids = self.torrent_ids.clone();
        let torrent_engine = self.torrent_engine.clone();
        let stamp_attempts = self.stamp_attempts.clone();
        let events = self.events.clone();
        let config_dir = self.config_dir.clone();
        let mut paths = self.new_torrent_paths(&gid);
        let p2p_route_generation = self.p2p_route_generation.clone();
        let expected_route_generation =
            p2p_route_generation.load(std::sync::atomic::Ordering::Acquire);
        let expected_engine_generation = match torrent_engine.read().await.clone() {
            Some(engine) => Some(engine.magnet_route_generation().await),
            None => None,
        };

        tokio::spawn(async move {
            let current_start = async || {
                let tasks = tasks.read().await;
                let task = tasks
                    .iter()
                    .find(|task| is_live_magnet(task, &gid, &magnet_uri))?;
                Some(TorrentStart::of(task, &*options.read().await))
            };
            let mut failed_attempts: u32 = 0;
            loop {
                if resolver.is_cancelled()
                    || p2p_route_generation.load(Ordering::Acquire) != expected_route_generation
                {
                    break;
                }

                let Some(start) = current_start().await else {
                    break;
                };

                let engine = torrent_engine.read().await.clone();
                let Some(engine) = engine else {
                    let mut guard = tasks.write().await;
                    if let Some(task) = guard
                        .iter_mut()
                        .find(|task| is_live_magnet(task, &gid, &magnet_uri))
                    {
                        task.status = TaskStatus::Error;
                        task.error_code = Some(
                            crate::engine::error_code::ErrorCode::ENGINE_NOT_RUNNING.to_string(),
                        );
                        task.error_message = Some("Torrent engine not available".to_string());
                        events.send(EngineEvent::DownloadError { gid: gid.clone() });
                    }
                    break;
                };

                if p2p_route_generation.load(Ordering::Acquire) != expected_route_generation {
                    break;
                }

                let found = match expected_engine_generation {
                    Some(engine_generation) => tokio::select! {
                        biased;
                        () = resolver.cancelled() => break,
                        found = engine.find_magnet(
                            &magnet_uri,
                            &start.options,
                            MAGNET_METADATA_ATTEMPT_TIMEOUT_SECS,
                            engine_generation,
                        ) => found,
                    },
                    None => Err("Torrent engine route unavailable".to_string()),
                };
                let result = match found {
                    Ok(found) => {
                        let meta_bytes = found.bytes().to_vec();
                        paths.hold().await;
                        let Some(start) = current_start().await else {
                            break;
                        };
                        paths.checks_files = start.checks_paths;
                        engine
                            .add_found_magnet(
                                &magnet_uri,
                                &start.options,
                                found,
                                start.known_files,
                                start.initial_owned_files,
                                Some(&mut paths),
                            )
                            .await
                            .map(|handle| (handle, meta_bytes, start.options))
                    }
                    Err(e) => Err(e),
                };

                match result {
                    Ok((handle, meta_bytes, used_options)) => {
                        let discard = async || {
                            if !handle.already_managed {
                                engine.remove(handle.id, false).await.ok();
                            }
                        };
                        if p2p_route_generation.load(Ordering::Acquire) != expected_route_generation
                        {
                            discard().await;
                            break;
                        }

                        if handle.already_managed
                            && owner_of_torrent(&torrent_ids, &tasks, &gid, handle.id)
                                .await
                                .is_some()
                        {
                            let mut guard = tasks.write().await;
                            if let Some(task) = guard
                                .iter_mut()
                                .find(|task| is_live_magnet(task, &gid, &magnet_uri))
                            {
                                let msg = "InfoHash is already registered".to_string();
                                task.status = TaskStatus::Error;
                                task.error_code = Some(classify_error(&msg, "torrent").to_string());
                                task.error_message = Some(msg);
                                events.send(EngineEvent::DownloadError { gid: gid.clone() });
                            }
                            break;
                        }

                        let stats = engine.get_torrent_stats(handle.id);
                        let attached = {
                            let mut guard = tasks.write().await;
                            let task = guard
                                .iter_mut()
                                .find(|task| is_live_magnet(task, &gid, &magnet_uri));
                            task.map(|task| {
                                if let Some(info_hash) = handle.info_hash.clone() {
                                    task.info_hash = Some(info_hash);
                                }
                                task.info_hash_v2 = handle.info_hash_v2.clone();
                                task.meta_version = handle.meta_version.clone();
                                task.error_code = None;
                                task.error_message = None;
                                if let Some(selection) = handle.select_file.clone() {
                                    task.options
                                        .entry("select-file".to_string())
                                        .or_insert(Value::String(selection));
                                }
                                task.forget_known_files();
                                task.bt_paths_unchecked = false;
                                describe_new_torrent(task, stats, &used_options);
                            })
                        };
                        if attached.is_none() {
                            discard().await;
                            break;
                        }
                        stamp_attempts.lock().remove(&gid);
                        Self::remember_torrent_id_in(
                            &torrent_engine,
                            &torrent_ids,
                            &tasks,
                            &gid,
                            handle.id,
                        )
                        .await;
                        let status_now = tasks
                            .read()
                            .await
                            .iter()
                            .find(|task| task.gid == gid)
                            .map(|task| task.status);
                        match status_now {
                            Some(TaskStatus::Active) => {}
                            Some(TaskStatus::Paused) => {
                                engine.pause(handle.id).await.ok();
                            }
                            _ => {
                                torrent_ids.write().await.remove(&gid);
                                discard().await;
                                paths.release();
                                break;
                            }
                        }
                        if let Some(info_hash) = handle.info_hash.as_deref() {
                            Self::persist_torrent_file_in(&config_dir, info_hash, &meta_bytes)
                                .await;
                        }
                        paths.release();
                        replay_magnet_trackers(&engine, &tasks, &gid, handle.id).await;
                        break;
                    }
                    Err(e) => {
                        paths.release();
                        if resolver.is_cancelled()
                            || e == "P2P proxy profile changed; magnet resolution cancelled"
                        {
                            break;
                        }
                        if !is_retryable_magnet_resolution_error(&e) {
                            let mut guard = tasks.write().await;
                            if let Some(task) = guard
                                .iter_mut()
                                .find(|task| is_live_magnet(task, &gid, &magnet_uri))
                            {
                                task.status = TaskStatus::Error;
                                task.error_code = Some(classify_error(&e, "torrent").to_string());
                                task.error_message = Some(e);
                                events.send(EngineEvent::DownloadError { gid: gid.clone() });
                            }
                            break;
                        }
                        let delay = magnet_retry_delay(failed_attempts);
                        failed_attempts = failed_attempts.saturating_add(1);
                        let start_over = tokio::select! {
                            biased;
                            _ = resolver.cancelled() => break,
                            start_over = wait_out_magnet_backoff(
                                delay,
                                &tasks,
                                &gid,
                                &magnet_uri,
                                &retry_magnets,
                                &p2p_route_generation,
                                expected_route_generation,
                            ) => start_over,
                        };
                        if start_over {
                            failed_attempts = 0;
                        }
                    }
                }
            }

            let mut pending = pending.write().await;
            if !resolver.is_cancelled() {
                pending.remove(&gid);
            }
        });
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
        let resumed = gids.into_iter().filter(|gid| pending.contains_key(*gid));
        self.retry_magnets
            .lock()
            .extend(resumed.map(str::to_string));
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
