use super::*;

// `a.bin` of 10 bytes and `b.bin` of 22 over two pieces, so both have a boundary piece
fn across_pieces() -> ValidatedTorrentMetaV1Info {
    torrent(16, &[("a.bin", 10, ""), ("b.bin", 22, "")])
}

fn with_parts(info: &ValidatedTorrentMetaV1Info, root: &Path) -> FilesystemStorage {
    FilesystemStorage::new(info, root).with_parts_dir(parts_dir_for(root, "abcd"))
}

#[tokio::test]
async fn unselected_bytes_wait_in_a_part_file_until_selected() {
    let dir = scratch();
    let storage = with_parts(&across_pieces(), &dir.root);
    let parts = parts_dir_for(&dir.root, "abcd");
    let only_b = only(&[1]);
    {
        let _io = storage.io_gate.read().await;
        let rerouted = tokio::time::timeout(
            Duration::from_millis(50),
            storage.set_selection(Some(&only_b)),
        );
        assert!(rerouted.await.is_err());
    }
    assert!(storage.set_selection(Some(&only_b)).await.is_empty());
    let piece: Vec<u8> = (1u8..=16).collect();
    storage.write_at(0, &piece).await.unwrap();
    assert!(!dir.root.join("a.bin").exists() && parts.join("0").exists());
    assert_eq!(storage.read_owned(0, 16).await.unwrap(), piece);
    storage.close_handles().await.unwrap();
    assert!(storage.pool.files_of(storage.owner.id).is_empty());

    assert_eq!(storage.set_selection(None).await, [0]);
    assert!(!is_dirty(&storage));
    storage.promote_file(0).await.unwrap();
    assert!(is_dirty(&storage));
    assert_eq!(std::fs::read(dir.root.join("a.bin")).unwrap(), piece[..10]);
    assert!(!parts.exists() && !dir.root.join(PARTS_DIR).exists());
    assert_eq!(storage.read_owned(0, 16).await.unwrap(), piece);
}

#[tokio::test]
async fn a_file_beside_its_part_file_is_doubtful() {
    let dir = scratch();
    let storage = with_parts(&two_files(), &dir.root);
    storage.set_selection(Some(&only(&[1]))).await;
    storage.write_at(0, &[7; 30]).await.unwrap();
    storage.close_handles().await.unwrap();
    assert!(doubtful(&storage, &[10, 20]).await.is_empty());

    // What a move out of the part files leaves behind when the disk is full
    std::fs::write(dir.root.join("a.txt"), [7; 10]).unwrap();
    assert_eq!(doubtful(&storage, &[10, 20]).await, [0]);
    std::fs::remove_file(dir.root.join("a.txt")).unwrap();

    storage.set_selection(None).await;
    storage.promote_file(0).await.unwrap();
    storage.close_handles().await.unwrap();
    assert!(doubtful(&storage, &[10, 20]).await.is_empty());
}

#[tokio::test]
async fn a_file_that_appears_beside_a_part_file_is_left_alone() {
    let dir = scratch();
    let open = || with_parts(&two_files(), &dir.root);
    let only_second = only(&[1]);
    let read_then_write = |storage: FilesystemStorage| async move {
        let head = storage.read_owned(0, 10).await.unwrap();
        storage.write_at(0, &[8; 30]).await.unwrap();
        head
    };

    let storage = open();
    storage.set_selection(Some(&only_second)).await;
    storage.write_at(0, &[7; 30]).await.unwrap();
    storage.close_handles().await.unwrap();
    std::fs::write(dir.root.join("a.txt"), b"not our own").unwrap();

    let storage = open();
    storage.set_selection(Some(&only_second)).await;
    assert_eq!(read_then_write(storage).await, [7; 10]);
    assert_eq!(
        std::fs::read(dir.root.join("a.txt")).unwrap(),
        b"not our own"
    );

    // Selected at the start, so its own file is in use whatever is left of the part file
    let storage = open();
    assert!(storage.set_selection(None).await.is_empty());
    storage.set_selection(Some(&only_second)).await;
    assert_eq!(read_then_write(storage).await, b"not our ow");
}

#[tokio::test]
async fn a_failed_move_out_of_a_part_file_keeps_it_and_leaves_the_file_in_doubt() {
    // The copy fails, or the destination cannot be opened and the part file is lost later
    for copy_fails in [true, false] {
        let dir = scratch();
        let storage = with_parts(&two_files(), &dir.root);
        let part = parts_dir_for(&dir.root, "abcd").join("0");
        storage.set_selection(Some(&only(&[1]))).await;
        storage.write_at(0, &[7; 30]).await.unwrap();
        storage.set_selection(None).await;
        if copy_fails {
            storage.hooks.fail_promote.store(true, Ordering::Relaxed);
        } else {
            std::fs::create_dir(dir.root.join("a.txt")).unwrap();
        }
        assert!(storage.promote_file(0).await.is_err());
        assert!(storage.is_shadowed(0) && part.exists());
        if !copy_fails {
            std::fs::remove_dir(dir.root.join("a.txt")).unwrap();
        }
        std::fs::remove_file(&part).unwrap();
        storage.promote_file(0).await.unwrap();
        storage.preallocate().await.unwrap();
        storage.close_handles().await.unwrap();
        assert!(doubtful(&storage, &[10, 20]).await.contains(&0));
    }
}

#[tokio::test]
async fn a_move_whose_file_is_closed_mid_copy_is_flushed_next_time() {
    let dir = scratch();
    let pool = Arc::new(HandlePool::new(8));
    let storage = Arc::new(
        FilesystemStorage::with_pool(&across_pieces(), &dir.root, pool.clone())
            .with_parts_dir(parts_dir_for(&dir.root, "abcd")),
    );
    storage.set_selection(Some(&only(&[1]))).await;
    let piece: Vec<u8> = (1u8..=16).collect();
    storage.write_at(0, &piece).await.unwrap();
    assert_eq!(storage.set_selection(None).await, [0]);
    storage.sync_written().await.unwrap();

    let hold = storage.hold_next_write();
    let promotion = tokio::spawn({
        let storage = storage.clone();
        async move { storage.promote_file(0).await }
    });
    hold.reached.notified().await;
    let elsewhere = scratch();
    let other = FilesystemStorage::with_pool(&numbered_files(10, 1), &elsewhere.root, pool);
    for i in 0..10 {
        other.write_at(i, &[1]).await.unwrap();
    }
    storage.sync_written().await.unwrap();
    assert!(!is_dirty(&storage));
    hold.release.notify_one();
    promotion.await.unwrap().unwrap();
    assert!(is_dirty(&storage));
    assert!(storage
        .owner
        .unsynced
        .lock()
        .contains(&dir.root.join("a.bin")));
    assert_eq!(std::fs::read(dir.root.join("a.bin")).unwrap(), piece[..10]);
}

#[tokio::test]
async fn an_unowned_file_is_never_taken_over_by_a_move() {
    let dir = scratch();
    std::fs::create_dir_all(dir.root.join("sub")).unwrap();
    std::fs::write(dir.root.join("a.txt"), [1u8; 10]).unwrap();
    std::fs::write(dir.root.join("sub/b.bin"), [9u8; 20]).unwrap();
    let owned = Arc::new(Mutex::new(vec![true, false]));
    let storage = with_parts(&two_files(), &dir.root)
        .with_allow_existing_files(false)
        .with_shared_owned_files(owned);
    let only_first = only(&[0]);
    assert!(storage.set_selection(Some(&only_first)).await.is_empty());
    assert!(storage.is_shadowed(1));
    assert!(storage.has_existing_payload_files().await);
    assert_eq!(storage.read_owned(0, 10).await.unwrap(), [1; 10]);
    let prepared = storage.preallocate_selected(Some(&only_first), false, || false);
    prepared.await.unwrap();

    assert_eq!(storage.set_selection(None).await, [1]);
    let err = storage.promote_file(1).await.unwrap_err();
    assert!(matches!(
        err,
        StorageError::Io(ref e) if e.kind() == io::ErrorKind::AlreadyExists
    ));
    assert!(storage.is_shadowed(1));
    assert_eq!(std::fs::read(dir.root.join("sub/b.bin")).unwrap(), [9; 20]);

    std::fs::remove_file(dir.root.join("sub/b.bin")).unwrap();
    storage.promote_file(1).await.unwrap();
    assert!(!storage.is_shadowed(1));
    assert_eq!(storage.owned_file_indices(), [0, 1]);
}
