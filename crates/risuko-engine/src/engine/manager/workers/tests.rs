use super::*;
use crate::engine::manager::test_support::*;

#[tokio::test]
async fn finish_task_retains_terminal_ed2k_kad_status_without_progress_tick() {
    let mut task = DownloadTask::new_simple_protocol(
        "ed2k-kad-finish".into(),
        TaskKind::Ed2k,
        "ed2k://|file|test.bin|1024|0123456789abcdef0123456789abcdef|/".into(),
        "test.bin".into(),
        1024,
        "/downloads".into(),
        None,
        Map::new(),
    );
    task.status = TaskStatus::Active;
    let manager = make_test_manager(vec![task]);
    let counters = Counters::new(1024, 0);
    let worker_epoch = next_worker_epoch();
    let active_download = counters.to_active_plain(worker_epoch);
    *active_download.kad_status.lock() = Some(KadLookupStatus {
        state: KadState::Ready,
        queried_nodes: 9,
        discovered_sources: 4,
        contacts: 3,
        error: None,
    });
    manager
        .active_downloads
        .write()
        .await
        .insert("ed2k-kad-finish".into(), active_download);

    finish_task(
        &manager.tasks,
        &manager.active_downloads,
        &manager.events,
        "ed2k-kad-finish",
        worker_epoch,
        "ed2k",
        &counters,
        Err("server exhausted".into()),
        |_| {},
        |task, _| task.total_length,
        |_, error| classify_error(error, "ed2k"),
    )
    .await;

    let tasks = manager.tasks.read().await;
    let status = tasks[0].ed2k_kad.as_ref().expect("final Kad status");
    assert_eq!(status.state, "complete");
    assert_eq!(status.queried_nodes, 9);
    assert_eq!(status.discovered_sources, 4);
    assert!(manager.active_downloads.read().await.is_empty());
}

#[tokio::test]
async fn a_download_whose_server_is_gone_keeps_its_progress() {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("f.bin.part");
    std::fs::write(&part, vec![7; 100_000]).unwrap();
    for (gid, uri) in [
        ("http", "http://127.0.0.1:1/f.bin"),
        ("ftp", "ftp://127.0.0.1:1/f.bin"),
    ] {
        let mut task = make_task(gid, TaskStatus::Active);
        if gid == "ftp" {
            task.kind = TaskKind::Ftp;
        }
        task.uris = vec![uri.into()];
        task.dir = dir.path().to_string_lossy().into_owned();
        (task.total_length, task.completed_length) = (400_000, 100_000);
        let mut options = Map::new();
        for (key, value) in [("max-worker-retries", "1"), ("max-tries", "1")] {
            options.insert(key.into(), value.into());
        }
        let mgr = make_test_manager(vec![task.clone()]);
        if gid == "ftp" {
            mgr.spawn_ftp_download(&task, options);
        } else {
            mgr.spawn_http_download(&task, options);
        }
        let failed = async {
            while mgr.tasks.read().await[0].status != TaskStatus::Error {
                mgr.update_progress().await;
                let task = &mgr.tasks.read().await[0];
                assert_eq!(
                    (task.total_length, task.completed_length),
                    (400_000, 100_000),
                    "{gid}"
                );
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        };
        tokio::time::timeout(Duration::from_secs(20), failed)
            .await
            .unwrap();
        let reserved = reserved_part_paths(&mgr.tasks, "other", Some("http://x/f.bin")).await;
        assert_eq!(reserved, [Value::from(part.to_string_lossy())], "{gid}");
    }
}

#[test]
fn finished_workers_drop_out_of_the_limiter_registry() {
    let registry = risuko_util::sync::Mutex::new(HashMap::new());
    let kept = register_task_limiter(&registry, "kept", 10);
    drop(register_task_limiter(&registry, "gone", 10));
    let _third = register_task_limiter(&registry, "third", 10);
    let map = registry.lock();
    assert!(map.contains_key("kept"));
    assert!(!map.contains_key("gone"));
    assert!(map.contains_key("third"));
    assert_eq!(kept.limit_bps(), 10);
}

#[tokio::test]
async fn finish_if_startup_aborted_parks_a_worker_cancelled_before_it_started() {
    let mgr = make_test_manager(vec![make_task("g1", TaskStatus::Active)]);
    let counters = Counters::new(0, 0);
    let epoch = next_worker_epoch();
    mgr.active_downloads
        .write()
        .await
        .insert("g1".into(), counters.to_active_plain(epoch));
    let finish = || {
        finish_if_startup_aborted(
            &mgr.tasks,
            &mgr.active_downloads,
            &mgr.events,
            "g1",
            epoch,
            "http",
            &counters,
        )
    };

    assert!(!finish().await);
    assert_eq!(mgr.tasks.read().await[0].status, TaskStatus::Active);
    assert!(mgr.active_downloads.read().await.contains_key("g1"));

    counters.cancel_token.cancel();

    assert!(finish().await);
    assert_eq!(mgr.tasks.read().await[0].status, TaskStatus::Paused);
    assert!(mgr.active_downloads.read().await.is_empty());
}

#[test]
fn stored_secure_cookies_are_sent_only_over_https() {
    use crate::engine::cookie_store::{CookieEntry, StoredCookie};
    let dir = tempfile::tempdir().unwrap();
    let store = CookieStore::new(dir.path());
    let cookie = |name: &str, value: &str, secure: bool| StoredCookie {
        name: name.into(),
        value: value.into(),
        secure,
        ..Default::default()
    };
    store
        .upsert(CookieEntry {
            host: "site.example".into(),
            cookies: vec![cookie("s", "1", true), cookie("p", "2", false)],
            ..Default::default()
        })
        .unwrap();
    let header = |uri: &str| {
        let mut merged = Map::new();
        TaskManager::apply_stored_cookies_from(&store, &[uri.to_string()], &mut merged);
        merged
            .get("cookie")
            .and_then(Value::as_str)
            .map(String::from)
    };

    assert_eq!(
        header("https://site.example/f").as_deref(),
        Some("s=1; p=2")
    );
    assert_eq!(
        header("HTTPS://site.example/f").as_deref(),
        Some("s=1; p=2")
    );
    assert_eq!(header("http://site.example/f").as_deref(), Some("p=2"));

    let http_variant = |uri: &str| {
        let mut merged = Map::new();
        TaskManager::apply_stored_cookies_from(&store, &[uri.to_string()], &mut merged);
        merged
            .get(crate::engine::http::COOKIE_HTTP_OPTION)
            .and_then(Value::as_str)
            .map(String::from)
    };
    assert_eq!(
        http_variant("https://site.example/f").as_deref(),
        Some("p=2")
    );
    assert_eq!(http_variant("http://site.example/f"), None);
}

#[tokio::test]
async fn worker_finish_after_a_uri_edit_keeps_mirror_stats_cleared() {
    let stat = |uri: &str| MirrorStat {
        uri: uri.into(),
        ..Default::default()
    };
    let worker_uris: Vec<String> = vec!["https://a.test/f".into(), "https://b.test/f".into()];
    let tracker = crate::engine::http::MirrorTracker::with_stats(vec![
        stat("https://a.test/f"),
        stat("https://b.test/f"),
    ]);
    let mut task = make_task("m2", TaskStatus::Paused);
    task.uris = worker_uris.clone();

    let mut unedited = task.clone();
    settle_mirror_progress(&mut unedited, &worker_uris, &tracker);
    assert_eq!(unedited.mirror_progress.len(), 2);

    let manager = make_test_manager(vec![task]);
    let counters = Counters::new(0, 0);
    let worker_epoch = next_worker_epoch();
    manager
        .active_downloads
        .write()
        .await
        .insert("m2".into(), counters.to_active_plain(worker_epoch));
    {
        let mut tasks = manager.tasks.write().await;
        let edited = vec!["https://c.test/f".into(), "https://d.test/f".into()];
        apply_task_patch(&mut tasks[0], Some(edited), None, None, &[], None);
    }

    finish_task(
        &manager.tasks,
        &manager.active_downloads,
        &manager.events,
        "m2",
        worker_epoch,
        "http",
        &counters,
        Err("cancelled".into()),
        |task| settle_mirror_progress(task, &worker_uris, &tracker),
        |task, _| task.total_length,
        |_, error| classify_error(error, "http"),
    )
    .await;

    assert!(manager.tasks.read().await[0].mirror_progress.is_empty());
}

#[test]
fn mirror_stored_cookies_are_scoped_independently_per_mirror_uri() {
    use crate::engine::cookie_store::{CookieEntry, StoredCookie};
    let dir = tempfile::tempdir().unwrap();
    let store = CookieStore::new(dir.path());
    store
        .upsert(CookieEntry {
            host: "example.com".into(),
            cookies: vec![
                StoredCookie {
                    name: "host_app".into(),
                    value: "secret".into(),
                    domain: "a.example.com".into(),
                    path: "/app".into(),
                    secure: true,
                    ..Default::default()
                },
                StoredCookie {
                    name: "shared".into(),
                    value: "ok".into(),
                    domain: ".example.com".into(),
                    path: "/".into(),
                    secure: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .unwrap();
    store
        .upsert(CookieEntry {
            host: "mirror2.org".into(),
            cookies: vec![StoredCookie {
                name: "m2".into(),
                value: "v2".into(),
                domain: "mirror2.org".into(),
                path: "/".into(),
                secure: false,
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();

    let uris = vec![
        "https://a.example.com/app/file.bin".to_string(),
        "https://a.example.com/other/file.bin".to_string(),
        "https://b.example.com/app/file.bin".to_string(),
        "http://mirror2.org/file.bin".to_string(),
        "https://unrelated.test/file.bin".to_string(),
    ];
    let mut merged = Map::new();
    merged.insert("no-netrc".into(), Value::Bool(true));
    TaskManager::apply_stored_cookies_from(&store, &uris, &mut merged);

    let base = http::build_headers(&merged);
    let cookie_for = |uri: &str| {
        http::headers_for_uri(&base, uri, &uris[0], &merged)
            .get(risuko_http::header::COOKIE)
            .map(|v| v.to_str().unwrap().to_string())
    };
    assert_eq!(
        cookie_for(&uris[0]).as_deref(),
        Some("host_app=secret; shared=ok")
    );
    assert_eq!(cookie_for(&uris[1]).as_deref(), Some("shared=ok"));
    assert_eq!(cookie_for(&uris[2]).as_deref(), Some("shared=ok"));
    assert_eq!(cookie_for(&uris[3]).as_deref(), Some("m2=v2"));
    assert_eq!(cookie_for(&uris[4]), None);
}

#[tokio::test]
async fn finish_task_on_removed_task_records_final_file_and_completed_before_remove() {
    let mut task = make_task("race-gid", TaskStatus::Removed);
    task.total_length = 128;
    let mgr = make_test_manager(vec![task]);
    let counters = Counters::new(128, 128);
    mgr.active_downloads
        .write()
        .await
        .insert("race-gid".into(), counters.to_active_plain(1));
    let final_path = PathBuf::from("/dl/renamed.1.bin");

    finish_task(
        &mgr.tasks,
        &mgr.active_downloads,
        &mgr.events,
        "race-gid",
        1,
        "http",
        &counters,
        Ok(final_path.clone()),
        |_| {},
        |t, path| {
            t.out = path.file_name().unwrap().to_string_lossy().into_owned();
            t.total_length
        },
        |_, e| classify_error(e, "http"),
    )
    .await;

    let detail = mgr.tell_status_detail("race-gid").await.unwrap();
    assert_eq!(detail["status"], "removed");
    assert_eq!(detail["completedBeforeRemove"], Value::Bool(true));
    assert_eq!(detail["completedLength"], "128");
    assert_eq!(detail["files"][0]["path"], "/dl/renamed.1.bin");
    assert_eq!(detail["files"][0]["completedLength"], "128");
}
