use super::*;
use crate::engine::manager::test_support::*;

#[tokio::test]
async fn changing_the_proxy_or_dns_drops_the_shared_http_clients() {
    let mgr = make_test_manager(Vec::new());
    for key in ["all-proxy", "no-proxy", "doh-enable"] {
        mgr.http_clients.range_client(&Map::new()).unwrap();
        let mut opts = Map::new();
        opts.insert("max-download-limit".into(), Value::from("0"));
        mgr.change_global_option(opts).await;
        assert_eq!(mgr.http_clients.len(), 1);

        let mut opts = Map::new();
        opts.insert(key.into(), Value::from(""));
        mgr.change_global_option(opts).await;
        assert_eq!(mgr.http_clients.len(), 0, "{key}");
    }
}

#[tokio::test]
async fn the_dht_swap_options_are_the_ones_the_session_tuning_carries() {
    let mgr = make_test_manager(Vec::new());
    let mut system = Map::new();
    system.insert("dht-listen-port".into(), Value::from("26701-26710"));
    let options = EngineOptions::from_config(&system, &Map::new());
    let expected = risuko_bt::dht::DhtOptions {
        port: Some(26701),
        routing_state_path: Some(
            mgr.config_dir
                .join(super::super::torrent::DHT_ROUTING_STATE_FILENAME),
        ),
    };
    assert_eq!(mgr.bt_tuning(&options, None).dht_options(), expected);
    let from_new = super::super::torrent::BtTuning::from_options(
        &options,
        mgr.global_speed_limiter.clone(),
        mgr.global_upload_limiter.clone(),
        None,
    )
    .with_config_dir(&mgr.config_dir);
    assert_eq!(from_new.dht_options(), expected);
}

#[tokio::test(start_paused = true)]
async fn a_paused_add_tells_the_host_the_task_list_changed() {
    let dir = tempfile::TempDir::new().unwrap();
    let (mgr, sink, notifier) = notified_manager(&dir, Vec::new()).await;
    let mut events = mgr.subscribe_events();
    assert_eq!(sink.count(), 0);

    mgr.add_http_task(vec!["http://example.com/f.bin".into()], paused_options())
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_millis(10)).await;

    let emitted = sink.0.lock().clone();
    assert_eq!(emitted.len(), 1);
    assert_eq!(emitted[0].0, "engine:task-list-changed");
    assert_eq!(emitted[0].1, serde_json::json!({}));
    assert!(events.try_recv().is_err());

    notifier.abort();
}

#[tokio::test(start_paused = true)]
async fn adds_in_a_row_tell_the_host_far_fewer_times_than_they_add() {
    const ADDS: usize = 50;
    let dir = tempfile::TempDir::new().unwrap();
    let (mgr, sink, notifier) = notified_manager(&dir, Vec::new()).await;

    for i in 0..ADDS {
        if i > 0 {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        mgr.add_http_task(vec!["http://example.com/f.bin".into()], paused_options())
            .await
            .unwrap();
    }
    let last_add = tokio::time::Instant::now();
    tokio::time::sleep(Duration::from_secs(3)).await;

    let emitted = sink.0.lock().clone();
    assert!(
        (2..=3).contains(&emitted.len()),
        "{} events for {ADDS} adds",
        emitted.len()
    );
    assert!(emitted.last().unwrap().2 >= last_add);
    assert_eq!(mgr.tasks.read().await.len(), ADDS);

    notifier.abort();
}

#[tokio::test]
async fn global_limit_options_retune_every_budget_live() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let patch = |entries: &[(&str, Value)]| {
        entries
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect::<Map<String, Value>>()
    };
    mgr.change_global_option(patch(&[
        ("max-overall-download-limit", Value::from("1M")),
        ("max-overall-upload-limit", Value::from("2M")),
    ]))
    .await;
    assert_eq!(mgr.global_speed_limiter.limit_bps(), 1024 * 1024);
    assert_eq!(mgr.global_upload_limiter.limit_bps(), 2 * 1024 * 1024);

    mgr.change_global_option(patch(&[("bt-upload-rate-limit", Value::from("512K"))]))
        .await;
    assert_eq!(mgr.global_upload_limiter.limit_bps(), 512 * 1024);
    assert_eq!(mgr.global_speed_limiter.limit_bps(), 1024 * 1024);

    mgr.change_global_option(patch(&[
        ("max-overall-download-limit", Value::from(0)),
        ("max-overall-upload-limit", Value::from("256K")),
    ]))
    .await;
    assert_eq!(mgr.global_speed_limiter.limit_bps(), 0);
    assert_eq!(mgr.global_upload_limiter.limit_bps(), 256 * 1024);

    mgr.change_global_option(patch(&[
        ("max-overall-upload-limit", Value::from(0)),
        ("bt-upload-rate-limit", Value::from(0)),
    ]))
    .await;
    assert_eq!(mgr.global_upload_limiter.limit_bps(), 0);
}

#[tokio::test]
async fn bt_max_connections_option_applies_live_and_clamps() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let engine = mgr.torrent_engine.read().await.clone().unwrap();
    let expect = |n: usize| risuko_bt::conn_budget::session_limit(Some(n));
    let set = |v: Value| {
        let mut m = Map::new();
        m.insert("bt-max-connections".to_string(), v);
        m
    };
    assert_eq!(engine.max_connections(), Some(expect(400)));
    mgr.change_global_option(set(Value::from(50))).await;
    assert_eq!(engine.max_connections(), Some(expect(50)));
    mgr.change_global_option(set(Value::from(1))).await;
    assert_eq!(engine.max_connections(), Some(expect(20)));
    mgr.change_global_option(set(Value::from(900_000))).await;
    assert_eq!(engine.max_connections(), Some(expect(5000)));
}

fn write_saved_torrent_file(dir: &tempfile::TempDir, info_hash: &str) -> PathBuf {
    let path = dir
        .path()
        .join("torrents")
        .join(format!("{info_hash}.torrent"));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, b"d4:infod4:name4:testee").unwrap();
    path
}

fn purge_on_start() -> Map<String, Value> {
    let mut system = Map::new();
    system.insert("purge-record-on-start".to_string(), Value::Bool(true));
    system
}

#[tokio::test]
async fn purge_on_start_removes_the_saved_torrent_files_of_purged_tasks() {
    let dir = tempfile::TempDir::new().unwrap();
    let hash = "aa".repeat(20);
    SessionManager::new(dir.path())
        .save(&[saved_torrent_task("done", TaskStatus::Complete, &hash)])
        .unwrap();
    let saved = write_saved_torrent_file(&dir, &hash);

    let mgr = make_test_manager_with_system_in(&dir, purge_on_start()).await;

    assert!(mgr.tasks.read().await.is_empty());
    assert!(!saved.exists());
}

#[tokio::test]
async fn purge_on_start_keeps_a_saved_torrent_file_a_surviving_task_shares() {
    let dir = tempfile::TempDir::new().unwrap();
    let hash = "bb".repeat(20);
    SessionManager::new(dir.path())
        .save(&[
            saved_torrent_task("failed", TaskStatus::Error, &hash.to_ascii_uppercase()),
            saved_torrent_task("paused", TaskStatus::Paused, &hash),
        ])
        .unwrap();
    let saved = write_saved_torrent_file(&dir, &hash);

    let mgr = make_test_manager_with_system_in(&dir, purge_on_start()).await;

    let gids: Vec<String> = mgr
        .tasks
        .read()
        .await
        .iter()
        .map(|t| t.gid.clone())
        .collect();
    assert_eq!(gids, ["paused"]);
    assert!(saved.exists());
}

#[tokio::test]
async fn purge_on_start_removes_the_partial_of_a_purged_failed_ed2k_task() {
    let dir = tempfile::TempDir::new().unwrap();
    let downloads = dir.path().join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    let fin = downloads.join("f.bin");
    write_ed2k_partial(&fin, ED2K_HASH);
    std::fs::write(&fin, b"keep").unwrap();
    SessionManager::new(dir.path())
        .save(&[ed2k_task_in(&downloads, "failed", TaskStatus::Error)])
        .unwrap();

    let mgr = make_test_manager_with_system_in(&dir, purge_on_start()).await;

    assert!(mgr.tasks.read().await.is_empty());
    assert!(!downloads.join("f.bin.part").exists());
    assert!(!downloads.join("f.bin.part.met").exists());
    assert!(fin.exists());
}

#[tokio::test]
async fn purge_on_start_keeps_an_ed2k_partial_a_surviving_task_uses() {
    let dir = tempfile::TempDir::new().unwrap();
    let downloads = dir.path().join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    write_ed2k_partial(&downloads.join("f.bin"), ED2K_HASH);
    SessionManager::new(dir.path())
        .save(&[
            ed2k_task_in(&downloads, "failed", TaskStatus::Error),
            ed2k_task_in(&downloads, "paused", TaskStatus::Paused),
        ])
        .unwrap();

    let mgr = make_test_manager_with_system_in(&dir, purge_on_start()).await;

    let gids: Vec<String> = mgr
        .tasks
        .read()
        .await
        .iter()
        .map(|t| t.gid.clone())
        .collect();
    assert_eq!(gids, ["paused"]);
    assert!(downloads.join("f.bin.part").exists());
    assert!(downloads.join("f.bin.part.met").exists());
}

#[tokio::test]
async fn purge_on_start_removes_the_temp_folder_of_a_purged_m3u8_task() {
    let dir = tempfile::TempDir::new().unwrap();
    let downloads = dir.path().join("downloads");
    let m3u8_task = |gid: &str, status: TaskStatus| {
        let mut task = DownloadTask::new_simple_protocol(
            gid.into(),
            TaskKind::M3u8,
            "https://e.com/p.m3u8".into(),
            "video.ts".into(),
            0,
            downloads.to_string_lossy().into(),
            None,
            Map::new(),
        );
        task.status = status;
        task
    };
    let purged = downloads.join(".m3u8_video.ts_failed_00000000000000ab");
    let kept = downloads.join(".m3u8_video.ts_paused_00000000000000ab");
    for temp in [&purged, &kept] {
        std::fs::create_dir_all(temp).unwrap();
    }
    SessionManager::new(dir.path())
        .save(&[
            m3u8_task("failed", TaskStatus::Error),
            m3u8_task("paused", TaskStatus::Paused),
        ])
        .unwrap();

    let mgr = make_test_manager_with_system_in(&dir, purge_on_start()).await;

    let gids: Vec<String> = mgr
        .tasks
        .read()
        .await
        .iter()
        .map(|t| t.gid.clone())
        .collect();
    assert_eq!(gids, ["paused"]);
    assert!(!purged.exists());
    assert!(kept.exists());
}

#[tokio::test]
async fn shutdown_cancels_active_download_tokens() {
    let mgr = make_test_manager(Vec::new());
    let cancel_token = CancellationToken::new();
    mgr.active_downloads.write().await.insert(
        "gid1".to_string(),
        ActiveDownload {
            epoch: next_worker_epoch(),
            cancel_token: cancel_token.clone(),
            total: Arc::new(AtomicU64::new(0)),
            completed: Arc::new(AtomicU64::new(0)),
            speed: Arc::new(AtomicU64::new(0)),
            connections: Arc::new(AtomicU32::new(0)),
            chunk_completed: Vec::new(),
            adopted_filename: Arc::new(risuko_util::sync::Mutex::new(None)),
            metalink_files: Vec::new(),
            kad_status: Arc::new(risuko_util::sync::Mutex::new(None)),
            ed2k_upload: None,
            mirrors: None,
        },
    );
    let starting_token = CancellationToken::new();
    mgr.starting_workers.lock().insert(
        "gid-starting".to_string(),
        (next_worker_epoch(), starting_token.clone()),
    );

    mgr.shutdown().await;

    assert!(cancel_token.is_cancelled());
    assert!(starting_token.is_cancelled());
}
