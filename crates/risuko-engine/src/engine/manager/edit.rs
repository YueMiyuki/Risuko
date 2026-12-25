use super::*;

pub(super) fn refresh_persisted_file_paths(task: &mut DownloadTask) {
    let file_count = task.files.len();
    let task_dir = task.dir.clone();
    let task_out = task.out.clone();
    let has_finished_files = matches!(task.kind, TaskKind::Metalink | TaskKind::Usenet);
    for file in &mut task.files {
        // Nobody moves it, and another file may already have its name in the new folder
        if has_finished_files && file.has_all_bytes() {
            continue;
        }
        let current_name = Path::new(&file.path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let from_path = current_name
            .strip_suffix(".part")
            .unwrap_or(current_name.as_str());
        let display_out = if file_count == 1 && !task_out.is_empty() {
            task_out.strip_suffix(".part").unwrap_or(task_out.as_str())
        } else {
            from_path
        };
        if display_out.is_empty() {
            continue;
        }
        file.path = format!("{task_dir}/{display_out}");
    }
}

const UPDATE_RESTART_OPTION_KEYS: &[&str] = &[
    "split",
    "max-download-limit",
    "header",
    "all-proxy",
    "proxy",
    "no-proxy",
    "user-agent",
    "referer",
    "cookie",
    "max-connection-per-server",
    "min-split-size",
    "checksum",
    "ftp-user",
    "ftp-passwd",
    "sftp-private-key",
    "sftp-private-key-passphrase",
    crate::engine::saved_login::OPTION,
];

pub(super) struct AppliedTaskPatch {
    path_changed: bool,
    uris_changed: bool,
    primary_uri_changed: bool,
    options_need_restart: bool,
    tracker_urls_to_add: Vec<String>,
}

struct TaskPatchInputs {
    uris: Option<Vec<String>>,
    dir: Option<String>,
    out: Option<String>,
    options: Option<Map<String, Value>>,
}

pub(super) fn apply_task_patch(
    task: &mut DownloadTask,
    normalized_uris: Option<Vec<String>>,
    normalized_dir: Option<String>,
    normalized_out: Option<String>,
    normalized_trackers: &[String],
    patch_options: Option<Map<String, Value>>,
) -> AppliedTaskPatch {
    let old_primary = task.uris.first().cloned().unwrap_or_default();
    let mut uris_changed = false;
    let mut primary_uri_changed = false;
    if let Some(uris) = normalized_uris {
        if uris != task.uris {
            uris_changed = true;
            primary_uri_changed = uris.first().cloned().unwrap_or_default() != old_primary;
            task.uris = uris.clone();
            task.mirror_progress.clear();
            if let Some(file) = task.files.first_mut() {
                file.uris = uris
                    .iter()
                    .enumerate()
                    .map(|(i, u)| FileUri {
                        uri: u.clone(),
                        status: if i == 0 {
                            "used".to_string()
                        } else {
                            "waiting".to_string()
                        },
                    })
                    .collect();
            } else if !uris.is_empty() {
                let display_out = task.out.strip_suffix(".part").unwrap_or(&task.out);
                let path = if !display_out.is_empty() {
                    format!("{}/{}", task.dir, display_out)
                } else {
                    uris.first().cloned().unwrap_or_default()
                };
                task.files.push(DownloadFile {
                    index: "1".into(),
                    path,
                    length: "0".into(),
                    completed_length: "0".into(),
                    selected: "true".into(),
                    uris: uris
                        .iter()
                        .enumerate()
                        .map(|(i, u)| FileUri {
                            uri: u.clone(),
                            status: if i == 0 {
                                "used".to_string()
                            } else {
                                "waiting".to_string()
                            },
                        })
                        .collect(),
                });
            }
        }
    }

    let mut path_changed = false;
    if let Some(dir) = normalized_dir {
        if dir != task.dir {
            path_changed = true;
            task.dir = dir;
        }
    }
    if let Some(out) = normalized_out {
        if out != task.out {
            path_changed = true;
            task.out = out;
        }
    }
    if path_changed {
        refresh_persisted_file_paths(task);
        task.options
            .insert("dir".into(), Value::String(task.dir.clone()));
        if !task.out.is_empty() {
            task.options
                .insert("out".into(), Value::String(task.out.clone()));
        }
    }

    let mut options_need_restart = false;
    if let Some(mut opts) = patch_options {
        if matches!(task.kind, TaskKind::Ed2k | TaskKind::Torrent) {
            normalize_seed_limits(&mut opts, Some(&task.options));
        }
        for (k, v) in opts {
            if v.is_null() {
                if UPDATE_RESTART_OPTION_KEYS.contains(&k.as_str()) && task.options.contains_key(&k)
                {
                    options_need_restart = true;
                }
                task.options.remove(&k);
            } else {
                if UPDATE_RESTART_OPTION_KEYS.contains(&k.as_str()) {
                    let changed = task.options.get(&k) != Some(&v);
                    if changed {
                        options_need_restart = true;
                    }
                }
                if k == "dir" {
                    if let Some(s) = v.as_str() {
                        let s = s.trim();
                        if !s.is_empty() && s != task.dir {
                            path_changed = true;
                            task.dir = s.to_string();
                        }
                    }
                } else if k == "out" {
                    if let Some(s) = v.as_str() {
                        let trimmed = s.trim();
                        if !trimmed.is_empty() {
                            let s = http::sanitize_filename(trimmed);
                            if !s.is_empty() && s != task.out {
                                path_changed = true;
                                task.out = s;
                            }
                        }
                    }
                }
                task.options.insert(k, v);
            }
        }
        if path_changed {
            refresh_persisted_file_paths(task);
        }
    }
    if path_changed || primary_uri_changed {
        task.missing_parts = false;
    }

    let mut tracker_urls_to_add = Vec::new();
    if !normalized_trackers.is_empty() {
        let mut existing: HashSet<String> = HashSet::new();
        for tier in &task.bt_announce_list {
            for url in tier {
                existing.insert(url.clone());
            }
        }
        if let Some(raw) = task.options.get("bt-tracker").and_then(|v| v.as_str()) {
            existing.extend(risuko_bt::torrent::split_tracker_list(raw).map(str::to_string));
        }
        for url in normalized_trackers {
            if existing.insert(url.clone()) {
                tracker_urls_to_add.push(url.clone());
            }
        }
        if !tracker_urls_to_add.is_empty() {
            task.bt_announce_list.push(tracker_urls_to_add.clone());
            task.options.insert(
                "bt-tracker".into(),
                Value::String(unique_tracker_urls(&task.bt_announce_list).join("\n")),
            );
        }
    }

    AppliedTaskPatch {
        path_changed,
        uris_changed,
        primary_uri_changed,
        options_need_restart,
        tracker_urls_to_add,
    }
}

fn normalize_select_file(value: &Value) -> Result<Option<String>, String> {
    let selection = match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Null => String::new(),
        _ => return Ok(None),
    };
    if !selection.trim().is_empty() && torrent::parse_select_file(&selection).is_none() {
        return Err(format!("Invalid select-file value: {selection}"));
    }
    Ok(Some(selection))
}

fn wanted_files(options: &Map<String, Value>, file_count: usize) -> Option<HashSet<usize>> {
    let raw = options
        .get("select-file")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if raw.is_empty() {
        return None;
    }
    torrent::parse_select_file(raw)
        .and_then(|indices| torrent::selection_within(indices, file_count))
}

pub(super) fn apply_select_file(files: &mut [DownloadFile], options: &Map<String, Value>) {
    let wanted = wanted_files(options, files.len());
    for (i, f) in files.iter_mut().enumerate() {
        f.selected = wanted
            .as_ref()
            .is_none_or(|set| set.contains(&i))
            .to_string();
    }
}

pub(super) fn selects_unfinished_files(
    files: &[DownloadFile],
    options: &Map<String, Value>,
) -> bool {
    let wanted = wanted_files(options, files.len());
    files
        .iter()
        .enumerate()
        .filter(|(i, _)| wanted.as_ref().is_none_or(|set| set.contains(i)))
        .any(|(_, f)| {
            matches!(
                (f.completed_length.parse::<u64>(), f.length.parse::<u64>()),
                (Ok(done), Ok(len)) if done < len
            )
        })
}

impl TaskManager {
    pub async fn update_task(
        &self,
        gid: &str,
        mut patch: TaskPatch,
    ) -> Result<UpdateTaskOutcome, String> {
        let has_uris = patch.uris.is_some();
        let has_dir = patch.dir.is_some();
        let has_out = patch.out.is_some();
        let has_trackers = patch
            .trackers
            .as_ref()
            .is_some_and(|t| t.iter().any(|s| !s.trim().is_empty()));
        let has_options = patch.options.as_ref().is_some_and(|o| !o.is_empty());
        if !has_uris && !has_dir && !has_out && !has_trackers && !has_options {
            return Err("No changes in patch".to_string());
        }

        if let Some(opts) = patch.options.as_ref() {
            for key in opts.keys() {
                if crate::config::keys::is_startup_only(key) {
                    return Err(format!(
                        "Option '{key}' can only be changed by restarting the engine"
                    ));
                }
            }
        }

        let mut normalized_uris: Option<Vec<String>> = None;
        if let Some(uris) = patch.uris.as_ref() {
            if uris.iter().any(|u| u.trim().contains(['\r', '\n'])) {
                return Err("URIs must not contain line breaks".to_string());
            }
            let cleaned: Vec<String> = uris
                .iter()
                .map(|u| u.trim().to_string())
                .filter(|u| !u.is_empty())
                .collect();
            if cleaned.is_empty() {
                return Err("uris must contain at least one non-empty URL".to_string());
            }
            normalized_uris = Some(decode_thunder_http_uris(cleaned)?);
        }

        let normalized_dir = patch.dir.as_ref().map(|d| d.trim().to_string());
        if let Some(d) = normalized_dir.as_ref() {
            if d.is_empty() {
                return Err("dir must not be empty".to_string());
            }
        }
        let normalized_out = match patch.out.as_ref() {
            Some(o) => {
                let trimmed = o.trim();
                if trimmed.is_empty() {
                    return Err("out must not be empty".to_string());
                }
                Some(http::sanitize_filename(trimmed))
            }
            None => None,
        };
        if let Some(o) = normalized_out.as_ref() {
            if o.is_empty() {
                return Err("out must not be empty".to_string());
            }
        }

        let mut selection = None;
        if self.is_torrent(gid).await {
            let options = patch.options.as_mut();
            selection = options.and_then(|options| options.remove("select-file"));
        }
        if let Some(raw) = &selection {
            if let Some(wanted) = normalize_select_file(raw)? {
                let mut paths = self.new_torrent_paths(gid);
                self.check_new_selection(gid, &wanted, &mut paths).await?;
            }
        }

        let normalized_trackers: Vec<String> =
            risuko_bt::torrent::split_tracker_lists(patch.trackers.unwrap_or_default());
        let private_torrent = !normalized_trackers.is_empty() && self.torrent_is_private(gid).await;

        let mut pending_apply: Option<TaskPatchInputs> = None;
        let mut updating_guard: Option<UpdatingGuard> = None;
        let (
            kind,
            was_active,
            mut old_dir,
            mut old_out,
            mut new_dir,
            mut new_out,
            mut path_changed,
            uris_changed,
            mut primary_uri_changed,
            options_need_restart,
            tracker_urls_to_add,
            mut old_primary_uri,
            mut primary_uri,
        ) = {
            let mut tasks = self.tasks.write().await;
            let task = tasks
                .iter_mut()
                .find(|t| t.gid == gid)
                .ok_or_else(|| format!("GID {gid} not found"))?;

            if self.updating_tasks.lock().contains(gid) {
                return Err(format!("Task {gid} is being updated; try again"));
            }

            if task.status.is_stopped() && task.status != TaskStatus::Error {
                return Err(format!(
                    "Task {gid} is finished ({}); edit is not supported",
                    task.status.as_str()
                ));
            }

            if let Some(uris) = normalized_uris.as_ref() {
                if uris != &task.uris {
                    match task.kind {
                        TaskKind::Http | TaskKind::M3u8 | TaskKind::Media => {
                            if let Some(bad) =
                                uris.iter().find(|uri| !is_supported_http_task_uri(uri))
                            {
                                return Err(format!("Unsupported URI scheme: {bad}"));
                            }
                        }
                        TaskKind::Ftp => {
                            if let Some(bad) = uris.iter().find(|uri| {
                                let lower = uri.to_ascii_lowercase();
                                !(lower.starts_with("ftp://")
                                    || lower.starts_with("ftps://")
                                    || lower.starts_with("sftp://"))
                            }) {
                                return Err(format!("Unsupported URI scheme: {bad}"));
                            }
                        }
                        TaskKind::Ed2k => {
                            if let Some(bad) = uris
                                .iter()
                                .find(|uri| !uri.to_ascii_lowercase().starts_with("ed2k://"))
                            {
                                return Err(format!("Unsupported URI scheme: {bad}"));
                            }
                        }
                        TaskKind::Adc | TaskKind::Gnutella | TaskKind::G2 | TaskKind::Slsk => {
                            if let Some(bad) = uris.iter().find(|uri| {
                                uri_kind(uri, &Map::new()) != UriKind::LegacyP2p(task.kind)
                            }) {
                                return Err(format!("Unsupported URI scheme: {bad}"));
                            }
                        }
                        TaskKind::Torrent => {
                            return Err("Cannot change URIs on a torrent task".to_string());
                        }
                        TaskKind::Metalink | TaskKind::Usenet => {
                            return Err("Cannot change URIs on this task type".to_string());
                        }
                    }
                }
            }

            if task.kind == TaskKind::Torrent {
                let raw_option_dir = patch.options.as_ref().and_then(|o| o.get("dir"));
                if normalized_dir.as_ref().is_some_and(|dir| dir != &task.dir)
                    || raw_option_dir.is_some_and(|v| v.as_str().map(str::trim) != Some(&task.dir))
                {
                    return Err("Cannot change save path on a torrent task".to_string());
                }
                let raw_option_out = patch.options.as_ref().and_then(|o| o.get("out"));
                if normalized_out.as_ref().is_some_and(|out| out != &task.out)
                    || raw_option_out.is_some_and(|v| {
                        v.as_str()
                            .map(|s| http::sanitize_filename(s.trim()))
                            .as_deref()
                            != Some(task.out.as_str())
                    })
                {
                    return Err("Cannot change the file name on a torrent task".to_string());
                }
                if patch
                    .options
                    .as_ref()
                    .is_some_and(|o| o.contains_key("bt-create-subfolder"))
                {
                    return Err("Cannot change subfolder layout on a torrent task".to_string());
                }
            } else if !normalized_trackers.is_empty() {
                return Err("Trackers can only be added to torrent tasks".to_string());
            }

            let was_active = task.status == TaskStatus::Active;
            let old_dir = task.dir.clone();
            let old_out = task.out.clone();
            let old_primary = task.uris.first().cloned().unwrap_or_default();
            let kind = task.kind;

            let normalized_out = if task.kind == TaskKind::Slsk {
                patch
                    .out
                    .as_ref()
                    .map(|o| risuko_slsk::sanitize_component(o.trim()))
            } else {
                normalized_out
            };
            let inputs = TaskPatchInputs {
                uris: normalized_uris.clone(),
                dir: normalized_dir.clone(),
                out: normalized_out.clone(),
                options: patch.options.clone(),
            };
            let mut staged = task.clone();
            let applied = apply_task_patch(
                &mut staged,
                normalized_uris,
                normalized_dir,
                normalized_out,
                &normalized_trackers,
                patch.options,
            );
            if private_torrent && !applied.tracker_urls_to_add.is_empty() {
                return Err(
                    "Private torrents only announce to the trackers in their metainfo".to_string(),
                );
            }
            let needs_restart = was_active
                && kind != TaskKind::Torrent
                && (applied.uris_changed || applied.path_changed || applied.options_need_restart);
            let moves_partial = applied.path_changed && kind != TaskKind::Torrent;
            let snapshot = (
                kind,
                was_active,
                old_dir,
                old_out,
                staged.dir.clone(),
                staged.out.clone(),
                applied.path_changed,
                applied.uris_changed,
                applied.primary_uri_changed,
                applied.options_need_restart,
                applied.tracker_urls_to_add,
                old_primary,
                staged.uris.first().cloned().unwrap_or_default(),
            );
            if needs_restart || moves_partial {
                updating_guard = self.mark_updating(gid);
            }
            if needs_restart {
                tracing::info!("[task:{}] Restarting worker to apply property edits", gid);
                task.status = TaskStatus::Waiting;
                task.download_speed = 0;
                task.upload_speed = 0;
                pause_seed_clock(task, crate::engine::util::now_ms());
                self.events.send(EngineEvent::DownloadPause {
                    gid: gid.to_string(),
                });
                pending_apply = Some(inputs);
            } else {
                let status = task.status;
                *task = staged;
                task.status = status;
            }
            snapshot
        };

        let mut trackers_added = 0usize;
        if !tracker_urls_to_add.is_empty() {
            let tid = {
                let ids = self.torrent_ids.read().await;
                ids.get(gid).copied()
            };
            if let Some(tid) = tid {
                let te = self.torrent_engine.read().await.clone();
                if let Some(te) = te {
                    match te.add_trackers(tid, tracker_urls_to_add.clone()).await {
                        Ok(n) => trackers_added = n,
                        Err(e) => {
                            tracing::warn!("[task:{}] Failed to inject trackers live: {e}", gid);
                            trackers_added = tracker_urls_to_add.len();
                        }
                    }
                } else {
                    trackers_added = tracker_urls_to_add.len();
                }
            } else {
                trackers_added = tracker_urls_to_add.len();
            }
        }

        let needs_restart = was_active
            && kind != TaskKind::Torrent
            && (uris_changed || path_changed || options_need_restart);

        let mut restarted = false;
        if needs_restart {
            restarted = pending_apply.is_some();
            if let Some((epoch, token)) = self.worker_epoch_and_cancel(gid).await {
                token.cancel();
                if !self.wait_for_worker_epoch_exit(gid, epoch).await {
                    {
                        let mut tasks = self.tasks.write().await;
                        if let Some(task) = tasks.iter_mut().find(|t| t.gid == gid) {
                            if task.status == TaskStatus::Waiting {
                                task.status = TaskStatus::Active;
                                resume_seed_clock(task, crate::engine::util::now_ms());
                            }
                        }
                    }
                    return Err(format!(
                        "Timed out waiting for worker to stop after {WORKER_EXIT_TIMEOUT:?}"
                    ));
                }
            }
            if let Some(inputs) = pending_apply.take() {
                let mut tasks = self.tasks.write().await;
                let task = tasks
                    .iter_mut()
                    .find(|t| t.gid == gid)
                    .ok_or_else(|| format!("GID {gid} not found"))?;
                if task.status.is_stopped() && task.status != TaskStatus::Error {
                    return Err(format!(
                        "Task {gid} finished ({}) before the edit could be applied",
                        task.status.as_str()
                    ));
                }
                old_dir = task.dir.clone();
                old_out = task.out.clone();
                old_primary_uri = task.uris.first().cloned().unwrap_or_default();
                let applied = apply_task_patch(
                    task,
                    inputs.uris,
                    inputs.dir,
                    inputs.out,
                    &[],
                    inputs.options,
                );
                task.download_speed = 0;
                task.upload_speed = 0;
                new_dir = task.dir.clone();
                new_out = task.out.clone();
                primary_uri = task.uris.first().cloned().unwrap_or_default();
                path_changed = applied.path_changed;
                primary_uri_changed = applied.primary_uri_changed;
            }
        }
        let mut worker_lingers = false;
        if path_changed && kind != TaskKind::Torrent && !needs_restart {
            if let Some((epoch, token)) = self.worker_epoch_and_cancel(gid).await {
                token.cancel();
                worker_lingers = !self.wait_for_worker_epoch_exit(gid, epoch).await;
            }
        }
        let mut progress_preserved = true;
        let mut ed2k_move = None;
        if kind == TaskKind::Ed2k {
            let live = self.live_worker_gids().await;
            let tasks = self.tasks.read().await;
            if let Ok(link) = crate::engine::ed2k::parse_ed2k_link(&old_primary_uri) {
                let from = crate::engine::ed2k::partial::final_path(
                    &old_dir,
                    ed2k_file_name(&old_out, &link),
                );
                let users = ed2k_partial_users(&tasks, &[gid.to_string()], &live).remove(&from);
                ed2k_move = Some((link, from, users));
            }
        }
        if path_changed && kind != TaskKind::Torrent {
            // A Soulseek partial is named after the remote file, so only a folder change moves it
            let relocate_old_out = if kind == TaskKind::Slsk {
                crate::engine::slsk::partial_stem(&old_primary_uri)
            } else if old_out.is_empty() {
                http::sanitize_filename(&http::infer_filename_from_uri(&old_primary_uri))
            } else {
                old_out.clone()
            };
            let relocate_new_out = if kind == TaskKind::Slsk {
                crate::engine::slsk::partial_stem(&primary_uri)
            } else if new_out.is_empty() {
                http::sanitize_filename(&http::infer_filename_from_uri(&primary_uri))
            } else {
                new_out.clone()
            };
            if worker_lingers {
                tracing::warn!(
                    "[task:{}] Partial left in {} because the previous worker had not stopped",
                    gid,
                    old_dir
                );
                progress_preserved = false;
            } else if relocate_old_out.is_empty()
                || relocate_new_out.is_empty()
                // Another remote file must not resume from this one's bytes
                || (kind == TaskKind::Slsk
                    && (relocate_old_out != relocate_new_out
                        || crate::engine::slsk::partial_path_for_uri(&old_primary_uri, &old_dir)
                            .is_some_and(|old_part| crate::engine::part_claim::is_part_claimed(&old_part))))
            {
                progress_preserved = false;
            } else {
                let slsk_shared = if kind == TaskKind::Slsk {
                    if let Some(old_part) =
                        crate::engine::slsk::partial_path_for_uri(&old_primary_uri, &old_dir)
                    {
                        is_reserved(
                            &reserved_part_paths(&self.tasks, gid, None).await,
                            &old_part,
                        )
                    } else {
                        false
                    }
                } else {
                    false
                };
                if slsk_shared {
                    progress_preserved = false;
                } else {
                    let (from_dir, to_dir) = (old_dir.clone(), new_dir.clone());
                    let (from_out, to_out) = (relocate_old_out.clone(), relocate_new_out.clone());
                    let moved = tokio::task::spawn_blocking(move || match ed2k_move {
                        Some((link, from, users)) => {
                            let to = crate::engine::ed2k::partial::final_path(&to_dir, &to_out);
                            relocate_ed2k_partial(&from, &to, &link, users.as_ref())
                        }
                        None => http::relocate_partial(&from_dir, &from_out, &to_dir, &to_out),
                    })
                    .await
                    .unwrap_or_else(|e| Err(format!("relocate task failed: {e}")));
                    match moved {
                        Ok(moved) => {
                            if !moved
                                && (old_dir != new_dir || relocate_old_out != relocate_new_out)
                            {
                                progress_preserved = false;
                            }
                        }
                        Err(e) => {
                            tracing::warn!("[task:{}] relocate_partial failed: {e}", gid);
                            progress_preserved = false;
                        }
                    }
                }
            }
        }
        if primary_uri_changed {
            progress_preserved = false;
        }

        let rerun_queue = updating_guard.is_some();
        drop(updating_guard.take());
        if rerun_queue {
            self.reconcile_active_set().await;
        }

        let selected = match selection {
            Some(raw) => {
                let change = Map::from_iter([("select-file".to_string(), raw)]);
                self.change_option(gid, change).await
            }
            None => Ok(()),
        };

        if let Err(e) = self.save_session().await {
            tracing::warn!("[task:{}] save_session after update_task failed: {e}", gid);
        }
        selected?;

        Ok(UpdateTaskOutcome {
            restarted,
            trackers_added,
            progress_preserved,
        })
    }

    pub async fn change_option(
        &self,
        gid: &str,
        mut opts: Map<String, Value>,
    ) -> Result<(), String> {
        let reselect = match opts.remove("select-file") {
            Some(value) => normalize_select_file(&value)?,
            None => None,
        };
        let is_torrent = self.is_torrent(gid).await;
        if is_torrent {
            if opts.contains_key("dir") {
                return Err("Cannot change save path on a torrent task".to_string());
            }
            if opts.contains_key("out") {
                return Err("Cannot change the file name on a torrent task".to_string());
            }
            if opts.contains_key("bt-create-subfolder") {
                return Err("Cannot change subfolder layout on a torrent task".to_string());
            }
        }
        let mut paths = self.new_torrent_paths(gid);
        if is_torrent {
            paths.hold().await;
        }
        let mut unchecked = false;
        if let Some(selection) = &reselect {
            if is_torrent {
                unchecked = !self.check_new_selection(gid, selection, &mut paths).await?;
            }
            opts.insert("select-file".to_string(), Value::String(selection.clone()));
        }
        let mut stop_seeding = false;
        let mut tasks = self.tasks.write().await;
        if let Some(task) = tasks.iter_mut().find(|t| t.gid == gid) {
            task.bt_paths_unchecked |= unchecked;
            if matches!(task.kind, TaskKind::Ed2k | TaskKind::Torrent) {
                normalize_seed_limits(&mut opts, Some(&task.options));
            }
            if task.seeder && requests_stop_seeding(&opts, &task.options) {
                // The engine torrent is paused after tasks.write() is released to avoid nesting torrent-engine locks
                stop_seeding = true;
                finish_seeding(task, &self.events);
            }
            if let Some(before) = task.bt_recheck.as_mut().filter(|before| before.seeding) {
                if requests_stop_seeding(&opts, &task.options) {
                    *before = BeforeCheck {
                        status: TaskStatus::Complete,
                        seeding: false,
                    };
                }
            }
            let touches_limits = ["max-download-limit", "max-upload-limit"]
                .iter()
                .any(|key| opts.contains_key(*key));
            for (k, v) in opts {
                task.options.insert(k, v);
            }
            let shows_selection = match task.kind {
                TaskKind::Torrent => true,
                TaskKind::Metalink => task.status != TaskStatus::Active,
                _ => false,
            };
            if reselect.is_some() && shows_selection && !task.files.is_empty() {
                apply_select_file(&mut task.files, &task.options);
                if task.files.iter().all(|f| f.length.parse::<u64>().is_ok()) {
                    metalink_rollup_totals(task);
                }
            }
            let task_options = touches_limits.then(|| task.options.clone());
            drop(tasks);
            drop(paths);
            if let Some(task_options) = task_options {
                self.apply_task_limits(gid, &task_options).await;
            }
            if stop_seeding {
                if let Some((_, token)) = self.worker_epoch_and_cancel(gid).await {
                    token.cancel();
                }
                if let Some((te, tid)) = self.torrent_target(gid).await {
                    te.pause(tid).await.ok();
                }
            }
            if let (true, Some(selection)) = (is_torrent, reselect) {
                self.apply_torrent_selection(gid, &selection).await;
            }
            return Ok(());
        }
        Err(format!("GID {} not found", gid))
    }

    async fn apply_task_limits(&self, gid: &str, task_options: &Map<String, Value>) {
        let merged = self.options.read().await.merge_task_options(task_options);
        let download = super::torrent::task_limit(&merged, "max-download-limit");
        let upload = super::torrent::task_limit(&merged, "max-upload-limit");
        if let Some(limiter) = self.task_limiters.lock().get(gid) {
            limiter.set_limit(download);
        }
        if let Some(limiter) = self.task_upload_limiters.lock().get(gid) {
            limiter.set_limit(upload);
        }
        let Some(tid) = self.torrent_ids.read().await.get(gid).copied() else {
            return;
        };
        if let Some(engine) = self.torrent_engine.read().await.as_ref() {
            engine.set_torrent_limits(tid, download, upload);
        }
    }

    async fn apply_torrent_selection(&self, gid: &str, selection: &str) {
        let Some(tid) = self.torrent_ids.read().await.get(gid).copied() else {
            return;
        };
        let Some(engine) = self.torrent_engine.read().await.clone() else {
            return;
        };
        let raw = (!selection.trim().is_empty()).then_some(selection);
        if let Err(e) = engine.set_select_file(tid, raw).await {
            tracing::warn!("[task:{gid}] could not apply file selection: {e}");
        }
    }
}

#[cfg(test)]
mod tests;
