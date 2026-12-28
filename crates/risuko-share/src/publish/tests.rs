use super::*;
use crate::{stage::Stages, test_support::files_under, Finished, ShareManager, Transfer};
use std::{sync::Arc, time::Duration};

#[cfg(unix)]
#[tokio::test]
async fn export_copies_when_the_store_file_cannot_be_renamed() {
    use iroh_blobs::{
        api::blobs::{AddPathOptions, ImportMode},
        store::fs::FsStore,
        BlobFormat,
    };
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
    std::fs::set_permissions(&owned, std::fs::Permissions::from_mode(0o500)).unwrap();
    let target = dir.path().join("out.bin");
    let result = export(&store, vec![(added.hash, target.clone())], 1).await;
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

    let result = publish(entries, dir.path(), &Cancel::default()).await;

    assert!(result.is_err());
    assert!(!first.exists());
}

#[tokio::test]
async fn publishing_numbers_names_that_are_taken_and_replaces_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    std::fs::create_dir_all(dest.join("subdir")).unwrap();
    std::fs::write(dest.join("plain.txt"), b"existing").unwrap();
    let records = dir.path().join("data");

    let put = |name: &str, content: &str| -> PathBuf {
        let staged = dir.path().join("staged");
        std::fs::write(&staged, content).unwrap();
        let published = place(&staged, &dest.join(name), &records, &Cancel::default()).unwrap();
        assert!(!staged.exists());
        assert_eq!(std::fs::read(&published).unwrap(), content.as_bytes());
        published
    };

    assert_eq!(put("plain.txt", "first"), dest.join("plain (1).txt"));
    assert_eq!(put("plain.txt", "second"), dest.join("plain (2).txt"));
    assert_eq!(
        put("plain (1).txt", "third"),
        dest.join("plain (1) (1).txt")
    );
    assert_eq!(put("subdir", "file"), dest.join("subdir (1)"));
    assert_eq!(put("new/unique.txt", "new"), dest.join("new/unique.txt"));

    // Whatever the file system takes for the same name must not be replaced either
    for (one, other) in [("case.txt", "CASE.TXT"), ("\u{e9}.txt", "e\u{301}.txt")] {
        put(one, "one");
        put(other, "other");
        assert_eq!(std::fs::read(dest.join(one)).unwrap(), b"one");
    }
    assert_eq!(std::fs::read(dest.join("plain.txt")).unwrap(), b"existing");
}

#[cfg(unix)]
#[test]
fn a_dangling_link_counts_as_a_taken_name() {
    let dir = tempfile::tempdir().unwrap();
    let staged = dir.path().join("staged");
    std::fs::write(&staged, b"payload").unwrap();
    let link = dir.path().join("dangling.txt");
    std::os::unix::fs::symlink(dir.path().join("does-not-exist"), &link).unwrap();

    let published = move_to_free_name(&staged, &link).unwrap();

    assert_eq!(published, dir.path().join("dangling (1).txt"));
    assert!(std::fs::symlink_metadata(&link).unwrap().is_symlink());
    assert!(!dir.path().join("does-not-exist").exists());
}

#[test]
fn publishing_into_a_staging_folder_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    std::fs::create_dir_all(&dest).unwrap();
    let records = dir.path().join("data");
    let other = Stage::create(&dest, &records).unwrap();
    let staged = dir.path().join("staged");
    std::fs::write(&staged, b"data").unwrap();
    let put = |target: PathBuf| place(&staged, &target, &records, &Cancel::default());

    let err = put(other.dir.join("evil.txt")).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    #[cfg(unix)]
    {
        let alias = dest.join("sneaky-link");
        std::os::unix::fs::symlink(&other.dir, &alias).unwrap();
        let err = put(alias.join("nested/evil.txt")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
        // A link as the last part is only a taken name
        assert_eq!(put(alias).unwrap(), dest.join("sneaky-link (1)"));
    }
}

#[tokio::test]
async fn a_cancelled_publish_moves_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let staged = dir.path().join("staged");
    std::fs::write(&staged, b"payload").unwrap();
    let cancel = Cancel::default();
    cancel.cancel();

    let target = dir.path().join("sub/item.txt");
    let result = publish(vec![(staged, target)], dir.path(), &cancel).await;

    assert!(result.is_err());
    assert_eq!(files_under(dir.path()), [PathBuf::from("staged")]);
}

#[tokio::test]
async fn cancel_returns_only_after_the_publisher_has_stopped() {
    let dir = tempfile::tempdir().unwrap();
    let dest = dir.path().join("dest");
    let data = dir.path().join("data");
    std::fs::create_dir_all(&dest).unwrap();
    let mut stages = Stages::new(&dest, &data);
    let targets: Vec<PathBuf> = (0..400)
        .map(|index| dest.join(format!("dir-{index}/item.txt")))
        .collect();
    let staged = stages.place(targets.clone()).await.unwrap();
    for file in &staged {
        std::fs::write(file, b"payload").unwrap();
    }

    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let manager = Arc::new(ShareManager::new(data.clone(), tx));
    let cancel = Cancel::default();
    let (done_tx, done) = tokio::sync::watch::channel(());
    let handle = Transfer::Receiving {
        cancel: cancel.clone(),
        done,
    };
    crate::lock(&manager.transfers).insert("mid".into(), handle);
    let finished = Finished {
        transfers: manager.transfers.clone(),
        id: "mid".into(),
        _done: done_tx,
    };
    let entries = staged.into_iter().zip(targets).collect();
    let records = data.clone();
    let publisher = tokio::spawn(async move {
        let _finished = finished;
        let _ = publish(entries, &records, &cancel).await;
        stages.remove().await;
    });

    // Every staged file is flushed first, which takes long on a slow disk
    tokio::time::timeout(Duration::from_secs(60), async {
        while !dest.join("dir-0/item.txt").exists() {
            assert!(!publisher.is_finished(), "publisher stopped early");
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("publisher never began writing");

    tokio::join!(manager.cancel("mid"), manager.cancel("mid"));

    assert!(crate::stage::records(&data).is_empty());
    assert!(crate::lock(&manager.transfers).is_empty());
    let after_cancel = files_under(&dest);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert_eq!(files_under(&dest), after_cancel);
}
