use std::collections::{BTreeMap, HashMap};
use std::future::Future;
use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::LazyLock;
use std::time::Duration;

use bytes::Bytes;
use risuko_util::sync::Mutex;
use tokio::sync::oneshot;
use tokio::time::Instant;

use crate::storage::StorageError;

const TORRENT_CAPACITY: usize = 8 * 1024 * 1024;
const TOTAL_CAPACITY: usize = 64 * 1024 * 1024;
const MAX_IDLE: Duration = Duration::from_secs(30);

pub const WINDOW: u64 = 128 * 1024;

static SHARED: LazyLock<ReadCache> =
    LazyLock::new(|| ReadCache::new(TORRENT_CAPACITY, TOTAL_CAPACITY));

pub(crate) fn shared() -> &'static ReadCache {
    &SHARED
}

pub fn extent_for(
    piece_offset: u64,
    piece_len: u64,
    begin: u64,
    length: u64,
) -> Option<(u64, usize)> {
    let start = begin & !(WINDOW - 1);
    let end = (start + WINDOW).min(piece_len);
    (begin + length <= end && end - start > length)
        .then(|| (piece_offset + start, (end - start) as usize))
}

// The torrent and the offset in it where an extent starts
type Key = (u64, u64);

struct Entry {
    data: Bytes,
    used: u64,
    last: Instant,
}

struct Inflight {
    id: u64,
    len: usize,
    waiters: Vec<oneshot::Sender<Bytes>>,
}

#[derive(Default)]
struct Inner {
    tick: u64,
    bytes: usize,
    held: HashMap<u64, usize>,
    entries: BTreeMap<Key, Entry>,
    lru: BTreeMap<u64, Key>,
    inflight: BTreeMap<Key, Inflight>,
}

impl Inner {
    fn remove(&mut self, key: Key) {
        let Some(entry) = self.entries.remove(&key) else {
            return;
        };
        self.lru.remove(&entry.used);
        self.bytes -= entry.data.len();
        if let Some(held) = self.held.get_mut(&key.0) {
            *held -= entry.data.len();
            if *held == 0 {
                self.held.remove(&key.0);
            }
        }
    }

    fn remove_where(&mut self, owner: u64, gone: impl Fn(u64, usize) -> bool) {
        let range = (owner, 0)..=(owner, u64::MAX);
        let entries: Vec<Key> = self
            .entries
            .range(range.clone())
            .filter(|(key, entry)| gone(key.1, entry.data.len()))
            .map(|(key, _)| *key)
            .collect();
        for key in entries {
            self.remove(key);
        }
        let inflight: Vec<Key> = self
            .inflight
            .range(range)
            .filter(|(key, load)| gone(key.1, load.len))
            .map(|(key, _)| *key)
            .collect();
        for key in inflight {
            self.inflight.remove(&key);
        }
    }

    fn oldest_of(&self, owner: u64) -> Option<Key> {
        let entries = self.entries.range((owner, 0)..=(owner, u64::MAX));
        entries.min_by_key(|(_, entry)| entry.used).map(|(k, _)| *k)
    }
}

pub(crate) struct ReadCache {
    torrent_capacity: usize,
    total_capacity: usize,
    inner: Mutex<Inner>,
    // Lets writes skip the lock while nothing is being uploaded
    is_active: AtomicBool,
}

// Takes a load off the list when its reader gives up or fails
struct Leading<'a> {
    cache: &'a ReadCache,
    key: Key,
    id: u64,
}

impl Drop for Leading<'_> {
    fn drop(&mut self) {
        let mut inner = self.cache.inner.lock();
        if inner
            .inflight
            .get(&self.key)
            .is_some_and(|f| f.id == self.id)
        {
            inner.inflight.remove(&self.key);
        }
        self.cache.refresh_active(&inner);
    }
}

enum Role {
    Hit(Bytes),
    Wait(oneshot::Receiver<Bytes>),
    Lead(u64),
}

impl ReadCache {
    fn new(torrent_capacity: usize, total_capacity: usize) -> Self {
        Self {
            torrent_capacity,
            total_capacity,
            inner: Mutex::default(),
            is_active: AtomicBool::new(false),
        }
    }

    pub(crate) fn admits(&self, len: usize) -> bool {
        len <= self.torrent_capacity
    }

    fn refresh_active(&self, inner: &Inner) {
        let is_active = !inner.entries.is_empty() || !inner.inflight.is_empty();
        self.is_active.store(is_active, Ordering::Release);
    }

    fn drop_where(&self, owner: u64, gone: impl Fn(u64, usize) -> bool) {
        if !self.is_active.load(Ordering::Acquire) {
            return;
        }
        let mut inner = self.inner.lock();
        inner.remove_where(owner, gone);
        self.refresh_active(&inner);
    }

    pub(crate) fn forget(&self, owner: u64) {
        self.drop_where(owner, |_, _| true);
    }

    pub(crate) fn invalidate(&self, owner: u64, offset: u64, len: u64) {
        let end = offset.saturating_add(len);
        self.drop_where(owner, |start, n| start < end && offset < start + n as u64);
    }

    pub(crate) fn trim_idle(&self) {
        if !self.is_active.load(Ordering::Acquire) {
            return;
        }
        let now = Instant::now();
        let mut inner = self.inner.lock();
        while let Some(&key) = inner.lru.values().next() {
            let is_idle = inner
                .entries
                .get(&key)
                .is_some_and(|e| now.duration_since(e.last) >= MAX_IDLE);
            if !is_idle {
                break;
            }
            inner.remove(key);
        }
        self.refresh_active(&inner);
    }

    fn role(&self, key: Key, len: usize) -> Role {
        let mut locked = self.inner.lock();
        let inner = &mut *locked;
        inner.tick += 1;
        let tick = inner.tick;
        if let Some(entry) = inner.entries.get_mut(&key).filter(|e| e.data.len() == len) {
            inner.lru.remove(&entry.used);
            inner.lru.insert(tick, key);
            entry.used = tick;
            entry.last = Instant::now();
            return Role::Hit(entry.data.clone());
        }
        if let Some(load) = inner.inflight.get_mut(&key).filter(|f| f.len == len) {
            let (tx, rx) = oneshot::channel();
            load.waiters.push(tx);
            return Role::Wait(rx);
        }
        let load = Inflight {
            id: tick,
            len,
            waiters: Vec::new(),
        };
        inner.inflight.insert(key, load);
        self.refresh_active(inner);
        Role::Lead(tick)
    }

    // Gives the data to the waiting readers and keeps it, unless it was invalidated meanwhile
    fn keep(&self, key: Key, id: u64, data: &Bytes) {
        let mut inner = self.inner.lock();
        if inner.inflight.get(&key).is_none_or(|f| f.id != id) {
            return;
        }
        for waiter in inner
            .inflight
            .remove(&key)
            .into_iter()
            .flat_map(|f| f.waiters)
        {
            let _ = waiter.send(data.clone());
        }
        let len = data.len();
        if len > 0 && len <= self.torrent_capacity.min(self.total_capacity) {
            inner.remove(key);
            while inner.held.get(&key.0).copied().unwrap_or(0) + len > self.torrent_capacity {
                let Some(oldest) = inner.oldest_of(key.0) else {
                    break;
                };
                inner.remove(oldest);
            }
            while inner.bytes + len > self.total_capacity {
                let Some(&oldest) = inner.lru.values().next() else {
                    break;
                };
                inner.remove(oldest);
            }
            inner.tick += 1;
            let used = inner.tick;
            inner.lru.insert(used, key);
            let entry = Entry {
                data: data.clone(),
                used,
                last: Instant::now(),
            };
            inner.entries.insert(key, entry);
            inner.bytes += len;
            *inner.held.entry(key.0).or_default() += len;
        }
        self.refresh_active(&inner);
    }

    // The extent of `len` bytes at `start`, loaded once however many readers ask for it. A reader
    // whose shared load was lost gets an error and reads its block directly
    pub(crate) async fn get<F, Fut>(
        &self,
        owner: u64,
        start: u64,
        len: usize,
        load: F,
    ) -> Result<Bytes, StorageError>
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Result<Vec<u8>, StorageError>>,
    {
        let key = (owner, start);
        match self.role(key, len) {
            Role::Hit(data) => Ok(data),
            Role::Wait(rx) => rx.await.map_err(|_| failed("shared read failed")),
            Role::Lead(id) => {
                let _leading = Leading {
                    cache: self,
                    key,
                    id,
                };
                let data = load().await?;
                if data.len() != len {
                    return Err(failed("short extent read"));
                }
                let data = Bytes::from(data);
                self.keep(key, id, &data);
                Ok(data)
            }
        }
    }
}

fn failed(reason: &str) -> StorageError {
    StorageError::Io(io::Error::other(reason))
}

#[cfg(test)]
mod tests;
