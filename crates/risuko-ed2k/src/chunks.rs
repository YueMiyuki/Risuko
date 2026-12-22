use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::fs::OpenOptions;
use tokio::sync::Mutex;
use tokio_util::sync::CancellationToken;

use super::md4::Md4;
use super::partial::Met;
use super::share::{hashset_matches, PartMap};
use super::types::*;

pub const ED2K_BLOCK_SIZE: u64 = 184_320;
const BLOCKS_PER_CHUNK: usize = ED2K_CHUNK_SIZE.div_ceil(ED2K_BLOCK_SIZE) as usize;

const MAX_DUPLICATE_REQUESTERS: u16 = 2;

#[derive(Debug, Clone, Copy)]
struct Block {
    start: u64,
    end: u64,
    part: usize,
}

pub struct VerifyJob {
    pub index: usize,
    pub path: PathBuf,
    pub start: u64,
    pub end: u64,
    pub expected: [u8; 16],
}

const MAX_PEER_STRIKES: u32 = 2;

pub struct WriteTicket {
    file: Arc<std::fs::File>,
    part: usize,
    offset: u64,
    end: u64,
    in_flight: Arc<risuko_util::sync::Mutex<Vec<(u64, u64)>>>,
}

impl Drop for WriteTicket {
    fn drop(&mut self) {
        let mut held = self.in_flight.lock();
        if let Some(i) = held.iter().position(|&r| r == (self.offset, self.end)) {
            held.swap_remove(i);
        }
    }
}

use risuko_util::{mark_sparse, pread_exact, pwrite_all};

pub fn hash_part_from_file(
    file: &std::fs::File,
    start: u64,
    end: u64,
    buf: &mut [u8],
) -> std::io::Result<[u8; 16]> {
    let mut hasher = Md4::new();
    let mut offset = start;
    let mut remaining = end - start;
    while remaining > 0 {
        let want = remaining.min(buf.len() as u64) as usize;
        pread_exact(file, offset, &mut buf[..want])?;
        hasher.update(&buf[..want]);
        offset += want as u64;
        remaining -= want as u64;
    }
    Ok(hasher.finalize())
}

pub fn hash_part_from_disk(job: &VerifyJob) -> std::io::Result<[u8; 16]> {
    let file = std::fs::File::open(&job.path)?;
    let mut buf = vec![0u8; 256 * 1024];
    hash_part_from_file(&file, job.start, job.end, &mut buf)
}

pub struct ChunkManager {
    file_path: PathBuf,
    file_size: u64,
    file_hash: [u8; 16],
    chunk_count: u64,
    chunk_hashes: Option<Vec<[u8; 16]>>,
    chunk_status: Vec<ChunkStatus>,
    downloaded_parts: usize,
    verifying_parts: usize,
    hashing: Vec<bool>,
    covered: Vec<Vec<(u64, u64)>>,
    part_bytes: Vec<u64>,
    req_count: HashMap<usize, u16>,
    part_req_count: HashMap<usize, u32>,
    peer_blocks: HashMap<u64, Vec<usize>>,
    completed_length: u64,
    file: Option<Arc<std::fs::File>>,
    part_sources: Vec<Vec<u64>>,
    strikes: HashMap<u64, u32>,
    retest_owner: HashMap<usize, Option<u64>>,
    in_flight: Arc<risuko_util::sync::Mutex<Vec<(u64, u64)>>>,
    met_path: Option<PathBuf>,
    met_dirty: bool,
    met_save_lock: Arc<Mutex<()>>,
    cancel: Option<CancellationToken>,
    part_map: Option<PartMap>,
}

pub async fn write_block(
    chunks: &Mutex<ChunkManager>,
    peer: u64,
    offset: u64,
    data: Vec<u8>,
) -> Result<bool, String> {
    let Some(ticket) = chunks.lock().await.begin_write(peer, offset, data.len())? else {
        return Ok(false);
    };
    let (ticket, result) = tokio::task::spawn_blocking(move || {
        let result = pwrite_all(&ticket.file, offset, &data);
        (ticket, result)
    })
    .await
    .map_err(|e| format!("Write task failed: {}", e))?;
    result.map_err(|e| format!("Write failed: {}", e))?;
    Ok(chunks.lock().await.commit_write(peer, &ticket))
}

fn insert_range(ranges: &mut Vec<(u64, u64)>, s: u64, e: u64) -> u64 {
    if let Some(last) = ranges.last_mut() {
        if s == last.1 {
            last.1 = e;
            return e - s;
        }
        if s > last.1 {
            ranges.push((s, e));
            return e - s;
        }
    } else {
        ranges.push((s, e));
        return e - s;
    }
    let pos = ranges.partition_point(|&(_, b)| b < s);
    if pos < ranges.len() && ranges[pos].0 > e {
        ranges.insert(pos, (s, e));
        return e - s;
    }
    let mut ns = s;
    let mut ne = e;
    let mut overlap = 0u64;
    let mut end_idx = pos;
    while end_idx < ranges.len() && ranges[end_idx].0 <= e {
        let (a, b) = ranges[end_idx];
        overlap += b.min(e).saturating_sub(a.max(s));
        ns = ns.min(a);
        ne = ne.max(b);
        end_idx += 1;
    }
    ranges[pos] = (ns, ne);
    if end_idx > pos + 1 {
        ranges.drain(pos + 1..end_idx);
    }
    (e - s) - overlap
}

fn covers(ranges: &[(u64, u64)], s: u64, e: u64) -> bool {
    let pos = ranges.partition_point(|&(_, b)| b < e);
    ranges.get(pos).is_some_and(|&(a, b)| a <= s && b >= e)
}

impl ChunkManager {
    pub fn new(file_path: PathBuf, file_size: u64) -> Self {
        let count = chunk_count(file_size);
        Self {
            file_path,
            file_size,
            file_hash: [0; 16],
            chunk_count: count,
            chunk_hashes: None,
            chunk_status: vec![ChunkStatus::Missing; count as usize],
            downloaded_parts: 0,
            verifying_parts: 0,
            hashing: vec![false; count as usize],
            covered: vec![Vec::new(); count as usize],
            part_bytes: vec![0; count as usize],
            req_count: HashMap::new(),
            part_req_count: HashMap::new(),
            peer_blocks: HashMap::new(),
            completed_length: 0,
            file: None,
            part_sources: vec![Vec::new(); count as usize],
            strikes: HashMap::new(),
            retest_owner: HashMap::new(),
            in_flight: Arc::new(risuko_util::sync::Mutex::new(Vec::new())),
            met_path: None,
            met_dirty: false,
            met_save_lock: Arc::new(Mutex::new(())),
            cancel: None,
            part_map: None,
        }
    }

    fn part_block_range(&self, part: usize) -> std::ops::Range<usize> {
        let (ps, pe) = self.chunk_range(part as u64);
        let blocks_in_part = (pe - ps).div_ceil(ED2K_BLOCK_SIZE) as usize;
        let start = part * BLOCKS_PER_CHUNK;
        start..start + blocks_in_part
    }

    fn block_at(&self, idx: usize) -> Block {
        let part = idx / BLOCKS_PER_CHUNK;
        let offset_in_part = (idx % BLOCKS_PER_CHUNK) as u64 * ED2K_BLOCK_SIZE;
        let (ps, pe) = self.chunk_range(part as u64);
        let start = (ps + offset_in_part).min(pe);
        let end = (start + ED2K_BLOCK_SIZE).min(pe);
        Block { start, end, part }
    }

    fn req_count_of(&self, idx: usize) -> u16 {
        self.req_count.get(&idx).copied().unwrap_or(0)
    }

    fn inc_req(&mut self, idx: usize) {
        let part = idx / BLOCKS_PER_CHUNK;
        let entry = self.req_count.entry(idx).or_insert(0);
        *entry = entry.saturating_add(1);
        *self.part_req_count.entry(part).or_insert(0) += 1;
    }

    fn dec_req(&mut self, idx: usize) {
        let part = idx / BLOCKS_PER_CHUNK;
        if let Some(c) = self.req_count.get_mut(&idx) {
            if *c <= 1 {
                self.req_count.remove(&idx);
            } else {
                *c -= 1;
            }
            if let Some(pc) = self.part_req_count.get_mut(&part) {
                if *pc <= 1 {
                    self.part_req_count.remove(&part);
                } else {
                    *pc -= 1;
                }
            }
        }
    }

    pub fn with_part_map(mut self, part_map: PartMap) -> Self {
        self.part_map = Some(part_map);
        self
    }

    pub fn with_met(mut self, met_path: PathBuf, cancel: CancellationToken) -> Self {
        self.met_path = Some(met_path);
        self.cancel = Some(cancel);
        self
    }

    pub fn with_file_hash(mut self, file_hash: [u8; 16]) -> Self {
        self.file_hash = file_hash;
        self
    }

    pub fn file_size(&self) -> u64 {
        self.file_size
    }

    pub fn completed_length(&self) -> u64 {
        self.completed_length
    }

    fn set_chunk_status(&mut self, part: usize, next: ChunkStatus) {
        let prev = self.chunk_status[part];
        if prev == next {
            return;
        }
        match prev {
            ChunkStatus::Downloaded => self.downloaded_parts -= 1,
            ChunkStatus::Verifying => self.verifying_parts -= 1,
            ChunkStatus::Missing => {}
        }
        match next {
            ChunkStatus::Downloaded => self.downloaded_parts += 1,
            ChunkStatus::Verifying => self.verifying_parts += 1,
            ChunkStatus::Missing => {}
        }
        self.chunk_status[part] = next;
    }

    pub fn is_complete(&self) -> bool {
        self.downloaded_parts == self.chunk_count as usize
    }

    pub fn has_pending_work_for_verify_or_met(&self) -> bool {
        self.verifying_parts > 0 || self.met_dirty
    }

    pub fn has_active_verify(&self) -> bool {
        self.hashing.iter().any(|&h| h)
    }

    pub fn has_pending_met_save(&self) -> bool {
        self.met_dirty
            && self.met_path.is_some()
            && !self.cancel.as_ref().is_some_and(|c| c.is_cancelled())
    }

    pub fn met_save_lock(&self) -> Arc<Mutex<()>> {
        Arc::clone(&self.met_save_lock)
    }

    pub fn set_chunk_hashes(&mut self, hashes: Vec<[u8; 16]>) -> bool {
        if self.chunk_hashes.is_some() || self.file_size < ED2K_CHUNK_SIZE {
            return true;
        }
        if !hashset_matches(&self.file_hash, self.file_size, &hashes) {
            return false;
        }
        if let Some(map) = &self.part_map {
            map.set_hashset(&hashes);
        }
        self.chunk_hashes = Some(hashes);
        self.met_dirty = true;
        true
    }

    pub fn restore_jobs(&self, claimed: &[u32]) -> Vec<VerifyJob> {
        let mut seen = std::collections::HashSet::new();
        let mut jobs = Vec::new();
        for &part in claimed {
            let index = part as usize;
            if index >= self.chunk_count as usize
                || self.chunk_status[index] != ChunkStatus::Missing
                || !seen.insert(index)
            {
                continue;
            }
            let Some(expected) = self.expected_part_hash(index) else {
                continue;
            };
            let (start, end) = self.chunk_range(index as u64);
            jobs.push(VerifyJob {
                index,
                path: self.file_path.clone(),
                start,
                end,
                expected,
            });
        }
        jobs
    }

    pub fn restore_verified(&mut self, part: usize) {
        if part >= self.chunk_count as usize || self.chunk_status[part] != ChunkStatus::Missing {
            return;
        }
        let (ps, pe) = self.chunk_range(part as u64);
        self.covered[part] = vec![(ps, pe)];
        self.part_bytes[part] = pe - ps;
        self.completed_length += pe - ps;
        self.set_chunk_status(part, ChunkStatus::Downloaded);
        if let Some(map) = &self.part_map {
            map.mark_verified(part);
        }
    }

    pub fn met_snapshot(&self) -> Met {
        let verified = (0..self.chunk_count as usize)
            .filter(|&i| self.chunk_status[i] == ChunkStatus::Downloaded)
            .map(|i| i as u32)
            .collect();
        Met::new(
            self.file_hash,
            self.file_size,
            self.chunk_hashes.as_deref(),
            verified,
        )
    }

    pub fn take_met_save(&mut self) -> Option<(PathBuf, Met)> {
        if !self.met_dirty || self.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
            return None;
        }
        let path = self.met_path.clone()?;
        self.met_dirty = false;
        Some((path, self.met_snapshot()))
    }

    fn expected_part_hash(&self, index: usize) -> Option<[u8; 16]> {
        if self.file_size < ED2K_CHUNK_SIZE {
            return Some(self.file_hash);
        }
        self.chunk_hashes.as_ref()?.get(index).copied()
    }

    pub fn chunk_range(&self, index: u64) -> (u64, u64) {
        let start = index * ED2K_CHUNK_SIZE;
        let end = std::cmp::min(start + ED2K_CHUNK_SIZE, self.file_size);
        (start, end)
    }

    fn peer_has(peer_parts: &[bool], part: usize) -> bool {
        peer_parts.is_empty() || peer_parts.get(part).copied().unwrap_or(false)
    }

    pub fn needs_any(&self, peer_parts: &[bool]) -> bool {
        (0..self.chunk_count as usize)
            .any(|i| self.chunk_status[i] == ChunkStatus::Missing && Self::peer_has(peer_parts, i))
    }

    pub fn awaits_verification(&self, peer_parts: &[bool]) -> bool {
        (0..self.chunk_count as usize).any(|i| {
            self.chunk_status[i] == ChunkStatus::Verifying && Self::peer_has(peer_parts, i)
        })
    }

    fn block_done(&self, idx: usize) -> bool {
        let b = self.block_at(idx);
        covers(&self.covered[b.part], b.start, b.end)
    }

    fn part_started(&self, part: usize) -> bool {
        self.part_bytes[part] > 0 || self.part_req_count.get(&part).copied().unwrap_or(0) > 0
    }

    pub fn awaits_data(&self, peer: u64) -> bool {
        self.peer_blocks
            .get(&peer)
            .is_some_and(|held| held.iter().any(|&i| !self.block_done(i)))
    }

    pub fn assign_blocks(&mut self, peer: u64, peer_parts: &[bool], max: usize) -> Vec<(u64, u64)> {
        let mut held = self.peer_blocks.remove(&peer).unwrap_or_default();
        if !held.is_empty() {
            let before = held.len();
            held.retain(|&i| {
                let done = self.block_done(i);
                if done {
                    self.dec_req(i);
                }
                !done
            });
            // no scan per packet: refill only once a block has finished
            if held.len() == before || held.len() >= max {
                self.peer_blocks.insert(peer, held);
                return Vec::new();
            }
        }

        let want = max - held.len();
        let mut picked: Vec<usize> = Vec::with_capacity(want);
        let parts = self.chunk_count as usize;
        'fresh: for pass in 0..2 {
            for part in 0..parts {
                if self.chunk_status[part] != ChunkStatus::Missing
                    || !Self::peer_has(peer_parts, part)
                    || self.part_started(part) != (pass == 0)
                    || self.owned_by_another(part, peer)
                {
                    continue;
                }
                for i in self.part_block_range(part) {
                    if self.req_count_of(i) == 0 && !self.block_done(i) {
                        picked.push(i);
                        self.claim_retest(part, peer);
                        if picked.len() >= want {
                            break 'fresh;
                        }
                    }
                }
            }
        }
        // duplicates taken early by a slow peer keep faster peers off those blocks
        if picked.is_empty() && held.is_empty() {
            'endgame: for part in 0..parts {
                if self.chunk_status[part] != ChunkStatus::Missing
                    || !Self::peer_has(peer_parts, part)
                    || self.retest_owner.contains_key(&part)
                {
                    continue;
                }
                for i in self.part_block_range(part) {
                    let count = self.req_count_of(i);
                    if count > 0 && count < MAX_DUPLICATE_REQUESTERS && !self.block_done(i) {
                        picked.push(i);
                        if picked.len() >= want {
                            break 'endgame;
                        }
                    }
                }
            }
        }
        let mut ranges = Vec::with_capacity(picked.len());
        for &i in &picked {
            self.inc_req(i);
            let b = self.block_at(i);
            ranges.push((b.start, b.end));
        }
        held.append(&mut picked);
        if !held.is_empty() {
            self.peer_blocks.insert(peer, held);
        }
        ranges
    }

    pub fn release_peer(&mut self, peer: u64) {
        if let Some(held) = self.peer_blocks.remove(&peer) {
            for i in held {
                self.dec_req(i);
            }
        }
        let abandoned: Vec<usize> = self
            .retest_owner
            .iter()
            .filter(|(_, owner)| **owner == Some(peer))
            .map(|(part, _)| *part)
            .collect();
        for part in abandoned {
            self.retest_owner.insert(part, None);
            if self.chunk_status[part] == ChunkStatus::Missing {
                self.part_sources[part].clear();
                self.reset_part(part);
            }
        }
    }

    fn owned_by_another(&self, part: usize, peer: u64) -> bool {
        matches!(self.retest_owner.get(&part), Some(Some(owner)) if *owner != peer)
    }

    fn claim_retest(&mut self, part: usize, peer: u64) {
        if let Some(owner) = self.retest_owner.get_mut(&part) {
            *owner = Some(peer);
        }
    }

    fn reset_part(&mut self, part: usize) {
        self.completed_length = self.completed_length.saturating_sub(self.part_bytes[part]);
        self.part_bytes[part] = 0;
        self.covered[part].clear();
        self.set_chunk_status(part, ChunkStatus::Missing);
        let range = self.part_block_range(part);
        for held in self.peer_blocks.values_mut() {
            held.retain(|&i| !range.contains(&i));
        }
        for i in range {
            self.req_count.remove(&i);
        }
        self.part_req_count.remove(&part);
    }

    pub async fn init_file(&mut self) -> Result<(), String> {
        if let Some(parent) = self.file_path.parent() {
            tokio::fs::create_dir_all(parent)
                .await
                .map_err(|e| format!("Failed to create dir: {}", e))?;
        }

        let file = OpenOptions::new()
            .create(true)
            .truncate(false)
            .write(true)
            .open(&self.file_path)
            .await
            .map_err(|e| format!("Failed to create file: {}", e))?;

        let std_file = file.into_std().await;
        mark_sparse(&std_file);
        let file = tokio::fs::File::from_std(std_file);

        file.set_len(self.file_size)
            .await
            .map_err(|e| format!("Failed to pre-allocate: {}", e))?;

        self.file = Some(Arc::new(file.into_std().await));
        Ok(())
    }

    pub fn wants_block(&self, peer: u64, offset: u64, len: usize) -> Result<bool, String> {
        if len == 0 {
            return Ok(false);
        }
        let end = offset.saturating_add(len as u64);
        if end > self.file_size {
            return Err(format!(
                "Write out of bounds: offset {} + len {} exceeds file size {}",
                offset, len, self.file_size
            ));
        }
        if self.writable_part(peer, offset, end).is_none() {
            return Ok(false);
        }
        if self.file.is_none() {
            return Err("Output file not open".to_string());
        }
        let held = self.in_flight.lock();
        Ok(!held.iter().any(|&(a, b)| a < end && offset < b))
    }

    pub fn begin_write(
        &self,
        peer: u64,
        offset: u64,
        len: usize,
    ) -> Result<Option<WriteTicket>, String> {
        if len == 0 {
            return Ok(None);
        }
        let end = offset.saturating_add(len as u64);
        if end > self.file_size {
            return Err(format!(
                "Write out of bounds: offset {} + len {} exceeds file size {}",
                offset, len, self.file_size
            ));
        }
        let Some(part) = self.writable_part(peer, offset, end) else {
            return Ok(None);
        };
        let file = self
            .file
            .clone()
            .ok_or_else(|| "Output file not open".to_string())?;
        let mut held = self.in_flight.lock();
        if held.iter().any(|&(a, b)| a < end && offset < b) {
            return Ok(None);
        }
        held.push((offset, end));
        drop(held);
        Ok(Some(WriteTicket {
            file,
            part,
            offset,
            end,
            in_flight: self.in_flight.clone(),
        }))
    }

    fn writable_part(&self, peer: u64, offset: u64, end: u64) -> Option<usize> {
        let block = self.peer_blocks.get(&peer).and_then(|held| {
            held.iter()
                .map(|&i| self.block_at(i))
                .find(|b| b.start <= offset && end <= b.end)
        })?;
        let part = block.part;
        (self.chunk_status[part] == ChunkStatus::Missing
            && !covers(&self.covered[part], offset, end))
        .then_some(part)
    }

    pub fn commit_write(&mut self, peer: u64, ticket: &WriteTicket) -> bool {
        let (offset, end) = (ticket.offset, ticket.end);
        if self.writable_part(peer, offset, end) != Some(ticket.part) {
            return false;
        }
        let part = ticket.part;
        let added = insert_range(&mut self.covered[part], offset, end);
        self.part_bytes[part] += added;
        self.completed_length += added;
        if !self.part_sources[part].contains(&peer) {
            self.part_sources[part].push(peer);
        }

        let (ps, pe) = self.chunk_range(part as u64);
        if self.part_bytes[part] >= pe - ps {
            self.set_chunk_status(part, ChunkStatus::Verifying);
        }
        true
    }

    pub fn is_banned(&self, peer: u64) -> bool {
        self.strikes.get(&peer).copied().unwrap_or(0) >= MAX_PEER_STRIKES
    }

    pub fn take_verify_jobs(&mut self) -> Vec<VerifyJob> {
        if self.verifying_parts == 0 {
            return Vec::new();
        }
        let mut jobs = Vec::new();
        for part in 0..self.chunk_count as usize {
            if self.chunk_status[part] != ChunkStatus::Verifying || self.hashing[part] {
                continue;
            }
            let Some(expected) = self.expected_part_hash(part) else {
                continue;
            };
            let (start, end) = self.chunk_range(part as u64);
            self.hashing[part] = true;
            jobs.push(VerifyJob {
                index: part,
                path: self.file_path.clone(),
                start,
                end,
                expected,
            });
        }
        jobs
    }

    pub fn requeue_verify(&mut self, part: usize) {
        if let Some(hashing) = self.hashing.get_mut(part) {
            *hashing = false;
        }
    }

    pub fn finish_verify(&mut self, part: usize, ok: bool) {
        if part >= self.chunk_status.len() {
            return;
        }
        self.hashing[part] = false;
        let sources = std::mem::take(&mut self.part_sources[part]);
        if ok {
            self.retest_owner.remove(&part);
            self.set_chunk_status(part, ChunkStatus::Downloaded);
            self.met_dirty = true;
            if let Some(map) = &self.part_map {
                map.mark_verified(part);
            }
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
mod tests {
    use super::*;
    use crate::md4::md4;

    fn manager(size: u64, hash: [u8; 16]) -> (ChunkManager, tempfile::TempDir) {
        let dir = tempfile::tempdir().unwrap();
        let cm = ChunkManager::new(dir.path().join("f.bin"), size).with_file_hash(hash);
        (cm, dir)
    }

    fn put(cm: &mut ChunkManager, peer: u64, offset: u64, data: &[u8]) -> bool {
        let Some(ticket) = cm.begin_write(peer, offset, data.len()).unwrap() else {
            return false;
        };
        pwrite_all(&ticket.file, offset, data).unwrap();
        cm.commit_write(peer, &ticket)
    }

    #[test]
    fn insert_range_counts_only_new_bytes() {
        let mut r = Vec::new();
        assert_eq!(insert_range(&mut r, 10, 20), 10);
        assert_eq!(insert_range(&mut r, 15, 25), 5);
        assert_eq!(insert_range(&mut r, 10, 25), 0);
        assert_eq!(insert_range(&mut r, 30, 40), 10);
        assert_eq!(insert_range(&mut r, 25, 30), 5);
        assert_eq!(r, vec![(10, 40)]);
    }

    #[tokio::test]
    async fn duplicate_bytes_do_not_advance_progress_or_complete_parts() {
        let data = vec![7u8; 400_000];
        let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
        cm.init_file().await.unwrap();
        let a = cm.assign_blocks(1, &[], 3);
        assert_eq!(
            a,
            vec![(0, 184_320), (184_320, 368_640), (368_640, 400_000)]
        );
        assert_eq!(cm.assign_blocks(2, &[], 3).len(), 3);

        assert!(put(&mut cm, 1, 0, &data[..100_000]));
        assert!(!put(&mut cm, 1, 0, &data[..100_000]));
        assert_eq!(cm.completed_length(), 100_000);
        assert!(!cm.is_complete());
    }

    #[tokio::test]
    async fn rejects_data_outside_the_peers_request() {
        let data = vec![1u8; 400_000];
        let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
        cm.init_file().await.unwrap();
        assert!(!put(&mut cm, 9, 0, &data[..10]));
        cm.assign_blocks(1, &[], 1);
        assert!(!put(&mut cm, 1, 184_320, &data[..10]));
        assert!(!put(&mut cm, 2, 0, &data[..10]));
        assert_eq!(cm.completed_length(), 0);
    }

    #[tokio::test]
    async fn part_completes_only_after_matching_hash() {
        let data: Vec<u8> = (0..400_000u32).map(|i| i as u8).collect();
        let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
        cm.init_file().await.unwrap();
        let ranges = cm.assign_blocks(1, &[], 3);
        for (s, e) in ranges {
            assert!(put(&mut cm, 1, s, &data[s as usize..e as usize]));
        }
        assert_eq!(cm.completed_length(), 400_000);
        assert!(!cm.is_complete());
        let jobs = cm.take_verify_jobs();
        assert_eq!(jobs.len(), 1);
        assert!(cm.take_verify_jobs().is_empty());
        let got = hash_part_from_disk(&jobs[0]).unwrap();
        assert_eq!(got, jobs[0].expected);
        cm.finish_verify(0, got == jobs[0].expected);
        assert!(cm.is_complete());
    }

    #[tokio::test]
    async fn corrupt_part_is_reset_and_refetched() {
        let data = vec![3u8; 100_000];
        let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
        cm.init_file().await.unwrap();
        let bad = vec![4u8; 100_000];
        assert_eq!(cm.assign_blocks(1, &[], 3).len(), 1);
        assert!(put(&mut cm, 1, 0, &bad));
        let jobs = cm.take_verify_jobs();
        let got = hash_part_from_disk(&jobs[0]).unwrap();
        cm.finish_verify(0, got == jobs[0].expected);
        assert!(!cm.is_complete());
        assert_eq!(cm.completed_length(), 0);
        assert_eq!(cm.assign_blocks(1, &[], 3), vec![(0, 100_000)]);
        assert!(put(&mut cm, 1, 0, &data));
        let jobs = cm.take_verify_jobs();
        let got = hash_part_from_disk(&jobs[0]).unwrap();
        cm.finish_verify(0, got == jobs[0].expected);
        assert!(cm.is_complete());
    }

    #[tokio::test]
    async fn sole_contributor_of_a_corrupt_part_is_struck_and_banned() {
        let data = vec![3u8; 100_000];
        let bad = vec![4u8; 100_000];
        let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
        cm.init_file().await.unwrap();
        for round in 0..MAX_PEER_STRIKES {
            assert!(!cm.is_banned(1), "banned before round {round}");
            cm.assign_blocks(1, &[], 3);
            assert!(put(&mut cm, 1, 0, &bad));
            let jobs = cm.take_verify_jobs();
            let got = hash_part_from_disk(&jobs[0]).unwrap();
            cm.finish_verify(0, got == jobs[0].expected);
        }
        assert!(cm.is_banned(1));
        assert!(!cm.is_banned(2));
    }

    #[tokio::test]
    async fn shared_corrupt_part_blames_nobody() {
        let size = ED2K_BLOCK_SIZE * 2;
        let good = vec![5u8; size as usize];
        let (mut cm, _dir) = manager(size, md4(&good));
        cm.init_file().await.unwrap();
        cm.assign_blocks(1, &[], 1);
        cm.assign_blocks(2, &[], 1);
        assert!(put(&mut cm, 1, 0, &vec![9u8; ED2K_BLOCK_SIZE as usize]));
        assert!(put(
            &mut cm,
            2,
            ED2K_BLOCK_SIZE,
            &good[ED2K_BLOCK_SIZE as usize..]
        ));
        let jobs = cm.take_verify_jobs();
        let got = hash_part_from_disk(&jobs[0]).unwrap();
        cm.finish_verify(0, got == jobs[0].expected);
        assert!(!cm.is_banned(1) && !cm.is_banned(2));
        assert_eq!(cm.strikes.len(), 0);
    }

    #[tokio::test]
    async fn a_failed_shared_part_is_retested_by_one_peer_at_a_time() {
        let block = ED2K_BLOCK_SIZE as usize;
        let good = vec![5u8; block * 2];
        let (mut cm, _dir) = manager(good.len() as u64, md4(&good));
        cm.init_file().await.unwrap();
        cm.assign_blocks(1, &[], 1);
        cm.assign_blocks(2, &[], 1);
        assert!(put(&mut cm, 1, 0, &vec![9u8; block]));
        assert!(put(&mut cm, 2, ED2K_BLOCK_SIZE, &good[block..]));
        assert_eq!(cm.take_verify_jobs().len(), 1);
        cm.finish_verify(0, false);
        assert!(!cm.is_banned(1) && !cm.is_banned(2));

        for _ in 0..MAX_PEER_STRIKES {
            assert_eq!(cm.assign_blocks(1, &[], 2).len(), 2);
            assert!(cm.assign_blocks(2, &[], 2).is_empty());
            assert!(put(&mut cm, 1, 0, &vec![9u8; block]));
            assert!(put(&mut cm, 1, ED2K_BLOCK_SIZE, &vec![9u8; block]));
            assert_eq!(cm.take_verify_jobs().len(), 1);
            cm.finish_verify(0, false);
        }
        assert!(cm.is_banned(1));
        assert!(!cm.is_banned(2));

        cm.release_peer(1);
        assert_eq!(cm.assign_blocks(2, &[], 2).len(), 2);
        assert!(put(&mut cm, 2, 0, &good[..block]));
        assert!(put(&mut cm, 2, ED2K_BLOCK_SIZE, &good[block..]));
        assert_eq!(cm.take_verify_jobs().len(), 1);
        cm.finish_verify(0, true);
        assert!(cm.retest_owner.is_empty());
        assert!(cm.is_complete());
    }

    #[tokio::test]
    async fn write_block_writes_outside_the_lock_and_rejects_unrequested() {
        let data = vec![8u8; 50_000];
        let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
        cm.init_file().await.unwrap();
        cm.assign_blocks(1, &[], 3);
        let chunks = Mutex::new(cm);
        assert!(write_block(&chunks, 1, 0, data.clone()).await.unwrap());
        assert!(!write_block(&chunks, 2, 0, data.clone()).await.unwrap());
        assert_eq!(chunks.lock().await.completed_length(), 50_000);
    }

    #[tokio::test]
    async fn overlapping_write_is_refused_while_one_is_in_flight() {
        let data = vec![8u8; 50_000];
        let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
        cm.init_file().await.unwrap();
        cm.assign_blocks(1, &[], 3);
        cm.assign_blocks(2, &[], 3);
        let first = cm.begin_write(1, 0, 1000).unwrap().unwrap();
        assert!(cm.begin_write(2, 500, 1000).unwrap().is_none());
        drop(first);
        assert!(cm.begin_write(2, 500, 1000).unwrap().is_some());
    }

    #[test]
    fn hashset_must_chain_to_file_hash() {
        let size = ED2K_CHUNK_SIZE + 10;
        let h = [[1u8; 16], [2u8; 16]];
        let root = md4(&h.concat());
        let (mut cm, _d) = manager(size, root);
        assert!(!cm.set_chunk_hashes(vec![[1u8; 16], [9u8; 16]]));
        assert!(!cm.set_chunk_hashes(vec![[1u8; 16]]));
        assert!(cm.set_chunk_hashes(h.to_vec()));
        assert_eq!(cm.expected_part_hash(1), Some([2u8; 16]));
    }

    #[test]
    fn peers_are_spread_across_blocks_and_released_blocks_return() {
        let (mut cm, _d) = manager(ED2K_CHUNK_SIZE * 2, [0; 16]);
        let a = cm.assign_blocks(1, &[], 3);
        let b = cm.assign_blocks(2, &[], 3);
        assert_eq!(a.len(), 3);
        assert_eq!(b.len(), 3);
        assert!(a.iter().all(|r| !b.contains(r)));
        assert!(cm.assign_blocks(1, &[], 3).is_empty());
        cm.release_peer(1);
        let c = cm.assign_blocks(3, &[], 3);
        assert_eq!(c, a);
    }

    #[tokio::test]
    async fn a_finished_block_is_replaced_while_the_others_are_still_coming() {
        let block = ED2K_BLOCK_SIZE as usize;
        let data = vec![6u8; block * 5];
        let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
        cm.init_file().await.unwrap();
        assert_eq!(cm.assign_blocks(1, &[], 3).len(), 3);
        assert!(put(&mut cm, 1, 0, &data[..block]));
        let fourth = (3 * ED2K_BLOCK_SIZE, 4 * ED2K_BLOCK_SIZE);
        assert_eq!(cm.assign_blocks(1, &[], 3), vec![fourth]);
        assert!(cm.assign_blocks(1, &[], 3).is_empty());
        assert!(put(&mut cm, 1, ED2K_BLOCK_SIZE, &data[block..2 * block]));
        assert_eq!(cm.assign_blocks(1, &[], 3).len(), 1);
    }

    #[tokio::test]
    async fn duplicates_wait_until_a_peer_has_delivered_its_own_blocks() {
        let block = ED2K_BLOCK_SIZE as usize;
        let data = vec![6u8; block * 6];
        let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
        cm.init_file().await.unwrap();
        assert_eq!(cm.assign_blocks(1, &[], 3).len(), 3);
        let others = cm.assign_blocks(2, &[], 3);
        assert_eq!(others.len(), 3);
        for i in 0..2 {
            let offset = i * block;
            assert!(put(
                &mut cm,
                1,
                offset as u64,
                &data[offset..offset + block]
            ));
            assert!(cm.assign_blocks(1, &[], 3).is_empty());
        }
        assert!(put(
            &mut cm,
            1,
            2 * ED2K_BLOCK_SIZE,
            &data[2 * block..3 * block]
        ));
        assert_eq!(cm.assign_blocks(1, &[], 3), others);
    }

    #[test]
    fn partial_sources_only_get_parts_they_have() {
        let (mut cm, _d) = manager(ED2K_CHUNK_SIZE * 2, [0; 16]);
        let r = cm.assign_blocks(1, &[false, true], 1);
        assert_eq!(r[0].0, ED2K_CHUNK_SIZE);
        assert!(cm.needs_any(&[false, true]));
        assert!(!cm.needs_any(&[false, false]));
    }

    #[test]
    fn ranges_past_4_gib_keep_full_offsets() {
        let size = 5 * 1024 * 1024 * 1024 + 123_456u64;
        let mut cm = ChunkManager::new(PathBuf::from("unused"), size);
        assert_eq!(cm.file_size(), size);
        let last = chunk_count(size) - 1;
        let (s, e) = cm.chunk_range(last);
        assert_eq!(e, size);
        assert!(s > u64::from(u32::MAX) && e - s <= ED2K_CHUNK_SIZE);
        let mut parts = vec![false; chunk_count(size) as usize];
        parts[last as usize] = true;
        let ranges = cm.assign_blocks(1, &parts, 3);
        assert_eq!(ranges.len(), 3);
        assert_eq!(ranges[0].0, s);
        assert!(ranges
            .iter()
            .all(|r| r.0 > u64::from(u32::MAX) && r.1 > r.0));
        assert!(ranges.windows(2).all(|w| w[0].1 == w[1].0));
    }

    #[test]
    fn hash_part_from_file_uses_positional_reads_and_reports_short_files() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.bin");
        let data: Vec<u8> = (0..1024u32).map(|i| (i % 251) as u8).collect();
        std::fs::write(&path, &data).unwrap();

        let file = std::fs::File::open(&path).unwrap();
        let mut buf = vec![0u8; 64];
        let got = hash_part_from_file(&file, 100, 700, &mut buf).unwrap();
        assert_eq!(got, md4(&data[100..700]));

        let err = hash_part_from_file(&file, 900, 1200, &mut buf).unwrap_err();
        assert_eq!(err.kind(), std::io::ErrorKind::UnexpectedEof);
    }
}
