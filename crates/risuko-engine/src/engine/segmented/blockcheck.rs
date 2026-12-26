use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use risuko_util::sync::Mutex;

use super::{read_chunks, Plan};
use crate::engine::adc::proto::{tiger, TigerTree, HASH_LEN};

pub(crate) const MAX_TREE_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Leaves {
    pub block: u64,
    pub hashes: Vec<[u8; HASH_LEN]>,
}

impl Leaves {
    pub fn range(&self, index: usize, size: u64) -> (u64, u64) {
        let start = index as u64 * self.block;
        (start, size.min(start + self.block))
    }
}

fn root_of(hashes: &[[u8; HASH_LEN]]) -> [u8; HASH_LEN] {
    let mut level = hashes.to_vec();
    while level.len() > 1 {
        level = level
            .chunks(2)
            .map(|pair| match pair {
                [left, right] => {
                    let mut joined = Vec::with_capacity(1 + 2 * HASH_LEN);
                    joined.push(1u8);
                    joined.extend_from_slice(left);
                    joined.extend_from_slice(right);
                    tiger(&joined)
                }
                _ => pair[0],
            })
            .collect();
    }
    level[0]
}

pub(crate) fn parse_leaves(bytes: &[u8], size: u64, root: &[u8; HASH_LEN]) -> Option<Leaves> {
    let (hashes, rest) = bytes.as_chunks::<HASH_LEN>();
    if hashes.is_empty() || !rest.is_empty() {
        return None;
    }
    let hashes = hashes.to_vec();
    if root_of(&hashes) != *root {
        return None;
    }
    let count = hashes.len() as u64;
    let block = (0..40)
        .map(|shift| 1024u64 << shift)
        .find(|block| size.div_ceil(*block).max(1) == count)?;
    Some(Leaves { block, hashes })
}

fn nodes_above(mut leaves: u64) -> u64 {
    let mut total = leaves;
    while leaves > 1 {
        leaves = leaves.div_ceil(2);
        total += leaves;
    }
    total
}

fn leaves_from_tree(tree: &[u8], size: u64, root: &[u8; HASH_LEN]) -> Option<Leaves> {
    if tree.is_empty() || !tree.len().is_multiple_of(HASH_LEN) {
        return None;
    }
    let nodes = (tree.len() / HASH_LEN) as u64;
    (0..40)
        .map(|shift| size.div_ceil(1024u64 << shift).max(1))
        .filter(|leaves| nodes_above(*leaves) == nodes)
        .find_map(|leaves| {
            let bottom = &tree[tree.len() - leaves as usize * HASH_LEN..];
            parse_leaves(bottom, size, root)
        })
}

fn tree_from_dime(body: &[u8]) -> Vec<&[u8]> {
    let mut records = Vec::new();
    let mut rest = body;
    while rest.len() >= 12 && rest[0] >> 3 == 1 {
        let field = |at: usize| u16::from_be_bytes([rest[at], rest[at + 1]]) as usize;
        let padded = |len: usize| len.div_ceil(4) * 4;
        let data_len = u32::from_be_bytes([rest[8], rest[9], rest[10], rest[11]]) as usize;
        let data_at = 12 + padded(field(2)) + padded(field(4)) + padded(field(6));
        let data_end = data_at.saturating_add(data_len);
        let Some(data) = rest.get(data_at..data_end) else {
            break;
        };
        records.push(data);
        let last = rest[0] & 0x02 != 0;
        let next = data_at.saturating_add(padded(data_len));
        if last || next >= rest.len() {
            break;
        }
        rest = &rest[next..];
    }
    records
}

pub(crate) fn leaves_from_reply(body: &[u8], size: u64, root: &[u8; HASH_LEN]) -> Option<Leaves> {
    leaves_from_tree(body, size, root).or_else(|| {
        tree_from_dime(body)
            .into_iter()
            .find_map(|record| leaves_from_tree(record, size, root))
    })
}

const UNKNOWN_SENDER: u32 = u32::MAX;
const MAX_STRIKES: u32 = 3;

struct Tree {
    leaves: Leaves,
    verified: Vec<bool>,
    checking: Vec<bool>,
    senders: Vec<Vec<u32>>,
    epoch: u64,
}

#[derive(Default)]
struct Inner {
    tree: Option<Tree>,
    strikes: HashMap<u32, u32>,
}

pub(crate) struct PartFile<'a> {
    pub plan: &'a Mutex<Plan>,
    pub part_path: &'a Path,
    pub size: u64,
    pub completed: &'a AtomicU64,
}

#[derive(Default)]
pub(crate) struct BlockChecks {
    inner: Mutex<Inner>,
}

impl BlockChecks {
    pub fn known(&self) -> bool {
        self.inner.lock().tree.is_some()
    }

    pub fn all_verified(&self) -> bool {
        self.inner
            .lock()
            .tree
            .as_ref()
            .is_some_and(|tree| tree.verified.iter().all(|verified| *verified))
    }

    pub fn banned(&self, sender: u32) -> bool {
        self.inner
            .lock()
            .strikes
            .get(&sender)
            .is_some_and(|strikes| *strikes >= MAX_STRIKES)
    }

    pub fn offer(&self, leaves: Leaves, target: &PartFile<'_>) -> Option<u64> {
        let mut inner = self.inner.lock();
        if inner.tree.is_some() {
            return None;
        }
        let (block, count) = (leaves.block, leaves.hashes.len());
        // bytes that were already there cannot be pinned on whoever completes their block
        let senders = {
            let mut plan = target.plan.lock();
            plan.set_grain(block);
            (0..count)
                .map(|index| {
                    let (start, end) = leaves.range(index, target.size);
                    match plan.done().overlaps(start, end) {
                        true => vec![UNKNOWN_SENDER],
                        false => Vec::new(),
                    }
                })
                .collect()
        };
        inner.tree = Some(Tree {
            leaves,
            verified: vec![false; count],
            checking: vec![false; count],
            senders,
            epoch: 0,
        });
        Some(block)
    }

    pub fn settled(&self, sender: u32, start: u64, end: u64) {
        if start >= end {
            return;
        }
        let mut inner = self.inner.lock();
        let Some(tree) = inner.tree.as_mut() else {
            return;
        };
        let first = (start / tree.leaves.block) as usize;
        let last = ((end - 1) / tree.leaves.block) as usize;
        for senders in tree.senders.iter_mut().take(last + 1).skip(first) {
            if !senders.contains(&sender) {
                senders.push(sender);
            }
        }
    }

    pub fn forget(&self) {
        let mut inner = self.inner.lock();
        if let Some(tree) = inner.tree.as_mut() {
            tree.verified.fill(false);
            tree.checking.fill(false);
            tree.senders.iter_mut().for_each(Vec::clear);
            tree.epoch += 1;
        }
    }

    pub async fn verify(
        &self,
        target: &PartFile<'_>,
        cancel: &tokio_util::sync::CancellationToken,
    ) -> Result<(), String> {
        self.verify_with_hook(target, cancel, |_| {}).await
    }

    async fn verify_with_hook(
        &self,
        target: &PartFile<'_>,
        cancel: &tokio_util::sync::CancellationToken,
        mut after_block: impl FnMut(usize),
    ) -> Result<(), String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let (epoch, jobs) = {
            let mut inner = self.inner.lock();
            let Some(tree) = inner.tree.as_mut() else {
                return Ok(());
            };
            let plan = target.plan.lock();
            let mut jobs = Vec::new();
            for index in 0..tree.verified.len() {
                if tree.verified[index] || tree.checking[index] {
                    continue;
                }
                let (start, end) = tree.leaves.range(index, target.size);
                if plan.done().covers(start, end) {
                    tree.checking[index] = true;
                    jobs.push((index, start, end));
                }
            }
            (tree.epoch, jobs)
        };
        let mut file: Option<std::sync::Arc<std::fs::File>> = None;
        let mut jobs = jobs.into_iter();
        while let Some((index, start, end)) = jobs.next() {
            let hashed = if cancel.is_cancelled() {
                Err("cancelled".into())
            } else {
                hash_range(target.part_path, &mut file, start, end, cancel).await
            };
            let mut inner = self.inner.lock();
            let Inner { tree, strikes } = &mut *inner;
            let tree = tree.as_mut().expect("the tree is never taken away");
            if tree.epoch != epoch {
                return Ok(());
            }
            tree.checking[index] = false;
            let hashed = match hashed {
                Ok(hashed) => hashed,
                Err(error) => {
                    for (index, _, _) in jobs {
                        tree.checking[index] = false;
                    }
                    return Err(error);
                }
            };
            let senders = std::mem::take(&mut tree.senders[index]);
            if hashed == tree.leaves.hashes[index] {
                tree.verified[index] = true;
            } else {
                let alone = senders.len() == 1;
                for sender in senders {
                    if sender != UNKNOWN_SENDER {
                        let strikes = strikes.entry(sender).or_default();
                        *strikes = if alone { MAX_STRIKES } else { *strikes + 1 };
                    }
                }
                target.plan.lock().unsettle(start, end);
                target.completed.fetch_sub(end - start, Ordering::Relaxed);
            }
            drop(inner);
            after_block(index);
        }
        Ok(())
    }
}

struct CancelOnDrop(tokio_util::sync::CancellationToken);

impl Drop for CancelOnDrop {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

async fn hash_range(
    path: &Path,
    file: &mut Option<std::sync::Arc<std::fs::File>>,
    start: u64,
    end: u64,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<[u8; HASH_LEN], String> {
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    let child_cancel = cancel.child_token();
    let _cancel_on_drop = CancelOnDrop(child_cancel.clone());
    let opened = match file.as_ref() {
        Some(f) => std::sync::Arc::clone(f),
        None => {
            let open_path = path.to_path_buf();
            let open_cancel = child_cancel.clone();
            let f = tokio::task::spawn_blocking(move || {
                if open_cancel.is_cancelled() {
                    return Err("cancelled".into());
                }
                std::fs::File::open(&open_path).map_err(|error| error.to_string())
            })
            .await
            .map_err(|error| error.to_string())??;
            let arc = std::sync::Arc::new(f);
            *file = Some(std::sync::Arc::clone(&arc));
            arc
        }
    };
    tokio::task::spawn_blocking(move || {
        use std::io::Seek;
        let mut handle = &*opened;
        handle
            .seek(std::io::SeekFrom::Start(start))
            .map_err(|error| error.to_string())?;
        let mut tree = TigerTree::new();
        let read = read_chunks(handle, end - start, &child_cancel, |bytes| {
            tree.update(bytes)
        })?;
        if read < end - start {
            return Err("the partial file is shorter than expected".into());
        }
        Ok(tree.finalize())
    })
    .await
    .map_err(|error| error.to_string())?
}

pub(crate) async fn whole_file_root(
    path: &Path,
    cancel: &tokio_util::sync::CancellationToken,
) -> Result<[u8; HASH_LEN], String> {
    let path = path.to_path_buf();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&path).map_err(|error| error.to_string())?;
        let mut tree = TigerTree::new();
        read_chunks(file, u64::MAX, &cancel, |bytes| tree.update(bytes))?;
        Ok(tree.finalize())
    })
    .await
    .map_err(|error| error.to_string())?
}

#[cfg(test)]
pub(crate) fn block_hash(data: &[u8]) -> [u8; HASH_LEN] {
    let mut tree = TigerTree::new();
    tree.update(data);
    tree.finalize()
}

#[cfg(test)]
pub(crate) fn dime_of(tree: &[u8]) -> Vec<u8> {
    let record = |first: bool, last: bool, kind: &[u8], data: &[u8]| {
        let flags = (1 << 3) | (u8::from(first) << 2) | (u8::from(last) << 1);
        let mut out = vec![flags, 0x10, 0, 0, 0, 0];
        out.extend_from_slice(&(kind.len() as u16).to_be_bytes());
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        for part in [kind, data] {
            out.extend_from_slice(part);
            out.resize(out.len().div_ceil(4) * 4, 0);
        }
        out
    };
    let mut body = record(true, false, b"text/xml", b"<hashtree/>");
    body.extend(record(false, true, b"application/tree", tree));
    body
}

#[cfg(test)]
pub(crate) fn tree_of(data: &[u8], block: usize) -> Vec<u8> {
    let mut levels = vec![data.chunks(block).map(block_hash).collect::<Vec<_>>()];
    while levels.last().is_some_and(|level| level.len() > 1) {
        let below = levels.last().expect("non-empty");
        let above = below
            .chunks(2)
            .map(|pair| match pair {
                [left, right] => {
                    let mut joined = vec![1u8];
                    joined.extend_from_slice(left);
                    joined.extend_from_slice(right);
                    tiger(&joined)
                }
                _ => pair[0],
            })
            .collect();
        levels.push(above);
    }
    levels.iter().rev().flatten().flatten().copied().collect()
}

#[cfg(test)]
mod tests;
