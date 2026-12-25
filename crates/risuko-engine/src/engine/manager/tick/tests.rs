use super::*;
use crate::engine::manager::test_support::*;

#[tokio::test(start_paused = true)]
async fn session_is_saved_soon_after_a_task_event() {
    let dir = tempfile::TempDir::new().unwrap();
    let mgr = Arc::new(make_test_manager_in(
        &dir,
        vec![make_task("g1", TaskStatus::Complete)],
    ));
    let (progress, auto_save) = crate::engine::spawn_maintenance_loops(&mgr);
    tokio::time::sleep(Duration::from_millis(10)).await;

    mgr.tasks
        .write()
        .await
        .push(make_task("g2", TaskStatus::Complete));
    mgr.events.send(EngineEvent::DownloadComplete {
        gid: "g1".into(),
        seeded: false,
    });
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(mgr.saved_rev.load(Ordering::Relaxed), mgr.tasks.rev());

    mgr.tasks
        .write()
        .await
        .push(make_task("g3", TaskStatus::Complete));
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert!(mgr.saved_rev.load(Ordering::Relaxed) < mgr.tasks.rev());

    progress.abort();
    auto_save.abort();
}

#[tokio::test(start_paused = true)]
async fn a_paused_add_reaches_the_disk_soon_without_an_engine_event() {
    let dir = tempfile::TempDir::new().unwrap();
    let mgr = Arc::new(make_test_manager_in(&dir, Vec::new()));
    let mut events = mgr.subscribe_events();
    let (progress, auto_save) = crate::engine::spawn_maintenance_loops(&mgr);
    tokio::time::sleep(Duration::from_millis(10)).await;
    let on_disk = |gid: &str| {
        SessionManager::new(dir.path())
            .load()
            .iter()
            .any(|t| t.gid == gid)
    };

    let gid = mgr
        .add_http_task(vec!["http://example.com/f.bin".into()], paused_options())
        .await
        .unwrap();
    assert!(!on_disk(&gid), "the add itself must not write the session");

    tokio::time::sleep(Duration::from_millis(1500)).await;
    assert!(on_disk(&gid));
    assert!(events.try_recv().is_err());

    progress.abort();
    auto_save.abort();
}

#[tokio::test(start_paused = true)]
async fn adds_in_a_row_write_the_session_far_fewer_times_than_they_add() {
    const ADDS: usize = 30;
    let dir = tempfile::TempDir::new().unwrap();
    let mgr = Arc::new(make_test_manager_in(&dir, Vec::new()));
    let (progress, auto_save) = crate::engine::spawn_maintenance_loops(&mgr);
    tokio::time::sleep(Duration::from_millis(10)).await;

    let mut saved = mgr.saved_rev.load(Ordering::Relaxed);
    let mut writes = 0;
    let mut count_write = |writes: &mut usize| {
        let now = mgr.saved_rev.load(Ordering::Relaxed);
        if now != saved {
            *writes += 1;
            saved = now;
        }
    };
    for _ in 0..ADDS {
        mgr.add_http_task(vec!["http://example.com/f.bin".into()], paused_options())
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(100)).await;
        count_write(&mut writes);
    }
    tokio::time::sleep(Duration::from_secs(3)).await;
    count_write(&mut writes);

    assert!(
        (2..=5).contains(&writes),
        "{writes} writes for {ADDS} adds over three seconds"
    );
    assert_eq!(mgr.saved_rev.load(Ordering::Relaxed), mgr.tasks.rev());
    assert_eq!(SessionManager::new(dir.path()).load().len(), ADDS);

    progress.abort();
    auto_save.abort();
}

async fn next_task_starts_after_an_exit(status: TaskStatus) -> bool {
    let mut queued = make_task("queued", TaskStatus::Waiting);
    queued.uris = vec!["http://127.0.0.1:1/f".into()];
    let running = make_task("running", TaskStatus::Active);
    let mgr = Arc::new(make_test_manager(vec![running, queued]));
    mgr.options
        .write()
        .await
        .set("max-concurrent-downloads".into(), Value::from(1));
    let counters = Counters::new(0, 0);
    mgr.active_downloads
        .write()
        .await
        .insert("running".into(), counters.to_active_plain(1));
    let (progress, save) = crate::engine::spawn_maintenance_loops(&mgr);
    tokio::time::sleep(Duration::from_millis(10)).await;

    mgr.tasks.write().await[0].status = status;
    finish_task(
        &mgr.tasks,
        &mgr.active_downloads,
        &mgr.events,
        "running",
        1,
        "http",
        &counters,
        Err("boom".to_string()),
        |_| {},
        |task, _| task.total_length,
        |_, e| classify_error(e, "http"),
    )
    .await;
    tokio::time::sleep(Duration::from_millis(500)).await;
    let started = mgr.tasks.read().await[1].status != TaskStatus::Waiting;
    progress.abort();
    save.abort();
    started
}

#[tokio::test(start_paused = true)]
async fn a_finished_worker_hands_its_slot_on_before_the_next_tick() {
    assert!(next_task_starts_after_an_exit(TaskStatus::Active).await);
}

#[tokio::test(start_paused = true)]
async fn a_task_stopped_for_a_restart_does_not_hand_its_slot_on() {
    assert!(!next_task_starts_after_an_exit(TaskStatus::Paused).await);
}

async fn completed_after_signals(signal: impl Fn(&TaskManager), times: u32, gap: Duration) -> u64 {
    let mgr = Arc::new(make_test_manager(vec![make_task("a", TaskStatus::Active)]));
    let counters = Counters::new(10, 0);
    counters.completed.store(7, Ordering::Relaxed);
    mgr.active_downloads
        .write()
        .await
        .insert("a".into(), counters.to_active_plain(1));
    let (progress, save) = crate::engine::spawn_maintenance_loops(&mgr);
    for _ in 0..times {
        tokio::time::sleep(gap).await;
        signal(&mgr);
    }
    tokio::time::sleep(Duration::from_millis(10)).await;
    progress.abort();
    save.abort();
    let completed = mgr.tasks.read().await[0].completed_length;
    completed
}

#[tokio::test(start_paused = true)]
async fn a_stream_of_worker_exits_does_not_postpone_the_tick() {
    let completed = completed_after_signals(
        |mgr| mgr.tasks.signal_slot_freed(),
        20,
        Duration::from_millis(100),
    )
    .await;
    assert_eq!(completed, 7);
}

#[tokio::test(start_paused = true)]
async fn a_finished_torrent_is_picked_up_before_the_next_tick() {
    let completed = completed_after_signals(
        |mgr| mgr.torrent_finished.notify_one(),
        1,
        Duration::from_millis(100),
    )
    .await;
    assert_eq!(completed, 7);
}

#[tokio::test]
async fn a_missed_schedule_leaves_the_engine_idle() {
    let mut task = make_task("s", TaskStatus::Scheduled);
    task.start_at = Some(crate::engine::util::now_secs() + 3600);
    let mgr = make_test_manager(vec![task]);
    assert!(mgr.has_progress_work().await);
    let rev = mgr.tasks.rev();
    mgr.update_progress().await;
    assert_eq!(
        mgr.tasks.rev(),
        rev,
        "waiting for a schedule writes nothing"
    );
    mgr.tasks.write().await[0].schedule_missed = true;
    assert!(!mgr.has_progress_work().await);
}

#[tokio::test]
async fn update_progress_runs_scheduler_when_only_scheduled_tasks_exist() {
    let now = crate::engine::util::now_secs();
    let mut due = make_task("due", TaskStatus::Scheduled);
    due.kind = TaskKind::Torrent;
    due.start_at = Some(now.saturating_sub(5));
    let mgr = make_test_manager(vec![due]);

    mgr.update_progress().await;

    let tasks = mgr.tasks.read().await;
    let task = tasks.iter().find(|t| t.gid == "due").unwrap();
    assert_eq!(task.status, TaskStatus::Waiting);
    assert!(task.start_at.is_none());
}
