use super::*;
use crate::engine::manager::test_support::*;

#[tokio::test]
async fn save_session_skips_until_a_write_bumps_rev() {
    let mgr = make_test_manager(vec![make_task("g1", TaskStatus::Complete)]);

    mgr.save_session().await.unwrap();
    let rev = mgr.tasks.rev();
    assert_eq!(mgr.saved_rev.load(Ordering::Relaxed), rev);

    mgr.save_session().await.unwrap();
    assert_eq!(mgr.tasks.rev(), rev, "no write must not bump rev");

    mgr.tasks
        .write()
        .await
        .push(make_task("g2", TaskStatus::Complete));
    assert!(mgr.tasks.rev() > rev, "write must bump rev");
    mgr.save_session().await.unwrap();
    assert_eq!(mgr.saved_rev.load(Ordering::Relaxed), mgr.tasks.rev());
}

#[tokio::test]
async fn a_queued_save_skips_what_the_previous_one_wrote() {
    let dir = tempfile::tempdir().unwrap();
    let mut mgr = make_test_manager(vec![make_task("a", TaskStatus::Paused)]);
    mgr.session = Arc::new(SessionManager::new(dir.path()));
    let mgr = Arc::new(mgr);
    let gate = mgr.save_gate.clone().lock_owned().await;
    let saver = tokio::spawn({
        let mgr = mgr.clone();
        async move { mgr.save_session().await }
    });
    tokio::task::yield_now().await;
    mgr.saved_rev.store(mgr.tasks.rev(), Ordering::Relaxed);
    drop(gate);
    saver.await.unwrap().unwrap();
    assert!(!dir.path().join(crate::engine::SESSION_FILENAME).exists());
}

#[test]
fn a_cancelled_save_keeps_the_gate_until_its_write_ends() {
    let runtime = tokio::runtime::Builder::new_current_thread()
        .max_blocking_threads(1)
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        let dir = tempfile::tempdir().unwrap();
        let mut mgr = make_test_manager(Vec::new());
        mgr.session = Arc::new(SessionManager::new(dir.path()));
        let mgr = Arc::new(mgr);
        let (release, held) = std::sync::mpsc::channel::<()>();
        let blocker = tokio::task::spawn_blocking(move || held.recv());
        let saver = tokio::spawn({
            let mgr = mgr.clone();
            async move { mgr.save_session().await }
        });
        for _ in 0..10 {
            tokio::task::yield_now().await;
        }
        saver.abort();
        assert!(saver.await.unwrap_err().is_cancelled());
        assert!(mgr.save_gate.try_lock().is_err());
        release.send(()).unwrap();
        blocker.await.unwrap().unwrap();
        drop(mgr.save_gate.lock().await);
        assert!(dir.path().join(crate::engine::SESSION_FILENAME).exists());
    });
}

#[tokio::test]
async fn loading_a_session_trims_completed_usenet_tasks() {
    let dir = tempfile::TempDir::new().unwrap();
    SessionManager::new(dir.path())
        .save(&[
            usenet_task_with_segments("done", TaskStatus::Complete),
            usenet_task_with_segments("paused", TaskStatus::Paused),
            usenet_task_with_segments("failed", TaskStatus::Error),
        ])
        .unwrap();

    let mgr = make_test_manager_with_engine_in(&dir).await;

    let tasks = mgr.tasks.read().await;
    let segments = |gid: &str| -> Vec<usize> {
        tasks
            .iter()
            .find(|task| task.gid == gid)
            .and_then(|task| task.usenet.as_ref())
            .expect(gid)
            .files
            .iter()
            .map(|file| file.segments.len())
            .collect()
    };
    assert_eq!(segments("done"), [0, 0]);
    assert_eq!(segments("paused"), [3, 2]);
    assert_eq!(segments("failed"), [3, 2]);
    let done = tasks.iter().find(|task| task.gid == "done").unwrap();
    assert_eq!(done.status, TaskStatus::Complete);
    assert_eq!(done.usenet.as_ref().unwrap().files[0].name, "one.bin");
}

#[test]
fn tasks_that_share_an_id_all_stay_and_the_later_ones_get_a_new_one() {
    let mut tasks = vec![
        make_task("dup", TaskStatus::Paused),
        make_task("keep", TaskStatus::Waiting),
        make_task("dup", TaskStatus::Complete),
    ];
    tasks[0].out = "first.bin".into();
    tasks[2].out = "second.bin".into();

    assert!(give_duplicates_a_new_gid(&mut tasks));
    assert!(!give_duplicates_a_new_gid(&mut tasks));

    assert_eq!(tasks.len(), 3);
    assert_eq!(tasks[0].gid, "dup");
    assert_eq!(tasks[0].out, "first.bin");
    assert_eq!(tasks[1].gid, "keep");
    assert_eq!(tasks[2].out, "second.bin");
    assert_ne!(tasks[2].gid, "dup");
    assert_ne!(tasks[2].gid, "keep");
}
