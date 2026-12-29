use std::collections::{HashMap, HashSet};
use std::net::SocketAddrV4;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Weak};

use risuko_util::limiter::RateLimiter;
use risuko_util::sync::{Mutex, RwLock};
use tokio::sync::watch;

use super::{SharedFile, UploadStats};
use crate::download::scheduler::Scheduler;

#[derive(Clone)]
pub struct ShareContext {
    pub registry: Arc<ShareRegistry>,
    pub user_hash: [u8; 16],
    pub stats: Arc<UploadStats>,
    pub limiter: Arc<RateLimiter>,
}

impl ShareContext {
    pub fn share(&self, mut file: SharedFile) -> ShareHandle {
        file.stats = self.stats.clone();
        file.limiter = self.limiter.clone();
        self.registry.insert(file)
    }
}

pub struct ShareRegistry {
    files: RwLock<HashMap<[u8; 16], Vec<Arc<SharedFile>>>>,
    changed: watch::Sender<u64>,
    downloads: Mutex<Vec<Weak<Scheduler>>>,
}

fn preferred(shares: &[Arc<SharedFile>]) -> Option<&Arc<SharedFile>> {
    shares
        .iter()
        .max_by_key(|file| (file.is_offerable(), file.is_complete()))
}

impl ShareRegistry {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            files: RwLock::new(HashMap::new()),
            changed: watch::channel(0).0,
            downloads: Mutex::new(Vec::new()),
        })
    }

    pub fn insert(self: &Arc<Self>, mut file: SharedFile) -> ShareHandle {
        file.registry = Arc::downgrade(self);
        let file = Arc::new(file);
        self.files
            .write()
            .entry(file.hash)
            .or_default()
            .push(file.clone());
        self.bump();
        ShareHandle { file }
    }

    pub fn get(&self, hash: &[u8; 16]) -> Option<Arc<SharedFile>> {
        self.files
            .read()
            .get(hash)
            .and_then(|shares| preferred(shares))
            .cloned()
    }

    pub fn files(&self) -> Vec<Arc<SharedFile>> {
        self.files
            .read()
            .values()
            .filter_map(|shares| preferred(shares))
            .cloned()
            .collect()
    }

    pub(crate) fn sample_stats(&self) {
        let mut sampled = HashSet::new();
        for file in self.files.read().values().flatten() {
            if sampled.insert(Arc::as_ptr(&file.stats)) {
                file.stats.sample();
            }
        }
    }

    pub fn is_empty(&self) -> bool {
        self.files.read().is_empty()
    }

    pub fn has_offerable(&self) -> bool {
        self.files
            .read()
            .values()
            .flatten()
            .any(|f| f.is_offerable())
    }

    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    // A peer gives us one slot, for the file it was asked for last
    pub(crate) fn offer_slot(&self, from: SocketAddrV4) {
        let last = self
            .downloads
            .lock()
            .iter()
            .filter_map(Weak::upgrade)
            .filter_map(|queued| Some((queued.asked(from)?, queued)))
            .max_by_key(|(asked, _)| *asked);
        if let Some((_, queued)) = last {
            queued.hasten(from);
        }
    }

    pub(crate) fn watch_offers(&self, scheduler: &Arc<Scheduler>) {
        let mut downloads = self.downloads.lock();
        downloads.retain(|queued| queued.strong_count() > 0);
        downloads.push(Arc::downgrade(scheduler));
    }

    fn remove(&self, file: &Arc<SharedFile>) {
        let removed = {
            let mut files = self.files.write();
            let Some(shares) = files.get_mut(&file.hash) else {
                return;
            };
            let before = shares.len();
            shares.retain(|f| !Arc::ptr_eq(f, file));
            let removed = shares.len() != before;
            if shares.is_empty() {
                files.remove(&file.hash);
            }
            removed
        };
        if removed {
            self.bump();
        }
    }

    pub(super) fn bump(&self) {
        self.changed.send_modify(|generation| *generation += 1);
    }
}

pub struct ShareHandle {
    file: Arc<SharedFile>,
}

impl ShareHandle {
    pub fn file(&self) -> &Arc<SharedFile> {
        &self.file
    }
}

impl Drop for ShareHandle {
    fn drop(&mut self) {
        self.file.withdrawn.store(true, Ordering::Relaxed);
        if let Some(registry) = self.file.registry.upgrade() {
            registry.remove(&self.file);
        }
    }
}
