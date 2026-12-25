use super::*;
use crate::engine::torrent::OnDisk;

mod ids;
mod restore;
mod saved;
mod view;

pub(super) use ids::*;
#[cfg(test)]
use restore::adopt_earlier_layout;
pub(crate) use saved::saved_torrent_path_in;
pub(super) use saved::{forget_saved_torrent_file_in, persist_torrent_file_in};
pub(super) use view::*;

pub fn seeds_in_place(options: &Map<String, Value>) -> bool {
    options.get(SEED_IN_PLACE_KEY).and_then(Value::as_bool) == Some(true)
}

pub(super) struct TorrentStart {
    pub(super) options: Map<String, Value>,
    pub(super) on_disk: OnDisk,
    pub(super) checks_paths: bool,
}

impl TorrentStart {
    // Read while the lock on new torrents is held, options change under it too
    pub(super) fn of(task: &DownloadTask, engine_options: &EngineOptions) -> Self {
        let options = engine_options.merge_task_options(&task.options);
        Self {
            on_disk: OnDisk {
                known_files: task.known_files(),
                owned_files: task.bt_initialized_files.clone(),
            },
            checks_paths: task.needs_path_check() && !seeds_in_place(&options),
            options,
        }
    }
}

pub(super) fn mark_failed(task: &mut DownloadTask, message: String) {
    task.status = TaskStatus::Error;
    task.error_code = Some(classify_error(&message, "torrent").to_string());
    task.error_message = Some(message);
}

pub(super) fn mark_engine_missing(task: &mut DownloadTask) {
    task.status = TaskStatus::Error;
    task.error_code = Some(ErrorCode::ENGINE_NOT_RUNNING.to_string());
    task.error_message = Some("Torrent engine not available".to_string());
}

impl TaskManager {
    pub fn seed_in_place_options(dir: &str) -> Map<String, Value> {
        let mut options = Map::new();
        options.insert("dir".into(), Value::String(dir.to_string()));
        options.insert("bt-create-subfolder".into(), Value::Bool(true));
        options.insert("keep-seeding".into(), Value::Bool(true));
        options.insert("seed-time".into(), Value::from(0));
        options.insert("seed-ratio".into(), Value::from(0));
        options.insert(
            "risuko-completion-script-enabled".into(),
            Value::Bool(false),
        );
        options.insert(SEED_IN_PLACE_KEY.into(), Value::Bool(true));
        options
    }

    pub async fn add_torrent_task(
        &self,
        torrent_data: Vec<u8>,
        options: Map<String, Value>,
    ) -> Result<String, String> {
        self.add_torrent_task_with(torrent_data, options, KnownFiles::Unchecked)
            .await
    }

    pub async fn seed_created_torrent(
        &self,
        torrent_data: Vec<u8>,
        dir: &str,
        verified_files: Vec<risuko_bt::create::FileStamp>,
    ) -> Result<String, String> {
        self.add_torrent_task_with(
            torrent_data,
            Self::seed_in_place_options(dir),
            KnownFiles::Complete(verified_files),
        )
        .await
    }

    async fn add_torrent_task_with(
        &self,
        torrent_data: Vec<u8>,
        mut options: Map<String, Value>,
        known_files: KnownFiles,
    ) -> Result<String, String> {
        let _p2p_reload_guard = self.p2p_reload_lock.lock().await;
        let given_name = options.get("out").and_then(Value::as_str);
        let filename_hint = given_name
            .filter(|name| !name.trim().is_empty())
            .map(String::from)
            .or_else(|| {
                let content = torrent::read_torrent(&torrent_data).ok()?;
                content.is_single_file.then_some(content.name)
            })
            .unwrap_or_else(|| "download.torrent".to_string());
        let (mut task, merged) = self
            .prepare_torrent_task(&mut options, &filename_hint)
            .await;

        let mut paths = self.new_torrent_paths(&task.gid);
        paths.checks_files = !matches!(known_files, KnownFiles::Complete(_));
        // Whoever holds the lock on new torrents reads the engine as well
        let engine = self.torrent_engine.read().await.clone();
        match engine {
            Some(engine) => {
                paths.hold().await;
                let on_disk = OnDisk {
                    known_files,
                    owned_files: Vec::new(),
                };
                let added = match torrent::parse_torrent_file(&torrent_data) {
                    Ok(meta) => {
                        self.refuse_paused_copy(&meta.info_hash.to_hex()).await?;
                        let paths = Some(&mut paths);
                        engine.add(meta.into(), &merged, on_disk, paths).await
                    }
                    Err(e) => Err(e),
                };
                match added {
                    Ok(handle) => {
                        self.adopt_new_torrent(&mut task, &engine, handle, &merged)
                            .await?;
                        let info_hash = task.info_hash.as_deref().unwrap_or_default();
                        persist_torrent_file_in(&self.config_dir, info_hash, &torrent_data).await;
                    }
                    Err(e) if e.contains(PATH_CONFLICT) || e.contains(ALREADY_REGISTERED) => {
                        return Err(e)
                    }
                    Err(e) => {
                        tracing::error!("Torrent task {} failed to add: {e}", task.gid);
                        mark_failed(&mut task, e);
                    }
                }
            }
            None => {
                tracing::error!("Torrent task {} failed: engine not available", task.gid);
                mark_engine_missing(&mut task);
            }
        }
        // The paths stay held until the task is in the list
        Ok(self.publish_torrent_task(task).await)
    }

    // A paused torrent is not loaded after a restart, so the engine would take a second copy
    // and the first one could never be resumed
    async fn refuse_paused_copy(&self, info_hash: &str) -> Result<(), String> {
        let tasks = self.tasks.read().await;
        let owner = tasks.iter().find(|t| {
            t.kind == TaskKind::Torrent
                && t.status == TaskStatus::Paused
                && !t.files.is_empty()
                && has_info_hash(t, info_hash)
        });
        match owner {
            Some(owner) => Err(format!(
                "InfoHash {info_hash} {ALREADY_REGISTERED} {}",
                owner.gid
            )),
            None => Ok(()),
        }
    }

    async fn adopt_new_torrent(
        &self,
        task: &mut DownloadTask,
        engine: &TorrentEngine,
        handle: torrent::TorrentHandle,
        merged: &Map<String, Value>,
    ) -> Result<(), String> {
        let gid = task.gid.clone();
        tracing::info!("Torrent task {gid} added: id={}", handle.id);
        if handle.already_managed {
            let owner = owner_of_torrent(&self.torrent_ids, &self.tasks, &gid, handle.id).await;
            if let Some(owner) = owner {
                return Err(format!(
                    "InfoHash {} {ALREADY_REGISTERED} {owner}",
                    handle.info_hash.as_deref().unwrap_or_default()
                ));
            }
        }
        task.info_hash = handle.info_hash;
        task.info_hash_v2 = handle.info_hash_v2;
        task.meta_version = handle.meta_version;
        remember_torrent_id(
            Some(engine),
            &self.torrent_ids,
            &self.tasks,
            &gid,
            handle.id,
        )
        .await;
        describe_new_torrent(task, engine.get_torrent_stats(handle.id), merged);
        task.status = TaskStatus::Active;
        if task_requests_pause(&task.options) {
            if let Err(e) = engine.pause(handle.id).await {
                tracing::warn!("[task:{gid}] could not pause new torrent: {e}");
            }
            task.status = TaskStatus::Paused;
        }
        Ok(())
    }

    // Also fills the folder into the options
    pub(super) async fn prepare_torrent_task(
        &self,
        options: &mut Map<String, Value>,
        filename_hint: &str,
    ) -> (DownloadTask, Map<String, Value>) {
        let (dir, tag) = self.resolve_routing_for_task(options, filename_hint).await;
        options.insert("dir".into(), Value::String(dir.clone()));
        normalize_seed_limits(options, None);
        let merged = self.options.read().await.merge_task_options(options);
        let create_subfolder = torrent::in_subfolder(&merged);
        options.insert("bt-create-subfolder".into(), Value::Bool(create_subfolder));
        let task = DownloadTask::new_torrent(generate_gid(), dir, tag, options.clone());
        (task, merged)
    }

    pub(super) async fn publish_torrent_task(&self, task: DownloadTask) -> String {
        let gid = task.gid.clone();
        let is_failed = task.status == TaskStatus::Error;
        self.tasks.write().await.push(task);
        self.signal_task_list_change();
        if !is_failed {
            self.send_download_start(&gid);
        }
        gid
    }

    pub(super) fn new_torrent_paths(&self, gid: &str) -> NewTorrentPaths {
        NewTorrentPaths::new(
            self.tasks.clone(),
            self.updating_tasks.clone(),
            self.config_dir.clone(),
            gid.to_string(),
            self.torrent_adds.clone(),
        )
    }

    // False when the files of the torrent are not known yet
    pub(super) async fn check_new_selection(
        &self,
        gid: &str,
        selection: &str,
        paths: &mut NewTorrentPaths,
    ) -> Result<bool, String> {
        paths.hold().await;
        let (info_hash, mut options) = {
            let tasks = self.tasks.read().await;
            let task = tasks.iter().find(|task| task.gid == gid);
            let Some((task, info_hash)) = task.and_then(|t| Some((t, t.info_hash.clone()?))) else {
                return Ok(false);
            };
            (info_hash, task.options.clone())
        };
        if seeds_in_place(&options) {
            return Ok(true);
        }
        options.insert("select-file".into(), Value::String(selection.to_string()));
        let merged = self.options.read().await.merge_task_options(&options);
        let Some(engine) = self.torrent_engine.read().await.clone() else {
            return Ok(false);
        };
        let Some(meta) = self.known_metadata_of(&engine, info_hash).await else {
            return Ok(false);
        };
        engine.check_paths(&meta, &merged, paths).await?;
        Ok(true)
    }

    pub(super) async fn discard_torrent_engine(&self) {
        *self.torrent_engine.write().await = None;
        self.torrent_ids.write().await.clear();
        // The ids of a new engine start over
        self.torrent_upload_bases.lock().clear();
    }

    pub(super) async fn torrent_target(&self, gid: &str) -> Option<(TorrentEngine, usize)> {
        let tid = self.torrent_ids.read().await.get(gid).copied()?;
        let te = self.torrent_engine.read().await.clone()?;
        Some((te, tid))
    }

    pub(super) async fn torrent_targets<'a>(
        &self,
        gids: impl IntoIterator<Item = &'a String>,
    ) -> Option<(TorrentEngine, Vec<usize>)> {
        let tids: Vec<usize> = {
            let ids = self.torrent_ids.read().await;
            gids.into_iter()
                .filter_map(|g| ids.get(g).copied())
                .collect()
        };
        let te = self.torrent_engine.read().await.clone()?;
        Some((te, tids))
    }

    pub(super) async fn announce_running_torrent(&self, gid: &str) {
        let tasks = self.tasks.read().await;
        let task = tasks
            .iter()
            .find(|t| t.gid == gid && t.status == TaskStatus::Active);
        if task.is_some_and(|task| !task.rechecks_finished_files()) {
            self.send_download_start(gid);
        } else {
            self.signal_task_list_change();
        }
    }

    pub(super) async fn torrent_is_private(&self, gid: &str) -> bool {
        let tid = self.torrent_ids.read().await.get(gid).copied();
        if let Some(tid) = tid {
            if let Some(engine) = self.torrent_engine.read().await.clone() {
                return engine.private_tracker_tiers(tid).is_some();
            }
        }
        let info_hash = self
            .tasks
            .read()
            .await
            .iter()
            .find(|task| task.gid == gid)
            .and_then(|task| task.info_hash.clone());
        let Some(path) = info_hash.and_then(|hash| self.saved_torrent_path(&hash)) else {
            return false;
        };
        tokio::fs::read(path)
            .await
            .ok()
            .and_then(|data| risuko_bt::parse_torrent(&data).ok())
            .is_some_and(|meta| meta.info.private)
    }

    pub(super) async fn is_torrent(&self, gid: &str) -> bool {
        let tasks = self.tasks.read().await;
        tasks
            .iter()
            .any(|t| t.gid == gid && t.kind == TaskKind::Torrent)
    }

    pub(super) async fn drop_torrent_engine_entry(&self, gid: &str) {
        self.torrent_upload_bases.lock().remove(gid);
        let tid = {
            let tid_guard = self.torrent_ids.read().await;
            tid_guard.get(gid).copied()
        };
        let Some(tid) = tid else { return };

        let te = self.torrent_engine.read().await.clone();
        if let Some(te) = te {
            if let Err(e) = te.remove(tid, false).await {
                tracing::warn!(
                    "[task:{}] failed to drop torrent engine entry (id={}): {}",
                    gid,
                    tid,
                    e
                );
                return;
            }
        }

        self.torrent_ids.write().await.remove(gid);
    }
}

#[cfg(test)]
mod tests;
