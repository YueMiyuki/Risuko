use super::*;

pub(crate) struct RevLock {
    pub(super) inner: RwLock<Vec<DownloadTask>>,
    rev: AtomicU64,
    mutated: tokio::sync::Notify,
    pub(super) slot_freed: tokio::sync::Notify,
}

impl RevLock {
    pub(super) fn new(tasks: Vec<DownloadTask>) -> Self {
        Self {
            inner: RwLock::new(tasks),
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

    pub(super) fn find_task<'a>(
        &self,
        tasks: &'a [DownloadTask],
        gid: &str,
    ) -> Option<&'a DownloadTask> {
        tasks.iter().find(|task| task.gid == gid)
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

impl Drop for RevWriteGuard<'_> {
    fn drop(&mut self) {
        self.rev.fetch_add(1, Ordering::Release);
        self.mutated.notify_waiters();
    }
}
