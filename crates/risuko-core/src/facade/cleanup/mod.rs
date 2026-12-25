use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use risuko_engine::engine;
use risuko_engine::engine::options::json_bool;
use serde_json::Value;

use crate::runtime_policies::parse_u64;
use crate::torrent_ops::{self, TEMP_DOWNLOAD_SUFFIX};
use crate::utils::trash_targets::{
    empty_subdirs_for_task, torrent_trash_targets, trash_targets_for_task,
};

struct CleanupTarget {
    path: String,
    final_name: FinalName,
}

enum FinalName {
    Own,
    OwnIfAsLong(u64),
    NotOwn,
}

impl CleanupTarget {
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
    sidecars: Vec<PathBuf>,
    targets: Vec<CleanupTarget>,
    usenet_files: Vec<PathBuf>,
    root_folder: Option<String>,
    empty_subdirs: Vec<PathBuf>,
}

fn has_all_bytes(file: &Value) -> bool {
    let length = parse_u64(file.get("length"));
    length > 0 && parse_u64(file.get("completedLength")) >= length
}

pub(super) fn merge_stopped_task_detail(task: &mut Value, mut stopped: Value) {
    for key in ["files", "completedLength"] {
        task[key] = stopped[key].take();
    }
    for key in ["seeder", "completedBeforeRemove", "btFilesInitialized"] {
        if stopped.get(key).and_then(json_bool) == Some(true) {
            task[key] = Value::Bool(true);
        }
    }
}

pub(super) fn plan_file_cleanup(t: Value) -> FileCleanup {
    let is_torrent = t.get("bittorrent").is_some_and(|v| !v.is_null());
    let is_seeder = t.get("seeder").and_then(json_bool) == Some(true);
    let status = t.get("status").and_then(Value::as_str).unwrap_or("");
    let kind = t.get("kind").and_then(Value::as_str).unwrap_or("");
    let completed_before_remove = t.get("completedBeforeRemove").and_then(json_bool) == Some(true);
    let bt_files_initialized = t
        .get("btFilesInitialized")
        .and_then(json_bool)
        .unwrap_or(true);
    let seed_in_place = t.get("seedInPlace").and_then(json_bool).unwrap_or(false);
    let bt_uninitialized = (is_torrent || kind == "torrent") && !bt_files_initialized;
    let finished = status == "complete" || is_seeder || completed_before_remove;
    let has_begun = parse_u64(t.get("completedLength")) > 0;
    // Most kinds take the final name only when they finish, so until then that file is not theirs
    let final_name = |file: &Value| match kind {
        _ if bt_uninitialized => FinalName::NotOwn,
        _ if finished || is_torrent => FinalName::Own,
        "torrent" => FinalName::Own,
        "media" if has_begun => FinalName::Own,
        "usenet" if has_all_bytes(file) => FinalName::Own,
        // A list of v2.1.0 can name a file of the user that was there before
        "metalink" if has_all_bytes(file) => FinalName::OwnIfAsLong(parse_u64(file.get("length"))),
        _ => FinalName::NotOwn,
    };
    let dir = t
        .get("dir")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let bt_info = t.get("bittorrent").and_then(|b| b.get("info"));
    let bt_folder_name = bt_info
        .and_then(|i| {
            i.get("dirName")
                .or_else(|| i.get("name"))
                .and_then(Value::as_str)
        })
        .unwrap_or_default()
        .trim();
    let all_file_paths: Vec<String> = t
        .get("files")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|f| f.get("path").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let root_folder = if is_torrent
        && bt_files_initialized
        && !bt_folder_name.is_empty()
        && all_file_paths.len() > 1
    {
        torrent_trash_targets(dir, bt_folder_name, &all_file_paths).folder
    } else {
        None
    };
    let paths = trash_targets_for_task(&t);
    let empty_subdirs = if !bt_uninitialized && (is_torrent || paths.len() > 1) {
        empty_subdirs_for_task(&t)
    } else {
        Vec::new()
    };
    let mut final_names: HashMap<&str, FinalName> = t
        .get("files")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|file| {
            let path = file.get("path").and_then(Value::as_str)?;
            Some((path.trim(), final_name(file)))
        })
        .collect();
    let usenet_files: Vec<PathBuf> = if kind == "usenet" {
        paths.iter().map(PathBuf::from).collect()
    } else {
        Vec::new()
    };
    let usenet_parts = usenet_files.iter().map(|path| CleanupTarget {
        path: engine::usenet_partial_path(path)
            .to_string_lossy()
            .into_owned(),
        final_name: FinalName::NotOwn,
    });
    let targets = paths
        .iter()
        .map(|path| CleanupTarget {
            path: path.clone(),
            final_name: (final_names.remove(path.as_str())).unwrap_or(FinalName::NotOwn),
        })
        .chain(usenet_parts)
        .collect();
    FileCleanup {
        // yt-dlp, Usenet, and seed-in-place torrents reuse files that are already there
        replaces_files: finished
            && !seed_in_place
            && !bt_uninitialized
            && !matches!(kind, "media" | "usenet"),
        created_at: parse_u64(t.get("createdAt")),
        info_hash: t
            .get("infoHash")
            .and_then(Value::as_str)
            .map(str::to_string),
        sidecars: torrent_ops::torrent_sidecar_candidates(&t),
        targets,
        usenet_files,
        root_folder,
        empty_subdirs,
    }
}

pub(super) async fn delete_task_files(
    mgr: Arc<engine::manager::TaskManager>,
    gids: &[String],
    cleanups: Vec<FileCleanup>,
) -> Option<String> {
    if cleanups.is_empty() {
        return None;
    }
    let deleted = engine::DeletedTasks {
        gids: gids.to_vec(),
        downloads: cleanups
            .iter()
            .map(|c| engine::DeletedDownload {
                replaces_files: c.replaces_files,
                created_at: c.created_at,
                info_hash: c.info_hash.clone(),
                paths: (c.targets.iter().map(|target| &target.path))
                    .chain(&c.root_folder)
                    .cloned()
                    .collect(),
            })
            .collect(),
    };
    let rt = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let others = || rt.block_on(mgr.paths_still_used(&deleted));
        trash_deleted_files(others, &cleanups, torrent_ops::remove_paths)
    })
    .await
    .unwrap_or_else(|err| Some(err.to_string()))
}

fn trash_deleted_files(
    others: impl Fn() -> engine::UsedPaths,
    cleanups: &[FileCleanup],
    mut remove: impl FnMut(&[PathBuf]) -> Result<(), String>,
) -> Option<String> {
    let latest = RefCell::new(None);
    let claims = |check: fn(&engine::PathClaims, &Path) -> bool, path: &Path| {
        let mut latest = latest.borrow_mut();
        check(
            latest.get_or_insert_with(|| engine::PathClaims::new(others())),
            path,
        )
    };
    let mut remove = |paths: &[PathBuf]| {
        let removed = remove(paths);
        // A task added in the meantime may use the paths that are next
        latest.take();
        removed
    };
    let in_use =
        |path: &Path| engine::is_part_claimed(path) || claims(engine::PathClaims::claims, path);
    let shared = |target: &CleanupTarget| {
        let clean = torrent_ops::strip_temp_download_suffix(&target.path)
            .unwrap_or_else(|| target.path.clone());
        in_use(Path::new(&format!("{clean}{TEMP_DOWNLOAD_SUFFIX}"))) || in_use(Path::new(&clean))
    };
    let folders: Vec<(usize, &str)> = cleanups
        .iter()
        .enumerate()
        .filter_map(|(index, cleanup)| Some((index, cleanup.root_folder.as_deref()?)))
        .filter(|&(index, _)| !cleanups[index].targets.iter().any(shared))
        .collect();

    let mut folder_trashed = vec![false; cleanups.len()];
    let targets: Vec<&str> = folders.iter().map(|&(_, folder)| folder).collect();
    let results = torrent_ops::trash_exact_paths(
        &targets,
        |folder| {
            engine::is_part_claimed_within(folder)
                || claims(engine::PathClaims::claims_within, folder)
        },
        &mut remove,
    );
    for (&(index, _), result) in folders.iter().zip(results) {
        match result {
            Ok(trashed) => folder_trashed[index] = trashed,
            Err(e) => {
                tracing::warn!("trash torrent folder failed, falling back to files: {e}");
            }
        }
    }

    let by_file = || {
        cleanups
            .iter()
            .zip(&folder_trashed)
            .filter(|(_, trashed)| !**trashed)
            .map(|(cleanup, _)| cleanup)
    };
    let targets: Vec<_> = by_file()
        .flat_map(|c| &c.targets)
        .map(|target| (target.path.as_str(), target.owns_final_name()))
        .collect();
    let first_err = torrent_ops::trash_task_files(&targets, in_use, &mut remove)
        .into_iter()
        .find_map(Result::err);
    for file in cleanups.iter().flat_map(|c| &c.usenet_files) {
        if !file.exists() && !engine::usenet_partial_path(file).exists() {
            let _ = std::fs::remove_file(engine::usenet_resume_path(file));
        }
    }
    for cleanup in by_file() {
        torrent_ops::prune_empty_dirs(&cleanup.empty_subdirs);
    }
    let sidecars: Vec<_> = cleanups.iter().flat_map(|c| c.sidecars.clone()).collect();
    torrent_ops::trash_torrent_sidecars(&sidecars, remove);
    first_err
}

#[cfg(test)]
mod tests;
