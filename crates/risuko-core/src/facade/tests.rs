use super::*;
use crate::facade::test_support::core_open_to_websites;
use crate::ENGINE_TESTS;

#[test]
fn boots_with_temp_paths_and_reads_config_and_i18n() {
    let tmp = tempfile::tempdir().unwrap();
    let core =
        RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false).unwrap();
    let cfg = core.get_config().unwrap();
    assert!(cfg.get("rpc-secret").and_then(Value::as_str).is_some());
    assert!(!core.i18n().t("app:yes").is_empty());
    assert!(!core.search_preferences("proxy", true).is_empty());
}

#[test]
fn dropping_last_arc_on_own_tokio_worker_does_not_panic() {
    let tmp = tempfile::tempdir().unwrap();
    let core =
        RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false).unwrap();
    let handle = core.runtime_handle();
    let (tx, rx) = std::sync::mpsc::channel();
    let moved = core.clone();
    drop(core);
    handle.spawn(async move {
        drop(moved);
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(5)).unwrap();
}

#[test]
fn boot_android_with_default_dir_sets_dir_only_on_first_boot() {
    let tmp = tempfile::tempdir().unwrap();
    let files = tmp.path().join("files");
    let cache = tmp.path().join("cache");
    let dl = tmp.path().join("Downloads");

    let core1 =
        RisukoCore::boot_android_with_default_dir(files.clone(), cache.clone(), Some(dl.clone()))
            .unwrap();
    assert_eq!(
        core1.get_config().unwrap()["dir"].as_str(),
        Some(dl.to_string_lossy().as_ref())
    );
    drop(core1);

    let dl2 = tmp.path().join("OtherDownloads");
    let core2 = RisukoCore::boot_android_with_default_dir(files, cache, Some(dl2)).unwrap();
    assert_eq!(
        core2.get_config().unwrap()["dir"].as_str(),
        Some(dl.to_string_lossy().as_ref())
    );
}

#[tokio::test]
async fn a_changed_task_list_reports_its_counts_while_nothing_runs() {
    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (core, _) = core_open_to_websites(&tmp).await;
    // The round at the start of the engine is over by then
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let mut events = core.subscribe();

    core.policies.handle_engine_event(
        &tokio::runtime::Handle::current(),
        "engine:task-list-changed",
        json!({}),
    );
    let counted =
        async { while !matches!(events.recv().await, Ok(CoreEvent::GlobalStatUpdated { .. })) {} };
    let counted = tokio::time::timeout(Duration::from_secs(5), counted).await;
    let _ = core.stop_engine().await;
    assert!(counted.is_ok());
}

#[tokio::test]
async fn an_alarm_starts_only_what_is_due() {
    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (core, _) = core_open_to_websites(&tmp).await;
    let options = json!({ "pause": "true", "dir": tmp.path().to_string_lossy() });
    let uri = "http://127.0.0.1:1/a.bin".to_string();
    let later = "http://127.0.0.1:1/b.bin".to_string();
    core.add_uri(vec![uri], None, Some(options.clone()))
        .await
        .unwrap();
    let scheduled = core
        .add_uri(vec![later], None, Some(options))
        .await
        .unwrap();
    let start = risuko_util::now_secs() + 3600;
    core.set_task_schedule(&scheduled[0], start).await.unwrap();
    core.save_preference(json!({ "resume-all-when-app-launched": true }), false)
        .await
        .unwrap();
    let paused = || async {
        let mgr = engine::get_manager().await.unwrap();
        parse_u64(mgr.get_global_stat().await.get("numPaused"))
    };

    core.stop_engine().await.unwrap();
    core.hold_resume();
    core.start_engine().await.unwrap();
    assert_eq!(core.scheduled_starts().await.unwrap(), [start]);
    assert_eq!(paused().await, 1);

    core.release_resume().await.unwrap();
    assert_eq!(paused().await, 0);

    core.stop_engine().await.unwrap();
    core.hold_resume();
    core.release_resume().await.unwrap();
    assert_eq!(paused().await, 0);
    let _ = core.stop_engine().await;
}

#[test]
fn a_job_that_hangs_does_not_hold_up_the_end() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(tmp.path().to_path_buf());
    let core = RisukoCore::boot_with_paths(paths, false).unwrap();
    let (started, has_started) = std::sync::mpsc::channel();
    core.runtime_handle().spawn_blocking(move || {
        started.send(()).unwrap();
        std::thread::sleep(Duration::from_secs(60));
    });
    has_started.recv().unwrap();
    let dropped = std::time::Instant::now();
    drop(core);
    assert!(dropped.elapsed() < Duration::from_secs(30));
}

#[tokio::test]
async fn auto_retry_transitions_emit_global_stat_updates() {
    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (core, _) = core_open_to_websites(&tmp).await;
    core.save_preference(
        json!({
            "auto-retry": true,
            "auto-retry-interval": 1,
            "auto-retry-max-attempts": 5,
        }),
        true,
    )
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(1200)).await;
    let mut events = core.subscribe_lossless();
    let wait_retrying = async |events: &mut tokio::sync::mpsc::UnboundedReceiver<CoreEvent>,
                               expected: u64| {
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                if let Some(CoreEvent::GlobalStatUpdated { num_retrying, .. }) = events.recv().await
                {
                    if num_retrying == expected {
                        break;
                    }
                }
            }
        })
        .await
    };

    assert!(core
        .policies
        .maybe_schedule_auto_retry("gone-1", "503", "", &core.runtime_handle(),));
    assert!(wait_retrying(&mut events, 1).await.is_ok());
    assert!(wait_retrying(&mut events, 0).await.is_ok());

    core.save_preference(json!({ "auto-retry-interval": 60 }), true)
        .await
        .unwrap();
    assert!(core
        .policies
        .maybe_schedule_auto_retry("gone-2", "503", "", &core.runtime_handle(),));
    assert!(wait_retrying(&mut events, 1).await.is_ok());

    core.save_preference(json!({ "auto-retry": false }), true)
        .await
        .unwrap();
    assert!(wait_retrying(&mut events, 0).await.is_ok());
    let _ = core.stop_engine().await;
}

#[tokio::test]
async fn start_engine_is_idempotent_when_already_running() {
    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (core, _) = core_open_to_websites(&tmp).await;
    let mgr_before = engine::get_manager().await.unwrap();
    let options = json!({ "pause": "true", "dir": tmp.path().to_string_lossy() });
    core.add_uri(vec!["http://127.0.0.1:1/a.bin".into()], None, Some(options))
        .await
        .unwrap();
    core.save_preference(json!({ "resume-all-when-app-launched": true }), true)
        .await
        .unwrap();
    let mut events = core.subscribe_lossless();

    core.start_engine().await.unwrap();

    let mgr_after = engine::get_manager().await.unwrap();
    assert!(Arc::ptr_eq(&mgr_before, &mgr_after));
    assert_eq!(
        parse_u64(mgr_after.get_global_stat().await.get("numPaused")),
        1
    );
    while let Ok(ev) = events.try_recv() {
        assert!(!matches!(
            ev,
            CoreEvent::TaskListChanged | CoreEvent::MissedSchedules { .. }
        ));
    }
    let _ = core.stop_engine().await;
}
