use super::*;
use crate::facade::test_support::{serve, until, Served, TestCore};

#[test]
fn boots_with_temp_paths_and_reads_config_and_i18n() {
    let tmp = tempfile::tempdir().unwrap();
    let core =
        RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false).unwrap();
    let cfg = core.get_config().unwrap();
    assert!(cfg.get("rpc-secret").and_then(Value::as_str).is_some());
    assert!(!core.i18n().t("app.yes").is_empty());
    assert!(!core.search_settings("proxy").is_empty());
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
    let test = TestCore::start().await;
    // The round at the start of the engine is over by then
    tokio::time::sleep(Duration::from_millis(1500)).await;
    let mut events = test.core.subscribe();
    test.core.policies.refresh();
    let is_stat = |event| matches!(event, Some(CoreEvent::StatUpdated(_)));
    until("the counts", async || is_stat(events.recv().await)).await;
    test.stop().await;
}

#[tokio::test]
async fn an_alarm_starts_only_what_is_due() {
    let test = TestCore::start().await;
    let core = &test.core;
    let paused = json!({ "pause": "true" });
    let gid = test
        .add("http://127.0.0.1:1/a.bin".into(), paused.clone())
        .await;
    let later = test.add("http://127.0.0.1:1/b.bin".into(), paused).await;
    let start = risuko_util::now_secs() + 3600;
    core.schedule_task(&later, start).await.unwrap();
    let resume = json!({ "resume-all-when-app-launched": true });
    core.save_preference(resume, false).await.unwrap();
    let is_paused = async || {
        let mgr = manager().await.unwrap();
        let status = mgr.read_task(&gid, |task| task.status).await;
        status == Some(engine::task::TaskStatus::Paused)
    };

    core.stop_engine().await.unwrap();
    core.wake(false).await.unwrap();
    assert_eq!(core.scheduled_starts().await.unwrap(), [start]);
    assert!(is_paused().await);

    core.wake(false).await.unwrap();
    assert!(is_paused().await, "a second start changes nothing");

    core.wake(true).await.unwrap();
    assert!(!is_paused().await);
    test.stop().await;
}

#[tokio::test]
async fn a_running_download_goes_on_after_the_engine_restarts() {
    let test = TestCore::start().await;
    let file = Served {
        name: "a.bin",
        length: 100,
        body: vec![1; 10],
    };
    let server = serve(vec![file]).await;
    let gid = test.add(format!("http://{server}/a.bin"), json!({})).await;
    let paused = json!({ "pause": "true" });
    let held = test.add(format!("http://{server}/a.bin"), paused).await;
    let status = async |gid: &str| {
        let mgr = manager().await.unwrap();
        mgr.read_task(gid, |task| task.status).await.unwrap()
    };
    let runs = async || status(&gid).await == engine::task::TaskStatus::Active;
    until("the download", runs).await;

    test.core.restart_engine().await.unwrap();
    until("the download again", runs).await;
    assert_eq!(status(&held).await, engine::task::TaskStatus::Paused);
    test.stop().await;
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
