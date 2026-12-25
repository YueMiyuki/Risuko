use super::*;
use crate::{
    receive::{sanitize_rel_path, ReceiveFinishGuard, ReceiveHandle},
    recovery::staging_record_files,
    staging::StagingDir,
    test_support::files_under,
    util::CancelSignal,
    ShareManager,
};
use iroh_blobs::{
    api::{
        blobs::{AddPathOptions, ImportMode},
        Store,
    },
    store::fs::FsStore,
    BlobFormat, Hash,
};
use std::{
    io,
    path::PathBuf,
    sync::{atomic::Ordering, Arc, Mutex},
    time::Duration,
};

#[cfg(unix)]
#[tokio::test]
async fn export_copies_when_the_store_file_cannot_be_renamed() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let blobs_dir = dir.path().join("store");
    let store: Store = FsStore::load(&blobs_dir).await.unwrap().into();
    let payload = vec![0xCDu8; 32 * 1024];
    let src = dir.path().join("src.bin");
    std::fs::write(&src, &payload).unwrap();
    let added = store
        .blobs()
        .add_path_with_opts(AddPathOptions {
            path: src,
            mode: ImportMode::Copy,
            format: BlobFormat::Raw,
        })
        .await
        .unwrap();
    store.wait_idle().await.unwrap();

    let owned = blobs_dir.join("data");
    let locked = std::fs::Permissions::from_mode(0o500);
    std::fs::set_permissions(&owned, locked).unwrap();
    let target = dir.path().join("out.bin");
    let result = export_staged_groups(&store, vec![(added.hash, target.clone())], 1, None).await;
    std::fs::set_permissions(&owned, std::fs::Permissions::from_mode(0o700)).unwrap();
    let _ = store.shutdown().await;

    result.unwrap();
    assert_eq!(std::fs::read(target).unwrap(), payload);
}

#[tokio::test]
async fn nothing_is_published_when_a_staged_file_cannot_be_flushed() {
    let dir = tempfile::tempdir().unwrap();
    let staged = dir.path().join("staged");
    std::fs::write(&staged, b"payload").unwrap();
    let first = dir.path().join("first.bin");
    let entries = vec![
        (staged, first.clone()),
        (dir.path().join("missing"), dir.path().join("second.bin")),
    ];

    let cancel = Arc::new(CancelSignal::new());
    let result = publish_staged_files(entries, "flush".to_string(), None, cancel).await;

    assert!(result.is_err());
    assert!(!first.exists());
}

#[tokio::test]
async fn publish_staged_file_tracks_collisions_matches_filesystem_identity_and_cleans_up() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path();
    std::fs::write(dest.join("plain.txt"), b"existing").unwrap();
    std::fs::create_dir(dest.join("subdir")).unwrap();

    let staging = StagingDir::create_in(dest, "pub-test").await.unwrap();
    let staging_path = staging.path().to_path_buf();
    assert!(staging_path.is_dir());
    assert!(staging_path
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with(".risuko-share-stage-pub-test-"));
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&staging_path)
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    let mut next_idx = 0usize;
    let mut publish = |target: PathBuf, content: &[u8]| -> PathBuf {
        let staged = staging.file_path(next_idx);
        next_idx += 1;
        std::fs::write(&staged, content).unwrap();
        let published = publish_staged_file_sync(&staged, target, "pub-test", None, None).unwrap();
        assert!(
            !staged.exists(),
            "staged file should be removed after publish"
        );
        assert_eq!(std::fs::read(&published).unwrap(), content);
        published
    };

    let first = publish(dest.join("plain.txt"), b"first");
    let second = publish(dest.join("plain.txt"), b"second");
    let colliding_suffix = publish(dest.join("plain (1).txt"), b"suffix");
    let untouched = publish(dest.join("unique.txt"), b"unique");
    let dir_collision = publish(dest.join("subdir"), b"dir-file");

    assert_eq!(first, dest.join("plain (1).txt"));
    assert_eq!(second, dest.join("plain (2).txt"));
    assert_eq!(colliding_suffix, dest.join("plain (1) (1).txt"));
    assert_eq!(untouched, dest.join("unique.txt"));
    assert_eq!(dir_collision, dest.join("subdir (1)"));

    let case_collides = std::fs::symlink_metadata(dest.join("UNIQUE.TXT")).is_ok();
    let upper = publish(dest.join("UNIQUE.TXT"), b"upper");
    if case_collides {
        assert_eq!(upper, dest.join("UNIQUE (1).TXT"));
    } else {
        assert_eq!(upper, dest.join("UNIQUE.TXT"));
    }
    assert_eq!(std::fs::read(dest.join("unique.txt")).unwrap(), b"unique");

    let nfc = publish(dest.join("\u{00E9}.txt"), b"nfc");
    assert_eq!(nfc, dest.join("\u{00E9}.txt"));
    let unicode_collides = std::fs::symlink_metadata(dest.join("e\u{0301}.txt")).is_ok();
    let nfd = publish(dest.join("e\u{0301}.txt"), b"nfd");
    if unicode_collides {
        assert_eq!(nfd, dest.join("e\u{0301} (1).txt"));
    } else {
        assert_eq!(nfd, dest.join("e\u{0301}.txt"));
    }

    let bare = publish(dest.join("trailing"), b"bare");
    assert_eq!(bare, dest.join("trailing"));
    let dot_collides = std::fs::symlink_metadata(dest.join("trailing.")).is_ok();
    let dotted = publish(dest.join("trailing."), b"dotted");
    if dot_collides {
        assert_eq!(dotted, dest.join("trailing (1)"));
    } else {
        assert_eq!(dotted, dest.join("trailing."));
    }

    let fallback_staged = staging.file_path(next_idx);
    next_idx += 1;
    std::fs::write(&fallback_staged, b"fallback-payload").unwrap();
    #[cfg(unix)]
    let staged_ino = {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(&fallback_staged).unwrap().ino()
    };
    assert!(!try_publish_file_fallback_sync(&fallback_staged, &dest.join("plain.txt")).unwrap());
    assert!(!try_publish_file_fallback_sync(&fallback_staged, &dest.join("subdir")).unwrap());
    assert!(fallback_staged.exists());
    assert!(try_publish_file_fallback_sync(&fallback_staged, &dest.join("fallback.txt")).unwrap());
    assert!(!fallback_staged.exists());
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        assert_eq!(
            std::fs::metadata(dest.join("fallback.txt")).unwrap().ino(),
            staged_ino
        );
    }
    assert_eq!(
        std::fs::read(dest.join("fallback.txt")).unwrap(),
        b"fallback-payload"
    );

    // Dropping StagingDir cleans up the staging directory and any unpublished files
    let leftover = staging.file_path(next_idx);
    std::fs::write(&leftover, b"leftover").unwrap();
    assert!(leftover.exists());
    drop(staging);
    assert!(!staging_path.exists());

    assert_eq!(std::fs::read(dest.join("plain.txt")).unwrap(), b"existing");
}

#[tokio::test]
async fn run_bounded_groups_stops_before_starting_next_group_after_failure_at_concurrency_one() {
    let started = Arc::new(Mutex::new(Vec::new()));
    let err = run_bounded_groups(0..3usize, 1, None, |idx| {
        let started = started.clone();
        async move {
            started.lock().unwrap().push(idx);
            if idx == 0 {
                anyhow::bail!("group 0 failed");
            }
            Ok(())
        }
    })
    .await
    .unwrap_err();

    assert_eq!(err.to_string(), "group 0 failed");
    assert_eq!(*started.lock().unwrap(), vec![0]);
}

#[tokio::test]
async fn run_bounded_groups_bounds_concurrency_and_skips_queued_groups_on_error() {
    let started = Arc::new(Mutex::new(Vec::new()));
    let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let max_active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let first_started = Arc::new(tokio::sync::Notify::new());

    let err = run_bounded_groups(0..4usize, 2, None, |idx| {
        let started = started.clone();
        let active = active.clone();
        let max_active = max_active.clone();
        let first_started = first_started.clone();
        async move {
            started.lock().unwrap().push(idx);
            let current = active.fetch_add(1, Ordering::SeqCst) + 1;
            max_active.fetch_max(current, Ordering::SeqCst);
            if idx == 0 {
                first_started.notify_one();
                std::future::pending::<()>().await;
            }
            if idx == 1 {
                first_started.notified().await;
                active.fetch_sub(1, Ordering::SeqCst);
                anyhow::bail!("group 1 failed");
            }
            active.fetch_sub(1, Ordering::SeqCst);
            Ok(())
        }
    })
    .await
    .unwrap_err();

    assert_eq!(err.to_string(), "group 1 failed");
    assert!(max_active.load(Ordering::SeqCst) <= 2);
    let mut started = started.lock().unwrap().clone();
    started.sort();
    assert_eq!(started, vec![0, 1]);
}

#[tokio::test]
async fn export_staged_groups_at_concurrency_one_does_not_export_second_group_after_error() {
    let dir = tempfile::tempdir().unwrap();
    let blobs_dir = dir.path().join("store");
    let dest = dir.path().join("dest");
    std::fs::create_dir_all(&blobs_dir).unwrap();
    let store: Store = FsStore::load(&blobs_dir).await.unwrap().into();

    let src_file = dir.path().join("ok.bin");
    std::fs::write(&src_file, vec![0xABu8; 32 * 1024]).unwrap();
    let added = store
        .blobs()
        .add_path_with_opts(AddPathOptions {
            path: src_file,
            mode: ImportMode::Copy,
            format: BlobFormat::Raw,
        })
        .await
        .unwrap();
    let missing_hash = Hash::new(b"definitely-missing-from-store");

    let staging = StagingDir::create_in(&dest, "fail-fast").await.unwrap();
    let staging_path = staging.path().to_path_buf();
    let second_staged = staging.file_path(1);

    let result = export_staged_groups(
        &store,
        vec![
            (missing_hash, staging.file_path(0)),
            (added.hash, second_staged.clone()),
        ],
        1,
        None,
    )
    .await;
    let _ = store.shutdown().await;

    assert!(result.is_err());
    assert!(
        !second_staged.exists(),
        "second group must never be started after first group fails"
    );
    drop(staging);
    assert!(!staging_path.exists());
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0);
}

#[test]
fn group_targets_by_hash_serializes_identical_hashes_in_order() {
    let h1 = Hash::new(b"same");
    let h2 = Hash::new(b"other");
    let grouped = group_targets_by_hash(vec![(h1, "a"), (h2, "b"), (h1, "c")]);
    assert_eq!(grouped, vec![(h1, vec!["a", "c"]), (h2, vec!["b"])]);
}

#[tokio::test]
async fn publish_staged_files_stops_when_cancelled_and_cleans_up_after_worker_exits() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();

    let staging = StagingDir::create_in(&dest, "cancel-pub").await.unwrap();
    let staging_path = staging.path().to_path_buf();
    let mut entries = Vec::new();
    for idx in 0..8usize {
        let staged = staging.file_path(idx);
        std::fs::write(&staged, format!("file-{idx}")).unwrap();
        entries.push((staged, dest.join(format!("sub-{idx}")).join("item.txt")));
    }

    let cancel = Arc::new(CancelSignal::new());
    cancel.cancel();

    let published = publish_staged_files(entries, "cancel-pub".to_string(), None, cancel)
        .await
        .unwrap();
    assert!(!published);
    staging.cleanup().await;

    assert!(!staging_path.exists());
    assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0);
}

#[tokio::test]
async fn share_manager_cancel_waits_for_blocking_publisher_even_with_overlapping_cancels() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&dest).unwrap();

    let staging = StagingDir::create_for_targets(&dest, "cancel-mid", &[], Some(&data))
        .await
        .unwrap();
    let staging_path = staging.path().to_path_buf();
    let total_files = 400usize;
    let mut entries = Vec::with_capacity(total_files);
    for idx in 0..total_files {
        let staged = staging.file_path(idx);
        std::fs::write(&staged, format!("payload-{idx}")).unwrap();
        entries.push((staged, dest.join(format!("dir-{idx}")).join("item.txt")));
    }

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let manager = Arc::new(ShareManager::new(data.clone(), tx));
    let cancel = Arc::new(CancelSignal::new());
    let (done_tx, done_rx) = tokio::sync::watch::channel(false);
    manager.receives.lock().unwrap().insert(
        "cancel-mid".to_string(),
        ReceiveHandle {
            cancel: cancel.clone(),
            done: done_rx,
        },
    );
    let receives = manager.receives.clone();
    let data_for_task = data.clone();
    tokio::spawn(async move {
        let _finish = ReceiveFinishGuard {
            receives,
            id: "cancel-mid".to_string(),
            done: done_tx,
        };
        let _ = publish_staged_files(
            entries,
            "cancel-mid".to_string(),
            Some(data_for_task),
            cancel,
        )
        .await;
        staging.cleanup().await;
    });

    tokio::time::timeout(Duration::from_secs(5), async {
        while !dest.join("dir-0").join("item.txt").exists() {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("publisher never began writing");

    let m1 = manager.clone();
    let m2 = manager.clone();
    let ((), ()) = tokio::join!(m1.cancel("cancel-mid"), m2.cancel("cancel-mid"));

    assert!(!staging_path.exists());
    assert!(staging_record_files(&data).is_empty());
    assert!(!manager.receives.lock().unwrap().contains_key("cancel-mid"));
    let snapshot_after_cancel = files_under(&dest);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(files_under(&dest), snapshot_after_cancel);
}

#[cfg(unix)]
#[tokio::test]
async fn fallback_publish_does_not_clobber_or_unlink_dangling_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path();
    let staging = StagingDir::create_in(dest, "symlink-test").await.unwrap();
    let staged = staging.file_path(0);
    std::fs::write(&staged, b"payload").unwrap();

    let link = dest.join("dangling.txt");
    std::os::unix::fs::symlink(dest.join("does-not-exist"), &link).unwrap();

    assert!(!try_publish_file_fallback_sync(&staged, &link).unwrap());
    assert!(std::fs::symlink_metadata(&link).is_ok());
    assert!(staged.exists());

    let published =
        publish_staged_file_sync(&staged, link.clone(), "symlink-test", None, None).unwrap();
    assert_eq!(published, dest.join("dangling (1).txt"));
    assert!(std::fs::symlink_metadata(&link).is_ok());
    assert_eq!(std::fs::read(&published).unwrap(), b"payload");
    staging.cleanup().await;
}

#[test]
fn probe_atomic_noreplace_succeeds_and_leaves_no_probe_files() {
    let dir = tempfile::tempdir().unwrap();
    probe_atomic_noreplace_in_dir(dir.path()).unwrap();
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[tokio::test]
async fn publish_rejects_targets_resolving_into_another_live_staging_dir() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();

    let other_stage = StagingDir::create_in(&dest, "other").await.unwrap();
    let other_name = other_stage
        .path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    assert_eq!(
        sanitize_rel_path(&format!("{other_name}/evil.txt")),
        PathBuf::from(format!("_{other_name}")).join("evil.txt")
    );

    let my_stage = StagingDir::create_in(&dest, "mine").await.unwrap();
    let my_payload = my_stage.file_path(0);
    std::fs::write(&my_payload, b"data").unwrap();

    let direct_target = other_stage.path().join("evil.txt");
    let err = publish_staged_file_sync(&my_payload, direct_target, "mine", None, None).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

    #[cfg(unix)]
    {
        let alias = dest.join("sneaky-link");
        std::os::unix::fs::symlink(other_stage.path(), &alias).unwrap();
        let err = publish_staged_file_sync(
            &my_payload,
            alias.join("nested").join("evil.txt"),
            "mine",
            None,
            None,
        )
        .unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        let leaf_symlink = dest.join("report.txt");
        std::os::unix::fs::symlink(other_stage.path(), &leaf_symlink).unwrap();
        let published =
            publish_staged_file_sync(&my_payload, leaf_symlink.clone(), "mine", None, None)
                .unwrap();
        assert_eq!(published, dest.join("report (1).txt"));
        assert_eq!(std::fs::read(&published).unwrap(), b"data");
        assert!(std::fs::symlink_metadata(&leaf_symlink)
            .unwrap()
            .file_type()
            .is_symlink());
    }

    my_stage.cleanup().await;
    other_stage.cleanup().await;
}
