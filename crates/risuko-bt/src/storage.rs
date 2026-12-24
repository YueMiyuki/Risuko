use std::collections::{HashMap, HashSet};
use std::fs::Metadata;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Instant, UNIX_EPOCH};

use risuko_util::sync::Mutex;
use sha2::{Digest, Sha256};
use tokio::task;

use super::core::metainfo::ValidatedTorrentMetaV1Info;
use super::file_watch::{FileWatch, WatchedFile};

pub mod file_info;

pub use file_info::{FileInfo, FileSet};

#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("io: {0}")]
    Io(#[from] io::Error),
    #[error("offset {offset} out of torrent range ({total})")]
    OutOfRange { offset: u64, total: u64 },
}

#[cfg(unix)]
fn executable_bits(mode: u32) -> u32 {
    0o100 | ((mode & 0o040) >> 2) | ((mode & 0o004) >> 2)
}

#[cfg(unix)]
fn set_executable(path: &Path) -> io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let file = std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    let meta = file.metadata()?;
    let mode = meta.permissions().mode() & 0o7777;
    if !meta.is_file() || mode & 0o111 != 0 {
        return Ok(());
    }
    file.set_permissions(std::fs::Permissions::from_mode(
        mode | executable_bits(mode),
    ))
}

pub const KEPT_FILES_CHANGED: &str = "The shared files were changed or moved since the torrent was made. Put them back and resume, or remove the task";

const MAX_OPEN_HANDLES: usize = 64;
const HANDLE_BUDGET_FLOOR: usize = 8;
const EVICTION_MARGIN: usize = 16;
const EVICTION_PASSES: usize = 2;
const MAX_SPANS_PER_JOB: usize = 32;
const SYNC_JOBS: usize = 32;
const GROW_STEP: u64 = 64 * 1024 * 1024;
const MAX_GROW_STEP: u64 = 4 * GROW_STEP;
const SLOW_GROW_STEP: std::time::Duration = std::time::Duration::from_millis(500);

static HANDLE_TICK: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static CACHED_HANDLES: AtomicUsize = AtomicUsize::new(0);
static HANDLE_BUDGET: AtomicUsize = AtomicUsize::new(512);
static HANDLE_REGISTRY: HandleRegistry = Mutex::new(Vec::new());

pub fn set_handle_budget(budget: usize) {
    HandleQuota::process().set_limit(budget);
}

#[cfg(test)]
pub fn cached_handle_count() -> usize {
    HandleQuota::process().cached()
}

const MIN_HANDLE_BUDGET: u64 = 64;
const MAX_HANDLE_BUDGET: u64 = 4_096;
const UNLIMITED_HANDLE_BUDGET: usize = 8_192;

pub(crate) fn handle_budget_for(nofile_soft: Option<u64>) -> usize {
    match nofile_soft {
        Some(soft) => (soft / 4).clamp(MIN_HANDLE_BUDGET, MAX_HANDLE_BUDGET) as usize,
        None => UNLIMITED_HANDLE_BUDGET,
    }
}

#[derive(Clone, Copy)]
struct HandleQuota {
    cached: &'static AtomicUsize,
    limit: &'static AtomicUsize,
    registry: &'static HandleRegistry,
}

impl HandleQuota {
    fn process() -> Self {
        Self {
            cached: &CACHED_HANDLES,
            limit: &HANDLE_BUDGET,
            registry: &HANDLE_REGISTRY,
        }
    }

    fn set_limit(&self, budget: usize) {
        self.limit
            .store(budget.max(HANDLE_BUDGET_FLOOR), Ordering::Relaxed);
    }

    fn cached(&self) -> usize {
        self.cached.load(Ordering::Relaxed)
    }

    fn over_budget(&self) -> bool {
        self.cached() > self.limit.load(Ordering::Relaxed)
    }

    fn count(&self) -> Arc<CountedHandle> {
        self.cached.fetch_add(1, Ordering::Relaxed);
        Arc::new(CountedHandle(self.cached))
    }

    fn register(&self, caches: [&Arc<HandleCache>; 2], unsynced: &Arc<UnsyncedPaths>) {
        self.registry
            .lock()
            .extend(caches.map(|slots| RegisteredCache {
                slots: Arc::downgrade(slots),
                unsynced: Arc::downgrade(unsynced),
            }));
    }

    fn deregister(&self, unsynced: &Arc<UnsyncedPaths>) {
        self.registry.lock().retain(|entry| {
            entry.slots.strong_count() > 0
                && !std::ptr::eq(entry.unsynced.as_ptr(), Arc::as_ptr(unsynced))
        });
    }

    fn evict_oldest(&self, keep: &HandleCache, keep_idx: usize) -> Vec<Arc<WatchedFile>> {
        if !self.over_budget() {
            return Vec::new();
        }
        let mut dropped = Vec::new();
        let registry = self.registry.lock();
        if !self.over_budget() {
            return dropped;
        }
        let target = eviction_target(self.limit.load(Ordering::Relaxed));
        let mut remaining = self.cached().saturating_sub(target);
        let caches: Vec<LiveCache> = registry
            .iter()
            .filter_map(RegisteredCache::upgrade)
            .collect();
        for _ in 0..EVICTION_PASSES {
            if remaining == 0 {
                break;
            }
            let evicted = evict_globally_oldest(&caches, keep, keep_idx, remaining, &mut dropped);
            if evicted == 0 {
                break;
            }
            remaining = remaining.saturating_sub(evicted);
        }
        drop(registry);
        dropped
    }
}

fn eviction_target(budget: usize) -> usize {
    let margin = (budget / 32).max(EVICTION_MARGIN).min(budget / 4).max(1);
    budget.saturating_sub(margin)
}

type UnsyncedPaths = Mutex<HashSet<PathBuf>>;
type HandleRegistry = Mutex<Vec<RegisteredCache>>;

struct RegisteredCache {
    slots: Weak<HandleCache>,
    unsynced: Weak<UnsyncedPaths>,
}

impl RegisteredCache {
    fn upgrade(&self) -> Option<LiveCache> {
        Some(LiveCache {
            slots: self.slots.upgrade()?,
            unsynced: self.unsynced.upgrade()?,
        })
    }
}

struct LiveCache {
    slots: Arc<HandleCache>,
    unsynced: Arc<UnsyncedPaths>,
}

fn evict_globally_oldest(
    caches: &[LiveCache],
    keep: &HandleCache,
    keep_idx: usize,
    count: usize,
    dropped: &mut Vec<Arc<WatchedFile>>,
) -> usize {
    let mut candidates: Vec<(u64, usize, usize)> = Vec::new();
    for (c, cache) in caches.iter().enumerate() {
        let kept = std::ptr::eq(Arc::as_ptr(&cache.slots), keep).then_some(keep_idx);
        candidates.extend(
            cache
                .slots
                .lock()
                .iter()
                .filter(|(&idx, _)| Some(idx) != kept)
                .map(|(&idx, slot)| (slot.used, c, idx)),
        );
    }
    if candidates.len() > count {
        candidates.select_nth_unstable(count);
        candidates.truncate(count);
    }
    candidates.sort_unstable_by_key(|&(_, c, idx)| (c, idx));
    let mut evicted = 0;
    for victims in candidates.chunk_by(|a, b| a.1 == b.1) {
        let cache = &caches[victims[0].1];
        let taken: Vec<HandleSlot> = {
            let mut slots = cache.slots.lock();
            let taken: Vec<HandleSlot> = victims
                .iter()
                .filter_map(|&(used, _, idx)| {
                    if slots.get(&idx)?.used == used {
                        slots.remove(&idx)
                    } else {
                        None
                    }
                })
                .collect();
            cache.unsynced.lock().extend(
                taken
                    .iter()
                    .filter(|slot| slot.writable)
                    .map(|slot| slot.path.clone()),
            );
            taken
        };
        evicted += taken.len();
        dropped.extend(taken.into_iter().map(|slot| slot.file));
    }
    evicted
}

struct CountedHandle(&'static AtomicUsize);

impl Drop for CountedHandle {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::Relaxed);
    }
}

#[derive(Clone)]
struct HandleSlot {
    file: Arc<WatchedFile>,
    path: PathBuf,
    writable: bool,
    used: u64,
    _counted: Arc<CountedHandle>,
}

type HandleCache = Mutex<HashMap<usize, HandleSlot>>;
type Span = (usize, u64, usize, usize);
type SpanJob = (Arc<WatchedFile>, u64, usize, usize);

fn next_tick() -> u64 {
    HANDLE_TICK.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

static FAILED_FLUSH_PATHS: std::sync::LazyLock<Mutex<HashSet<PathBuf>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashSet::new()));

#[cfg(test)]
pub(crate) static FAIL_SYNC_UNDER: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) static HOLD_PREPARE_UNDER: Mutex<Vec<PathBuf>> = Mutex::new(Vec::new());

#[derive(Default)]
pub(crate) struct PlainDirs(HashSet<PathBuf>);

impl PlainDirs {
    // A link does not count, so the full check runs and file preparation refuses it
    pub(crate) fn lead_to(&mut self, path: &Path, root: &Path) -> bool {
        path.ancestors()
            .skip(1)
            .take_while(|dir| dir.starts_with(root))
            .all(|dir| {
                self.0.contains(dir)
                    || (std::fs::symlink_metadata(dir).is_ok_and(|m| !m.is_symlink())
                        && self.0.insert(dir.to_path_buf()))
            })
    }
}

const ABSENT_STAMP: [u8; 24] = [0xff; 24];

fn plain_file(path: &Path, root: &Path, dirs: &mut PlainDirs) -> io::Result<Option<Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() && dirs.lead_to(path, root) => Ok(Some(meta)),
        Ok(_) => Err(io::ErrorKind::InvalidInput.into()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e),
    }
}

fn disk_stamp(file: Option<&Metadata>) -> io::Result<[u8; 24]> {
    let Some(meta) = file else {
        return Ok(ABSENT_STAMP);
    };
    let modified = meta.modified()?.duration_since(UNIX_EPOCH);
    let modified = modified.map_err(io::Error::other)?.as_nanos();
    let mut stamp = [0; 24];
    stamp[..8].copy_from_slice(&meta.len().to_le_bytes());
    stamp[8..].copy_from_slice(&modified.to_le_bytes());
    Ok(stamp)
}

pub const PARTS_DIR: &str = ".risuko-parts";

pub fn parts_dir_for(root: &Path, info_hash_hex: &str) -> PathBuf {
    root.join(PARTS_DIR).join(info_hash_hex)
}

pub struct FilesystemStorage {
    layout: FileSet,
    piece_length: u64,
    allow_existing_files: bool,
    keep_files: bool,
    owned_files: Arc<Mutex<Vec<bool>>>,
    watch: Arc<FileWatch>,
    handles: Arc<HandleCache>,
    parts_dir: Option<PathBuf>,
    shadowed: Arc<Mutex<Vec<bool>>>,
    has_selection: std::sync::atomic::AtomicBool,
    shadow_handles: Arc<HandleCache>,
    unsynced: Arc<UnsyncedPaths>,
    quota: HandleQuota,
    io_gate: Arc<tokio::sync::RwLock<()>>,
    prepare_gate: Arc<tokio::sync::Mutex<()>>,
    prepare_epoch: Arc<AtomicUsize>,
    dirty: std::sync::atomic::AtomicBool,
    flush_failed: std::sync::atomic::AtomicBool,
    read_cache: super::read_cache::ReadCache,
    #[cfg(test)]
    write_hold: Mutex<Option<WriteHold>>,
    #[cfg(test)]
    fail_next_promote_copy: std::sync::atomic::AtomicBool,
}

#[cfg(test)]
#[derive(Clone, Default)]
pub(crate) struct WriteHold {
    pub(crate) reached: Arc<tokio::sync::Notify>,
    pub(crate) release: Arc<tokio::sync::Notify>,
}

impl FilesystemStorage {
    pub fn new(info: &ValidatedTorrentMetaV1Info, root: &Path) -> Self {
        Self::with_quota(info, root, HandleQuota::process())
    }

    fn with_quota(info: &ValidatedTorrentMetaV1Info, root: &Path, quota: HandleQuota) -> Self {
        let layout = FileSet::from_meta(info, root);
        let files = layout.files().len();
        let handles = Arc::new(HandleCache::default());
        let shadow_handles = Arc::new(HandleCache::default());
        let unsynced = Arc::new(Mutex::new(HashSet::new()));
        quota.register([&handles, &shadow_handles], &unsynced);
        Self {
            layout,
            piece_length: info.piece_length as u64,
            allow_existing_files: true,
            keep_files: false,
            owned_files: Arc::new(Mutex::new(vec![false; files])),
            watch: Arc::new(FileWatch::new(files)),
            handles,
            parts_dir: None,
            shadowed: Arc::new(Mutex::new(vec![false; files])),
            has_selection: std::sync::atomic::AtomicBool::new(false),
            shadow_handles,
            unsynced,
            quota,
            io_gate: Arc::default(),
            prepare_gate: Arc::default(),
            prepare_epoch: Arc::default(),
            dirty: std::sync::atomic::AtomicBool::new(false),
            flush_failed: std::sync::atomic::AtomicBool::new(false),
            read_cache: super::read_cache::ReadCache::default(),
            #[cfg(test)]
            write_hold: Mutex::new(None),
            #[cfg(test)]
            fail_next_promote_copy: std::sync::atomic::AtomicBool::new(false),
        }
    }

    pub fn flush_has_failed(&self) -> bool {
        if self.flush_failed.load(Ordering::Relaxed) {
            return true;
        }
        let failed = FAILED_FLUSH_PATHS.lock();
        !failed.is_empty() && self.payload_paths().any(|path| failed.contains(&path))
    }

    fn remember_failed_flush(&self) {
        self.flush_failed.store(true, Ordering::Relaxed);
        FAILED_FLUSH_PATHS.lock().extend(self.payload_paths());
    }

    fn payload_paths(&self) -> impl Iterator<Item = PathBuf> + '_ {
        self.layout
            .files()
            .iter()
            .enumerate()
            .filter(|(_, file)| !file.padding)
            .flat_map(|(idx, file)| std::iter::once(file.path.clone()).chain(self.shadow_path(idx)))
    }

    #[cfg(test)]
    pub(crate) fn hold_next_write(&self) -> WriteHold {
        let hold = WriteHold::default();
        *self.write_hold.lock() = Some(hold.clone());
        hold
    }

    #[cfg(test)]
    async fn pause_at_write_hold(&self) {
        let hold = self.write_hold.lock().take();
        if let Some(hold) = hold {
            hold.reached.notify_one();
            hold.release.notified().await;
        }
    }

    pub fn with_parts_dir(mut self, dir: PathBuf) -> Self {
        self.parts_dir = Some(dir);
        self
    }

    pub fn with_allow_existing_files(mut self, allow: bool) -> Self {
        self.allow_existing_files = allow;
        self
    }

    pub fn allows_existing_files(&self) -> bool {
        self.allow_existing_files
    }

    pub fn with_initial_owned_files(self, indices: impl IntoIterator<Item = usize>) -> Self {
        {
            let mut owned = self.owned_files.lock();
            for idx in indices {
                if let Some(slot) = owned.get_mut(idx) {
                    *slot = true;
                }
            }
        }
        self
    }

    pub(crate) fn with_shared_owned_files(mut self, owned_files: Arc<Mutex<Vec<bool>>>) -> Self {
        self.owned_files = owned_files;
        self
    }

    pub fn owned_file_indices(&self) -> Vec<usize> {
        self.owned_files
            .lock()
            .iter()
            .enumerate()
            .filter_map(|(idx, &owned)| owned.then_some(idx))
            .collect()
    }

    pub fn can_open_existing(&self, idx: usize) -> bool {
        self.allow_existing_files || self.owned_files.lock().get(idx).copied().unwrap_or(false)
    }

    pub fn has_any_owned_files(&self) -> bool {
        self.owned_files.lock().iter().any(|&owned| owned)
    }

    pub fn with_keep_files(mut self, keep: bool) -> Self {
        self.keep_files = keep;
        self
    }

    pub fn keeps_files(&self) -> bool {
        self.keep_files
    }

    fn shadow_path(&self, idx: usize) -> Option<PathBuf> {
        self.parts_dir.as_ref().map(|dir| dir.join(idx.to_string()))
    }

    fn is_shadowed(&self, idx: usize) -> bool {
        self.shadowed.lock().get(idx).copied().unwrap_or(false)
    }

    pub async fn set_selection(&self, selected: Option<&HashSet<usize>>) -> Vec<usize> {
        let Some(parts_dir) = self.parts_dir.clone() else {
            return Vec::new();
        };
        // Exclusive so no in-flight write lands in a real file being rerouted
        let _exclusive = self.io_gate.write().await;
        self.read_cache.invalidate_all();
        let starting = !self.has_selection.swap(true, Ordering::Relaxed);
        let candidates: Vec<(usize, PathBuf, bool, bool)> = self
            .layout
            .files()
            .iter()
            .enumerate()
            .filter(|(idx, f)| !f.padding && f.length > 0 && !self.is_shadowed(*idx))
            .map(|(idx, f)| {
                let unselected = selected.is_some_and(|set| !set.contains(&idx));
                (idx, f.path.clone(), unselected, self.can_open_existing(idx))
            })
            .collect();
        let newly_shadowed = task::spawn_blocking(move || {
            candidates
                .into_iter()
                .filter(|(idx, path, unselected, owned)| {
                    let has_part = || parts_dir.join(idx.to_string()).exists();
                    if *owned && path.exists() {
                        // Our data is in the part file, so this one belongs to someone else
                        starting && *unselected && has_part()
                    } else {
                        *unselected || has_part()
                    }
                })
                .map(|(idx, _, _, _)| idx)
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        let mut shadowed = self.shadowed.lock();
        for idx in newly_shadowed {
            shadowed[idx] = true;
        }
        shadowed
            .iter()
            .enumerate()
            .filter(|(idx, is_shadowed)| {
                **is_shadowed && selected.is_none_or(|set| set.contains(idx))
            })
            .map(|(idx, _)| idx)
            .collect()
    }

    pub async fn promote_file(&self, idx: usize) -> Result<(), StorageError> {
        let _exclusive = self.io_gate.write().await;
        self.read_cache.invalidate_all();
        if !self.is_shadowed(idx) {
            return Ok(());
        }
        let Some(shadow_path) = self.shadow_path(idx) else {
            return Ok(());
        };
        if self.keep_files {
            return self.return_to_kept_file(idx, shadow_path).await;
        }
        let file = &self.layout.files()[idx];
        let ranges = boundary_ranges(file.offset, file.length, self.piece_length);
        // Closed before the move, on Windows that can still change the date of the part file
        let removed = self.shadow_handles.lock().remove(&idx);
        if let Some(removed) = removed {
            self.unsynced.lock().insert(shadow_path.clone());
            drop_watched_files(vec![removed.file]).await;
        }
        let copy_from = shadow_path.clone();
        let watch = Arc::clone(&self.watch);
        let shadow = task::spawn_blocking(move || {
            let part = open_part_file(&copy_from)?;
            watch.moves_from(idx, part.as_ref());
            Ok::<_, io::Error>(part)
        })
        .await
        .map_err(|e| io::Error::other(e.to_string()))??;
        let real = self.handle(idx, true).await;
        // The part file stays in use, but nothing is known about it anymore
        let real = real.inspect_err(|_| self.watch.distrust(idx))?;
        let target = [(idx, Arc::clone(&real))];
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        #[cfg(test)]
        self.pause_at_write_hold().await;
        #[cfg(test)]
        let fail_copy = self.fail_next_promote_copy.swap(false, Ordering::Relaxed);
        let copied = task::spawn_blocking(move || -> io::Result<()> {
            let Some(shadow) = shadow else {
                return Ok(());
            };
            #[cfg(test)]
            if fail_copy {
                return Err(io::Error::new(
                    io::ErrorKind::StorageFull,
                    "injected promote copy failure",
                ));
            }
            let shadow_len = shadow.metadata()?.len();
            for (start, len) in ranges {
                let end = (start + len).min(shadow_len);
                if end <= start {
                    continue;
                }
                let mut buf = vec![0u8; (end - start) as usize];
                pread_exact(&shadow, start, &mut buf)?;
                real.write(|file| pwrite_all(file, start, &buf))?;
            }
            Ok(())
        })
        .await;
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        let copied = copied
            .map_err(|e| io::Error::other(e.to_string()))
            .and_then(|res| res);
        if let Err(err) = copied {
            self.watch.distrust(idx);
            return Err(err.into());
        }
        self.shadowed.lock()[idx] = false;
        self.queue_evicted_targets(&target);
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        self.remove_part_file(shadow_path).await;
        Ok(())
    }

    async fn return_to_kept_file(
        &self,
        idx: usize,
        shadow_path: PathBuf,
    ) -> Result<(), StorageError> {
        let path = self.layout.files()[idx].path.clone();
        let is_back = task::spawn_blocking(move || path.exists()).await;
        if !is_back.unwrap_or(false) {
            return Err(StorageError::Io(io::Error::other(KEPT_FILES_CHANGED)));
        }
        let removed = self.shadow_handles.lock().remove(&idx);
        if let Some(removed) = removed {
            drop_watched_files(vec![removed.file]).await;
        }
        self.watch.distrust(idx);
        self.shadowed.lock()[idx] = false;
        self.remove_part_file(shadow_path).await;
        Ok(())
    }

    async fn remove_part_file(&self, shadow_path: PathBuf) {
        let parts_dir = self.parts_dir.clone();
        let _ = task::spawn_blocking(move || {
            let _ = std::fs::remove_file(&shadow_path);
            if let Some(dir) = parts_dir {
                if std::fs::remove_dir(&dir).is_ok() {
                    if let Some(parent) = dir.parent() {
                        let _ = std::fs::remove_dir(parent);
                    }
                }
            }
        })
        .await;
    }

    pub fn layout(&self) -> &FileSet {
        &self.layout
    }

    pub(crate) async fn files_completed(&self, files: &[usize]) {
        if self.keep_files {
            return;
        }
        let paths: Vec<PathBuf> = files
            .iter()
            .filter_map(|&idx| {
                self.layout
                    .files()
                    .get(idx)
                    .filter(|f| {
                        f.executable
                            && f.length > 0
                            && !self.is_shadowed(idx)
                            && self.can_open_existing(idx)
                    })
                    .map(|f| f.path.clone())
            })
            .collect();
        if paths.is_empty() {
            return;
        }
        #[cfg(unix)]
        let _ = task::spawn_blocking(move || {
            for path in paths {
                if let Err(e) = set_executable(&path) {
                    tracing::debug!("could not mark {} executable: {e}", path.display());
                }
            }
        })
        .await;
        #[cfg(not(unix))]
        drop(paths);
    }

    pub(crate) async fn settle_promoted_files(&self, promoted: &[usize], file_progress: &[u64]) {
        let complete: Vec<usize> = promoted
            .iter()
            .copied()
            .filter(|&idx| {
                self.layout.files().get(idx).is_some_and(|file| {
                    file_progress
                        .get(idx)
                        .is_some_and(|done| *done >= file.length)
                })
            })
            .collect();
        self.files_completed(&complete).await;
    }

    pub async fn has_existing_payload_files(&self) -> bool {
        let paths: Vec<_> = self
            .layout
            .files()
            .iter()
            .enumerate()
            .filter(|(idx, f)| f.length > 0 && !f.padding && self.can_open_existing(*idx))
            .map(|(_, f)| f.path.clone())
            .collect();
        let parts_dir = self.parts_dir.clone();
        task::spawn_blocking(move || {
            let shadows = parts_dir
                .and_then(|dir| std::fs::read_dir(dir).ok())
                .is_some_and(|mut entries| entries.next().is_some());
            shadows
                || (!paths.is_empty()
                    && paths
                        .iter()
                        .any(|p| std::fs::metadata(p).is_ok_and(|m| has_payload(&m))))
        })
        .await
        .unwrap_or(false)
    }

    pub(crate) fn watch_files(&self) {
        self.watch.restart(self.layout.files().len());
    }

    pub(crate) fn stop_watching(&self) {
        self.watch.restart(0);
    }

    pub(crate) fn distrust(&self, offset: u64, len: u64) {
        for (idx, ..) in self.split_spans(offset, len).0 {
            self.watch.distrust(idx);
        }
    }

    pub(crate) async fn disk_state(&self) -> Option<[u8; 32]> {
        let watch = Arc::clone(&self.watch);
        let note = move |idx, file: Option<&Metadata>| {
            if let Some(meta) = file {
                watch.found(idx, meta);
            }
            false
        };
        self.survey(None, note).await.map(|(state, _)| state)
    }

    // Also names the files that may not hold what was written, `needed` is how far each has to reach
    pub(crate) async fn settled_disk_state(
        &self,
        needed: Vec<u64>,
        deadline: Instant,
    ) -> Option<([u8; 32], Vec<usize>)> {
        if !self.watch.is_active() {
            return None;
        }
        let watch = Arc::clone(&self.watch);
        let lengths: Vec<u64> = self.layout.files().iter().map(|file| file.length).collect();
        let is_doubtful = move |idx: usize, file: Option<&Metadata>| {
            let holds_all = |meta: &Metadata| {
                (needed[idx]..=lengths[idx]).contains(&meta.len()) && watch.is_unchanged(idx, meta)
            };
            needed[idx] > 0 && !file.is_some_and(holds_all)
        };
        self.survey(Some(deadline), is_doubtful).await
    }

    async fn survey(
        &self,
        deadline: Option<Instant>,
        picks: impl Fn(usize, Option<&Metadata>) -> bool + Send + 'static,
    ) -> Option<([u8; 32], Vec<usize>)> {
        let root = self.layout.root().to_path_buf();
        let parts_dir = self.parts_dir.clone();
        let files: Vec<(usize, PathBuf, Option<PathBuf>, bool, bool)> = self
            .layout
            .files()
            .iter()
            .enumerate()
            .filter(|(_, file)| !file.padding && file.length > 0)
            .map(|(idx, file)| {
                let part = self.shadow_path(idx);
                (
                    idx,
                    file.path.clone(),
                    part,
                    self.is_shadowed(idx),
                    self.can_open_existing(idx),
                )
            })
            .collect();
        let survey = move || -> io::Result<([u8; 32], Vec<usize>)> {
            let has_parts = parts_dir.is_some_and(|dir| dir.exists());
            let mut dirs = PlainDirs::default();
            let mut state = Sha256::new();
            let mut picked = Vec::new();
            for (idx, path, part, shadowed, can_read_real) in files {
                if deadline.is_some_and(|at| Instant::now() >= at) {
                    return Err(io::ErrorKind::TimedOut.into());
                }
                let file = if can_read_real {
                    plain_file(&path, &root, &mut dirs)?
                } else {
                    None
                };
                let part = match part.filter(|_| has_parts) {
                    Some(part) => plain_file(&part, &root, &mut dirs)?,
                    None => None,
                };
                state.update(disk_stamp(file.as_ref())?);
                state.update(disk_stamp(part.as_ref())?);
                // With both there, the next start may read the other one
                let in_use = match (file, part) {
                    (Some(file), None) if !shadowed => Some(file),
                    (None, Some(part)) if shadowed => Some(part),
                    _ => None,
                };
                if picks(idx, in_use.as_ref()) {
                    picked.push(idx);
                }
            }
            Ok((state.finalize().into(), picked))
        };
        task::spawn_blocking(survey).await.ok()?.ok()
    }

    pub async fn write_at_owned(&self, offset: u64, buf: bytes::Bytes) -> Result<(), StorageError> {
        let total = self.layout.total_length();
        let end = offset
            .checked_add(buf.len() as u64)
            .ok_or(StorageError::OutOfRange { offset, total })?;
        if end > total {
            return Err(StorageError::OutOfRange { offset, total });
        }
        let (spans, _) = self.split_spans(offset, buf.len() as u64);
        if spans.is_empty() {
            return Ok(());
        }
        let _shared = self.io_gate.read().await;
        let mut result = Ok(());
        for group in spans.chunks(MAX_SPANS_PER_JOB) {
            result = self.write_spans(group, buf.clone()).await;
            if result.is_err() {
                break;
            }
        }
        self.read_cache.invalidate_range(offset, buf.len() as u64);
        result
    }

    async fn write_spans(&self, spans: &[Span], buf: bytes::Bytes) -> Result<(), StorageError> {
        let jobs = self.open_spans(spans, true).await?;
        let targets: Vec<_> = spans
            .iter()
            .zip(&jobs)
            .map(|(span, job)| (span.0, Arc::clone(&job.0)))
            .collect();
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        #[cfg(test)]
        self.pause_at_write_hold().await;
        let res = task::spawn_blocking(move || -> io::Result<()> {
            for (handle, file_offset, cursor, len) in jobs {
                let part = &buf[cursor..cursor + len];
                handle.write(|file| pwrite_all(file, file_offset, part))?;
            }
            Ok(())
        })
        .await;
        self.queue_evicted_targets(&targets);
        self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
        res.map_err(|e| io::Error::other(e.to_string()))??;
        Ok(())
    }

    fn split_spans(&self, offset: u64, len: u64) -> (Vec<Span>, Vec<(usize, usize)>) {
        let mut data = Vec::new();
        let mut pads = Vec::new();
        let mut cursor = 0usize;
        for span in self.layout.spans_for(offset, len) {
            let n = span.len as usize;
            if self.is_padding(span.file_index) {
                pads.push((cursor, n));
            } else {
                data.push((span.file_index, span.file_offset, cursor, n));
            }
            cursor += n;
        }
        (data, pads)
    }

    // Callers take these a few at a time so a piece over tiny files cannot run out of descriptors
    async fn open_spans(&self, spans: &[Span], write: bool) -> Result<Vec<SpanJob>, StorageError> {
        let mut jobs = Vec::with_capacity(spans.len());
        for &(idx, file_offset, cursor, len) in spans {
            let handle = self.span_handle(idx, write).await?;
            jobs.push((handle, file_offset, cursor, len));
        }
        Ok(jobs)
    }

    fn is_padding(&self, idx: usize) -> bool {
        self.layout.files()[idx].padding
    }

    fn queue_evicted_targets(&self, targets: &[(usize, Arc<WatchedFile>)]) {
        for (idx, handle) in targets {
            let shadow = self
                .is_shadowed(*idx)
                .then(|| self.shadow_path(*idx))
                .flatten();
            let cache = if shadow.is_some() {
                &self.shadow_handles
            } else {
                &self.handles
            };
            let cached = cache
                .lock()
                .get(idx)
                .is_some_and(|slot| Arc::ptr_eq(&slot.file, handle));
            if !cached {
                let path = shadow.unwrap_or_else(|| self.layout.files()[*idx].path.clone());
                self.unsynced.lock().insert(path);
            }
        }
    }

    async fn span_handle(&self, idx: usize, write: bool) -> Result<Arc<WatchedFile>, StorageError> {
        if self.is_shadowed(idx) {
            if let Some(path) = self.shadow_path(idx) {
                let root = self.parts_dir.as_deref().unwrap_or(self.layout.root());
                return open_cached(
                    &self.shadow_handles,
                    &self.unsynced,
                    &self.watch,
                    self.quota,
                    idx,
                    root,
                    &path,
                    write,
                    true,
                    None,
                )
                .await;
            }
        }
        self.handle(idx, write).await
    }

    async fn handle(&self, idx: usize, write: bool) -> Result<Arc<WatchedFile>, StorageError> {
        if write && self.keep_files {
            return Err(StorageError::Io(io::Error::other(KEPT_FILES_CHANGED)));
        }
        open_cached(
            &self.handles,
            &self.unsynced,
            &self.watch,
            self.quota,
            idx,
            self.layout.root(),
            &self.layout.files()[idx].path,
            write,
            self.allow_existing_files,
            Some(&self.owned_files),
        )
        .await
    }

    pub async fn close_handles(&self) -> Result<(), StorageError> {
        let drained: Vec<HandleSlot> = [&self.handles, &self.shadow_handles]
            .into_iter()
            .flat_map(|cache| {
                let mut guard = cache.lock();
                guard.drain().map(|(_, slot)| slot).collect::<Vec<_>>()
            })
            .collect();
        let snapshot = writable_handles(drained);
        #[cfg(test)]
        if self.sync_fails_in_test() {
            let evicted = self.take_unsynced();
            return self.sync_all(snapshot, evicted).await;
        }
        if snapshot.is_empty() && self.unsynced.lock().is_empty() {
            return Ok(());
        }
        if !self.dirty.swap(false, std::sync::atomic::Ordering::Relaxed) {
            drop_watched_files(snapshot).await;
            return Ok(());
        }
        let evicted = self.take_unsynced();
        self.sync_all(snapshot, evicted).await
    }

    #[cfg(test)]
    fn sync_fails_in_test(&self) -> bool {
        let Some(first) = self.layout.files().first() else {
            return false;
        };
        FAIL_SYNC_UNDER
            .lock()
            .iter()
            .any(|dir| first.path.starts_with(dir))
    }

    fn take_unsynced(&self) -> Vec<PathBuf> {
        std::mem::take(&mut *self.unsynced.lock())
            .into_iter()
            .collect()
    }

    async fn sync_all(
        &self,
        handles: Vec<Arc<WatchedFile>>,
        evicted: Vec<PathBuf>,
    ) -> Result<(), StorageError> {
        #[cfg(test)]
        if self.sync_fails_in_test() {
            self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
            self.remember_failed_flush();
            return Err(StorageError::Io(io::Error::other("injected sync failure")));
        }
        let targets: Vec<Unsynced> = handles
            .into_iter()
            .map(Unsynced::Open)
            .chain(evicted.into_iter().map(Unsynced::Evicted))
            .collect();
        let synced = in_blocking_jobs(targets, SYNC_JOBS, |target| match target {
            Unsynced::Open(file) => file.flush(),
            Unsynced::Evicted(path) => sync_path(&path),
        })
        .await;
        match synced {
            Err(e) => {
                self.dirty.store(true, std::sync::atomic::Ordering::Relaxed);
                self.remember_failed_flush();
                Err(StorageError::Io(e))
            }
            Ok(()) => Ok(()),
        }
    }

    #[cfg(test)]
    pub async fn preallocate(&self) -> Result<(), StorageError> {
        self.preallocate_selected(None, false, || false)
            .await
            .map(drop)
    }

    // Aborting the task that prepares does not stop its blocking job, this does
    pub async fn stop_preparing(&self) {
        self.prepare_epoch.fetch_add(1, Ordering::SeqCst);
        drop(self.io_gate.write().await);
        drop(self.prepare_gate.lock().await);
    }

    pub async fn preallocate_selected(
        &self,
        selected: Option<&std::collections::HashSet<usize>>,
        only_empty: bool,
        paused: impl Fn() -> bool + Send + 'static,
    ) -> Result<bool, StorageError> {
        if self.keep_files {
            return Ok(true);
        }
        let items: Vec<_> = self
            .layout
            .files()
            .iter()
            .enumerate()
            .filter(|(_, f)| !f.padding && (!only_empty || f.length == 0))
            .filter(|(idx, _)| selected.is_none_or(|set| set.contains(idx)))
            .map(|(idx, f)| {
                #[cfg(unix)]
                {
                    (idx, f.path.clone(), f.length, f.executable)
                }
                #[cfg(not(unix))]
                {
                    (idx, f.path.clone(), f.length, false)
                }
            })
            .collect();
        if items.is_empty() {
            return Ok(true);
        }
        let root = self.layout.root().to_path_buf();
        let allow_existing = self.allow_existing_files;
        let owned_files = Arc::clone(&self.owned_files);
        let shadowed = Arc::clone(&self.shadowed);
        let gate = Arc::clone(&self.io_gate);
        let prepare_gate = Arc::clone(&self.prepare_gate);
        let epoch = Arc::clone(&self.prepare_epoch);
        let watch = Arc::clone(&self.watch);
        let started = epoch.load(Ordering::SeqCst);
        let finished = task::spawn_blocking(move || -> io::Result<bool> {
            let _prepare = prepare_gate.blocking_lock();
            // Remembered, a resume right after a stop must not make the rest look prepared
            let interrupted = std::cell::Cell::new(false);
            let stopped = || {
                let stop = paused() || epoch.load(Ordering::SeqCst) != started;
                interrupted.set(interrupted.get() || stop);
                stop
            };
            let mut created_dirs: std::collections::HashSet<std::path::PathBuf> =
                std::collections::HashSet::new();
            // Bounded so a failing test cannot leave this blocking thread spinning
            #[cfg(test)]
            for _ in 0..2000 {
                let held = HOLD_PREPARE_UNDER
                    .lock()
                    .iter()
                    .any(|dir| root.starts_with(dir));
                if stopped() || !held {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            for (idx, path, target_len, _executable) in items {
                // Shared with writes, so a selection change cannot land inside a step
                let shared = gate.blocking_read();
                if stopped() {
                    break;
                }
                if shadowed.lock().get(idx) == Some(&true) {
                    continue;
                }
                verify_no_symlink_components(&root, &path)?;
                if let Some(parent) = path.parent() {
                    if !created_dirs.contains(parent) {
                        std::fs::create_dir_all(parent)?;
                        verify_no_symlink_components(&root, parent)?;
                        created_dirs.insert(parent.to_path_buf());
                    }
                }
                let already_owned = owned_files.lock().get(idx).copied().unwrap_or(false);
                let mut opts = std::fs::OpenOptions::new();
                opts.read(true).write(true);
                #[cfg(unix)]
                {
                    use std::os::unix::fs::OpenOptionsExt;
                    opts.custom_flags(libc::O_NOFOLLOW);
                }
                if !allow_existing && !already_owned {
                    opts.create_new(true);
                } else {
                    opts.create(true).truncate(false);
                }
                let file = opts.open(&path)?;
                if let Some(slot) = owned_files.lock().get_mut(idx) {
                    *slot = true;
                }
                mark_sparse(&file);
                let file = WatchedFile::new(file, idx, &watch);
                drop(shared);
                if file.metadata()?.len() != target_len {
                    let set_len = std::fs::File::set_len;
                    file.write(|file| resize_in_steps(file, target_len, &gate, stopped, set_len))?;
                }
                #[cfg(unix)]
                if _executable && target_len == 0 && !stopped() {
                    if let Err(e) = set_executable(&path) {
                        tracing::debug!("could not mark {} executable: {e}", path.display());
                    }
                }
            }
            Ok(!interrupted.get())
        })
        .await
        .map_err(|e| io::Error::other(e.to_string()))??;
        Ok(finished)
    }

    #[cfg(test)]
    pub async fn write_at(&self, offset: u64, buf: &[u8]) -> Result<(), StorageError> {
        self.write_at_owned(offset, bytes::Bytes::copy_from_slice(buf))
            .await
    }

    #[cfg(test)]
    pub async fn read_at(&self, offset: u64, buf: &mut [u8]) -> Result<(), StorageError> {
        let data = self.read_owned(offset, buf.len()).await?;
        buf.copy_from_slice(&data);
        Ok(())
    }

    pub async fn read_and_verify<F>(
        &self,
        offset: u64,
        len: usize,
        mut buf: Vec<u8>,
        skip_holes: bool,
        verify: F,
    ) -> Result<(bool, Vec<u8>), StorageError>
    where
        F: FnOnce(&[u8]) -> bool + Send + 'static,
    {
        let total = self.layout.total_length();
        let end = offset
            .checked_add(len as u64)
            .ok_or(StorageError::OutOfRange { offset, total })?;
        if end > total {
            return Err(StorageError::OutOfRange { offset, total });
        }
        let (spans, pads) = self.split_spans(offset, len as u64);
        // A piece over too many files for one job is always read
        let skip_holes = skip_holes && (1..=MAX_SPANS_PER_JOB).contains(&spans.len());
        let _shared = self.io_gate.read().await;
        let mut groups = spans.chunks(MAX_SPANS_PER_JOB);
        let last = groups.next_back().unwrap_or_default();
        for group in groups {
            let jobs = self.open_spans(group, false).await?;
            buf = task::spawn_blocking(move || -> io::Result<Vec<u8>> {
                if buf.len() < len {
                    buf.resize(len, 0);
                }
                read_spans(&jobs, &mut buf)?;
                Ok(buf)
            })
            .await
            .map_err(|e| io::Error::other(e.to_string()))??;
        }
        let jobs = self.open_spans(last, false).await?;
        let out = task::spawn_blocking(move || -> io::Result<(bool, Vec<u8>)> {
            if skip_holes
                && jobs
                    .iter()
                    .all(|(file, offset, _, n)| is_hole(file, *offset, *n))
            {
                return Ok((false, buf));
            }
            if buf.len() < len {
                buf.resize(len, 0);
            }
            for (c, n) in pads {
                buf[c..c + n].fill(0);
            }
            read_spans(&jobs, &mut buf)?;
            let ok = !(skip_holes && is_all_zero(&buf[..len])) && verify(&buf[..len]);
            Ok((ok, buf))
        })
        .await
        .map_err(|e| io::Error::other(e.to_string()))??;
        Ok(out)
    }

    pub async fn read_owned(&self, offset: u64, len: usize) -> Result<Vec<u8>, StorageError> {
        let total = self.layout.total_length();
        let end = offset
            .checked_add(len as u64)
            .ok_or(StorageError::OutOfRange { offset, total })?;
        if end > total {
            return Err(StorageError::OutOfRange { offset, total });
        }
        let (spans, _) = self.split_spans(offset, len as u64);
        let _shared = self.io_gate.read().await;
        let mut out = Vec::new();
        for group in spans.chunks(MAX_SPANS_PER_JOB) {
            let jobs = self.open_spans(group, false).await?;
            out = task::spawn_blocking(move || -> io::Result<Vec<u8>> {
                if out.is_empty() {
                    out = vec![0u8; len];
                }
                read_spans(&jobs, &mut out)?;
                Ok(out)
            })
            .await
            .map_err(|e| io::Error::other(e.to_string()))??;
        }
        if out.is_empty() {
            out = vec![0u8; len];
        }
        Ok(out)
    }

    pub async fn read_block_cached(
        &self,
        ext_start: u64,
        ext_len: usize,
        offset: u64,
        len: usize,
    ) -> Result<bytes::Bytes, StorageError> {
        if !self.read_cache.admits(ext_start, ext_len) {
            return self.read_owned(offset, len).await.map(bytes::Bytes::from);
        }
        self.read_cache
            .get(ext_start, ext_len, offset, len, || {
                self.read_owned(ext_start, ext_len)
            })
            .await
    }

    pub fn trim_read_cache(&self) {
        self.read_cache.trim_idle();
    }

    pub fn invalidate_read_cache(&self) {
        self.read_cache.invalidate_all();
    }

    #[cfg(test)]
    pub fn read_cache_loads(&self) -> u64 {
        self.read_cache.loads()
    }

    pub async fn sync_written(&self) -> Result<(), StorageError> {
        if !self.dirty.swap(false, std::sync::atomic::Ordering::Relaxed) {
            return Ok(());
        }
        let snapshot: Vec<_> = [&self.handles, &self.shadow_handles]
            .into_iter()
            .flat_map(|cache| writable_handles(cache.lock().values().cloned()))
            .collect();
        let evicted = self.take_unsynced();
        self.sync_all(snapshot, evicted).await
    }
}

impl Drop for FilesystemStorage {
    fn drop(&mut self) {
        self.quota.deregister(&self.unsynced);
    }
}

fn verify_no_symlink_components(root: &Path, target: &Path) -> io::Result<()> {
    if let Ok(meta) = std::fs::symlink_metadata(root) {
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing to follow symlink at {}", root.display()),
            ));
        }
    }
    if let Ok(rel) = target.strip_prefix(root) {
        let mut cur = root.to_path_buf();
        for comp in rel.components() {
            cur.push(comp);
            match std::fs::symlink_metadata(&cur) {
                Ok(meta) if meta.file_type().is_symlink() => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("refusing to follow symlink at {}", cur.display()),
                    ));
                }
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::NotFound => break,
                Err(e) => return Err(e),
            }
        }
    } else if let Ok(meta) = std::fs::symlink_metadata(target) {
        if meta.file_type().is_symlink() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("refusing to follow symlink at {}", target.display()),
            ));
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn open_cached(
    cache: &HandleCache,
    unsynced: &Mutex<HashSet<PathBuf>>,
    watch: &Arc<FileWatch>,
    quota: HandleQuota,
    idx: usize,
    root: &Path,
    path: &Path,
    write: bool,
    allow_existing: bool,
    owned_files: Option<&Arc<Mutex<Vec<bool>>>>,
) -> Result<Arc<WatchedFile>, StorageError> {
    if let Some(slot) = cache.lock().get_mut(&idx) {
        if slot.writable || !write {
            slot.used = next_tick();
            return Ok(slot.file.clone());
        }
    }
    let root = root.to_path_buf();
    let path = path.to_path_buf();
    let slot_path = path.clone();
    let owned_files = owned_files.cloned();
    let watch = Arc::clone(watch);
    let file = task::spawn_blocking(move || -> io::Result<WatchedFile> {
        verify_no_symlink_components(&root, &path)?;
        let mut opts = std::fs::OpenOptions::new();
        opts.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.custom_flags(libc::O_NOFOLLOW);
        }
        let already_owned = owned_files
            .as_ref()
            .is_some_and(|set| set.lock().get(idx).copied().unwrap_or(false));
        if !write {
            if !allow_existing && !already_owned {
                return Err(io::Error::new(
                    io::ErrorKind::NotFound,
                    format!("refusing to read unowned file at {}", path.display()),
                ));
            }
            return Ok(WatchedFile::new(opts.open(&path)?, idx, &watch));
        }
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
            verify_no_symlink_components(&root, parent)?;
        }
        if !allow_existing && !already_owned {
            opts.create_new(true).write(true);
        } else {
            opts.create(true).write(true).truncate(false);
        }
        let file = opts.open(&path)?;
        if let Some(set) = &owned_files {
            if let Some(slot) = set.lock().get_mut(idx) {
                *slot = true;
            }
        }
        if file.metadata().is_ok_and(|m| m.len() == 0) {
            mark_sparse(&file);
        }
        Ok(WatchedFile::new(file, idx, &watch))
    })
    .await
    .map_err(|e| io::Error::other(e.to_string()))??;
    let arc = Arc::new(file);
    let (replaced, evicted_slots) = {
        let mut guard = cache.lock();
        if let Some(existing) = guard.get_mut(&idx) {
            if existing.writable || !write {
                existing.used = next_tick();
                return Ok(existing.file.clone());
            }
        }
        let replaced = guard.insert(
            idx,
            HandleSlot {
                file: arc.clone(),
                path: slot_path,
                writable: write,
                used: next_tick(),
                _counted: quota.count(),
            },
        );
        let evicted_slots = evict_lru(&mut guard, idx, MAX_OPEN_HANDLES);
        unsynced.lock().extend(
            evicted_slots
                .iter()
                .filter(|slot| slot.writable)
                .map(|slot| slot.path.clone()),
        );
        (replaced, evicted_slots)
    };
    let mut to_drop: Vec<Arc<WatchedFile>> = replaced
        .into_iter()
        .chain(evicted_slots)
        .map(|slot| slot.file)
        .collect();
    to_drop.extend(quota.evict_oldest(cache, idx));
    drop_watched_files(to_drop).await;
    Ok(arc)
}

async fn drop_watched_files(files: Vec<Arc<WatchedFile>>) {
    if files.iter().any(|file| file.needs_drop_io()) {
        let _ = task::spawn_blocking(move || drop(files)).await;
    } else {
        drop(files);
    }
}

fn writable_handles(slots: impl IntoIterator<Item = HandleSlot>) -> Vec<Arc<WatchedFile>> {
    slots
        .into_iter()
        .filter(|slot| slot.writable)
        .map(|slot| slot.file)
        .collect()
}

fn sync_path(path: &Path) -> io::Result<()> {
    let mut opts = std::fs::OpenOptions::new();
    opts.write(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    match opts.open(path) {
        Ok(file) => risuko_util::sync_data(&file),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn evict_lru(slots: &mut HashMap<usize, HandleSlot>, keep: usize, cap: usize) -> Vec<HandleSlot> {
    let excess = slots.len().saturating_sub(cap);
    if excess == 0 {
        return Vec::new();
    }
    let mut by_age: Vec<(u64, usize)> = slots
        .iter()
        .filter(|(&i, _)| i != keep)
        .map(|(&i, s)| (s.used, i))
        .collect();
    by_age.sort_unstable();
    by_age
        .into_iter()
        .take(excess)
        .filter_map(|(_, i)| slots.remove(&i))
        .collect()
}

enum Unsynced {
    Open(Arc<WatchedFile>),
    Evicted(PathBuf),
}

async fn in_blocking_jobs<T: Send + 'static>(
    items: Vec<T>,
    jobs: usize,
    run: impl Fn(T) -> io::Result<()> + Send + Sync + 'static,
) -> io::Result<()> {
    let jobs = jobs.min(items.len());
    let queue = Arc::new(Mutex::new(items.into_iter()));
    let run = Arc::new(run);
    let joins: Vec<_> = (0..jobs)
        .map(|_| {
            let queue = Arc::clone(&queue);
            let run = Arc::clone(&run);
            task::spawn_blocking(move || {
                let mut first = Ok(());
                loop {
                    let next = queue.lock().next();
                    let Some(item) = next else {
                        return first;
                    };
                    first = first.and(run(item));
                }
            })
        })
        .collect();
    let mut first = Ok(());
    for join in joins {
        let res = join.await.map_err(|e| io::Error::other(e.to_string()));
        first = first.and(res.and_then(|r| r));
    }
    first
}

fn is_all_zero(data: &[u8]) -> bool {
    data.split_first()
        .is_some_and(|(first, rest)| *first == 0 && *rest == data[..rest.len()])
}

fn read_spans(jobs: &[SpanJob], buf: &mut [u8]) -> io::Result<()> {
    for (handle, file_offset, cursor, n) in jobs {
        pread_exact(handle, *file_offset, &mut buf[*cursor..cursor + n])?;
    }
    Ok(())
}

// Grows in steps so a filesystem that zero-fills can be stopped, quick steps grow for slow round trips
fn resize_in_steps(
    file: &std::fs::File,
    target: u64,
    gate: &tokio::sync::RwLock<()>,
    stopped: impl Fn() -> bool,
    set_len: impl Fn(&std::fs::File, u64) -> io::Result<()>,
) -> io::Result<()> {
    let before = file.metadata()?.len();
    let mut step = GROW_STEP;
    let mut reached = 0;
    loop {
        let _shared = gate.blocking_read();
        // Never behind the last step, a filesystem with cached sizes would loop for ever
        let current = file.metadata()?.len().max(reached);
        if current == target || stopped() {
            return Ok(());
        }
        let next = target.min(current.saturating_add(step));
        let started = std::time::Instant::now();
        if let Err(error) = set_len(file, next) {
            // Without sparse files the finished steps would leave the drive full
            let _ = set_len(file, before);
            return Err(error);
        }
        if next == target {
            return Ok(());
        }
        reached = next;
        step = if started.elapsed() < SLOW_GROW_STEP {
            (step * 2).min(MAX_GROW_STEP)
        } else {
            GROW_STEP
        };
    }
}

#[cfg(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd"
))]
fn is_hole(file: &std::fs::File, offset: u64, len: usize) -> bool {
    use std::os::fd::AsRawFd;
    // Plain lseek truncates offsets past 2 GiB on 32-bit Linux and Android
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    use libc::{lseek, off_t};
    #[cfg(any(target_os = "linux", target_os = "android"))]
    use libc::{lseek64 as lseek, off64_t as off_t};

    let Ok(start) = off_t::try_from(offset) else {
        return false;
    };
    // SAFETY: the descriptor stays open while `file` is borrowed and all other I/O is positional
    let seek = |whence| unsafe { lseek(file.as_raw_fd(), start, whence) };
    let hole = match u64::try_from(seek(libc::SEEK_DATA)) {
        Ok(data) => data >= offset + len as u64,
        Err(_) => io::Error::last_os_error().raw_os_error() == Some(libc::ENXIO),
    };
    // Inside a stretch of data, some macOS versions answer SEEK_DATA with the start of the next one
    hole && seek(libc::SEEK_HOLE) == start && !hides_its_data(file)
}

// macOS reports a compressed or evicted file as a hole though reading it returns data
#[cfg(any(target_os = "macos", target_os = "ios"))]
fn hides_its_data(file: &std::fs::File) -> bool {
    use std::os::fd::AsRawFd;
    const SF_DATALESS: u32 = 0x4000_0000;
    // SAFETY: an all zero stat is a valid value to overwrite
    let mut stat: libc::stat = unsafe { std::mem::zeroed() };
    // SAFETY: the descriptor stays open while `file` is borrowed
    let read = unsafe { libc::fstat(file.as_raw_fd(), &mut stat) } == 0;
    !read || stat.st_flags & (libc::UF_COMPRESSED | SF_DATALESS) != 0
}

#[cfg(any(target_os = "linux", target_os = "android", target_os = "freebsd"))]
fn hides_its_data(_file: &std::fs::File) -> bool {
    false
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "android",
    target_os = "macos",
    target_os = "ios",
    target_os = "freebsd"
)))]
fn is_hole(_file: &std::fs::File, _offset: u64, _len: usize) -> bool {
    false
}

use risuko_util::{mark_sparse, pread_exact, pwrite_all};

fn has_payload(meta: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::MetadataExt::blocks(meta) > 0
    }
    #[cfg(not(unix))]
    {
        meta.len() > 0
    }
}

fn boundary_ranges(offset: u64, length: u64, piece_length: u64) -> Vec<(u64, u64)> {
    if length == 0 || piece_length == 0 {
        return Vec::new();
    }
    let first_end = (piece_length - offset % piece_length).min(length);
    let last_start = ((offset + length - 1) / piece_length * piece_length).saturating_sub(offset);
    if last_start <= first_end {
        vec![(0, length)]
    } else {
        vec![(0, first_end), (last_start, length - last_start)]
    }
}

fn open_part_file(path: &Path) -> io::Result<Option<std::fs::File>> {
    match std::fs::File::open(path) {
        Ok(file) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bencode::{encode_to_vec, Value};
    use crate::core::metainfo::parse_torrent;

    fn build_multi_file_torrent() -> Vec<u8> {
        let info = Value::Dict(vec![
            (
                b"files".to_vec(),
                Value::List(vec![
                    Value::Dict(vec![
                        (b"length".to_vec(), Value::Int(10)),
                        (
                            b"path".to_vec(),
                            Value::List(vec![Value::Bytes(b"a.txt".to_vec())]),
                        ),
                    ]),
                    Value::Dict(vec![
                        (b"length".to_vec(), Value::Int(20)),
                        (
                            b"path".to_vec(),
                            Value::List(vec![
                                Value::Bytes(b"sub".to_vec()),
                                Value::Bytes(b"b.bin".to_vec()),
                            ]),
                        ),
                    ]),
                ]),
            ),
            (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
            (b"piece length".to_vec(), Value::Int(16 * 1024)),
            (b"pieces".to_vec(), Value::Bytes(vec![0; 20])),
        ]);
        let top = Value::Dict(vec![(b"info".to_vec(), info)]);
        encode_to_vec(&top)
    }

    #[test]
    fn only_a_buffer_of_zeros_is_all_zero() {
        for (data, expected) in [
            (vec![], false),
            (vec![0], true),
            (vec![0; 5000], true),
            (vec![1; 5000], false),
            (vec![1, 0, 0], false),
            (vec![0, 0, 1], false),
        ] {
            assert_eq!(is_all_zero(&data), expected, "{} bytes", data.len());
        }
    }

    #[tokio::test]
    async fn a_file_longer_than_the_torrent_says_is_doubtful() {
        let meta = parse_torrent(&build_multi_file_torrent()).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        for (extra, doubtful) in [(0, vec![]), (4, vec![0])] {
            std::fs::write(tmp.path().join("a.txt"), vec![7; 10 + extra]).unwrap();
            let storage = FilesystemStorage::new(&meta.info, tmp.path());
            storage.read_owned(0, 10).await.unwrap();
            let deadline = Instant::now() + std::time::Duration::from_secs(60);
            let settled = storage.settled_disk_state(vec![10, 0], deadline).await;
            assert_eq!(settled.unwrap().1, doubtful);
        }
    }

    #[tokio::test]
    async fn a_file_beside_its_part_file_is_doubtful() {
        let meta = parse_torrent(&build_multi_file_torrent()).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let storage =
            FilesystemStorage::new(&meta.info, &root).with_parts_dir(parts_dir_for(&root, "abcd"));
        let only_second: HashSet<usize> = [1].into_iter().collect();
        storage.set_selection(Some(&only_second)).await;
        storage.write_at(0, &[7; 30]).await.unwrap();
        storage.close_handles().await.unwrap();
        let doubtful = || async {
            let deadline = Instant::now() + std::time::Duration::from_secs(60);
            let settled = storage.settled_disk_state(vec![10, 20], deadline).await;
            settled.unwrap().1
        };
        assert!(doubtful().await.is_empty());

        // What a move out of the part files leaves behind when the disk is full
        std::fs::write(root.join("a.txt"), [7; 10]).unwrap();
        assert_eq!(doubtful().await, [0]);
        std::fs::remove_file(root.join("a.txt")).unwrap();

        storage.set_selection(None).await;
        storage.promote_file(0).await.unwrap();
        storage.close_handles().await.unwrap();
        assert!(doubtful().await.is_empty());
    }

    #[tokio::test]
    async fn a_file_that_appears_beside_a_part_file_is_left_alone() {
        let meta = parse_torrent(&build_multi_file_torrent()).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let parts = parts_dir_for(&root, "abcd");
        let open = || FilesystemStorage::new(&meta.info, &root).with_parts_dir(parts.clone());
        let only_second: HashSet<usize> = [1].into_iter().collect();
        let first_file = |storage: FilesystemStorage| async move {
            let mut data = [0u8; 10];
            storage.read_at(0, &mut data).await.unwrap();
            storage.write_at(0, &[8; 30]).await.unwrap();
            data
        };

        let storage = open();
        storage.set_selection(Some(&only_second)).await;
        storage.write_at(0, &[7; 30]).await.unwrap();
        storage.close_handles().await.unwrap();
        std::fs::write(root.join("a.txt"), b"not our own").unwrap();

        let storage = open();
        storage.set_selection(Some(&only_second)).await;
        assert_eq!(first_file(storage).await, [7; 10]);
        let theirs = std::fs::read(root.join("a.txt")).unwrap();
        assert_eq!(theirs, b"not our own");

        // Selected at the start, so its own file is in use whatever is left of the part file
        let storage = open();
        assert!(storage.set_selection(None).await.is_empty());
        storage.set_selection(Some(&only_second)).await;
        assert_eq!(&first_file(storage).await, b"not our ow");
    }

    #[tokio::test]
    async fn a_failed_promotion_leaves_its_file_in_doubt() {
        let meta = parse_torrent(&build_multi_file_torrent()).unwrap();
        for fails_first in [false, true] {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().join("root");
            let parts = parts_dir_for(&root, "abcd");
            let storage = FilesystemStorage::new(&meta.info, &root).with_parts_dir(parts.clone());
            let only_second: HashSet<usize> = [1].into_iter().collect();
            storage.set_selection(Some(&only_second)).await;
            storage.write_at(0, &[7; 30]).await.unwrap();
            storage.set_selection(None).await;
            if fails_first {
                std::fs::create_dir(root.join("a.txt")).unwrap();
                assert!(storage.promote_file(0).await.is_err());
                std::fs::remove_dir(root.join("a.txt")).unwrap();
                std::fs::remove_file(parts.join("0")).unwrap();
            }
            storage.promote_file(0).await.unwrap();
            storage.preallocate().await.unwrap();
            storage.close_handles().await.unwrap();
            let deadline = Instant::now() + std::time::Duration::from_secs(60);
            let settled = storage.settled_disk_state(vec![10, 20], deadline).await;
            assert_eq!(settled.unwrap().1.contains(&0), fails_first);
        }
    }

    #[test]
    fn boundary_ranges_cover_first_and_last_piece() {
        assert_eq!(boundary_ranges(10, 50, 16), vec![(0, 6), (38, 12)]);
        assert_eq!(boundary_ranges(3, 5, 16), vec![(0, 5)]);
        assert_eq!(boundary_ranges(10, 20, 16), vec![(0, 20)]);
        assert!(boundary_ranges(0, 0, 16).is_empty());
    }

    #[tokio::test]
    async fn unselected_file_bytes_wait_in_a_part_file_until_selected() {
        let file = |len: i64, name: &[u8]| {
            Value::Dict(vec![
                (b"length".to_vec(), Value::Int(len)),
                (
                    b"path".to_vec(),
                    Value::List(vec![Value::Bytes(name.to_vec())]),
                ),
            ])
        };
        let info = Value::Dict(vec![
            (
                b"files".to_vec(),
                Value::List(vec![file(10, b"a.bin"), file(22, b"b.bin")]),
            ),
            (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
            (b"piece length".to_vec(), Value::Int(16)),
            (b"pieces".to_vec(), Value::Bytes(vec![0; 40])),
        ]);
        let meta =
            parse_torrent(&encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]))).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let parts = parts_dir_for(&root, "abcd");
        let storage = FilesystemStorage::new(&meta.info, &root).with_parts_dir(parts.clone());

        let only_b: HashSet<usize> = [1].into_iter().collect();
        {
            let _io = storage.io_gate.read().await;
            let rerouted = tokio::time::timeout(
                std::time::Duration::from_millis(50),
                storage.set_selection(Some(&only_b)),
            );
            assert!(rerouted.await.is_err());
        }
        assert!(storage.set_selection(Some(&only_b)).await.is_empty());
        let piece0: Vec<u8> = (1u8..=16).collect();
        storage.write_at(0, &piece0).await.unwrap();
        assert!(
            !root.join("a.bin").exists(),
            "unselected file must not appear"
        );
        assert!(parts.join("0").exists());
        let mut back = vec![0u8; 16];
        storage.read_at(0, &mut back).await.unwrap();
        assert_eq!(
            back, piece0,
            "boundary piece reads back through the part file"
        );
        storage.sync_written().await.unwrap();
        storage.close_handles().await.unwrap();
        assert!(
            storage.shadow_handles.lock().is_empty(),
            "close_handles must release part-file descriptors too"
        );

        assert_eq!(storage.set_selection(None).await, vec![0]);
        assert!(!storage.dirty.load(std::sync::atomic::Ordering::Relaxed));
        storage.promote_file(0).await.unwrap();
        assert!(storage.dirty.load(std::sync::atomic::Ordering::Relaxed));
        assert_eq!(
            tokio::fs::read(root.join("a.bin")).await.unwrap(),
            piece0[..10]
        );
        assert!(!parts.exists() && !root.join(PARTS_DIR).exists());
        storage.read_at(0, &mut back).await.unwrap();
        assert_eq!(back, piece0);
    }

    #[tokio::test]
    async fn bep47_padding_files_stay_off_disk_and_read_as_zeros() {
        let file = |len: i64, path: &[u8], attr: Option<&[u8]>| {
            let mut entry = Vec::new();
            if let Some(attr) = attr {
                entry.push((b"attr".to_vec(), Value::Bytes(attr.to_vec())));
            }
            entry.push((b"length".to_vec(), Value::Int(len)));
            entry.push((
                b"path".to_vec(),
                Value::List(
                    path.split(|b| *b == b'/')
                        .map(|c| Value::Bytes(c.to_vec()))
                        .collect(),
                ),
            ));
            Value::Dict(entry)
        };
        let info = Value::Dict(vec![
            (
                b"files".to_vec(),
                Value::List(vec![
                    file(10, b"a.txt", None),
                    file(6, b".pad/6", Some(b"p")),
                    file(4, b"b.txt", Some(b"x")),
                ]),
            ),
            (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
            (b"piece length".to_vec(), Value::Int(16 * 1024)),
            (b"pieces".to_vec(), Value::Bytes(vec![0; 20])),
        ]);
        let meta =
            parse_torrent(&encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]))).unwrap();
        let padding: Vec<bool> = meta.info.files.iter().map(|f| f.padding).collect();
        assert_eq!(padding, [false, true, false]);

        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let storage = FilesystemStorage::new(&meta.info, &root);
        storage.preallocate().await.unwrap();
        let payload: Vec<u8> = (1u8..=20).collect();
        storage.write_at(0, &payload).await.unwrap();
        storage.sync_written().await.unwrap();

        let mut out = vec![0xffu8; 20];
        storage.read_at(0, &mut out).await.unwrap();
        assert_eq!(out[..10], payload[..10]);
        assert_eq!(out[10..16], [0u8; 6]);
        assert_eq!(out[16..], payload[16..]);
        assert!(!root.join(".pad").exists());
        assert_eq!(
            tokio::fs::read(root.join("b.txt")).await.unwrap(),
            payload[16..]
        );
    }

    #[tokio::test]
    async fn a_file_without_a_path_never_touches_the_torrent_root() {
        use crate::core::metainfo::{TorrentMetaInfo, ValidatedTorrentMetaV1Info};
        let info = ValidatedTorrentMetaV1Info {
            name: "root".into(),
            piece_length: 16 * 1024,
            pieces: vec![0; 20],
            private: false,
            files: vec![
                TorrentMetaInfo {
                    path: Vec::new(),
                    length: 0,
                    padding: false,
                    executable: false,
                },
                TorrentMetaInfo {
                    path: vec!["x".into()],
                    length: 1,
                    padding: false,
                    executable: false,
                },
            ],
            single_file_mode: false,
        };
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        tokio::fs::write(&root, vec![7u8; 100]).await.unwrap();
        let storage = FilesystemStorage::new(&info, &root);
        let _ = storage.preallocate().await;
        assert_eq!(tokio::fs::metadata(&root).await.unwrap().len(), 100);
        assert!(storage.layout().files()[0].padding);
    }

    #[tokio::test]
    async fn round_trip_spanning_files() {
        let bytes = build_multi_file_torrent();
        let meta = parse_torrent(&bytes).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");

        let storage = FilesystemStorage::new(&meta.info, &root);
        storage.preallocate().await.unwrap();

        let payload: Vec<u8> = (0u8..30).collect();
        storage.write_at(0, &payload).await.unwrap();
        storage.sync_written().await.unwrap();

        let mut out = vec![0u8; 30];
        storage.read_at(0, &mut out).await.unwrap();
        assert_eq!(out, payload);

        let a = tokio::fs::read(root.join("a.txt")).await.unwrap();
        assert_eq!(a, payload[..10]);
        let b = tokio::fs::read(root.join("sub").join("b.bin"))
            .await
            .unwrap();
        assert_eq!(b, payload[10..]);
    }

    #[tokio::test]
    async fn read_of_missing_file_does_not_create_it() {
        let bytes = build_multi_file_torrent();
        let meta = parse_torrent(&bytes).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let storage = FilesystemStorage::new(&meta.info, &root);
        let mut buf = [0u8; 4];
        assert!(storage.read_at(0, &mut buf).await.is_err());
        assert!(!root.exists());
        storage.write_at(0, &[1, 2, 3, 4]).await.unwrap();
        storage.read_at(0, &mut buf).await.unwrap();
        assert_eq!(buf, [1, 2, 3, 4]);
    }

    #[test]
    fn handle_cache_evicts_least_recently_used() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("f");
        let watch = Arc::new(FileWatch::new(1));
        let file = std::fs::File::create(&path).unwrap();
        let file = Arc::new(WatchedFile::new(file, 0, &watch));
        let quota = private_quota(usize::MAX);
        let mut slots: HashMap<usize, HandleSlot> = (0..MAX_OPEN_HANDLES + 5)
            .map(|i| {
                let slot = HandleSlot {
                    file: file.clone(),
                    path: PathBuf::from(i.to_string()),
                    writable: i % 2 == 0,
                    used: i as u64,
                    _counted: quota.count(),
                };
                (i, slot)
            })
            .collect();
        let mut evicted: Vec<PathBuf> = evict_lru(&mut slots, 0, MAX_OPEN_HANDLES)
            .into_iter()
            .filter(|slot| slot.writable)
            .map(|slot| slot.path)
            .collect();
        evicted.sort();
        assert_eq!(slots.len(), MAX_OPEN_HANDLES);
        assert!(slots.contains_key(&0), "kept index survives");
        assert!(!slots.contains_key(&1) && !slots.contains_key(&5));
        assert!(slots.contains_key(&6));
        assert_eq!(evicted, [PathBuf::from("2"), PathBuf::from("4")]);
    }

    #[tokio::test]
    async fn evicted_writable_handles_are_still_synced_on_close() {
        let files = MAX_OPEN_HANDLES + 6;
        let entries: Vec<_> = (0..files)
            .map(|i| {
                Value::Dict(vec![
                    (b"length".to_vec(), Value::Int(1)),
                    (
                        b"path".to_vec(),
                        Value::List(vec![Value::Bytes(format!("f{i}").into_bytes())]),
                    ),
                ])
            })
            .collect();
        let info = Value::Dict(vec![
            (b"files".to_vec(), Value::List(entries)),
            (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
            (b"piece length".to_vec(), Value::Int(16 * 1024)),
            (b"pieces".to_vec(), Value::Bytes(vec![0; 20])),
        ]);
        let meta =
            parse_torrent(&encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]))).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let storage = FilesystemStorage::new(&meta.info, &tmp.path().join("root"));
        for i in 0..files {
            storage.write_at(i as u64, &[7]).await.unwrap();
        }
        assert_eq!(storage.handles.lock().len(), MAX_OPEN_HANDLES);
        assert_eq!(storage.unsynced.lock().len(), files - MAX_OPEN_HANDLES);
        storage.close_handles().await.unwrap();
        assert!(storage.unsynced.lock().is_empty());
        assert!(!storage.dirty.load(std::sync::atomic::Ordering::Relaxed));
    }

    fn private_quota(limit: usize) -> HandleQuota {
        let quota = HandleQuota {
            cached: Box::leak(Box::new(AtomicUsize::new(0))),
            limit: Box::leak(Box::new(AtomicUsize::new(0))),
            registry: Box::leak(Box::new(Mutex::new(Vec::new()))),
        };
        quota.set_limit(limit);
        quota
    }

    fn one_byte_files(root: &Path, files: usize, quota: HandleQuota) -> FilesystemStorage {
        let entries: Vec<_> = (0..files)
            .map(|i| {
                Value::Dict(vec![
                    (b"length".to_vec(), Value::Int(1)),
                    (
                        b"path".to_vec(),
                        Value::List(vec![Value::Bytes(format!("f{i}").into_bytes())]),
                    ),
                ])
            })
            .collect();
        let info = Value::Dict(vec![
            (b"files".to_vec(), Value::List(entries)),
            (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
            (b"piece length".to_vec(), Value::Int(16 * 1024)),
            (b"pieces".to_vec(), Value::Bytes(vec![0; 20])),
        ]);
        let meta =
            parse_torrent(&encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]))).unwrap();
        FilesystemStorage::with_quota(&meta.info, root, quota)
    }

    fn cached_in(storage: &FilesystemStorage) -> usize {
        storage.handles.lock().len()
    }

    #[test]
    fn the_handle_budget_is_a_quarter_of_the_soft_limit_within_bounds() {
        assert_eq!(handle_budget_for(Some(100)), 64);
        assert_eq!(handle_budget_for(Some(256)), 64);
        assert_eq!(handle_budget_for(Some(1_024)), 256);
        assert_eq!(handle_budget_for(Some(8_192)), 2_048);
        assert_eq!(handle_budget_for(Some(1_048_576)), 4_096);
        assert_eq!(handle_budget_for(None), 8_192);
    }

    #[tokio::test]
    async fn new_storages_charge_the_process_wide_count() {
        let meta = parse_torrent(&build_multi_file_torrent()).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let storage = FilesystemStorage::new(&meta.info, &tmp.path().join("root"));
        assert!(std::ptr::eq(storage.quota.cached, &CACHED_HANDLES));
        assert!(std::ptr::eq(storage.quota.limit, &HANDLE_BUDGET));
        storage.write_at(0, &[1u8; 30]).await.unwrap();
        assert_eq!(cached_in(&storage), 2);
        assert!(cached_handle_count() >= 2);
    }

    #[tokio::test]
    async fn cached_handles_are_counted_once_per_slot() {
        let quota = private_quota(usize::MAX);
        let tmp = tempfile::tempdir().unwrap();
        let storage = one_byte_files(&tmp.path().join("root"), 5, quota);
        for i in 0..5u64 {
            storage.write_at(i, &[7]).await.unwrap();
        }
        assert_eq!(quota.cached(), 5);

        let clones: Vec<HandleSlot> = storage.handles.lock().values().cloned().collect();
        assert_eq!(quota.cached(), 5);
        storage.sync_written().await.unwrap();
        drop(clones);
        assert_eq!(quota.cached(), 5);

        storage.close_handles().await.unwrap();
        assert_eq!(quota.cached(), 0);

        let mut byte = [0u8; 1];
        storage.read_at(0, &mut byte).await.unwrap();
        assert_eq!(quota.cached(), 1);
        storage.write_at(0, &[8]).await.unwrap();
        assert!(storage.handles.lock()[&0].writable);
        assert_eq!(quota.cached(), 1);
        drop(storage);
        assert_eq!(quota.cached(), 0);
    }

    fn held_in(storage: &FilesystemStorage) -> Vec<usize> {
        let mut held: Vec<usize> = storage.handles.lock().keys().copied().collect();
        held.sort_unstable();
        held
    }

    #[tokio::test]
    async fn an_idle_torrent_gives_handles_back() {
        let quota = private_quota(8);
        let tmp = tempfile::tempdir().unwrap();
        let idle = one_byte_files(&tmp.path().join("idle"), 6, quota);
        for i in 0..6u8 {
            idle.write_at(u64::from(i), &[0xa0 + i]).await.unwrap();
        }
        let busy = one_byte_files(&tmp.path().join("busy"), 10, quota);
        for i in 0..10u8 {
            busy.write_at(u64::from(i), &[i]).await.unwrap();
            assert!(
                quota.cached() <= 8,
                "{} cached after file {i}",
                quota.cached()
            );
        }
        let held = held_in(&busy);
        assert!(!held.is_empty());
        assert_eq!(held, (10 - held.len()..10).collect::<Vec<_>>());
        assert!(cached_in(&idle) < 6);

        let mut byte = [0u8; 1];
        idle.read_at(0, &mut byte).await.unwrap();
        assert_eq!(byte, [0xa0]);
        assert!(idle.handles.lock().contains_key(&0));
        assert!(quota.cached() <= 8);
    }

    #[tokio::test]
    async fn the_globally_oldest_handle_goes_first() {
        let quota = private_quota(8);
        let budget = quota.limit.load(Ordering::Relaxed);
        let tmp = tempfile::tempdir().unwrap();
        let storages: Vec<_> = (0..3)
            .map(|s| one_byte_files(&tmp.path().join(format!("t{s}")), 3, quota))
            .collect();
        let mut order = vec![
            (0, 0),
            (1, 0),
            (2, 0),
            (0, 1),
            (1, 1),
            (2, 1),
            (0, 2),
            (1, 2),
        ];
        assert_eq!(order.len(), budget);
        for &(s, f) in &order {
            storages[s].write_at(f as u64, &[1]).await.unwrap();
        }
        assert_eq!(quota.cached(), budget);

        let mut byte = [0u8; 1];
        storages[0].read_at(0, &mut byte).await.unwrap();
        order.remove(0);
        order.push((0, 0));
        storages[2].write_at(2, &[1]).await.unwrap();
        order.push((2, 2));

        let present: Vec<bool> = order
            .iter()
            .map(|&(s, f)| storages[s].handles.lock().contains_key(&f))
            .collect();
        let gone = present.iter().take_while(|p| !**p).count();
        assert!(gone >= 1, "nothing was evicted: {present:?}");
        assert!(
            present[gone..].iter().all(|p| *p),
            "evicted out of order: {present:?}"
        );
        assert!(gone < budget, "the recent handles went too: {present:?}");
        assert!(quota.cached() <= budget);
    }

    #[tokio::test]
    async fn a_writable_handle_evicted_from_another_torrent_is_still_flushed() {
        let quota = private_quota(8);
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("a");
        let a = one_byte_files(&root, 1, quota);
        a.write_at(0, &[5]).await.unwrap();
        let b = one_byte_files(&tmp.path().join("b"), 10, quota);
        for i in 0..10u64 {
            b.write_at(i, &[6]).await.unwrap();
        }
        assert!(!a.handles.lock().contains_key(&0));
        assert!(a.unsynced.lock().contains(&root.join("f0")));
        assert!(a.dirty.load(Ordering::Relaxed));

        a.sync_written().await.unwrap();
        assert!(!a.dirty.load(Ordering::Relaxed));
        assert!(a.unsynced.lock().is_empty());
        let mut byte = [0u8; 1];
        a.read_at(0, &mut byte).await.unwrap();
        assert_eq!(byte, [5]);
    }

    #[tokio::test]
    async fn a_promotion_whose_handle_is_evicted_mid_copy_is_flushed_next_time() {
        let file = |len: i64, name: &[u8]| {
            Value::Dict(vec![
                (b"length".to_vec(), Value::Int(len)),
                (
                    b"path".to_vec(),
                    Value::List(vec![Value::Bytes(name.to_vec())]),
                ),
            ])
        };
        let info = Value::Dict(vec![
            (
                b"files".to_vec(),
                Value::List(vec![file(10, b"a.bin"), file(22, b"b.bin")]),
            ),
            (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
            (b"piece length".to_vec(), Value::Int(16)),
            (b"pieces".to_vec(), Value::Bytes(vec![0; 40])),
        ]);
        let meta =
            parse_torrent(&encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]))).unwrap();
        let quota = private_quota(8);
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let storage = Arc::new(
            FilesystemStorage::with_quota(&meta.info, &root, quota)
                .with_parts_dir(parts_dir_for(&root, "abcd")),
        );
        let only_b: HashSet<usize> = [1].into_iter().collect();
        storage.set_selection(Some(&only_b)).await;
        let piece0: Vec<u8> = (1u8..=16).collect();
        storage.write_at(0, &piece0).await.unwrap();
        assert_eq!(storage.set_selection(None).await, vec![0]);
        storage.sync_written().await.unwrap();

        let hold = storage.hold_next_write();
        let promotion = tokio::spawn({
            let storage = Arc::clone(&storage);
            async move { storage.promote_file(0).await }
        });
        hold.reached.notified().await;
        assert!(storage.handles.lock().contains_key(&0));
        let other = one_byte_files(&tmp.path().join("other"), 10, quota);
        for i in 0..10u64 {
            other.write_at(i, &[1]).await.unwrap();
        }
        assert!(!storage.handles.lock().contains_key(&0));
        storage.sync_written().await.unwrap();
        assert!(storage.unsynced.lock().is_empty());
        assert!(!storage.dirty.load(Ordering::Relaxed));

        hold.release.notify_one();
        promotion.await.unwrap().unwrap();
        assert!(storage.dirty.load(Ordering::Relaxed));
        assert!(storage.unsynced.lock().contains(&root.join("a.bin")));
        assert_eq!(
            tokio::fs::read(root.join("a.bin")).await.unwrap(),
            piece0[..10]
        );
        storage.sync_written().await.unwrap();
        assert!(storage.unsynced.lock().is_empty());
        assert!(!storage.dirty.load(Ordering::Relaxed));
    }

    #[test]
    fn a_missing_part_file_is_nothing_to_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("0");
        assert!(open_part_file(&path).unwrap().is_none());
        std::fs::write(&path, b"part").unwrap();
        assert!(open_part_file(&path).unwrap().is_some());
    }

    #[cfg(unix)]
    fn mode_bits_are_enforced(unreadable: &Path) -> bool {
        let enforced = std::fs::File::open(unreadable).is_err();
        if !enforced {
            eprintln!(
                "SKIPPED: this process opens files whatever their mode (running as root?), so nothing was checked"
            );
        }
        enforced
    }

    #[cfg(unix)]
    #[test]
    fn an_unreadable_part_file_is_an_error() {
        use std::os::unix::fs::PermissionsExt;
        let tmp = tempfile::tempdir().unwrap();
        let path = file_with_mode(tmp.path(), "0", 0o000);
        let enforced = mode_bits_are_enforced(&path);
        let result = open_part_file(&path);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        if !enforced {
            return;
        }
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_promotion_that_cannot_open_its_part_file_fails_and_keeps_it() {
        use std::os::unix::fs::PermissionsExt;
        let file = |len: i64, name: &[u8]| {
            Value::Dict(vec![
                (b"length".to_vec(), Value::Int(len)),
                (
                    b"path".to_vec(),
                    Value::List(vec![Value::Bytes(name.to_vec())]),
                ),
            ])
        };
        let info = Value::Dict(vec![
            (
                b"files".to_vec(),
                Value::List(vec![file(10, b"a.bin"), file(22, b"b.bin")]),
            ),
            (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
            (b"piece length".to_vec(), Value::Int(16)),
            (b"pieces".to_vec(), Value::Bytes(vec![0; 40])),
        ]);
        let meta =
            parse_torrent(&encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]))).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let parts = parts_dir_for(&root, "abcd");
        let storage = FilesystemStorage::new(&meta.info, &root).with_parts_dir(parts.clone());
        let only_b: HashSet<usize> = [1].into_iter().collect();
        storage.set_selection(Some(&only_b)).await;
        let piece0: Vec<u8> = (1u8..=16).collect();
        storage.write_at(0, &piece0).await.unwrap();
        storage.sync_written().await.unwrap();
        storage.close_handles().await.unwrap();
        let part = parts.join("0");
        assert!(part.exists());

        std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o000)).unwrap();
        if !mode_bits_are_enforced(&part) {
            std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o600)).unwrap();
            return;
        }
        assert_eq!(storage.set_selection(None).await, vec![0]);
        let failed = storage.promote_file(0).await;
        let _ = std::fs::set_permissions(&part, std::fs::Permissions::from_mode(0o600));
        assert!(failed.is_err());
        assert!(storage.is_shadowed(0));
        assert!(part.exists());
        assert!(!root.join("a.bin").exists());

        storage.promote_file(0).await.unwrap();
        assert_eq!(
            tokio::fs::read(root.join("a.bin")).await.unwrap(),
            piece0[..10]
        );
        assert!(!part.exists());
    }

    #[tokio::test]
    async fn the_count_never_exceeds_the_budget_after_an_open() {
        let quota = private_quota(8);
        let budget = quota.limit.load(Ordering::Relaxed);
        let tmp = tempfile::tempdir().unwrap();
        let files = 5u64;
        let storages: Vec<_> = (0..3)
            .map(|s| one_byte_files(&tmp.path().join(format!("t{s}")), files as usize, quota))
            .collect();
        let value = |s: usize, f: u64| (s as u64 * files + f + 1) as u8;
        for round in 0..3u64 {
            for step in 0..files {
                for (s, storage) in storages.iter().enumerate() {
                    let f = (step + round + s as u64) % files;
                    if round == 0 {
                        storage.write_at(f, &[value(s, f)]).await.unwrap();
                    } else {
                        let mut byte = [0u8; 1];
                        storage.read_at(f, &mut byte).await.unwrap();
                        assert_eq!(byte, [value(s, f)]);
                    }
                    assert!(
                        quota.cached() <= budget,
                        "{} cached after round {round}, torrent {s}, file {f}",
                        quota.cached()
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn a_dropped_storage_leaves_the_registry() {
        let quota = private_quota(usize::MAX);
        let tmp = tempfile::tempdir().unwrap();
        let kept = one_byte_files(&tmp.path().join("kept"), 2, quota);
        let dropped = one_byte_files(&tmp.path().join("dropped"), 3, quota);
        for i in 0..2u64 {
            kept.write_at(i, &[1]).await.unwrap();
        }
        for i in 0..3u64 {
            dropped.write_at(i, &[2]).await.unwrap();
        }
        assert_eq!(quota.registry.lock().len(), 4);
        assert_eq!(quota.cached(), 5);

        let gone = Arc::as_ptr(&dropped.unsynced);
        drop(dropped);
        {
            let registry = quota.registry.lock();
            assert_eq!(registry.len(), 2);
            assert!(registry.iter().all(|entry| entry.slots.strong_count() > 0
                && !std::ptr::eq(entry.unsynced.as_ptr(), gone)));
        }
        assert_eq!(quota.cached(), 2);
        let mut byte = [0u8; 1];
        kept.read_at(1, &mut byte).await.unwrap();
        assert_eq!(byte, [1]);
    }

    #[tokio::test]
    async fn a_budget_smaller_than_the_active_torrents_still_works() {
        let quota = private_quota(0);
        let budget = quota.limit.load(Ordering::Relaxed);
        let tmp = tempfile::tempdir().unwrap();
        let storages: Vec<_> = (0..budget + 4)
            .map(|s| one_byte_files(&tmp.path().join(format!("t{s}")), 2, quota))
            .collect();
        let value = |round: usize, s: usize, f: usize| (round * 64 + s * 2 + f + 1) as u8;
        for round in 0..3 {
            for (s, storage) in storages.iter().enumerate() {
                for f in 0..2 {
                    storage
                        .write_at(f as u64, &[value(round, s, f)])
                        .await
                        .unwrap();
                }
            }
            storages[round].sync_written().await.unwrap();
            for (s, storage) in storages.iter().enumerate().rev() {
                for f in 0..2 {
                    let mut byte = [0u8; 1];
                    storage.read_at(f as u64, &mut byte).await.unwrap();
                    assert_eq!(byte, [value(round, s, f)], "round {round}, torrent {s}");
                }
            }
        }
        assert!(quota.cached() <= budget, "{} cached", quota.cached());
        for storage in &storages {
            storage.close_handles().await.unwrap();
            assert!(!storage.dirty.load(Ordering::Relaxed));
        }
        assert_eq!(quota.cached(), 0);
    }

    #[test]
    fn concurrent_io_across_torrents_under_a_tiny_budget_finishes() {
        const FILES: usize = 6;
        fn value(s: usize, f: usize) -> u8 {
            (s * 16 + f + 1) as u8
        }
        let quota = private_quota(0);
        let budget = quota.limit.load(Ordering::Relaxed);
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().to_path_buf();
        let (done, finished) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(4)
                .enable_all()
                .build()
                .unwrap();
            let cached = rt.block_on(async move {
                let storages: Arc<Vec<FilesystemStorage>> = Arc::new(
                    (0..4)
                        .map(|s| one_byte_files(&root.join(format!("t{s}")), FILES, quota))
                        .collect(),
                );
                for (s, storage) in storages.iter().enumerate() {
                    for f in 0..FILES {
                        storage.write_at(f as u64, &[value(s, f)]).await.unwrap();
                    }
                }
                let workers: Vec<_> = (0..8usize)
                    .map(|task| {
                        let storages = Arc::clone(&storages);
                        tokio::spawn(async move {
                            for op in 0..50usize {
                                let s = (task + op) % storages.len();
                                let f = (task * 5 + op * 7) % FILES;
                                let storage = &storages[s];
                                match (task + op) % 5 {
                                    0 => storage.sync_written().await.unwrap(),
                                    1 | 2 => {
                                        storage.write_at(f as u64, &[value(s, f)]).await.unwrap()
                                    }
                                    _ => {
                                        let mut byte = [0u8; 1];
                                        storage.read_at(f as u64, &mut byte).await.unwrap();
                                        assert_eq!(byte, [value(s, f)], "torrent {s}, file {f}");
                                    }
                                }
                            }
                        })
                    })
                    .collect();
                for worker in workers {
                    worker.await.unwrap();
                }
                for (s, storage) in storages.iter().enumerate() {
                    for f in 0..FILES {
                        let mut byte = [0u8; 1];
                        storage.read_at(f as u64, &mut byte).await.unwrap();
                        assert_eq!(byte, [value(s, f)], "torrent {s}, file {f}");
                    }
                }
                quota.cached()
            });
            let _ = done.send(cached);
        });
        let cached = finished
            .recv_timeout(std::time::Duration::from_secs(60))
            .expect("the workload hung or panicked");
        assert!(cached <= budget, "{cached} cached");
    }

    #[tokio::test]
    async fn under_budget_the_cache_keeps_its_usual_size() {
        let quota = private_quota(10_000);
        let tmp = tempfile::tempdir().unwrap();
        let storage = one_byte_files(&tmp.path().join("root"), 70, quota);
        for i in 0..70u64 {
            storage.write_at(i, &[3]).await.unwrap();
        }
        assert_eq!(cached_in(&storage), MAX_OPEN_HANDLES);
        assert_eq!(quota.cached(), MAX_OPEN_HANDLES);
    }

    #[tokio::test]
    async fn evicted_writable_paths_are_still_queued_for_syncing() {
        let quota = private_quota(4);
        let budget = quota.limit.load(Ordering::Relaxed);
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let files = 12;
        let storage = one_byte_files(&root, files, quota);
        for i in 0..files as u64 {
            storage.write_at(i, &[9]).await.unwrap();
        }
        let cached = cached_in(&storage);
        assert!(cached <= budget);
        let oldest: HashSet<PathBuf> = (0..files - cached)
            .map(|i| root.join(format!("f{i}")))
            .collect();
        assert_eq!(*storage.unsynced.lock(), oldest);
        assert!(oldest.contains(&root.join("f0")));

        storage.close_handles().await.unwrap();
        assert!(storage.unsynced.lock().is_empty());
        assert!(!storage.dirty.load(Ordering::Relaxed));
        assert_eq!(quota.cached(), 0);
    }

    #[tokio::test]
    async fn a_write_that_lands_after_a_flush_is_flushed_next_time() {
        let meta = parse_torrent(&build_multi_file_torrent()).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let storage = Arc::new(FilesystemStorage::new(&meta.info, &tmp.path().join("root")));
        let hold = storage.hold_next_write();
        let writer = tokio::spawn({
            let storage = Arc::clone(&storage);
            async move { storage.write_at(0, &[7u8; 10]).await }
        });
        hold.reached.notified().await;
        storage.sync_written().await.unwrap();
        hold.release.notify_one();
        writer.await.unwrap().unwrap();

        assert!(storage.dirty.load(Ordering::Relaxed));
        FAIL_SYNC_UNDER.lock().push(tmp.path().to_path_buf());
        let next = storage.sync_written().await;
        FAIL_SYNC_UNDER.lock().retain(|dir| dir != tmp.path());
        assert!(next.is_err(), "the next flush skipped the late write");
    }

    #[tokio::test]
    async fn a_write_whose_handle_was_evicted_during_a_flush_is_queued_again() {
        let quota = private_quota(usize::MAX);
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let storage = Arc::new(one_byte_files(&root, MAX_OPEN_HANDLES + 1, quota));
        let hold = storage.hold_next_write();
        let writer = tokio::spawn({
            let storage = Arc::clone(&storage);
            async move { storage.write_at(0, &[1]).await }
        });
        hold.reached.notified().await;
        for i in 1..=MAX_OPEN_HANDLES as u64 {
            storage.write_at(i, &[2]).await.unwrap();
        }
        assert!(storage.unsynced.lock().contains(&root.join("f0")));
        storage.sync_written().await.unwrap();
        assert!(storage.unsynced.lock().is_empty());

        hold.release.notify_one();
        writer.await.unwrap().unwrap();
        assert!(storage.unsynced.lock().contains(&root.join("f0")));
        assert!(storage.dirty.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn a_failed_flush_is_remembered_after_later_flushes_succeed() {
        let meta = parse_torrent(&build_multi_file_torrent()).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let storage = FilesystemStorage::new(&meta.info, &tmp.path().join("root"));
        storage.write_at(0, &[7u8; 16]).await.unwrap();
        storage.sync_written().await.unwrap();
        assert!(!storage.flush_has_failed());

        storage.write_at(0, &[8u8; 16]).await.unwrap();
        FAIL_SYNC_UNDER.lock().push(tmp.path().to_path_buf());
        let failed = storage.sync_written().await;
        FAIL_SYNC_UNDER.lock().retain(|dir| dir != tmp.path());
        assert!(failed.is_err());
        storage.sync_written().await.unwrap();
        storage.close_handles().await.unwrap();
        assert!(storage.flush_has_failed());
    }

    async fn fail_a_flush_under(root: &Path) {
        let meta = parse_torrent(&build_multi_file_torrent()).unwrap();
        let storage = FilesystemStorage::new(&meta.info, root);
        storage.write_at(0, &[7u8; 16]).await.unwrap();
        FAIL_SYNC_UNDER.lock().push(root.to_path_buf());
        let failed = storage.sync_written().await;
        FAIL_SYNC_UNDER.lock().retain(|dir| dir != root);
        assert!(failed.is_err());
    }

    #[tokio::test]
    async fn a_failed_flush_disqualifies_a_new_storage_for_the_same_files() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        fail_a_flush_under(&root).await;
        let meta = parse_torrent(&build_multi_file_torrent()).unwrap();
        let rebuilt = FilesystemStorage::new(&meta.info, &root);
        assert!(rebuilt.flush_has_failed());
    }

    #[tokio::test]
    async fn a_failed_flush_elsewhere_does_not_disqualify_a_storage() {
        let tmp = tempfile::tempdir().unwrap();
        fail_a_flush_under(&tmp.path().join("root")).await;
        let other = tempfile::tempdir().unwrap();
        let meta = parse_torrent(&build_multi_file_torrent()).unwrap();
        let elsewhere = FilesystemStorage::new(&meta.info, &other.path().join("root"));
        assert!(!elsewhere.flush_has_failed());
    }

    #[tokio::test]
    async fn close_handles_releases_cached_descriptors() {
        let bytes = build_multi_file_torrent();
        let meta = parse_torrent(&bytes).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");

        let storage = FilesystemStorage::new(&meta.info, &root);
        storage.preallocate().await.unwrap();

        let payload: Vec<u8> = (0u8..30).collect();
        storage.write_at(0, &payload).await.unwrap();
        assert!(
            !storage.handles.lock().is_empty(),
            "expected at least one cached handle after a write"
        );

        storage.close_handles().await.unwrap();
        assert!(
            storage.handles.lock().is_empty(),
            "close_handles must clear all cached file handles"
        );

        let mut out = vec![0u8; 30];
        storage.read_at(0, &mut out).await.unwrap();
        assert_eq!(out, payload);
    }

    #[tokio::test]
    async fn close_handles_reports_a_failed_sync_once() {
        let bytes = build_multi_file_torrent();
        let meta = parse_torrent(&bytes).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let storage = FilesystemStorage::new(&meta.info, &tmp.path().join("root"));
        storage.write_at(0, &[7u8; 16]).await.unwrap();

        FAIL_SYNC_UNDER.lock().push(tmp.path().to_path_buf());
        let first = storage.close_handles().await;
        FAIL_SYNC_UNDER.lock().retain(|dir| dir != tmp.path());
        assert!(first.is_err());
        storage.close_handles().await.unwrap();
    }

    #[tokio::test]
    async fn close_handles_syncs_only_writable_handles() {
        let bytes = build_multi_file_torrent();
        let meta = parse_torrent(&bytes).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let storage = FilesystemStorage::new(&meta.info, &tmp.path().join("root"));
        storage.preallocate().await.unwrap();
        let mut head = [0u8; 10];
        storage.read_at(0, &mut head).await.unwrap();
        storage.write_at(10, &[7u8; 20]).await.unwrap();

        let mut cached: Vec<(usize, HandleSlot)> = storage
            .handles
            .lock()
            .iter()
            .map(|(&idx, slot)| (idx, slot.clone()))
            .collect();
        cached.sort_by_key(|(idx, _)| *idx);
        let slots: Vec<HandleSlot> = cached.into_iter().map(|(_, slot)| slot).collect();
        assert_eq!(
            slots.iter().map(|slot| slot.writable).collect::<Vec<_>>(),
            [false, true]
        );
        let synced = writable_handles(slots.clone());
        assert_eq!(synced.len(), 1);
        assert!(Arc::ptr_eq(&synced[0], &slots[1].file));

        drop(slots);
        storage.close_handles().await.unwrap();
        assert!(storage.handles.lock().is_empty());
        assert!(!storage.dirty.load(std::sync::atomic::Ordering::Relaxed));
    }

    #[tokio::test]
    async fn rejects_out_of_range() {
        let bytes = build_multi_file_torrent();
        let meta = parse_torrent(&bytes).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let storage = FilesystemStorage::new(&meta.info, &tmp.path().join("root"));
        let err = storage.write_at(25, &[0u8; 10]).await.unwrap_err();
        assert!(matches!(err, StorageError::OutOfRange { .. }));
    }

    #[tokio::test]
    async fn existing_payload_detection_ignores_missing_and_empty_files() {
        let bytes = build_multi_file_torrent();
        let meta = parse_torrent(&bytes).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let storage = FilesystemStorage::new(&meta.info, &root);

        assert!(!storage.has_existing_payload_files().await);

        tokio::fs::create_dir_all(root.join("sub")).await.unwrap();
        tokio::fs::File::create(root.join("a.txt")).await.unwrap();
        assert!(!storage.has_existing_payload_files().await);

        tokio::fs::write(root.join("sub").join("b.bin"), b"x")
            .await
            .unwrap();
        assert!(
            storage.has_existing_payload_files().await,
            "partial payload must still trigger a recovery scan"
        );

        tokio::fs::write(root.join("a.txt"), b"hello")
            .await
            .unwrap();
        assert!(storage.has_existing_payload_files().await);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn preallocated_holes_are_not_existing_payload() {
        let bytes = build_multi_file_torrent();
        let meta = parse_torrent(&bytes).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let storage = FilesystemStorage::new(&meta.info, &tmp.path().join("root"));
        storage.preallocate().await.unwrap();
        assert!(!storage.has_existing_payload_files().await);
        storage.write_at(0, b"x").await.unwrap();
        assert!(storage.has_existing_payload_files().await);
    }

    #[tokio::test]
    async fn cached_blocks_of_one_piece_cost_one_storage_read() {
        let bytes = build_multi_file_torrent();
        let meta = parse_torrent(&bytes).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let storage = FilesystemStorage::new(&meta.info, &tmp.path().join("root"));
        let payload: Vec<u8> = (0u8..30).collect();
        storage.write_at(0, &payload).await.unwrap();
        for i in 0..6u64 {
            let got = storage.read_block_cached(0, 30, i * 5, 5).await.unwrap();
            assert_eq!(&got[..], &payload[(i * 5) as usize..(i * 5 + 5) as usize]);
        }
        assert_eq!(storage.read_cache_loads(), 1);
        storage.write_at(3, &[99]).await.unwrap();
        let got = storage.read_block_cached(0, 30, 0, 5).await.unwrap();
        assert_eq!(got[3], 99);
        assert_eq!(storage.read_cache_loads(), 2);
        storage.invalidate_read_cache();
        storage.read_block_cached(0, 30, 0, 5).await.unwrap();
        assert_eq!(storage.read_cache_loads(), 3);
    }

    #[tokio::test]
    async fn read_owned_spans_files_in_one_buffer() {
        let bytes = build_multi_file_torrent();
        let meta = parse_torrent(&bytes).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let storage = FilesystemStorage::new(&meta.info, &tmp.path().join("root"));
        let payload: Vec<u8> = (0u8..30).collect();
        storage.write_at(0, &payload).await.unwrap();
        assert_eq!(storage.read_owned(5, 10).await.unwrap(), &payload[5..15]);
        assert!(storage.read_owned(25, 10).await.is_err());
    }

    #[cfg(unix)]
    fn mode_of(path: &Path) -> u32 {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
    }

    #[cfg(unix)]
    fn file_with_mode(dir: &Path, name: &str, mode: u32) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        std::fs::write(&path, b"data").unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
        path
    }

    #[cfg(unix)]
    #[test]
    fn executable_bits_follow_the_read_bits() {
        assert_eq!(executable_bits(0o644), 0o111);
        assert_eq!(executable_bits(0o600), 0o100);
        assert_eq!(executable_bits(0o640), 0o110);
        assert_eq!(executable_bits(0o604), 0o101);
        assert_eq!(executable_bits(0o000), 0o100);
    }

    #[cfg(unix)]
    #[test]
    fn set_executable_adds_x_wherever_read_is_granted() {
        let tmp = tempfile::tempdir().unwrap();
        for (before, after) in [
            (0o644, 0o755),
            (0o600, 0o700),
            (0o640, 0o750),
            (0o664, 0o775),
            (0o400, 0o500),
        ] {
            let path = file_with_mode(tmp.path(), &format!("m{before:o}"), before);
            set_executable(&path).unwrap();
            assert_eq!(mode_of(&path), after, "from {before:o}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn set_executable_leaves_a_file_that_already_has_exec_bits_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let path = file_with_mode(tmp.path(), "tool", 0o754);
        set_executable(&path).unwrap();
        assert_eq!(mode_of(&path), 0o754);
        let owner_only = file_with_mode(tmp.path(), "mine", 0o710);
        set_executable(&owner_only).unwrap();
        assert_eq!(mode_of(&owner_only), 0o710);
    }

    #[cfg(unix)]
    #[test]
    fn set_executable_never_follows_a_symlink_or_touches_a_directory() {
        let tmp = tempfile::tempdir().unwrap();
        let target = file_with_mode(tmp.path(), "target", 0o644);
        let link = tmp.path().join("link");
        std::os::unix::fs::symlink(&target, &link).unwrap();
        assert!(set_executable(&link).is_err());
        assert_eq!(mode_of(&target), 0o644);

        let dir = tmp.path().join("dir");
        std::fs::create_dir(&dir).unwrap();
        let before = mode_of(&dir);
        set_executable(&dir).unwrap();
        assert_eq!(mode_of(&dir), before);
    }

    #[cfg(unix)]
    fn executable_fixture() -> (tempfile::TempDir, FilesystemStorage, PathBuf) {
        use crate::bencode::{encode_to_vec, Value};
        let file = |len: i64, name: &[u8], attr: Option<&[u8]>| {
            let mut entry = Vec::new();
            if let Some(attr) = attr {
                entry.push((b"attr".to_vec(), Value::Bytes(attr.to_vec())));
            }
            entry.push((b"length".to_vec(), Value::Int(len)));
            entry.push((
                b"path".to_vec(),
                Value::List(vec![Value::Bytes(name.to_vec())]),
            ));
            Value::Dict(entry)
        };
        let info = Value::Dict(vec![
            (
                b"files".to_vec(),
                Value::List(vec![
                    file(10, b"plain.txt", None),
                    file(4, b"run.sh", Some(b"x")),
                    file(0, b"empty.sh", Some(b"x")),
                ]),
            ),
            (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
            (b"piece length".to_vec(), Value::Int(16 * 1024)),
            (b"pieces".to_vec(), Value::Bytes(vec![0; 20])),
        ]);
        let meta =
            parse_torrent(&encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]))).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        (tmp, FilesystemStorage::new(&meta.info, &root), root)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn completing_an_x_file_sets_its_exec_bits_and_leaves_siblings_alone() {
        let (_tmp, storage, root) = executable_fixture();
        storage.preallocate().await.unwrap();
        storage.write_at(0, &[7u8; 14]).await.unwrap();
        storage.sync_written().await.unwrap();

        storage.files_completed(&[0, 1]).await;
        assert_ne!(mode_of(&root.join("run.sh")) & 0o111, 0);
        assert_eq!(mode_of(&root.join("plain.txt")) & 0o111, 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn preallocation_marks_empty_x_files_executable_at_creation() {
        let (_tmp, storage, root) = executable_fixture();
        storage.preallocate().await.unwrap();
        assert_ne!(mode_of(&root.join("empty.sh")) & 0o111, 0);
        assert_eq!(mode_of(&root.join("run.sh")) & 0o111, 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn settling_only_touches_promoted_x_files_that_are_fully_downloaded() {
        let (_tmp, storage, root) = executable_fixture();
        storage.preallocate().await.unwrap();
        let run = root.join("run.sh");

        storage.settle_promoted_files(&[0, 1, 2], &[10, 3, 0]).await;
        assert_eq!(mode_of(&run) & 0o111, 0, "run.sh is not fully downloaded");

        storage.settle_promoted_files(&[0, 2], &[10, 4, 0]).await;
        assert_eq!(mode_of(&run) & 0o111, 0, "run.sh was not promoted");

        storage.settle_promoted_files(&[0, 1, 2], &[10, 4, 0]).await;
        assert_ne!(mode_of(&run) & 0o111, 0);
        assert_eq!(mode_of(&root.join("plain.txt")) & 0o111, 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn marking_a_missing_or_unknown_file_neither_panics_nor_creates_it() {
        let (_tmp, storage, root) = executable_fixture();
        storage.files_completed(&[1, 99]).await;
        storage.settle_promoted_files(&[1, 99], &[10, 4]).await;
        assert!(!root.join("run.sh").exists());
    }

    fn flat_torrent(lengths: &[u64], piece_length: u32) -> ValidatedTorrentMetaV1Info {
        use crate::core::metainfo::TorrentMetaInfo;
        let total: u64 = lengths.iter().sum();
        ValidatedTorrentMetaV1Info {
            name: "root".into(),
            piece_length,
            pieces: vec![0; 20 * total.div_ceil(u64::from(piece_length)) as usize],
            private: false,
            files: lengths
                .iter()
                .enumerate()
                .map(|(i, &length)| TorrentMetaInfo {
                    path: vec![format!("f{i}")],
                    length,
                    padding: false,
                    executable: false,
                })
                .collect(),
            single_file_mode: false,
        }
    }

    #[test]
    fn an_unused_storage_holds_no_slot_per_file() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = FilesystemStorage::new(&flat_torrent(&[1; 1000], 1000), tmp.path());
        assert_eq!(storage.handles.lock().capacity(), 0);
        assert_eq!(storage.shadow_handles.lock().capacity(), 0);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[tokio::test]
    async fn a_piece_that_is_all_hole_is_neither_read_nor_hashed() {
        const PIECE: usize = 256 * 1024;
        let tmp = tempfile::tempdir().unwrap();
        let info = flat_torrent(&[8 * PIECE as u64], PIECE as u32);
        let storage = FilesystemStorage::new(&info, tmp.path());
        storage.preallocate().await.unwrap();
        storage
            .write_at(2 * PIECE as u64 + 100, b"data")
            .await
            .unwrap();
        storage
            .write_at(4 * PIECE as u64, &vec![1; 3 * PIECE])
            .await
            .unwrap();

        let check = |piece: usize, skip_holes: bool| {
            let storage = &storage;
            async move {
                let hashed = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let seen = Arc::clone(&hashed);
                let offset = (piece * PIECE) as u64;
                let (ok, _) = storage
                    .read_and_verify(offset, PIECE, Vec::new(), skip_holes, move |_| {
                        seen.store(true, Ordering::Relaxed);
                        true
                    })
                    .await
                    .unwrap();
                assert_eq!(ok, hashed.load(Ordering::Relaxed));
                hashed.load(Ordering::Relaxed)
            }
        };
        assert!(!check(0, true).await);
        assert!(check(0, false).await, "a piece of real zeros is still read");
        assert!(check(2, true).await, "a piece with any data is read");
        assert!(check(5, true).await, "a piece amid data is read");
        assert!(!check(7, true).await);
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn a_compressed_file_is_not_taken_for_a_hole() {
        use std::os::fd::AsRawFd;
        let tmp = tempfile::tempdir().unwrap();
        let payload = [7u8; 1600];
        let storage = FilesystemStorage::new(&flat_torrent(&[1600], 1600), tmp.path());
        let file = std::fs::File::create(tmp.path().join("f0")).unwrap();
        // A decmpfs type 3 attribute whose data starts with 0xff is stored as written
        let mut attr = b"fpmc\x03\0\0\0".to_vec();
        attr.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        attr.push(0xff);
        attr.extend_from_slice(&payload);
        // SAFETY: the descriptor is open, the name is terminated and the length is that of `attr`
        let set = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                c"com.apple.decmpfs".as_ptr(),
                attr.as_ptr().cast(),
                attr.len(),
                0,
                libc::XATTR_SHOWCOMPRESSION,
            )
        };
        assert_eq!(set, 0, "{}", io::Error::last_os_error());
        // SAFETY: the descriptor is open
        let flagged = unsafe { libc::fchflags(file.as_raw_fd(), libc::UF_COMPRESSED) };
        assert_eq!(flagged, 0, "{}", io::Error::last_os_error());
        drop(file);

        let (ok, _) = storage
            .read_and_verify(0, payload.len(), Vec::new(), true, move |data| {
                data == payload
            })
            .await
            .unwrap();
        assert!(ok);
    }

    #[cfg(unix)]
    fn open_descriptors_on(files: &HashSet<(u64, u64)>) -> usize {
        (0..4096)
            .filter(|&fd| {
                // SAFETY: an all zero stat is a valid value to overwrite
                let mut stat: libc::stat = unsafe { std::mem::zeroed() };
                // SAFETY: fstat only writes into `stat` and rejects a closed descriptor
                let open = unsafe { libc::fstat(fd, &mut stat) } == 0;
                open && files.contains(&(stat.st_dev as u64, stat.st_ino as u64))
            })
            .count()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_piece_over_many_files_does_not_hold_them_all_open() {
        use std::os::unix::fs::MetadataExt;

        const FILES: usize = 200;
        let tmp = tempfile::tempdir().unwrap();
        let info = flat_torrent(&[100; FILES], 100 * FILES as u32);
        let storage = FilesystemStorage::new(&info, tmp.path());
        let payload: Vec<u8> = (0..100 * FILES).map(|i| (i % 251) as u8).collect();

        let hold = storage.hold_next_write();
        let write = storage.write_at(0, &payload);
        let inodes = || -> HashSet<(u64, u64)> {
            (0..FILES)
                .filter_map(|i| std::fs::metadata(tmp.path().join(format!("f{i}"))).ok())
                .map(|m| (m.dev(), m.ino()))
                .collect()
        };
        let watch = async {
            hold.reached.notified().await;
            let open = open_descriptors_on(&inodes());
            hold.release.notify_one();
            open
        };
        let (written, open_while_writing) = tokio::join!(write, watch);
        written.unwrap();
        assert!(
            open_while_writing <= MAX_SPANS_PER_JOB,
            "{open_while_writing} open"
        );

        let files = inodes();
        let (tx, rx) = std::sync::mpsc::channel();
        let expected = payload.clone();
        let counting = files.clone();
        let (ok, _) = storage
            .read_and_verify(0, payload.len(), Vec::new(), true, move |data| {
                tx.send(open_descriptors_on(&counting)).unwrap();
                data == expected
            })
            .await
            .unwrap();
        assert!(ok, "every group lands in its place");
        let open = rx.recv().unwrap();
        assert!(open <= MAX_OPEN_HANDLES, "{open} open");
        assert_eq!(storage.read_owned(0, payload.len()).await.unwrap(), payload);
    }

    #[tokio::test]
    async fn a_flush_shares_a_few_jobs_and_keeps_the_first_error() {
        let threads = Arc::new(Mutex::new(HashSet::new()));
        let ran = Arc::new(AtomicUsize::new(0));
        let (seen, count) = (Arc::clone(&threads), Arc::clone(&ran));
        let result = in_blocking_jobs((0..200).collect(), SYNC_JOBS, move |item| {
            seen.lock().insert(std::thread::current().id());
            count.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(std::time::Duration::from_millis(2));
            match item {
                3 => Err(io::Error::other("flush refused")),
                _ => Ok(()),
            }
        })
        .await;
        assert_eq!(result.unwrap_err().to_string(), "flush refused");
        assert_eq!(ran.load(Ordering::Relaxed), 200);
        assert!(threads.lock().len() <= SYNC_JOBS);
    }

    #[tokio::test]
    async fn files_that_must_be_kept_are_neither_resized_nor_written() {
        let tmp = tempfile::tempdir().unwrap();
        let storage =
            FilesystemStorage::new(&flat_torrent(&[10, 10], 10), tmp.path()).with_keep_files(true);
        let present = storage.layout().files()[0].path.clone();
        std::fs::write(&present, b"longer than ten").unwrap();
        storage.preallocate().await.unwrap();
        assert!(storage.write_at(0, b"new").await.is_err());
        assert!(storage.write_at(10, b"new").await.is_err());
        assert_eq!(std::fs::read(&present).unwrap(), b"longer than ten");
        assert_eq!(std::fs::read_dir(tmp.path()).unwrap().count(), 1);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn files_that_must_be_kept_keep_their_mode() {
        let (_tmp, storage, root) = executable_fixture();
        storage.preallocate().await.unwrap();
        storage.write_at(0, &[7u8; 14]).await.unwrap();
        storage.with_keep_files(true).files_completed(&[1]).await;
        assert_eq!(mode_of(&root.join("run.sh")) & 0o111, 0);
    }

    #[tokio::test]
    async fn preparing_only_empty_files_leaves_the_others_alone() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = FilesystemStorage::new(&flat_torrent(&[10, 0], 16), tmp.path());
        storage
            .preallocate_selected(None, true, || false)
            .await
            .unwrap();
        assert!(tmp.path().join("f1").exists());
        assert!(!tmp.path().join("f0").exists());
    }

    #[tokio::test]
    async fn a_pause_between_two_steps_leaves_the_preparation_unfinished() {
        let tmp = tempfile::tempdir().unwrap();
        let torrent = flat_torrent(&[2 * GROW_STEP, 10], 1 << 24);
        let storage = FilesystemStorage::new(&torrent, tmp.path());
        let len = |name: &str| std::fs::metadata(tmp.path().join(name)).unwrap().len();
        let asked = AtomicUsize::new(0);
        let paused_once = move || asked.fetch_add(1, Ordering::Relaxed) == 3;
        let finished = storage.preallocate_selected(None, false, paused_once).await;
        assert!(!finished.unwrap());
        assert_eq!((len("f0"), len("f1")), (GROW_STEP, 10));

        let finished = storage.preallocate_selected(None, false, || false).await;
        assert!(finished.unwrap());
        assert_eq!((len("f0"), len("f1")), (2 * GROW_STEP, 10));
    }

    #[tokio::test]
    async fn preparing_reaches_the_exact_length_in_either_direction() {
        let tmp = tempfile::tempdir().unwrap();
        let big = 3 * GROW_STEP + 5;
        let storage = FilesystemStorage::new(&flat_torrent(&[big, 10], 1 << 24), tmp.path());
        std::fs::write(tmp.path().join("f1"), [1u8; 30]).unwrap();
        storage.preallocate().await.unwrap();
        let len = |name: &str| std::fs::metadata(tmp.path().join(name)).unwrap().len();
        assert_eq!((len("f0"), len("f1")), (big, 10));
    }

    #[test]
    fn a_file_that_does_not_fit_gives_its_space_back() {
        let file = tempfile::tempfile().unwrap();
        file.set_len(5).unwrap();
        let drive_with_room_for = |room: u64| {
            move |file: &std::fs::File, len: u64| match len <= room {
                true => file.set_len(len),
                false => Err(io::ErrorKind::StorageFull.into()),
            }
        };
        let gate = tokio::sync::RwLock::new(());
        let set_len = drive_with_room_for(4 * GROW_STEP);
        let result = resize_in_steps(&file, 9 * GROW_STEP, &gate, || false, set_len);
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::StorageFull);
        assert_eq!(file.metadata().unwrap().len(), 5);
    }

    #[tokio::test]
    async fn a_stopped_preparation_touches_nothing_after_stop_returns() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = Arc::new(FilesystemStorage::new(&flat_torrent(&[10], 16), tmp.path()));
        let busy = storage.io_gate.write().await;
        let spawned = Arc::clone(&storage);
        let preparing = tokio::spawn(async move { spawned.preallocate().await });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        let spawned = Arc::clone(&storage);
        let stopping = tokio::spawn(async move { spawned.stop_preparing().await });
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        drop(busy);
        stopping.await.unwrap();
        preparing.await.unwrap().unwrap();
        assert!(!tmp.path().join("f0").exists());
    }

    #[tokio::test]
    async fn a_failed_promotion_copy_leaves_its_file_in_doubt() {
        let meta = parse_torrent(&build_multi_file_torrent()).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        let parts = parts_dir_for(&root, "abcd");
        let storage = FilesystemStorage::new(&meta.info, &root).with_parts_dir(parts.clone());
        let only_second: HashSet<usize> = [1].into_iter().collect();
        storage.set_selection(Some(&only_second)).await;
        storage.write_at(0, &[7; 30]).await.unwrap();
        storage.set_selection(None).await;

        storage
            .fail_next_promote_copy
            .store(true, Ordering::Relaxed);
        assert!(storage.promote_file(0).await.is_err());
        assert!(storage.is_shadowed(0));

        std::fs::remove_file(parts.join("0")).unwrap();
        storage.promote_file(0).await.unwrap();
        storage.preallocate().await.unwrap();
        storage.close_handles().await.unwrap();
        let deadline = Instant::now() + std::time::Duration::from_secs(60);
        let settled = storage.settled_disk_state(vec![10, 20], deadline).await;
        assert!(settled.unwrap().1.contains(&0));
    }

    #[tokio::test]
    async fn stop_preparing_waits_for_prepare_gate_after_io_gate_is_free() {
        let tmp = tempfile::tempdir().unwrap();
        let storage = Arc::new(FilesystemStorage::new(&flat_torrent(&[10], 16), tmp.path()));
        let held = storage.prepare_gate.lock().await;
        let spawned = Arc::clone(&storage);
        let mut stopping = tokio::spawn(async move { spawned.stop_preparing().await });
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(50), &mut stopping)
                .await
                .is_err()
        );
        drop(held);
        tokio::time::timeout(std::time::Duration::from_secs(5), stopping)
            .await
            .expect("stop_preparing must finish once prepare_gate is released")
            .unwrap();
    }

    #[tokio::test]
    async fn unowned_preexisting_files_are_rejected_while_owned_files_resume() {
        let meta = parse_torrent(&build_multi_file_torrent()).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("a.txt"), [1u8; 10]).unwrap();
        std::fs::write(root.join("sub").join("b.bin"), [9u8; 20]).unwrap();

        let storage = FilesystemStorage::new(&meta.info, &root)
            .with_allow_existing_files(false)
            .with_initial_owned_files([0])
            .with_parts_dir(parts_dir_for(&root, "abcd"));
        assert_eq!(storage.owned_file_indices(), vec![0]);

        let only_first: HashSet<usize> = [0].into_iter().collect();
        assert!(storage.set_selection(Some(&only_first)).await.is_empty());
        assert!(storage.is_shadowed(1));
        assert!(storage.has_existing_payload_files().await);
        let mut head = [0u8; 10];
        storage.read_at(0, &mut head).await.unwrap();
        assert_eq!(head, [1u8; 10]);

        storage
            .preallocate_selected(Some(&only_first), false, || false)
            .await
            .unwrap();

        assert_eq!(storage.set_selection(None).await, vec![1]);
        let err = storage.promote_file(1).await.unwrap_err();
        assert!(matches!(
            err,
            StorageError::Io(ref io_err) if io_err.kind() == io::ErrorKind::AlreadyExists
        ));
        assert!(storage.is_shadowed(1));
        assert_eq!(storage.owned_file_indices(), vec![0]);
        assert_eq!(
            std::fs::read(root.join("sub").join("b.bin")).unwrap(),
            [9u8; 20]
        );

        std::fs::remove_file(root.join("sub").join("b.bin")).unwrap();
        storage.promote_file(1).await.unwrap();
        assert!(!storage.is_shadowed(1));
        assert_eq!(storage.owned_file_indices(), vec![0, 1]);
    }

    #[tokio::test]
    async fn unowned_files_are_neither_read_nor_counted_as_existing_payload() {
        let meta = parse_torrent(&build_multi_file_torrent()).unwrap();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().join("root");
        std::fs::create_dir_all(root.join("sub")).unwrap();
        std::fs::write(root.join("sub").join("b.bin"), [9u8; 20]).unwrap();

        let storage = FilesystemStorage::new(&meta.info, &root)
            .with_allow_existing_files(false)
            .with_initial_owned_files([0]);
        assert!(!storage.has_existing_payload_files().await);
        assert!(storage.read_owned(10, 20).await.is_err());
        let err = storage
            .preallocate_selected(None, false, || false)
            .await
            .unwrap_err();
        assert!(matches!(
            err,
            StorageError::Io(ref io_err) if io_err.kind() == io::ErrorKind::AlreadyExists
        ));
        assert_eq!(
            std::fs::read(root.join("sub").join("b.bin")).unwrap(),
            [9u8; 20]
        );
    }
}
