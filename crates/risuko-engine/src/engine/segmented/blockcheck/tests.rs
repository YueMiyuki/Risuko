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
    assert_eq!(target.plan.lock().claim(1500, None, None), Some((0, 1024)));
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
        let mut plan = self.plan.lock();
        plan.claim(end - start, None, Some(start)).unwrap();
        plan.settle((start, end), end - start);
        drop(plan);
        self.completed.fetch_add(end - start, Ordering::Relaxed);
        self.checks.settled(sender, start, end);
    }

    fn done(&self) -> u64 {
        self.plan.lock().done().total()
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

    part.plan.lock().unsettle(0, 2048);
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
        let inner = part.checks.inner.lock();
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
