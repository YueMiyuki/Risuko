use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use super::adc::proto::{tiger, TigerTree, HASH_LEN};
use super::gnutella::swarm::Plan;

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

impl PartFile<'_> {
    fn plan(&self) -> MutexGuard<'_, Plan> {
        self.plan
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

#[derive(Default)]
pub(crate) struct BlockChecks {
    inner: Mutex<Inner>,
}

impl BlockChecks {
    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    pub fn known(&self) -> bool {
        self.inner().tree.is_some()
    }

    pub fn all_verified(&self) -> bool {
        self.inner()
            .tree
            .as_ref()
            .is_some_and(|tree| tree.verified.iter().all(|verified| *verified))
    }

    pub fn banned(&self, sender: u32) -> bool {
        self.inner()
            .strikes
            .get(&sender)
            .is_some_and(|strikes| *strikes >= MAX_STRIKES)
    }

    pub fn offer(&self, leaves: Leaves, target: &PartFile<'_>) -> Option<u64> {
        let mut inner = self.inner();
        if inner.tree.is_some() {
            return None;
        }
        let (block, count) = (leaves.block, leaves.hashes.len());
        // bytes that were already there cannot be pinned on whoever completes their block
        let senders = {
            let mut plan = target.plan();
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
        let mut inner = self.inner();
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
        let mut inner = self.inner();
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
            let mut inner = self.inner();
            let Some(tree) = inner.tree.as_mut() else {
                return Ok(());
            };
            let plan = target.plan();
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
            let mut inner = self.inner();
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
                target.plan().unsettle(start, end);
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
        use std::io::{Read, Seek};
        if child_cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let mut handle = &*opened;
        handle
            .seek(std::io::SeekFrom::Start(start))
            .map_err(|error| error.to_string())?;
        let mut tree = TigerTree::new();
        let mut buf = vec![0u8; 1024 * 1024];
        let mut left = end - start;
        while left > 0 {
            if child_cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            let take = buf.len().min(left as usize);
            let n = handle
                .read(&mut buf[..take])
                .map_err(|error| error.to_string())?;
            if n == 0 {
                return Err("the partial file is shorter than expected".into());
            }
            tree.update(&buf[..n]);
            left -= n as u64;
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
        use std::io::Read;
        let mut file = std::fs::File::open(&path).map_err(|error| error.to_string())?;
        let mut tree = TigerTree::new();
        let mut buf = vec![0u8; 1024 * 1024];
        loop {
            if cancel.is_cancelled() {
                return Err("cancelled".into());
            }
            let n = file.read(&mut buf).map_err(|error| error.to_string())?;
            if n == 0 {
                return Ok(tree.finalize());
            }
            tree.update(&buf[..n]);
        }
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
mod tests {
    use super::*;

    fn sample(len: usize) -> Vec<u8> {
        (0..len).map(|i| (i * 13 + 5) as u8).collect()
    }

    fn leaves_of(data: &[u8], block: usize) -> Vec<u8> {
        data.chunks(block).flat_map(block_hash).collect()
    }

    #[test]
    fn leaves_are_accepted_only_when_they_hash_up_to_the_file_root() {
        let data = sample(5000);
        let root = block_hash(&data);
        for block in [1024usize, 2048, 4096] {
            let leaves = parse_leaves(&leaves_of(&data, block), 5000, &root).unwrap();
            assert_eq!(leaves.block, block as u64);
            assert_eq!(leaves.hashes.len(), 5000usize.div_ceil(block));
        }
        let whole = parse_leaves(&root, 5000, &root).unwrap();
        assert_eq!((whole.block, whole.hashes.len()), (8192, 1));
        assert_eq!(whole.range(0, 5000), (0, 5000));

        let mut forged = leaves_of(&data, 1024);
        forged[30] ^= 1;
        assert_eq!(parse_leaves(&forged, 5000, &root), None);
        assert_eq!(
            parse_leaves(&leaves_of(&data, 1024)[..47], 5000, &root),
            None
        );
        assert_eq!(parse_leaves(&[], 5000, &root), None);
        assert_eq!(parse_leaves(&leaves_of(&data, 1024), 100_000, &root), None);
    }

    #[test]
    fn an_accepted_tree_lines_claims_up_with_its_blocks() {
        let data = sample(5000);
        let leaves = parse_leaves(&leaves_of(&data, 1024), 5000, &block_hash(&data)).unwrap();
        let plan = Mutex::new(Plan::new(5000, Default::default()));
        let completed = AtomicU64::new(0);
        let target = PartFile {
            plan: &plan,
            part_path: Path::new("unused"),
            size: 5000,
            completed: &completed,
        };
        BlockChecks::default().offer(leaves, &target).unwrap();
        assert_eq!(target.plan().claim(1500, None, None), Some((0, 1024)));
    }

    #[test]
    fn block_ranges_end_at_the_file_size() {
        let leaves = Leaves {
            block: 1024,
            hashes: vec![[0u8; HASH_LEN]; 5],
        };
        assert_eq!(leaves.range(0, 5000), (0, 1024));
        assert_eq!(leaves.range(4, 5000), (4096, 5000));
    }

    #[test]
    fn an_empty_file_has_one_leaf_that_is_its_root() {
        let root = block_hash(b"");
        let leaves = parse_leaves(&root, 0, &root).unwrap();
        assert_eq!(leaves.hashes.len(), 1);
    }

    #[test]
    fn a_breadth_first_tree_yields_its_bottom_level() {
        let data = sample(5000);
        let root = block_hash(&data);
        for block in [1024usize, 2048, 4096, 8192] {
            let tree = tree_of(&data, block);
            let leaves = leaves_from_tree(&tree, 5000, &root).unwrap();
            assert_eq!(leaves.block, block as u64, "{block}");
            assert_eq!(leaves.hashes.len(), 5000usize.div_ceil(block));
        }
        let mut forged = tree_of(&data, 1024);
        let last = forged.len() - 1;
        forged[last] ^= 1;
        assert_eq!(leaves_from_tree(&forged, 5000, &root), None);
        assert_eq!(
            leaves_from_tree(&tree_of(&data, 1024)[24..], 5000, &root),
            None
        );
        assert_eq!(leaves_from_tree(&[], 5000, &root), None);
        assert_eq!(nodes_above(5), 5 + 3 + 2 + 1);
    }

    #[test]
    fn a_tree_wrapped_in_dime_records_is_found() {
        let body = dime_of(&[7u8; 48]);
        let records = tree_from_dime(&body);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0], b"<hashtree/>");
        assert_eq!(records[1], [7u8; 48]);
        assert!(tree_from_dime(&[7u8; 48]).is_empty());
        assert!(tree_from_dime(&body[..20]).is_empty());

        let data = sample(5000);
        let root = block_hash(&data);
        let tree = tree_of(&data, 1024);
        for reply in [tree.clone(), dime_of(&tree)] {
            assert_eq!(leaves_from_reply(&reply, 5000, &root).unwrap().block, 1024);
        }
        assert_eq!(leaves_from_reply(&dime_of(&tree[24..]), 5000, &root), None);
    }

    struct Partial {
        _dir: tempfile::TempDir,
        path: std::path::PathBuf,
        plan: Mutex<Plan>,
        completed: AtomicU64,
        checks: BlockChecks,
        data: Vec<u8>,
    }

    impl Partial {
        fn new(len: usize) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let path = dir.path().join("f.part");
            let data = sample(len);
            std::fs::write(&path, &data).unwrap();
            Self {
                _dir: dir,
                path,
                plan: Mutex::new(Plan::new(len as u64, Default::default())),
                completed: AtomicU64::new(0),
                checks: BlockChecks::default(),
                data,
            }
        }

        fn target(&self) -> PartFile<'_> {
            PartFile {
                plan: &self.plan,
                part_path: &self.path,
                size: self.data.len() as u64,
                completed: &self.completed,
            }
        }

        fn learn(&self) {
            let root = block_hash(&self.data);
            let leaves = parse_leaves(&leaves_of(&self.data, 1024), self.data.len() as u64, &root);
            assert_eq!(
                self.checks.offer(leaves.unwrap(), &self.target()),
                Some(1024)
            );
        }

        fn arrive(&self, sender: u32, start: u64, end: u64, good: bool) {
            use std::io::{Seek, SeekFrom, Write};
            let mut bytes = self.data[start as usize..end as usize].to_vec();
            if !good {
                bytes.iter_mut().for_each(|byte| *byte ^= 0xff);
            }
            let mut file = std::fs::OpenOptions::new()
                .write(true)
                .open(&self.path)
                .unwrap();
            file.seek(SeekFrom::Start(start)).unwrap();
            file.write_all(&bytes).unwrap();
            drop(file);
            let mut plan = self.plan.lock().unwrap();
            plan.claim(end - start, None, Some(start)).unwrap();
            plan.settle((start, end), end - start);
            drop(plan);
            self.completed.fetch_add(end - start, Ordering::Relaxed);
            self.checks.settled(sender, start, end);
        }

        fn done(&self) -> u64 {
            self.plan.lock().unwrap().done().total()
        }
    }

    #[tokio::test]
    async fn the_only_sender_of_a_bad_block_is_banned_at_once() {
        let cancel = tokio_util::sync::CancellationToken::new();
        let part = Partial::new(4096);
        part.learn();
        part.arrive(1, 0, 2048, true);
        part.arrive(2, 2048, 4096, false);
        part.checks.verify(&part.target(), &cancel).await.unwrap();
        assert!(part.checks.banned(2) && !part.checks.banned(1));
        assert_eq!(part.done(), 2048);
        assert_eq!(part.completed.load(Ordering::Relaxed), 2048);
        assert!(!part.checks.all_verified());

        part.arrive(1, 2048, 4096, true);
        part.checks.verify(&part.target(), &cancel).await.unwrap();
        assert!(part.checks.all_verified() && !part.checks.banned(1));
    }

    #[tokio::test]
    async fn senders_who_share_a_bad_block_are_banned_after_three_of_them() {
        let cancel = tokio_util::sync::CancellationToken::new();
        let part = Partial::new(4096);
        part.learn();
        for round in 1..=3u32 {
            part.arrive(1, 0, 512, true);
            part.arrive(2, 512, 1024, false);
            part.checks.verify(&part.target(), &cancel).await.unwrap();
            assert_eq!(part.done(), 0, "round {round}");
            assert_eq!(part.checks.banned(1), round == 3, "round {round}");
            assert_eq!(part.checks.banned(2), round == 3, "round {round}");
        }
    }

    #[tokio::test]
    async fn bytes_from_before_the_tree_was_known_are_pinned_on_nobody() {
        let cancel = tokio_util::sync::CancellationToken::new();
        let part = Partial::new(4096);
        part.arrive(1, 0, 512, false);
        part.learn();
        part.arrive(2, 512, 1024, true);
        part.checks.verify(&part.target(), &cancel).await.unwrap();
        assert_eq!(part.done(), 0);
        assert!(!part.checks.banned(1) && !part.checks.banned(2));

        part.arrive(2, 0, 1024, false);
        part.checks.verify(&part.target(), &cancel).await.unwrap();
        assert!(part.checks.banned(2));
    }

    #[tokio::test]
    async fn forgetting_makes_every_block_be_checked_again() {
        let cancel = tokio_util::sync::CancellationToken::new();
        let part = Partial::new(2048);
        part.learn();
        part.arrive(1, 0, 2048, true);
        part.checks.verify(&part.target(), &cancel).await.unwrap();
        assert!(part.checks.all_verified());

        part.plan.lock().unwrap().unsettle(0, 2048);
        part.checks.forget();
        assert!(!part.checks.all_verified());
        part.arrive(3, 0, 2048, false);
        part.checks.verify(&part.target(), &cancel).await.unwrap();
        assert!(part.checks.banned(3));
        assert_eq!(part.done(), 0);
    }

    #[tokio::test]
    async fn cancelled_verify_stops_and_allows_later_verification() {
        let part = Partial::new(4096);
        part.learn();
        part.arrive(1, 0, 4096, true);

        let cancel = tokio_util::sync::CancellationToken::new();
        let err = part
            .checks
            .verify_with_hook(&part.target(), &cancel, |index| {
                if index == 0 {
                    cancel.cancel();
                }
            })
            .await
            .unwrap_err();
        assert_eq!(err, "cancelled");
        assert!(!part.checks.all_verified());
        {
            let inner = part.checks.inner();
            let tree = inner.tree.as_ref().unwrap();
            assert_eq!(tree.verified, vec![true, false, false, false]);
            assert_eq!(tree.checking, vec![false, false, false, false]);
        }

        let mut file = None;
        let hash_err = hash_range(&part.path, &mut file, 0, 4096, &cancel)
            .await
            .unwrap_err();
        assert_eq!(hash_err, "cancelled");

        let fresh = tokio_util::sync::CancellationToken::new();
        let mut resumed_blocks = Vec::new();
        part.checks
            .verify_with_hook(&part.target(), &fresh, |index| resumed_blocks.push(index))
            .await
            .unwrap();
        assert_eq!(resumed_blocks, vec![1, 2, 3]);
        assert!(part.checks.all_verified());
    }
}
