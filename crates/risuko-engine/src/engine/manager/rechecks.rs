use super::*;

struct StartingCheck {
    engine: TorrentEngine,
    loaded_id: Option<usize>,
    meta: Arc<risuko_bt::TorrentMeta>,
    _updating: UpdatingGuard,
}

pub(super) fn wants_file_stamps(
    task: &mut DownloadTask,
    finished: bool,
    attempted: &mut HashSet<String>,
) -> bool {
    if !finished {
        attempted.remove(&task.gid);
        task.bt_file_stamps.clear();
        return false;
    }
    if task.bt_flush_failed_boot.is_some() {
        return false;
    }
    task.bt_file_stamps.is_empty() && attempted.insert(task.gid.clone())
}

pub(super) fn remember_failed_flush(
    task: &mut DownloadTask,
    flush_failed: bool,
    boot: Option<&str>,
) -> bool {
    if !flush_failed || task.bt_flush_failed_boot.is_some() {
        return false;
    }
    task.bt_flush_failed_boot = Some(boot.unwrap_or(crate::engine::boot_id::UNKNOWN).to_string());
    task.forget_known_files();
    true
}

fn takes_late_file_stamps(task: &DownloadTask, gid: &str) -> bool {
    task.gid == gid
        && task.kind == TaskKind::Torrent
        && task.bt_file_stamps.is_empty()
        && task.bt_flush_failed_boot.is_none()
}

pub(super) fn takes_resume_record(task: &DownloadTask) -> bool {
    task.kind == TaskKind::Torrent
        && task.bt_file_stamps.is_empty()
        && task.bt_flush_failed_boot.is_none()
        && task.has_initialized_bt_files()
}

fn misses_flush_mark(task: &DownloadTask, gids: &HashSet<String>) -> bool {
    task.kind == TaskKind::Torrent
        && task.bt_flush_failed_boot.is_none()
        && gids.contains(&task.gid)
}

fn mark_flushes_failed_at_shutdown(
    tasks: &mut [DownloadTask],
    gids: &HashSet<String>,
    boot: Option<&str>,
) -> bool {
    let mut changed = false;
    for task in tasks
        .iter_mut()
        .filter(|task| misses_flush_mark(task, gids))
    {
        remember_failed_flush(task, true, boot);
        changed = true;
    }
    changed
}

pub(super) fn forget_failed_flushes_from_earlier_boots(
    tasks: &mut [DownloadTask],
    boot: Option<&str>,
) -> bool {
    let mut changed = false;
    for task in tasks.iter_mut().filter(|t| t.kind == TaskKind::Torrent) {
        if task
            .bt_flush_failed_boot
            .as_deref()
            .is_some_and(|mark| !crate::engine::boot_id::same_boot(mark, boot))
        {
            task.bt_flush_failed_boot = None;
            changed = true;
        }
    }
    changed
}

pub(super) fn pause_after_check(task: &mut DownloadTask) {
    pause_seed_clock(task, crate::engine::util::now_ms());
    task.status = TaskStatus::Paused;
    task.download_speed = 0;
    task.upload_speed = 0;
}

pub(super) fn go_on_after_check(
    task: &mut DownloadTask,
    before: BeforeCheck,
    events: &EventBroadcaster,
) {
    let paused = before.status == TaskStatus::Paused;
    if paused {
        pause_after_check(task);
    }
    if paused || before.was_finished() {
        events.send(EngineEvent::BtFilesChecked {
            gid: task.gid.clone(),
            missing: task.total_length.saturating_sub(task.completed_length),
            paused,
        });
    } else if before.status == TaskStatus::Error {
        events.send(EngineEvent::DownloadStart {
            gid: task.gid.clone(),
        });
    }
}

pub(super) fn verified_length(task: &DownloadTask, stats: &torrent::TorrentStats) -> Option<u64> {
    match stats.file_scan {
        // The files that are not selected are read as well
        FileScan::Reading(read) => {
            let share = u128::from(read) * u128::from(task.total_length);
            u64::try_from(share / u128::from(stats.total_bytes.max(1))).ok()
        }
        FileScan::Pending if task.bt_recheck.is_some() && !stats.is_finished => {
            task.verified_length.or(Some(0))
        }
        FileScan::Pending | FileScan::Done => None,
    }
}

pub(super) fn surfaces_torrent_error(
    task: &DownloadTask,
    finished: bool,
    resumed: bool,
    storage_error: bool,
) -> bool {
    task.status == TaskStatus::Active && (!task.seeder || !finished || storage_error) && !resumed
}

impl TaskManager {
    pub async fn check_files_again(&self, gid: &str) -> Result<(), String> {
        let Some(check) = self.begin_check(gid).await? else {
            return Ok(());
        };
        if let Some(id) = check.loaded_id {
            // This waits for the drive of the torrent, so the other tasks must not wait for it
            check.engine.remove(id, false).await.ok();
        }
        let _p2p_reload_guard = self.p2p_reload_lock.lock().await;
        if self.shutting_down.load(Ordering::Acquire) {
            return Ok(());
        }
        let engine = self.torrent_engine.read().await.clone();
        let started = match &engine {
            Some(engine) => self.start_known_torrent(gid, engine, check.meta).await,
            None => Err("The torrent engine is not running".to_string()),
        };
        if let Err(e) = &started {
            self.fail_torrent_restore(gid, e.clone()).await;
        }
        self.signal_task_list_change();
        started
    }

    // None when a check is running already
    async fn begin_check(&self, gid: &str) -> Result<Option<StartingCheck>, String> {
        let _p2p_reload_guard = self.p2p_reload_lock.lock().await;
        if self.shutting_down.load(Ordering::Acquire) {
            return Err("The app is shutting down".to_string());
        }
        let Some((status, info_hash)) = self.checkable_torrent(gid).await? else {
            return Ok(None);
        };
        if self.updating_tasks.lock().contains(gid) {
            return Err(format!("Task {gid} is being updated; try again"));
        }
        let engine = self.torrent_engine.read().await.clone();
        let engine = engine.ok_or("The torrent engine is not running")?;
        let (options, magnet) = {
            let tasks = self.tasks.read().await;
            let task = tasks.iter().find(|t| t.gid == gid);
            let task = task.ok_or_else(|| format!("Task {gid} not found"))?;
            let magnet = task.uris.iter().find(|uri| torrent::is_magnet_uri(uri));
            (task.options.clone(), magnet.cloned())
        };
        let merged = self.options.read().await.merge_task_options(&options);
        let meta = match (self.known_metadata_of(&engine, info_hash).await, &magnet) {
            (None, Some(uri)) => (engine.saved_magnet_metadata(uri, &merged).await).map(Arc::new),
            (known, _) => known,
        };
        let meta = meta.ok_or("The torrent file is missing; add the torrent again")?;

        // Held until the task is active, a new torrent may take the path of a finished one
        let mut paths = self.new_torrent_paths(gid);
        paths.checks_files = !seeds_in_place(&merged);
        engine.check_paths(&meta, &merged, &mut paths).await?;

        let (updating, loaded_id) = {
            let mut torrent_ids = self.torrent_ids.write().await;
            let mut tasks = self.tasks.write().await;
            let info_hash_hex = meta.info_hash.to_hex();
            let runs_elsewhere = {
                let updating = self.updating_tasks.lock();
                torrent_runs_elsewhere(&tasks, &torrent_ids, &updating, gid, &info_hash_hex)
            };
            if runs_elsewhere {
                return Err("Another task in the list is running the same torrent".to_string());
            }
            let task = tasks
                .iter_mut()
                .find(|t| t.gid == gid && t.status == status)
                .ok_or_else(|| format!("Task {gid} was changed before the check could start"))?;
            let updating = self
                .mark_updating(gid)
                .ok_or_else(|| format!("Task {gid} is being updated; try again"))?;
            let failed_seeding = status == TaskStatus::Error && task.seeded_ms > 0;
            task.bt_recheck.get_or_insert(BeforeCheck {
                status,
                seeding: task.seeder || failed_seeding,
            });
            task.verified_length = Some(0);
            task.bt_files_initialized = task.has_initialized_bt_files();
            task.bt_paths_unchecked = false;
            // A record that is still being made must not cut the check short
            self.stamp_attempts.lock().remove(gid);
            task.forget_known_files();
            clear_seeding(task);
            task.download_speed = 0;
            task.error_code = None;
            task.error_message = None;
            task.status = TaskStatus::Active;
            self.torrent_resume_seq.fetch_add(1, Ordering::SeqCst);
            (updating, torrent_ids.remove(gid))
        };
        self.signal_task_list_change();
        Ok(Some(StartingCheck {
            engine,
            loaded_id,
            meta,
            _updating: updating,
        }))
    }

    pub(super) fn mark_updating(&self, gid: &str) -> Option<UpdatingGuard> {
        let is_new = self.updating_tasks.lock().insert(gid.to_string());
        is_new.then(|| UpdatingGuard {
            set: self.updating_tasks.clone(),
            gid: gid.to_string(),
        })
    }

    async fn checkable_torrent(&self, gid: &str) -> Result<Option<(TaskStatus, String)>, String> {
        let torrent_ids = self.torrent_ids.read().await;
        let resolving = self.pending_magnets.read().await.contains_key(gid);
        let tasks = self.tasks.read().await;
        let task = tasks
            .iter()
            .find(|t| t.gid == gid && t.kind == TaskKind::Torrent)
            .ok_or_else(|| format!("Torrent task {gid} not found"))?;
        match task.status {
            TaskStatus::Active if task.bt_recheck.is_some() => return Ok(None),
            TaskStatus::Active | TaskStatus::Paused | TaskStatus::Error | TaskStatus::Complete => {}
            TaskStatus::Waiting | TaskStatus::Scheduled | TaskStatus::Removed => {
                return Err(format!("Task {gid} has no files to check yet"));
            }
        }
        let info_hash = task.info_hash.clone().filter(|h| !h.is_empty());
        let Some(info_hash) = info_hash.filter(|_| !resolving) else {
            return Err("The details of this torrent are not loaded yet".to_string());
        };
        let runs_elsewhere = {
            let updating = self.updating_tasks.lock();
            torrent_runs_elsewhere(&tasks, &torrent_ids, &updating, gid, &info_hash)
        };
        if runs_elsewhere {
            return Err("Another task in the list is running the same torrent".to_string());
        }
        let is_untrusted = task.options.get("risuko-rpc-untrusted").and_then(json_bool);
        if is_untrusted == Some(true) && !task.has_initialized_bt_files() {
            return Err("The files of this torrent are not created yet".to_string());
        }
        Ok(Some((task.status, info_hash)))
    }

    pub(super) async fn record_file_stamps(&self, gids: Vec<String>) {
        if gids.is_empty() {
            return;
        }
        let targets: Vec<(String, usize)> = {
            let ids = self.torrent_ids.read().await;
            gids.into_iter()
                .filter_map(|gid| {
                    let tid = *ids.get(&gid)?;
                    Some((gid, tid))
                })
                .collect()
        };
        let Some(te) = self.torrent_engine.read().await.clone() else {
            return;
        };
        let tasks = self.tasks.clone();
        let attempted = self.stamp_attempts.clone();
        tokio::spawn(async move {
            for (gid, tid) in targets {
                let Some(stamps) = te.complete_file_stamps(tid).await else {
                    continue;
                };
                let owned = te
                    .get_torrent_stats(tid)
                    .map(|stats| stats.owned_files)
                    .unwrap_or_default();
                let stored = TaskFileStamp::from_stamps(&stamps);
                if stored.is_empty() {
                    continue;
                }
                let mut tasks = tasks.write().await;
                if !attempted.lock().contains(&gid) {
                    continue;
                }
                if let Some(task) = tasks.iter_mut().find(|t| takes_late_file_stamps(t, &gid)) {
                    task.bt_file_stamps = stored;
                    task.record_initialized_bt_files(&owned);
                    task.bt_files_initialized = true;
                }
            }
        });
    }

    pub(super) async fn save_new_flush_marks(&self, marked: bool) {
        if !marked {
            return;
        }
        if let Err(e) = self.save_session().await {
            tracing::error!("Failed to save session after a failed flush: {e}");
        }
    }

    pub(super) async fn remember_stopped_torrents(
        &self,
        stopped: torrent::StoppedTorrents,
        torrent_ids: &HashMap<String, usize>,
    ) {
        let failed: HashSet<String> = torrent_ids
            .iter()
            .filter(|(_, tid)| stopped.flush_failed.contains(tid))
            .map(|(gid, _)| gid.clone())
            .collect();
        let resume: HashMap<usize, risuko_bt::ResumeRecord> = stopped.resume.into_iter().collect();
        let owned: HashMap<usize, Vec<usize>> = stopped.owned_files.into_iter().collect();
        let records: HashMap<&str, TaskResumeRecord> = torrent_ids
            .iter()
            .filter_map(|(gid, tid)| {
                let record = resume.get(tid)?;
                Some((gid.as_str(), TaskResumeRecord::from_record(record)))
            })
            .collect();
        let owned_by_gid: HashMap<&str, &[usize]> = torrent_ids
            .iter()
            .filter_map(|(gid, tid)| {
                let files = owned.get(tid)?;
                Some((gid.as_str(), files.as_slice()))
            })
            .collect();
        let news = |task: &DownloadTask| {
            misses_flush_mark(task, &failed)
                || (takes_resume_record(task) && records.contains_key(task.gid.as_str()))
                || owned_by_gid
                    .get(task.gid.as_str())
                    .is_some_and(|files| task.has_new_initialized_bt_files(files))
        };
        if !self.tasks.read().await.iter().any(news) {
            return;
        }
        {
            let mut tasks = self.tasks.write().await;
            mark_flushes_failed_at_shutdown(&mut tasks, &failed, crate::engine::boot_id::current());
            for task in tasks.iter_mut() {
                if let Some(files) = owned_by_gid.get(task.gid.as_str()) {
                    task.record_initialized_bt_files(files);
                }
                if takes_resume_record(task) {
                    if let Some(record) = records.get(task.gid.as_str()) {
                        task.bt_resume = Some(record.clone());
                    }
                }
            }
        }
        if let Err(e) = self.save_session().await {
            tracing::error!("Failed to save session after stopping the torrents: {e}");
        }
    }
}

#[cfg(test)]
mod tests;
