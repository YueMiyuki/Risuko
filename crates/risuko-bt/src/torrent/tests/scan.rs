use super::*;

#[tokio::test]
async fn scan_existing_pieces_recovers_complete_piece_when_sibling_file_is_missing() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let a_bytes: Vec<u8> = (0u8..15).collect();
    let piece0 = crate::core::hash::sha1(&a_bytes[..10]);
    let mut pieces = Vec::with_capacity(60);
    pieces.extend_from_slice(piece0.as_bytes());
    pieces.extend_from_slice(&[0u8; 40]);

    let info = ValidatedTorrentMetaV1Info {
        name: "root".into(),
        piece_length: 10,
        pieces,
        private: false,
        files: vec![
            TorrentMetaInfo {
                path: vec!["a".into()],
                length: 15,
                padding: false,
                executable: false,
            },
            TorrentMetaInfo {
                path: vec!["b".into()],
                length: 15,
                padding: false,
                executable: false,
            },
        ],
        single_file_mode: false,
    };
    let storage = Arc::new(FilesystemStorage::new(&info, root));
    tokio::fs::write(root.join("a"), &a_bytes).await.unwrap();
    assert!(
        storage.has_existing_payload_files().await,
        "a complete piece in one file must still schedule a recovery scan"
    );

    let lengths = Lengths::new(30, 10).unwrap();
    let verifier = PieceVerifier::V1Sha1 {
        pieces: Arc::new(info.pieces.clone()),
    };
    let mut piece_tracker = PieceTracker::new(lengths);
    let (tx, mut rx) = mpsc::channel(16);
    scan_existing_pieces(
        &SCAN_BUDGET,
        &verifier,
        &storage,
        &lengths,
        &[],
        watch::channel(false).1,
        &Mutex::new(TorrentStats::initial(30, 30, vec![15, 15])),
        tx,
    )
    .await;
    while let Some(found) = rx.recv().await {
        for index in found {
            piece_tracker.set_local(lengths.validate_piece(index).unwrap(), true);
        }
    }

    let v0 = lengths.validate_piece(0).unwrap();
    let v1 = lengths.validate_piece(1).unwrap();
    assert!(
        piece_tracker.has_local(v0),
        "piece fully contained in the present file must be recovered"
    );
    assert!(
        !piece_tracker.has_local(v1),
        "piece that spans the missing file must stay outstanding"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pausing_stops_the_check_and_resuming_finishes_it() {
    let tmp = tempfile::tempdir().unwrap();
    let data = [7u8; 4096];
    std::fs::write(tmp.path().join("f0"), data).unwrap();
    let session = quiet_session(tmp.path()).await;
    let budget = SCAN_BUDGET
        .acquire_many(MAX_SCAN_BYTES as u32)
        .await
        .unwrap();
    let (_, handle) = add_flat(&session, files_torrent(&[&data], 1024), Default::default()).await;
    session.pause(&handle).await.unwrap();
    drop(budget);

    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(ticks_in(&handle, Duration::from_secs(2)).await <= 1);
    assert_eq!(handle.stats().progress_bytes, 0);

    session.unpause(&handle).await.unwrap();
    eventually("the check to finish", || handle.stats().finished).await;
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_answers_and_can_be_deleted_while_its_files_are_prepared() {
    use crate::storage::HOLD_PREPARE_UNDER;
    let tmp = tempfile::tempdir().unwrap();
    let session = quiet_session(tmp.path()).await;
    HOLD_PREPARE_UNDER.lock().push(tmp.path().to_path_buf());
    let meta = files_torrent(&[&[1u8; 100]], 1024);
    let (id, handle) = add_flat(&session, meta, Default::default()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;

    tokio::time::timeout(Duration::from_secs(5), async {
        session.pause(&handle).await.unwrap();
        session
            .delete(crate::TorrentIdOrHash::Id(id), true)
            .await
            .unwrap();
    })
    .await
    .expect("pause and delete must not wait for the files");
    HOLD_PREPARE_UNDER.lock().retain(|dir| dir != tmp.path());

    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!tmp.path().join("f0").exists());
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn pausing_stops_the_preparation_until_resumed() {
    use crate::storage::HOLD_PREPARE_UNDER;
    let tmp = tempfile::tempdir().unwrap();
    let session = quiet_session(tmp.path()).await;
    HOLD_PREPARE_UNDER.lock().push(tmp.path().to_path_buf());
    let meta = files_torrent(&[&[1u8; 100]], 1024);
    let (_, handle) = add_flat(&session, meta, Default::default()).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    session.pause(&handle).await.unwrap();
    HOLD_PREPARE_UNDER.lock().retain(|dir| dir != tmp.path());

    let file = tmp.path().join("f0");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(!file.exists());

    session.unpause(&handle).await.unwrap();
    eventually("the file to be prepared", || {
        std::fs::metadata(&file).is_ok_and(|m| m.len() == 100)
    })
    .await;
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_selected_while_preparing_is_prepared_too() {
    use crate::storage::HOLD_PREPARE_UNDER;
    let tmp = tempfile::tempdir().unwrap();
    let session = quiet_session(tmp.path()).await;
    HOLD_PREPARE_UNDER.lock().push(tmp.path().to_path_buf());
    let meta = files_torrent(&[&[1u8; 100], &[2u8; 100]], 100);
    let opts = crate::session::AddTorrentOptions {
        only_files: Some(vec![0]),
        ..Default::default()
    };
    let (_, handle) = add_flat(&session, meta, opts).await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    tokio::time::timeout(Duration::from_secs(5), handle.set_only_files(None))
        .await
        .expect("selection must not wait for the files")
        .unwrap();
    HOLD_PREPARE_UNDER.lock().retain(|dir| dir != tmp.path());

    let second = tmp.path().join("f1");
    eventually("the second file", || {
        std::fs::metadata(&second).is_ok_and(|m| m.len() == 100)
    })
    .await;
    session.shutdown().await;
}

const RESUMED: [[u8; 1024]; 3] = [[1; 1024], [2; 1024], [3; 1024]];

fn resumed_torrent() -> TorrentMeta {
    files_torrent(&[&RESUMED[0], &RESUMED[1], &RESUMED[2]], 1024)
}

async fn stopped_with_one_of_three_files(
    tmp: &std::path::Path,
) -> Option<crate::resume::ResumeRecord> {
    std::fs::write(tmp.join("f0"), RESUMED[0]).unwrap();
    let session = quiet_session(tmp).await;
    let opts = crate::session::AddTorrentOptions {
        only_files: Some(vec![0]),
        ..Default::default()
    };
    let (id, handle) = add_flat(&session, resumed_torrent(), opts).await;
    eventually("the selected file to verify", || handle.stats().finished).await;
    handle.set_only_files(None).await.unwrap();
    assert!(!handle.stats().finished);
    let mut records = session.shutdown_with_records(|_| true).await;
    let (stopped, record) = records.pop()?;
    assert_eq!((stopped, records.len()), (id, 0));
    Some(record)
}

async fn progress_after_restart(
    tmp: &std::path::Path,
    record: &crate::resume::ResumeRecord,
    only_files: Option<Vec<usize>>,
) -> u64 {
    let session = quiet_session(tmp).await;
    let opts = crate::session::AddTorrentOptions {
        only_files,
        known_files: KnownFiles::Resumed(record.clone()),
        ..Default::default()
    };
    let (_, handle) = add_flat(&session, resumed_torrent(), opts).await;
    eventually("the files to be prepared", || {
        ["f0", "f1", "f2"]
            .iter()
            .all(|name| std::fs::metadata(tmp.join(name)).is_ok_and(|m| m.len() == 1024))
    })
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    let progress = handle.stats().progress_bytes;
    session.shutdown().await;
    progress
}

fn overwrite_keeping_the_date(path: &std::path::Path, data: &[u8]) {
    let date = std::fs::metadata(path).unwrap().modified().unwrap();
    std::fs::write(path, data).unwrap();
    let file = std::fs::File::options().write(true).open(path).unwrap();
    file.set_modified(date).unwrap();
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_clean_stop_lets_an_unfinished_torrent_skip_the_check() {
    let tmp = tempfile::tempdir().unwrap();
    let record = stopped_with_one_of_three_files(tmp.path()).await.unwrap();
    assert_eq!(record.pieces, [0b1000_0000]);
    overwrite_keeping_the_date(&tmp.path().join("f0"), &[9; 1024]);
    let progress = progress_after_restart(tmp.path(), &record, None).await;
    assert_eq!(progress, 1024, "the data was read again");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_changed_file_brings_the_full_check_back() {
    for change in ["date", "length", "vanished", "extra part file"] {
        let tmp = tempfile::tempdir().unwrap();
        let record = stopped_with_one_of_three_files(tmp.path()).await.unwrap();
        let (f0, f1) = (tmp.path().join("f0"), tmp.path().join("f1"));
        overwrite_keeping_the_date(&f0, &[9; 1024]);
        match change {
            "date" => {
                let file = std::fs::File::options().write(true).open(&f0).unwrap();
                let date = file.metadata().unwrap().modified().unwrap();
                file.set_modified(date + Duration::from_secs(5)).unwrap();
            }
            "length" => std::fs::write(&f1, [2; 512]).unwrap(),
            "vanished" => std::fs::remove_file(&f1).unwrap(),
            _ => {
                let hash = resumed_torrent().info_hash.to_hex();
                let parts = crate::storage::parts_dir_for(tmp.path(), &hash);
                std::fs::create_dir_all(&parts).unwrap();
                std::fs::write(parts.join("2"), [3; 10]).unwrap();
            }
        }
        let progress = progress_after_restart(tmp.path(), &record, None).await;
        assert_eq!(progress, 0, "{change}: the wrong data was trusted");
    }
}

async fn loaded_with_files(
    tmp: &std::path::Path,
    names: &[&str],
) -> (Arc<crate::session::Session>, Arc<ManagedTorrent>) {
    for name in names {
        let index: usize = name[1..].parse().unwrap();
        std::fs::write(tmp.join(name), RESUMED[index]).unwrap();
    }
    let session = quiet_session(tmp).await;
    let (_, handle) = add_flat(&session, resumed_torrent(), Default::default()).await;
    eventually("the files to be checked and prepared", || {
        handle.stats().progress_bytes == 1024 * names.len() as u64
            && std::fs::metadata(tmp.join("f2")).is_ok_and(|m| m.len() == 1024)
    })
    .await;
    (session, handle)
}

async fn pieces_on_record(session: &crate::session::Session) -> Option<Vec<u8>> {
    let mut records = session.shutdown_with_records(|_| true).await;
    records.pop().map(|(_, record)| record.pieces)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_leaves_out_the_files_that_somebody_touched() {
    for change in ["none", "deleted", "shortened", "edited"] {
        let tmp = tempfile::tempdir().unwrap();
        let f0 = tmp.path().join("f0");
        let (session, _handle) = loaded_with_files(tmp.path(), &["f0", "f1"]).await;
        match change {
            "none" => {}
            "deleted" => std::fs::remove_file(&f0).unwrap(),
            "shortened" => overwrite_keeping_the_date(&f0, &RESUMED[0][..512]),
            _ => std::fs::write(&f0, [9; 1024]).unwrap(),
        }
        let expected = if change == "none" {
            0b1100_0000
        } else {
            0b0100_0000
        };
        let pieces = pieces_on_record(&session).await;
        assert_eq!(pieces, Some(vec![expected]), "{change}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_torrent_whose_only_data_is_gone_leaves_no_record() {
    let tmp = tempfile::tempdir().unwrap();
    let (session, _handle) = loaded_with_files(tmp.path(), &["f0"]).await;
    std::fs::remove_file(tmp.path().join("f0")).unwrap();
    assert_eq!(pieces_on_record(&session).await, None);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn data_that_turned_up_while_running_is_found_at_the_next_start() {
    let tmp = tempfile::tempdir().unwrap();
    let (session, _handle) = loaded_with_files(tmp.path(), &["f0"]).await;
    std::fs::write(tmp.path().join("f1"), RESUMED[1]).unwrap();
    let mut records = session.shutdown_with_records(|_| true).await;
    let record = records.pop().unwrap().1;
    assert_eq!(record.pieces, [0b1000_0000]);
    let progress = progress_after_restart(tmp.path(), &record, None).await;
    assert_eq!(progress, 2048);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stop_during_the_check_keeps_what_it_found() {
    use crate::storage::HOLD_PREPARE_UNDER;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    std::fs::write(dir.join("f0"), RESUMED[0]).unwrap();
    HOLD_PREPARE_UNDER.lock().push(dir.clone());
    let session = quiet_session(&dir).await;
    let (_, handle) = add_flat(&session, resumed_torrent(), Default::default()).await;
    eventually("the first file", || handle.stats().progress_bytes == 1024).await;
    let pieces = pieces_on_record(&session).await;
    HOLD_PREPARE_UNDER.lock().retain(|held| *held != dir);
    assert_eq!(pieces, Some(vec![0b1000_0000]));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_failed_flush_leaves_no_record() {
    use crate::storage::FAIL_SYNC_UNDER;
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().to_path_buf();
    std::fs::write(dir.join("f0"), RESUMED[0]).unwrap();
    let session = quiet_session(&dir).await;
    let opts = crate::session::AddTorrentOptions {
        only_files: Some(vec![0]),
        ..Default::default()
    };
    let (_, handle) = add_flat(&session, resumed_torrent(), opts).await;
    eventually("the selected file to verify", || handle.stats().finished).await;
    FAIL_SYNC_UNDER.lock().push(dir.clone());
    let records = session.shutdown_with_records(|_| true).await;
    FAIL_SYNC_UNDER.lock().retain(|listed| *listed != dir);
    assert!(records.is_empty(), "recorded after a failed flush");
    assert!(handle.stats().flush_failed);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_the_wanted_torrents_leave_a_record() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("f0"), RESUMED[0]).unwrap();
    let session = quiet_session(tmp.path()).await;
    let opts = crate::session::AddTorrentOptions {
        only_files: Some(vec![0]),
        ..Default::default()
    };
    let (id, handle) = add_flat(&session, resumed_torrent(), opts).await;
    eventually("the selected file to verify", || handle.stats().finished).await;
    let records = session.shutdown_with_records(|torrent| torrent != id).await;
    assert!(records.is_empty());
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_stamped_torrent_only_prepares_its_empty_files() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let path = tmp.path().join("f0");
    std::fs::write(&path, [3u8; 100]).unwrap();
    // Opening it for writing would fail and end the preparation before f1
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444)).unwrap();
    let session = quiet_session(tmp.path()).await;
    let opts = crate::session::AddTorrentOptions {
        known_files: KnownFiles::Complete(vec![crate::create::FileStamp {
            path: vec!["f0".into()],
            length: 100,
            modified: std::fs::metadata(&path).unwrap().modified().unwrap(),
        }]),
        ..Default::default()
    };
    let meta = files_torrent(&[&[3u8; 100], &[]], 1024);
    let (_, handle) = add_flat(&session, meta, opts).await;
    eventually("the stamped torrent", || handle.stats().finished).await;
    assert!(tmp.path().join("f1").exists());
    session.shutdown().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_linked_file_or_folder_does_not_pass_its_stamp() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    std::fs::create_dir_all(&root).unwrap();
    let elsewhere = tmp.path().join("elsewhere");
    std::fs::write(&elsewhere, [1u8; 10]).unwrap();
    let meta = files_torrent(&[&[1u8; 10]], 16);
    let storage = FilesystemStorage::new(&meta.info, &root);
    let stamp = |path: &std::path::Path| {
        vec![crate::create::FileStamp {
            path: vec!["f0".into()],
            length: 10,
            modified: std::fs::metadata(path).unwrap().modified().unwrap(),
        }]
    };

    std::fs::write(root.join("f0"), [1u8; 10]).unwrap();
    assert!(stamped_files_unchanged(&storage, &meta.info, stamp(&root.join("f0"))).await);

    std::fs::remove_file(root.join("f0")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, root.join("f0")).unwrap();
    assert!(!stamped_files_unchanged(&storage, &meta.info, stamp(&elsewhere)).await);

    std::fs::remove_file(root.join("f0")).unwrap();
    std::fs::write(root.join("f0"), [1u8; 10]).unwrap();
    let linked = tmp.path().join("linked");
    std::os::unix::fs::symlink(&root, &linked).unwrap();
    let storage = FilesystemStorage::new(&meta.info, &linked);
    assert!(!stamped_files_unchanged(&storage, &meta.info, stamp(&linked.join("f0"))).await);
}

async fn scanned(
    budget: &'static Semaphore,
    storage: &Arc<FilesystemStorage>,
    meta: &TorrentMeta,
    known: &[u32],
) -> Vec<u32> {
    let lengths = Lengths::new(meta.info.total_length(), meta.info.piece_length).unwrap();
    let verifier = PieceVerifier::from_meta(meta).unwrap();
    let stats = Mutex::new(TorrentStats::initial(lengths.total_length(), 0, vec![]));
    let (tx, mut rx) = mpsc::channel(16);
    scan_existing_pieces(
        budget,
        &verifier,
        storage,
        &lengths,
        known,
        watch::channel(false).1,
        &stats,
        tx,
    )
    .await;
    let mut found = Vec::new();
    while let Some(batch) = rx.recv().await {
        found.extend(batch);
    }
    found.sort_unstable();
    found
}

#[tokio::test]
async fn skipping_holes_finds_the_same_pieces_as_reading_them() {
    use std::io::{Seek, SeekFrom, Write};
    const PIECE: usize = 64 * 1024;
    let tmp = tempfile::tempdir().unwrap();
    let mut payload = vec![0u8; 4 * PIECE];
    payload[..PIECE].fill(5);
    payload[2 * PIECE..3 * PIECE].fill(6);
    let meta = files_torrent(&[&payload], PIECE);

    // Piece 1 is real zeros left as a hole, 2 is missing as a hole, 3 is zeros written out
    let mut file = std::fs::File::create(tmp.path().join("f0")).unwrap();
    file.set_len(payload.len() as u64).unwrap();
    file.write_all(&payload[..PIECE]).unwrap();
    file.seek(SeekFrom::Start(3 * PIECE as u64)).unwrap();
    file.write_all(&payload[3 * PIECE..]).unwrap();
    let storage = Arc::new(FilesystemStorage::new(&meta.info, tmp.path()));

    assert_eq!(
        scanned(&SCAN_BUDGET, &storage, &meta, &[]).await,
        vec![0, 1, 3]
    );
    let the_rest = scanned(&SCAN_BUDGET, &storage, &meta, &[0, 2]).await;
    assert_eq!(the_rest, vec![1, 3]);
}

#[tokio::test]
async fn a_check_tells_how_much_it_has_read() {
    let tmp = tempfile::tempdir().unwrap();
    let payload = [9u8; 2500];
    let meta = files_torrent(&[&payload], 1024);
    std::fs::write(tmp.path().join("f0"), payload).unwrap();
    let storage = Arc::new(FilesystemStorage::new(&meta.info, tmp.path()));
    let lengths = Lengths::new(2500, 1024).unwrap();
    let verifier = PieceVerifier::from_meta(&meta).unwrap();
    let stats = Mutex::new(TorrentStats::initial(2500, 2500, vec![2500]));
    static BUSY: Semaphore = Semaphore::const_new(0);
    // Full, so the last piece waits to be reported
    let (tx, mut rx) = mpsc::channel(1);
    tx.try_send(Vec::new()).unwrap();

    let check = scan_existing_pieces(
        &BUSY,
        &verifier,
        &storage,
        &lengths,
        &[0, 2],
        watch::channel(false).1,
        &stats,
        tx,
    );
    tokio::pin!(check);
    for (read, budget) in [(1476, 2500), (2500, 0)] {
        tokio::select! {
            () = &mut check => panic!("the check ended early"),
            () = eventually("the pieces to be read", || {
                stats.lock().file_scan == FileScan::Reading(read)
            }) => {}
        }
        BUSY.add_permits(budget);
    }
    assert_eq!(rx.recv().await, Some(Vec::new()));
    check.await;
    assert_eq!(rx.recv().await, Some(vec![1]));
    assert_eq!(stats.lock().file_scan, FileScan::Pending);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn changed_files_that_must_be_kept_are_reported_and_left_alone() {
    let tmp = tempfile::tempdir().unwrap();
    let (first, second) = (tmp.path().join("f0"), tmp.path().join("f1"));
    let data = [7u8; 4096];
    std::fs::write(&first, &data[..3000]).unwrap();
    let session = quiet_session(tmp.path()).await;
    let opts = crate::session::AddTorrentOptions {
        keep_files: true,
        ..Default::default()
    };
    let meta = files_torrent(&[&data, &[1u8; 10]], 1024);
    let (_, handle) = add_flat(&session, meta, opts).await;
    let checked = || handle.stats().file_scan == FileScan::Done;
    eventually("the files to be checked", checked).await;
    let stats = handle.stats();
    assert_eq!(stats.error.as_deref(), Some(KEPT_FILES_CHANGED));
    assert!(stats.storage_error && !stats.finished);
    assert_eq!(std::fs::read(&first).unwrap(), data[..3000]);
    assert!(!second.exists());

    std::fs::write(&first, data).unwrap();
    std::fs::write(&second, [1u8; 10]).unwrap();
    session.pause_if_halted(&handle).await.unwrap();
    session.unpause(&handle).await.unwrap();
    eventually("the files to be checked again", checked).await;
    assert!(handle.stats().finished);
    assert_eq!(handle.stats().error, None);
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn selecting_more_files_that_must_be_kept_writes_none_of_them() {
    let tmp = tempfile::tempdir().unwrap();
    let [first, changed, lost] = ["f0", "f1", "f2"].map(|name| tmp.path().join(name));
    std::fs::write(&first, [7u8; 1024]).unwrap();
    std::fs::write(&changed, [0u8; 500]).unwrap();
    let session = quiet_session(tmp.path()).await;
    let opts = crate::session::AddTorrentOptions {
        only_files: Some(vec![0]),
        keep_files: true,
        ..Default::default()
    };
    let meta = files_torrent(&[&[7u8; 1024], &[8u8; 1024], &[9u8; 1024]], 1024);
    let (_, handle) = add_flat(&session, meta, opts).await;
    eventually("the selected file to verify", || handle.stats().finished).await;

    assert!(handle.set_only_files(Some(vec![0, 2])).await.is_err());
    assert!(handle.stats().finished);
    assert!(!lost.exists());

    handle.set_only_files(Some(vec![0, 1])).await.unwrap();
    let stats = handle.stats();
    assert_eq!(stats.error.as_deref(), Some(KEPT_FILES_CHANGED));
    assert!(!stats.finished);
    assert_eq!(std::fs::read(&changed).unwrap(), [0u8; 500]);
    session.shutdown().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_kept_file_that_came_back_can_be_selected_again() {
    let tmp = tempfile::tempdir().unwrap();
    let [first, lost] = ["f0", "f1"].map(|name| tmp.path().join(name));
    std::fs::write(&first, [7u8; 1024]).unwrap();
    let session = quiet_session(tmp.path()).await;
    let opts = crate::session::AddTorrentOptions {
        only_files: Some(vec![0]),
        keep_files: true,
        ..Default::default()
    };
    let meta = files_torrent(&[&[7u8; 1024], &[9u8; 1024]], 1024);
    let (_, handle) = add_flat(&session, meta, opts).await;
    eventually("the selected file to verify", || handle.stats().finished).await;
    assert!(handle.set_only_files(None).await.is_err());

    std::fs::write(&lost, [9u8; 1024]).unwrap();
    handle.set_only_files(None).await.unwrap();
    session.pause_if_halted(&handle).await.unwrap();
    session.unpause(&handle).await.unwrap();
    eventually("both files to verify", || handle.stats().finished).await;
    assert_eq!(handle.stats().error, None);
    assert_eq!(std::fs::read(&lost).unwrap(), [9u8; 1024]);
    session.shutdown().await;
}

#[tokio::test]
async fn a_check_waits_for_the_shared_buffer_budget() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("f0"), [9u8; 2048]).unwrap();
    let meta = files_torrent(&[&[9u8; 2048]], 1024);
    let storage = Arc::new(FilesystemStorage::new(&meta.info, tmp.path()));
    static BUSY: Semaphore = Semaphore::const_new(0);

    let check = scanned(&BUSY, &storage, &meta, &[]);
    tokio::pin!(check);
    assert!(tokio::time::timeout(Duration::from_millis(200), &mut check)
        .await
        .is_err());
    BUSY.add_permits(1024);
    assert_eq!(check.await, vec![0, 1]);
}

#[tokio::test]
async fn a_check_goes_on_when_others_never_return_the_budget() {
    let tmp = tempfile::tempdir().unwrap();
    std::fs::write(tmp.path().join("f0"), [9u8; 40 * 1024]).unwrap();
    let meta = files_torrent(&[&[9u8; 40 * 1024]], 1024);
    let storage = Arc::new(FilesystemStorage::new(&meta.info, tmp.path()));
    static STUCK: Semaphore = Semaphore::const_new(0);

    let check = scanned(&STUCK, &storage, &meta, &[]);
    let found = tokio::time::timeout(Duration::from_secs(20), check).await;
    assert_eq!(found.expect("the check must not hang").len(), 40);
}

#[tokio::test]
async fn a_piece_larger_than_the_whole_budget_is_still_checked() {
    let tmp = tempfile::tempdir().unwrap();
    let length = MAX_SCAN_BYTES as u64 + 1;
    let file = std::fs::File::create(tmp.path().join("f0")).unwrap();
    file.set_len(length).unwrap();
    let mut meta = files_torrent(&[b"x"], 1);
    meta.info.files[0].length = length;
    meta.info.piece_length = length as u32;
    let storage = Arc::new(FilesystemStorage::new(&meta.info, tmp.path()));

    let check = scanned(&SCAN_BUDGET, &storage, &meta, &[]);
    let found = tokio::time::timeout(Duration::from_secs(60), check).await;
    assert_eq!(found.expect("the check must not hang"), Vec::<u32>::new());
}
