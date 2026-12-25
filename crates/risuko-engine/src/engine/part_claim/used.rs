use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::path::{Path, PathBuf};

use super::{lexically_normalize, normalized_path_key, strip_part, PART_SUFFIX};
use crate::engine::task::{DownloadFile, DownloadTask, TaskKind, TaskStatus};
use crate::engine::{slsk, usenet_pipeline};

pub struct PathClaims {
    paths: HashSet<PathBuf>,
    unfinished: HashSet<PathBuf>,
}

#[derive(Default)]
pub struct UsedPaths {
    pub finished: Vec<String>,
    pub unfinished: Vec<String>,
    pub parts: Vec<String>,
}

impl PathClaims {
    pub fn new(used: UsedPaths) -> Self {
        let key = |path: &str| normalized_path_key(Path::new(path));
        let unfinished: HashSet<PathBuf> = used.unfinished.iter().map(|path| key(path)).collect();
        let stems = used.unfinished.iter().filter_map(|path| strip_part(path));
        let parts = used.parts.iter().map(|path| {
            let name = strip_part(path).unwrap_or(path);
            key(&format!("{name}{PART_SUFFIX}"))
        });
        let mut paths = unfinished.clone();
        paths.extend(used.finished.iter().map(|path| key(path)));
        paths.extend(stems.map(key).chain(parts));
        Self { paths, unfinished }
    }

    pub fn claims(&self, path: &Path) -> bool {
        self.paths.contains(&normalized_path_key(path))
            || strip_part(&path.to_string_lossy()).is_some_and(|stem| {
                let key = normalized_path_key(Path::new(stem));
                self.unfinished.contains(&key)
            })
    }

    pub fn claims_within(&self, folder: &Path) -> bool {
        let key = normalized_path_key(folder);
        self.claims(folder) || self.paths.iter().any(|path| path.starts_with(&key))
    }
}

enum Hold {
    Nothing,
    Part,
    Finished,
    Unfinished,
}

fn hold_on_file(task: &DownloadTask, file: &DownloadFile) -> Hold {
    let has_begun = task.status == TaskStatus::Active || task.completed_length > 0;
    match task.kind {
        _ if task.status == TaskStatus::Removed => Hold::Nothing,
        _ if task.status == TaskStatus::Complete => Hold::Finished,
        TaskKind::Torrent => {
            if task.status == TaskStatus::Error && !task.has_initialized_bt_files() {
                Hold::Nothing
            } else {
                Hold::Unfinished
            }
        }
        TaskKind::Ed2k if task.seeder => Hold::Finished,
        TaskKind::Metalink | TaskKind::Usenet if file.has_all_bytes() => Hold::Finished,
        TaskKind::Ed2k
        | TaskKind::Adc
        | TaskKind::Gnutella
        | TaskKind::G2
        | TaskKind::Usenet
        | TaskKind::Slsk => Hold::Part,
        _ if !has_begun => Hold::Nothing,
        TaskKind::Media => Hold::Unfinished,
        TaskKind::Http | TaskKind::Ftp | TaskKind::M3u8 | TaskKind::Metalink => Hold::Part,
    }
}

pub struct DeletedTasks {
    pub gids: Vec<String>,
    pub downloads: Vec<DeletedDownload>,
}

pub struct DeletedDownload {
    pub replaces_files: bool,
    pub created_at: u64,
    pub info_hash: Option<String>,
    pub paths: Vec<String>,
}

impl DeletedDownload {
    fn replaced_the_file_of(&self, task: &DownloadTask) -> bool {
        let shares_it = match (&self.info_hash, &task.info_hash) {
            (Some(mine), Some(theirs)) => !mine.eq_ignore_ascii_case(theirs),
            (None, None) => false,
            _ => true,
        };
        self.replaces_files && task.created_at < self.created_at && !shares_it
    }
}

impl DeletedTasks {
    pub(crate) fn paths_still_used(&self, tasks: &[DownloadTask]) -> UsedPaths {
        let final_name = |path: &str| {
            let name = strip_part(path).unwrap_or(path);
            lexically_normalize(Path::new(name))
        };
        let mut deleted: HashMap<PathBuf, Vec<&DeletedDownload>> = HashMap::new();
        for download in &self.downloads {
            for path in &download.paths {
                deleted.entry(final_name(path)).or_default().push(download);
            }
        }
        let deleted_names: HashSet<&OsStr> = deleted.keys().filter_map(|p| p.file_name()).collect();
        let shares_a_name = |path: &Path| {
            let mut parts = path.components();
            parts.any(|part| deleted_names.contains(part.as_os_str()))
        };

        let mut used = UsedPaths::default();
        for task in tasks.iter().filter(|task| !self.gids.contains(&task.gid)) {
            let stopped = matches!(task.status, TaskStatus::Error | TaskStatus::Complete);
            if task.kind == TaskKind::Slsk
                && !matches!(task.status, TaskStatus::Complete | TaskStatus::Removed)
            {
                if let Some(part) = task
                    .uris
                    .first()
                    .and_then(|uri| slsk::partial_path_for_uri(uri, &task.dir))
                {
                    let part_str = part.to_string_lossy().into_owned();
                    if !stopped || shares_a_name(&final_name(&part_str)) {
                        used.parts.push(part_str);
                    }
                }
                continue;
            }
            for file in task
                .files
                .iter()
                .filter(|file| !file.path.trim().is_empty())
            {
                let path = file.path.trim();
                let hold = hold_on_file(task, file);
                // The caller looks every path up on disk, and an old one may be on a drive that is gone
                if stopped {
                    let name = final_name(path);
                    let was_replaced = || {
                        let mut downloads = deleted.get(&name).into_iter().flatten();
                        downloads.any(|download| download.replaced_the_file_of(task))
                    };
                    if !file.selected
                        || !shares_a_name(&name)
                        || (!matches!(hold, Hold::Part) && was_replaced())
                    {
                        continue;
                    }
                }
                match hold {
                    Hold::Nothing => {}
                    Hold::Finished => used.finished.push(path.to_string()),
                    Hold::Unfinished => used.unfinished.push(path.to_string()),
                    Hold::Part if task.kind == TaskKind::Usenet => {
                        let part = usenet_pipeline::partial_path(Path::new(path));
                        used.parts.push(part.to_string_lossy().into_owned());
                    }
                    Hold::Part => used.parts.push(path.to_string()),
                }
            }
        }
        used
    }
}

#[cfg(test)]
mod tests;
