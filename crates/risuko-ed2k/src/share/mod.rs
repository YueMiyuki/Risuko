mod known;
mod registry;

use std::io;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Weak};

use risuko_util::limiter::RateLimiter;
use risuko_util::sync::{Mutex, RwLock};

use crate::types::*;

pub use crate::hash::hash_file;
pub use known::*;
pub use registry::*;

pub const MAX_REQUEST_SPAN: u64 = ED2K_BLOCK_SIZE * 3;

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

    pub(crate) fn part_hash(&self, part: usize) -> Option<[u8; 16]> {
        self.0.read().hashset.as_ref()?.get(part).copied()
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

fn ed2k_part_count(file_size: u64) -> u16 {
    u16::try_from(part_hash_count(file_size)).unwrap_or(u16::MAX)
}

#[cfg(test)]
mod tests;
