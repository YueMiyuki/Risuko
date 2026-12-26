use super::*;
use crate::engine::manager::test_support::*;

async fn slsk_dirs(mgr: &TaskManager) -> Vec<String> {
    let mut dirs: Vec<String> = mgr
        .tasks
        .read()
        .await
        .iter()
        .filter(|task| task.kind == TaskKind::Slsk)
        .map(|task| task.dir.replace('\\', "/"))
        .collect();
    dirs.sort();
    dirs
}

#[tokio::test]
async fn soulseek_downloads_use_their_own_directory_and_keep_folder_structure() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let general = dir.path().join("general").to_string_lossy().into_owned();
    let soulseek = dir.path().join("soulseek").to_string_lossy().into_owned();
    {
        let mut options = mgr.options.write().await;
        options
            .global
            .insert("dir".into(), Value::String(general.clone()));
        options
            .global
            .insert("slsk-download-dir".into(), Value::String(soulseek.clone()));
    }
    let files = vec![
        ("Music\\Artist\\Album\\01.mp3".to_string(), 1),
        ("Music\\Artist\\Album\\CD2\\02.mp3".to_string(), 1),
    ];
    mgr.slsk_download_files("bob", files, Some("Music\\Artist\\Album"), paused())
        .await
        .unwrap();
    let root = soulseek.replace('\\', "/");
    assert_eq!(
        slsk_dirs(&mgr).await,
        [format!("{root}/Album"), format!("{root}/Album/CD2")]
    );
}

#[tokio::test]
async fn single_files_follow_the_parent_folder_option() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let general = dir.path().join("general").to_string_lossy().into_owned();
    {
        let mut options = mgr.options.write().await;
        options
            .global
            .insert("dir".into(), Value::String(general.clone()));
    }
    let single = vec![("Music\\Some Album\\01.mp3".to_string(), 1)];
    mgr.slsk_download_files("bob", single.clone(), None, paused())
        .await
        .unwrap();
    let base = general.replace('\\', "/");
    assert_eq!(slsk_dirs(&mgr).await, std::slice::from_ref(&base));
    mgr.tasks.write().await.clear();

    mgr.options
        .write()
        .await
        .global
        .insert("slsk-file-in-parent-folder".into(), Value::Bool(true));
    mgr.slsk_download_files("bob", single, None, paused())
        .await
        .unwrap();
    assert_eq!(slsk_dirs(&mgr).await, [format!("{base}/Some Album")]);
    mgr.tasks.write().await.clear();

    let uri = "slsk://bob/Music/Album/x.mp3";
    mgr.add_legacy_p2p_task(TaskKind::Slsk, uri, paused())
        .await
        .unwrap();
    assert_eq!(slsk_dirs(&mgr).await, [format!("{base}/Album")]);
    mgr.tasks.write().await.clear();

    let mut explicit = paused();
    explicit.insert("dir".into(), Value::String(format!("{base}/chosen")));
    mgr.add_legacy_p2p_task(TaskKind::Slsk, uri, explicit)
        .await
        .unwrap();
    assert_eq!(slsk_dirs(&mgr).await, [format!("{base}/chosen")]);
}

#[tokio::test]
async fn editing_a_paused_soulseek_task_keeps_its_partial_file() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let old = dir.path().join("old").to_string_lossy().into_owned();
    let new = dir.path().join("new").to_string_lossy().into_owned();
    let uri = "slsk://bob/Music/x.mp3";
    let mut options = paused();
    options.insert("dir".into(), old.clone().into());
    let gid = mgr
        .add_legacy_p2p_task(TaskKind::Slsk, uri, options)
        .await
        .unwrap();
    let part = |dir: &str| crate::engine::slsk::partial_path_for_uri(uri, dir).unwrap();
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(part(&old), b"half").unwrap();

    let renamed = TaskPatch {
        out: Some("mine.mp3".into()),
        ..Default::default()
    };
    assert!(
        mgr.update_task(&gid, renamed)
            .await
            .unwrap()
            .progress_preserved
    );
    assert!(part(&old).exists());

    let moved = TaskPatch {
        dir: Some(new.clone()),
        ..Default::default()
    };
    assert!(
        mgr.update_task(&gid, moved)
            .await
            .unwrap()
            .progress_preserved
    );
    let target = mgr.tasks.read().await[0].dir.clone();
    assert_eq!(std::fs::read(part(&target)).unwrap(), b"half");
}

#[tokio::test]
async fn a_soulseek_partial_never_follows_a_task_to_another_remote_file() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let old = dir.path().join("old").to_string_lossy().into_owned();
    let new = dir.path().join("new").to_string_lossy().into_owned();
    let uri = "slsk://bob/Music/x.mp3";
    let other = "slsk://bob/Music/y.mp3";
    let mut options = paused();
    options.insert("dir".into(), old.clone().into());
    let gid = mgr
        .add_legacy_p2p_task(TaskKind::Slsk, uri, options)
        .await
        .unwrap();
    let part = |uri: &str, dir: &str| crate::engine::slsk::partial_path_for_uri(uri, dir).unwrap();
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(part(uri, &old), b"half").unwrap();

    let patch = TaskPatch {
        uris: Some(vec![other.into()]),
        dir: Some(new),
        ..Default::default()
    };
    assert!(
        !mgr.update_task(&gid, patch)
            .await
            .unwrap()
            .progress_preserved
    );
    let target = mgr.tasks.read().await[0].dir.clone();
    assert!(!part(other, &target).exists());
    assert_eq!(std::fs::read(part(uri, &old)).unwrap(), b"half");
}

#[tokio::test]
async fn a_soulseek_partial_is_claimed_by_every_task_for_that_file() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let folder = dir.path().to_string_lossy().into_owned();
    let uri = "slsk://bob/Music/x.mp3";
    let mut gids = Vec::new();
    for _ in 0..2 {
        let mut options = paused();
        options.insert("dir".into(), folder.clone().into());
        gids.push(
            mgr.add_legacy_p2p_task(TaskKind::Slsk, uri, options)
                .await
                .unwrap(),
        );
    }
    let task_dir = mgr.tasks.read().await[0].dir.clone();
    let part = crate::engine::slsk::partial_path_for_uri(uri, &task_dir).unwrap();
    for status in [TaskStatus::Paused, TaskStatus::Error] {
        mgr.tasks.write().await[0].status = status;
        assert!(mgr.is_path_claimed_by_other_task(&gids[1], &part).await);
    }
    mgr.tasks.write().await[0].status = TaskStatus::Complete;
    assert!(!mgr.is_path_claimed_by_other_task(&gids[1], &part).await);
}

#[tokio::test]
async fn a_link_download_is_listed_under_the_name_it_will_be_saved_as() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let mut options = paused();
    options.insert("out".into(), "my/own.iso".into());
    mgr.add_legacy_p2p_task(
        TaskKind::Gnutella,
        "gnutella://h:6346/?urn=urn:sha1:ABC&dn=theirs.iso&xl=10",
        options,
    )
    .await
    .unwrap();
    assert_eq!(mgr.tasks.read().await[0].out, "my_own.iso");
}

#[tokio::test]
async fn a_soulseek_task_takes_the_requested_name_and_only_soulseek_links() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let mut options = paused();
    options.insert("out".into(), "mine.mp3".into());
    let gid = mgr
        .add_legacy_p2p_task(TaskKind::Slsk, "slsk://bob/Music/x.mp3", options)
        .await
        .unwrap();
    assert_eq!(mgr.tasks.read().await[0].out, "mine.mp3");

    let other = mgr
        .update_task(
            &gid,
            TaskPatch {
                uris: Some(vec!["gnutella:?xt=urn:sha1:abc".into()]),
                ..Default::default()
            },
        )
        .await;
    assert!(other.is_err_and(|error| error.starts_with("Unsupported URI scheme")));
}
