use super::*;
use crate::engine::manager::test_support::*;

async fn limit_downloads_to(mgr: &TaskManager, max: usize) {
    let mut opts = Map::new();
    opts.insert(
        "max-concurrent-downloads".into(),
        Value::String(max.to_string()),
    );
    mgr.change_global_option(opts).await;
}

fn queued_task(gid: &str, status: TaskStatus) -> DownloadTask {
    let mut task = make_task(gid, status);
    task.uris = vec!["http://127.0.0.1:1/x".into()];
    task
}

async fn spawn_gated_worker(
    mgr: &TaskManager,
    gid: &str,
) -> (CancellationToken, tokio::sync::oneshot::Sender<()>) {
    let (release, released) = tokio::sync::oneshot::channel();
    let token = spawn_mock_worker(mgr, gid, async move {
        released.await.ok();
    });
    (token, release)
}

fn queue_outcome(
    mgr: &TaskManager,
    events: &mut tokio::sync::broadcast::Receiver<EngineEvent>,
) -> (Vec<String>, Vec<TaskStatus>) {
    let started: Vec<String> = std::iter::from_fn(|| events.try_recv().ok())
        .filter_map(|event| match event {
            EngineEvent::DownloadStart { gid } => Some(gid),
            _ => None,
        })
        .collect();
    for gid in &started {
        mgr.workers.stop(gid);
    }
    // read without awaiting so no spawned worker can run before the snapshot
    let statuses = mgr
        .tasks
        .inner
        .try_read()
        .unwrap()
        .iter()
        .map(|task| task.status)
        .collect();
    (started, statuses)
}

#[tokio::test]
async fn one_free_slot_starts_only_the_first_waiting_task() {
    let mgr = make_test_manager(vec![
        queued_task("a", TaskStatus::Waiting),
        queued_task("b", TaskStatus::Waiting),
    ]);
    limit_downloads_to(&mgr, 1).await;
    let mut events = mgr.events.subscribe();

    mgr.try_start_next().await;

    let (started, statuses) = queue_outcome(&mgr, &mut events);
    assert_eq!(started, ["a"]);
    assert_eq!(statuses, [TaskStatus::Active, TaskStatus::Waiting]);
    assert!(mgr.workers.gids().contains("a"));
}

#[tokio::test]
async fn a_running_download_in_the_only_slot_keeps_the_next_one_waiting() {
    let mgr = make_test_manager(vec![
        queued_task("run", TaskStatus::Active),
        queued_task("next", TaskStatus::Waiting),
    ]);
    let _run = mock_worker(&mgr, test_job("run"));
    limit_downloads_to(&mgr, 1).await;
    let mut events = mgr.events.subscribe();

    mgr.try_start_next().await;

    let (started, statuses) = queue_outcome(&mgr, &mut events);
    assert!(started.is_empty());
    assert_eq!(statuses, [TaskStatus::Active, TaskStatus::Waiting]);
}

#[tokio::test]
async fn a_seeding_worker_does_not_take_a_download_slot() {
    let dir = tempfile::tempdir().unwrap();
    let mut seeding = ed2k_task_in(dir.path(), "seed", TaskStatus::Active);
    seeding.seeder = true;
    let mgr = make_test_manager(vec![seeding, queued_task("next", TaskStatus::Waiting)]);
    let _seed = mock_worker(&mgr, test_job("seed"));
    limit_downloads_to(&mgr, 1).await;
    let mut events = mgr.events.subscribe();

    mgr.try_start_next().await;

    let (started, statuses) = queue_outcome(&mgr, &mut events);
    assert_eq!(started, ["next"]);
    assert_eq!(statuses, [TaskStatus::Active, TaskStatus::Active]);
}

#[tokio::test]
async fn a_pushed_back_task_keeps_its_slot_until_its_worker_exits() {
    let mgr = make_test_manager(vec![
        queued_task("stopping", TaskStatus::Waiting),
        queued_task("next", TaskStatus::Waiting),
    ]);
    let stopping = mock_worker(&mgr, test_job("stopping"));
    limit_downloads_to(&mgr, 1).await;
    let mut events = mgr.events.subscribe();

    mgr.try_start_next().await;
    let (started, statuses) = queue_outcome(&mgr, &mut events);
    assert!(started.is_empty());
    assert_eq!(statuses, [TaskStatus::Waiting, TaskStatus::Waiting]);

    drop(stopping);
    mgr.try_start_next().await;
    let (started, statuses) = queue_outcome(&mgr, &mut events);
    assert_eq!(started, ["stopping"]);
    assert_eq!(statuses, [TaskStatus::Active, TaskStatus::Waiting]);
}

#[tokio::test]
async fn lowering_the_limit_pushes_back_the_last_running_task_on_the_next_tick() {
    let mgr = make_test_manager(vec![
        queued_task("first", TaskStatus::Active),
        queued_task("second", TaskStatus::Active),
    ]);
    let first = mock_worker(&mgr, test_job("first"));
    let second = mock_worker(&mgr, test_job("second"));
    limit_downloads_to(&mgr, 2).await;
    let mut events = mgr.events.subscribe();

    limit_downloads_to(&mgr, 1).await;
    let (_, statuses) = queue_outcome(&mgr, &mut events);
    assert_eq!(statuses, [TaskStatus::Active, TaskStatus::Active]);

    mgr.update_progress().await;
    let (started, statuses) = queue_outcome(&mgr, &mut events);
    assert!(started.is_empty());
    assert_eq!(statuses, [TaskStatus::Active, TaskStatus::Waiting]);
    assert!(!first.cancel.is_cancelled());
    assert!(second.cancel.is_cancelled());
}

#[tokio::test]
async fn start_task_now_turns_down_a_waiting_task() {
    let mgr = make_test_manager(vec![queued_task("w", TaskStatus::Waiting)]);

    assert!(mgr.start_task_now("w").await.is_err());
    assert_eq!(mgr.tasks.read().await[0].status, TaskStatus::Waiting);
}

#[tokio::test]
async fn starting_a_scheduled_task_now_pushes_back_a_running_task_listed_after_it() {
    let mut scheduled = queued_task("sched", TaskStatus::Scheduled);
    scheduled.start_at = Some(crate::engine::util::now_secs() + 3600);
    let mgr = make_test_manager(vec![scheduled, queued_task("run", TaskStatus::Active)]);
    let (run, release) = spawn_gated_worker(&mgr, "run").await;
    limit_downloads_to(&mgr, 1).await;
    let mut events = mgr.events.subscribe();

    mgr.start_task_now("sched").await.unwrap();
    let (started, statuses) = queue_outcome(&mgr, &mut events);
    assert!(started.is_empty());
    assert_eq!(statuses, [TaskStatus::Waiting, TaskStatus::Waiting]);
    assert!(run.is_cancelled());

    release.send(()).unwrap();
    wait_for_workers_to_exit(&mgr).await;
    mgr.update_progress().await;
    let (started, statuses) = queue_outcome(&mgr, &mut events);
    assert_eq!(started, ["sched"]);
    assert_eq!(statuses, [TaskStatus::Active, TaskStatus::Waiting]);
}

#[tokio::test]
async fn starting_a_scheduled_task_now_behind_a_running_one_waits_for_a_free_slot() {
    let mut scheduled = queued_task("sched", TaskStatus::Scheduled);
    scheduled.start_at = Some(crate::engine::util::now_secs() + 3600);
    let mgr = make_test_manager(vec![queued_task("run", TaskStatus::Active), scheduled]);
    let run = mock_worker(&mgr, test_job("run"));
    limit_downloads_to(&mgr, 1).await;
    let mut events = mgr.events.subscribe();

    mgr.start_task_now("sched").await.unwrap();

    let (started, statuses) = queue_outcome(&mgr, &mut events);
    assert!(started.is_empty());
    assert_eq!(statuses, [TaskStatus::Active, TaskStatus::Waiting]);
    assert!(!run.cancel.is_cancelled());
}

#[tokio::test]
async fn a_task_being_updated_is_skipped_and_the_slot_goes_to_the_next() {
    let mgr = make_test_manager(vec![
        queued_task("updating", TaskStatus::Waiting),
        queued_task("next", TaskStatus::Waiting),
    ]);
    mgr.updating_tasks.lock().insert("updating".into());
    limit_downloads_to(&mgr, 1).await;
    let mut events = mgr.events.subscribe();

    mgr.try_start_next().await;

    let (started, statuses) = queue_outcome(&mgr, &mut events);
    assert_eq!(started, ["next"]);
    assert_eq!(statuses, [TaskStatus::Waiting, TaskStatus::Active]);
}

#[tokio::test]
async fn a_path_edit_keeps_the_queue_from_starting_the_task_until_the_move_is_done() {
    let root = tempfile::TempDir::new().unwrap();
    let old_dir = root.path().join("old");
    let new_dir = root.path().join("new");
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::create_dir_all(&new_dir).unwrap();
    std::fs::write(old_dir.join("file.bin.part"), b"partial").unwrap();
    let mut task = DownloadTask::new_http(
        "edit".into(),
        vec!["http://127.0.0.1:1/file.bin".into()],
        old_dir.to_string_lossy().into_owned(),
        None,
        Map::new(),
    );
    task.out = "file.bin".into();
    task.status = TaskStatus::Waiting;
    let mgr = Arc::new(make_test_manager(vec![task]));
    let (seen, status_in_window) = tokio::sync::oneshot::channel();
    let queue = mgr.clone();
    let worker = mock_worker(&mgr, test_job("edit"));
    tokio::spawn(async move {
        worker.cancel.cancelled().await;
        drop(worker);
        queue.try_start_next().await;
        let tasks = queue.tasks.read().await;
        seen.send(tasks[0].status).ok();
    });
    let mut events = mgr.events.subscribe();

    let outcome = mgr
        .update_task(
            "edit",
            TaskPatch {
                dir: Some(new_dir.to_string_lossy().into_owned()),
                ..Default::default()
            },
        )
        .await
        .expect("relocate");

    assert_eq!(status_in_window.await.unwrap(), TaskStatus::Waiting);
    assert!(outcome.progress_preserved);
    assert_eq!(
        std::fs::read(new_dir.join("file.bin.part")).unwrap(),
        b"partial"
    );
    let (started, statuses) = queue_outcome(&mgr, &mut events);
    assert_eq!(started, ["edit"]);
    assert_eq!(statuses, [TaskStatus::Active]);
    assert!(mgr.updating_tasks.lock().is_empty());
}

#[tokio::test]
async fn a_paused_download_frees_its_slot_only_after_its_worker_exits() {
    let mgr = make_test_manager(vec![
        queued_task("run", TaskStatus::Active),
        queued_task("next", TaskStatus::Waiting),
    ]);
    let (run, release) = spawn_gated_worker(&mgr, "run").await;
    limit_downloads_to(&mgr, 1).await;
    let mut events = mgr.events.subscribe();

    mgr.pause("run").await.unwrap();
    mgr.update_progress().await;
    let (started, statuses) = queue_outcome(&mgr, &mut events);
    assert!(run.is_cancelled());
    assert!(started.is_empty());
    assert_eq!(statuses, [TaskStatus::Paused, TaskStatus::Waiting]);

    release.send(()).unwrap();
    wait_for_workers_to_exit(&mgr).await;
    mgr.update_progress().await;
    let (started, statuses) = queue_outcome(&mgr, &mut events);
    assert_eq!(started, ["next"]);
    assert_eq!(statuses, [TaskStatus::Paused, TaskStatus::Active]);
}

#[tokio::test]
async fn a_stream_stopped_before_its_playlist_arrives_keeps_its_progress() {
    let dir = tempfile::TempDir::new().unwrap();
    let mut stream = DownloadTask::new_simple_protocol(
        "hls".into(),
        TaskKind::M3u8,
        "http://127.0.0.1:1/p.m3u8".into(),
        "video.ts".into(),
        40,
        dir.path().to_string_lossy().into(),
        None,
        Map::new(),
    );
    stream.status = TaskStatus::Waiting;
    stream.completed_length = 10;
    let mgr = make_test_manager(vec![stream]);

    mgr.try_start_next().await;
    assert!(mgr.workers.gids().contains("hls"));
    mgr.pause("hls").await.unwrap();
    wait_for_workers_to_exit(&mgr).await;

    let tasks = mgr.tasks.read().await;
    assert_eq!((tasks[0].total_length, tasks[0].completed_length), (40, 10));
}

#[tokio::test]
async fn a_waiting_task_the_queue_cannot_start_does_not_push_back_a_running_one() {
    let mut stuck = queued_task("stuck", TaskStatus::Waiting);
    stuck.uris.clear();
    let mgr = make_test_manager(vec![stuck, queued_task("run", TaskStatus::Active)]);
    let run = mock_worker(&mgr, test_job("run"));
    limit_downloads_to(&mgr, 1).await;
    let mut events = mgr.events.subscribe();

    mgr.update_progress().await;
    let (started, statuses) = queue_outcome(&mgr, &mut events);
    assert!(started.is_empty());
    assert_eq!(statuses, [TaskStatus::Waiting, TaskStatus::Active]);
    assert!(!run.cancel.is_cancelled());
}

#[tokio::test]
async fn check_scheduled_promotes_due_and_flags_missed() {
    let now = crate::engine::util::now_secs();
    let mut due = make_task("due", TaskStatus::Scheduled);
    due.start_at = Some(now.saturating_sub(5));
    let mut missed = make_task("missed", TaskStatus::Scheduled);
    missed.start_at = Some(now.saturating_sub(10_000));
    let mut future = make_task("future", TaskStatus::Scheduled);
    future.start_at = Some(now + 10_000);

    let mgr = make_test_manager(vec![due, missed, future]);
    mgr.check_scheduled_tasks().await;
    let announced =
        tokio::time::timeout(Duration::from_millis(100), mgr.wait_for_task_list_change());
    assert!(announced.await.is_ok());

    let tasks = mgr.tasks.read().await;
    let get = |gid: &str| tasks.iter().find(|t| t.gid == gid).unwrap();
    assert_eq!(get("due").status, TaskStatus::Waiting);
    assert!(get("due").start_at.is_none());
    assert_eq!(get("missed").status, TaskStatus::Scheduled);
    assert!(get("missed").schedule_missed);
    assert_eq!(get("future").status, TaskStatus::Scheduled);
    assert!(!get("future").schedule_missed);
}

#[tokio::test]
async fn a_start_that_was_waiting_for_the_lock_gives_up_on_shutdown() {
    let mut queued = make_task("queued", TaskStatus::Waiting);
    queued.uris = vec!["http://127.0.0.1:1/f".into()];
    let mgr = Arc::new(make_test_manager(vec![queued]));
    let held = mgr.tasks.read().await;
    let start = tokio::spawn({
        let mgr = mgr.clone();
        async move { mgr.try_start_next().await }
    });
    for _ in 0..10 {
        tokio::task::yield_now().await;
    }
    mgr.shutting_down.store(true, Ordering::Release);
    drop(held);
    start.await.unwrap();
    assert_eq!(mgr.tasks.read().await[0].status, TaskStatus::Waiting);
    assert!(mgr.workers.gids().is_empty());
}

async fn order_of(mgr: &TaskManager) -> Vec<String> {
    let tasks = mgr.tasks.read().await;
    tasks.iter().map(|t| t.gid.clone()).collect()
}

#[tokio::test]
async fn move_tasks_moves_the_block_next_to_the_target() {
    let mgr = make_test_manager(["a", "b", "c", "d"].map(paused_task).into());

    let moved = ["c".into(), "d".into()];
    mgr.move_tasks(&moved, "a", false).await.unwrap();

    assert_eq!(order_of(&mgr).await, ["c", "d", "a", "b"]);
}

fn paused_task(gid: &str) -> DownloadTask {
    make_task(gid, TaskStatus::Paused)
}

#[tokio::test]
async fn move_tasks_refuses_what_it_cannot_place() {
    let mgr = make_test_manager(vec![
        make_task("a", TaskStatus::Paused),
        make_task("b", TaskStatus::Waiting),
        make_task("s", TaskStatus::Scheduled),
        make_task("c", TaskStatus::Complete),
    ]);

    for (moving, target, why) in [
        (&["b"][..], "missing", "target task missing not found"),
        (&["a", "gone"], "b", "not found"),
        (&["a"], "s", "status groups"),
        (&["a"], "c", "cannot be reordered"),
    ] {
        let moving: Vec<String> = moving.iter().map(|gid| gid.to_string()).collect();
        let err = mgr.move_tasks(&moving, target, true).await.unwrap_err();
        assert!(err.contains(why), "{err}");
    }
    assert_eq!(order_of(&mgr).await, ["a", "b", "s", "c"]);
}

#[tokio::test]
async fn change_position_moves_within_the_queue_and_stops_at_its_ends() {
    for (gid, offset, how, position, order) in [
        ("w3", 0, "POS_SET", 0, ["w3", "w1", "w2"]),
        ("w1", 1, "POS_CUR", 1, ["w2", "w1", "w3"]),
        ("w1", 0, "POS_END", 2, ["w2", "w3", "w1"]),
        ("w2", i64::MAX, "POS_CUR", 2, ["w1", "w3", "w2"]),
        ("w2", i64::MIN, "POS_END", 0, ["w2", "w1", "w3"]),
    ] {
        let queue = ["w1", "w2", "w3"].map(|gid| make_task(gid, TaskStatus::Waiting));
        let mgr = make_test_manager(queue.into());

        let moved = mgr.change_position(gid, offset, how).await;

        assert_eq!(moved.unwrap(), position, "{gid} {offset} {how}");
        assert_eq!(order_of(&mgr).await, order, "{gid} {offset} {how}");
    }
}
