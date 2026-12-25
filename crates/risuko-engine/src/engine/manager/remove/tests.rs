use super::*;
use crate::engine::manager::test_support::*;
use crate::engine::part_claim::DeletedDownload;

#[tokio::test(start_paused = true)]
async fn removing_tasks_tells_the_host_the_task_list_changed() {
    let dir = tempfile::TempDir::new().unwrap();
    let (mgr, sink, notifier) = notified_manager(
        &dir,
        vec![
            make_task("a", TaskStatus::Paused),
            make_task("b", TaskStatus::Complete),
            make_task("c", TaskStatus::Error),
        ],
    )
    .await;

    mgr.remove("a").await.unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(sink.count(), 1);

    tokio::time::sleep(Duration::from_secs(2)).await;
    mgr.remove_download_result("b").await.unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(sink.count(), 2);

    tokio::time::sleep(Duration::from_secs(2)).await;
    mgr.purge_download_result().await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(sink.count(), 3);
    assert!(mgr.tasks.read().await.is_empty());

    tokio::time::sleep(Duration::from_secs(2)).await;
    mgr.purge_download_result().await;
    assert!(mgr.remove("missing").await.is_err());
    assert!(mgr.remove_download_result("missing").await.is_err());
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(sink.count(), 3);

    notifier.abort();
}

#[tokio::test(start_paused = true)]
async fn the_cap_on_finished_tasks_tells_the_host_when_it_evicts() {
    let dir = tempfile::TempDir::new().unwrap();
    let finished = (0..=TaskManager::MAX_STOPPED_RESULTS)
        .map(|i| make_task(&format!("done-{i}"), TaskStatus::Complete))
        .collect();
    let (mgr, sink, notifier) = notified_manager(&dir, finished).await;

    mgr.enforce_result_cap().await;
    tokio::time::sleep(Duration::from_millis(10)).await;
    assert_eq!(sink.count(), 1);
    assert_eq!(
        mgr.tasks.read().await.len(),
        TaskManager::MAX_STOPPED_RESULTS
    );

    tokio::time::sleep(Duration::from_secs(2)).await;
    mgr.enforce_result_cap().await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    assert_eq!(sink.count(), 1);

    notifier.abort();
}

#[tokio::test]
async fn a_torrent_evicted_by_the_cap_loses_its_saved_torrent_file() {
    let dir = tempfile::TempDir::new().unwrap();
    let hash = "aa".repeat(20);
    let mut oldest = make_torrent_task("oldest", TaskStatus::Complete);
    oldest.info_hash = Some(hash.clone());
    let finished = std::iter::once(oldest)
        .chain(
            (1..=TaskManager::MAX_STOPPED_RESULTS)
                .map(|i| make_task(&format!("done-{i}"), TaskStatus::Complete)),
        )
        .collect();
    let saved = dir.path().join("torrents").join(format!("{hash}.torrent"));
    std::fs::create_dir_all(saved.parent().unwrap()).unwrap();
    std::fs::write(&saved, b"d4:infod4:name4:testee").unwrap();
    let mgr = make_test_manager_in(&dir, finished);

    mgr.enforce_result_cap().await;

    assert!(mgr.tasks.read().await.iter().all(|t| t.gid != "oldest"));
    assert!(!saved.exists());
}

#[tokio::test]
async fn a_failed_ed2k_task_evicted_by_the_cap_loses_its_partial() {
    let dir = tempfile::TempDir::new().unwrap();
    let downloads = dir.path().join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    let fin = downloads.join("f.bin");
    write_ed2k_partial(&fin, ED2K_HASH);
    std::fs::write(&fin, b"keep").unwrap();
    let finished = std::iter::once(ed2k_task_in(&downloads, "failed", TaskStatus::Error))
        .chain(
            (1..=TaskManager::MAX_STOPPED_RESULTS)
                .map(|i| make_task(&format!("done-{i}"), TaskStatus::Complete)),
        )
        .collect();
    let mgr = make_test_manager_in(&dir, finished);

    mgr.enforce_result_cap().await;

    assert!(mgr.tasks.read().await.iter().all(|t| t.gid != "failed"));
    assert!(!downloads.join("f.bin.part").exists());
    assert!(!downloads.join("f.bin.part.met").exists());
    assert!(fin.exists());
}

#[tokio::test]
async fn unpause_clears_a_failed_torrent_and_marks_the_resume() {
    let mut failed = make_torrent_task("t", TaskStatus::Error);
    failed.seeder = true;
    failed.error_code = Some("1".into());
    failed.error_message = Some("Disk write failed: No space left on device".into());
    let mgr = make_test_manager(vec![failed]);

    mgr.unpause("t").await.unwrap();

    let tasks = mgr.tasks.read().await;
    assert_eq!(tasks[0].status, TaskStatus::Active);
    assert!(tasks[0].error_message.is_none());
    assert_eq!(mgr.torrent_resume_seq.load(Ordering::SeqCst), 1);
    drop(tasks);
    assert!(mgr.unpause("t").await.is_err());
}

#[tokio::test]
async fn resuming_a_seeder_with_newly_selected_files_downloads_them() {
    let paused_seeder = |gid: &str, selection: &str| {
        let mut task = make_torrent_task(gid, TaskStatus::Paused);
        task.seeder = true;
        task.files = [("10", "10"), ("10", "0")]
            .iter()
            .enumerate()
            .map(|(i, (length, done))| DownloadFile {
                index: (i + 1).to_string(),
                path: format!("/dl/{i}"),
                length: (*length).into(),
                completed_length: (*done).into(),
                selected: "true".into(),
                uris: Vec::new(),
            })
            .collect();
        task.options
            .insert("select-file".into(), Value::from(selection));
        task
    };
    let mgr = make_test_manager(vec![
        paused_seeder("more", "1,2"),
        paused_seeder("same", "1"),
        paused_seeder("all", "1,2"),
    ]);
    mgr.unpause("more").await.unwrap();
    mgr.unpause("same").await.unwrap();
    mgr.unpause_all().await;
    let states: Vec<_> = mgr
        .tasks
        .read()
        .await
        .iter()
        .map(|t| (t.status, t.seeder))
        .collect();
    assert_eq!(
        states,
        [
            (TaskStatus::Active, false),
            (TaskStatus::Complete, false),
            (TaskStatus::Active, false),
        ]
    );
}

#[tokio::test]
async fn unpause_clears_the_usenet_warning() {
    let mut paused = make_torrent_task("t", TaskStatus::Paused);
    paused.usenet_warning = Some("cleanup-incomplete".into());
    let mut other = make_torrent_task("u", TaskStatus::Paused);
    other.usenet_warning = Some("cleanup-incomplete".into());
    let mgr = make_test_manager(vec![paused, other]);

    mgr.unpause("t").await.unwrap();
    assert!(mgr.tasks.read().await[0].usenet_warning.is_none());

    mgr.unpause_all().await;
    assert!(mgr.tasks.read().await[1].usenet_warning.is_none());
}

#[tokio::test]
async fn unpause_all_resumes_paused_torrents_and_leaves_failed_ones() {
    let mgr = make_test_manager(vec![
        make_torrent_task("p", TaskStatus::Paused),
        make_torrent_task("e", TaskStatus::Error),
    ]);

    mgr.unpause_all().await;

    let tasks = mgr.tasks.read().await;
    assert_eq!(tasks[0].status, TaskStatus::Active);
    assert_eq!(tasks[1].status, TaskStatus::Error);
    assert_eq!(mgr.torrent_resume_seq.load(Ordering::SeqCst), 1);
}

fn task_with_options(gid: &str, status: TaskStatus) -> DownloadTask {
    let mut task = make_task(gid, status);
    task.options
        .insert("cookie".into(), Value::String("session=1".into()));
    task.options
        .insert("user-agent".into(), Value::String("Agent/1".into()));
    task.options
        .insert("split".into(), Value::String("8".into()));
    task.error_code = Some("403".into());
    task.error_message = Some("Forbidden".into());
    task
}

fn removed_torrent(gid: &str, info_hash: Option<&str>) -> DownloadTask {
    let mut task = DownloadTask::new_torrent(gid.into(), "/dl".into(), None, Map::new());
    task.status = TaskStatus::Removed;
    task.info_hash = info_hash.map(str::to_string);
    task.error_code = Some("1".into());
    task.error_message = Some("Tracker failed".into());
    task
}

#[tokio::test]
async fn restart_task_resumes_a_failed_task_with_its_options() {
    let task = task_with_options("f", TaskStatus::Error);
    let options = task.options.clone();
    let mgr = make_test_manager(vec![task]);
    mgr.shutting_down.store(true, Ordering::Release);

    mgr.restart_task("f").await.expect("restart");

    let tasks = mgr.tasks.read().await;
    let t = &tasks[0];
    assert!(matches!(t.status, TaskStatus::Waiting | TaskStatus::Active));
    assert!(t.error_code.is_none());
    assert!(t.error_message.is_none());
    assert_eq!(t.options, options);
}

#[tokio::test]
async fn restart_task_revives_a_removed_task() {
    let mut task = task_with_options("r", TaskStatus::Removed);
    task.download_speed = 512;
    task.upload_speed = 64;
    let (uris, options) = (task.uris.clone(), task.options.clone());
    let mgr = make_test_manager(vec![task]);
    mgr.shutting_down.store(true, Ordering::Release);

    mgr.restart_task("r").await.expect("restart");

    let tasks = mgr.tasks.read().await;
    let t = &tasks[0];
    assert!(matches!(t.status, TaskStatus::Waiting | TaskStatus::Active));
    assert!(t.error_code.is_none());
    assert!(t.error_message.is_none());
    assert_eq!(t.download_speed, 0);
    assert_eq!(t.upload_speed, 0);
    assert_eq!(t.uris, uris);
    assert_eq!(t.options, options);
}

#[tokio::test]
async fn restart_task_refuses_tasks_that_are_not_failed_or_removed() {
    let statuses = [
        ("c", TaskStatus::Complete),
        ("a", TaskStatus::Active),
        ("p", TaskStatus::Paused),
        ("w", TaskStatus::Waiting),
    ];
    let mgr = make_test_manager(
        statuses
            .iter()
            .map(|(gid, status)| make_task(gid, *status))
            .collect(),
    );
    mgr.shutting_down.store(true, Ordering::Release);

    for (gid, _) in &statuses {
        assert!(mgr.restart_task(gid).await.is_err(), "{gid}");
    }
    assert!(mgr.restart_task("missing").await.is_err());
    let complete = mgr.restart_task("c").await.unwrap_err();
    assert!(complete.contains("complete"), "{complete}");

    let tasks = mgr.tasks.read().await;
    for (task, (_, status)) in tasks.iter().zip(&statuses) {
        assert_eq!(task.status, *status);
    }
}

#[tokio::test]
async fn restart_task_refuses_a_removed_usenet_task_without_articles() {
    let mut completed = usenet_task_with_segments("done", TaskStatus::Active);
    complete_usenet_task(
        &mut completed,
        Path::new("/dl/one.bin"),
        None,
        &HashMap::new(),
    );
    completed.status = TaskStatus::Complete;
    let interrupted = usenet_task_with_segments("cut", TaskStatus::Paused);
    let mgr = make_test_manager(vec![completed, interrupted]);
    mgr.shutting_down.store(true, Ordering::Release);
    mgr.remove("done").await.unwrap();
    mgr.remove("cut").await.unwrap();

    let err = mgr.restart_task("done").await.unwrap_err();
    assert!(err.contains("article list is gone"), "{err}");
    {
        let tasks = mgr.tasks.read().await;
        assert_eq!(tasks[0].status, TaskStatus::Removed);
    }

    mgr.restart_task("cut").await.expect("restart");
    let tasks = mgr.tasks.read().await;
    assert!(matches!(
        tasks[1].status,
        TaskStatus::Waiting | TaskStatus::Active
    ));
    assert!(!tasks[1].usenet_articles_dropped());
}

#[tokio::test]
async fn restart_task_revives_a_removed_torrent_task() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let hash = "cab507494d02ebb1178b38f2e9d7be299c86b862";
    let magnet = format!("magnet:?xt=urn:btih:{hash}&dn=Example");
    let mut task = removed_torrent("bt", Some(hash));
    task.uris = vec![magnet.clone()];
    task.options
        .insert("select-file".into(), Value::String("1,3".into()));
    task.bt_recheck = check_from(TaskStatus::Complete);
    task.verified_length = Some(9);
    let options = task.options.clone();
    mgr.tasks.write().await.push(task);

    mgr.restart_task("bt").await.expect("restart");

    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "bt").unwrap();
    assert_eq!(t.status, TaskStatus::Active);
    assert_eq!((t.bt_recheck, t.verified_length), (None, None));
    assert!(t.bt_paths_unchecked);
    assert!(t.error_code.is_none());
    assert!(t.error_message.is_none());
    assert_eq!(t.uris, vec![magnet]);
    assert_eq!(t.options, options);
    drop(tasks);
    assert_eq!(mgr.torrent_resume_seq.load(Ordering::SeqCst), 1);
    assert!(mgr.pending_magnets.read().await.contains_key("bt"));
}

#[tokio::test]
async fn restart_task_rebuilds_a_magnet_for_a_removed_file_torrent() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let hash = "cab507494d02ebb1178b38f2e9d7be299c86b862";
    let mut task = removed_torrent("bt", Some(hash));
    task.bt_name = Some("My Show & Extras".into());
    task.bt_announce_list = vec![
        vec!["udp://tracker.example:6969/announce".into()],
        vec!["https://t.example/announce?passkey=a&b=c".into()],
    ];
    mgr.tasks.write().await.push(task);

    mgr.restart_task("bt").await.expect("restart");

    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "bt").unwrap();
    assert_eq!(t.status, TaskStatus::Active);
    assert_eq!(t.uris.len(), 1);
    let uri = &t.uris[0];
    assert!(
        uri.starts_with(&format!("magnet:?xt=urn:btih:{hash}")),
        "{uri}"
    );
    assert!(uri.contains("&dn=My%20Show%20%26%20Extras"), "{uri}");
    assert!(
        uri.contains("&tr=udp%3A%2F%2Ftracker.example%3A6969%2Fannounce"),
        "{uri}"
    );
    assert!(
        uri.contains("&tr=https%3A%2F%2Ft.example%2Fannounce%3Fpasskey%3Da%26b%3Dc"),
        "{uri}"
    );
    drop(tasks);
    assert!(mgr.pending_magnets.read().await.contains_key("bt"));
}

#[tokio::test]
async fn restart_task_keeps_a_removed_torrent_whose_metadata_is_saved() {
    let dir = tempfile::TempDir::new().unwrap();
    let hash = "cab507494d02ebb1178b38f2e9d7be299c86b862";
    std::fs::create_dir_all(dir.path().join("torrents")).unwrap();
    std::fs::write(
        dir.path().join("torrents").join(format!("{hash}.torrent")),
        b"d",
    )
    .unwrap();
    let mgr = make_test_manager_in(&dir, vec![removed_torrent("bt", Some(hash))]);

    mgr.restart_task("bt").await.expect("restart");

    let tasks = mgr.tasks.read().await;
    assert!(tasks[0].uris.is_empty());
    assert_eq!(tasks[0].status, TaskStatus::Active);
}

#[tokio::test]
async fn restart_task_refuses_a_removed_torrent_without_hash_or_magnet() {
    let mgr = make_test_manager(vec![
        removed_torrent("none", None),
        removed_torrent("empty", Some("")),
        removed_torrent("long", Some(&"ab".repeat(32))),
    ]);

    for gid in ["none", "empty", "long"] {
        let err = mgr.restart_task(gid).await.unwrap_err();
        assert!(err.contains("gone"), "{gid}: {err}");
    }

    let tasks = mgr.tasks.read().await;
    assert!(tasks.iter().all(|t| t.status == TaskStatus::Removed));
    assert!(tasks.iter().all(|t| t.uris.is_empty()));
    assert_eq!(mgr.torrent_resume_seq.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn restart_task_refuses_a_duplicate_of_a_live_torrent() {
    let hash = "cab507494d02ebb1178b38f2e9d7be299c86b862";
    let mut live = removed_torrent("live", Some(&hash.to_ascii_uppercase()));
    live.status = TaskStatus::Active;
    let mut removed = removed_torrent("old", Some(hash));
    removed.uris = vec![format!("magnet:?xt=urn:btih:{hash}")];
    let mgr = make_test_manager(vec![live, removed]);

    let err = mgr.restart_task("old").await.unwrap_err();
    assert!(err.contains("already in the list"), "{err}");

    let tasks = mgr.tasks.read().await;
    assert_eq!(tasks[1].status, TaskStatus::Removed);
    assert_eq!(tasks[1].error_message.as_deref(), Some("Tracker failed"));
}

#[tokio::test]
async fn restart_task_rebuilds_a_v2_magnet_for_a_removed_v2_only_torrent() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let v2 = "0123456789abcdef".repeat(4);
    let mut task = removed_torrent("bt", Some(&v2[..40]));
    task.meta_version = Some("v2".into());
    task.info_hash_v2 = Some(v2.clone());
    task.bt_name = Some("Only V2".into());
    task.bt_announce_list = vec![vec!["udp://tracker.example:6969/announce".into()]];
    mgr.tasks.write().await.push(task);

    mgr.restart_task("bt").await.expect("restart");

    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "bt").unwrap();
    assert_eq!(t.status, TaskStatus::Active);
    assert_eq!(t.uris.len(), 1);
    let parsed = risuko_bt::Magnet::parse(&t.uris[0]).unwrap();
    assert_eq!(parsed.info_hash_v2().map(|h| h.to_hex()), Some(v2));
    assert!(parsed.info_hash_v1().is_none());
    assert_eq!(parsed.display_name.as_deref(), Some("Only V2"));
    assert_eq!(
        parsed.trackers,
        vec!["udp://tracker.example:6969/announce".to_string()]
    );
    drop(tasks);
    assert!(mgr.pending_magnets.read().await.contains_key("bt"));
}

#[tokio::test]
async fn restart_task_refuses_a_removed_v2_only_torrent_without_its_full_hash() {
    let v2 = "0123456789abcdef".repeat(4);
    let mut missing = removed_torrent("missing", Some(&v2[..40]));
    missing.meta_version = Some("v2".into());
    let mut short = removed_torrent("short", Some(&v2[..40]));
    short.meta_version = Some("v2".into());
    short.info_hash_v2 = Some(v2[..40].to_string());
    let mgr = make_test_manager(vec![missing, short]);

    for gid in ["missing", "short"] {
        let err = mgr.restart_task(gid).await.unwrap_err();
        assert!(
            err.contains("its torrent data is gone; add the torrent again"),
            "{gid}: {err}"
        );
    }

    let tasks = mgr.tasks.read().await;
    assert!(tasks.iter().all(|t| t.status == TaskStatus::Removed));
    assert!(tasks.iter().all(|t| t.uris.is_empty()));
}

#[test]
fn plan_m3u8_temp_cleanup_protects_legacy_dir_for_live_task_with_different_gid() {
    let dir = tempfile::TempDir::new().unwrap();
    let dl_dir = dir.path().to_string_lossy().into_owned();
    let hash = "0123456789abcdef";

    let stopped_own = dir.path().join(format!(".m3u8_video.ts_gida_{hash}"));
    let live_own = dir.path().join(format!(".m3u8_video.ts_gidb_{hash}"));
    let legacy = dir.path().join(format!(".m3u8_video.ts_{hash}"));
    for d in [&stopped_own, &live_own, &legacy] {
        std::fs::create_dir_all(d).unwrap();
    }
    std::fs::write(legacy.join("seg0"), b"legacy-seg").unwrap();

    let mut stopped = DownloadTask::new_simple_protocol(
        "gida".into(),
        TaskKind::M3u8,
        "https://e.com/a.m3u8".into(),
        "video.ts".into(),
        0,
        dl_dir.clone(),
        None,
        Map::new(),
    );
    stopped.status = TaskStatus::Complete;

    let mut live = DownloadTask::new_simple_protocol(
        "gidb".into(),
        TaskKind::M3u8,
        "https://e.com/b.m3u8".into(),
        "video.ts".into(),
        0,
        dl_dir,
        None,
        Map::new(),
    );
    live.status = TaskStatus::Paused;

    let tasks = vec![stopped, live];
    plan_m3u8_temp_cleanup(&tasks[0], |other| !other.status.is_stopped(), &tasks).execute();

    assert!(!stopped_own.exists());
    assert!(live_own.exists());
    assert_eq!(std::fs::read(legacy.join("seg0")).unwrap(), b"legacy-seg");

    plan_m3u8_temp_cleanup(&tasks[1], |other| !other.status.is_stopped(), &tasks).execute();
    assert!(!live_own.exists());
    assert!(!legacy.exists());
}

#[tokio::test]
async fn retry_with_stored_cookies_drops_the_tasks_own_cookie() {
    let mut task = make_task("cf1", TaskStatus::Error);
    task.options
        .insert("cookie".into(), Value::String("old=1".into()));
    task.options.insert(
        crate::engine::http::COOKIE_HOST_OPTION.into(),
        Value::String("example.com".into()),
    );
    task.options
        .insert("user-agent".into(), Value::String("Old/1".into()));
    task.error_code = Some("403".into());
    task.error_message = Some("Forbidden".into());
    let mgr = make_test_manager(vec![task]);
    mgr.shutting_down.store(true, Ordering::Release);

    mgr.retry_with_stored_cookies("cf1", Some("New/2".into()))
        .await
        .expect("retry");

    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "cf1").unwrap();
    assert!(!t.options.contains_key("cookie"));
    assert!(!t
        .options
        .contains_key(crate::engine::http::COOKIE_HOST_OPTION));
    assert_eq!(
        t.options.get("user-agent").and_then(Value::as_str),
        Some("New/2")
    );
    assert!(t.error_code.is_none());
    assert!(t.error_message.is_none());
    assert_eq!(t.status, TaskStatus::Waiting);
}

#[tokio::test]
async fn retry_with_stored_cookies_rejects_finished_and_non_http_tasks() {
    let mut done = make_task("done", TaskStatus::Complete);
    done.options
        .insert("cookie".into(), Value::String("kept=1".into()));
    let mut torrent = DownloadTask::new_torrent("bt".into(), "/dl".into(), None, Map::new());
    torrent.status = TaskStatus::Error;
    let mgr = make_test_manager(vec![done, make_task("gone", TaskStatus::Removed), torrent]);

    for (gid, expected) in [
        ("done", "Task done has already finished"),
        ("gone", "Task gone has already finished"),
        ("bt", "Task bt is not an HTTP task"),
        ("missing", "Task missing not found"),
    ] {
        let stored = mgr
            .retry_with_stored_cookies(gid, None)
            .await
            .expect_err(gid);
        let given = mgr
            .retry_with_cookies(gid, None, None)
            .await
            .expect_err(gid);
        assert_eq!(stored, expected);
        assert_eq!(stored, given);
    }

    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "done").unwrap();
    assert_eq!(
        t.options.get("cookie").and_then(Value::as_str),
        Some("kept=1")
    );
}

#[tokio::test]
async fn removing_a_p2p_task_deletes_its_part_file() {
    let dir = tempfile::TempDir::new().unwrap();
    let g2 = dir.path().join("foo.bin.part");
    let gnutella = dir.path().join("bar.bin.part");
    let keep = dir.path().join("other.bin.part");
    for file in [&g2, &gnutella, &keep] {
        std::fs::write(file, b"partial").unwrap();
    }
    let task = |gid: &str, kind: TaskKind, uri: &str| {
        let mut t = DownloadTask::new_simple_protocol(
            gid.into(),
            kind,
            uri.into(),
            String::new(),
            10,
            dir.path().to_string_lossy().into_owned(),
            None,
            Map::new(),
        );
        t.status = TaskStatus::Paused;
        t
    };
    let mgr = make_test_manager(vec![
        task(
            "g2",
            TaskKind::G2,
            "g2://h:6346/sha1/ABCDEF?xl=10&dn=foo.bin",
        ),
        task(
            "gn",
            TaskKind::Gnutella,
            "gnutella://h:6346/?urn=urn:sha1:ABCDEF&dn=bar.bin&xl=10",
        ),
    ]);

    mgr.remove("g2").await.unwrap();
    mgr.remove("gn").await.unwrap();

    assert!(!g2.exists());
    assert!(!gnutella.exists());
    assert!(keep.exists());
}

#[tokio::test]
async fn removing_a_legacy_task_keeps_a_partial_another_task_owns() {
    let dir = tempfile::TempDir::new().unwrap();
    let dl = dir.path().to_string_lossy().into_owned();
    let owned = dir.path().join("bar.bin.part");
    let own = dir.path().join("foo.bin.part");
    for file in [&owned, &own] {
        std::fs::write(file, b"partial").unwrap();
    }
    let mut owner = DownloadTask::new_simple_protocol(
        "owner".into(),
        TaskKind::Ed2k,
        format!("ed2k://|file|bar.bin|1000|{ED2K_HASH}|/"),
        String::new(),
        1000,
        dl.clone(),
        None,
        Map::new(),
    );
    owner.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![
        owner,
        legacy_task(
            "gn",
            TaskKind::Gnutella,
            "gnutella://h:6346/?urn=urn:sha1:ABCDEF&dn=bar.bin&xl=10",
            &dl,
            TaskStatus::Error,
        ),
        legacy_task(
            "g2",
            TaskKind::G2,
            "g2://h:6346/sha1/ABCDEF?xl=10&dn=foo.bin",
            &dl,
            TaskStatus::Paused,
        ),
    ]);

    mgr.remove("gn").await.unwrap();
    mgr.remove("g2").await.unwrap();

    assert!(owned.exists());
    assert!(!own.exists());
}

#[tokio::test]
async fn stopped_tasks_keep_their_files_when_another_one_is_deleted() {
    let listed = |gid: &str, created_at, status, hash: Option<&str>, files: &[(&str, &str)]| {
        let mut task = make_task(gid, status);
        task.created_at = created_at;
        if hash.is_some() {
            task.kind = TaskKind::Torrent;
        }
        task.info_hash = hash.map(str::to_string);
        task.completed_length = 1;
        let file = task.files[0].clone();
        task.files = files
            .iter()
            .map(|&(path, selected)| DownloadFile {
                path: path.into(),
                selected: selected.into(),
                ..file.clone()
            })
            .collect();
        task
    };
    let one = |created_at, status, hash: Option<&str>, path: &str| {
        listed(path, created_at, status, hash, &[(path, "true")])
    };
    use TaskStatus::{Complete, Error, Paused, Removed};
    let several = [
        ("/dl/Pack/done", "true"),
        ("/dl/Pack/skipped", "false"),
        ("/dl/Elsewhere/done", "true"),
    ];
    let mut never_started = one(5, Error, Some("e1"), "/dl/Pack/never-started");
    never_started.completed_length = 0;
    let mut failed_link = one(5, Error, None, "/dl/newer.bin");
    failed_link.completed_length = 0;
    let mgr = make_test_manager(vec![
        one(5, Complete, Some("a1"), "/dl/Pack/deleted"),
        listed("complete", 5, Complete, Some("b1"), &several),
        one(5, Error, Some("c1"), "/dl/Pack/failed"),
        one(5, Paused, Some("a1"), "/dl/Pack/cross-seeded"),
        one(5, Complete, Some("d1"), "/dl/Pack/shared"),
        never_started,
        one(15, Removed, None, "/dl/Pack/removed"),
        one(5, Complete, None, "/dl/report.pdf"),
        one(5, Error, None, "/dl/half.pdf"),
        failed_link,
        one(15, Complete, None, "/dl/newer.bin"),
        one(5, Complete, None, "/dl/again.bin"),
    ]);

    let gone = |replaces_files, hash: Option<&str>, paths: &[&str]| DeletedDownload {
        replaces_files,
        created_at: 10,
        info_hash: hash.map(str::to_string),
        paths: paths.iter().map(|path| path.to_string()).collect(),
    };
    let pack = ["/dl/Pack/deleted", "/dl/Pack/shared", "/dl/Pack"];
    let mut used = mgr
        .paths_still_used(&DeletedTasks {
            gids: vec!["deleted".into()],
            downloads: vec![
                gone(true, Some("A1"), &pack),
                gone(
                    true,
                    None,
                    &["/dl/report.pdf", "/dl/newer.bin", "/dl/half.pdf"],
                ),
                gone(false, None, &["/dl/again.bin"]),
            ],
        })
        .await;

    used.finished.sort();
    used.unfinished.sort();
    assert_eq!(
        used.finished,
        [
            "/dl/Pack/done",
            "/dl/Pack/shared",
            "/dl/again.bin",
            "/dl/newer.bin",
        ]
    );
    assert_eq!(
        used.unfinished,
        ["/dl/Pack/cross-seeded", "/dl/Pack/failed"]
    );
    assert_eq!(used.parts, ["/dl/half.pdf"]);
}
