use super::{covers, Block, ChunkManager, PartStatus, BLOCKS_PER_CHUNK};
use crate::types::ED2K_BLOCK_SIZE;

const MAX_DUPLICATE_REQUESTERS: u16 = 2;

impl ChunkManager {
    fn part_block_range(&self, part: usize) -> std::ops::Range<usize> {
        let (start, end) = self.part_range(part);
        let blocks = (end - start).div_ceil(ED2K_BLOCK_SIZE) as usize;
        let first = part * BLOCKS_PER_CHUNK;
        first..first + blocks
    }

    pub(super) fn block_at(&self, idx: usize) -> Block {
        let part = idx / BLOCKS_PER_CHUNK;
        let (part_start, part_end) = self.part_range(part);
        let offset = (idx % BLOCKS_PER_CHUNK) as u64 * ED2K_BLOCK_SIZE;
        let start = (part_start + offset).min(part_end);
        let end = (start + ED2K_BLOCK_SIZE).min(part_end);
        Block { start, end, part }
    }

    fn requesters(&self, idx: usize) -> u16 {
        self.requested.get(&idx).copied().unwrap_or(0)
    }

    fn dec_req(&mut self, idx: usize) {
        if let Some(count) = self.requested.get_mut(&idx) {
            *count -= 1;
            if *count == 0 {
                self.requested.remove(&idx);
            }
        }
    }

    fn peer_has(peer_parts: &[bool], part: usize) -> bool {
        peer_parts.is_empty() || peer_parts.get(part).copied().unwrap_or(false)
    }

    pub fn needs_any(&self, peer_parts: &[bool]) -> bool {
        (0..self.status.len())
            .any(|i| self.status[i] == PartStatus::Missing && Self::peer_has(peer_parts, i))
    }

    pub fn awaits_verification(&self, peer_parts: &[bool]) -> bool {
        (0..self.status.len())
            .any(|i| self.status[i] == PartStatus::Verifying && Self::peer_has(peer_parts, i))
    }

    fn block_done(&self, idx: usize) -> bool {
        let b = self.block_at(idx);
        covers(&self.covered[b.part], b.start, b.end)
    }

    fn part_started(&self, part: usize) -> bool {
        self.part_bytes[part] > 0
            || self
                .requested
                .range(self.part_block_range(part))
                .next()
                .is_some()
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
        let parts = self.status.len();
        'fresh: for pass in 0..2 {
            for part in 0..parts {
                if self.status[part] != PartStatus::Missing
                    || !Self::peer_has(peer_parts, part)
                    || self.part_started(part) != (pass == 0)
                    || self.owned_by_another(part, peer)
                {
                    continue;
                }
                for i in self.part_block_range(part) {
                    if self.requesters(i) == 0 && !self.block_done(i) {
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
                if self.status[part] != PartStatus::Missing
                    || !Self::peer_has(peer_parts, part)
                    || self.retest_owner.contains_key(&part)
                {
                    continue;
                }
                for i in self.part_block_range(part) {
                    let count = self.requesters(i);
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
            let count = self.requested.entry(i).or_insert(0);
            *count = count.saturating_add(1);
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
            if self.status[part] == PartStatus::Missing {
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

    pub(super) fn reset_part(&mut self, part: usize) {
        self.completed_length = self.completed_length.saturating_sub(self.part_bytes[part]);
        self.part_bytes[part] = 0;
        self.covered[part].clear();
        self.status[part] = PartStatus::Missing;
        let range = self.part_block_range(part);
        for held in self.peer_blocks.values_mut() {
            held.retain(|&i| !range.contains(&i));
        }
        for i in range {
            self.requested.remove(&i);
        }
    }
}
