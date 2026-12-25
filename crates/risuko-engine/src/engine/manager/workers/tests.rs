use super::*;
use crate::engine::manager::test_support::*;

#[tokio::test]
async fn an_ed2k_task_keeps_the_last_kad_status_of_its_worker() {
    let dir = tempfile::tempdir().unwrap();
    let mut task = ed2k_task_in(dir.path(), "kad", TaskStatus::Active);
    let mgr = make_test_manager(vec![task.clone()]);
    let options = mgr.options.read().await.clone();
    let job = mgr.job_for(&task, &options);
    let runner = mgr.runner_for(&mut task, &job, &options).unwrap();
    let ended = Err("server exhausted".into());
    finish(&mgr.tasks, &mgr.events, &job, &*runner, ended).await;

    let task = &mgr.tasks.read().await[0];
    assert_eq!(task.status, TaskStatus::Error);
    assert_eq!(task.ed2k_kad.as_ref().unwrap().state, "disabled");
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
        let mut task = make_task(gid, TaskStatus::Waiting);
        if gid == "ftp" {
            task.kind = TaskKind::Ftp;
        }
        task.uris = vec![uri.into()];
        task.dir = dir.path().to_string_lossy().into_owned();
        (task.total_length, task.completed_length) = (400_000, 100_000);
        for key in ["max-worker-retries", "max-tries"] {
            task.options.insert(key.into(), "1".into());
        }
        let mgr = make_test_manager(vec![task]);
        mgr.try_start_next().await;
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
        assert_eq!(reserved, [part.to_string_lossy()], "{gid}");
    }
}

#[tokio::test]
async fn a_worker_cancelled_before_it_ran_leaves_its_task_paused() {
    let mgr = make_test_manager(vec![make_task("g1", TaskStatus::Active)]);
    let job = test_job("g1");
    let cancel = job.cancel.clone();
    mgr.launch(job, idle_runner());
    assert!(mgr.workers.gids().contains("g1"));
    cancel.cancel();
    wait_for_workers_to_exit(&mgr).await;
    assert_eq!(mgr.tasks.read().await[0].status, TaskStatus::Paused);
}

#[tokio::test(start_paused = true)]
async fn a_stopped_worker_counts_until_it_has_left() {
    let mgr = make_test_manager(Vec::new());
    let worker = mock_worker(&mgr, test_job("g1"));
    let leaving = mgr.workers.stop("g1").unwrap();
    assert!(worker.cancel.is_cancelled());
    assert!(!leaving.within(WORKER_EXIT_TIMEOUT).await);
    assert_eq!(mgr.workers.gids().len(), 1);
    drop(worker);
    assert!(leaving.within(WORKER_EXIT_TIMEOUT).await);
    assert!(mgr.workers.stop("g1").is_none());
}

#[tokio::test]
async fn a_file_that_got_its_name_as_its_task_was_stopped_counts_as_done() {
    for status in [
        TaskStatus::Paused,
        TaskStatus::Waiting,
        TaskStatus::Scheduled,
    ] {
        let mgr = make_test_manager(vec![make_task("g1", status)]);
        let saved = Ok(PathBuf::from("/dl/f.bin"));
        let job = test_job("g1");
        finish(&mgr.tasks, &mgr.events, &job, &*idle_runner(), saved).await;
        assert_eq!(task_of(&mgr, "g1").await.status, TaskStatus::Complete);
    }
}

#[tokio::test]
async fn a_download_that_ends_as_it_is_removed_is_remembered_as_complete() {
    let mut task = make_task("race-gid", TaskStatus::Removed);
    task.total_length = 128;
    let mgr = make_test_manager(vec![task]);
    let job = Job {
        progress: Progress::resuming(128, 128),
        ..test_job("race-gid")
    };
    let saved = Ok(PathBuf::from("/dl/renamed.1.bin"));
    finish(&mgr.tasks, &mgr.events, &job, &*idle_runner(), saved).await;

    let task = &mgr.tasks.read().await[0];
    assert_eq!(task.status, TaskStatus::Removed);
    assert!(task.completed_before_remove);
    assert_eq!(task.completed_length, 128);
    assert_eq!(task.files[0].path, "/dl/renamed.1.bin");
    assert_eq!(task.files[0].completed_length, 128);
}
