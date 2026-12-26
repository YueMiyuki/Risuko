use super::*;

pub(super) fn changes_limits(options: &Map<String, Value>) -> bool {
    let limits = ["max-download-limit", "max-upload-limit"];
    limits.iter().any(|key| options.contains_key(*key))
}

impl TaskManager {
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
            refuse_torrent_layout(
                opts.contains_key("dir"),
                opts.contains_key("out"),
                opts.contains_key("bt-create-subfolder"),
            )?;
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
        let changes_limits = changes_limits(&opts);

        let mut tasks = self.tasks.write().await;
        let task = tasks
            .iter_mut()
            .find(|t| t.gid == gid)
            .ok_or_else(|| format!("GID {gid} not found"))?;
        task.bt_paths_unchecked |= unchecked;
        let stop_seeding = self.set_task_options(task, opts);
        let shows_selection = match task.kind {
            TaskKind::Torrent => true,
            TaskKind::Metalink => task.status != TaskStatus::Active,
            _ => false,
        };
        if reselect.is_some() && shows_selection && !task.files.is_empty() {
            apply_select_file(&mut task.files, &task.options);
            metalink_rollup_totals(task);
        }
        let task_options = changes_limits.then(|| task.options.clone());
        drop(tasks);
        drop(paths);
        self.signal_task_list_change();

        // Only now, so that no torrent engine lock is taken inside the task lock
        if let Some(task_options) = task_options {
            self.apply_task_limits(gid, &task_options).await;
        }
        if stop_seeding {
            self.workers.stop(gid);
            if let Some((te, tid)) = self.torrent_target(gid).await {
                te.pause(tid).await.ok();
            }
        }
        if let (true, Some(selection)) = (is_torrent, reselect) {
            self.apply_torrent_selection(gid, &selection).await;
        }
        Ok(())
    }

    // Says whether a task that was seeding has to stop
    fn set_task_options(&self, task: &mut DownloadTask, mut opts: Map<String, Value>) -> bool {
        if matches!(task.kind, TaskKind::Ed2k | TaskKind::Torrent) {
            normalize_seed_limits(&mut opts, Some(&task.options));
        }
        let asks_to_stop = requests_stop_seeding(&opts, &task.options);
        let stop_seeding = task.seeder && asks_to_stop;
        if stop_seeding {
            finish_seeding(task, &self.events);
        }
        if let Some(before) = task.bt_recheck.as_mut().filter(|before| before.seeding) {
            if asks_to_stop {
                *before = BeforeCheck {
                    status: TaskStatus::Complete,
                    seeding: false,
                };
            }
        }
        task.options.extend(opts);
        stop_seeding
    }

    pub(super) async fn apply_task_limits(&self, gid: &str, task_options: &Map<String, Value>) {
        let merged = self.options.read().await.merge_task_options(task_options);
        let download = super::torrent::task_limit(&merged, "max-download-limit");
        let upload = super::torrent::task_limit(&merged, "max-upload-limit");
        self.workers.set_limits(gid, download, upload);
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
