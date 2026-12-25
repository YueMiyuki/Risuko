use super::*;

struct GidIndex {
    rev: u64,
    first_by_gid: HashMap<String, usize>,
    has_duplicates: bool,
}

fn rebuild_gid_index(index: &mut GidIndex, tasks: &[DownloadTask], rev: u64) {
    index.first_by_gid.clear();
    index.first_by_gid.reserve(tasks.len());
    for (i, t) in tasks.iter().enumerate() {
        index.first_by_gid.entry(t.gid.clone()).or_insert(i);
    }
    index.has_duplicates = index.first_by_gid.len() < tasks.len();
    index.rev = rev;
}

pub(crate) struct RevLock {
    pub(super) inner: RwLock<Vec<DownloadTask>>,
    gid_index: risuko_util::sync::RwLock<GidIndex>,
    rev: AtomicU64,
    mutated: tokio::sync::Notify,
    pub(super) slot_freed: tokio::sync::Notify,
}

impl RevLock {
    pub(super) fn new(tasks: Vec<DownloadTask>) -> Self {
        let mut gid_index = GidIndex {
            rev: 0,
            first_by_gid: HashMap::new(),
            has_duplicates: false,
        };
        rebuild_gid_index(&mut gid_index, &tasks, 0);
        Self {
            inner: RwLock::new(tasks),
            gid_index: risuko_util::sync::RwLock::new(gid_index),
            rev: AtomicU64::new(0),
            mutated: tokio::sync::Notify::new(),
            slot_freed: tokio::sync::Notify::new(),
        }
    }

    pub(super) fn signal_slot_freed(&self) {
        self.slot_freed.notify_one();
    }

    pub(super) fn rev(&self) -> u64 {
        self.rev.load(Ordering::Acquire)
    }

    pub(super) fn notified(&self) -> tokio::sync::futures::Notified<'_> {
        self.mutated.notified()
    }

    pub(crate) async fn read(&self) -> tokio::sync::RwLockReadGuard<'_, Vec<DownloadTask>> {
        self.inner.read().await
    }

    pub(super) async fn write(&self) -> RevWriteGuard<'_> {
        RevWriteGuard {
            guard: self.inner.write().await,
            rev: &self.rev,
            mutated: &self.mutated,
        }
    }

    pub(super) fn has_duplicates(&self, tasks: &[DownloadTask]) -> bool {
        let cur_rev = self.rev.load(Ordering::Acquire);
        {
            let guard = self.gid_index.read();
            if guard.rev == cur_rev {
                return guard.has_duplicates;
            }
            if !guard.has_duplicates && guard.first_by_gid.len() == tasks.len() {
                return false;
            }
        }
        let mut guard = self.gid_index.write();
        if guard.rev != cur_rev {
            rebuild_gid_index(&mut guard, tasks, cur_rev);
        }
        guard.has_duplicates
    }

    pub(super) fn find_index(&self, tasks: &[DownloadTask], gid: &str) -> Option<usize> {
        let cur_rev = self.rev.load(Ordering::Acquire);
        {
            let guard = self.gid_index.read();
            if guard.rev == cur_rev {
                return guard
                    .first_by_gid
                    .get(gid)
                    .copied()
                    .filter(|&idx| tasks.get(idx).is_some_and(|t| t.gid == gid));
            }
            if !guard.has_duplicates && guard.first_by_gid.len() == tasks.len() {
                if let Some(idx) = guard
                    .first_by_gid
                    .get(gid)
                    .copied()
                    .filter(|&idx| tasks.get(idx).is_some_and(|t| t.gid == gid))
                {
                    return Some(idx);
                }
            }
        }
        let mut guard = self.gid_index.write();
        if guard.rev != cur_rev {
            rebuild_gid_index(&mut guard, tasks, cur_rev);
        }
        guard
            .first_by_gid
            .get(gid)
            .copied()
            .filter(|&idx| tasks.get(idx).is_some_and(|t| t.gid == gid))
    }

    pub(super) fn find_task<'a>(
        &self,
        tasks: &'a [DownloadTask],
        gid: &str,
    ) -> Option<&'a DownloadTask> {
        self.find_index(tasks, gid).map(|idx| &tasks[idx])
    }
}

pub(super) struct RevWriteGuard<'a> {
    guard: tokio::sync::RwLockWriteGuard<'a, Vec<DownloadTask>>,
    rev: &'a AtomicU64,
    mutated: &'a tokio::sync::Notify,
}

impl std::ops::Deref for RevWriteGuard<'_> {
    type Target = Vec<DownloadTask>;
    fn deref(&self) -> &Self::Target {
        &self.guard
    }
}

impl std::ops::DerefMut for RevWriteGuard<'_> {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.guard
    }
}

pub(super) struct UpdatingGuard {
    pub(super) set: Arc<risuko_util::sync::Mutex<HashSet<String>>>,
    pub(super) gid: String,
}

impl Drop for UpdatingGuard {
    fn drop(&mut self) {
        self.set.lock().remove(&self.gid);
    }
}

impl Drop for RevWriteGuard<'_> {
    fn drop(&mut self) {
        self.rev.fetch_add(1, Ordering::Release);
        self.mutated.notify_waiters();
    }
}
