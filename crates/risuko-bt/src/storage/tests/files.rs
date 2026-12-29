use super::*;

#[tokio::test]
async fn data_spanning_files_round_trips_and_stays_in_range() {
    let dir = scratch();
    let storage = FilesystemStorage::new(&two_files(), &dir.root);
    let mut head = [0u8; 4];
    assert!(storage.read_at(0, &mut head).await.is_err());
    assert!(!dir.root.exists(), "reading must not create files");

    storage.preallocate().await.unwrap();
    let payload: Vec<u8> = (0u8..30).collect();
    storage.write_at(0, &payload).await.unwrap();
    assert_eq!(storage.read_owned(0, 30).await.unwrap(), payload);
    assert_eq!(storage.read_owned(5, 10).await.unwrap(), &payload[5..15]);
    assert_eq!(
        std::fs::read(dir.root.join("a.txt")).unwrap(),
        payload[..10]
    );
    assert_eq!(
        std::fs::read(dir.root.join("sub/b.bin")).unwrap(),
        payload[10..]
    );

    let past_the_end = storage.write_at(25, &[0; 10]).await.unwrap_err();
    assert!(matches!(past_the_end, StorageError::OutOfRange { .. }));
    assert!(storage.read_owned(25, 10).await.is_err());
}

#[tokio::test]
async fn padding_and_pathless_files_stay_off_disk_and_read_as_zeros() {
    let dir = scratch();
    let files = [("a.txt", 10, ""), (".pad/6", 6, "p"), ("b.txt", 4, "")];
    let storage = FilesystemStorage::new(&torrent(16 * 1024, &files), &dir.root);
    storage.preallocate().await.unwrap();
    let payload: Vec<u8> = (1u8..=20).collect();
    storage.write_at(0, &payload).await.unwrap();
    let out = storage.read_owned(0, 20).await.unwrap();
    assert_eq!((&out[..10], &out[10..16]), (&payload[..10], &[0u8; 6][..]));
    assert_eq!(out[16..], payload[16..]);
    assert!(!dir.root.join(".pad").exists());

    let pathless = scratch();
    std::fs::write(&pathless.root, [7u8; 100]).unwrap();
    let info = torrent(16 * 1024, &[("", 0, ""), ("x", 1, "")]);
    let storage = FilesystemStorage::new(&info, &pathless.root);
    let _ = storage.preallocate().await;
    assert_eq!(std::fs::metadata(&pathless.root).unwrap().len(), 100);
}

#[tokio::test]
async fn existing_files_that_are_not_ours_are_left_alone() {
    let dir = scratch();
    std::fs::create_dir_all(dir.root.join("sub")).unwrap();
    std::fs::write(dir.root.join("sub/b.bin"), [9u8; 20]).unwrap();
    let owned = Arc::new(Mutex::new(vec![true, false]));
    let storage = FilesystemStorage::new(&two_files(), &dir.root)
        .with_allow_existing_files(false)
        .with_shared_owned_files(owned);
    assert!(!storage.has_existing_payload_files().await);
    assert!(storage.read_owned(10, 20).await.is_err());
    let err = storage.preallocate().await.unwrap_err();
    assert!(matches!(
        err,
        StorageError::Io(ref e) if e.kind() == io::ErrorKind::AlreadyExists
    ));
    assert_eq!(std::fs::read(dir.root.join("sub/b.bin")).unwrap(), [9; 20]);
}

#[tokio::test]
async fn existing_payload_ignores_missing_empty_and_unwritten_files() {
    let dir = scratch();
    let storage = FilesystemStorage::new(&two_files(), &dir.root);
    assert!(!storage.has_existing_payload_files().await);
    std::fs::create_dir_all(&dir.root).unwrap();
    std::fs::File::create(dir.root.join("a.txt")).unwrap();
    assert!(!storage.has_existing_payload_files().await);
    storage.preallocate().await.unwrap();
    if cfg!(unix) {
        assert!(!storage.has_existing_payload_files().await);
    }
    storage.write_at(10, b"x").await.unwrap();
    assert!(storage.has_existing_payload_files().await);
}

#[tokio::test]
async fn a_file_longer_than_the_torrent_says_is_doubtful() {
    for (extra, expected) in [(0, vec![]), (4, vec![0])] {
        let dir = scratch();
        std::fs::create_dir_all(&dir.root).unwrap();
        std::fs::write(dir.root.join("a.txt"), vec![7; 10 + extra]).unwrap();
        let storage = FilesystemStorage::new(&two_files(), &dir.root);
        storage.read_owned(0, 10).await.unwrap();
        assert_eq!(doubtful(&storage, &[10, 0]).await, expected);
    }
}

#[tokio::test]
async fn cached_blocks_of_one_piece_cost_one_read() {
    let dir = scratch();
    let storage = FilesystemStorage::new(&two_files(), &dir.root);
    let payload: Vec<u8> = (0u8..30).collect();
    storage.write_at(0, &payload).await.unwrap();
    for i in 0..6usize {
        let got = storage.read_block_cached(0, 30, i as u64 * 5, 5).await;
        assert_eq!(&got.unwrap()[..], &payload[i * 5..i * 5 + 5]);
    }
    assert_eq!(storage.read_cache_loads(), 1);
    storage.write_at(3, &[99]).await.unwrap();
    let got = storage.read_block_cached(0, 30, 0, 5).await.unwrap();
    assert_eq!(got[3], 99);
    assert_eq!(storage.read_cache_loads(), 2);
    storage.invalidate_read_cache();
    storage.read_block_cached(0, 30, 0, 5).await.unwrap();
    assert_eq!(storage.read_cache_loads(), 3);
}

#[cfg(unix)]
fn mode_of(path: &Path) -> u32 {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path).unwrap().permissions().mode() & 0o7777
}

#[cfg(unix)]
#[tokio::test]
async fn files_marked_executable_get_exec_bits_once_complete() {
    let files = [
        ("plain.txt", 10, ""),
        ("run.sh", 4, "x"),
        ("empty.sh", 0, "x"),
    ];
    let dir = scratch();
    let storage = FilesystemStorage::new(&torrent(16 * 1024, &files), &dir.root);
    storage.files_completed(&[1, 99]).await;
    assert!(!dir.root.join("run.sh").exists());
    storage.preallocate().await.unwrap();
    let run = dir.root.join("run.sh");
    assert_ne!(mode_of(&dir.root.join("empty.sh")) & 0o111, 0);

    storage.settle_promoted_files(&[0, 1, 2], &[10, 3, 0]).await;
    storage.settle_promoted_files(&[0, 2], &[10, 4, 0]).await;
    assert_eq!(mode_of(&run) & 0o111, 0);
    let kept = FilesystemStorage::new(&torrent(16 * 1024, &files), &dir.root);
    kept.with_keep_files(true).files_completed(&[1]).await;
    assert_eq!(mode_of(&run) & 0o111, 0);
    storage.settle_promoted_files(&[0, 1, 2], &[10, 4, 0]).await;
    assert_ne!(mode_of(&run) & 0o111, 0);
    assert_eq!(mode_of(&dir.root.join("plain.txt")) & 0o111, 0);
}

#[cfg(unix)]
#[test]
fn exec_bits_follow_the_read_bits_and_links_are_not_followed() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("tool");
    std::fs::write(&path, b"data").unwrap();
    for (before, after) in [
        (0o644, 0o755),
        (0o640, 0o750),
        (0o400, 0o500),
        (0o754, 0o754),
    ] {
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(before)).unwrap();
        open::set_executable(&path).unwrap();
        assert_eq!(mode_of(&path), after, "from {before:o}");
    }
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
    let link = tmp.path().join("link");
    std::os::unix::fs::symlink(&path, &link).unwrap();
    assert!(open::set_executable(&link).is_err());
    assert_eq!(mode_of(&path), 0o644);
}

#[tokio::test]
async fn files_that_must_be_kept_are_neither_resized_nor_written() {
    let dir = scratch();
    std::fs::create_dir_all(&dir.root).unwrap();
    std::fs::write(dir.root.join("f0"), b"longer than ten").unwrap();
    let storage = FilesystemStorage::new(&numbered_files(2, 10), &dir.root).with_keep_files(true);
    storage.preallocate().await.unwrap();
    assert!(storage.write_at(0, b"new").await.is_err());
    assert!(storage.write_at(10, b"new").await.is_err());
    assert_eq!(
        std::fs::read(dir.root.join("f0")).unwrap(),
        b"longer than ten"
    );
    assert_eq!(std::fs::read_dir(&dir.root).unwrap().count(), 1);
}

#[tokio::test]
async fn preparing_reaches_the_exact_length_and_can_stop_between_steps() {
    use crate::storage::prepare::GROW_STEP;
    let dir = scratch();
    let files = [
        ("big", 2 * GROW_STEP, ""),
        ("small", 10, ""),
        ("empty", 0, ""),
    ];
    let storage = FilesystemStorage::new(&torrent(1 << 24, &files), &dir.root);
    let len = |name: &str| std::fs::metadata(dir.root.join(name)).unwrap().len();

    storage
        .preallocate_selected(None, true, || false)
        .await
        .unwrap();
    assert!(dir.root.join("empty").exists() && !dir.root.join("big").exists());

    std::fs::write(dir.root.join("small"), [1u8; 30]).unwrap();
    let asked = std::sync::atomic::AtomicUsize::new(0);
    let paused_once = move || asked.fetch_add(1, Ordering::Relaxed) == 3;
    let finished = storage.preallocate_selected(None, false, paused_once).await;
    assert!(!finished.unwrap());
    assert_eq!((len("big"), len("small")), (GROW_STEP, 10));

    let finished = storage.preallocate_selected(None, false, || false).await;
    assert!(finished.unwrap());
    assert_eq!((len("big"), len("small")), (2 * GROW_STEP, 10));
}

#[tokio::test]
async fn stop_preparing_waits_and_nothing_is_touched_after_it_returns() {
    let dir = scratch();
    let storage = Arc::new(FilesystemStorage::new(&numbered_files(1, 10), &dir.root));
    let held = storage.prepare_gate.lock().await;
    let spawned = storage.clone();
    let mut stopping = tokio::spawn(async move { spawned.stop_preparing().await });
    let early = tokio::time::timeout(Duration::from_millis(50), &mut stopping).await;
    assert!(early.is_err());
    drop(held);
    stopping.await.unwrap();

    let busy = storage.io_gate.write().await;
    let spawned = storage.clone();
    let preparing = tokio::spawn(async move { spawned.preallocate().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    let spawned = storage.clone();
    let stopping = tokio::spawn(async move { spawned.stop_preparing().await });
    tokio::time::sleep(Duration::from_millis(100)).await;
    drop(busy);
    stopping.await.unwrap();
    preparing.await.unwrap().unwrap();
    assert!(!dir.root.join("f0").exists());
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
#[tokio::test]
async fn a_piece_that_is_all_hole_is_neither_read_nor_hashed() {
    const PIECE: usize = 256 * 1024;
    let dir = scratch();
    let info = torrent(PIECE as u32, &[("f", 8 * PIECE as u64, "")]);
    let storage = FilesystemStorage::new(&info, &dir.root);
    storage.preallocate().await.unwrap();
    storage
        .write_at(2 * PIECE as u64 + 100, b"data")
        .await
        .unwrap();
    storage
        .write_at(4 * PIECE as u64, &vec![1; 3 * PIECE])
        .await
        .unwrap();

    for (piece, skip_holes, is_read) in [
        (0, true, false),
        (0, false, true),
        (2, true, true),
        (5, true, true),
        (7, true, false),
    ] {
        let offset = (piece * PIECE) as u64;
        let (passed, _) = storage
            .read_and_verify(offset, PIECE, Vec::new(), skip_holes, |_| true)
            .await
            .unwrap();
        assert_eq!(passed, is_read, "piece {piece}, skip {skip_holes}");
    }
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn a_compressed_file_is_not_taken_for_a_hole() {
    use std::os::fd::AsRawFd;
    let dir = scratch();
    let payload = [7u8; 1600];
    let storage = FilesystemStorage::new(&torrent(1600, &[("f", 1600, "")]), &dir.root);
    std::fs::create_dir_all(&dir.root).unwrap();
    let file = std::fs::File::create(dir.root.join("f")).unwrap();
    // A decmpfs type 3 attribute whose data starts with 0xff is stored as written
    let mut attr = b"fpmc\x03\0\0\0".to_vec();
    attr.extend_from_slice(&(payload.len() as u64).to_le_bytes());
    attr.push(0xff);
    attr.extend_from_slice(&payload);
    // SAFETY: the descriptor is open, the name is terminated and the length is that of `attr`
    let set = unsafe {
        libc::fsetxattr(
            file.as_raw_fd(),
            c"com.apple.decmpfs".as_ptr(),
            attr.as_ptr().cast(),
            attr.len(),
            0,
            libc::XATTR_SHOWCOMPRESSION,
        )
    };
    assert_eq!(set, 0, "{}", io::Error::last_os_error());
    // SAFETY: the descriptor is open
    let flagged = unsafe { libc::fchflags(file.as_raw_fd(), libc::UF_COMPRESSED) };
    assert_eq!(flagged, 0, "{}", io::Error::last_os_error());
    drop(file);

    let matches = move |data: &[u8]| data == payload;
    let (passed, _) = storage
        .read_and_verify(0, payload.len(), Vec::new(), true, matches)
        .await
        .unwrap();
    assert!(passed);
}

#[cfg(unix)]
fn open_descriptors_on(files: &HashSet<(u64, u64)>) -> usize {
    (0..4096)
        .filter(|&fd| {
            // SAFETY: an all zero stat is a valid value to overwrite
            let mut stat: libc::stat = unsafe { std::mem::zeroed() };
            // SAFETY: fstat only writes into `stat` and rejects a closed descriptor
            let open = unsafe { libc::fstat(fd, &mut stat) } == 0;
            open && files.contains(&(stat.st_dev as u64, stat.st_ino))
        })
        .count()
}

#[cfg(unix)]
#[tokio::test]
async fn a_piece_over_many_files_does_not_hold_them_all_open() {
    use crate::storage::io_path::MAX_SPANS_PER_JOB;
    use std::os::unix::fs::MetadataExt;

    const FILES: usize = 200;
    let dir = scratch();
    let pool = Arc::new(HandlePool::new(16));
    let storage = FilesystemStorage::with_pool(&numbered_files(FILES, 100), &dir.root, pool);
    let payload: Vec<u8> = (0..100 * FILES).map(|i| (i % 251) as u8).collect();
    let inodes = || -> HashSet<(u64, u64)> {
        (0..FILES)
            .filter_map(|i| std::fs::metadata(dir.root.join(format!("f{i}"))).ok())
            .map(|m| (m.dev(), m.ino()))
            .collect()
    };

    let hold = storage.hold_next_write();
    let watch = async {
        hold.reached.notified().await;
        let open = open_descriptors_on(&inodes());
        hold.release.notify_one();
        open
    };
    let (written, open_while_writing) = tokio::join!(storage.write_at(0, &payload), watch);
    written.unwrap();
    assert!(
        open_while_writing <= MAX_SPANS_PER_JOB,
        "{open_while_writing}"
    );

    let expected = payload.clone();
    let (passed, _) = storage
        .read_and_verify(0, payload.len(), Vec::new(), true, move |d| d == expected)
        .await
        .unwrap();
    assert!(passed, "every group lands in its place");
    assert_eq!(storage.read_owned(0, payload.len()).await.unwrap(), payload);
    assert!(open_descriptors_on(&inodes()) <= 16);
}
