use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::Duration;

use risuko_engine::engine::{self, PathClaims, UsedPaths, CHUNK_META_SUFFIX, RESUME_META_SUFFIX};

use super::FileCleanup;

const BATCH: usize = 200;

pub(super) fn remove_paths(paths: &[PathBuf]) -> Result<(), String> {
    #[cfg(not(target_os = "android"))]
    let removed = trash::delete_all(paths);
    #[cfg(target_os = "android")]
    let removed = paths.iter().try_for_each(|path| {
        if path.is_dir() {
            std::fs::remove_dir_all(path)
        } else {
            std::fs::remove_file(path)
        }
    });
    removed.map_err(|err| err.to_string())
}

#[derive(Default)]
struct Outcome {
    removed: HashSet<PathBuf>,
    in_use: HashSet<PathBuf>,
    failed: HashMap<PathBuf, String>,
}

pub(super) struct Trash<O, R> {
    others: O,
    claims: Option<PathClaims>,
    remove: R,
}

impl<O, R> Trash<O, R>
where
    O: Fn() -> UsedPaths,
    R: FnMut(&[PathBuf]) -> Result<(), String>,
{
    pub(super) fn new(others: O, remove: R) -> Self {
        Self {
            others,
            claims: None,
            remove,
        }
    }

    pub(super) fn delete(&mut self, cleanups: &[FileCleanup]) -> Option<String> {
        let mut own_folders = Vec::new();
        for cleanup in cleanups {
            if !self.shares_a_file(cleanup) {
                own_folders.extend(cleanup.root_folder.clone());
            }
        }
        let folders = self.remove_all(own_folders, Self::is_used_within);
        for err in folders.failed.values() {
            tracing::warn!(
                "Moving a torrent folder to the trash failed, removing its files: {err}"
            );
        }

        let is_gone = |folder: &PathBuf| folders.removed.contains(folder);
        let has_files = |cleanup: &&FileCleanup| !cleanup.root_folder.as_ref().is_some_and(is_gone);
        let by_file: Vec<&FileCleanup> = cleanups.iter().filter(has_files).collect();
        let error = self.remove_files(&by_file);

        for file in cleanups.iter().flat_map(|cleanup| &cleanup.usenet_files) {
            if !file.exists() && !engine::usenet_partial_path(file).exists() {
                let _ = std::fs::remove_file(engine::usenet_resume_path(file));
            }
        }
        for cleanup in &by_file {
            if !self.shares_a_file(cleanup) {
                remove_part_folders(&cleanup.part_folders);
            }
        }
        for folder in by_file.iter().flat_map(|cleanup| &cleanup.empty_subdirs) {
            let _ = std::fs::remove_dir(folder);
        }
        self.remove_torrent_copies(cleanups);
        error
    }

    fn remove_files(&mut self, cleanups: &[&FileCleanup]) -> Option<String> {
        let targets = cleanups.iter().flat_map(|cleanup| &cleanup.targets);
        let own_file = |target: &super::CleanupTarget| {
            let is_own = target.owns_final_name();
            is_own.then(|| PathBuf::from(target.clean_path()))
        };
        let wanted: Vec<PathBuf> = targets
            .clone()
            .flat_map(|target| own_file(target).into_iter().chain(target.part_path()))
            .collect();
        let files = self.remove_all(wanted, Self::is_used);

        let mut first_error = None;
        for target in targets {
            let (clean, part) = (target.clean_path(), target.part_path());
            let failed = files.failed.get(Path::new(clean));
            let failed = failed.or_else(|| files.failed.get(part.as_ref()?));
            let is_free = |part: &PathBuf| !files.in_use.contains(part) && !self.is_used(part);
            if let Some(err) = failed {
                first_error.get_or_insert_with(|| err.clone());
            } else if part.as_ref().is_some_and(is_free) {
                remove_records(clean);
            }
        }
        first_error
    }

    fn remove_torrent_copies(&mut self, cleanups: &[FileCleanup]) {
        let copies = cleanups.iter().flat_map(|cleanup| &cleanup.torrent_copies);
        let is_file =
            |path: &&PathBuf| std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file());
        let mut left: Vec<PathBuf> = copies.filter(is_file).cloned().collect();
        for wait in [0, 250, 500] {
            if left.is_empty() {
                return;
            }
            std::thread::sleep(Duration::from_millis(wait));
            left = self
                .remove_all(left, |_, _| false)
                .failed
                .into_keys()
                .collect();
        }
    }

    fn remove_all(
        &mut self,
        paths: Vec<PathBuf>,
        is_in_use: fn(&mut Self, &Path) -> bool,
    ) -> Outcome {
        let mut outcome = Outcome::default();
        let mut seen = HashSet::new();
        let mut paths = paths.into_iter().filter(|path| seen.insert(path.clone()));
        loop {
            let mut batch = Vec::new();
            for path in paths.by_ref() {
                if is_in_use(self, &path) {
                    outcome.in_use.insert(path);
                } else if path.exists() {
                    batch.push(path);
                }
                if batch.len() == BATCH {
                    break;
                }
            }
            if batch.is_empty() {
                return outcome;
            }
            if self.remove(&batch).is_ok() {
                outcome.removed.extend(batch);
                continue;
            }
            for path in batch {
                if is_in_use(self, &path) {
                    outcome.in_use.insert(path);
                    continue;
                }
                match path
                    .exists()
                    .then(|| self.remove(std::slice::from_ref(&path)))
                {
                    Some(Err(err)) => {
                        outcome.failed.insert(path, err);
                    }
                    _ => {
                        outcome.removed.insert(path);
                    }
                }
            }
        }
    }

    fn remove(&mut self, paths: &[PathBuf]) -> Result<(), String> {
        let removed = (self.remove)(paths);
        // A task added in the meantime may use the paths that are next
        self.claims = None;
        removed
    }

    fn claims(&mut self) -> &PathClaims {
        self.claims
            .get_or_insert_with(|| PathClaims::new((self.others)()))
    }

    fn is_used(&mut self, path: &Path) -> bool {
        engine::is_part_claimed(path) || self.claims().claims(path)
    }

    fn is_used_within(&mut self, folder: &Path) -> bool {
        engine::is_part_claimed_within(folder) || self.claims().claims_within(folder)
    }

    fn shares_a_file(&mut self, cleanup: &FileCleanup) -> bool {
        let mut targets = cleanup.targets.iter();
        targets.any(|target| {
            let part = target.part_path();
            part.is_some_and(|part| self.is_used(&part))
                || self.is_used(Path::new(target.clean_path()))
        })
    }
}

fn remove_part_folders(folders: &[PathBuf]) {
    for folder in folders {
        if let (Ok(()), Some(parent)) = (std::fs::remove_dir_all(folder), folder.parent()) {
            let _ = std::fs::remove_dir(parent);
        }
    }
}

fn remove_records(path: &str) {
    let of = |file: &str| {
        let endings = [CHUNK_META_SUFFIX, RESUME_META_SUFFIX, ".ytdl"];
        endings.map(|ending| PathBuf::from(format!("{file}{ending}")))
    };
    let mut left = [of(&format!("{path}.part")), of(path)].concat();
    for wait in [0, 250, 1000] {
        left.retain(|record| record.exists());
        if left.is_empty() {
            return;
        }
        std::thread::sleep(Duration::from_millis(wait));
        left.retain(|record| std::fs::remove_file(record).is_err());
    }
}
