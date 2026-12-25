use super::*;
use crate::engine::manager::test_support::*;

async fn add_unfinished_torrent(mgr: &TaskManager, dir: &Path) -> (String, PathBuf) {
    let (torrent, pack) = pack_torrent(dir);
    std::fs::remove_file(pack.join("b.bin")).unwrap();
    (add_pack(mgr, torrent, &pack, &[]).await, pack)
}

async fn task_stamps(mgr: &TaskManager, gid: &str) -> Vec<TaskFileStamp> {
    mgr.tasks
        .read()
        .await
        .iter()
        .find(|t| t.gid == gid)
        .map(|t| t.bt_file_stamps.clone())
        .unwrap_or_default()
}

async fn tick_until_stamped(mgr: &TaskManager, gid: &str) -> Vec<TaskFileStamp> {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        mgr.update_progress().await;
        let stamps = task_stamps(mgr, gid).await;
        if !stamps.is_empty() {
            return stamps;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "the task never recorded file stamps"
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
}

fn stamped_time(stamps: &[TaskFileStamp], name: &str) -> std::time::SystemTime {
    let task = DownloadTask {
        bt_file_stamps: stamps.to_vec(),
        ..Default::default()
    };
    task.verified_files()
        .into_iter()
        .find(|stamp| stamp.path == [name])
        .unwrap()
        .modified
}

fn set_modified(file: &Path, time: std::time::SystemTime) {
    std::fs::File::options()
        .write(true)
        .open(file)
        .unwrap()
        .set_modified(time)
        .unwrap();
}

fn heard(events: &mut tokio::sync::broadcast::Receiver<EngineEvent>) -> Vec<EngineEvent> {
    std::iter::from_fn(|| events.try_recv().ok()).collect()
}

fn files_checked(gid: &str, missing: u64, paused: bool) -> EngineEvent {
    EngineEvent::BtFilesChecked {
        gid: gid.to_string(),
        missing,
        paused,
    }
}

async fn is_checking(mgr: &TaskManager, gid: &str) -> bool {
    let keys = ["verifiedLength".to_string()];
    let status = mgr.tell_status(gid, &keys).await.unwrap();
    status.get("verifiedLength").is_some()
}

async fn tick_until_checked(mgr: &TaskManager, gid: &str) {
    wait_for("the check to end", async || {
        mgr.update_progress().await;
        !is_checking(mgr, gid).await
    })
    .await;
}

async fn finished_pack(mgr: &TaskManager, dir: &Path) -> (String, PathBuf) {
    switch_seeding(mgr, false).await;
    let added = add_complete_torrent_with_rule(mgr, dir, &[]).await;
    tick_until(mgr, &added.0, (TaskStatus::Complete, false)).await;
    added
}

async fn seed_in_place(mgr: &TaskManager, dir: &Path, data: &[u8]) -> (String, PathBuf) {
    use risuko_bt::create::{create_torrent, CreateOptions};
    let source = dir.join("source");
    let file = source.join("mine.bin");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(&file, data).unwrap();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let created = create_torrent(&file, &CreateOptions::default(), |_, _| {}, &stop).unwrap();
    let gid = mgr
        .seed_created_torrent(created.bytes, &source.to_string_lossy(), created.stamps)
        .await
        .unwrap();
    tick_until_seeding(mgr, &gid).await;
    (gid, file)
}

#[test]
fn a_check_is_measured_in_bytes_of_the_selected_files() {
    let mut task = make_torrent_task("t", TaskStatus::Active);
    task.total_length = 50;
    let mut stats = torrent::TorrentStats {
        total_bytes: 200,
        file_scan: FileScan::Reading(100),
        ..Default::default()
    };
    assert_eq!(verified_length(&task, &stats), Some(25));
    stats.file_scan = FileScan::Done;
    assert_eq!(verified_length(&task, &stats), None);

    stats.file_scan = FileScan::Pending;
    assert_eq!(verified_length(&task, &stats), None);
    task.bt_recheck = check_from(TaskStatus::Active);
    assert_eq!(verified_length(&task, &stats), Some(0));
    task.verified_length = Some(25);
    assert_eq!(verified_length(&task, &stats), Some(25));
}

#[tokio::test]
async fn checking_an_intact_finished_torrent_changes_nothing() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, _) = finished_pack(&mgr, dir.path()).await;
    let mut events = mgr.events.subscribe();

    mgr.check_files_again(&gid).await.unwrap();
    mgr.wait_for_task_list_change().await;
    assert!(is_checking(&mgr, &gid).await);
    let torrent = mgr.torrent_ids.read().await[&gid];
    mgr.check_files_again(&gid).await.unwrap();
    assert_eq!(mgr.torrent_ids.read().await[&gid], torrent);
    tick_until(&mgr, &gid, (TaskStatus::Complete, false)).await;

    let changed = mgr.wait_for_task_list_change();
    assert!(tokio::time::timeout(Duration::from_secs(1), changed)
        .await
        .is_ok());
    assert_eq!(heard(&mut events), [files_checked(&gid, 0, false)]);
    let task = task_of(&mgr, &gid).await;
    assert_eq!(task.bt_recheck, None);
    assert_eq!(task.completed_length, task.total_length);
}

#[tokio::test]
async fn other_tasks_go_on_while_a_check_waits_for_its_drive() {
    for (is_magnet, quits) in [(false, false), (true, false), (false, true)] {
        let (mgr, dir) = make_test_manager_with_engine().await;
        let (gid, _) = finished_pack(&mgr, dir.path()).await;
        if is_magnet {
            let mut tasks = mgr.tasks.write().await;
            let task = tasks.iter_mut().find(|t| t.gid == gid).unwrap();
            let hash = task.info_hash.as_deref().unwrap();
            task.uris = vec![format!("magnet:?xt=urn:btih:{hash}")];
        }

        let busy = mgr.p2p_reload_lock.lock().await;
        let mut check = std::pin::pin!(mgr.check_files_again(&gid));
        assert!(futures_util::poll!(&mut check).is_pending());
        let mut other = std::pin::pin!(mgr.p2p_reload_lock.lock());
        assert!(futures_util::poll!(&mut other).is_pending());
        drop(busy);
        let turn = tokio::select! {
            biased;
            _ = &mut check => panic!("nothing else had a turn before the check was started"),
            turn = &mut other => turn,
        };

        mgr.ensure_active_magnet_resolvers_unlocked().await;
        assert!(mgr.pending_magnets.read().await.is_empty());
        assert!(mgr.torrent_ids.read().await.is_empty());
        let limit = Map::from_iter([("max-download-limit".into(), "1M".into())]);
        let edit = TaskPatch {
            options: Some(limit),
            ..Default::default()
        };
        let edited = mgr.update_task(&gid, edit).await;
        assert!(edited.unwrap_err().contains("is being updated"));

        mgr.shutting_down.store(quits, Ordering::Release);
        drop(turn);
        check.await.unwrap();
        assert!(mgr.updating_tasks.lock().is_empty());
        assert_eq!(mgr.torrent_ids.read().await.contains_key(&gid), !quits);
        if quits {
            let task = task_of(&mgr, &gid).await;
            assert_eq!(task.bt_recheck, check_from(TaskStatus::Complete));
        } else {
            tick_until(&mgr, &gid, (TaskStatus::Complete, false)).await;
        }
    }
}

// With the returned lock the check cannot go on, like on a drive that is slow to answer
async fn waiting_check<'a>(
    mgr: &'a TaskManager,
    gid: &'a str,
) -> (
    futures_util::future::LocalBoxFuture<'a, Result<(), String>>,
    tokio::sync::MutexGuard<'a, ()>,
) {
    let mut check: futures_util::future::LocalBoxFuture<'a, _> =
        Box::pin(mgr.check_files_again(gid));
    let mut turn = std::pin::pin!(async {
        tokio::task::yield_now().await;
        mgr.p2p_reload_lock.lock().await
    });
    let turn = tokio::select! {
        biased;
        _ = &mut check => panic!("nothing else had a turn before the check was started"),
        turn = &mut turn => turn,
    };
    (check, turn)
}

#[tokio::test]
async fn a_removed_task_does_not_hold_its_torrent_while_its_check_waits() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, pack) = finished_pack(&mgr, dir.path()).await;
    let hash = task_of(&mgr, &gid).await.info_hash.unwrap();
    let torrent = std::fs::read(mgr.saved_torrent_path(&hash).unwrap()).unwrap();

    let (check, turn) = waiting_check(&mgr, &gid).await;
    mgr.remove(&gid).await.unwrap();
    let mut add = std::pin::pin!(add_pack(&mgr, torrent, &pack, &[]));
    assert!(futures_util::poll!(&mut add).is_pending());
    drop(turn);
    let (_, added) = tokio::join!(check, add);

    assert!(mgr.updating_tasks.lock().is_empty());
    assert!(mgr.torrent_ids.read().await.contains_key(&added));
    assert_eq!(task_of(&mgr, &gid).await.status, TaskStatus::Removed);
    tick_until(&mgr, &added, (TaskStatus::Complete, false)).await;
}

#[tokio::test]
async fn a_magnet_copy_cannot_take_a_torrent_that_is_being_checked() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, _) = finished_pack(&mgr, dir.path()).await;
    let mut copy = task_of(&mgr, &gid).await;
    let hash = copy.info_hash.clone().unwrap();
    let magnet = format!("magnet:?xt=urn:btih:{hash}");
    copy.gid = "copy".into();
    copy.status = TaskStatus::Active;
    copy.uris = vec![magnet.clone()];
    let load_saved = ("bt-load-saved-metadata".into(), Value::Bool(true));
    copy.options.extend([load_saved]);
    assert!(!copy.needs_path_check());

    let (check, turn) = waiting_check(&mgr, &gid).await;
    // Only the search for the details finds them now
    let saved = mgr.saved_torrent_path(&hash).unwrap();
    std::fs::rename(saved, Path::new(&copy.dir).join(format!("{hash}.torrent"))).unwrap();
    mgr.tasks.write().await.push(copy);
    mgr.spawn_magnet_metadata_resolver("copy".into(), magnet)
        .await;
    wait_for("the copy to be refused", async || {
        task_of(&mgr, "copy").await.status == TaskStatus::Error
    })
    .await;
    let refusal = task_of(&mgr, "copy").await.error_message.unwrap();
    assert!(refusal.contains(ALREADY_REGISTERED), "{refusal}");
    drop(turn);
    check.await.unwrap();
    tick_until(&mgr, &gid, (TaskStatus::Complete, false)).await;
}

#[tokio::test]
async fn a_torrent_belongs_to_its_task_while_its_check_waits_for_the_drive() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, _) = finished_pack(&mgr, dir.path()).await;
    let mut copy = task_of(&mgr, &gid).await;
    let hash = copy.info_hash.clone().unwrap();
    let saved = mgr.saved_torrent_path(&hash).unwrap();
    let torrent = std::fs::read(&saved).unwrap();
    copy.gid = "copy".into();
    copy.status = TaskStatus::Active;
    {
        let mut tasks = mgr.tasks.write().await;
        let task = tasks.iter_mut().find(|t| t.gid == gid).unwrap();
        task.uris = vec![format!("magnet:?xt=urn:btih:{hash}")];
    }

    let (check, turn) = waiting_check(&mgr, &gid).await;
    mgr.tasks.write().await.push(copy);
    mgr.ensure_active_magnet_resolvers_unlocked().await;
    let copy = task_of(&mgr, "copy").await;
    assert!(copy.error_message.unwrap().contains("already registered"));

    std::fs::remove_file(saved).unwrap();
    mgr.pause(&gid).await.unwrap();
    let mut again = std::pin::pin!(mgr.check_files_again(&gid));
    assert!(futures_util::poll!(&mut again).is_pending());
    let mut of_copy = std::pin::pin!(mgr.check_files_again("copy"));
    assert!(futures_util::poll!(&mut of_copy).is_pending());
    let mut add = std::pin::pin!(mgr.add_torrent_task(torrent, Map::new()));
    assert!(futures_util::poll!(&mut add).is_pending());
    drop(turn);
    let (check, again, of_copy, added) = tokio::join!(check, again, of_copy, add);

    check.unwrap();
    assert!(again.unwrap_err().contains("is being updated"));
    assert!(of_copy.unwrap_err().contains("running the same torrent"));
    let expected = format!("InfoHash {hash} {ALREADY_REGISTERED} {gid}");
    assert!(added.unwrap_err().contains(&expected));
    assert_eq!(mgr.tasks.read().await.len(), 2);
    mgr.unpause(&gid).await.unwrap();
    tick_until(&mgr, &gid, (TaskStatus::Complete, false)).await;
}

#[tokio::test]
async fn a_damaged_file_found_by_a_check_is_downloaded_again() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, pack) = finished_pack(&mgr, dir.path()).await;
    let damaged = pack.join("b.bin");
    let time = damaged.metadata().unwrap().modified().unwrap();
    std::fs::write(&damaged, vec![9u8; 30_000]).unwrap();
    set_modified(&damaged, time);
    let mut events = mgr.events.subscribe();

    mgr.check_files_again(&gid).await.unwrap();
    tick_until_checked(&mgr, &gid).await;

    let task = task_of(&mgr, &gid).await;
    assert_eq!((task.status, task.bt_recheck), (TaskStatus::Active, None));
    let missing = task.total_length - task.completed_length;
    assert!(missing > 0);
    assert_eq!(heard(&mut events), [files_checked(&gid, missing, false)]);
    mgr.update_progress().await;
    assert_eq!(heard(&mut events), []);
}

#[tokio::test]
async fn a_checked_seeder_keeps_its_upload_total_and_its_seeding_time() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    switch_seeding(&mgr, true).await;
    let rule = [("keep-seeding", "true")];
    let gid = seed_complete_torrent(&mgr, dir.path(), &rule).await;
    {
        let mut tasks = mgr.tasks.write().await;
        let task = tasks.iter_mut().find(|t| t.gid == gid).unwrap();
        task.upload_length = 1234;
        task.seeded_ms = 5000;
    }
    mgr.torrent_upload_bases.lock().remove(&gid);
    mgr.update_progress().await;
    let mut events = mgr.events.subscribe();

    mgr.check_files_again(&gid).await.unwrap();
    assert!(!task_of(&mgr, &gid).await.seeder);
    tick_until(&mgr, &gid, (TaskStatus::Active, true)).await;

    let task = task_of(&mgr, &gid).await;
    assert_eq!(task.upload_length, 1234);
    assert!(task.seeding_total_ms(crate::engine::util::now_ms()) >= 5000);
    assert_eq!(heard(&mut events), [files_checked(&gid, 0, false)]);
}

#[tokio::test]
async fn a_check_that_was_paused_goes_on_without_announcing_the_download() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, _) = finished_pack(&mgr, dir.path()).await;
    for all in [false, true] {
        mgr.check_files_again(&gid).await.unwrap();
        mgr.pause(&gid).await.unwrap();
        let mut events = mgr.events.subscribe();
        if all {
            mgr.unpause_all().await;
        } else {
            mgr.unpause(&gid).await.unwrap();
        }
        tick_until(&mgr, &gid, (TaskStatus::Complete, false)).await;
        let expected = [files_checked(&gid, 0, false)];
        assert_eq!(heard(&mut events), expected, "all: {all}");
    }
}

#[tokio::test]
async fn a_check_cut_short_by_a_restart_goes_on_without_announcing_the_download() {
    let dir = tempfile::TempDir::new().unwrap();
    let gid = {
        let mgr = make_test_manager_with_engine_in(&dir).await;
        let (gid, _) = finished_pack(&mgr, dir.path()).await;
        mgr.check_files_again(&gid).await.unwrap();
        mgr.shutdown().await;
        gid
    };
    let mgr = make_test_manager_with_engine_in(&dir).await;
    let mut events = mgr.events.subscribe();

    mgr.unpause(&gid).await.unwrap();
    assert!(is_checking(&mgr, &gid).await);
    tick_until(&mgr, &gid, (TaskStatus::Complete, false)).await;

    assert_eq!(heard(&mut events), [files_checked(&gid, 0, false)]);
}

#[tokio::test]
async fn changed_files_that_seed_in_place_stop_the_torrent_and_stay_as_they_are() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let original = vec![1u8; 40_000];
    let edited = vec![7u8; 50_000];
    let (gid, file) = seed_in_place(&mgr, dir.path(), &original).await;
    for check in [false, true] {
        std::fs::write(&file, &edited).unwrap();
        if check {
            mgr.check_files_again(&gid).await.unwrap();
        } else {
            mgr.pause(&gid).await.unwrap();
            forget_torrent_like_a_restart(&mgr, &gid).await;
            mgr.unpause(&gid).await.unwrap();
        }
        tick_until(&mgr, &gid, (TaskStatus::Error, false)).await;
        let code = task_of(&mgr, &gid).await.error_code;
        assert_eq!(code.as_deref(), Some("505"), "check: {check}");
        assert!(std::fs::read(&file).unwrap() == edited, "check: {check}");

        std::fs::write(&file, &original).unwrap();
        mgr.unpause(&gid).await.unwrap();
        tick_until(&mgr, &gid, (TaskStatus::Active, true)).await;
    }
}

#[tokio::test]
async fn a_check_does_not_seed_files_again_that_were_stopped() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, _) = seed_in_place(&mgr, dir.path(), &[1u8; 40_000]).await;
    let stop = || task_options(&[("seed-time", Value::from(0))]);
    mgr.check_files_again(&gid).await.unwrap();
    mgr.change_option(&gid, stop()).await.unwrap();
    tick_until_checked(&mgr, &gid).await;
    assert_eq!(
        seeding_state(&mgr, &gid).await,
        (TaskStatus::Complete, false)
    );

    mgr.check_files_again(&gid).await.unwrap();
    tick_until_checked(&mgr, &gid).await;
    assert_eq!(
        seeding_state(&mgr, &gid).await,
        (TaskStatus::Complete, false)
    );
}

#[tokio::test]
async fn a_finished_magnet_is_checked_with_or_without_its_saved_details() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    switch_seeding(&mgr, false).await;
    let data = vec![1u8; 40_000];
    let downloads = dir.path().join("downloads");
    std::fs::create_dir_all(&downloads).unwrap();
    std::fs::write(downloads.join("setup.bin"), &data).unwrap();
    let torrent = torrent_of(&[("setup.bin", &data)], "first");
    let gid = add_saved_magnet(&mgr, dir.path(), &torrent).await;
    tick_until(&mgr, &gid, (TaskStatus::Complete, false)).await;
    let hash = task_of(&mgr, &gid).await.info_hash.unwrap();
    let saved = downloads.join(format!("{hash}.torrent"));
    let persisted = mgr.saved_torrent_path(&hash).unwrap();
    assert!(persisted.exists());

    for (loaded, is_saved) in [(true, false), (false, true)] {
        if is_saved {
            std::fs::write(&saved, &torrent).unwrap();
        } else {
            std::fs::remove_file(&saved).unwrap();
        }
        if !loaded {
            std::fs::remove_file(&persisted).ok();
            forget_torrent_like_a_restart(&mgr, &gid).await;
        }
        mgr.check_files_again(&gid).await.unwrap();
        assert!(mgr.torrent_ids.read().await.contains_key(&gid));
        tick_until(&mgr, &gid, (TaskStatus::Complete, false)).await;
    }

    forget_torrent_like_a_restart(&mgr, &gid).await;
    std::fs::remove_file(&saved).unwrap();
    std::fs::remove_file(&persisted).ok();
    let error = mgr.check_files_again(&gid).await.unwrap_err();
    assert!(error.contains("missing"), "{error}");
    assert_eq!(
        seeding_state(&mgr, &gid).await,
        (TaskStatus::Complete, false)
    );
}

fn damage(pack: &Path) {
    std::fs::write(pack.join("b.bin"), vec![9u8; 30_000]).unwrap();
}

#[tokio::test]
async fn a_paused_torrent_is_paused_again_after_its_check() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    switch_seeding(&mgr, true).await;
    let rule = [("keep-seeding", "true")];
    let (gid, pack) = add_complete_torrent_with_rule(&mgr, dir.path(), &rule).await;
    tick_until_seeding(&mgr, &gid).await;
    assert!(keeps_a_peer(&mgr, &gid).await);
    mgr.pause(&gid).await.unwrap();
    for is_damaged in [false, true] {
        if is_damaged {
            damage(&pack);
        }
        let mut events = mgr.events.subscribe();
        mgr.check_files_again(&gid).await.unwrap();
        assert!(is_checking(&mgr, &gid).await);
        tick_until(&mgr, &gid, (TaskStatus::Paused, !is_damaged)).await;

        let task = task_of(&mgr, &gid).await;
        let missing = task.total_length - task.completed_length;
        assert_eq!(missing > 0, is_damaged);
        assert_eq!(heard(&mut events), [files_checked(&gid, missing, true)]);
        assert_eq!((task.bt_recheck, task.seeding_since), (None, 0));
        wait_for("the engine to pause", async || {
            !keeps_a_peer(&mgr, &gid).await
        })
        .await;
    }
}

#[tokio::test]
async fn a_paused_download_whose_files_turn_out_complete_is_finished() {
    for seeds in [false, true] {
        let (mgr, dir) = make_test_manager_with_engine().await;
        switch_seeding(&mgr, seeds).await;
        let rule = [("pause", "true"), ("keep-seeding", "true")];
        let (gid, _) =
            add_complete_torrent_with_rule(&mgr, dir.path(), &rule[..1 + usize::from(seeds)]).await;
        assert_eq!(task_of(&mgr, &gid).await.status, TaskStatus::Paused);
        let mut events = mgr.events.subscribe();

        mgr.check_files_again(&gid).await.unwrap();
        let ends_as = if seeds {
            (TaskStatus::Paused, true)
        } else {
            (TaskStatus::Complete, false)
        };
        tick_until(&mgr, &gid, ends_as).await;

        let mut expected = vec![EngineEvent::BtDownloadComplete {
            gid: gid.clone(),
            seeding: seeds,
        }];
        if !seeds {
            expected.push(EngineEvent::DownloadComplete {
                gid: gid.clone(),
                seeded: false,
            });
        }
        assert_eq!(heard(&mut events), expected);
    }
}

#[tokio::test]
async fn an_unfinished_download_goes_on_after_its_check() {
    for (status, resumed) in [
        (TaskStatus::Active, false),
        (TaskStatus::Error, false),
        (TaskStatus::Paused, true),
    ] {
        let (mgr, dir) = make_test_manager_with_engine().await;
        let (torrent, pack) = pack_torrent(dir.path());
        damage(&pack);
        let gid = add_pack(&mgr, torrent, &pack, &[]).await;
        restored_stats(&mgr, &gid, "the first scan", |stats| {
            stats.file_scan == FileScan::Done
        })
        .await;
        mgr.update_progress().await;
        mgr.tasks.write().await[0].status = status;
        let mut events = mgr.events.subscribe();

        mgr.check_files_again(&gid).await.unwrap();
        let start = EngineEvent::DownloadStart { gid: gid.clone() };
        if resumed {
            mgr.pause(&gid).await.unwrap();
            mgr.unpause(&gid).await.unwrap();
            let pause = EngineEvent::DownloadPause { gid: gid.clone() };
            assert_eq!(heard(&mut events), [pause, start.clone()]);
        }
        tick_until_checked(&mgr, &gid).await;

        assert_eq!(task_of(&mgr, &gid).await.status, TaskStatus::Active);
        let expected = Vec::from_iter((status == TaskStatus::Error).then_some(start));
        assert_eq!(heard(&mut events), expected, "{status}");
    }
}

#[tokio::test]
async fn a_torrent_of_an_rpc_client_survives_a_check_before_its_first_piece() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let options = task_options(&[("risuko-rpc-untrusted", Value::Bool(true))]);
    let torrent = torrent_of(&[("setup.bin", &[1u8; 40_000])], "rpc");
    let gid = mgr.add_torrent_task(torrent, options).await.unwrap();
    restored_stats(&mgr, &gid, "its file", |stats| {
        stats.file_scan == FileScan::Done
    })
    .await;
    mgr.update_progress().await;

    mgr.check_files_again(&gid).await.unwrap();
    tick_until_checked(&mgr, &gid).await;

    let task = task_of(&mgr, &gid).await;
    assert_eq!(
        (task.status, task.error_message),
        (TaskStatus::Active, None)
    );
}

#[tokio::test]
async fn a_check_leaves_a_file_alone_that_another_torrent_took() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    switch_seeding(&mgr, false).await;
    let (old, path) = add_finished_file(&mgr, dir.path(), &[1u8; 40_000]).await;
    tick_until(&mgr, &old, (TaskStatus::Complete, false)).await;
    std::fs::write(&path, [2u8; 40_000]).unwrap();
    forget_torrent_like_a_restart(&mgr, &old).await;
    std::fs::remove_file(&path).unwrap();
    let newer = torrent_of(&[("setup.bin", &[2u8; 40_000])], "second");
    mgr.add_torrent_task(newer, Map::new()).await.unwrap();
    wait_for("the newer file", async || path.exists()).await;

    let error = mgr.check_files_again(&old).await.unwrap_err();

    assert!(error.contains(PATH_CONFLICT), "{error}");
    assert_eq!(
        seeding_state(&mgr, &old).await,
        (TaskStatus::Complete, false)
    );
}

#[tokio::test]
async fn only_a_torrent_with_known_files_can_be_checked() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (running, _) = finished_pack(&mgr, dir.path()).await;
    wait_for("the record of its files", async || {
        !task_of(&mgr, &running).await.bt_file_stamps.is_empty()
    })
    .await;
    let hash = task_of(&mgr, &running).await.info_hash;
    let with_hash = |gid: &str, status, hash: Option<String>| {
        let mut task = make_torrent_task(gid, status);
        task.info_hash = hash;
        task
    };
    let known = || Some("a".repeat(40));
    mgr.tasks.write().await.extend([
        with_hash("waiting", TaskStatus::Waiting, known()),
        with_hash("scheduled", TaskStatus::Scheduled, known()),
        with_hash("removed", TaskStatus::Removed, known()),
        with_hash("not saved", TaskStatus::Complete, Some("b".repeat(40))),
        with_hash("no details", TaskStatus::Paused, None),
        with_hash("same torrent", TaskStatus::Complete, hash),
        make_task("web", TaskStatus::Complete),
    ]);
    let mut not_created = with_hash("not created", TaskStatus::Active, known());
    let untrusted = ("risuko-rpc-untrusted", Value::Bool(true));
    not_created.options = task_options(&[untrusted]);
    mgr.tasks.write().await.push(not_created);
    let before = serde_json::to_value(&*mgr.tasks.read().await).unwrap();
    for gid in [
        "waiting",
        "scheduled",
        "removed",
        "not saved",
        "no details",
        "same torrent",
        "web",
        "not created",
        "unknown",
    ] {
        assert!(mgr.check_files_again(gid).await.is_err(), "{gid}");
    }
    let after = serde_json::to_value(&*mgr.tasks.read().await).unwrap();
    assert_eq!(after, before);
}

#[test]
fn file_stamps_are_asked_for_once_per_finish() {
    let mut task = DownloadTask::new_torrent("t".into(), "/dl".into(), None, Map::new());
    let mut attempted = HashSet::new();
    assert!(wants_file_stamps(&mut task, true, &mut attempted));
    assert!(!wants_file_stamps(&mut task, true, &mut attempted));

    task.bt_file_stamps = vec![TaskFileStamp::default()];
    assert!(!wants_file_stamps(&mut task, false, &mut attempted));
    assert!(task.bt_file_stamps.is_empty());
    assert!(attempted.is_empty());
    assert!(wants_file_stamps(&mut task, true, &mut attempted));

    attempted.clear();
    task.bt_file_stamps = vec![TaskFileStamp::default()];
    assert!(!wants_file_stamps(&mut task, true, &mut attempted));
}

#[test]
fn a_failed_flush_marks_the_task_once_and_drops_its_stamps() {
    let mut task = make_torrent_task("t", TaskStatus::Active);
    task.bt_file_stamps = vec![TaskFileStamp::default()];
    assert!(!remember_failed_flush(&mut task, false, Some("boot-a")));
    assert_eq!(task.bt_flush_failed_boot, None);
    assert_eq!(task.bt_file_stamps.len(), 1);

    assert!(remember_failed_flush(&mut task, true, Some("boot-a")));
    assert_eq!(task.bt_flush_failed_boot.as_deref(), Some("boot-a"));
    assert!(task.bt_file_stamps.is_empty());

    task.bt_file_stamps = vec![TaskFileStamp::default()];
    assert!(!remember_failed_flush(&mut task, true, Some("boot-b")));
    assert!(!remember_failed_flush(&mut task, false, Some("boot-b")));
    assert_eq!(task.bt_flush_failed_boot.as_deref(), Some("boot-a"));
    assert_eq!(task.bt_file_stamps.len(), 1);

    let mut unknown = make_torrent_task("u", TaskStatus::Active);
    assert!(remember_failed_flush(&mut unknown, true, None));
    assert_eq!(unknown.bt_flush_failed_boot.as_deref(), Some("unknown"));
}

#[test]
fn a_task_marked_by_a_failed_flush_is_never_asked_for_stamps() {
    let mut task = make_torrent_task("t", TaskStatus::Active);
    task.bt_flush_failed_boot = Some("boot-a".into());
    let mut attempted = HashSet::new();
    assert!(!wants_file_stamps(&mut task, true, &mut attempted));
    assert!(!wants_file_stamps(&mut task, false, &mut attempted));
    assert!(!wants_file_stamps(&mut task, true, &mut attempted));
    assert!(attempted.is_empty());
    assert!(!takes_late_file_stamps(&task, "t"));

    task.bt_flush_failed_boot = None;
    assert!(takes_late_file_stamps(&task, "t"));
    assert!(wants_file_stamps(&mut task, true, &mut attempted));
}

#[test]
fn a_flush_failed_at_shutdown_marks_only_the_named_torrent_tasks() {
    let mut failed = make_torrent_task("failed", TaskStatus::Paused);
    failed.bt_file_stamps = vec![TaskFileStamp::default()];
    let mut marked = make_torrent_task("marked", TaskStatus::Active);
    marked.bt_flush_failed_boot = Some("boot-a".into());
    let mut healthy = make_torrent_task("healthy", TaskStatus::Complete);
    healthy.bt_file_stamps = vec![TaskFileStamp::default()];
    let http = make_task("http", TaskStatus::Active);
    let mut tasks = vec![failed, marked, healthy, http];
    let named: HashSet<String> = ["failed", "marked", "http"]
        .into_iter()
        .map(String::from)
        .collect();

    assert!(mark_flushes_failed_at_shutdown(
        &mut tasks,
        &named,
        Some("boot-b")
    ));
    assert_eq!(tasks[0].bt_flush_failed_boot.as_deref(), Some("boot-b"));
    assert!(tasks[0].bt_file_stamps.is_empty());
    assert_eq!(tasks[1].bt_flush_failed_boot.as_deref(), Some("boot-a"));
    assert_eq!(tasks[2].bt_flush_failed_boot, None);
    assert_eq!(tasks[2].bt_file_stamps.len(), 1);
    assert_eq!(tasks[3].bt_flush_failed_boot, None);
    assert!(!tasks.iter().any(|task| misses_flush_mark(task, &named)));

    assert!(!mark_flushes_failed_at_shutdown(
        &mut tasks,
        &named,
        Some("boot-c")
    ));
    assert_eq!(tasks[0].bt_flush_failed_boot.as_deref(), Some("boot-b"));
    assert!(!mark_flushes_failed_at_shutdown(
        &mut tasks,
        &HashSet::new(),
        Some("boot-b")
    ));

    let mut unknown = vec![make_torrent_task("failed", TaskStatus::Error)];
    assert!(misses_flush_mark(&unknown[0], &named));
    assert!(mark_flushes_failed_at_shutdown(&mut unknown, &named, None));
    assert_eq!(unknown[0].bt_flush_failed_boot.as_deref(), Some("unknown"));
}

fn flush_marks_after_loading(
    saved: &[(&str, Option<&str>)],
    boot: Option<&str>,
) -> Vec<(String, Option<String>)> {
    let dir = tempfile::TempDir::new().unwrap();
    let session = SessionManager::new(dir.path());
    let tasks: Vec<DownloadTask> = saved
        .iter()
        .map(|(gid, mark)| {
            let mut task = make_torrent_task(gid, TaskStatus::Paused);
            task.bt_flush_failed_boot = mark.map(str::to_string);
            task
        })
        .collect();
    session.save(&tasks).unwrap();
    let mut loaded = session.load();
    forget_failed_flushes_from_earlier_boots(&mut loaded, boot);
    loaded
        .into_iter()
        .map(|task| (task.gid, task.bt_flush_failed_boot))
        .collect()
}

#[test]
fn loading_on_the_same_boot_keeps_the_flush_mark() {
    assert_eq!(
        flush_marks_after_loading(&[("t", Some("boot-a"))], Some("boot-a")),
        [("t".to_string(), Some("boot-a".to_string()))]
    );
    assert_eq!(
        flush_marks_after_loading(&[("t", Some("1794000000"))], Some("1794000060")),
        [("t".to_string(), Some("1794000000".to_string()))]
    );
}

#[test]
fn loading_after_a_restart_of_the_machine_clears_the_flush_mark() {
    assert_eq!(
        flush_marks_after_loading(&[("t", Some("boot-a"))], Some("boot-b")),
        [("t".to_string(), None)]
    );
    assert_eq!(
        flush_marks_after_loading(&[("t", Some("1794000000"))], Some("1794086400")),
        [("t".to_string(), None)]
    );
}

#[test]
fn an_unknown_boot_keeps_the_flush_mark() {
    assert_eq!(
        flush_marks_after_loading(
            &[("unknown", Some("unknown")), ("known", Some("boot-a"))],
            Some("boot-b")
        )[0],
        ("unknown".to_string(), Some("unknown".to_string()))
    );
    assert_eq!(
        flush_marks_after_loading(&[("t", Some("boot-a"))], None),
        [("t".to_string(), Some("boot-a".to_string()))]
    );
}

#[test]
fn a_session_file_without_the_flush_mark_loads_unmarked() {
    let task = make_torrent_task("t", TaskStatus::Paused);
    let encoded = serde_json::to_value(&task).unwrap();
    assert!(encoded.get("bt_flush_failed_boot").is_none());
    assert_eq!(
        flush_marks_after_loading(&[("t", None)], Some("boot-a")),
        [("t".to_string(), None)]
    );

    let mut marked = task;
    marked.bt_flush_failed_boot = Some("boot-a".into());
    let encoded = serde_json::to_value(&marked).unwrap();
    assert_eq!(encoded["bt_flush_failed_boot"], serde_json::json!("boot-a"));
    let restored: DownloadTask = serde_json::from_value(encoded).unwrap();
    assert_eq!(restored.bt_flush_failed_boot.as_deref(), Some("boot-a"));
}

#[test]
fn the_flush_mark_is_not_sent_to_clients() {
    let mut task = make_torrent_task("t", TaskStatus::Active);
    task.bt_flush_failed_boot = Some("boot-mark-7f3a".into());
    let status = serde_json::to_string(&task.to_rpc_status(&[])).unwrap();
    assert!(!status.contains("boot-mark-7f3a"));
    assert!(!status.contains("bt_flush_failed_boot"));
    assert!(!status.to_ascii_lowercase().contains("flushfailed"));
}

#[tokio::test]
async fn the_manager_forgets_flush_marks_from_an_earlier_boot_when_it_loads() {
    let dir = tempfile::TempDir::new().unwrap();
    let marked = |gid: &str, mark: &str| {
        let mut task = make_torrent_task(gid, TaskStatus::Paused);
        task.bt_flush_failed_boot = Some(mark.to_string());
        task
    };
    let current = crate::engine::boot_id::current();
    let mut saved = vec![
        marked("earlier", "a-boot-before-this-one"),
        marked("unknown", crate::engine::boot_id::UNKNOWN),
    ];
    if let Some(current) = current {
        saved.push(marked("current", current));
    }
    SessionManager::new(dir.path()).save(&saved).unwrap();

    let mgr = make_test_manager_with_engine_in(&dir).await;

    let tasks = mgr.tasks.read().await;
    let mark = |gid: &str| {
        tasks
            .iter()
            .find(|task| task.gid == gid)
            .unwrap()
            .bt_flush_failed_boot
            .clone()
    };
    assert_eq!(mark("unknown").as_deref(), Some("unknown"));
    if let Some(current) = current {
        assert_eq!(mark("earlier"), None);
        assert_eq!(mark("current").as_deref(), Some(current));
    } else {
        assert_eq!(mark("earlier").as_deref(), Some("a-boot-before-this-one"));
    }
}

#[test]
fn a_torrent_error_fails_a_seeder_once_unfinished_or_on_a_storage_failure() {
    let downloading = make_torrent_task("d", TaskStatus::Active);
    let mut seeding = make_torrent_task("s", TaskStatus::Active);
    seeding.seeder = true;
    seeding.seeding_since = 1;

    assert!(surfaces_torrent_error(&downloading, false, false, false));
    assert!(surfaces_torrent_error(&downloading, true, false, false));
    assert!(surfaces_torrent_error(&seeding, false, false, false));
    assert!(!surfaces_torrent_error(&seeding, true, false, false));
    assert!(!surfaces_torrent_error(&downloading, false, true, false));
    assert!(!surfaces_torrent_error(&seeding, false, true, false));
    assert!(surfaces_torrent_error(&seeding, true, false, true));
    assert!(surfaces_torrent_error(&downloading, true, false, true));
    assert!(!surfaces_torrent_error(&seeding, true, true, true));
    for status in [TaskStatus::Paused, TaskStatus::Error, TaskStatus::Complete] {
        for storage_error in [false, true] {
            assert!(!surfaces_torrent_error(
                &make_torrent_task("x", status),
                false,
                false,
                storage_error
            ));
        }
    }
}

#[tokio::test]
async fn a_seeding_torrent_whose_files_cannot_be_prepared_fails() {
    use risuko_bt::create::{create_torrent, CreateOptions};
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (healthy, _) = add_complete_torrent(&mgr, dir.path()).await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !mgr
        .tasks
        .read()
        .await
        .iter()
        .any(|t| t.gid == healthy && t.seeder)
    {
        assert!(std::time::Instant::now() < deadline, "never seeded");
        mgr.update_progress().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let source = dir.path().join("blocked");
    let pack = source.join("pack");
    std::fs::create_dir_all(pack.join("sub")).unwrap();
    std::fs::write(pack.join("a.bin"), vec![1u8; 40_000]).unwrap();
    std::fs::write(pack.join("sub").join("b.bin"), vec![2u8; 30_000]).unwrap();
    let created = create_torrent(
        &pack,
        &CreateOptions {
            version: risuko_bt::core::MetaVersion::V1,
            piece_length: Some(STAMPED_PIECE as u32),
            ..Default::default()
        },
        |_, _| {},
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    std::fs::remove_dir_all(pack.join("sub")).unwrap();
    std::fs::write(pack.join("sub"), b"").unwrap();
    let parts = risuko_bt::storage::parts_dir_for(&pack, &created.info_hash_v1.unwrap().to_hex());
    std::fs::create_dir_all(&parts).unwrap();
    for idx in 0..created.file_count {
        std::fs::write(parts.join(idx.to_string()), b"").unwrap();
    }
    let mut options = TaskManager::seed_in_place_options(&source.to_string_lossy());
    options.remove(SEED_IN_PLACE_KEY);
    let gid = mgr.add_torrent_task(created.bytes, options).await.unwrap();
    {
        let mut tasks = mgr.tasks.write().await;
        let task = tasks.iter_mut().find(|t| t.gid == gid).unwrap();
        task.seeder = true;
        task.seeding_since = 1;
    }
    let stats = restored_stats(&mgr, &gid, "the storage error", |stats| {
        stats.error.is_some()
    })
    .await;
    let blocked = pack.join("sub").join("b.bin").display().to_string();
    let error = stats.error.unwrap();
    assert!(error.contains(&blocked), "{error}");
    assert!(!stats.is_finished);

    let mut events = mgr.events.subscribe();
    mgr.update_progress().await;

    {
        let tasks = mgr.tasks.read().await;
        let task = tasks.iter().find(|t| t.gid == gid).unwrap();
        assert_eq!(task.status, TaskStatus::Error);
        assert_eq!(task.error_message.as_deref(), Some(error.as_str()));
        assert!(!task.seeder);
        assert_eq!(task.seeding_since, 0);
        assert_eq!((task.download_speed, task.upload_speed), (0, 0));
        let other = tasks.iter().find(|t| t.gid == healthy).unwrap();
        assert_eq!((other.status, other.seeder), (TaskStatus::Active, true));
        assert!(other.error_message.is_none());
    }
    let mut failed = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let EngineEvent::DownloadError { gid } = event {
            failed.push(gid);
        }
    }
    assert_eq!(failed, [gid]);
}

#[tokio::test]
async fn a_finished_seeder_fails_on_a_storage_error_but_not_a_hash_disagreement() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, _) = add_complete_torrent(&mgr, dir.path()).await;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while !mgr
        .tasks
        .read()
        .await
        .iter()
        .any(|t| t.gid == gid && t.seeder)
    {
        assert!(std::time::Instant::now() < deadline, "never seeded");
        mgr.update_progress().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let root = restored_stats(&mgr, &gid, "the seeder to finish", |stats| {
        stats.is_finished
    })
    .await
    .resolved_root
    .map(PathBuf::from)
    .unwrap();
    let force = |error: &str, storage: bool| {
        let mut forced = torrent::FORCED_ERRORS.lock();
        forced.retain(|(dir, ..)| *dir != root);
        forced.push((root.clone(), error.to_string(), storage));
    };
    let mut events = mgr.events.subscribe();

    force(
        "Piece 1 matches its v1 hash but not its v2 hash; the torrent's hashes disagree",
        false,
    );
    mgr.update_progress().await;
    {
        let tasks = mgr.tasks.read().await;
        let task = tasks.iter().find(|t| t.gid == gid).unwrap();
        assert_eq!((task.status, task.seeder), (TaskStatus::Active, true));
        assert!(task.error_message.is_none());
    }

    let error = "Disk write failed: No space left on device";
    force(error, true);
    mgr.update_progress().await;
    torrent::FORCED_ERRORS
        .lock()
        .retain(|(dir, ..)| *dir != root);
    {
        let tasks = mgr.tasks.read().await;
        let task = tasks.iter().find(|t| t.gid == gid).unwrap();
        assert_eq!(task.status, TaskStatus::Error);
        assert_eq!(task.error_message.as_deref(), Some(error));
        assert!(!task.seeder);
        assert_eq!(task.seeding_since, 0);
        assert_eq!((task.download_speed, task.upload_speed), (0, 0));
    }
    let mut failed = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let EngineEvent::DownloadError { gid } = event {
            failed.push(gid);
        }
    }
    assert_eq!(failed, [gid]);
}

#[tokio::test]
async fn a_finished_torrent_records_its_file_stamps() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, pack) = add_complete_torrent(&mgr, dir.path()).await;
    let stamps = tick_until_stamped(&mgr, &gid).await;
    let mut recorded: Vec<(Vec<String>, u64)> = stamps
        .iter()
        .map(|stamp| (stamp.path.clone(), stamp.length))
        .collect();
    recorded.sort();
    assert_eq!(
        recorded,
        [
            (vec!["a.bin".to_string()], 40_000),
            (vec!["b.bin".to_string()], 30_000),
        ]
    );
    assert_eq!(
        stamped_time(&stamps, "a.bin"),
        std::fs::metadata(pack.join("a.bin"))
            .unwrap()
            .modified()
            .unwrap()
    );
}

#[tokio::test]
async fn a_restored_torrent_with_unchanged_files_does_not_rehash() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, pack) = add_complete_torrent(&mgr, dir.path()).await;
    let stored = tick_until_stamped(&mgr, &gid).await;
    let stamped = stamped_time(&stored, "a.bin");
    let a = pack.join("a.bin");

    forget_torrent_like_a_restart(&mgr, &gid).await;
    let mut bytes = std::fs::read(&a).unwrap();
    bytes[..STAMPED_PIECE].fill(0);
    std::fs::write(&a, &bytes).unwrap();
    set_modified(&a, stamped);
    mgr.restore_saved_torrent_files().await;
    let stats = restored_stats(&mgr, &gid, "the restored torrent to finish", |stats| {
        stats.is_finished
    })
    .await;
    assert_eq!(stats.downloaded_bytes, stats.total_bytes);

    forget_torrent_like_a_restart(&mgr, &gid).await;
    set_modified(&a, stamped + std::time::Duration::from_secs(5));
    mgr.tasks
        .write()
        .await
        .iter_mut()
        .find(|t| t.gid == gid)
        .unwrap()
        .bt_file_stamps = stored;
    mgr.restore_saved_torrent_files().await;
    restored_stats(&mgr, &gid, "the recheck to find the damage", |stats| {
        stats.total_bytes > 0 && stats.downloaded_bytes == stats.total_bytes - STAMPED_PIECE as u64
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let (te, tid) = mgr.torrent_target(&gid).await.unwrap();
    assert!(!te.get_torrent_stats(tid).unwrap().is_finished);
    mgr.update_progress().await;
    assert!(task_stamps(&mgr, &gid).await.is_empty());
}

async fn task_record(mgr: &TaskManager, gid: &str) -> Option<TaskResumeRecord> {
    let tasks = mgr.tasks.read().await;
    tasks.iter().find(|t| t.gid == gid)?.bt_resume.clone()
}

async fn resume_after_a_restart(mgr: &TaskManager, gid: &str) {
    mgr.unpause(gid).await.unwrap();
    mgr.restore_saved_torrent_files().await;
}

async fn settled_progress(mgr: &TaskManager, gid: &str, expected: u64) {
    restored_stats(mgr, gid, &format!("{expected} bytes"), |stats| {
        stats.downloaded_bytes == expected
    })
    .await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let (te, tid) = mgr.torrent_target(gid).await.unwrap();
    let stats = te.get_torrent_stats(tid).unwrap();
    assert_eq!(stats.downloaded_bytes, expected);
    assert!(!stats.is_finished);
}

#[tokio::test]
async fn an_unfinished_torrent_skips_the_check_only_after_a_clean_quit() {
    const HAVE: u64 = 3 * STAMPED_PIECE as u64;
    let dir = tempfile::TempDir::new().unwrap();
    let mgr = make_test_manager_with_engine_in(&dir).await;
    let (gid, pack) = add_unfinished_torrent(&mgr, dir.path()).await;
    settled_progress(&mgr, &gid, HAVE).await;
    mgr.update_progress().await;
    assert_eq!(task_record(&mgr, &gid).await, None);
    mgr.shutdown().await;
    let record = task_record(&mgr, &gid).await;
    assert!(record.is_some());
    assert_eq!(mgr.saved_rev.load(Ordering::Relaxed), mgr.tasks.rev());

    let a = pack.join("a.bin");
    let date = std::fs::metadata(&a).unwrap().modified().unwrap();
    let mut bytes = std::fs::read(&a).unwrap();
    bytes[..STAMPED_PIECE].fill(0);
    std::fs::write(&a, &bytes).unwrap();
    set_modified(&a, date);

    let mgr = make_test_manager_with_engine_in(&dir).await;
    mgr.shutdown().await;
    let mgr = make_test_manager_with_engine_in(&dir).await;
    assert_eq!(
        task_record(&mgr, &gid).await,
        record,
        "a paused torrent keeps its record"
    );
    resume_after_a_restart(&mgr, &gid).await;
    assert_eq!(task_record(&mgr, &gid).await, None);
    settled_progress(&mgr, &gid, HAVE).await;
    mgr.save_session().await.unwrap();
    drop(mgr);

    let mgr = make_test_manager_with_engine_in(&dir).await;
    resume_after_a_restart(&mgr, &gid).await;
    settled_progress(&mgr, &gid, HAVE - STAMPED_PIECE as u64).await;
    mgr.shutdown().await;
}

#[tokio::test]
async fn restoring_uses_the_stamps_up_and_the_tick_records_new_ones() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, _pack) = add_complete_torrent(&mgr, dir.path()).await;
    let stored = tick_until_stamped(&mgr, &gid).await;

    forget_torrent_like_a_restart(&mgr, &gid).await;
    mgr.restore_saved_torrent_files().await;
    assert!(task_stamps(&mgr, &gid).await.is_empty());
    assert!(!mgr.stamp_attempts.lock().contains(&gid));
    restored_stats(&mgr, &gid, "the restored torrent to finish", |stats| {
        stats.is_finished
    })
    .await;
    assert_eq!(tick_until_stamped(&mgr, &gid).await, stored);
}

#[tokio::test]
async fn a_healthy_shutdown_leaves_no_flush_mark() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, _pack) = add_complete_torrent(&mgr, dir.path()).await;
    let stamps = tick_until_stamped(&mgr, &gid).await;

    mgr.shutdown().await;

    assert!(mgr.torrent_ids.read().await.contains_key(&gid));
    assert_eq!(mgr.saved_rev.load(Ordering::Relaxed), mgr.tasks.rev());
    {
        let tasks = mgr.tasks.read().await;
        let task = tasks.iter().find(|t| t.gid == gid).unwrap();
        assert_eq!(task.bt_flush_failed_boot, None);
        assert_eq!(task.bt_file_stamps, stamps);
    }
    let saved = SessionManager::new(dir.path()).load();
    let saved = saved.iter().find(|t| t.gid == gid).unwrap();
    assert_eq!(saved.bt_flush_failed_boot, None);
    assert_eq!(saved.bt_file_stamps, stamps);
}

#[tokio::test]
async fn a_paused_torrent_is_still_in_the_engine_when_it_shuts_down() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, _pack) = add_complete_torrent(&mgr, dir.path()).await;
    restored_stats(&mgr, &gid, "the torrent to finish", |stats| {
        stats.is_finished
    })
    .await;
    mgr.pause(&gid).await.unwrap();

    let (te, tid) = mgr.torrent_target(&gid).await.unwrap();
    assert!(te.get_torrent_stats(tid).is_some());
    mgr.shutdown().await;
    assert_eq!(mgr.torrent_ids.read().await.get(&gid), Some(&tid));
}

#[tokio::test]
async fn stopped_torrents_are_saved_once_more_only_when_they_bring_news() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let mut failed = make_torrent_task("failed", TaskStatus::Paused);
    failed.bt_file_stamps = vec![TaskFileStamp::default()];
    let mut other = make_torrent_task("other", TaskStatus::Complete);
    other.bt_files_initialized = true;
    let untouched = make_torrent_task("untouched", TaskStatus::Active);
    mgr.tasks.write().await.extend([failed, other, untouched]);
    let ids = HashMap::from(
        [("failed", 5), ("other", 6), ("untouched", 8)].map(|(gid, id)| (gid.to_string(), id)),
    );
    let record = risuko_bt::ResumeRecord {
        pieces: vec![0x80],
        disk_state: [7; 32],
    };
    let stopped = |flush_failed: &[usize], recorded: &[usize]| torrent::StoppedTorrents {
        flush_failed: flush_failed.to_vec(),
        resume: recorded.iter().map(|id| (*id, record.clone())).collect(),
        owned_files: Vec::new(),
    };
    mgr.save_session().await.unwrap();
    let rev = mgr.tasks.rev();

    mgr.remember_stopped_torrents(stopped(&[7], &[5, 7, 8]), &ids)
        .await;
    assert_eq!(mgr.tasks.rev(), rev);

    mgr.remember_stopped_torrents(stopped(&[5], &[5, 6]), &ids)
        .await;
    assert_ne!(mgr.tasks.rev(), rev);
    assert_eq!(mgr.saved_rev.load(Ordering::Relaxed), mgr.tasks.rev());
    let saved = SessionManager::new(dir.path()).load();
    let task = |gid: &str| saved.iter().find(|t| t.gid == gid).unwrap();
    assert_eq!(
        task("failed").bt_flush_failed_boot.as_deref(),
        Some(crate::engine::boot_id::current().unwrap_or("unknown"))
    );
    assert_eq!(task("failed").known_files(), KnownFiles::Unchecked);
    assert_eq!(task("other").bt_flush_failed_boot, None);
    assert_eq!(
        task("other").known_files(),
        KnownFiles::Resumed(record.clone())
    );

    let rev = mgr.tasks.rev();
    mgr.remember_stopped_torrents(stopped(&[5], &[]), &ids)
        .await;
    assert_eq!(mgr.tasks.rev(), rev);
}

#[tokio::test]
async fn a_flush_mark_is_saved_at_once_only_when_it_is_new() {
    let dir = tempfile::TempDir::new().unwrap();
    let mgr = make_test_manager_in(&dir, vec![make_torrent_task("t", TaskStatus::Active)]);
    mgr.save_session().await.unwrap();

    let rev = mgr.saved_rev.load(Ordering::Relaxed);
    let marked = remember_failed_flush(&mut mgr.tasks.write().await[0], false, Some("boot-a"));
    mgr.save_new_flush_marks(marked).await;
    assert_ne!(mgr.tasks.rev(), rev);
    assert_eq!(mgr.saved_rev.load(Ordering::Relaxed), rev);

    let marked = remember_failed_flush(&mut mgr.tasks.write().await[0], true, Some("boot-a"));
    mgr.save_new_flush_marks(marked).await;
    assert_eq!(mgr.saved_rev.load(Ordering::Relaxed), mgr.tasks.rev());
    let saved = SessionManager::new(dir.path()).load();
    assert_eq!(saved[0].bt_flush_failed_boot.as_deref(), Some("boot-a"));

    let rev = mgr.saved_rev.load(Ordering::Relaxed);
    let marked = remember_failed_flush(&mut mgr.tasks.write().await[0], true, Some("boot-b"));
    mgr.save_new_flush_marks(marked).await;
    assert_ne!(mgr.tasks.rev(), rev);
    assert_eq!(mgr.saved_rev.load(Ordering::Relaxed), rev);
}

#[tokio::test]
async fn a_progress_update_without_a_new_flush_mark_does_not_save() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, _pack) = add_complete_torrent(&mgr, dir.path()).await;
    tick_until_stamped(&mgr, &gid).await;
    mgr.save_session().await.unwrap();
    let rev = mgr.saved_rev.load(Ordering::Relaxed);

    mgr.update_progress().await;

    assert_ne!(mgr.tasks.rev(), rev);
    assert_eq!(mgr.saved_rev.load(Ordering::Relaxed), rev);
}

async fn set_flush_mark(mgr: &TaskManager, gid: &str, mark: Option<&str>) {
    mgr.tasks
        .write()
        .await
        .iter_mut()
        .find(|t| t.gid == gid)
        .unwrap()
        .bt_flush_failed_boot = mark.map(str::to_string);
}

#[tokio::test]
async fn a_finished_torrent_marked_by_a_failed_flush_records_no_stamps() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, _pack) = add_complete_torrent(&mgr, dir.path()).await;
    set_flush_mark(&mgr, &gid, Some("boot-a")).await;
    restored_stats(&mgr, &gid, "the torrent to finish", |stats| {
        stats.is_finished
    })
    .await;
    for _ in 0..10 {
        mgr.update_progress().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert!(task_stamps(&mgr, &gid).await.is_empty());
    assert!(!mgr.stamp_attempts.lock().contains(&gid));

    mgr.stamp_attempts.lock().insert(gid.clone());
    mgr.record_file_stamps(vec![gid.clone()]).await;
    tokio::time::sleep(std::time::Duration::from_millis(500)).await;
    assert!(task_stamps(&mgr, &gid).await.is_empty());

    set_flush_mark(&mgr, &gid, None).await;
    mgr.stamp_attempts.lock().clear();
    assert!(!tick_until_stamped(&mgr, &gid).await.is_empty());
}

#[tokio::test]
async fn begin_check_holds_paths_for_seed_in_place_and_rechecks_duplicate_owner() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, _) = seed_in_place(&mgr, dir.path(), &[5u8; STAMPED_PIECE]).await;
    mgr.pause(&gid).await.unwrap();
    forget_torrent_like_a_restart(&mgr, &gid).await;

    let held = mgr.torrent_adds.clone().lock_owned().await;
    let mut check = std::pin::pin!(mgr.begin_check(&gid));
    assert!(futures_util::poll!(&mut check).is_pending());
    drop(held);
    let started = check.await.unwrap();
    assert!(started.is_some());
}
