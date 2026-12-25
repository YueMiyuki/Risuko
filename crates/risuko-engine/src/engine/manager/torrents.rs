use super::*;

pub(super) async fn owner_of_torrent(
    torrent_ids: &RwLock<HashMap<String, usize>>,
    tasks: &RevLock,
    gid: &str,
    torrent_id: usize,
) -> Option<String> {
    let ids = torrent_ids.read().await;
    let tasks = tasks.read().await;
    let owner = tasks.iter().find(|t| {
        t.gid != gid && t.status != TaskStatus::Removed && ids.get(&t.gid) == Some(&torrent_id)
    });
    owner.map(|t| t.gid.clone())
}

pub(super) fn seeds_in_place(options: &Map<String, Value>) -> bool {
    options.get(SEED_IN_PLACE_KEY).and_then(Value::as_bool) == Some(true)
}

pub(super) struct TorrentStart {
    pub(super) options: Map<String, Value>,
    pub(super) known_files: KnownFiles,
    pub(super) initial_owned_files: Vec<usize>,
    pub(super) checks_paths: bool,
}

impl TorrentStart {
    // Read while the lock on new torrents is held, options change under it too
    pub(super) fn of(task: &DownloadTask, engine_options: &EngineOptions) -> Self {
        let options = engine_options.merge_task_options(&task.options);
        Self {
            known_files: task.known_files(),
            initial_owned_files: task.bt_initialized_files.clone(),
            checks_paths: task.needs_path_check() && !seeds_in_place(&options),
            options,
        }
    }
}

fn adopt_earlier_layout(meta: &risuko_bt::TorrentMeta, options: &Map<String, Value>) -> usize {
    if seeds_in_place(options) {
        return 0;
    }
    torrent::adopt_legacy_disk_names(meta, options)
        + torrent::adopt_stripped_v2_layout(meta, options)
}

pub(crate) fn saved_torrent_path_in(config_dir: &Path, info_hash: &str) -> Option<PathBuf> {
    if info_hash.is_empty() || !info_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(
        config_dir
            .join("torrents")
            .join(format!("{}.torrent", info_hash.to_ascii_lowercase())),
    )
}

pub(super) fn torrent_runs_elsewhere(
    tasks: &[DownloadTask],
    torrent_ids: &HashMap<String, usize>,
    updating: &HashSet<String>,
    gid: &str,
    info_hash: &str,
) -> bool {
    tasks.iter().any(|t| {
        t.gid != gid
            && t.kind == TaskKind::Torrent
            && (t.status == TaskStatus::Active
                || torrent_ids.contains_key(&t.gid)
                || is_being_checked(t, updating))
            && (t.info_hash.as_deref()).is_some_and(|h| h.eq_ignore_ascii_case(info_hash))
    })
}

#[derive(Clone, Copy)]
pub(super) struct TorrentUploadBase {
    torrent_id: usize,
    base: u64,
    last: u64,
}

fn upload_total(base: &mut u64, last: &mut u64, counter: u64) -> u64 {
    if counter < *last {
        *base = base.saturating_add(*last);
    }
    *last = counter;
    base.saturating_add(counter)
}

pub(super) fn sync_peer_infos(
    target: &mut Vec<PeerInfo>,
    peers: &[torrent::PeerSnapshot],
    num_pieces: u32,
) {
    *target = peers
        .iter()
        .map(|p| {
            let percent = if p.seeder {
                100
            } else if num_pieces > 0 {
                let full_bytes = (num_pieces / 8) as usize;
                let mut ones: u64 = p.bitfield[..full_bytes.min(p.bitfield.len())]
                    .iter()
                    .map(|b| u64::from(b.count_ones()))
                    .sum();
                let trailing_bits = num_pieces % 8;
                if trailing_bits > 0 {
                    if let Some(&b) = p.bitfield.get(full_bytes) {
                        let mask = 0xffu8 << (8 - trailing_bits);
                        ones += u64::from((b & mask).count_ones());
                    }
                }
                (ones * 100 / num_pieces as u64) as u8
            } else {
                0
            };
            PeerInfo {
                ip: p.addr.ip().to_string(),
                port: p.addr.port().to_string(),
                percent,
                am_choking: p.am_choking.to_string(),
                peer_choking: p.peer_choking.to_string(),
                seeder: p.seeder.to_string(),
                peer_id: p
                    .peer_id
                    .map(|id| {
                        percent_encoding::percent_encode(&id, percent_encoding::NON_ALPHANUMERIC)
                            .to_string()
                    })
                    .unwrap_or_default(),
                peer_client_name: p.client.clone().unwrap_or_default(),
                am_interested: p.am_interested.to_string(),
                peer_interested: p.peer_interested.to_string(),
                download_speed: p.dl_speed,
                upload_speed: p.up_speed,
                downloaded: p.downloaded,
                uploaded: p.uploaded,
                progress: p.progress,
                incoming: p.incoming,
                snubbed: p.snubbed,
                handshaking: false,
                optimistic_unchoke: p.optimistic_unchoke,
                bitfield: String::new(),
                raw_bitfield: p.bitfield.clone(),
            }
        })
        .collect();
}

pub(super) fn sync_torrent_metadata(
    task: &mut DownloadTask,
    stats: &torrent::TorrentStats,
    bt_create_subfolder_default: bool,
) {
    if let Some(ref meta) = stats.metadata {
        task.piece_length = meta.piece_length;
        task.num_pieces = meta.num_pieces;
        if task.bt_comment.is_none() {
            task.bt_comment = meta.comment.clone();
        }
        if task.bt_creation_date.is_none() {
            task.bt_creation_date = meta.creation_date;
        }
        if task.bt_announce_list.is_empty() {
            task.bt_announce_list = meta.announce_list.clone();
        }
    }

    if task.bt_name.is_none() {
        if let Some(ref name) = stats.name {
            task.bt_name = Some(name.clone());
        }
    }

    if let Some(ref file_details) = stats.file_details {
        let torrent_name = task.bt_name.as_deref().unwrap_or("");
        let create_subfolder = task
            .options
            .get("bt-create-subfolder")
            .and_then(crate::engine::options::json_bool)
            .unwrap_or(bt_create_subfolder_default);
        let base_dir =
            if let Some(resolved_root) = stats.resolved_root.as_ref().filter(|s| !s.is_empty()) {
                resolved_root.clone()
            } else if torrent_name.is_empty() || stats.single_file_mode || !create_subfolder {
                task.dir.clone()
            } else {
                format!("{}/{}", task.dir, torrent::disk_component(torrent_name))
            };

        let select_file = task.options.get("select-file").and_then(|v| v.as_str());
        let sig = torrent_files_signature(&base_dir, select_file, file_details.len());
        let cached = task
            .bt_files_cache
            .filter(|(s, _)| *s == sig)
            .filter(|_| task.files.len() == file_details.len());
        let (selected_total, selected_completed, has_selection) = if let Some((_, has_selection)) =
            cached
        {
            let (t, c) =
                refresh_torrent_file_progress(&mut task.files, file_details, &stats.file_progress);
            (t, c, has_selection)
        } else {
            let selected_indices = select_file
                .and_then(torrent::parse_select_file)
                .and_then(|indices| torrent::selection_within(indices, file_details.len()));
            let (t, c) = sync_torrent_files(
                &mut task.files,
                file_details,
                &stats.file_progress,
                &base_dir,
                selected_indices.as_ref(),
            );
            task.bt_files_cache = Some((sig, selected_indices.is_some()));
            (t, c, selected_indices.is_some())
        };

        if has_selection {
            task.total_length = selected_total;
            task.completed_length = selected_completed;
        }
    } else if task.files.is_empty() {
        if let Some(ref name) = stats.name {
            task.files = vec![DownloadFile {
                index: "1".to_string(),
                path: format!("{}/{}", task.dir, torrent::disk_component(name)),
                length: stats.total_bytes.to_string(),
                completed_length: stats.downloaded_bytes.to_string(),
                selected: "true".to_string(),
                uris: Vec::new(),
            }];
        }
    } else {
        if let Some(f) = task.files.first_mut() {
            f.length = stats.total_bytes.to_string();
            f.completed_length = stats.downloaded_bytes.to_string();
        }
    }
}

pub(super) fn describe_new_torrent(
    task: &mut DownloadTask,
    stats: Option<torrent::TorrentStats>,
    options: &Map<String, Value>,
) {
    let Some(stats) = stats.filter(|_| task.files.is_empty()) else {
        return;
    };
    let create_subfolder = options
        .get("bt-create-subfolder")
        .and_then(json_bool)
        .unwrap_or(true);
    task.total_length = stats.total_bytes;
    sync_torrent_metadata(task, &stats, create_subfolder);
}

fn torrent_files_signature(base_dir: &str, select_file: Option<&str>, file_count: usize) -> u64 {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut h = DefaultHasher::new();
    base_dir.hash(&mut h);
    select_file.hash(&mut h);
    file_count.hash(&mut h);
    h.finish()
}

fn refresh_torrent_file_progress(
    target: &mut [DownloadFile],
    file_details: &[torrent::TorrentFileInfo],
    file_progress: &[u64],
) -> (u64, u64) {
    use std::fmt::Write;
    let mut selected_total = 0;
    let mut selected_completed = 0;
    for (f, fd) in target.iter_mut().zip(file_details) {
        let completed = file_progress.get(fd.torrent_index).copied().unwrap_or(0);
        f.completed_length.clear();
        let _ = write!(f.completed_length, "{completed}");
        if f.selected == "true" {
            selected_total += fd.length;
            selected_completed += completed;
        }
    }
    (selected_total, selected_completed)
}

fn sync_torrent_files(
    target: &mut Vec<DownloadFile>,
    file_details: &[torrent::TorrentFileInfo],
    file_progress: &[u64],
    base_dir: &str,
    selected_indices: Option<&std::collections::HashSet<usize>>,
) -> (u64, u64) {
    let mut selected_total = 0;
    let mut selected_completed = 0;
    *target = file_details
        .iter()
        .map(|fd| {
            let completed = file_progress.get(fd.torrent_index).copied().unwrap_or(0);
            let is_selected = selected_indices.is_none_or(|set| set.contains(&fd.index));
            if is_selected {
                selected_total += fd.length;
                selected_completed += completed;
            }
            DownloadFile {
                index: (fd.index + 1).to_string(),
                path: format!("{}/{}", base_dir, torrent::disk_path(&fd.path)),
                length: fd.length.to_string(),
                completed_length: completed.to_string(),
                selected: is_selected.to_string(),
                uris: Vec::new(),
            }
        })
        .collect();

    (selected_total, selected_completed)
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
        let gid = generate_gid();
        let out = options
            .get("out")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let filename_hint = if out.is_empty() {
            "download.torrent".to_string()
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

        let mut paths = self.new_torrent_paths(&gid);
        paths.checks_files = !matches!(known_files, KnownFiles::Complete(_));
        // Whoever holds the lock on new torrents reads the engine as well
        let engine = self.torrent_engine.read().await.clone();
        let add_result = match &engine {
            Some(engine) => {
                let added = engine.add_verified_torrent_bytes(
                    &torrent_data,
                    &merged,
                    known_files,
                    Vec::new(),
                    Some(&mut paths),
                );
                Some(added.await)
            }
            None => None,
        };
        match add_result {
            Some(Ok(handle)) => {
                tracing::info!(
                    "Torrent task {} added: id={}, info_hash={:?}",
                    gid,
                    handle.id,
                    handle.info_hash
                );
                if handle.already_managed {
                    let owner =
                        owner_of_torrent(&self.torrent_ids, &self.tasks, &gid, handle.id).await;
                    if let Some(owner) = owner {
                        return Err(format!(
                            "InfoHash {} {ALREADY_REGISTERED} {owner}",
                            handle.info_hash.as_deref().unwrap_or_default()
                        ));
                    }
                }
                task.info_hash = handle.info_hash.clone();
                self.persist_torrent_file(
                    task.info_hash.as_deref().unwrap_or_default(),
                    &torrent_data,
                )
                .await;
                self.remember_torrent_id(&gid, handle.id).await;
                task.info_hash_v2 = handle.info_hash_v2;
                task.meta_version = handle.meta_version;
                let stats = engine
                    .as_ref()
                    .and_then(|te| te.get_torrent_stats(handle.id));
                describe_new_torrent(&mut task, stats, &merged);
                task.status = TaskStatus::Active;
                if task_requests_pause(&options) {
                    if let Some(te) = &engine {
                        if let Err(e) = te.pause(handle.id).await {
                            tracing::warn!("[task:{gid}] could not pause new torrent: {e}");
                        }
                    }
                    task.status = TaskStatus::Paused;
                }
            }
            Some(Err(e)) if e.contains(PATH_CONFLICT) || e.contains(ALREADY_REGISTERED) => {
                return Err(e)
            }
            Some(Err(e)) => {
                tracing::error!("Torrent task {} failed to add: {}", gid, e);
                task.status = TaskStatus::Error;
                task.error_code = Some(classify_error(&e, "torrent").to_string());
                task.error_message = Some(e);
            }
            None => {
                tracing::error!("Torrent task {} failed: engine not available", gid);
                task.status = TaskStatus::Error;
                task.error_code =
                    Some(crate::engine::error_code::ErrorCode::ENGINE_NOT_RUNNING.to_string());
                task.error_message = Some("Torrent engine not available".to_string());
            }
        }

        let failed = task.status == TaskStatus::Error;
        self.tasks.write().await.push(task);
        self.request_save();
        self.signal_task_list_change();
        if !failed {
            self.send_download_start(&gid);
        }

        Ok(gid)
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

    pub(super) async fn known_metadata_of(
        &self,
        engine: &TorrentEngine,
        info_hash: String,
    ) -> Option<Arc<risuko_bt::TorrentMeta>> {
        let (engine, config_dir) = (engine.clone(), self.config_dir.clone());
        tokio::task::spawn_blocking(move || known_metadata(&engine, &config_dir, &info_hash))
            .await
            .ok()
            .flatten()
    }

    pub(super) fn saved_torrent_path(&self, info_hash: &str) -> Option<PathBuf> {
        saved_torrent_path_in(&self.config_dir, info_hash)
    }

    async fn persist_torrent_file(&self, info_hash: &str, data: &[u8]) {
        Self::persist_torrent_file_in(&self.config_dir, info_hash, data).await;
    }

    pub(super) async fn persist_torrent_file_in(config_dir: &Path, info_hash: &str, data: &[u8]) {
        let Some(path) = saved_torrent_path_in(config_dir, info_hash) else {
            return;
        };
        if let Some(parent) = path.parent() {
            if let Err(e) = tokio::fs::create_dir_all(parent).await {
                tracing::warn!("could not create {}: {e}", parent.display());
                return;
            }
        }
        let target = path.clone();
        let data = data.to_vec();
        let saved = tokio::task::spawn_blocking(move || {
            crate::traits::write_file_atomically(&target, &data)
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        if let Err(e) = saved {
            tracing::warn!("could not save {}: {e}", path.display());
        }
    }

    pub(super) async fn forget_saved_torrent_file(&self, gid: &str) {
        let hash = {
            let tasks = self.tasks.read().await;
            tasks
                .iter()
                .find(|t| t.gid == gid && t.kind == TaskKind::Torrent)
                .and_then(|t| t.info_hash.clone())
        };
        let Some(hash) = hash else {
            return;
        };
        let shared = self.tasks.read().await.iter().any(|t| {
            t.gid != gid
                && t.kind == TaskKind::Torrent
                && !matches!(t.status, TaskStatus::Removed)
                && t.info_hash
                    .as_deref()
                    .is_some_and(|other| other.eq_ignore_ascii_case(&hash))
        });
        if shared {
            return;
        }
        if let Some(path) = self.saved_torrent_path(&hash) {
            tokio::fs::remove_file(path).await.ok();
        }
    }

    pub(super) async fn restore_saved_torrent_files(&self) {
        let candidates: Vec<(String, String)> = {
            let torrent_ids = self.torrent_ids.read().await;
            let tasks = self.tasks.read().await;
            let updating = self.updating_tasks.lock();
            tasks
                .iter()
                .filter(|task| {
                    task.kind == TaskKind::Torrent
                        && task.status == TaskStatus::Active
                        && task.info_hash.as_ref().is_some_and(|h| !h.is_empty())
                        && !torrent_ids.contains_key(&task.gid)
                        && !updating.contains(&task.gid)
                        && !task.uris.iter().any(|uri| torrent::is_magnet_uri(uri))
                })
                .map(|task| (task.gid.clone(), task.info_hash.clone().unwrap_or_default()))
                .collect()
        };
        for (gid, info_hash) in candidates {
            let Some(path) = self.saved_torrent_path(&info_hash) else {
                continue;
            };
            let data = match tokio::fs::read(&path).await {
                Ok(data) => data,
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                    self.fail_torrent_restore(
                        &gid,
                        "Saved torrent file is missing; add the torrent again".to_string(),
                    )
                    .await;
                    continue;
                }
                Err(_) => continue,
            };
            let Some(engine) = self.torrent_engine.read().await.clone() else {
                return;
            };
            let started = match torrent::parse_torrent_file(&data) {
                Ok(meta) => {
                    self.start_known_torrent(&gid, &engine, Arc::new(meta))
                        .await
                }
                Err(e) => Err(e),
            };
            if let Err(e) = started {
                self.fail_torrent_restore(&gid, e).await;
            }
        }
    }

    pub(super) async fn start_known_torrent(
        &self,
        gid: &str,
        engine: &TorrentEngine,
        meta: Arc<risuko_bt::TorrentMeta>,
    ) -> Result<(), String> {
        let current_start = async || {
            let tasks = self.tasks.read().await;
            let task = tasks.iter().find(|t| t.gid == gid)?;
            matches!(task.status, TaskStatus::Active | TaskStatus::Paused).then_some(())?;
            Some(TorrentStart::of(task, &*self.options.read().await))
        };
        let Some(start) = current_start().await else {
            return Ok(());
        };
        let earlier = meta.clone();
        let moved =
            tokio::task::spawn_blocking(move || adopt_earlier_layout(&earlier, &start.options))
                .await
                .ok();
        if let Some(moved) = moved.filter(|moved| *moved > 0) {
            tracing::info!("[task:{gid}] moved {moved} file(s) out of an earlier layout");
        }

        let mut paths = self.new_torrent_paths(gid);
        paths.hold().await;
        let Some(start) = current_start().await else {
            return Ok(());
        };
        // The engine would take a finished torrent away from the task that has it
        let is_loaded_elsewhere = {
            let info_hash = meta.info_hash.to_hex();
            let torrent_ids = self.torrent_ids.read().await;
            let tasks = self.tasks.read().await;
            let updating = self.updating_tasks.lock();
            tasks.iter().any(|t| {
                t.gid != gid
                    && (torrent_ids.contains_key(&t.gid) || is_being_checked(t, &updating))
                    && (t.info_hash.as_deref()).is_some_and(|h| h.eq_ignore_ascii_case(&info_hash))
            })
        };
        if is_loaded_elsewhere {
            return Err("InfoHash is already registered".to_string());
        }
        let known_files = if moved == Some(0) {
            start.known_files
        } else {
            KnownFiles::Unchecked
        };
        let handle = engine
            .add_known_torrent(
                Arc::unwrap_or_clone(meta),
                &start.options,
                known_files,
                start.initial_owned_files,
                start.checks_paths.then_some(&mut paths),
            )
            .await?;
        tracing::info!("[task:{gid}] re-added saved torrent as id={}", handle.id);
        self.attach_torrent(gid, engine, handle.id).await;
        Ok(())
    }

    async fn attach_torrent(&self, gid: &str, engine: &TorrentEngine, torrent_id: usize) {
        self.stamp_attempts.lock().remove(gid);
        if let Some(task) = self.tasks.write().await.iter_mut().find(|t| t.gid == gid) {
            task.forget_known_files();
            task.bt_paths_unchecked = false;
        }
        self.remember_torrent_id(gid, torrent_id).await;
        let status = {
            let tasks = self.tasks.read().await;
            tasks.iter().find(|t| t.gid == gid).map(|t| t.status)
        };
        match status {
            Some(TaskStatus::Active) => {}
            Some(TaskStatus::Paused) => {
                engine.pause(torrent_id).await.ok();
            }
            _ => {
                self.torrent_ids.write().await.remove(gid);
                engine.remove(torrent_id, false).await.ok();
            }
        }
    }

    pub(super) async fn fail_torrent_restore(&self, gid: &str, error: String) {
        tracing::warn!("[task:{gid}] re-adding saved torrent failed: {error}");
        let mut tasks = self.tasks.write().await;
        if let Some(task) = tasks
            .iter_mut()
            .find(|t| t.gid == gid && t.status == TaskStatus::Active)
        {
            task.status = TaskStatus::Error;
            task.error_code = Some(classify_error(&error, "torrent").to_string());
            task.error_message = Some(error);
            task.download_speed = 0;
            pause_seed_clock(task, crate::engine::util::now_ms());
            self.events.send(EngineEvent::DownloadError {
                gid: gid.to_string(),
            });
        }
    }

    pub(super) async fn discard_torrent_engine(&self) {
        *self.torrent_engine.write().await = None;
        self.torrent_ids.write().await.clear();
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

    async fn remember_torrent_id(&self, gid: &str, torrent_id: usize) {
        Self::remember_torrent_id_in(
            &self.torrent_engine,
            &self.torrent_ids,
            &self.tasks,
            gid,
            torrent_id,
        )
        .await;
    }

    pub(super) async fn remember_torrent_id_in(
        torrent_engine: &Arc<RwLock<Option<TorrentEngine>>>,
        torrent_ids: &Arc<RwLock<HashMap<String, usize>>>,
        tasks: &Arc<RevLock>,
        gid: &str,
        torrent_id: usize,
    ) {
        let managed: Option<HashSet<usize>> = {
            let te = torrent_engine.read().await;
            te.as_ref().map(|te| {
                te.list_managed_torrents()
                    .into_iter()
                    .map(|(id, _)| id)
                    .collect()
            })
        };
        let dropped: Vec<String> = {
            let mut ids = torrent_ids.write().await;
            let dropped = if let Some(managed) = managed.as_ref() {
                let dropped: Vec<String> = ids
                    .iter()
                    .filter(|(mapped_gid, tid)| *mapped_gid != gid && !managed.contains(tid))
                    .map(|(mapped_gid, _)| mapped_gid.clone())
                    .collect();
                ids.retain(|mapped_gid, tid| mapped_gid == gid || managed.contains(tid));
                dropped
            } else {
                Vec::new()
            };
            ids.insert(gid.to_string(), torrent_id);
            dropped
        };
        if dropped.is_empty() {
            return;
        }
        let mut tasks = tasks.write().await;
        for task in tasks.iter_mut() {
            if dropped.iter().any(|g| g == &task.gid) && task.status == TaskStatus::Active {
                clear_seeding(task);
                task.status = TaskStatus::Complete;
                task.download_speed = 0;
            }
        }
    }

    pub(super) fn torrent_upload_total(
        &self,
        task: &DownloadTask,
        torrent_id: usize,
        counter: u64,
    ) -> u64 {
        let fresh = TorrentUploadBase {
            torrent_id,
            base: task.upload_length,
            last: 0,
        };
        let mut bases = self.torrent_upload_bases.lock();
        let entry = bases.entry(task.gid.clone()).or_insert(fresh);
        if entry.torrent_id != torrent_id {
            *entry = fresh;
        }
        upload_total(&mut entry.base, &mut entry.last, counter)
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
