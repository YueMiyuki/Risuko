use super::*;
use crate::engine::manager::test_support::*;

async fn install_uploader(mgr: &TaskManager) {
    let mut config = UploadConfig::new(mgr.ed2k_user_hash, 0);
    config.bind_addr = std::net::Ipv4Addr::LOCALHOST;
    config.registry = mgr.ed2k_shares.clone();
    *mgr.ed2k_upload.write() = UploadRuntime::Running(Ed2kUploader::bind(config).await.unwrap());
}

#[tokio::test]
async fn finished_ed2k_download_seeds_until_its_goal() {
    use crate::engine::ed2k::share::{hash_file, SharedFile};
    let dir = tempfile::tempdir().unwrap();
    let data: Vec<u8> = (0..9_729_000u32).map(|i| (i % 251) as u8).collect();
    let source_path = dir.path().join("source.bin");
    std::fs::write(&source_path, &data).unwrap();
    let (hash, hashset) = hash_file(&source_path, &CancellationToken::new()).unwrap();

    let mut source_config = UploadConfig::new(crate::engine::ed2k::protocol::new_user_hash(), 0);
    source_config.bind_addr = std::net::Ipv4Addr::LOCALHOST;
    let source = Ed2kUploader::bind(source_config).await.unwrap();
    let _offer = source.share(SharedFile::complete(
        hash,
        "source.bin",
        data.len() as u64,
        source_path,
        hashset,
    ));

    let mgr = make_test_manager(Vec::new());
    install_uploader(&mgr).await;
    {
        let mut options = mgr.options.write().await;
        options.set("ed2k-server".into(), Value::from("127.0.0.1:1"));
        options.set("enable-seeding".into(), Value::Bool(true));
        options.set("keep-seeding".into(), Value::Bool(true));
        options.set("seed-ratio".into(), Value::from(2));
        let out = dir.path().join("out");
        options.set("dir".into(), Value::from(out.to_str().unwrap()));
    }
    let taken = dir.path().join("out").join("got.bin");
    std::fs::create_dir_all(taken.parent().unwrap()).unwrap();
    std::fs::write(&taken, b"someone else's file").unwrap();
    let uri = format!(
        "ed2k://|file|got.bin|{}|{}|/|sources,127.0.0.1:{}|/",
        data.len(),
        hex::encode(hash),
        source.port()
    );
    let mut events = mgr.events.subscribe();
    let gid = mgr.add_ed2k_task(&uri, Map::new()).await.unwrap();

    wait_for("the task to start seeding", async || {
        mgr.tasks
            .read()
            .await
            .iter()
            .any(|t| t.gid == gid && t.seeder && t.status == TaskStatus::Active)
    })
    .await;
    wait_for("the complete share", async || {
        mgr.ed2k_shares
            .get(&hash)
            .is_some_and(|file| file.is_complete())
    })
    .await;
    let path = dir.path().join("out").join("got.1.bin");
    let claimed = || crate::engine::ed2k::partial::PathClaim::acquire(&path).is_err();
    assert_eq!(std::fs::read(&path).unwrap(), data);
    assert_eq!(std::fs::read(&taken).unwrap(), b"someone else's file");
    assert!(claimed());
    {
        let tasks = mgr.tasks.read().await;
        let task = tasks.iter().find(|t| t.gid == gid).unwrap();
        assert_eq!(task.out, "got.1.bin");
        assert_eq!(task.files[0].path, path.to_string_lossy());
        assert_eq!(task.completed_length, data.len() as u64);
    }

    mgr.pause(&gid).await.unwrap();
    wait_for("the share to be withdrawn", async || {
        mgr.ed2k_shares.get(&hash).is_none() && mgr.active_downloads.read().await.is_empty()
    })
    .await;
    assert!(!claimed());
    {
        let tasks = mgr.tasks.read().await;
        let task = tasks.iter().find(|t| t.gid == gid).unwrap();
        assert_eq!(task.status, TaskStatus::Paused);
        assert!(task.seeder);
    }

    mgr.unpause(&gid).await.unwrap();
    wait_for("the share to return", async || {
        mgr.ed2k_shares
            .get(&hash)
            .is_some_and(|file| file.is_complete())
    })
    .await;
    mgr.update_progress().await;
    assert!(claimed());
    let full = data.len().to_string();
    {
        let tasks = mgr.tasks.read().await;
        let task = tasks.iter().find(|t| t.gid == gid).unwrap();
        assert_eq!((task.status, task.seeder), (TaskStatus::Active, true));
        assert_eq!(task.completed_length, data.len() as u64);
        assert_eq!(task.files[0].completed_length, full);
    }
    switch_seeding(&mgr, false).await;
    mgr.update_progress().await;
    wait_for("the share to be withdrawn at the goal", async || {
        mgr.ed2k_shares.get(&hash).is_none() && mgr.active_downloads.read().await.is_empty()
    })
    .await;
    {
        let tasks = mgr.tasks.read().await;
        let task = tasks.iter().find(|t| t.gid == gid).unwrap();
        assert_eq!((task.status, task.seeder), (TaskStatus::Complete, false));
        assert_eq!(task.completed_length, data.len() as u64);
    }
    assert!(!claimed());
    let mut completions = Vec::new();
    while let Ok(event) = events.try_recv() {
        match event {
            EngineEvent::BtDownloadComplete { seeding, .. } => completions.push(("bt", seeding)),
            EngineEvent::DownloadComplete { seeded, .. } => completions.push(("done", seeded)),
            _ => {}
        }
    }
    assert_eq!(completions, [("bt", true), ("done", true)]);
}

#[tokio::test]
async fn resumed_ed2k_seeders_that_cannot_share() {
    let dir = tempfile::tempdir().unwrap();
    let paused_seeder = |gid: &str| {
        let mut task = DownloadTask::new_simple_protocol(
            gid.into(),
            TaskKind::Ed2k,
            "ed2k://|file|gone.bin|1000|0123456789abcdef0123456789abcdef|/".into(),
            "gone.bin".into(),
            1000,
            dir.path().to_string_lossy().into(),
            None,
            Map::new(),
        );
        task.total_length = 1000;
        task.completed_length = 1000;
        task.seeder = true;
        task.seeding_since = 1;
        task.status = TaskStatus::Paused;
        task
    };
    let mgr = make_test_manager(vec![
        paused_seeder("off"),
        paused_seeder("failed"),
        paused_seeder("missing"),
    ]);
    switch_seeding(&mgr, true).await;
    let mut events = mgr.events.subscribe();
    let settled = async |gid: &str, status: TaskStatus| {
        mgr.unpause(gid).await.unwrap();
        wait_for(gid, async || {
            mgr.tasks
                .read()
                .await
                .iter()
                .any(|t| t.gid == gid && t.status == status)
                && mgr.active_downloads.read().await.is_empty()
        })
        .await;
        mgr.tasks
            .read()
            .await
            .iter()
            .find(|t| t.gid == gid)
            .cloned()
            .unwrap()
    };

    let off = settled("off", TaskStatus::Complete).await;
    assert!(!off.seeder);
    assert_eq!(off.completed_length, 1000);

    *mgr.ed2k_upload.write() = UploadRuntime::Failed("port busy".into());
    let failed = settled("failed", TaskStatus::Error).await;
    assert!(failed.seeder);
    assert!(failed.error_message.unwrap().contains("port busy"));

    install_uploader(&mgr).await;
    let missing = settled("missing", TaskStatus::Complete).await;
    assert!(!missing.seeder);

    while let Ok(event) = events.try_recv() {
        assert!(!matches!(event, EngineEvent::DownloadComplete { .. }));
    }
}

#[test]
fn cancelled_ed2k_kad_lookup_is_not_serialized_as_complete() {
    let status = KadLookupStatus {
        state: KadState::Stopped,
        ..KadLookupStatus::default()
    };

    assert_eq!(ed2k_kad_task_status(&status).state, "disabled");
}

#[tokio::test]
async fn ed2k_partials_are_kept_while_another_task_targets_them() {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("f.bin.part");
    let met = dir.path().join("f.bin.part.met");
    write_ed2k_partial(&dir.path().join("f.bin"), ED2K_HASH);
    let task = |gid: &str, status: TaskStatus| ed2k_task_in(dir.path(), gid, status);
    let mgr = make_test_manager(vec![
        task("a", TaskStatus::Paused),
        task("b", TaskStatus::Paused),
        task("c", TaskStatus::Error),
        task("d", TaskStatus::Error),
    ]);

    mgr.remove("a").await.unwrap();
    mgr.remove("b").await.unwrap();
    mgr.remove_download_result("c").await.unwrap();
    assert!(part.exists() && met.exists());

    mgr.purge_download_result().await;
    assert!(!part.exists() && !met.exists());
}

#[tokio::test]
async fn removing_a_renamed_ed2k_task_cleans_its_own_partial_only() {
    let dir = tempfile::tempdir().unwrap();
    write_ed2k_partial(&dir.path().join("f.bin"), ED2K_HASH);
    write_ed2k_partial(&dir.path().join("f.1.bin"), ED2K_HASH);
    let mut renamed = ed2k_task_in(dir.path(), "a", TaskStatus::Paused);
    renamed.out = "f.1.bin".into();
    let mgr = make_test_manager(vec![renamed]);

    mgr.remove("a").await.unwrap();
    assert!(!dir.path().join("f.1.bin.part").exists());
    assert!(!dir.path().join("f.1.bin.part.met").exists());
    assert!(dir.path().join("f.bin.part").exists());
    assert!(dir.path().join("f.bin.part.met").exists());
}

#[tokio::test]
async fn removing_an_ed2k_task_deletes_only_partials_its_link_owns() {
    let dir = tempfile::tempdir().unwrap();
    let fin = dir.path().join("f.bin");
    let part = dir.path().join("f.bin.part");

    write_ed2k_partial(&fin, ED2K_HASH);
    let mgr = make_test_manager(vec![
        ed2k_task_for(dir.path(), "owner", ED2K_HASH, TaskStatus::Paused),
        ed2k_task_for(dir.path(), "queued", OTHER_ED2K_HASH, TaskStatus::Waiting),
    ]);
    mgr.remove("owner").await.unwrap();
    assert!(!part.exists());

    write_ed2k_partial(&fin, OTHER_ED2K_HASH);
    let mgr = make_test_manager(vec![
        ed2k_task_for(dir.path(), "queued", ED2K_HASH, TaskStatus::Waiting),
        ed2k_task_for(dir.path(), "owner", OTHER_ED2K_HASH, TaskStatus::Paused),
    ]);
    mgr.remove("queued").await.unwrap();
    mgr.remove_download_result("queued").await.unwrap();
    assert!(part.exists());
}

#[tokio::test]
async fn ed2k_partials_are_kept_while_a_removed_worker_unwinds() {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("f.bin.part");
    std::fs::write(&part, b"partial").unwrap();
    let mgr = make_test_manager(vec![
        ed2k_task_in(dir.path(), "a", TaskStatus::Removed),
        ed2k_task_in(dir.path(), "b", TaskStatus::Paused),
    ]);
    mgr.active_downloads
        .write()
        .await
        .insert("a".into(), fake_worker(next_worker_epoch()));

    mgr.remove("b").await.unwrap();
    assert!(part.exists());

    mgr.active_downloads.write().await.remove("a");
    mgr.purge_download_result().await;
    assert!(!part.exists());
}

#[tokio::test]
async fn removing_an_ed2k_task_waits_for_its_worker_before_cleanup() {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("f.bin.part");
    std::fs::write(&part, b"partial").unwrap();
    let mgr = make_test_manager(vec![ed2k_task_in(dir.path(), "a", TaskStatus::Active)]);
    let worker = fake_worker(next_worker_epoch());
    let cancel = worker.cancel_token.clone();
    mgr.active_downloads
        .write()
        .await
        .insert("a".into(), worker);
    let active = mgr.active_downloads.clone();
    tokio::spawn(async move {
        cancel.cancelled().await;
        tokio::time::sleep(Duration::from_millis(100)).await;
        active.write().await.remove("a");
    });

    mgr.remove("a").await.unwrap();
    assert!(!part.exists());
}
