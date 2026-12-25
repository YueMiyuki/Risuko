use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use risuko_util::sync::Mutex;
use tokio::task;

use super::core::metainfo::ValidatedTorrentMetaV1Info;
use super::file_watch::FileWatch;
use super::read_cache;

mod disk_state;
pub mod file_info;
mod handles;
mod holes;
mod io_path;
mod open;
mod prepare;
mod selection;
#[cfg(test)]
mod test_hooks;
#[cfg(test)]
mod tests;

pub use file_info::{FileInfo, FileSet};
pub(crate) use handles::{handle_budget_for, set_handle_budget};
pub(crate) use open::PlainDirs;
#[cfg(test)]
pub(crate) use test_hooks::{WriteHold, FAIL_SYNC_UNDER, HOLD_PREPARE_UNDER};

use handles::{HandlePool, Key, Owner};
use open::Ownership;

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("io: {0}")]
    Io(#[from] io::Error),
    #[error("offset {offset} out of torrent range ({total})")]
    OutOfRange { offset: u64, total: u64 },
}

pub const KEPT_FILES_CHANGED: &str = "The shared files were changed or moved since the torrent was made. Put them back and resume, or remove the task";

pub const PARTS_DIR: &str = ".risuko-parts";

pub fn parts_dir_for(root: &Path, info_hash_hex: &str) -> PathBuf {
    root.join(PARTS_DIR).join(info_hash_hex)
}

// Kept for the life of the process: a resume record for these files cannot be trusted any more
static FAILED_FLUSH_PATHS: LazyLock<Mutex<std::collections::HashSet<PathBuf>>> =
    LazyLock::new(Mutex::default);

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> io::Result<T> + Send + 'static,
) -> io::Result<T> {
    task::spawn_blocking(work).await.map_err(io::Error::other)?
}

pub struct FilesystemStorage {
    layout: FileSet,
    piece_length: u64,
    keep_files: bool,
    ownership: Ownership,
    watch: Arc<FileWatch>,
    pool: Arc<HandlePool>,
    owner: Arc<Owner>,
    parts_dir: Option<PathBuf>,
    // Files whose data goes to a part file because they are not selected
    shadowed: Arc<Mutex<Vec<bool>>>,
    has_selection: AtomicBool,
    io_gate: Arc<tokio::sync::RwLock<()>>,
    prepare_gate: Arc<tokio::sync::Mutex<()>>,
    prepare_epoch: Arc<AtomicUsize>,
    has_failed_flush: AtomicBool,
    #[cfg(test)]
    hooks: test_hooks::Hooks,
}

impl FilesystemStorage {
    pub fn new(info: &ValidatedTorrentMetaV1Info, root: &Path) -> Self {
        Self::with_pool(info, root, HandlePool::process())
    }

    fn with_pool(info: &ValidatedTorrentMetaV1Info, root: &Path, pool: Arc<HandlePool>) -> Self {
        let layout = FileSet::from_meta(info, root);
        let files = layout.files().len();
        Self {
            layout,
            piece_length: u64::from(info.piece_length),
            keep_files: false,
            ownership: Ownership {
                allow_existing: true,
                files: Arc::new(Mutex::new(vec![false; files])),
            },
            watch: Arc::new(FileWatch::new(files)),
            pool,
            owner: Arc::default(),
            parts_dir: None,
            shadowed: Arc::new(Mutex::new(vec![false; files])),
            has_selection: AtomicBool::new(false),
            io_gate: Arc::default(),
            prepare_gate: Arc::default(),
            prepare_epoch: Arc::default(),
            has_failed_flush: AtomicBool::new(false),
            #[cfg(test)]
            hooks: test_hooks::Hooks::default(),
        }
    }

    pub fn with_parts_dir(mut self, dir: PathBuf) -> Self {
        self.parts_dir = Some(dir);
        self
    }

    pub fn with_allow_existing_files(mut self, allow: bool) -> Self {
        self.ownership.allow_existing = allow;
        self
    }

    pub(crate) fn with_shared_owned_files(mut self, owned: Arc<Mutex<Vec<bool>>>) -> Self {
        self.ownership.files = owned;
        self
    }

    pub fn with_keep_files(mut self, keep: bool) -> Self {
        self.keep_files = keep;
        self
    }

    pub fn layout(&self) -> &FileSet {
        &self.layout
    }

    pub fn allows_existing_files(&self) -> bool {
        self.ownership.allow_existing
    }

    pub fn keeps_files(&self) -> bool {
        self.keep_files
    }

    pub fn can_open_existing(&self, idx: usize) -> bool {
        self.ownership.may_open(idx)
    }

    pub fn has_any_owned_files(&self) -> bool {
        self.ownership.files.lock().iter().any(|&owned| owned)
    }

    pub fn owned_file_indices(&self) -> Vec<usize> {
        let owned = self.ownership.files.lock();
        (0..owned.len()).filter(|&idx| owned[idx]).collect()
    }

    fn part_path(&self, idx: usize) -> Option<PathBuf> {
        self.parts_dir.as_ref().map(|dir| dir.join(idx.to_string()))
    }

    fn is_shadowed(&self, idx: usize) -> bool {
        self.shadowed.lock().get(idx).copied().unwrap_or(false)
    }

    fn key(&self, file: usize, is_part: bool) -> Key {
        Key {
            owner: self.owner.id,
            file,
            is_part,
        }
    }

    fn payload_paths(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.layout
            .files()
            .iter()
            .enumerate()
            .filter(|(_, file)| !file.padding)
            .flat_map(|(idx, file)| std::iter::once(file.path.clone()).chain(self.part_path(idx)))
    }

    pub fn flush_has_failed(&self) -> bool {
        if self.has_failed_flush.load(Ordering::Relaxed) {
            return true;
        }
        let failed = FAILED_FLUSH_PATHS.lock();
        !failed.is_empty() && self.payload_paths().any(|path| failed.contains(&path))
    }

    fn remember_failed_flush(&self) {
        self.has_failed_flush.store(true, Ordering::Relaxed);
        FAILED_FLUSH_PATHS.lock().extend(self.payload_paths());
    }

    pub(crate) async fn files_completed(&self, files: &[usize]) {
        if self.keep_files || !cfg!(unix) {
            return;
        }
        let paths: Vec<PathBuf> = files
            .iter()
            .filter_map(|&idx| {
                let file = self.layout.files().get(idx)?;
                let is_runnable = file.executable
                    && file.length > 0
                    && !self.is_shadowed(idx)
                    && self.can_open_existing(idx);
                is_runnable.then(|| file.path.clone())
            })
            .collect();
        if paths.is_empty() {
            return;
        }
        let _ = task::spawn_blocking(move || {
            for path in paths {
                if let Err(e) = open::set_executable(&path) {
                    tracing::debug!("could not mark {} executable: {e}", path.display());
                }
            }
        })
        .await;
    }

    pub(crate) async fn settle_promoted_files(&self, promoted: &[usize], file_progress: &[u64]) {
        let is_complete = |idx: &usize| {
            let file = self.layout.files().get(*idx);
            file.zip(file_progress.get(*idx))
                .is_some_and(|(file, done)| *done >= file.length)
        };
        let complete: Vec<usize> = promoted.iter().copied().filter(is_complete).collect();
        self.files_completed(&complete).await;
    }

    pub fn trim_read_cache(&self) {
        read_cache::shared().trim_idle();
    }

    pub fn invalidate_read_cache(&self) {
        read_cache::shared().forget(self.owner.id);
    }
}

impl Drop for FilesystemStorage {
    fn drop(&mut self) {
        self.pool.take_all(self.owner.id);
        self.invalidate_read_cache();
    }
}
