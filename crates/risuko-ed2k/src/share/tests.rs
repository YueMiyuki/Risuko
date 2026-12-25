use std::path::Path;
use std::time::Duration;

use tokio_util::sync::CancellationToken;

use super::known::{known_hashset, HASH_SLOTS};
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
    let file =
        SharedFile::complete(md4(&bytes), "f", 5000, path.clone(), Vec::new()).with_stamp(stamp);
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
    assert_eq!(
        known_hashset(&config, &hash, &path, stamp),
        Some(set.clone())
    );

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
    assert_eq!(known_hashset(&config, &hash, &path, stamp), None);
}

#[test]
fn user_hash_is_created_once_and_reused() {
    let dir = tempfile::tempdir().unwrap();
    let first = load_or_create_user_hash(dir.path()).unwrap();
    assert_eq!(load_or_create_user_hash(dir.path()).unwrap(), first);
    std::fs::write(dir.path().join("ed2k-userhash"), "garbage").unwrap();
    let replaced = load_or_create_user_hash(dir.path()).unwrap();
    assert_eq!((replaced[5], replaced[14]), (14, 111));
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

    let _slots = HASH_SLOTS.acquire_many(2).await.unwrap();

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
    .expect("a cached file must not wait for a hash slot")
    .unwrap();
    assert_eq!(verified.hashset, set);
    assert_eq!(verified.stamp, FileStamp::of(&path).unwrap());
}

#[tokio::test]
async fn verification_waiting_for_a_hash_slot_can_be_cancelled() {
    let dir = tempfile::tempdir().unwrap();
    let path = write(dir.path(), "f", &data(64));
    let _slots = HASH_SLOTS.acquire_many(2).await.unwrap();
    let cancel = CancellationToken::new();
    let task = tokio::spawn(verify_complete_file(
        dir.path().join("cfg"),
        path,
        md4(&data(64)),
        64,
        cancel.clone(),
    ));
    tokio::time::sleep(Duration::from_millis(20)).await;
    cancel.cancel();
    assert_eq!(task.await.unwrap().unwrap_err(), "cancelled");
}
