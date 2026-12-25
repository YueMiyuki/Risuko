use super::*;

mod records;

pub(super) use records::*;

struct StartingCheck {
    engine: TorrentEngine,
    loaded_id: Option<usize>,
    meta: Arc<risuko_bt::TorrentMeta>,
    _updating: UpdatingGuard,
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

pub(super) fn verified_length(
    task: &DownloadTask,
    scan: FileScan,
    total_bytes: u64,
    is_finished: bool,
) -> Option<u64> {
    match scan {
        // The files that are not selected are read as well
        FileScan::Reading(read) => {
            let share = u128::from(read) * u128::from(task.total_length);
            u64::try_from(share / u128::from(total_bytes.max(1))).ok()
        }
        FileScan::Pending if task.bt_recheck.is_some() && !is_finished => {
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

fn start_check_of(task: &mut DownloadTask) {
    let failed_seeding = task.status == TaskStatus::Error && task.seeded_ms > 0;
    task.bt_recheck.get_or_insert(BeforeCheck {
        status: task.status,
        seeding: task.seeder || failed_seeding,
    });
    task.verified_length = Some(0);
    task.bt_files_initialized = task.has_initialized_bt_files();
    task.bt_paths_unchecked = false;
    task.forget_known_files();
    clear_seeding(task);
    task.download_speed = 0;
    task.error_code = None;
    task.error_message = None;
    task.status = TaskStatus::Active;
}

impl TaskManager {
    pub async fn check_files_again(&self, gid: &str) -> Result<(), String> {
        let Some(check) = self.begin_check(gid).await? else {
            return Ok(());
        };
        if let Some(id) = check.loaded_id {
            // This waits for the drive of the torrent, so the other tasks must not wait for it
            check.engine.remove(id).await.ok();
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

        let info_hash = meta.info_hash.to_hex();
        let (updating, loaded_id) = self.claim_for_check(gid, status, &info_hash).await?;
        self.signal_task_list_change();
        Ok(Some(StartingCheck {
            engine,
            loaded_id,
            meta,
            _updating: updating,
        }))
    }

    // Marks the task as being checked and takes its torrent out of the list of loaded ones
    async fn claim_for_check(
        &self,
        gid: &str,
        status: TaskStatus,
        info_hash: &str,
    ) -> Result<(UpdatingGuard, Option<usize>), String> {
        let mut torrent_ids = self.torrent_ids.write().await;
        let mut tasks = self.tasks.write().await;
        let runs_elsewhere = {
            let updating = self.updating_tasks.lock();
            torrent_runs_elsewhere(&tasks, &torrent_ids, &updating, gid, info_hash)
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
        // A record that is still being made must not cut the check short
        self.stamp_attempts.lock().remove(gid);
        start_check_of(task);
        self.torrent_resume_seq.fetch_add(1, Ordering::SeqCst);
        Ok((updating, torrent_ids.remove(gid)))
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
        // A resolver that saves trackers still has its entry, the torrent is loaded by then
        let is_resolving =
            !torrent_ids.contains_key(gid) && self.pending_magnets.read().await.contains_key(gid);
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
        let Some(info_hash) = info_hash.filter(|_| !is_resolving) else {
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
}

#[cfg(test)]
mod tests;
