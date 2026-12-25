use super::*;
use crate::engine::manager::test_support::*;
use base64::Engine as _;

#[test]
fn change_option_select_file_is_normalized() {
    use serde_json::json;
    assert_eq!(
        normalize_select_file(&json!("1-2,4")),
        Ok(Some("1-2,4".into()))
    );
    assert_eq!(normalize_select_file(&json!(3)), Ok(Some("3".into())));
    assert_eq!(normalize_select_file(&json!("")), Ok(Some(String::new())));
    assert_eq!(normalize_select_file(&json!(null)), Ok(Some(String::new())));
    assert_eq!(normalize_select_file(&json!(true)), Ok(None));
    assert_eq!(normalize_select_file(&json!([1])), Ok(None));
    assert_eq!(normalize_select_file(&json!({"a": 1})), Ok(None));
    assert!(normalize_select_file(&json!("x")).is_err());
    assert!(normalize_select_file(&json!(0)).is_err());
    assert!(normalize_select_file(&json!(-2)).is_err());
}

#[test]
fn a_selection_that_matches_nothing_shows_every_file_as_selected() {
    let files = || -> Vec<DownloadFile> {
        (0..3)
            .map(|i| DownloadFile {
                index: (i + 1).to_string(),
                path: format!("/dl/{i}.bin"),
                length: "10".to_string(),
                completed_length: "0".to_string(),
                selected: "false".to_string(),
                uris: Vec::new(),
            })
            .collect()
    };
    let selected = |files: &[DownloadFile]| -> Vec<String> {
        files.iter().map(|f| f.selected.clone()).collect()
    };

    let mut opts = Map::new();
    opts.insert("select-file".into(), serde_json::json!("99"));
    let mut list = files();
    apply_select_file(&mut list, &opts);
    assert_eq!(selected(&list), ["true", "true", "true"]);

    opts.insert("select-file".into(), serde_json::json!("2"));
    let mut list = files();
    apply_select_file(&mut list, &opts);
    assert_eq!(selected(&list), ["false", "true", "false"]);
}

#[tokio::test]
async fn change_option_retunes_the_running_task_limiter() {
    let mut task = DownloadTask::new_http(
        "limited".into(),
        vec!["https://a.example/file.bin".into()],
        "/dl".into(),
        None,
        Map::new(),
    );
    task.status = TaskStatus::Active;
    let mgr = make_test_manager(vec![task]);
    let limiter = mgr.task_download_limiter("limited", 0);
    assert_eq!(limiter.limit_bps(), 0);

    let mut patch = Map::new();
    patch.insert("max-download-limit".into(), Value::from("100K"));
    mgr.change_option("limited", patch).await.unwrap();
    assert_eq!(limiter.limit_bps(), 100 * 1024);

    let mut patch = Map::new();
    patch.insert("max-download-limit".into(), Value::from("0"));
    mgr.change_option("limited", patch).await.unwrap();
    assert_eq!(limiter.limit_bps(), 0);
}

#[tokio::test]
async fn change_option_reselects_the_files_of_a_paused_task() {
    let mut task = DownloadTask::new_http(
        "picked".into(),
        vec!["https://a.example/file.bin".into()],
        "/dl".into(),
        None,
        Map::new(),
    );
    task.kind = TaskKind::Torrent;
    task.status = TaskStatus::Paused;
    task.files = [(10, 4), (20, 0), (30, 30)]
        .iter()
        .enumerate()
        .map(|(i, (length, done))| DownloadFile {
            index: (i + 1).to_string(),
            path: format!("/dl/{i}.bin"),
            length: length.to_string(),
            completed_length: done.to_string(),
            selected: "true".into(),
            uris: Vec::new(),
        })
        .collect();
    let mgr = make_test_manager(vec![task]);
    let pick = |selection: &str| {
        let mut m = Map::new();
        m.insert("select-file".into(), Value::from(selection));
        m
    };
    async fn snapshot(mgr: &TaskManager) -> (Vec<String>, u64, u64) {
        let tasks = mgr.tasks.read().await;
        let t = tasks.iter().find(|t| t.gid == "picked").unwrap();
        let flags = t.files.iter().map(|f| f.selected.clone()).collect();
        (flags, t.total_length, t.completed_length)
    }

    mgr.change_option("picked", pick("1,3")).await.unwrap();
    assert_eq!(
        snapshot(&mgr).await,
        (vec!["true".into(), "false".into(), "true".into()], 40, 34)
    );

    mgr.change_option("picked", pick("")).await.unwrap();
    assert_eq!(
        snapshot(&mgr).await,
        (vec!["true".into(), "true".into(), "true".into()], 60, 34)
    );

    {
        let mut tasks = mgr.tasks.write().await;
        let t = tasks.iter_mut().find(|t| t.gid == "picked").unwrap();
        t.kind = TaskKind::Http;
        t.total_length = 99;
    }
    mgr.change_option("picked", pick("2")).await.unwrap();
    assert_eq!(
        snapshot(&mgr).await,
        (vec!["true".into(), "true".into(), "true".into()], 99, 34)
    );
}

#[tokio::test]
async fn update_task_applies_uris_dir_out_and_options() {
    let mut task = DownloadTask::new_http(
        "edit1".into(),
        vec!["https://a.example/file.bin".into()],
        "/old".into(),
        None,
        Map::new(),
    );
    task.out = "old.bin".into();
    task.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![task]);

    let mut opts = Map::new();
    opts.insert("split".into(), Value::from(8));
    opts.insert(
        "all-proxy".into(),
        Value::String("http://proxy:8080".into()),
    );

    let outcome = mgr
        .update_task(
            "edit1",
            TaskPatch {
                uris: Some(vec![
                    "https://b.example/file.bin".into(),
                    "https://c.example/file.bin".into(),
                ]),
                dir: Some("/new".into()),
                out: Some("new.bin".into()),
                trackers: None,
                options: Some(opts),
            },
        )
        .await
        .expect("update_task");

    assert!(!outcome.restarted);
    assert!(!outcome.progress_preserved);
    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "edit1").unwrap();
    assert_eq!(
        t.uris,
        vec![
            "https://b.example/file.bin".to_string(),
            "https://c.example/file.bin".to_string()
        ]
    );
    assert_eq!(t.dir, "/new");
    assert_eq!(t.out, "new.bin");
    assert_eq!(t.options.get("split").and_then(|v| v.as_u64()), Some(8));
    assert_eq!(
        t.options.get("all-proxy").and_then(|v| v.as_str()),
        Some("http://proxy:8080")
    );
    assert_eq!(t.files[0].uris.len(), 2);
    assert_eq!(t.files[0].path, "/new/new.bin");
}

#[tokio::test]
async fn update_task_adding_mirrors_preserves_progress_flag() {
    let mut task = DownloadTask::new_http(
        "mirror1".into(),
        vec!["https://a.example/file.bin".into()],
        "/dl".into(),
        None,
        Map::new(),
    );
    task.out = "file.bin".into();
    task.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![task]);

    let outcome = mgr
        .update_task(
            "mirror1",
            TaskPatch {
                uris: Some(vec![
                    "https://a.example/file.bin".into(),
                    "https://b.example/file.bin".into(),
                ]),
                ..Default::default()
            },
        )
        .await
        .expect("mirrors");

    assert!(outcome.progress_preserved);
    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "mirror1").unwrap();
    assert_eq!(t.uris.len(), 2);
}

#[tokio::test]
async fn update_task_rejects_uris_on_torrent() {
    let mut task = DownloadTask::new_torrent("bt1".into(), "/dl".into(), None, Map::new());
    task.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![task]);

    let err = mgr
        .update_task(
            "bt1",
            TaskPatch {
                uris: Some(vec!["https://example.com/x".into()]),
                ..Default::default()
            },
        )
        .await
        .expect_err("uris on torrent");
    assert!(err.contains("URI") || err.contains("torrent"));
}

#[tokio::test]
async fn update_task_rejects_dir_on_torrent() {
    let mut task = DownloadTask::new_torrent("bt2".into(), "/dl".into(), None, Map::new());
    task.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![task]);

    let err = mgr
        .update_task(
            "bt2",
            TaskPatch {
                dir: Some("/elsewhere".into()),
                ..Default::default()
            },
        )
        .await
        .expect_err("dir on torrent");
    assert!(err.contains("save path") || err.contains("torrent"));
}

#[tokio::test]
async fn update_task_allows_unchanged_torrent_dir_and_uris() {
    let mut task = DownloadTask::new_torrent("bt-same".into(), "/dl".into(), None, Map::new());
    task.status = TaskStatus::Paused;
    task.uris = vec!["magnet:?xt=urn:btih:abc".into()];
    task.bt_announce_list = vec![vec!["udp://a.example:80/announce".into()]];
    let mgr = make_test_manager(vec![task]);

    let outcome = mgr
        .update_task(
            "bt-same",
            TaskPatch {
                uris: Some(vec!["magnet:?xt=urn:btih:abc".into()]),
                dir: Some("/dl".into()),
                trackers: Some(vec!["http://b.example/announce".into()]),
                ..Default::default()
            },
        )
        .await
        .expect("restating current torrent fields must be allowed");
    assert_eq!(outcome.trackers_added, 1);
}

#[tokio::test]
async fn update_task_rejects_ftp_uri_on_http_task() {
    let mut task = DownloadTask::new_http(
        "http1".into(),
        vec!["https://a.example/file.bin".into()],
        "/dl".into(),
        None,
        Map::new(),
    );
    task.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![task]);

    let err = mgr
        .update_task(
            "http1",
            TaskPatch {
                uris: Some(vec!["ftp://example.com/file.bin".into()]),
                ..Default::default()
            },
        )
        .await
        .expect_err("ftp on http");
    assert!(err.to_ascii_lowercase().contains("scheme") || err.contains("Unsupported"));
    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "http1").unwrap();
    assert_eq!(t.uris, vec!["https://a.example/file.bin".to_string()]);
}

#[tokio::test]
async fn update_task_rejects_magnet_uri_on_http_task() {
    let mut task = DownloadTask::new_http(
        "http-magnet".into(),
        vec!["https://a.example/file.bin".into()],
        "/dl".into(),
        None,
        Map::new(),
    );
    task.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![task]);

    let err = mgr
        .update_task(
            "http-magnet",
            TaskPatch {
                uris: Some(vec![
                    "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862".into(),
                ]),
                ..Default::default()
            },
        )
        .await
        .expect_err("magnet on http");
    assert!(err.to_ascii_lowercase().contains("scheme") || err.contains("Unsupported"));
    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "http-magnet").unwrap();
    assert_eq!(t.kind, TaskKind::Http);
    assert_eq!(t.uris, vec!["https://a.example/file.bin".to_string()]);
}

#[tokio::test]
async fn update_task_rejects_multiline_uri() {
    let mut task = DownloadTask::new_http(
        "http-multiline".into(),
        vec!["https://a.example/file.bin".into()],
        "/dl".into(),
        None,
        Map::new(),
    );
    task.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![task]);

    let err = mgr
        .update_task(
            "http-multiline",
            TaskPatch {
                uris: Some(vec![
                    "https://a.example/one.bin\nhttps://b.example/two.bin".into()
                ]),
                ..Default::default()
            },
        )
        .await
        .expect_err("multiline uri");
    assert!(err.contains("line break"), "{err}");
    let encoded = base64::engine::general_purpose::STANDARD
        .encode("AAhttps://a.example/one.bin\nhttps://b.example/two.binZZ");
    let thunder_err = mgr
        .update_task(
            "http-multiline",
            TaskPatch {
                uris: Some(vec![format!("thunder://{encoded}")]),
                ..Default::default()
            },
        )
        .await
        .expect_err("thunder multiline uri");
    assert!(thunder_err.contains("line break"), "{thunder_err}");
    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "http-multiline").unwrap();
    assert_eq!(t.uris, vec!["https://a.example/file.bin".to_string()]);
}

#[tokio::test]
async fn update_task_relocates_every_metalink_file_path() {
    let mut task = DownloadTask::new_http(
        "multi1".into(),
        vec!["https://a.example/a.bin".into()],
        "/old".into(),
        None,
        Map::new(),
    );
    task.out = "a.bin".into();
    task.status = TaskStatus::Paused;
    task.files = vec![
        DownloadFile {
            index: "1".into(),
            path: "/old/a.bin".into(),
            length: "1".into(),
            completed_length: "0".into(),
            selected: "true".into(),
            uris: vec![FileUri {
                uri: "https://a.example/a.bin".into(),
                status: "used".into(),
            }],
        },
        DownloadFile {
            index: "2".into(),
            path: "/old/b.bin.part".into(),
            length: "1".into(),
            completed_length: "0".into(),
            selected: "true".into(),
            uris: vec![FileUri {
                uri: "https://a.example/b.bin".into(),
                status: "waiting".into(),
            }],
        },
    ];
    let mgr = make_test_manager(vec![task]);

    mgr.update_task(
        "multi1",
        TaskPatch {
            dir: Some("/new".into()),
            ..Default::default()
        },
    )
    .await
    .expect("dir change");

    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "multi1").unwrap();
    assert_eq!(t.files[0].path, "/new/a.bin");
    assert_eq!(t.files[1].path, "/new/b.bin");
}

#[tokio::test]
async fn a_new_folder_does_not_apply_to_files_that_are_finished() {
    let file = |index: &str, path: &str, completed: &str| DownloadFile {
        index: index.into(),
        path: path.into(),
        length: "4".into(),
        completed_length: completed.into(),
        selected: "true".into(),
        uris: Vec::new(),
    };
    let files = vec![file("1", "/old/a.zip", "4"), file("2", "/old/b.zip", "1")];
    let mut task = DownloadTask::new_metalink("m".into(), "/old".into(), None, Map::new(), files);
    task.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![task]);

    let edit = TaskPatch {
        dir: Some("/new".into()),
        ..Default::default()
    };
    mgr.update_task("m", edit).await.unwrap();

    let files = task_of(&mgr, "m").await.files;
    let paths = [&files[0], &files[1]].map(|file| file.path.as_str());
    assert_eq!(paths, ["/old/a.zip", "/new/b.zip"]);
}

#[tokio::test]
async fn update_task_appends_trackers_and_persists_bt_tracker() {
    let mut task = DownloadTask::new_torrent("bt3".into(), "/dl".into(), None, Map::new());
    task.status = TaskStatus::Paused;
    task.bt_announce_list = vec![vec!["udp://a.example:80/announce".into()]];
    let mgr = make_test_manager(vec![task]);

    let outcome = mgr
        .update_task(
            "bt3",
            TaskPatch {
                trackers: Some(vec![
                    "udp://a.example:80/announce".into(),
                    "http://b.example/announce".into(),
                ]),
                ..Default::default()
            },
        )
        .await
        .expect("trackers");

    assert_eq!(outcome.trackers_added, 1);
    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "bt3").unwrap();
    assert!(t
        .bt_announce_list
        .iter()
        .flatten()
        .any(|u| u == "http://b.example/announce"));
    let raw = t
        .options
        .get("bt-tracker")
        .and_then(|v| v.as_str())
        .unwrap();
    assert!(raw.contains("http://b.example/announce"));
    assert!(raw.contains("udp://a.example:80/announce"));
}

fn add_tracker_patch(url: &str) -> TaskPatch {
    TaskPatch {
        trackers: Some(vec![url.to_string()]),
        ..Default::default()
    }
}

#[tokio::test]
async fn update_task_refuses_new_trackers_on_a_private_torrent() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let gid = paused_torrent_task(&mgr, "private-edit", true).await;

    let err = mgr
        .update_task(&gid, add_tracker_patch("http://b.example/announce"))
        .await
        .expect_err("a private torrent only announces to its metainfo trackers");
    assert!(err.contains("Private torrents"), "{err}");

    let tasks = mgr.tasks.read().await;
    let task = tasks.iter().find(|t| t.gid == gid).unwrap();
    assert_eq!(task.bt_announce_list, [["http://own.example/announce"]]);
    assert!(!task.options.contains_key("bt-tracker"));
}

#[tokio::test]
async fn update_task_refuses_new_trackers_on_a_private_torrent_not_yet_re_added() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let gid = paused_torrent_task(&mgr, "private-restored", true).await;
    mgr.torrent_ids.write().await.remove(&gid);

    let err = mgr
        .update_task(&gid, add_tracker_patch("http://b.example/announce"))
        .await
        .expect_err("the saved metainfo marks the torrent private");
    assert!(err.contains("Private torrents"), "{err}");
}

#[tokio::test]
async fn update_task_still_adds_trackers_to_a_public_torrent_with_an_engine() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let gid = paused_torrent_task(&mgr, "public-edit", false).await;

    let outcome = mgr
        .update_task(&gid, add_tracker_patch("http://b.example/announce"))
        .await
        .expect("public torrents take extra trackers");
    assert_eq!(outcome.trackers_added, 1);

    let tasks = mgr.tasks.read().await;
    let task = tasks.iter().find(|t| t.gid == gid).unwrap();
    assert_eq!(
        task.bt_announce_list,
        [
            ["http://own.example/announce"],
            ["http://b.example/announce"]
        ]
    );
}

#[tokio::test]
async fn update_task_rejects_out_on_torrent() {
    let mut task = DownloadTask::new_torrent("bt4".into(), "/dl".into(), None, Map::new());
    task.status = TaskStatus::Paused;
    task.out = "movie.mkv".into();
    let mgr = make_test_manager(vec![task]);

    let err = mgr
        .update_task(
            "bt4",
            TaskPatch {
                out: Some("renamed.mkv".into()),
                ..Default::default()
            },
        )
        .await
        .expect_err("out on torrent");
    assert!(err.contains("file name") || err.contains("torrent"));

    let mut opts = Map::new();
    opts.insert("split".into(), Value::from(8));
    opts.insert("out".into(), Value::String("renamed.mkv".into()));
    let err = mgr
        .update_task(
            "bt4",
            TaskPatch {
                options: Some(opts),
                ..Default::default()
            },
        )
        .await
        .expect_err("out option on torrent");
    assert!(err.contains("file name") || err.contains("torrent"));

    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "bt4").unwrap();
    assert_eq!(t.out, "movie.mkv");
    assert!(t.options.get("split").is_none());
}

#[tokio::test]
async fn update_task_moves_partial_after_the_worker_stops_writing() {
    let root = tempfile::TempDir::new().unwrap();
    let old_dir = root.path().join("old");
    let new_dir = root.path().join("new");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::create_dir_all(&new_dir).unwrap();
    let old_part = old_dir.join("file.bin.part");
    std::fs::write(&old_part, b"partial").unwrap();

    let mut task = DownloadTask::new_http(
        "move1".into(),
        vec!["https://a.example/file.bin".into()],
        old_dir.to_string_lossy().into_owned(),
        None,
        Map::new(),
    );
    task.out = "file.bin".into();
    task.status = TaskStatus::Active;
    let mgr = make_test_manager(vec![task]);
    let flushed = old_part.clone();
    spawn_mock_worker(&mgr, "move1", async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        std::fs::write(&flushed, b"partial+flushed").unwrap();
    })
    .await;

    let outcome = mgr
        .update_task(
            "move1",
            TaskPatch {
                dir: Some(new_dir.to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("relocate");

    assert!(outcome.restarted);
    assert!(outcome.progress_preserved);
    assert!(!old_part.exists());
    assert_eq!(
        std::fs::read(new_dir.join("file.bin.part")).unwrap(),
        b"partial+flushed"
    );
}

#[tokio::test]
async fn update_task_waits_for_a_stopping_worker_of_a_paused_task() {
    let root = tempfile::TempDir::new().unwrap();
    let old_dir = root.path().join("old");
    let new_dir = root.path().join("new");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::create_dir_all(&new_dir).unwrap();
    let old_part = old_dir.join("file.bin.part");
    std::fs::write(&old_part, b"partial").unwrap();

    let mut task = DownloadTask::new_http(
        "move2".into(),
        vec!["https://a.example/file.bin".into()],
        old_dir.to_string_lossy().into_owned(),
        None,
        Map::new(),
    );
    task.out = "file.bin".into();
    task.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![task]);
    let flushed = old_part.clone();
    spawn_mock_worker(&mgr, "move2", async move {
        tokio::time::sleep(Duration::from_millis(50)).await;
        std::fs::write(&flushed, b"partial+flushed").unwrap();
    })
    .await
    .cancel();

    let outcome = mgr
        .update_task(
            "move2",
            TaskPatch {
                dir: Some(new_dir.to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("relocate");

    assert!(!outcome.restarted);
    assert!(outcome.progress_preserved);
    assert!(!old_part.exists());
    assert_eq!(
        std::fs::read(new_dir.join("file.bin.part")).unwrap(),
        b"partial+flushed"
    );
}

#[tokio::test]
async fn update_task_restarts_active_http_worker() {
    let dl_dir = tempfile::TempDir::new().unwrap();
    let mut task = DownloadTask::new_http(
        "act1".into(),
        vec!["https://a.example/file.bin".into()],
        dl_dir.path().to_string_lossy().into_owned(),
        None,
        Map::new(),
    );
    task.out = "file.bin".into();
    task.status = TaskStatus::Active;
    let mgr = make_test_manager(vec![task]);
    let cancel_token = spawn_mock_worker(&mgr, "act1", async {}).await;

    let mut opts = Map::new();
    opts.insert("split".into(), Value::from(4));
    let outcome = mgr
        .update_task(
            "act1",
            TaskPatch {
                options: Some(opts),
                ..Default::default()
            },
        )
        .await
        .expect("restart");

    assert!(outcome.restarted);
    assert!(cancel_token.is_cancelled());
    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "act1").unwrap();
    assert!(
        t.status == TaskStatus::Waiting || t.status == TaskStatus::Active,
        "status={:?}",
        t.status
    );
    assert_eq!(t.options.get("split").and_then(|v| v.as_u64()), Some(4));
}

#[tokio::test]
async fn update_task_rejects_cleared_out_before_sanitize() {
    let mut task = DownloadTask::new_http(
        "empty-out".into(),
        vec!["https://a.example/file.bin".into()],
        "/dl".into(),
        None,
        Map::new(),
    );
    task.out = "file.bin".into();
    task.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![task]);

    let err = mgr
        .update_task(
            "empty-out",
            TaskPatch {
                out: Some("   ".into()),
                ..Default::default()
            },
        )
        .await
        .expect_err("blank out");
    assert!(err.contains("out must not be empty"));
    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "empty-out").unwrap();
    assert_eq!(t.out, "file.bin");
}

#[tokio::test]
async fn update_task_unsetting_restart_option_restarts_active_worker() {
    let mut opts = Map::new();
    opts.insert(
        "all-proxy".into(),
        Value::String("http://proxy:8080".into()),
    );
    let mut task = DownloadTask::new_http(
        "unset1".into(),
        vec!["https://a.example/file.bin".into()],
        "/dl".into(),
        None,
        opts,
    );
    task.out = "file.bin".into();
    task.status = TaskStatus::Active;
    let mgr = make_test_manager(vec![task]);
    let cancel_token = spawn_mock_worker(&mgr, "unset1", async {}).await;

    let mut patch_opts = Map::new();
    patch_opts.insert("all-proxy".into(), Value::Null);
    let outcome = mgr
        .update_task(
            "unset1",
            TaskPatch {
                options: Some(patch_opts),
                ..Default::default()
            },
        )
        .await
        .expect("unset");

    assert!(outcome.restarted);
    assert!(cancel_token.is_cancelled());
    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "unset1").unwrap();
    assert!(t.options.get("all-proxy").is_none());
}

async fn make_manager_with_slow_exiting_worker(
    gid: &str,
    dl_dir: &tempfile::TempDir,
) -> TaskManager {
    let mut task = DownloadTask::new_http(
        gid.into(),
        vec!["https://a.example/file.bin".into()],
        dl_dir.path().to_string_lossy().into_owned(),
        None,
        Map::new(),
    );
    task.out = "file.bin".into();
    task.status = TaskStatus::Active;
    let mgr = make_test_manager(vec![task]);
    spawn_mock_worker(&mgr, gid, async {
        tokio::time::sleep(Duration::from_millis(300)).await;
    })
    .await;
    mgr
}

#[tokio::test]
async fn update_task_refuses_a_second_edit_while_the_first_restarts() {
    let dl_dir = tempfile::TempDir::new().unwrap();
    let mgr = make_manager_with_slow_exiting_worker("busy1", &dl_dir).await;

    let (first, second) = tokio::join!(
        mgr.update_task(
            "busy1",
            TaskPatch {
                out: Some("first.bin".into()),
                ..Default::default()
            },
        ),
        async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut opts = Map::new();
            opts.insert("split".into(), Value::from(8));
            mgr.update_task(
                "busy1",
                TaskPatch {
                    out: Some("second.bin".into()),
                    options: Some(opts),
                    ..Default::default()
                },
            )
            .await
        }
    );

    let err = second.expect_err("second edit must be refused");
    assert!(err.contains("is being updated"), "err={err}");
    assert!(first.expect("first edit").restarted);
    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "busy1").unwrap();
    assert_eq!(t.out, "first.bin");
    assert!(t.options.get("split").is_none());
}

#[tokio::test]
async fn update_task_restart_keeps_changes_made_while_the_worker_stops() {
    let dl_dir = tempfile::TempDir::new().unwrap();
    let mgr = make_manager_with_slow_exiting_worker("keep1", &dl_dir).await;

    let (outcome, ()) = tokio::join!(
        mgr.update_task(
            "keep1",
            TaskPatch {
                out: Some("renamed.bin".into()),
                ..Default::default()
            },
        ),
        async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut opts = Map::new();
            opts.insert("max-download-limit".into(), Value::String("12345".into()));
            mgr.change_option("keep1", opts)
                .await
                .expect("change option");
            let mut tasks = mgr.tasks.write().await;
            let t = tasks.iter_mut().find(|t| t.gid == "keep1").unwrap();
            t.completed_length = 4242;
        }
    );

    assert!(outcome.expect("edit").restarted);
    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "keep1").unwrap();
    assert_eq!(t.out, "renamed.bin");
    assert_eq!(
        t.options.get("max-download-limit"),
        Some(&Value::String("12345".into()))
    );
    assert_eq!(t.completed_length, 4242);
}

#[tokio::test]
async fn update_task_restart_reports_a_task_that_finished_meanwhile() {
    let dl_dir = tempfile::TempDir::new().unwrap();
    let mgr = make_manager_with_slow_exiting_worker("done1", &dl_dir).await;

    let (outcome, ()) = tokio::join!(
        mgr.update_task(
            "done1",
            TaskPatch {
                out: Some("renamed.bin".into()),
                ..Default::default()
            },
        ),
        async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            let mut tasks = mgr.tasks.write().await;
            let t = tasks.iter_mut().find(|t| t.gid == "done1").unwrap();
            t.status = TaskStatus::Complete;
        }
    );

    let err = outcome.expect_err("finished task must not be edited");
    assert!(err.contains("finished"), "err={err}");
    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "done1").unwrap();
    assert_eq!(t.out, "file.bin");
    assert_eq!(t.status, TaskStatus::Complete);
}

#[tokio::test]
async fn update_task_restart_reports_a_task_removed_meanwhile() {
    let dl_dir = tempfile::TempDir::new().unwrap();
    let mgr = make_manager_with_slow_exiting_worker("gone1", &dl_dir).await;

    let (outcome, ()) = tokio::join!(
        mgr.update_task(
            "gone1",
            TaskPatch {
                out: Some("renamed.bin".into()),
                ..Default::default()
            },
        ),
        async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            mgr.tasks.write().await.retain(|t| t.gid != "gone1");
        }
    );

    let err = outcome.expect_err("removed task must not be edited");
    assert!(err.contains("not found"), "err={err}");
    assert!(mgr.tasks.read().await.iter().all(|t| t.gid != "gone1"));
}

#[test]
fn changing_uris_drops_stale_mirror_stats() {
    let stat = |uri: &str| MirrorStat {
        uri: uri.into(),
        ..Default::default()
    };
    let mut task = make_task("m1", TaskStatus::Paused);
    task.uris = vec!["https://a.test/f".into(), "https://b.test/f".into()];
    task.mirror_progress = vec![stat("https://a.test/f"), stat("https://b.test/f")];

    let same = task.uris.clone();
    apply_task_patch(&mut task, Some(same), None, None, &[], None);
    assert_eq!(task.mirror_progress.len(), 2);

    let other = vec!["https://c.test/f".into(), "https://d.test/f".into()];
    apply_task_patch(&mut task, Some(other), None, None, &[], None);
    assert!(task.mirror_progress.is_empty());
}

#[test]
fn missing_parts_are_forgotten_only_when_an_edit_starts_a_new_file() {
    let mut task = make_task("v", TaskStatus::Paused);
    task.uris = vec!["https://a.test/watch".into()];
    task.missing_parts = true;
    let limit = Map::from_iter([("max-download-limit".to_string(), Value::from("1M"))]);
    apply_task_patch(&mut task, None, None, None, &[], Some(limit));
    assert!(task.missing_parts);

    apply_task_patch(&mut task, None, Some("/elsewhere".into()), None, &[], None);
    assert!(!task.missing_parts);

    task.missing_parts = true;
    let other = vec!["https://a.test/other".into()];
    apply_task_patch(&mut task, Some(other), None, None, &[], None);
    assert!(!task.missing_parts);
}

#[tokio::test]
async fn moving_an_ed2k_task_carries_its_sidecar() {
    let root = tempfile::tempdir().unwrap();
    let (old_dir, new_dir) = (root.path().join("old"), root.path().join("new"));
    std::fs::create_dir_all(&old_dir).unwrap();
    write_ed2k_partial(&old_dir.join("f.bin"), ED2K_HASH);
    let mgr = make_test_manager(vec![ed2k_task_in(&old_dir, "a", TaskStatus::Paused)]);

    let outcome = mgr
        .update_task(
            "a",
            TaskPatch {
                dir: Some(new_dir.to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert!(outcome.progress_preserved);
    assert!(new_dir.join("f.bin.part").exists());
    assert!(new_dir.join("f.bin.part.met").exists());
    assert!(!old_dir.join("f.bin.part.met").exists());
    use crate::engine::ed2k::partial::PathClaim;
    PathClaim::acquire(&old_dir.join("f.bin")).unwrap();
    PathClaim::acquire(&new_dir.join("f.bin")).unwrap();
}

#[tokio::test]
async fn same_path_ed2k_edit_does_not_adopt_another_links_partial() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("d");
    std::fs::create_dir_all(&dir).unwrap();
    write_ed2k_partial(&dir.join("f.bin"), OTHER_ED2K_HASH);
    let mgr = make_test_manager(vec![ed2k_task_in(&dir, "a", TaskStatus::Paused)]);

    let outcome = mgr
        .update_task(
            "a",
            TaskPatch {
                dir: Some(format!("{}/", dir.to_string_lossy())),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert!(!outcome.progress_preserved);
    assert!(dir.join("f.bin.part").exists());
    assert!(dir.join("f.bin.part.met").exists());
}

#[tokio::test]
async fn moving_an_ed2k_task_onto_a_claimed_path_leaves_the_partial() {
    let root = tempfile::tempdir().unwrap();
    let (old_dir, new_dir) = (root.path().join("old"), root.path().join("new"));
    std::fs::create_dir_all(&old_dir).unwrap();
    write_ed2k_partial(&old_dir.join("f.bin"), ED2K_HASH);
    let _held = crate::engine::ed2k::partial::PathClaim::acquire(&new_dir.join("f.bin")).unwrap();
    let mgr = make_test_manager(vec![ed2k_task_in(&old_dir, "a", TaskStatus::Paused)]);

    let outcome = mgr
        .update_task(
            "a",
            TaskPatch {
                dir: Some(new_dir.to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert!(!outcome.progress_preserved);
    assert!(old_dir.join("f.bin.part").exists());
    assert!(old_dir.join("f.bin.part.met").exists());
    assert!(!new_dir.join("f.bin.part").exists());
    assert!(!new_dir.join("f.bin.part.met").exists());
}

#[tokio::test]
async fn moving_an_ed2k_task_leaves_a_shared_partial_in_place() {
    let root = tempfile::tempdir().unwrap();
    let (old_dir, new_dir) = (root.path().join("old"), root.path().join("new"));
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::create_dir_all(&new_dir).unwrap();
    std::fs::write(old_dir.join("f.bin.part"), b"partial").unwrap();
    let task = |gid: &str| ed2k_task_in(&old_dir, gid, TaskStatus::Paused);
    let mgr = make_test_manager(vec![task("a"), task("b")]);

    let outcome = mgr
        .update_task(
            "a",
            TaskPatch {
                dir: Some(new_dir.to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
        .await
        .unwrap();

    assert!(!outcome.progress_preserved);
    assert!(old_dir.join("f.bin.part").exists());
    assert!(!new_dir.join("f.bin.part").exists());
}

#[tokio::test]
async fn update_task_relocates_inferred_filename_when_out_is_empty() {
    let root = tempfile::TempDir::new().unwrap();
    let old_dir = root.path().join("old");
    let new_dir = root.path().join("new");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::create_dir_all(&new_dir).unwrap();
    std::fs::write(old_dir.join("file.bin.part"), b"partial").unwrap();

    let mut task = DownloadTask::new_http(
        "infer1".into(),
        vec!["https://a.example/file.bin".into()],
        old_dir.to_string_lossy().into_owned(),
        None,
        Map::new(),
    );
    task.out = String::new();
    task.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![task]);

    let outcome = mgr
        .update_task(
            "infer1",
            TaskPatch {
                dir: Some(new_dir.to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("relocate inferred");

    assert!(outcome.progress_preserved);
    assert!(!old_dir.join("file.bin.part").exists());
    assert_eq!(
        std::fs::read(new_dir.join("file.bin.part")).unwrap(),
        b"partial"
    );
}

#[tokio::test]
async fn update_task_relocates_inferred_name_using_old_uri_when_primary_changes() {
    let root = tempfile::TempDir::new().unwrap();
    let old_dir = root.path().join("old");
    let new_dir = root.path().join("new");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::create_dir_all(&new_dir).unwrap();
    std::fs::write(old_dir.join("file.bin.part"), b"partial").unwrap();

    let mut task = DownloadTask::new_http(
        "infer-uri".into(),
        vec!["https://a.example/file.bin".into()],
        old_dir.to_string_lossy().into_owned(),
        None,
        Map::new(),
    );
    task.out = String::new();
    task.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![task]);

    let outcome = mgr
        .update_task(
            "infer-uri",
            TaskPatch {
                dir: Some(new_dir.to_string_lossy().into_owned()),
                uris: Some(vec!["https://b.example/other.bin".into()]),
                ..Default::default()
            },
        )
        .await
        .expect("relocate inferred with new uri");

    assert!(!old_dir.join("file.bin.part").exists());
    assert!(!new_dir.join("file.bin.part").exists());
    assert_eq!(
        std::fs::read(new_dir.join("other.bin.part")).unwrap(),
        b"partial"
    );
    assert!(!outcome.progress_preserved);
}

#[tokio::test(start_paused = true)]
async fn update_task_errors_when_cancelled_worker_does_not_exit() {
    let mut task = DownloadTask::new_http(
        "stuck1".into(),
        vec!["https://a.example/file.bin".into()],
        "/old".into(),
        None,
        Map::new(),
    );
    task.out = "file.bin".into();
    task.status = TaskStatus::Active;
    let mgr = make_test_manager(vec![task]);
    let tasks = mgr.tasks.clone();
    let counters = Counters::new(0, 0);
    mgr.active_downloads.write().await.insert(
        "stuck1".into(),
        counters.to_active(
            next_worker_epoch(),
            Vec::new(),
            Arc::new(risuko_util::sync::Mutex::new(None)),
        ),
    );

    let update = tokio::spawn(async move {
        mgr.update_task(
            "stuck1",
            TaskPatch {
                dir: Some("/new".into()),
                ..Default::default()
            },
        )
        .await
    });
    let mut elapsed = Duration::ZERO;
    while elapsed < WORKER_EXIT_TIMEOUT + Duration::from_secs(1) {
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(20)).await;
        elapsed += Duration::from_millis(20);
        if update.is_finished() {
            break;
        }
    }

    let err = update
        .await
        .expect("join")
        .expect_err("stale worker must fail the restart");
    assert!(
        err.contains("Timed out waiting for worker to stop"),
        "err={err}"
    );
    let tasks = tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "stuck1").unwrap();
    assert_eq!(t.dir, "/old");
    assert_eq!(t.status, TaskStatus::Active);
}

#[tokio::test(start_paused = true)]
async fn update_task_leaves_the_partial_when_a_paused_task_worker_does_not_stop() {
    let root = tempfile::TempDir::new().unwrap();
    let old_dir = root.path().join("old");
    let new_dir = root.path().join("new");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::create_dir_all(&new_dir).unwrap();
    let old_part = old_dir.join("file.bin.part");
    std::fs::write(&old_part, b"partial").unwrap();

    let mut task = DownloadTask::new_http(
        "stuck2".into(),
        vec!["https://a.example/file.bin".into()],
        old_dir.to_string_lossy().into_owned(),
        None,
        Map::new(),
    );
    task.out = "file.bin".into();
    task.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![task]);
    let tasks = mgr.tasks.clone();
    let counters = Counters::new(0, 0);
    mgr.active_downloads.write().await.insert(
        "stuck2".into(),
        counters.to_active(
            next_worker_epoch(),
            Vec::new(),
            Arc::new(risuko_util::sync::Mutex::new(None)),
        ),
    );

    let target = new_dir.to_string_lossy().into_owned();
    let update = tokio::spawn(async move {
        mgr.update_task(
            "stuck2",
            TaskPatch {
                dir: Some(target),
                ..Default::default()
            },
        )
        .await
    });
    let mut elapsed = Duration::ZERO;
    while elapsed < WORKER_EXIT_TIMEOUT + Duration::from_secs(1) {
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_millis(20)).await;
        elapsed += Duration::from_millis(20);
        if update.is_finished() {
            break;
        }
    }

    let outcome = update.await.expect("join").expect("the edit still applies");
    assert!(!outcome.restarted);
    assert!(!outcome.progress_preserved);
    assert_eq!(std::fs::read(&old_part).unwrap(), b"partial");
    assert!(!new_dir.join("file.bin.part").exists());
    let tasks = tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "stuck2").unwrap();
    assert_eq!(t.dir, new_dir.to_string_lossy());
    assert_eq!(t.status, TaskStatus::Paused);
}

#[tokio::test]
async fn update_task_reports_lost_progress_when_partial_cannot_be_moved() {
    let mut task = DownloadTask::new_http(
        "nopath".into(),
        vec!["https://a.example/file.bin".into()],
        "/old".into(),
        None,
        Map::new(),
    );
    task.out = "file.bin".into();
    task.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![task]);

    let outcome = mgr
        .update_task(
            "nopath",
            TaskPatch {
                dir: Some("/new".into()),
                ..Default::default()
            },
        )
        .await
        .expect("dir change");

    assert!(!outcome.progress_preserved);
}

#[tokio::test]
async fn change_option_rejects_dir_out_and_bt_create_subfolder_on_torrents() {
    let mut task = DownloadTask::new_torrent("bt-opt".into(), "/dl".into(), None, Map::new());
    task.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![task]);

    for (key, value) in [
        ("dir", Value::String("/elsewhere".into())),
        ("out", Value::String("renamed.bin".into())),
        ("bt-create-subfolder", Value::Bool(false)),
    ] {
        let err = mgr
            .change_option("bt-opt", task_options(&[(key, value)]))
            .await
            .unwrap_err();
        assert!(err.contains("torrent"), "{key}: {err}");
    }

    let stored = task_of(&mgr, "bt-opt").await;
    assert_eq!(stored.dir, "/dl");
    assert!(!stored.options.contains_key("dir"));
    assert!(!stored.options.contains_key("out"));
    assert!(!stored.options.contains_key("bt-create-subfolder"));
}

#[tokio::test]
async fn update_task_rejects_bt_create_subfolder_on_torrent() {
    let mut task = DownloadTask::new_torrent("bt-sub".into(), "/dl".into(), None, Map::new());
    task.status = TaskStatus::Paused;
    let mgr = make_test_manager(vec![task]);

    let err = mgr
        .update_task(
            "bt-sub",
            TaskPatch {
                options: Some(task_options(&[("bt-create-subfolder", Value::Bool(false))])),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        err.contains("subfolder") || err.contains("torrent"),
        "{err}"
    );

    let err_null_dir = mgr
        .update_task(
            "bt-sub",
            TaskPatch {
                options: Some(task_options(&[("dir", Value::Null)])),
                ..Default::default()
            },
        )
        .await
        .unwrap_err();
    assert!(
        err_null_dir.contains("save path") || err_null_dir.contains("torrent"),
        "{err_null_dir}"
    );
}
