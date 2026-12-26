use risuko_util::pwrite_all;

use super::*;
use crate::md4::md4;

fn hash_part(cm: &ChunkManager, job: &VerifyJob) -> [u8; 16] {
    let file = std::fs::File::open(&cm.file_path).unwrap();
    crate::hash::hash_range(&file, job.start, job.end, &Default::default()).unwrap()
}

fn manager(size: u64, hash: [u8; 16]) -> (ChunkManager, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f.bin");
    let cm = ChunkManager::new(path, size, hash, PartMap::new(size));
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
fn duplicate_bytes_do_not_advance_progress_or_complete_parts() {
    let data = vec![7u8; 400_000];
    let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
    cm.init_file().unwrap();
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

#[test]
fn rejects_data_outside_the_peers_request() {
    let data = vec![1u8; 400_000];
    let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
    cm.init_file().unwrap();
    assert!(!put(&mut cm, 9, 0, &data[..10]));
    cm.assign_blocks(1, &[], 1);
    assert!(!put(&mut cm, 1, 184_320, &data[..10]));
    assert!(!put(&mut cm, 2, 0, &data[..10]));
    assert_eq!(cm.completed_length(), 0);
}

#[test]
fn part_completes_only_after_matching_hash() {
    let data: Vec<u8> = (0..400_000u32).map(|i| i as u8).collect();
    let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
    cm.init_file().unwrap();
    let ranges = cm.assign_blocks(1, &[], 3);
    for (s, e) in ranges {
        assert!(put(&mut cm, 1, s, &data[s as usize..e as usize]));
    }
    assert_eq!(cm.completed_length(), 400_000);
    assert!(!cm.is_complete());
    let jobs = cm.take_verify_jobs();
    assert_eq!(jobs.len(), 1);
    assert!(cm.take_verify_jobs().is_empty());
    let got = hash_part(&cm, &jobs[0]);
    assert_eq!(got, jobs[0].expected);
    cm.finish_verify(0, got == jobs[0].expected);
    assert!(cm.is_complete());
}

#[test]
fn corrupt_part_is_reset_and_refetched() {
    let data = vec![3u8; 100_000];
    let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
    cm.init_file().unwrap();
    let bad = vec![4u8; 100_000];
    assert_eq!(cm.assign_blocks(1, &[], 3).len(), 1);
    assert!(put(&mut cm, 1, 0, &bad));
    let jobs = cm.take_verify_jobs();
    let got = hash_part(&cm, &jobs[0]);
    cm.finish_verify(0, got == jobs[0].expected);
    assert!(!cm.is_complete());
    assert_eq!(cm.completed_length(), 0);
    assert_eq!(cm.assign_blocks(1, &[], 3), vec![(0, 100_000)]);
    assert!(put(&mut cm, 1, 0, &data));
    let jobs = cm.take_verify_jobs();
    let got = hash_part(&cm, &jobs[0]);
    cm.finish_verify(0, got == jobs[0].expected);
    assert!(cm.is_complete());
}

#[test]
fn sole_contributor_of_a_corrupt_part_is_struck_and_banned() {
    let data = vec![3u8; 100_000];
    let bad = vec![4u8; 100_000];
    let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
    cm.init_file().unwrap();
    for round in 0..MAX_PEER_STRIKES {
        assert!(!cm.is_banned(1), "banned before round {round}");
        cm.assign_blocks(1, &[], 3);
        assert!(put(&mut cm, 1, 0, &bad));
        let jobs = cm.take_verify_jobs();
        let got = hash_part(&cm, &jobs[0]);
        cm.finish_verify(0, got == jobs[0].expected);
    }
    assert!(cm.is_banned(1));
    assert!(!cm.is_banned(2));
}

#[test]
fn shared_corrupt_part_blames_nobody() {
    let size = ED2K_BLOCK_SIZE * 2;
    let good = vec![5u8; size as usize];
    let (mut cm, _dir) = manager(size, md4(&good));
    cm.init_file().unwrap();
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
    let got = hash_part(&cm, &jobs[0]);
    cm.finish_verify(0, got == jobs[0].expected);
    assert!(!cm.is_banned(1) && !cm.is_banned(2));
    assert_eq!(cm.strikes.len(), 0);
}

#[test]
fn a_failed_shared_part_is_retested_by_one_peer_at_a_time() {
    let block = ED2K_BLOCK_SIZE as usize;
    let good = vec![5u8; block * 2];
    let (mut cm, _dir) = manager(good.len() as u64, md4(&good));
    cm.init_file().unwrap();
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

#[test]
fn overlapping_write_is_refused_while_one_is_in_flight() {
    let data = vec![8u8; 50_000];
    let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
    cm.init_file().unwrap();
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
    assert!(!cm.set_hashset(&[[1u8; 16], [9u8; 16]]));
    assert!(!cm.set_hashset(&[[1u8; 16]]));
    assert!(cm.set_hashset(&h));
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

#[test]
fn a_finished_block_is_replaced_while_the_others_are_still_coming() {
    let block = ED2K_BLOCK_SIZE as usize;
    let data = vec![6u8; block * 5];
    let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
    cm.init_file().unwrap();
    assert_eq!(cm.assign_blocks(1, &[], 3).len(), 3);
    assert!(put(&mut cm, 1, 0, &data[..block]));
    let fourth = (3 * ED2K_BLOCK_SIZE, 4 * ED2K_BLOCK_SIZE);
    assert_eq!(cm.assign_blocks(1, &[], 3), vec![fourth]);
    assert!(cm.assign_blocks(1, &[], 3).is_empty());
    assert!(put(&mut cm, 1, ED2K_BLOCK_SIZE, &data[block..2 * block]));
    assert_eq!(cm.assign_blocks(1, &[], 3).len(), 1);
}

#[test]
fn duplicates_wait_until_a_peer_has_delivered_its_own_blocks() {
    let block = ED2K_BLOCK_SIZE as usize;
    let data = vec![6u8; block * 6];
    let (mut cm, _dir) = manager(data.len() as u64, md4(&data));
    cm.init_file().unwrap();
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
    let mut cm = ChunkManager::new(PathBuf::from("unused"), size, [0; 16], PartMap::new(size));
    assert_eq!(cm.file_size(), size);
    let last = chunk_count(size) - 1;
    let (s, e) = cm.part_range(last as usize);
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

mod store {
    use std::path::Path;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Arc;

    use tokio_util::sync::CancellationToken;

    use super::super::{ChunkManager, Store};
    use crate::md4::md4;
    use crate::partial::{self, Met};
    use crate::share::PartMap;
    use crate::types::{Ed2kFileLink, ED2K_CHUNK_SIZE};

    fn two_parts() -> (Vec<u8>, Vec<[u8; 16]>, [u8; 16]) {
        let size = ED2K_CHUNK_SIZE as usize + 1000;
        let data: Vec<u8> = (0..size).map(|i| (i % 251) as u8).collect();
        let hashes: Vec<[u8; 16]> = data.chunks(ED2K_CHUNK_SIZE as usize).map(md4).collect();
        let file_hash = md4(&hashes.concat());
        (data, hashes, file_hash)
    }

    fn open(dir: &Path, size: usize, file_hash: [u8; 16]) -> (Store, Arc<AtomicU64>) {
        let target = dir.join("f.bin");
        let size = size as u64;
        let parts = PartMap::new(size);
        let mut chunks = ChunkManager::new(partial::part_path(&target), size, file_hash, parts);
        chunks.init_file().unwrap();
        let completed = Arc::new(AtomicU64::new(SHOWN_BEFORE));
        let met_path = partial::met_path(&target);
        let store = Store::new(
            chunks,
            met_path,
            completed.clone(),
            CancellationToken::new(),
        );
        (store, completed)
    }

    const SHOWN_BEFORE: u64 = 123;

    async fn resumed(data: &[u8], file_hash: [u8; 16], met: &Met) -> u64 {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(partial::part_path(&dir.path().join("f.bin")), data).unwrap();
        let (store, completed) = open(dir.path(), data.len(), file_hash);
        assert_eq!(completed.load(Ordering::Relaxed), SHOWN_BEFORE);
        store.restore(Some(met)).await.unwrap();
        completed.load(Ordering::Relaxed)
    }

    #[tokio::test]
    async fn resume_rehashes_what_the_record_lists_as_verified() {
        let (mut data, hashes, file_hash) = two_parts();
        let size = data.len() as u64;
        let met = |verified| Met::new(file_hash, size, Some(&hashes), verified);
        assert_eq!(
            resumed(&data, file_hash, &met(vec![0])).await,
            ED2K_CHUNK_SIZE
        );
        assert_eq!(
            resumed(&data, file_hash, &met(vec![0, 1, 7, 1])).await,
            size
        );
        data[10] ^= 0xff;
        assert_eq!(resumed(&data, file_hash, &met(vec![0, 1])).await, 1000);

        let mut broken = hashes.clone();
        broken[0][0] ^= 1;
        let met = Met::new(file_hash, size, Some(&broken), vec![0, 1]);
        assert_eq!(resumed(&data, file_hash, &met).await, 0);
    }

    // writes part 1 as one peer and leaves it unverified
    async fn fill_last_part(store: &Store, data: &[u8]) {
        let ranges = store.lock().assign_blocks(1, &[false, true], 100);
        for (start, end) in ranges {
            let block = data[start as usize..end as usize].to_vec();
            assert!(store.write(1, start, block.into()).await.unwrap());
        }
    }

    fn saved_parts(dir: &Path, size: usize, file_hash: [u8; 16]) -> Option<Vec<u32>> {
        let link = Ed2kFileLink {
            file_name: "f.bin".into(),
            file_size: size as u64,
            file_hash_bytes: file_hash,
            sources: Vec::new(),
        };
        partial::load_met(&partial::met_path(&dir.join("f.bin")), &link).map(|met| met.verified)
    }

    #[tokio::test]
    async fn verified_parts_are_saved_and_completion_is_announced() {
        let (data, hashes, file_hash) = two_parts();
        let dir = tempfile::tempdir().unwrap();
        let (store, completed) = open(dir.path(), data.len(), file_hash);
        assert!(store.lock().set_hashset(&hashes));
        store.lock().restore_verified(0);
        fill_last_part(&store, &data).await;
        assert!(!store.is_complete());

        store.verify().await.unwrap();
        store.completed().await;
        assert_eq!(completed.load(Ordering::Relaxed), data.len() as u64);
        assert_eq!(
            saved_parts(dir.path(), data.len(), file_hash),
            Some(vec![0, 1])
        );
    }

    #[tokio::test]
    async fn earlier_progress_is_saved_when_a_part_cannot_be_hashed() {
        let (data, hashes, file_hash) = two_parts();
        let dir = tempfile::tempdir().unwrap();
        let (store, _) = open(dir.path(), data.len(), file_hash);
        assert!(store.lock().set_hashset(&hashes));
        store.lock().restore_verified(0);
        fill_last_part(&store, &data).await;
        std::fs::OpenOptions::new()
            .write(true)
            .open(partial::part_path(&dir.path().join("f.bin")))
            .unwrap()
            .set_len(0)
            .unwrap();

        let error = store.verify().await.unwrap_err();
        assert!(error.contains("Failed to hash part 1"), "{error}");
        assert_eq!(
            saved_parts(dir.path(), data.len(), file_hash),
            Some(vec![0])
        );
        assert!(!store.lock().has_active_verify());
    }
}
