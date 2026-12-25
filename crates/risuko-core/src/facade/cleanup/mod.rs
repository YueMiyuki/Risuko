use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use risuko_bt::storage::parts_dir_for;
use risuko_engine::engine;
use risuko_engine::engine::manager::{seeds_in_place, TaskManager};
use risuko_engine::engine::task::{
    without_part_suffix, DownloadFile, DownloadTask, TaskKind, TaskStatus,
};

mod paths;
mod trash;

use paths::{folders_above, own_folder, own_paths, torrent_copies};
use trash::Trash;

struct CleanupTarget {
    path: String,
    // A torrent writes under the names it lists, and one of those can end in .part
    has_part_file: bool,
    final_name: FinalName,
}

enum FinalName {
    Own,
    OwnIfAsLong(u64),
    NotOwn,
}

impl CleanupTarget {
    fn clean_path(&self) -> &str {
        let path = self.path.trim();
        if self.has_part_file {
            without_part_suffix(path)
        } else {
            path
        }
    }

    fn part_path(&self) -> Option<PathBuf> {
        let part = || format!("{}.part", self.clean_path()).into();
        self.has_part_file.then(part)
    }

    fn owns_final_name(&self) -> bool {
        match self.final_name {
            FinalName::Own => true,
            FinalName::OwnIfAsLong(length) => {
                std::fs::metadata(&self.path).is_ok_and(|file| file.len() == length)
            }
            FinalName::NotOwn => false,
        }
    }
}

pub(super) struct FileCleanup {
    replaces_files: bool,
    created_at: u64,
    info_hash: Option<String>,
    torrent_copies: Vec<PathBuf>,
    targets: Vec<CleanupTarget>,
    usenet_files: Vec<PathBuf>,
    root_folder: Option<PathBuf>,
    // Pieces of files that were not wanted, which end in a file that is
    part_folders: Vec<PathBuf>,
    empty_subdirs: Vec<PathBuf>,
}

impl FileCleanup {
    fn claimed(&self) -> engine::DeletedDownload {
        let files = self.targets.iter().map(|target| target.path.clone());
        let folder = self.root_folder.iter();
        let folder = folder.map(|folder| folder.to_string_lossy().into_owned());
        engine::DeletedDownload {
            replaces_files: self.replaces_files,
            created_at: self.created_at,
            info_hash: self.info_hash.clone(),
            paths: files.chain(folder).collect(),
        }
    }
}

// What a task has reached, which stopping it can take away again
#[derive(Clone, Copy, Default)]
pub(super) struct Reached {
    is_finished: bool,
    has_files: bool,
}

impl Reached {
    pub(super) fn by(task: &DownloadTask) -> Self {
        Self {
            is_finished: task.status == TaskStatus::Complete
                || task.seeder
                || task.completed_before_remove,
            has_files: task.kind != TaskKind::Torrent || task.has_initialized_bt_files(),
        }
    }
}

pub(super) fn plan_file_cleanup(task: &DownloadTask, before: Reached) -> FileCleanup {
    let now = Reached::by(task);
    let is_finished = before.is_finished || now.is_finished;
    let has_files = before.has_files || now.has_files;
    let is_torrent = task.kind == TaskKind::Torrent;
    // Most kinds take the final name only when they finish, so until then that file is not theirs
    let final_name = |file: &DownloadFile| match task.kind {
        _ if !has_files => FinalName::NotOwn,
        _ if is_finished || is_torrent => FinalName::Own,
        TaskKind::Media if task.completed_length > 0 => FinalName::Own,
        TaskKind::Usenet if file.has_all_bytes() => FinalName::Own,
        // A list of v2.1.0 can name a file of the user that was there before
        TaskKind::Metalink if file.has_all_bytes() => FinalName::OwnIfAsLong(file.length),
        _ => FinalName::NotOwn,
    };
    let mut final_names: HashMap<&str, FinalName> = task
        .files
        .iter()
        .map(|file| (file.path.trim(), final_name(file)))
        .collect();
    let paths = own_paths(task, is_finished);
    let usenet_files: Vec<PathBuf> = match task.kind {
        TaskKind::Usenet => paths.iter().map(PathBuf::from).collect(),
        _ => Vec::new(),
    };
    let usenet_parts = usenet_files.iter().map(|path| CleanupTarget {
        path: engine::usenet_partial_path(path)
            .to_string_lossy()
            .into_owned(),
        has_part_file: true,
        final_name: FinalName::NotOwn,
    });
    let targets = paths
        .iter()
        .map(|path| CleanupTarget {
            path: path.clone(),
            has_part_file: !is_torrent,
            final_name: (final_names.remove(path.as_str())).unwrap_or(FinalName::NotOwn),
        })
        .chain(usenet_parts)
        .collect();
    let has_folders = has_files && (is_torrent || paths.len() > 1);
    let empty_subdirs = if has_folders {
        folders_above(&paths, &task.dir)
    } else {
        Vec::new()
    };
    let part_folders = task.info_hash.as_ref().filter(|_| is_torrent && has_files);
    let part_folders = part_folders.map(|hash| {
        let hash = hash.to_ascii_lowercase();
        let roots = empty_subdirs.iter().map(PathBuf::as_path);
        let roots = roots.chain([Path::new(task.dir.trim())]);
        roots.map(|root| parts_dir_for(root, &hash)).collect()
    });
    FileCleanup {
        // yt-dlp, Usenet, and seed-in-place torrents reuse files that are already there
        replaces_files: is_finished
            && has_files
            && !seeds_in_place(&task.options)
            && !matches!(task.kind, TaskKind::Media | TaskKind::Usenet),
        created_at: task.created_at,
        info_hash: task.info_hash.clone(),
        torrent_copies: torrent_copies(task),
        targets,
        usenet_files,
        root_folder: own_folder(task).filter(|_| is_torrent && has_files),
        part_folders: part_folders.unwrap_or_default(),
        empty_subdirs,
    }
}

pub(super) async fn delete_task_files(
    mgr: Arc<TaskManager>,
    gids: &[String],
    cleanups: Vec<FileCleanup>,
) -> Option<String> {
    if cleanups.is_empty() {
        return None;
    }
    let deleted = engine::DeletedTasks {
        gids: gids.to_vec(),
        downloads: cleanups.iter().map(FileCleanup::claimed).collect(),
    };
    let runtime = tokio::runtime::Handle::current();
    let delete = move || {
        let others = || runtime.block_on(mgr.paths_still_used(&deleted));
        Trash::new(others, trash::remove_paths).delete(&cleanups)
    };
    let deleting = tokio::task::spawn_blocking(delete).await;
    deleting.unwrap_or_else(|err| Some(err.to_string()))
}

#[cfg(test)]
mod tests;
