use super::*;

mod options;
mod patch;
mod relocate;
mod select;

use options::changes_limits;
#[cfg(test)]
pub(super) use patch::apply_task_patch;
pub(super) use patch::refresh_persisted_file_paths;
use patch::{Applied, Changes};
use relocate::Location;
use select::normalize_select_file;
pub(super) use select::{apply_select_file, selects_unfinished_files};

// An edit between looking at the task and moving what it downloaded
struct Edit {
    kind: TaskKind,
    from: Location,
    to: Location,
    applied: Applied,
    // The worker has to stop before the change reaches the task
    restart: Option<Changes>,
    guard: Option<UpdatingGuard>,
}

impl Edit {
    fn moves_partial(&self) -> bool {
        self.applied.path_changed && self.kind != TaskKind::Torrent
    }
}

impl TaskManager {
    pub async fn update_task(
        &self,
        gid: &str,
        patch: TaskPatch,
    ) -> Result<UpdateTaskOutcome, String> {
        let mut changes = Changes::parse(patch)?;
        if self.updating_tasks.lock().contains(gid) {
            return Err(format!("Task {gid} is being updated; try again"));
        }
        // A removal would delete the files where the task no longer keeps them
        let _turn = self.task_locks.lock(gid).await;
        // A torrent's file selection goes its own way, through the path checks
        let mut selection = None;
        if self.is_torrent(gid).await {
            let options = changes.options.as_mut();
            selection = options.and_then(|options| options.remove("select-file"));
        }
        if let Some(raw) = &selection {
            if let Some(wanted) = normalize_select_file(raw)? {
                let mut paths = self.new_torrent_paths(gid);
                self.check_new_selection(gid, &wanted, &mut paths).await?;
            }
        }

        let has_new_limits = changes.options.as_ref().is_some_and(changes_limits);
        let mut edit = self.stage_edit(gid, changes).await?;
        let trackers_added = self.announce_new_trackers(gid, &edit).await;
        let mut lingers = false;
        let restarted = edit.restart.is_some();
        if let Some(changes) = edit.restart.take() {
            self.apply_after_restart(gid, changes, &mut edit).await?;
        } else if edit.moves_partial() {
            if let Some(leaving) = self.workers.stop(gid) {
                lingers = !leaving.within(WORKER_EXIT_TIMEOUT).await;
            }
        }
        let mut progress_preserved = !edit.applied.primary_uri_changed;
        if edit.moves_partial() {
            if lingers {
                tracing::warn!(
                    "[task:{gid}] Partial left in {} because the previous worker had not stopped",
                    edit.from.dir
                );
                progress_preserved = false;
            } else {
                progress_preserved &= self
                    .relocate_partial(gid, edit.kind, &edit.from, &edit.to)
                    .await;
            }
        }

        if has_new_limits {
            let options = self.read_task(gid, |task| task.options.clone()).await;
            self.apply_task_limits(gid, &options.unwrap_or_default())
                .await;
        }
        if edit.guard.take().is_some() {
            self.reconcile_active_set().await;
        }
        let selected = match selection {
            Some(raw) => {
                let change = Map::from_iter([("select-file".to_string(), raw)]);
                self.change_option(gid, change).await
            }
            None => Ok(()),
        };
        self.signal_task_list_change();
        selected?;

        Ok(UpdateTaskOutcome {
            restarted,
            trackers_added,
            progress_preserved,
        })
    }

    // Checks the edit against the task and applies it, unless a worker has to stop first
    async fn stage_edit(&self, gid: &str, mut changes: Changes) -> Result<Edit, String> {
        let is_private = !changes.trackers.is_empty() && self.torrent_is_private(gid).await;
        let mut tasks = self.tasks.write().await;
        let task = tasks
            .iter_mut()
            .find(|t| t.gid == gid)
            .ok_or_else(|| format!("GID {gid} not found"))?;
        if !task.can_be_edited() {
            return Err(format!(
                "Task {gid} is finished ({}); edit is not supported",
                task.status.as_str()
            ));
        }
        let clean_name = match task.kind {
            TaskKind::Slsk => risuko_slsk::sanitize_component,
            _ => http::sanitize_filename,
        };
        changes.out = changes.out.map(|name| clean_name(&name));
        refuse_for_task(task, &changes)?;

        let mut staged = task.clone();
        let applied = changes.clone().apply_to(&mut staged);
        if is_private && !applied.added_trackers.is_empty() {
            return Err(
                "Private torrents only announce to the trackers in their metainfo".to_string(),
            );
        }
        let changes_download =
            applied.uris_changed || applied.path_changed || applied.options_need_restart;
        let needs_restart =
            task.status == TaskStatus::Active && task.kind != TaskKind::Torrent && changes_download;
        let mut edit = Edit {
            kind: task.kind,
            from: Location::of(task),
            to: Location::of(&staged),
            applied,
            restart: None,
            guard: None,
        };
        if needs_restart || edit.moves_partial() {
            edit.guard = self.mark_updating(gid);
        }
        if needs_restart {
            tracing::info!("[task:{gid}] Restarting worker to apply property edits");
            task.halt(TaskStatus::Waiting, crate::engine::util::now_ms());
            self.events.send(EngineEvent::DownloadPause {
                gid: gid.to_string(),
            });
            edit.restart = Some(changes);
        } else {
            *task = staged;
        }
        Ok(edit)
    }

    async fn apply_after_restart(
        &self,
        gid: &str,
        changes: Changes,
        edit: &mut Edit,
    ) -> Result<(), String> {
        if let Some(leaving) = self.workers.stop(gid) {
            if !leaving.within(WORKER_EXIT_TIMEOUT).await {
                let mut tasks = self.tasks.write().await;
                if let Some(task) = tasks.iter_mut().find(|t| t.gid == gid) {
                    if task.status == TaskStatus::Waiting {
                        task.status = TaskStatus::Active;
                        resume_seed_clock(task, crate::engine::util::now_ms());
                    }
                }
                return Err(format!(
                    "Timed out waiting for worker to stop after {WORKER_EXIT_TIMEOUT:?}"
                ));
            }
        }
        // Applied to the task as it is now, which keeps what changed while the worker stopped
        let mut tasks = self.tasks.write().await;
        let task = tasks
            .iter_mut()
            .find(|t| t.gid == gid)
            .ok_or_else(|| format!("GID {gid} not found"))?;
        if !task.can_be_edited() {
            return Err(format!(
                "Task {gid} finished ({}) before the edit could be applied",
                task.status.as_str()
            ));
        }
        edit.from = Location::of(task);
        edit.applied = changes.apply_to(task);
        edit.to = Location::of(task);
        Ok(())
    }

    async fn announce_new_trackers(&self, gid: &str, edit: &Edit) -> usize {
        let added = &edit.applied.added_trackers;
        if added.is_empty() {
            return 0;
        }
        let Some((engine, id)) = self.torrent_target(gid).await else {
            return added.len();
        };
        engine
            .add_trackers(id, added.clone())
            .await
            .unwrap_or_else(|e| {
                tracing::warn!("[task:{gid}] Failed to inject trackers live: {e}");
                added.len()
            })
    }
}

fn refuse_for_task(task: &DownloadTask, changes: &Changes) -> Result<(), String> {
    if let Some(uris) = changes.uris.as_ref().filter(|uris| **uris != task.uris) {
        refuse_uris(task.kind, uris)?;
    }
    if task.kind != TaskKind::Torrent {
        if changes.trackers.is_empty() {
            return Ok(());
        }
        return Err("Trackers can only be added to torrent tasks".to_string());
    }
    let option = |key| changes.options.as_ref().and_then(|o| o.get(key));
    let is_another_dir = changes.dir.as_ref().is_some_and(|dir| *dir != task.dir)
        || option("dir").is_some_and(|v| v.as_str().map(str::trim) != Some(&task.dir));
    let is_another_name = changes.out.as_ref().is_some_and(|out| *out != task.out)
        || option("out").is_some_and(|v| {
            let name = v.as_str().map(|s| http::sanitize_filename(s.trim()));
            name.as_deref() != Some(task.out.as_str())
        });
    let asks_for_layout = option("bt-create-subfolder").is_some();
    refuse_torrent_layout(is_another_dir, is_another_name, asks_for_layout)
}

// The engine already holds a torrent's files where they are
fn refuse_torrent_layout(
    is_another_dir: bool,
    is_another_name: bool,
    asks_for_layout: bool,
) -> Result<(), String> {
    if is_another_dir {
        Err("Cannot change save path on a torrent task".to_string())
    } else if is_another_name {
        Err("Cannot change the file name on a torrent task".to_string())
    } else if asks_for_layout {
        Err("Cannot change subfolder layout on a torrent task".to_string())
    } else {
        Ok(())
    }
}

fn refuse_uris(kind: TaskKind, uris: &[String]) -> Result<(), String> {
    let accepts = |uri: &String| match kind {
        TaskKind::Http | TaskKind::M3u8 | TaskKind::Media => is_supported_http_task_uri(uri),
        TaskKind::Ftp => crate::engine::ftp::is_ftp_uri(uri),
        TaskKind::Ed2k => crate::engine::ed2k::is_ed2k_uri(uri),
        TaskKind::Adc | TaskKind::Gnutella | TaskKind::G2 | TaskKind::Slsk => {
            uri_kind(uri, &Map::new()) == UriKind::LegacyP2p(kind)
        }
        TaskKind::Torrent | TaskKind::Metalink | TaskKind::Usenet => false,
    };
    match kind {
        TaskKind::Torrent => Err("Cannot change URIs on a torrent task".to_string()),
        TaskKind::Metalink | TaskKind::Usenet => {
            Err("Cannot change URIs on this task type".to_string())
        }
        _ => match uris.iter().find(|uri| !accepts(uri)) {
            Some(bad) => Err(format!("Unsupported URI scheme: {bad}")),
            None => Ok(()),
        },
    }
}

#[cfg(test)]
mod tests;
