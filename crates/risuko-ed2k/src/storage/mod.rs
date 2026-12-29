mod assign;
mod ranges;
mod store;

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;
use std::sync::Arc;

use risuko_util::{mark_sparse, sync::Mutex};

use crate::hash::hashset_matches;
use crate::partial::Met;
use crate::share::PartMap;
use crate::types::*;
use ranges::{covers, insert_range};

pub(crate) use store::Store;

const BLOCKS_PER_CHUNK: usize = ED2K_CHUNK_SIZE.div_ceil(ED2K_BLOCK_SIZE) as usize;
const MAX_PEER_STRIKES: u32 = 2;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PartStatus {
    Missing,
    Verifying,
    Downloaded,
}

#[derive(Debug, Clone, Copy)]
struct Block {
    start: u64,
    end: u64,
    part: usize,
}

pub(crate) struct VerifyJob {
    pub index: usize,
    pub start: u64,
    pub end: u64,
    pub expected: [u8; 16],
}

type InFlight = Arc<Mutex<Vec<(u64, u64)>>>;

// keeps two peers off the same bytes while one of them is writing them
pub(crate) struct WriteTicket {
    pub file: Arc<std::fs::File>,
    part: usize,
    pub offset: u64,
    end: u64,
    in_flight: InFlight,
}

impl Drop for WriteTicket {
    fn drop(&mut self) {
        let mut held = self.in_flight.lock();
        if let Some(i) = held.iter().position(|&r| r == (self.offset, self.end)) {
            held.swap_remove(i);
        }
    }
}

pub(crate) struct ChunkManager {
    file_path: PathBuf,
    file_size: u64,
    file_hash: [u8; 16],
    status: Vec<PartStatus>,
    downloaded: usize,
    // parts waiting for their hash, true while one is being computed
    verifying: BTreeMap<usize, bool>,
    covered: Vec<Vec<(u64, u64)>>,
    part_bytes: Vec<u64>,
    requested: BTreeMap<usize, u16>,
    peer_blocks: HashMap<u64, Vec<usize>>,
    completed_length: u64,
    file: Option<Arc<std::fs::File>>,
    part_sources: Vec<Vec<u64>>,
    strikes: HashMap<u64, u32>,
    retest_owner: HashMap<usize, Option<u64>>,
    in_flight: InFlight,
    met_dirty: bool,
    parts: PartMap,
}

impl ChunkManager {
    pub fn new(file_path: PathBuf, file_size: u64, file_hash: [u8; 16], parts: PartMap) -> Self {
        let count = chunk_count(file_size) as usize;
        Self {
            file_path,
            file_size,
            file_hash,
            status: vec![PartStatus::Missing; count],
            downloaded: 0,
            verifying: BTreeMap::new(),
            covered: vec![Vec::new(); count],
            part_bytes: vec![0; count],
            requested: BTreeMap::new(),
            peer_blocks: HashMap::new(),
            completed_length: 0,
            file: None,
            part_sources: vec![Vec::new(); count],
            strikes: HashMap::new(),
            retest_owner: HashMap::new(),
            in_flight: InFlight::default(),
            met_dirty: false,
            parts,
        }
    }

    pub fn init_file(&mut self) -> Result<(), String> {
        if let Some(parent) = self.file_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| format!("Failed to create dir: {e}"))?;
        }
        let file = std::fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&self.file_path)
            .map_err(|e| format!("Failed to create file: {e}"))?;
        mark_sparse(&file);
        file.set_len(self.file_size)
            .map_err(|e| format!("Failed to pre-allocate: {e}"))?;
        self.file = Some(Arc::new(file));
        Ok(())
    }

    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    pub fn completed_length(&self) -> u64 {
        self.completed_length
    }

    pub fn is_complete(&self) -> bool {
        self.downloaded == self.status.len()
    }

    fn part_range(&self, part: usize) -> (u64, u64) {
        let start = part as u64 * ED2K_CHUNK_SIZE;
        (start, self.file_size.min(start + ED2K_CHUNK_SIZE))
    }

    fn expected_part_hash(&self, part: usize) -> Option<[u8; 16]> {
        if self.file_size < ED2K_CHUNK_SIZE {
            return Some(self.file_hash);
        }
        self.parts.part_hash(part)
    }

    // false when the hashes do not chain to the file hash
    pub fn set_hashset(&mut self, hashes: &[[u8; 16]]) -> bool {
        if self.file_size < ED2K_CHUNK_SIZE || self.parts.hashset().is_some() {
            return true;
        }
        if !hashset_matches(&self.file_hash, self.file_size, hashes) {
            return false;
        }
        self.parts.set_hashset(hashes);
        self.met_dirty = true;
        true
    }

    // parts the sidecar listed, to be rehashed before they count
    pub fn restore_jobs(&self, claimed: &[u32]) -> Vec<VerifyJob> {
        let mut claimed: Vec<usize> = claimed.iter().map(|&p| p as usize).collect();
        claimed.sort_unstable();
        claimed.dedup();
        claimed
            .into_iter()
            .filter(|&part| self.status.get(part) == Some(&PartStatus::Missing))
            .filter_map(|part| self.job(part))
            .collect()
    }

    fn job(&self, index: usize) -> Option<VerifyJob> {
        let (start, end) = self.part_range(index);
        Some(VerifyJob {
            index,
            start,
            end,
            expected: self.expected_part_hash(index)?,
        })
    }

    pub fn restore_verified(&mut self, part: usize) {
        if self.status.get(part) != Some(&PartStatus::Missing) {
            return;
        }
        let (start, end) = self.part_range(part);
        self.covered[part] = vec![(start, end)];
        self.part_bytes[part] = end - start;
        self.completed_length += end - start;
        self.mark_downloaded(part);
    }

    fn mark_downloaded(&mut self, part: usize) {
        self.status[part] = PartStatus::Downloaded;
        self.downloaded += 1;
        self.parts.mark_verified(part);
    }

    pub fn has_unsaved(&self) -> bool {
        self.met_dirty && !self.has_active_verify()
    }

    pub fn has_active_verify(&self) -> bool {
        self.verifying.values().any(|&hashing| hashing)
    }

    pub fn take_dirty_met(&mut self) -> Option<Met> {
        if !std::mem::take(&mut self.met_dirty) {
            return None;
        }
        let verified = (0..self.status.len())
            .filter(|&i| self.status[i] == PartStatus::Downloaded)
            .map(|i| i as u32)
            .collect();
        Some(Met::new(
            self.file_hash,
            self.file_size,
            self.parts.hashset().as_deref(),
            verified,
        ))
    }

    pub fn begin_write(
        &self,
        peer: u64,
        offset: u64,
        len: usize,
    ) -> Result<Option<WriteTicket>, String> {
        let Some(part) = self.writable_part(peer, offset, len)? else {
            return Ok(None);
        };
        let file = self.file.clone().ok_or("Output file not open")?;
        let end = offset + len as u64;
        let mut held = self.in_flight.lock();
        if held.iter().any(|&(a, b)| a < end && offset < b) {
            return Ok(None);
        }
        held.push((offset, end));
        Ok(Some(WriteTicket {
            file,
            part,
            offset,
            end,
            in_flight: self.in_flight.clone(),
        }))
    }

    pub fn wants_block(&self, peer: u64, offset: u64, len: usize) -> Result<bool, String> {
        if self.writable_part(peer, offset, len)?.is_none() {
            return Ok(false);
        }
        let end = offset + len as u64;
        Ok(!self
            .in_flight
            .lock()
            .iter()
            .any(|&(a, b)| a < end && offset < b))
    }

    // the part these bytes go to, if this peer was asked for them and they are still missing
    fn writable_part(&self, peer: u64, offset: u64, len: usize) -> Result<Option<usize>, String> {
        if len == 0 {
            return Ok(None);
        }
        let end = offset.saturating_add(len as u64);
        if end > self.file_size {
            return Err(format!(
                "Write out of bounds: offset {offset} + len {len} exceeds file size {}",
                self.file_size
            ));
        }
        let block = self.peer_blocks.get(&peer).and_then(|held| {
            held.iter()
                .map(|&i| self.block_at(i))
                .find(|b| b.start <= offset && end <= b.end)
        });
        Ok(block.map(|b| b.part).filter(|&part| {
            self.status[part] == PartStatus::Missing && !covers(&self.covered[part], offset, end)
        }))
    }

    pub fn commit_write(&mut self, peer: u64, ticket: &WriteTicket) -> bool {
        let (offset, end) = (ticket.offset, ticket.end);
        let part = ticket.part;
        let len = (end - offset) as usize;
        if self.writable_part(peer, offset, len) != Ok(Some(part)) {
            return false;
        }
        let added = insert_range(&mut self.covered[part], offset, end);
        self.part_bytes[part] += added;
        self.completed_length += added;
        if !self.part_sources[part].contains(&peer) {
            self.part_sources[part].push(peer);
        }
        let (start, stop) = self.part_range(part);
        if self.part_bytes[part] >= stop - start {
            self.status[part] = PartStatus::Verifying;
            self.verifying.insert(part, false);
        }
        true
    }

    pub fn is_banned(&self, peer: u64) -> bool {
        self.strikes
            .get(&peer)
            .is_some_and(|&n| n >= MAX_PEER_STRIKES)
    }

    pub fn take_verify_jobs(&mut self) -> Vec<VerifyJob> {
        let waiting: Vec<usize> = self
            .verifying
            .iter()
            .filter(|(_, &hashing)| !hashing)
            .map(|(&part, _)| part)
            .collect();
        let jobs: Vec<VerifyJob> = waiting.into_iter().filter_map(|p| self.job(p)).collect();
        for job in &jobs {
            self.verifying.insert(job.index, true);
        }
        jobs
    }

    pub fn requeue_verify(&mut self, part: usize) {
        if let Some(hashing) = self.verifying.get_mut(&part) {
            *hashing = false;
        }
    }

    pub fn finish_verify(&mut self, part: usize, ok: bool) {
        if self.verifying.remove(&part).is_none() {
            return;
        }
        let sources = std::mem::take(&mut self.part_sources[part]);
        if ok {
            self.retest_owner.remove(&part);
            self.met_dirty = true;
            self.mark_downloaded(part);
            return;
        }
        if let [peer] = sources.as_slice() {
            *self.strikes.entry(*peer).or_insert(0) += 1;
        }
        self.retest_owner.insert(part, None);
        self.reset_part(part);
    }
}

#[cfg(test)]
mod tests;
