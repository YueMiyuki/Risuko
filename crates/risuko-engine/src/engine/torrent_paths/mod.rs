mod conflict;
mod folders;
mod layout;
#[cfg(test)]
mod tests;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use risuko_bt::storage::FileSet;
use risuko_bt::TorrentMeta;
use tokio::sync::{Mutex, OwnedMutexGuard, Semaphore};

use self::conflict::{file_names, taken_path, torrents_with_a_name_of};
use self::folders::folder_keys;
use self::layout::Layout;
use super::manager::{saved_torrent_path_in, RevLock};
use super::part_claim::{fold_component, normalized_path_key};
use super::task::{DownloadTask, TaskStatus};
use super::torrent::TorrentEngine;

pub(crate) const PATH_CONFLICT: &str =
    "Another torrent in the list already uses this path for a different file";
pub(crate) const ALREADY_REGISTERED: &str = "is already registered by task";
const DISK_ANSWER_LIMIT: Duration = Duration::from_secs(5);
// For all adds together, since a lookup on a drive that is gone keeps its thread until the drive answers
static FOLDER_LOOKUPS: Semaphore = Semaphore::const_new(32);

// The engine does not know a torrent whose check still waits for the drive
pub(crate) fn is_being_checked(task: &DownloadTask, updating: &HashSet<String>) -> bool {
    task.status != TaskStatus::Removed && updating.contains(&task.gid)
}

pub(crate) struct NewTorrentPaths {
    tasks: Arc<RevLock>,
    updating_tasks: Arc<risuko_util::sync::Mutex<HashSet<String>>>,
    config_dir: PathBuf,
    gid: String,
    pub(super) checks_files: bool,
    adds: Arc<Mutex<()>>,
    held: Option<OwnedMutexGuard<()>>,
}

impl NewTorrentPaths {
    pub(super) fn new(
        tasks: Arc<RevLock>,
        updating_tasks: Arc<risuko_util::sync::Mutex<HashSet<String>>>,
        config_dir: PathBuf,
        gid: String,
        adds: Arc<Mutex<()>>,
    ) -> Self {
        Self {
            tasks,
            updating_tasks,
            config_dir,
            gid,
            checks_files: true,
            adds,
            held: None,
        }
    }

    // Kept until the new torrent is in the list, or two at once would both pass
    pub(crate) async fn hold(&mut self) {
        if self.held.is_none() {
            self.held = Some(self.adds.clone().lock_owned().await);
        }
    }

    pub(crate) async fn check(
        &mut self,
        engine: &TorrentEngine,
        meta: &TorrentMeta,
        root: &Path,
        only_files: Option<&[usize]>,
    ) -> Result<(), String> {
        self.hold().await;
        let info_hash = meta.info_hash.to_hex();
        let files = FileSet::from_meta(&meta.info, root);
        let listed = {
            let tasks = self.tasks.read().await;
            if let Some(owner) = self.other_checked_task(&tasks, &info_hash) {
                return Err(format!("InfoHash {info_hash} {ALREADY_REGISTERED} {owner}"));
            }
            if !self.checks_files {
                return Ok(());
            }
            torrents_with_a_name_of(&files, &info_hash, &tasks, &self.gid)
        };
        if listed.is_empty() {
            return Ok(());
        }
        let listed_paths = || {
            let files = listed.iter().flat_map(|torrent| &torrent.files);
            files.map(|file| file.path.as_path())
        };
        let names = file_names(listed_paths());
        let is_listed = |path: &&Path| {
            let name = path.file_name().map(fold_component);
            name.is_some_and(|name| names.contains(&name))
        };
        let own_paths = files.files().iter().map(|file| file.path.as_path());
        let folders = own_paths
            .filter(is_listed)
            .chain(listed_paths())
            .filter_map(|path| path.parent().map(Path::to_path_buf))
            .collect();
        let folders = folder_keys(
            folders,
            DISK_ANSWER_LIMIT,
            &FOLDER_LOOKUPS,
            normalized_path_key,
        )
        .await;

        let new = Layout::new(Arc::new(meta.clone()), root);
        let selected: Option<HashSet<usize>> =
            only_files.map(|files| files.iter().copied().collect());
        let (engine, config_dir) = (engine.clone(), self.config_dir.clone());
        let taken = tokio::task::spawn_blocking(move || {
            taken_path(&new, selected.as_ref(), &listed, &folders, |hash| {
                known_metadata(&engine, &config_dir, hash)
            })
        });
        let taken = tokio::time::timeout(DISK_ANSWER_LIMIT, taken)
            .await
            .map_err(|_| format!("The disk of {} does not answer", root.display()))?
            .map_err(|e| e.to_string())?;
        match taken {
            None => Ok(()),
            Some(path) => Err(format!(
                "{PATH_CONFLICT}: {}. Choose another folder, or remove that torrent from the list first",
                path.display()
            )),
        }
    }

    fn other_checked_task(&self, tasks: &[DownloadTask], info_hash: &str) -> Option<String> {
        let updating = self.updating_tasks.lock();
        let owner = tasks.iter().find(|task| {
            task.gid != self.gid
                && is_being_checked(task, &updating)
                && (task.info_hash.as_deref()).is_some_and(|h| h.eq_ignore_ascii_case(info_hash))
        });
        owner.map(|task| task.gid.clone())
    }

    pub(crate) fn release(&mut self) {
        self.held = None;
    }
}

pub(crate) fn known_metadata(
    engine: &TorrentEngine,
    config_dir: &Path,
    info_hash: &str,
) -> Option<Arc<TorrentMeta>> {
    engine.loaded_metadata(info_hash).or_else(|| {
        let data = std::fs::read(saved_torrent_path_in(config_dir, info_hash)?).ok()?;
        risuko_bt::parse_torrent(&data).ok().map(Arc::new)
    })
}
