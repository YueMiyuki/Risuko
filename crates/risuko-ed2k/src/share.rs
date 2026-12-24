use std::collections::{HashMap, HashSet, VecDeque};
use std::io;
use std::net::SocketAddrV4;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, OnceLock, Weak};
use std::time::{Duration, UNIX_EPOCH};

use risuko_util::sync::{Condvar, Mutex, RwLock};
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, Semaphore};
use tokio_util::sync::CancellationToken;

use risuko_util::limiter::RateLimiter;

use super::chunks::ED2K_BLOCK_SIZE;
use super::download::QueuedSources;
use super::md4::Md4;
use super::protocol::{is_user_hash, new_user_hash};
use super::types::*;

pub const MAX_REQUEST_SPAN: u64 = ED2K_BLOCK_SIZE * 3;

const USER_HASH_FILENAME: &str = "ed2k-userhash";
const KNOWN_DIR: &str = "ed2k-known";
const KNOWN_VERSION: u32 = 1;

#[derive(Clone)]
pub struct PartMap(Arc<RwLock<PartState>>);

struct PartState {
    verified: Vec<bool>,
    hashset: Option<Vec<[u8; 16]>>,
}

impl PartMap {
    pub fn new(file_size: u64) -> Self {
        Self(Arc::new(RwLock::new(PartState {
            verified: vec![false; chunk_count(file_size) as usize],
            hashset: None,
        })))
    }

    pub fn mark_verified(&self, part: usize) {
        if let Some(slot) = self.0.write().verified.get_mut(part) {
            *slot = true;
        }
    }

    pub fn set_hashset(&self, hashes: &[[u8; 16]]) {
        let mut state = self.0.write();
        if state.hashset.is_none() {
            state.hashset = Some(hashes.to_vec());
        }
    }

    pub fn hashset(&self) -> Option<Vec<[u8; 16]>> {
        self.0.read().hashset.clone()
    }
}

enum Availability {
    Complete(Vec<[u8; 16]>),
    Partial(PartMap),
}

#[derive(Default)]
pub struct UploadStats {
    uploaded: AtomicU64,
    speed: AtomicU64,
    sampled: AtomicU64,
    peers: AtomicU32,
}

impl UploadStats {
    pub fn with_uploaded(uploaded: u64) -> Self {
        Self {
            uploaded: AtomicU64::new(uploaded),
            sampled: AtomicU64::new(uploaded),
            ..Self::default()
        }
    }

    pub fn uploaded(&self) -> u64 {
        self.uploaded.load(Ordering::Relaxed)
    }

    pub fn speed(&self) -> u64 {
        self.speed.load(Ordering::Relaxed)
    }

    pub fn peers(&self) -> u32 {
        self.peers.load(Ordering::Relaxed)
    }

    pub(crate) fn add(&self, bytes: u64) {
        self.uploaded.fetch_add(bytes, Ordering::Relaxed);
    }

    pub(crate) fn peer_joined(&self) {
        self.peers.fetch_add(1, Ordering::Relaxed);
    }

    pub(crate) fn peer_left(&self) {
        self.peers.fetch_sub(1, Ordering::Relaxed);
    }

    pub(crate) fn sample(&self) {
        let now = self.uploaded();
        let before = self.sampled.swap(now, Ordering::Relaxed);
        self.speed
            .store(now.saturating_sub(before), Ordering::Relaxed);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileStamp {
    pub len: u64,
    pub mtime_secs: u64,
    pub mtime_nanos: u32,
}

impl FileStamp {
    pub fn of(path: &Path) -> io::Result<Self> {
        Self::from_metadata(&std::fs::metadata(path)?)
    }

    fn from_metadata(meta: &std::fs::Metadata) -> io::Result<Self> {
        let modified = meta
            .modified()?
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        Ok(Self {
            len: meta.len(),
            mtime_secs: modified.as_secs(),
            mtime_nanos: modified.subsec_nanos(),
        })
    }
}

pub struct SharedFile {
    hash: [u8; 16],
    name: String,
    size: u64,
    path: PathBuf,
    availability: Availability,
    stamp: Option<FileStamp>,
    stats: Arc<UploadStats>,
    limiter: Arc<RateLimiter>,
    handle: Mutex<Option<Arc<std::fs::File>>>,
    withdrawn: AtomicBool,
    registry: Weak<ShareRegistry>,
}

impl SharedFile {
    pub fn complete(
        hash: [u8; 16],
        name: impl Into<String>,
        size: u64,
        path: PathBuf,
        hashset: Vec<[u8; 16]>,
    ) -> Self {
        Self::new(
            hash,
            name.into(),
            size,
            path,
            Availability::Complete(hashset),
        )
    }

    pub fn partial(
        hash: [u8; 16],
        name: impl Into<String>,
        size: u64,
        path: PathBuf,
        parts: PartMap,
    ) -> Self {
        Self::new(hash, name.into(), size, path, Availability::Partial(parts))
    }

    fn new(
        hash: [u8; 16],
        name: String,
        size: u64,
        path: PathBuf,
        availability: Availability,
    ) -> Self {
        Self {
            hash,
            name,
            size,
            path,
            availability,
            stamp: None,
            stats: Arc::new(UploadStats::default()),
            limiter: Arc::new(RateLimiter::unlimited()),
            handle: Mutex::new(None),
            withdrawn: AtomicBool::new(false),
            registry: Weak::new(),
        }
    }

    pub fn with_stamp(mut self, stamp: FileStamp) -> Self {
        self.stamp = Some(stamp);
        self
    }

    pub fn hash(&self) -> [u8; 16] {
        self.hash
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    pub fn is_complete(&self) -> bool {
        matches!(self.availability, Availability::Complete(_))
    }

    pub fn is_large(&self) -> bool {
        is_large_file(self.size)
    }

    pub fn stats(&self) -> &Arc<UploadStats> {
        &self.stats
    }

    pub fn limiter(&self) -> &Arc<RateLimiter> {
        &self.limiter
    }

    pub fn is_withdrawn(&self) -> bool {
        self.withdrawn.load(Ordering::Relaxed)
    }

    pub fn is_offerable(&self) -> bool {
        if self.is_withdrawn() {
            return false;
        }
        match &self.availability {
            Availability::Complete(_) => self.size > 0,
            Availability::Partial(parts) => {
                self.size > ED2K_CHUNK_SIZE && parts.0.read().verified.iter().any(|v| *v)
            }
        }
    }

    pub fn status_payload(&self) -> Vec<u8> {
        let mut out = self.hash.to_vec();
        match &self.availability {
            Availability::Complete(_) => out.extend_from_slice(&0u16.to_le_bytes()),
            Availability::Partial(parts) => {
                let state = parts.0.read();
                let count = ed2k_part_count(self.size);
                out.extend_from_slice(&count.to_le_bytes());
                let mut bits = vec![0u8; usize::from(count).div_ceil(8)];
                for (i, verified) in state.verified.iter().enumerate() {
                    if *verified && i < usize::from(count) {
                        bits[i / 8] |= 1 << (i % 8);
                    }
                }
                out.extend_from_slice(&bits);
            }
        }
        out
    }

    pub fn hashset(&self) -> Option<Vec<[u8; 16]>> {
        if self.size < ED2K_CHUNK_SIZE {
            return None;
        }
        match &self.availability {
            Availability::Complete(hashes) => (!hashes.is_empty()).then(|| hashes.clone()),
            Availability::Partial(parts) => parts.0.read().hashset.clone(),
        }
    }

    pub fn range_available(&self, start: u64, end: u64) -> bool {
        if start >= end || end > self.size || end - start > MAX_REQUEST_SPAN {
            return false;
        }
        match &self.availability {
            Availability::Complete(_) => true,
            Availability::Partial(parts) => {
                let state = parts.0.read();
                let first = (start / ED2K_CHUNK_SIZE) as usize;
                let last = ((end - 1) / ED2K_CHUNK_SIZE) as usize;
                (first..=last).all(|part| state.verified.get(part).copied().unwrap_or(false))
            }
        }
    }

    pub fn read_range(&self, start: u64, end: u64) -> io::Result<Vec<u8>> {
        if !self.range_available(start, end) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "requested range is not shared",
            ));
        }
        let file = self.open()?;
        if let Some(stamp) = self.stamp {
            if FileStamp::from_metadata(&file.metadata()?)? != stamp {
                self.withdraw();
                return Err(io::Error::other("shared file changed on disk"));
            }
        }
        let mut buf = vec![0u8; (end - start) as usize];
        risuko_util::pread_exact(&file, start, &mut buf)?;
        Ok(buf)
    }

    fn open(&self) -> io::Result<Arc<std::fs::File>> {
        let mut handle = self.handle.lock();
        if let Some(file) = handle.as_ref() {
            return Ok(file.clone());
        }
        let file = match std::fs::File::open(&self.path) {
            Ok(file) => Arc::new(file),
            Err(e) => {
                if e.kind() == io::ErrorKind::NotFound {
                    self.withdraw();
                }
                return Err(e);
            }
        };
        if file.metadata()?.len() < self.size {
            self.withdraw();
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "shared file is shorter than expected",
            ));
        }
        *handle = Some(file.clone());
        Ok(file)
    }

    pub(crate) fn release_handle(&self) {
        self.handle.lock().take();
    }

    fn withdraw(&self) {
        if !self.withdrawn.swap(true, Ordering::Relaxed) {
            if let Some(registry) = self.registry.upgrade() {
                registry.bump();
            }
        }
    }
}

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

fn ed2k_part_count(file_size: u64) -> u16 {
    u16::try_from(part_hash_count(file_size)).unwrap_or(u16::MAX)
}

pub struct ShareRegistry {
    files: RwLock<HashMap<[u8; 16], Vec<Arc<SharedFile>>>>,
    changed: watch::Sender<u64>,
    downloads: Mutex<Vec<Weak<QueuedSources>>>,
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

    pub(crate) fn watch_offers(&self, queued: &Arc<QueuedSources>) {
        let mut downloads = self.downloads.lock();
        downloads.retain(|queued| queued.strong_count() > 0);
        downloads.push(Arc::downgrade(queued));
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

    fn bump(&self) {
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

fn hash_part_range(
    file: &std::fs::File,
    start: u64,
    len: u64,
    buf: &mut [u8],
    cancel: &CancellationToken,
) -> io::Result<[u8; 16]> {
    let mut hasher = Md4::new();
    let mut offset = start;
    let mut left = len;
    while left > 0 {
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let want = left.min(buf.len() as u64) as usize;
        risuko_util::pread_exact(file, offset, &mut buf[..want])?;
        hasher.update(&buf[..want]);
        offset += want as u64;
        left -= want as u64;
    }
    Ok(hasher.finalize())
}

fn md4_hashset(hashes: &[[u8; 16]]) -> [u8; 16] {
    let mut root = Md4::new();
    for h in hashes {
        root.update(h);
    }
    root.finalize()
}

fn max_hash_workers() -> usize {
    std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(1, 8)
}

fn verify_slots() -> &'static Semaphore {
    static SLOTS: OnceLock<Semaphore> = OnceLock::new();
    SLOTS.get_or_init(|| Semaphore::new(max_hash_workers()))
}

fn max_precheck_workers() -> usize {
    max_hash_workers().max(4)
}

fn precheck_slots() -> &'static Semaphore {
    static SLOTS: OnceLock<Semaphore> = OnceLock::new();
    SLOTS.get_or_init(|| Semaphore::new(max_precheck_workers()))
}

struct HashJobState {
    file: Option<Arc<std::fs::File>>,
    next_part: usize,
    active_workers: usize,
    finished_parts: usize,
    results: Vec<Option<[u8; 16]>>,
    first_err: Option<io::Error>,
    aborted: bool,
}

struct HashJob {
    size: u64,
    count: usize,
    cancel: CancellationToken,
    state: Mutex<HashJobState>,
    done: Condvar,
}

struct HashPoolInner {
    queue: Mutex<VecDeque<Arc<HashJob>>>,
    available: Condvar,
}

struct HashPool {
    inner: Arc<HashPoolInner>,
    worker_count: usize,
}

impl HashPool {
    fn global() -> &'static Self {
        static POOL: OnceLock<HashPool> = OnceLock::new();
        POOL.get_or_init(Self::new)
    }

    fn new() -> Self {
        let inner = Arc::new(HashPoolInner {
            queue: Mutex::new(VecDeque::new()),
            available: Condvar::new(),
        });
        let target = max_hash_workers();
        let mut spawned = 0usize;
        for i in 0..target {
            let worker_inner = Arc::clone(&inner);
            if std::thread::Builder::new()
                .name(format!("ed2k-hash-{i}"))
                .spawn(move || hash_pool_worker(worker_inner))
                .is_ok()
            {
                spawned += 1;
            }
        }
        Self {
            inner,
            worker_count: spawned,
        }
    }

    fn hash_parts(
        &self,
        file: std::fs::File,
        size: u64,
        count: usize,
        cancel: &CancellationToken,
    ) -> io::Result<Vec<[u8; 16]>> {
        if self.worker_count == 0 {
            let mut buf = vec![0u8; 256 * 1024];
            let mut hashes = Vec::with_capacity(count);
            for idx in 0..count {
                let start = (idx as u64) * ED2K_CHUNK_SIZE;
                let len = size.saturating_sub(start).min(ED2K_CHUNK_SIZE);
                hashes.push(hash_part_range(&file, start, len, &mut buf, cancel)?);
            }
            return Ok(hashes);
        }

        let job = Arc::new(HashJob {
            size,
            count,
            cancel: cancel.clone(),
            state: Mutex::new(HashJobState {
                file: Some(Arc::new(file)),
                next_part: 0,
                active_workers: 0,
                finished_parts: 0,
                results: vec![None; count],
                first_err: None,
                aborted: false,
            }),
            done: Condvar::new(),
        });

        {
            let mut queue = self.inner.queue.lock();
            queue.push_back(Arc::clone(&job));
            self.inner.available.notify_all();
        }

        let mut removed_from_queue = false;
        loop {
            let mut st = job.state.lock();
            if cancel.is_cancelled() {
                st.aborted = true;
            }
            if st.aborted {
                if !removed_from_queue {
                    drop(st);
                    self.inner
                        .queue
                        .lock()
                        .retain(|queued| !Arc::ptr_eq(queued, &job));
                    removed_from_queue = true;
                    continue;
                }
                while st.active_workers > 0 {
                    st = job.done.wait(st);
                }
                st.file = None;
                break;
            }
            if st.active_workers == 0 && st.finished_parts == count {
                st.file = None;
                break;
            }
            (st, _) = job.done.wait_timeout(st, Duration::from_millis(25));
        }

        let mut st = job.state.lock();
        if let Some(err) = st.first_err.take() {
            return Err(err);
        }
        if cancel.is_cancelled() {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        std::mem::take(&mut st.results)
            .into_iter()
            .collect::<Option<Vec<[u8; 16]>>>()
            .ok_or_else(|| io::Error::other("incomplete eD2K file hash"))
    }
}

fn hash_pool_worker(inner: Arc<HashPoolInner>) {
    let mut buf = vec![0u8; 256 * 1024];
    loop {
        let (job, file, idx) = {
            let mut queue = inner.queue.lock();
            loop {
                let Some(front) = queue.front() else {
                    queue = inner.available.wait(queue);
                    continue;
                };
                let claim = {
                    let mut st = front.state.lock();
                    if st.aborted || front.cancel.is_cancelled() || st.next_part >= front.count {
                        if front.cancel.is_cancelled() {
                            st.aborted = true;
                        }
                        None
                    } else if let Some(file) = st.file.as_ref().map(Arc::clone) {
                        let idx = st.next_part;
                        st.next_part += 1;
                        st.active_workers += 1;
                        Some((file, idx, st.next_part >= front.count))
                    } else {
                        None
                    }
                };
                match claim {
                    Some((file, idx, exhausted)) => {
                        let job = Arc::clone(front);
                        if exhausted {
                            queue.pop_front();
                        }
                        break (job, file, idx);
                    }
                    None => {
                        if let Some(job) = queue.pop_front() {
                            let st = job.state.lock();
                            if st.active_workers == 0 {
                                job.done.notify_all();
                            }
                        }
                    }
                }
            }
        };

        let start = (idx as u64) * ED2K_CHUNK_SIZE;
        let len = job.size.saturating_sub(start).min(ED2K_CHUNK_SIZE);
        let res = hash_part_range(&file, start, len, &mut buf, &job.cancel);
        drop(file);

        let mut st = job.state.lock();
        st.active_workers -= 1;
        match res {
            Ok(digest) => {
                st.results[idx] = Some(digest);
                st.finished_parts += 1;
            }
            Err(e) => {
                st.aborted = true;
                if st.first_err.is_none() {
                    st.first_err = Some(e);
                }
            }
        }
        if job.cancel.is_cancelled() {
            st.aborted = true;
        }
        if st.active_workers == 0 && (st.aborted || st.finished_parts == job.count) {
            job.done.notify_all();
        }
    }
}

pub fn hash_file(path: &Path, cancel: &CancellationToken) -> io::Result<([u8; 16], Vec<[u8; 16]>)> {
    if cancel.is_cancelled() {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    let file = std::fs::File::open(path)?;
    let size = file.metadata()?.len();
    let count = part_hash_count(size) as usize;
    if count <= 1 {
        let mut buf = vec![0u8; 256 * 1024];
        let hash = hash_part_range(&file, 0, size, &mut buf, cancel)?;
        return Ok((hash, Vec::new()));
    }

    let hashes = HashPool::global().hash_parts(file, size, count, cancel)?;
    if size < ED2K_CHUNK_SIZE {
        return Ok((hashes[0], Vec::new()));
    }
    Ok((md4_hashset(&hashes), hashes))
}

pub(crate) fn hashset_matches(file_hash: &[u8; 16], size: u64, hashset: &[[u8; 16]]) -> bool {
    if size < ED2K_CHUNK_SIZE {
        return hashset.is_empty();
    }
    hashset.len() as u64 == part_hash_count(size) && md4_hashset(hashset) == *file_hash
}

#[derive(Serialize, Deserialize)]
struct KnownRecord {
    version: u32,
    file_hash: String,
    path: String,
    stamp: FileStamp,
    hashset: Vec<String>,
}

fn known_path(config_dir: &Path, hash: &[u8; 16]) -> PathBuf {
    config_dir
        .join(KNOWN_DIR)
        .join(format!("{}.json", hex::encode(hash)))
}

fn write_atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    super::partial::write_atomic(path, data)
}

fn save_known(
    config_dir: &Path,
    file_hash: &[u8; 16],
    path: &Path,
    stamp: FileStamp,
    hashset: &[[u8; 16]],
) -> io::Result<()> {
    let path = path
        .to_str()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "path is not UTF-8"))?;
    let record = KnownRecord {
        version: KNOWN_VERSION,
        file_hash: hex::encode(file_hash),
        path: path.to_string(),
        stamp,
        hashset: hashset.iter().map(hex::encode).collect(),
    };
    let data = serde_json::to_vec(&record).map_err(io::Error::other)?;
    write_atomic(&known_path(config_dir, file_hash), &data)
}

fn load_known(
    config_dir: &Path,
    file_hash: &[u8; 16],
    path: &Path,
    stamp: FileStamp,
) -> Option<Vec<[u8; 16]>> {
    let bytes = std::fs::read(known_path(config_dir, file_hash)).ok()?;
    let record: KnownRecord = serde_json::from_slice(&bytes).ok()?;
    if record.version != KNOWN_VERSION
        || !record
            .file_hash
            .eq_ignore_ascii_case(&hex::encode(file_hash))
        || Some(record.path.as_str()) != path.to_str()
        || record.stamp != stamp
    {
        return None;
    }
    let hashset = super::partial::decode_hashset(&record.hashset)?;
    hashset_matches(file_hash, stamp.len, &hashset).then_some(hashset)
}

pub fn remove_known(config_dir: &Path, file_hash: &[u8; 16]) {
    super::partial::remove_quiet(&known_path(config_dir, file_hash));
}

#[derive(Debug, Clone)]
pub struct VerifiedFile {
    pub hashset: Vec<[u8; 16]>,
    pub stamp: FileStamp,
}

fn stamp_of(path: &Path) -> Result<FileStamp, String> {
    FileStamp::of(path).map_err(|e| format!("Cannot read {}: {e}", path.display()))
}

fn remember(
    config_dir: &Path,
    path: &Path,
    file_hash: &[u8; 16],
    stamp: FileStamp,
    hashset: Vec<[u8; 16]>,
) -> VerifiedFile {
    if let Err(e) = save_known(config_dir, file_hash, path, stamp, &hashset) {
        tracing::warn!("[ed2k] could not save known-file record: {e}");
    }
    VerifiedFile { hashset, stamp }
}

pub async fn remember_complete_file(
    config_dir: PathBuf,
    path: PathBuf,
    file_hash: [u8; 16],
    hashset: Vec<[u8; 16]>,
) -> Result<VerifiedFile, String> {
    tokio::task::spawn_blocking(move || {
        let stamp = stamp_of(&path)?;
        if !hashset_matches(&file_hash, stamp.len, &hashset) {
            return Err("Part hashes do not match the file hash".to_string());
        }
        Ok(remember(&config_dir, &path, &file_hash, stamp, hashset))
    })
    .await
    .map_err(|e| format!("Known-file task failed: {e}"))?
}

enum KnownCheck {
    Hit(VerifiedFile),
    Miss(FileStamp),
}

fn check_known_file(
    config_dir: &Path,
    path: &Path,
    file_hash: &[u8; 16],
    file_size: u64,
    cancel: &CancellationToken,
) -> Result<KnownCheck, String> {
    if cancel.is_cancelled() {
        return Err("cancelled".to_string());
    }
    let stamp = stamp_of(path)?;
    if stamp.len != file_size {
        return Err(format!(
            "{} is {} bytes, expected {}",
            path.display(),
            stamp.len,
            file_size
        ));
    }
    if cancel.is_cancelled() {
        return Err("cancelled".to_string());
    }
    if let Some(hashset) = load_known(config_dir, file_hash, path, stamp) {
        if cancel.is_cancelled() {
            return Err("cancelled".to_string());
        }
        return Ok(KnownCheck::Hit(VerifiedFile { hashset, stamp }));
    }
    if cancel.is_cancelled() {
        return Err("cancelled".to_string());
    }
    Ok(KnownCheck::Miss(stamp))
}

pub async fn verify_complete_file(
    config_dir: PathBuf,
    path: PathBuf,
    file_hash: [u8; 16],
    file_size: u64,
    cancel: CancellationToken,
) -> Result<VerifiedFile, String> {
    verify_complete_file_with(
        config_dir,
        path,
        file_hash,
        file_size,
        cancel,
        check_known_file,
    )
    .await
}

async fn verify_complete_file_with<F>(
    config_dir: PathBuf,
    path: PathBuf,
    file_hash: [u8; 16],
    file_size: u64,
    cancel: CancellationToken,
    check_known: F,
) -> Result<VerifiedFile, String>
where
    F: Fn(&Path, &Path, &[u8; 16], u64, &CancellationToken) -> Result<KnownCheck, String>
        + Send
        + Clone
        + 'static,
{
    if cancel.is_cancelled() {
        return Err("cancelled".to_string());
    }
    let precheck_permit = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err("cancelled".to_string()),
        permit = precheck_slots().acquire() => {
            permit.map_err(|_| "Precheck semaphore closed".to_string())?
        }
    };
    let precheck_handle = {
        let config_dir = config_dir.clone();
        let path = path.clone();
        let cancel = cancel.clone();
        let check_known = check_known.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = precheck_permit;
            if cancel.is_cancelled() {
                return Err("cancelled".to_string());
            }
            check_known(&config_dir, &path, &file_hash, file_size, &cancel)
        })
    };
    let precheck = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err("cancelled".to_string()),
        res = precheck_handle => res.map_err(|e| format!("Hash task failed: {e}"))??,
    };
    if let KnownCheck::Hit(verified) = precheck {
        if cancel.is_cancelled() {
            return Err("cancelled".to_string());
        }
        return Ok(verified);
    }

    let hash_permit = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err("cancelled".to_string()),
        permit = verify_slots().acquire() => {
            permit.map_err(|_| "Hash semaphore closed".to_string())?
        }
    };
    let hash_handle = {
        let cancel = cancel.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = hash_permit;
            if cancel.is_cancelled() {
                return Err("cancelled".to_string());
            }
            let stamp = match check_known(&config_dir, &path, &file_hash, file_size, &cancel)? {
                KnownCheck::Hit(verified) => return Ok(verified),
                KnownCheck::Miss(stamp) => stamp,
            };
            let (hash, hashset) = hash_file(&path, &cancel).map_err(|e| {
                if e.kind() == io::ErrorKind::Interrupted {
                    "cancelled".to_string()
                } else {
                    format!("Cannot hash {}: {e}", path.display())
                }
            })?;
            if cancel.is_cancelled() {
                return Err("cancelled".to_string());
            }
            if hash != file_hash {
                return Err(format!(
                    "{} no longer matches its eD2K hash",
                    path.display()
                ));
            }
            if stamp_of(&path)? != stamp {
                return Err(format!("{} changed while it was hashed", path.display()));
            }
            if cancel.is_cancelled() {
                return Err("cancelled".to_string());
            }
            Ok(remember(&config_dir, &path, &file_hash, stamp, hashset))
        })
    };
    let verified = tokio::select! {
        biased;
        _ = cancel.cancelled() => return Err("cancelled".to_string()),
        res = hash_handle => res.map_err(|e| format!("Hash task failed: {e}"))??,
    };
    if cancel.is_cancelled() {
        return Err("cancelled".to_string());
    }
    Ok(verified)
}

pub fn load_or_create_user_hash(config_dir: &Path) -> io::Result<[u8; 16]> {
    let path = config_dir.join(USER_HASH_FILENAME);
    let stored = std::fs::read_to_string(&path)
        .ok()
        .and_then(|text| hex::decode(text.trim()).ok())
        .and_then(|bytes| <[u8; 16]>::try_from(bytes).ok())
        .filter(is_user_hash);
    if let Some(hash) = stored {
        return Ok(hash);
    }
    let hash = new_user_hash();
    write_atomic(&path, hex::encode(hash).as_bytes())?;
    Ok(hash)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::md4::md4;

    fn data(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i % 251) as u8).collect()
    }

    fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, bytes).unwrap();
        path
    }

    #[test]
    fn hash_file_follows_the_emule_part_convention() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = CancellationToken::new();

        let small = data(1000);
        let (hash, set) = hash_file(&write(dir.path(), "s", &small), &cancel).unwrap();
        assert_eq!((hash, set.len()), (md4(&small), 0));

        let exact = data(ED2K_CHUNK_SIZE as usize);
        let (hash, set) = hash_file(&write(dir.path(), "e", &exact), &cancel).unwrap();
        assert_eq!(set, vec![md4(&exact), md4(b"")]);
        assert_eq!(hash, md4(&[md4(&exact), md4(b"")].concat()));
        assert!(hashset_matches(&hash, exact.len() as u64, &set));

        let two = data(ED2K_CHUNK_SIZE as usize + 10);
        let (hash, set) = hash_file(&write(dir.path(), "t", &two), &cancel).unwrap();
        assert_eq!(set.len(), 2);
        assert_eq!(set[1], md4(&two[ED2K_CHUNK_SIZE as usize..]));
        assert!(hashset_matches(&hash, two.len() as u64, &set));
        assert!(!hashset_matches(&hash, two.len() as u64, &set[..1]));
    }

    #[test]
    fn partial_status_lists_verified_parts_with_the_ed2k_part_count() {
        let size = ED2K_CHUNK_SIZE * 2;
        let parts = PartMap::new(size);
        let file = SharedFile::partial([1; 16], "f", size, PathBuf::from("x"), parts.clone());
        assert!(!file.is_offerable());
        parts.mark_verified(1);
        assert!(file.is_offerable());
        let status = file.status_payload();
        assert_eq!(&status[16..18], &3u16.to_le_bytes());
        assert_eq!(status[18], 0b010);
        assert!(file.range_available(ED2K_CHUNK_SIZE, ED2K_CHUNK_SIZE + 100));
        assert!(!file.range_available(ED2K_CHUNK_SIZE - 1, ED2K_CHUNK_SIZE + 1));
        assert!(!file.range_available(0, 10));
        assert!(!file.range_available(size - 1, size + 1));
        assert!(!file.range_available(ED2K_CHUNK_SIZE, ED2K_CHUNK_SIZE + MAX_REQUEST_SPAN + 1));

        let complete = SharedFile::complete([1; 16], "f", 10, PathBuf::from("x"), Vec::new());
        assert_eq!(&complete.status_payload()[16..], &[0, 0]);
        assert!(complete.hashset().is_none());
    }

    #[test]
    fn single_part_partials_are_never_offered() {
        let parts = PartMap::new(1000);
        parts.mark_verified(0);
        let file = SharedFile::partial([1; 16], "f", 1000, PathBuf::from("x"), parts);
        assert!(!file.is_offerable());
    }

    #[test]
    fn reads_refuse_a_file_that_changed_since_it_was_stamped() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = data(5000);
        let path = write(dir.path(), "f", &bytes);
        let stamp = FileStamp::of(&path).unwrap();
        let file = SharedFile::complete(md4(&bytes), "f", 5000, path.clone(), Vec::new())
            .with_stamp(stamp);
        assert_eq!(file.read_range(10, 20).unwrap(), bytes[10..20].to_vec());
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(later)
            .unwrap();
        assert!(file.read_range(10, 20).is_err());
        assert!(!file.is_offerable());
    }

    #[test]
    fn a_partial_takes_over_once_the_complete_copy_changes_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let size = ED2K_CHUNK_SIZE * 2;
        let path = write(dir.path(), "done", &vec![0; size as usize]);
        let registry = ShareRegistry::new();
        let _complete = registry.insert(
            SharedFile::complete([7; 16], "done", size, path.clone(), Vec::new())
                .with_stamp(FileStamp::of(&path).unwrap()),
        );
        let parts = PartMap::new(size);
        parts.mark_verified(0);
        let _partial = registry.insert(SharedFile::partial(
            [7; 16],
            "part",
            size,
            PathBuf::new(),
            parts,
        ));
        let preferred = registry.get(&[7; 16]).unwrap();
        assert_eq!(preferred.name(), "done");
        let mut changes = registry.subscribe();
        changes.mark_unchanged();
        std::fs::write(&path, b"replaced").unwrap();
        assert!(preferred.read_range(0, 10).is_err());
        assert!(changes.has_changed().unwrap());
        assert_eq!(registry.get(&[7; 16]).unwrap().name(), "part");
        changes.mark_unchanged();
        assert!(preferred.read_range(0, 10).is_err());
        assert!(!changes.has_changed().unwrap());
    }

    #[test]
    fn shared_stats_are_sampled_once_per_tick() {
        let registry = ShareRegistry::new();
        let share = ShareContext {
            registry: registry.clone(),
            user_hash: [0; 16],
            stats: Arc::new(UploadStats::default()),
            limiter: Arc::new(RateLimiter::unlimited()),
        };
        let complete = |hash| SharedFile::complete([hash; 16], "f", 1, PathBuf::new(), Vec::new());
        let _a = share.share(complete(1));
        let _b = share.share(complete(2));
        share.stats.add(500);
        registry.sample_stats();
        assert_eq!(share.stats.speed(), 500);
    }

    #[test]
    fn registry_handles_only_remove_their_own_entry() {
        let registry = ShareRegistry::new();
        let complete = |name| SharedFile::complete([7; 16], name, 1, PathBuf::new(), Vec::new());
        let first = registry.insert(complete("a"));
        let second = registry.insert(complete("b"));
        assert_eq!(registry.get(&[7; 16]).unwrap().name(), "b");
        assert_eq!(registry.files().len(), 1);
        drop(first);
        assert_eq!(registry.get(&[7; 16]).unwrap().name(), "b");
        drop(second);
        assert!(registry.get(&[7; 16]).is_none());

        let older = registry.insert(complete("a"));
        let newer = registry.insert(complete("b"));
        drop(newer);
        assert_eq!(registry.get(&[7; 16]).unwrap().name(), "a");
        assert!(registry.has_offerable());
        drop(older);
        assert!(registry.files().is_empty());
    }

    #[test]
    fn a_complete_share_wins_over_a_newer_partial_of_the_same_file() {
        let registry = ShareRegistry::new();
        let size = ED2K_CHUNK_SIZE * 2;
        let _complete = registry.insert(SharedFile::complete(
            [7; 16],
            "done",
            size,
            PathBuf::new(),
            Vec::new(),
        ));
        let parts = PartMap::new(size);
        let _partial = registry.insert(SharedFile::partial(
            [7; 16],
            "part",
            size,
            PathBuf::new(),
            parts.clone(),
        ));
        assert_eq!(registry.get(&[7; 16]).unwrap().name(), "done");
        parts.mark_verified(0);
        assert_eq!(registry.get(&[7; 16]).unwrap().name(), "done");
    }

    #[tokio::test]
    async fn known_record_skips_rehash_until_the_file_changes() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = data(ED2K_CHUNK_SIZE as usize + 77);
        let path = write(dir.path(), "f.bin", &bytes);
        let (hash, set) = hash_file(&path, &CancellationToken::new()).unwrap();
        let config = dir.path().join("cfg");

        let first = verify_complete_file(
            config.clone(),
            path.clone(),
            hash,
            bytes.len() as u64,
            CancellationToken::new(),
        )
        .await
        .unwrap();
        assert_eq!(first.hashset, set);
        let stamp = FileStamp::of(&path).unwrap();
        assert_eq!(load_known(&config, &hash, &path, stamp), Some(set.clone()));

        let mut changed = bytes.clone();
        changed[5] ^= 1;
        std::fs::write(&path, &changed).unwrap();
        let later = std::time::SystemTime::now() + std::time::Duration::from_secs(5);
        std::fs::File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_modified(later)
            .unwrap();
        let err = verify_complete_file(
            config.clone(),
            path.clone(),
            hash,
            bytes.len() as u64,
            CancellationToken::new(),
        )
        .await
        .unwrap_err();
        assert!(err.contains("no longer matches"));
        remove_known(&config, &hash);
        assert!(!known_path(&config, &hash).exists());
    }

    #[test]
    fn user_hash_is_created_once_and_reused() {
        let dir = tempfile::tempdir().unwrap();
        let first = load_or_create_user_hash(dir.path()).unwrap();
        assert_eq!(load_or_create_user_hash(dir.path()).unwrap(), first);
        std::fs::write(dir.path().join(USER_HASH_FILENAME), "garbage").unwrap();
        let replaced = load_or_create_user_hash(dir.path()).unwrap();
        assert_eq!((replaced[5], replaced[14]), (14, 111));
    }

    #[test]
    fn concurrent_hash_file_shares_bounded_pool_and_returns_consistent_hashes() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = data(ED2K_CHUNK_SIZE as usize + 123);
        let path = write(dir.path(), "multi.bin", &bytes);
        let expected = hash_file(&path, &CancellationToken::new()).unwrap();

        let pool = HashPool::global();
        assert!(pool.worker_count <= 8);

        let handles: Vec<_> = (0..12)
            .map(|_| {
                let path = path.clone();
                std::thread::spawn(move || hash_file(&path, &CancellationToken::new()).unwrap())
            })
            .collect();
        for handle in handles {
            assert_eq!(handle.join().unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn verify_complete_file_respects_cancellation_before_hashing() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = data(64);
        let path = write(dir.path(), "cancel.bin", &bytes);
        let cancel = CancellationToken::new();
        cancel.cancel();

        let err = verify_complete_file(
            dir.path().join("cfg"),
            path,
            md4(&bytes),
            bytes.len() as u64,
            cancel,
        )
        .await
        .unwrap_err();
        assert_eq!(err, "cancelled");
    }

    #[tokio::test]
    async fn verify_complete_file_returns_cached_hit_without_waiting_for_hash_slots() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = data(64);
        let path = write(dir.path(), "cached.bin", &bytes);
        let (hash, set) = hash_file(&path, &CancellationToken::new()).unwrap();
        let config = dir.path().join("cfg");
        remember_complete_file(config.clone(), path.clone(), hash, set.clone())
            .await
            .unwrap();

        let _permits = verify_slots()
            .acquire_many(max_hash_workers() as u32)
            .await
            .unwrap();
        assert_eq!(verify_slots().available_permits(), 0);

        let verified = tokio::time::timeout(
            Duration::from_secs(2),
            verify_complete_file(
                config,
                path.clone(),
                hash,
                bytes.len() as u64,
                CancellationToken::new(),
            ),
        )
        .await
        .expect("cached verify_complete_file must not block on verify_slots")
        .unwrap();
        assert_eq!(verified.hashset, set);
        assert_eq!(verified.stamp, FileStamp::of(&path).unwrap());
    }

    #[test]
    fn check_known_file_respects_cancellation_without_touching_disk() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("missing.bin");
        let cancel = CancellationToken::new();
        cancel.cancel();

        let err = check_known_file(&dir.path().join("cfg"), &missing, &[0; 16], 123, &cancel)
            .err()
            .unwrap();
        assert_eq!(err, "cancelled");
    }

    #[tokio::test]
    async fn verify_complete_file_cancels_promptly_while_precheck_is_in_flight() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = data(64);
        let path = write(dir.path(), "slow-precheck.bin", &bytes);
        let hash = md4(&bytes);
        let stamp = FileStamp::of(&path).unwrap();
        let config = dir.path().join("cfg");

        let _hash_permits = verify_slots()
            .acquire_many(max_hash_workers() as u32)
            .await
            .unwrap();
        assert_eq!(verify_slots().available_permits(), 0);

        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (finished_tx, finished_rx) = tokio::sync::oneshot::channel::<()>();
        let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
        let release_rx = Arc::new(Mutex::new(Some(release_rx)));
        let finished_tx = Arc::new(Mutex::new(Some(finished_tx)));

        let cancel = CancellationToken::new();
        let mut task = tokio::spawn(verify_complete_file_with(
            config,
            path,
            hash,
            bytes.len() as u64,
            cancel.clone(),
            move |_, _, _, _, _| {
                if let Some(tx) = entered_tx.lock().take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = release_rx.lock().take() {
                    let _ = rx.recv();
                }
                if let Some(tx) = finished_tx.lock().take() {
                    let _ = tx.send(());
                }
                Ok(KnownCheck::Miss(stamp))
            },
        ));

        tokio::time::timeout(Duration::from_secs(2), entered_rx)
            .await
            .expect("precheck blocking task should start")
            .unwrap();
        assert!(precheck_slots().available_permits() < max_precheck_workers());

        cancel.cancel();
        let err = tokio::time::timeout(Duration::from_secs(2), &mut task)
            .await
            .expect("cancellation must win without waiting for blocked precheck I/O")
            .unwrap()
            .unwrap_err();
        assert_eq!(err, "cancelled");
        assert!(precheck_slots().available_permits() < max_precheck_workers());

        release_tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), finished_rx)
            .await
            .expect("blocked precheck task should exit once released")
            .unwrap();
    }

    #[tokio::test]
    async fn verify_complete_file_cancels_promptly_when_precheck_slots_are_exhausted() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = data(64);
        let path = write(dir.path(), "queued-precheck.bin", &bytes);
        let hash = md4(&bytes);
        let stamp = FileStamp::of(&path).unwrap();
        let config = dir.path().join("cfg");

        let _precheck_permits = precheck_slots()
            .acquire_many(max_precheck_workers() as u32)
            .await
            .unwrap();
        assert_eq!(precheck_slots().available_permits(), 0);

        let called = Arc::new(AtomicU32::new(0));
        let called_in_check = Arc::clone(&called);
        let cancel = CancellationToken::new();
        let mut task = tokio::spawn(verify_complete_file_with(
            config,
            path,
            hash,
            bytes.len() as u64,
            cancel.clone(),
            move |_, _, _, _, _| {
                called_in_check.fetch_add(1, Ordering::SeqCst);
                Ok(KnownCheck::Miss(stamp))
            },
        ));

        tokio::task::yield_now().await;
        cancel.cancel();

        let err = tokio::time::timeout(Duration::from_secs(2), &mut task)
            .await
            .expect("cancellation must win while waiting on precheck_slots")
            .unwrap()
            .unwrap_err();
        assert_eq!(err, "cancelled");
        assert_eq!(called.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn verify_complete_file_cancels_post_slot_check_while_holding_hash_permit() {
        let dir = tempfile::tempdir().unwrap();
        let bytes = data(64);
        let path = write(dir.path(), "slow-hash-check.bin", &bytes);
        let hash = md4(&bytes);
        let stamp = FileStamp::of(&path).unwrap();
        let config = dir.path().join("cfg");

        let (entered_tx, entered_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let (finished_tx, finished_rx) = tokio::sync::oneshot::channel::<()>();
        let entered_tx = Arc::new(Mutex::new(Some(entered_tx)));
        let release_rx = Arc::new(Mutex::new(Some(release_rx)));
        let finished_tx = Arc::new(Mutex::new(Some(finished_tx)));
        let calls = Arc::new(AtomicU32::new(0));

        let cancel = CancellationToken::new();
        let mut task = tokio::spawn(verify_complete_file_with(
            config,
            path,
            hash,
            bytes.len() as u64,
            cancel.clone(),
            move |_, _, _, _, _| {
                if calls.fetch_add(1, Ordering::SeqCst) == 0 {
                    return Ok(KnownCheck::Miss(stamp));
                }
                if let Some(tx) = entered_tx.lock().take() {
                    let _ = tx.send(());
                }
                if let Some(rx) = release_rx.lock().take() {
                    let _ = rx.recv();
                }
                if let Some(tx) = finished_tx.lock().take() {
                    let _ = tx.send(());
                }
                Ok(KnownCheck::Miss(stamp))
            },
        ));

        tokio::time::timeout(Duration::from_secs(2), entered_rx)
            .await
            .expect("post-slot check should start")
            .unwrap();
        assert!(verify_slots().available_permits() < max_hash_workers());

        cancel.cancel();
        let err = tokio::time::timeout(Duration::from_secs(2), &mut task)
            .await
            .expect("cancellation must win without waiting for blocked post-slot check")
            .unwrap()
            .unwrap_err();
        assert_eq!(err, "cancelled");
        assert!(verify_slots().available_permits() < max_hash_workers());

        release_tx.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), finished_rx)
            .await
            .expect("blocked post-slot check should exit once released")
            .unwrap();
    }
}
