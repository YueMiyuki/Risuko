use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, LazyLock};

use risuko_util::sync::Mutex;

use crate::file_watch::WatchedFile;

const FLOOR: usize = 8;
const DEFAULT_BUDGET: usize = 512;
const MIN_BUDGET: u64 = 64;
const MAX_BUDGET: u64 = 4_096;
const UNLIMITED_BUDGET: usize = 8_192;

static PROCESS: LazyLock<Arc<HandlePool>> =
    LazyLock::new(|| Arc::new(HandlePool::new(DEFAULT_BUDGET)));
static NEXT_OWNER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn set_handle_budget(budget: usize) {
    PROCESS.set_limit(budget);
}

pub(crate) fn handle_budget_for(nofile_soft: Option<u64>) -> usize {
    match nofile_soft {
        Some(soft) => (soft / 4).clamp(MIN_BUDGET, MAX_BUDGET) as usize,
        None => UNLIMITED_BUDGET,
    }
}

// What one storage still has to flush, filled in by the pool when it closes a file early
pub(super) struct Owner {
    pub(super) id: u64,
    pub(super) unsynced: Mutex<HashSet<PathBuf>>,
    pub(super) is_dirty: AtomicBool,
}

impl Default for Owner {
    fn default() -> Self {
        Self {
            id: NEXT_OWNER.fetch_add(1, Ordering::Relaxed),
            unsynced: Mutex::default(),
            is_dirty: AtomicBool::new(false),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct Key {
    pub(super) owner: u64,
    pub(super) file: usize,
    pub(super) is_part: bool,
}

impl Key {
    fn range(owner: u64) -> std::ops::RangeInclusive<Self> {
        let first = Self {
            owner,
            file: 0,
            is_part: false,
        };
        let last = Self {
            owner,
            file: usize::MAX,
            is_part: true,
        };
        first..=last
    }
}

struct Slot {
    file: Arc<WatchedFile>,
    path: PathBuf,
    is_writable: bool,
    used: u64,
    owner: Arc<Owner>,
}

#[derive(Default)]
struct Slots {
    tick: u64,
    open: BTreeMap<Key, Slot>,
    by_age: BTreeMap<u64, Key>,
}

impl Slots {
    fn remove(&mut self, key: Key) -> Option<Slot> {
        let slot = self.open.remove(&key)?;
        self.by_age.remove(&slot.used);
        Some(slot)
    }

    fn use_open(&mut self, key: Key, write: bool) -> Option<Arc<WatchedFile>> {
        let slot = self
            .open
            .get_mut(&key)
            .filter(|s| s.is_writable || !write)?;
        self.tick += 1;
        self.by_age.remove(&slot.used);
        slot.used = self.tick;
        self.by_age.insert(self.tick, key);
        Some(Arc::clone(&slot.file))
    }
}

// Every open file of every torrent, the least recently used one is closed first
pub(super) struct HandlePool {
    limit: AtomicUsize,
    slots: Mutex<Slots>,
}

impl HandlePool {
    pub(super) fn new(limit: usize) -> Self {
        let pool = Self {
            limit: AtomicUsize::new(0),
            slots: Mutex::default(),
        };
        pool.set_limit(limit);
        pool
    }

    pub(super) fn process() -> Arc<Self> {
        Arc::clone(&PROCESS)
    }

    fn set_limit(&self, limit: usize) {
        self.limit.store(limit.max(FLOOR), Ordering::Relaxed);
    }

    pub(super) fn get(&self, key: Key, write: bool) -> Option<Arc<WatchedFile>> {
        self.slots.lock().use_open(key, write)
    }

    // Returns the handle to use and the ones to close
    pub(super) fn insert(
        &self,
        owner: &Arc<Owner>,
        key: Key,
        path: PathBuf,
        file: WatchedFile,
        write: bool,
    ) -> (Arc<WatchedFile>, Vec<Arc<WatchedFile>>) {
        let file = Arc::new(file);
        let mut slots = self.slots.lock();
        if let Some(open) = slots.use_open(key, write) {
            return (open, vec![file]);
        }
        let mut closed: Vec<_> = slots.remove(key).map(|s| s.file).into_iter().collect();
        slots.tick += 1;
        let used = slots.tick;
        let slot = Slot {
            file: Arc::clone(&file),
            path,
            is_writable: write,
            used,
            owner: Arc::clone(owner),
        };
        slots.open.insert(key, slot);
        slots.by_age.insert(used, key);
        let limit = self.limit.load(Ordering::Relaxed);
        while slots.open.len() > limit {
            let Some((_, oldest)) = slots.by_age.pop_first() else {
                break;
            };
            let Some(slot) = slots.open.remove(&oldest) else {
                continue;
            };
            if slot.is_writable {
                slot.owner.unsynced.lock().insert(slot.path);
            }
            closed.push(slot.file);
        }
        (file, closed)
    }

    pub(super) fn holds(&self, key: Key, file: &Arc<WatchedFile>) -> bool {
        let slots = self.slots.lock();
        slots
            .open
            .get(&key)
            .is_some_and(|slot| Arc::ptr_eq(&slot.file, file))
    }

    pub(super) fn take(&self, key: Key) -> Option<Arc<WatchedFile>> {
        self.slots.lock().remove(key).map(|slot| slot.file)
    }

    // Closes everything of one owner, the flag says whether the file was open for writing
    pub(super) fn take_all(&self, owner: u64) -> Vec<(Arc<WatchedFile>, bool)> {
        let mut slots = self.slots.lock();
        let keys: Vec<Key> = slots
            .open
            .range(Key::range(owner))
            .map(|(k, _)| *k)
            .collect();
        keys.into_iter()
            .filter_map(|key| slots.remove(key))
            .map(|slot| (slot.file, slot.is_writable))
            .collect()
    }

    pub(super) fn writable(&self, owner: u64) -> Vec<Arc<WatchedFile>> {
        let slots = self.slots.lock();
        slots
            .open
            .range(Key::range(owner))
            .filter(|(_, slot)| slot.is_writable)
            .map(|(_, slot)| Arc::clone(&slot.file))
            .collect()
    }

    #[cfg(test)]
    pub(super) fn len(&self) -> usize {
        self.slots.lock().open.len()
    }

    #[cfg(test)]
    pub(super) fn files_of(&self, owner: u64) -> Vec<usize> {
        let slots = self.slots.lock();
        slots
            .open
            .range(Key::range(owner))
            .map(|(key, _)| key.file)
            .collect()
    }
}
