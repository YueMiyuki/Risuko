use super::*;
use crate::engine::manager::test_support::*;

#[test]
fn refresh_torrent_file_progress_updates_in_place() {
    let details = vec![
        torrent::TorrentFileInfo {
            index: 0,
            torrent_index: 0,
            path: "a".into(),
            length: 10,
        },
        torrent::TorrentFileInfo {
            index: 1,
            torrent_index: 1,
            path: "b".into(),
            length: 20,
        },
    ];
    let mut files = Vec::new();
    let sel: std::collections::HashSet<usize> = [1].into();
    sync_torrent_files(&mut files, &details, &[1, 2], "/d", Some(&sel));
    let (total, done) = refresh_torrent_file_progress(&mut files, &details, &[5, 7]);
    assert_eq!((total, done), (20, 7));
    assert_eq!(files[0].completed_length, "5");
    assert_eq!(files[1].selected, "true");
    assert_eq!(files[0].selected, "false");
}

#[test]
fn peer_percent_from_bitfield() {
    let snap = torrent::PeerSnapshot {
        addr: "1.2.3.4:6881".parse().unwrap(),
        bitfield: std::sync::Arc::from([0xFFu8, 0xF0].as_slice()),
        am_choking: false,
        am_interested: false,
        peer_choking: false,
        peer_interested: false,
        seeder: false,
        peer_id: Some(*b"-RS0001-0123456789ab"),
        client: Some("risuko-bt".into()),
        downloaded: 100,
        uploaded: 50,
        dl_speed: 10,
        up_speed: 5,
        incoming: false,
        snubbed: false,
        progress: 0.92,
        optimistic_unchoke: false,
    };
    let peers = [snap];
    let mut target = Vec::new();

    sync_peer_infos(&mut target, &peers, 13);
    assert_eq!(target[0].percent, 92);
    assert_eq!(target[0].ip, "1.2.3.4");
    assert_eq!(target[0].port, "6881");
    assert_eq!(target[0].peer_client_name, "risuko-bt");
    assert_eq!(target[0].peer_id, "%2DRS0001%2D0123456789ab");
    assert_eq!(target[0].downloaded, 100);
    assert_eq!(target[0].uploaded, 50);
    assert_eq!(target[0].download_speed, 10);
    assert_eq!(target[0].upload_speed, 5);
    assert!(!target[0].incoming);
    let json = serde_json::to_value(&target[0]).unwrap();
    assert_eq!(json["peerClientName"], "risuko-bt");
    assert_eq!(json["downloadSpeed"], 10);
    assert_eq!(json["incoming"], false);

    sync_peer_infos(&mut target, &peers, 0);
    assert_eq!(target[0].percent, 0);

    let padded = torrent::PeerSnapshot {
        addr: "1.2.3.4:6881".parse().unwrap(),
        bitfield: std::sync::Arc::from([0xFFu8, 0x07].as_slice()),
        am_choking: false,
        am_interested: false,
        peer_choking: false,
        peer_interested: false,
        seeder: false,
        peer_id: None,
        client: None,
        downloaded: 0,
        uploaded: 0,
        dl_speed: 0,
        up_speed: 0,
        incoming: true,
        snubbed: false,
        progress: 0.0,
        optimistic_unchoke: false,
    };
    sync_peer_infos(&mut target, &[padded], 13);
    assert_eq!(target[0].percent, 61);
}

#[test]
fn upload_total_adds_the_saved_total_and_carries_it_over_counter_restarts() {
    let (mut base, mut last) = (900, 0);
    assert_eq!(upload_total(&mut base, &mut last, 0), 900);
    assert_eq!(upload_total(&mut base, &mut last, 150), 1050);
    assert_eq!(upload_total(&mut base, &mut last, 20), 1070);
    assert_eq!(upload_total(&mut base, &mut last, 60), 1110);
}

#[test]
fn a_torrent_added_again_under_a_new_id_keeps_its_upload_total() {
    let mut task = make_torrent_task("t", TaskStatus::Active);
    task.upload_length = 900;
    let mgr = make_test_manager(Vec::new());
    task.upload_length = mgr.torrent_upload_total(&task, 1, 150);
    assert_eq!(task.upload_length, 1050);
    task.upload_length = mgr.torrent_upload_total(&task, 2, 700);
    assert_eq!(task.upload_length, 1750);
    task.upload_length = mgr.torrent_upload_total(&task, 2, 760);
    assert_eq!(task.upload_length, 1810);
}

#[tokio::test]
async fn a_restored_torrent_reports_its_saved_upload_total() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, _pack) = add_complete_torrent(&mgr, dir.path()).await;
    mgr.tasks
        .write()
        .await
        .iter_mut()
        .find(|t| t.gid == gid)
        .unwrap()
        .upload_length = 900;
    let (te, tid) = mgr.torrent_target(&gid).await.unwrap();
    assert_eq!(te.get_torrent_stats(tid).unwrap().uploaded_bytes, 0);

    mgr.update_progress().await;

    let tasks = mgr.tasks.read().await;
    let task = tasks.iter().find(|t| t.gid == gid).unwrap();
    assert!(task.upload_length >= 900);
}

#[tokio::test]
async fn a_torrent_cannot_overwrite_a_file_of_another_one() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let data = vec![1u8; 40_000];
    let (_, path) = add_finished_file(&mgr, dir.path(), &data).await;
    for newer in [vec![1u8; 20_000], vec![2u8; 40_000]] {
        let torrent = torrent_of(&[("setup.bin", &newer)], "second");
        let error = mgr.add_torrent_task(torrent, Map::new()).await.unwrap_err();
        assert!(error.contains(PATH_CONFLICT), "{error}");
        assert!(error.contains(&path.display().to_string()), "{error}");
    }
    assert_eq!(mgr.tasks.read().await.len(), 1);
    assert_eq!(std::fs::read(&path).unwrap(), data);

    let same = torrent_of(&[("setup.bin", &data)], "third");
    mgr.add_torrent_task(same, Map::new()).await.unwrap();
    let elsewhere = dir.path().join("elsewhere");
    let options = task_options(&[("dir", Value::from(elsewhere.to_string_lossy()))]);
    let other = torrent_of(&[("setup.bin", &[2u8; 40_000])], "second");
    mgr.add_torrent_task(other, options).await.unwrap();
    assert_eq!(mgr.tasks.read().await.len(), 3);
}

#[tokio::test]
async fn a_finished_torrent_that_is_not_loaded_keeps_its_file() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let data = vec![1u8; 40_000];
    let (gid, path) = add_finished_file(&mgr, dir.path(), &data).await;
    forget_torrent_like_a_restart(&mgr, &gid).await;
    mgr.tasks.write().await[0].status = TaskStatus::Complete;
    let other = || torrent_of(&[("setup.bin", &[2u8; 40_000])], "second");
    let error = mgr.add_torrent_task(other(), Map::new()).await.unwrap_err();
    assert!(error.contains(PATH_CONFLICT), "{error}");
    assert_eq!(std::fs::read(&path).unwrap(), data);

    std::fs::remove_file(&path).unwrap();
    mgr.add_torrent_task(other(), Map::new()).await.unwrap();
}

async fn magnet_error(mgr: &TaskManager, gid: &str) -> (Option<String>, Option<String>) {
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while mgr.pending_magnets.read().await.contains_key(gid) {
        assert!(std::time::Instant::now() < deadline, "still resolving");
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    let tasks = mgr.tasks.read().await;
    let task = tasks.iter().find(|t| t.gid == gid).unwrap();
    (task.error_code.clone(), task.error_message.clone())
}

#[tokio::test]
async fn a_magnet_cannot_overwrite_a_file_of_another_torrent() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let data = vec![1u8; 40_000];
    let (_, path) = add_finished_file(&mgr, dir.path(), &data).await;
    let torrent = torrent_of(&[("setup.bin", &[2u8; 40_000])], "second");
    let gid = add_saved_magnet(&mgr, dir.path(), &torrent).await;
    let (code, message) = magnet_error(&mgr, &gid).await;
    assert_eq!(code.as_deref(), Some("504"));
    assert!(message.unwrap().contains(PATH_CONFLICT));
    assert_eq!(std::fs::read(&path).unwrap(), data);

    for task in mgr.tasks.write().await.iter_mut().filter(|t| t.gid == gid) {
        task.bt_files_initialized = true;
        task.status = TaskStatus::Removed;
    }
    mgr.restart_task(&gid).await.unwrap();
    assert_eq!(magnet_error(&mgr, &gid).await.0.as_deref(), Some("504"));
    assert_eq!(std::fs::read(&path).unwrap(), data);
}

#[tokio::test]
async fn a_magnet_waits_for_a_torrent_that_is_still_being_added() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let adding = mgr.torrent_adds.clone().lock_owned().await;
    let torrent = torrent_of(&[("setup.bin", &[2u8; 40_000])], "second");
    let gid = add_saved_magnet(&mgr, dir.path(), &torrent).await;
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    let mut first = make_torrent_task("first", TaskStatus::Active);
    first.info_hash = Some("ab".repeat(20));
    first.files = vec![DownloadFile {
        index: "1".into(),
        path: format!("{}/downloads/setup.bin", dir.path().display()),
        length: "10".into(),
        completed_length: "0".into(),
        selected: "true".into(),
        uris: Vec::new(),
    }];
    mgr.tasks.write().await.push(first);
    drop(adding);
    assert_eq!(magnet_error(&mgr, &gid).await.0.as_deref(), Some("504"));
}

#[tokio::test]
async fn a_torrent_holds_up_the_next_ones_until_it_is_added() {
    let mgr = make_test_manager(Vec::new());
    let mut paths = mgr.new_torrent_paths("first");
    assert!(mgr.torrent_adds.try_lock().is_ok());
    paths.hold().await;
    assert!(mgr.torrent_adds.try_lock().is_err());
    drop(paths);
    assert!(mgr.torrent_adds.try_lock().is_ok());
}

#[tokio::test]
async fn selecting_a_file_of_another_torrent_is_refused() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let pack = dir.path().join("downloads").join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    let theirs = vec![1u8; STAMPED_PIECE];
    std::fs::write(pack.join("b.bin"), &theirs).unwrap();
    mgr.add_torrent_task(torrent_of(&[("pack/b.bin", &theirs)], "first"), Map::new())
        .await
        .unwrap();
    let ours = vec![2u8; STAMPED_PIECE];
    let both = [("pack/a.bin", &ours[..]), ("pack/b.bin", &ours[..])];
    let options = task_options(&[("select-file", Value::from("1"))]);
    let gid = mgr
        .add_torrent_task(torrent_of(&both, "second"), options)
        .await
        .unwrap();
    let selection = |value: &str| task_options(&[("select-file", Value::from(value))]);
    for all in ["1,2", ""] {
        let error = mgr.change_option(&gid, selection(all)).await.unwrap_err();
        assert!(error.contains(PATH_CONFLICT), "{error}");
    }
    {
        let tasks = mgr.tasks.read().await;
        let task = tasks.iter().find(|t| t.gid == gid).unwrap();
        assert_eq!(task.options.get("select-file"), Some(&Value::from("1")));
    }
    mgr.change_option(&gid, selection("1")).await.unwrap();
    assert_eq!(std::fs::read(pack.join("b.bin")).unwrap(), theirs);
}

#[tokio::test]
async fn an_edit_checks_and_applies_a_new_file_selection() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let pack = dir.path().join("downloads").join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    let theirs = vec![1u8; STAMPED_PIECE];
    std::fs::write(pack.join("b.bin"), &theirs).unwrap();
    mgr.add_torrent_task(torrent_of(&[("pack/b.bin", &theirs)], "first"), Map::new())
        .await
        .unwrap();
    let ours = vec![2u8; STAMPED_PIECE];
    let files = ["pack/a.bin", "pack/b.bin", "pack/c.bin"].map(|path| (path, &ours[..]));
    let options = task_options(&[("select-file", Value::from("1"))]);
    let gid = mgr
        .add_torrent_task(torrent_of(&files, "second"), options)
        .await
        .unwrap();
    let edited = |selection: &str| TaskPatch {
        options: Some(task_options(&[
            ("select-file", Value::from(selection)),
            ("max-upload-limit", Value::from("7K")),
        ])),
        ..Default::default()
    };

    let error = mgr.update_task(&gid, edited("1,2")).await.unwrap_err();
    assert!(error.contains(PATH_CONFLICT), "{error}");
    let task = task_of(&mgr, &gid).await;
    assert_eq!(task.options["select-file"], "1");
    assert!(!task.options.contains_key("max-upload-limit"));

    mgr.update_task(&gid, edited("1,3")).await.unwrap();
    let task = task_of(&mgr, &gid).await;
    assert_eq!(task.options["select-file"], "1,3");
    assert_eq!(task.options["max-upload-limit"], "7K");
    let selected = Vec::from_iter(task.files.iter().map(|file| file.selected.as_str()));
    assert_eq!(selected, ["true", "false", "true"]);
    wait_for("the new file", async || pack.join("c.bin").exists()).await;
    assert_eq!(std::fs::read(pack.join("b.bin")).unwrap(), theirs);
}

#[tokio::test]
async fn a_file_chosen_before_the_details_are_known_is_checked_at_the_start() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let downloads = dir.path().join("downloads");
    let pack = downloads.join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    let theirs = vec![1u8; STAMPED_PIECE];
    std::fs::write(pack.join("b.bin"), &theirs).unwrap();
    mgr.add_torrent_task(torrent_of(&[("pack/b.bin", &theirs)], "first"), Map::new())
        .await
        .unwrap();
    let ours = vec![2u8; STAMPED_PIECE];
    let files = ["pack/a.bin", "pack/b.bin"].map(|path| (path, &ours[..]));
    let torrent = torrent_of(&files, "second");
    let hash = risuko_bt::parse_torrent(&torrent).unwrap().info_hash;
    let hash = hash.to_hex();
    let mut magnet = saved_torrent_task("magnet", TaskStatus::Paused, &hash);
    magnet.uris = vec![format!("magnet:?xt=urn:btih:{hash}")];
    magnet.bt_files_initialized = true;
    magnet.options = task_options(&[
        ("dir", Value::from(downloads.to_string_lossy())),
        ("bt-load-saved-metadata", Value::Bool(true)),
        ("select-file", Value::from("1")),
    ]);
    mgr.tasks.write().await.push(magnet);

    let both = task_options(&[("select-file", Value::from("1,2"))]);
    mgr.change_option("magnet", both).await.unwrap();
    std::fs::write(downloads.join(format!("{hash}.torrent")), &torrent).unwrap();
    mgr.unpause("magnet").await.unwrap();

    let (code, _) = magnet_error(&mgr, "magnet").await;
    assert_eq!(code.as_deref(), Some("504"));
    assert_eq!(std::fs::read(pack.join("b.bin")).unwrap(), theirs);
}

#[tokio::test]
async fn a_new_torrent_has_its_name_and_files_before_the_first_update() {
    for paused in [true, false] {
        let (mgr, dir) = make_test_manager_with_engine().await;
        let options = task_options(&[("pause", Value::Bool(paused))]);
        let gid = mgr
            .add_torrent_task(torrent_file_bytes("named", false), options)
            .await
            .unwrap();
        let tasks = mgr.tasks.read().await;
        let task = tasks.iter().find(|t| t.gid == gid).unwrap();
        assert_eq!(task.status == TaskStatus::Paused, paused);
        assert_eq!(task.bt_name.as_deref(), Some("named"));
        assert_eq!((task.total_length, task.completed_length), (1024, 0));
        assert_eq!((task.piece_length, task.num_pieces), (1024, 1));
        assert_eq!(task.bt_announce_list, [["http://own.example/announce"]]);
        assert_eq!(task.files.len(), 1);
        let expected = dir.path().join("downloads").join("named");
        assert_eq!(Path::new(&task.files[0].path), expected);
        assert!(!task.has_initialized_bt_files());
    }
}

#[tokio::test]
async fn a_resolved_magnet_has_its_files_before_the_first_update() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let torrent = torrent_of(&[("setup.bin", &[2u8; 40_000])], "magnet");
    let gid = add_saved_magnet(&mgr, dir.path(), &torrent).await;
    assert_eq!(magnet_error(&mgr, &gid).await, (None, None));
    let tasks = mgr.tasks.read().await;
    let task = tasks.iter().find(|t| t.gid == gid).unwrap();
    assert_eq!(task.total_length, 40_000);
    let expected = dir.path().join("downloads").join("setup.bin");
    assert_eq!(Path::new(&task.files[0].path), expected);
}

#[tokio::test]
async fn a_torrent_added_paused_keeps_its_files_across_a_restart() {
    let dir = tempfile::TempDir::new().unwrap();
    let mgr = make_test_manager_with_engine_in(&dir).await;
    let files = [
        ("pack/a.bin", &[1u8; 40_000][..]),
        ("pack/b.bin", &[2u8; 30_000][..]),
    ];
    let options = task_options(&[
        ("pause", Value::Bool(true)),
        ("select-file", Value::from("2")),
    ]);
    let gid = mgr
        .add_torrent_task(torrent_of(&files, "paused"), options)
        .await
        .unwrap();
    mgr.save_session().await.unwrap();
    mgr.shutdown().await;
    drop(mgr);

    let mgr = make_test_manager_with_engine_in(&dir).await;
    assert!(mgr.torrent_ids.read().await.is_empty());
    let tasks = mgr.tasks.read().await;
    let task = tasks.iter().find(|t| t.gid == gid).unwrap();
    assert_eq!(task.status, TaskStatus::Paused);
    let selected: Vec<_> = task.files.iter().map(|f| f.selected.as_str()).collect();
    assert_eq!(selected, ["false", "true"]);
    assert_eq!(task.total_length, 30_000);
    let pack = dir.path().join("downloads").join("pack");
    assert_eq!(Path::new(&task.files[1].path), pack.join("b.bin"));
    let status = task.to_rpc_status(&[]);
    assert_eq!(status["bittorrent"]["info"]["name"], "pack");
}

#[tokio::test]
async fn seeding_in_place_ignores_routing_rules() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    mgr.options.write().await.global.insert(
        "task-routing-rules".into(),
        serde_json::json!([{
            "id": "all",
            "label": "Everything",
            "pattern": "*",
            "dir": dir.path().join("routed").to_string_lossy(),
        }]),
    );
    let source = dir.path().join("source");
    let mut seed = TaskManager::seed_in_place_options(&source.to_string_lossy());
    seed.insert("pause".into(), Value::Bool(true));
    let mut routed = Map::new();
    routed.insert("pause".into(), Value::Bool(true));
    let seed_gid = mgr
        .add_torrent_task(torrent_file_bytes("seeded", false), seed)
        .await
        .unwrap();
    let routed_gid = mgr
        .add_torrent_task(torrent_file_bytes("routed", false), routed)
        .await
        .unwrap();
    let tasks = mgr.tasks.read().await;
    let find = |gid: &str| tasks.iter().find(|t| t.gid == gid).unwrap();
    assert_eq!(find(&seed_gid).dir, source.to_string_lossy());
    assert_eq!(find(&seed_gid).tag, None);
    assert_eq!(
        find(&seed_gid).options.get("keep-seeding"),
        Some(&Value::Bool(true))
    );
    assert_eq!(
        find(&seed_gid)
            .options
            .get("risuko-completion-script-enabled"),
        Some(&Value::Bool(false))
    );
    assert_eq!(find(&routed_gid).tag.as_deref(), Some("Everything"));
    let routed_dir = dir.path().join("routed").to_string_lossy().into_owned();
    assert_eq!(find(&routed_gid).dir, routed_dir);
    assert_eq!(
        find(&routed_gid).options.get("dir"),
        Some(&Value::String(routed_dir))
    );
}

#[tokio::test]
async fn seeding_in_place_starts_seeding_without_a_completion_event() {
    use risuko_bt::create::{create_torrent, CreateOptions};
    let (mgr, dir) = make_test_manager_with_engine().await;
    let mut events = mgr.events.subscribe();
    let source = dir.path().join("source");
    std::fs::create_dir_all(&source).unwrap();
    let mut gids = Vec::new();
    for (name, seed) in [("seeded.bin", true), ("fetched.bin", false)] {
        std::fs::write(source.join(name), name.repeat(5000)).unwrap();
        let created = create_torrent(
            &source.join(name),
            &CreateOptions::default(),
            |_, _| {},
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap();
        let dir = source.to_string_lossy();
        gids.push(if seed {
            mgr.seed_created_torrent(created.bytes, &dir, created.stamps)
                .await
                .unwrap()
        } else {
            let mut options = TaskManager::seed_in_place_options(&dir);
            options.remove(SEED_IN_PLACE_KEY);
            mgr.add_torrent_task(created.bytes, options).await.unwrap()
        });
    }

    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
    while mgr.tasks.read().await.iter().any(|t| !t.seeder) {
        assert!(std::time::Instant::now() < deadline, "tasks never seeded");
        mgr.update_progress().await;
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }

    let mut completed = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let EngineEvent::BtDownloadComplete { gid, .. }
        | EngineEvent::DownloadComplete { gid, .. } = event
        {
            completed.push(gid);
        }
    }
    assert_eq!(completed, [gids[1].clone()]);

    for gid in &gids {
        let mut stop = Map::new();
        stop.insert("seed-time".into(), serde_json::json!(0));
        mgr.change_option(gid, stop).await.unwrap();
    }
    let mut stopped = Vec::new();
    while let Ok(event) = events.try_recv() {
        if let EngineEvent::DownloadComplete { gid, seeded } = event {
            stopped.push((gid, seeded));
        }
    }
    assert_eq!(stopped, [(gids[1].clone(), true)]);
    mgr.update_progress().await;
    assert!(mgr
        .tasks
        .read()
        .await
        .iter()
        .all(|t| t.status == TaskStatus::Complete && !t.seeder));
}

#[tokio::test]
async fn a_second_task_of_a_loaded_torrent_is_refused() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, _) = add_finished_file(&mgr, dir.path(), &[1u8; 40_000]).await;
    let mut copy = task_of(&mgr, &gid).await;
    copy.gid = "copy".into();
    mgr.tasks.write().await.push(copy);

    mgr.update_progress().await;

    let copy = task_of(&mgr, "copy").await;
    assert_eq!(copy.status, TaskStatus::Error);
    assert!(copy.error_message.unwrap().contains("already registered"));
    let torrent_ids = mgr.torrent_ids.read().await.clone();
    assert_eq!(Vec::from_iter(torrent_ids.keys()), [&gid]);
    assert!(
        restored_stats(&mgr, &gid, "the first one", |_| true)
            .await
            .is_finished
    );
}

#[tokio::test]
async fn a_torrent_paused_while_it_starts_stays_loaded() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let (gid, _) = add_finished_file(&mgr, dir.path(), &[1u8; 40_000]).await;
    let (engine, id) = mgr.torrent_target(&gid).await.unwrap();
    mgr.torrent_ids.write().await.remove(&gid);
    mgr.tasks.write().await[0].status = TaskStatus::Paused;

    mgr.attach_torrent(&gid, &engine, id).await;

    assert_eq!(mgr.torrent_ids.read().await.get(&gid), Some(&id));
    assert!(engine.get_torrent_stats(id).is_some());
    assert!(!keeps_a_peer(&mgr, &gid).await);
}

#[tokio::test]
async fn remember_torrent_id_keeps_other_mappings_without_engine() {
    let mut t1 = DownloadTask::new_torrent("g1".into(), "/dl".into(), None, Map::new());
    t1.status = TaskStatus::Active;
    let mut t2 = DownloadTask::new_torrent("g2".into(), "/dl".into(), None, Map::new());
    t2.status = TaskStatus::Active;
    let mgr = make_test_manager(vec![t1, t2]);

    mgr.remember_torrent_id("g1", 1).await;
    mgr.remember_torrent_id("g2", 2).await;

    let ids = mgr.torrent_ids.read().await;
    assert_eq!(ids.get("g1"), Some(&1));
    assert_eq!(ids.get("g2"), Some(&2));
    drop(ids);
    let tasks = mgr.tasks.read().await;
    assert!(tasks.iter().all(|t| t.status == TaskStatus::Active));
}

#[test]
fn saved_torrent_path_rejects_non_hex_hashes() {
    let mgr = make_test_manager(vec![]);
    assert!(mgr.saved_torrent_path("").is_none());
    assert!(mgr.saved_torrent_path("../evil").is_none());
    let p = mgr.saved_torrent_path("ABCDEF0123").unwrap();
    assert!(p.ends_with("torrents/abcdef0123.torrent"));
}

#[tokio::test]
async fn saved_torrent_files_are_written_atomically() {
    let dir = tempfile::TempDir::new().unwrap();
    let mgr = make_test_manager_in(&dir, vec![]);
    let info_hash = "0123456789abcdef0123456789abcdef01234567";
    let data = b"d4:infod4:name4:testee".to_vec();

    mgr.persist_torrent_file(info_hash, &data).await;

    let path = mgr.saved_torrent_path(info_hash).unwrap();
    assert_eq!(std::fs::read(&path).unwrap(), data);
    let entries: Vec<_> = std::fs::read_dir(path.parent().unwrap())
        .unwrap()
        .flatten()
        .map(|e| e.path())
        .collect();
    assert_eq!(entries, vec![path]);
}

#[tokio::test]
async fn untrusted_rpc_torrent_restore_only_allows_existing_files_after_initialization() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let pack = dir.path().join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    let victim = pack.join("a.bin");
    let payload = vec![0x55u8; STAMPED_PIECE * 2];
    std::fs::write(&victim, &payload).unwrap();
    let created = risuko_bt::create::create_torrent(
        &victim,
        &risuko_bt::create::CreateOptions {
            version: risuko_bt::core::MetaVersion::V1,
            piece_length: Some(STAMPED_PIECE as u32),
            ..Default::default()
        },
        |_, _| {},
        &std::sync::atomic::AtomicBool::new(false),
    )
    .unwrap();
    let info_hash = created.info_hash_v1.unwrap().to_hex();

    let mut opts = Map::new();
    opts.insert(
        "dir".into(),
        Value::String(pack.to_string_lossy().into_owned()),
    );
    opts.insert("risuko-rpc-untrusted".into(), Value::Bool(true));
    let mut never_started = DownloadTask::new_torrent(
        "rpc-new".into(),
        pack.to_string_lossy().into_owned(),
        None,
        opts.clone(),
    );
    never_started.status = TaskStatus::Active;
    never_started.info_hash = Some(info_hash.clone());
    mgr.persist_torrent_file(&info_hash, &created.bytes).await;
    mgr.tasks.write().await.push(never_started);

    mgr.restore_saved_torrent_files().await;
    let stats = restored_stats(
        &mgr,
        "rpc-new",
        "AlreadyExists error on uninitialized restore",
        |s| s.error.is_some(),
    )
    .await;
    assert!(stats.error.is_some(), "expected AlreadyExists error");

    forget_torrent_like_a_restart(&mgr, "rpc-new").await;
    {
        let mut tasks = mgr.tasks.write().await;
        let t = tasks.iter_mut().find(|t| t.gid == "rpc-new").unwrap();
        t.status = TaskStatus::Active;
        t.error_code = None;
        t.error_message = None;
        t.bt_files_initialized = true;
    }
    mgr.restore_saved_torrent_files().await;
    let stats = restored_stats(
        &mgr,
        "rpc-new",
        "boolean flag alone must not authorize unowned files",
        |s| s.error.is_some(),
    )
    .await;
    assert!(stats.error.is_some(), "expected AlreadyExists error");

    forget_torrent_like_a_restart(&mgr, "rpc-new").await;
    {
        let mut tasks = mgr.tasks.write().await;
        let t = tasks.iter_mut().find(|t| t.gid == "rpc-new").unwrap();
        t.status = TaskStatus::Active;
        t.error_code = None;
        t.error_message = None;
        t.bt_initialized_files = vec![0];
    }
    mgr.restore_saved_torrent_files().await;
    let stats = restored_stats(&mgr, "rpc-new", "initialized torrent to resume", |s| {
        s.is_finished
    })
    .await;
    assert!(stats.error.is_none());
    assert_eq!(stats.downloaded_bytes, stats.total_bytes);
}

#[tokio::test]
async fn torrent_creation_freezes_bt_create_subfolder_from_global_options() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    mgr.change_global_option(task_options(&[("bt-create-subfolder", Value::Bool(false))]))
        .await;

    let bt_gid = mgr
        .add_torrent_task(torrent_of(&[("a.bin", &[1u8; 64])], "pack"), Map::new())
        .await
        .unwrap();
    let magnet_gid = mgr
        .add_magnet_task(
            &format!("magnet:?xt=urn:btih:{}", "ab".repeat(20)),
            task_options(&[("pause", Value::Bool(true))]),
        )
        .await
        .unwrap();

    mgr.change_global_option(task_options(&[("bt-create-subfolder", Value::Bool(true))]))
        .await;

    for gid in [&bt_gid, &magnet_gid] {
        let task = task_of(&mgr, gid).await;
        assert_eq!(
            task.options.get("bt-create-subfolder"),
            Some(&Value::Bool(false)),
            "{gid}"
        );
    }
}

#[tokio::test]
async fn untrusted_rpc_torrent_select_file_expansion_rejects_preexisting_file_after_restart() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let downloads = dir.path().join("downloads");
    let pack = downloads.join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    let victim = pack.join("b.bin");
    let victim_data = vec![0x99u8; STAMPED_PIECE];
    std::fs::write(&victim, &victim_data).unwrap();

    let data = vec![0x42u8; STAMPED_PIECE];
    let torrent = torrent_of(&[("pack/a.bin", &data), ("pack/b.bin", &data)], "untrusted");
    let options = task_options(&[
        (
            "dir",
            Value::String(downloads.to_string_lossy().into_owned()),
        ),
        ("select-file", Value::String("1".into())),
        ("risuko-rpc-untrusted", Value::Bool(true)),
    ]);
    let gid = mgr.add_torrent_task(torrent, options).await.unwrap();
    restored_stats(&mgr, &gid, "first file prepared", |s| {
        s.file_scan == FileScan::Done && s.owned_files == [0]
    })
    .await;
    mgr.update_progress().await;

    let task = task_of(&mgr, &gid).await;
    assert_eq!(task.bt_initialized_files, vec![0]);
    assert!(task.has_initialized_bt_files());

    forget_torrent_like_a_restart(&mgr, &gid).await;
    mgr.change_option(
        &gid,
        task_options(&[("select-file", Value::String("1,2".into()))]),
    )
    .await
    .unwrap();
    mgr.restore_saved_torrent_files().await;
    let stats = restored_stats(&mgr, &gid, "AlreadyExists on unowned file 2", |s| {
        s.error.is_some()
    })
    .await;
    assert!(stats.error.is_some(), "expected AlreadyExists error");
    assert_eq!(std::fs::read(&victim).unwrap(), victim_data);
    assert_eq!(task_of(&mgr, &gid).await.bt_initialized_files, vec![0]);

    forget_torrent_like_a_restart(&mgr, &gid).await;
    std::fs::remove_file(&victim).unwrap();
    {
        let mut tasks = mgr.tasks.write().await;
        let t = tasks.iter_mut().find(|t| t.gid == gid).unwrap();
        t.status = TaskStatus::Active;
        t.error_code = None;
        t.error_message = None;
    }
    mgr.restore_saved_torrent_files().await;
    let stats = restored_stats(&mgr, &gid, "file 2 created cleanly", |s| {
        s.file_scan == FileScan::Done && s.owned_files == [0, 1]
    })
    .await;
    assert!(stats.error.is_none());
    mgr.update_progress().await;
    assert_eq!(task_of(&mgr, &gid).await.bt_initialized_files, vec![0, 1]);
}

#[test]
fn adopt_earlier_layout_skips_v2_adoption_when_seeding_in_place() {
    use risuko_bt::core::MetaVersion;
    use risuko_bt::create::{create_torrent, CreateOptions};
    let tmp = tempfile::tempdir().unwrap();
    let source = tmp.path().join("source/Pack");
    std::fs::create_dir_all(source.join("Pack")).unwrap();
    std::fs::write(source.join("Pack/a.bin"), b"aaaa").unwrap();
    std::fs::write(source.join("c.bin"), b"cc").unwrap();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let created = create_torrent(
        &source,
        &CreateOptions {
            version: MetaVersion::V2,
            ..Default::default()
        },
        |_, _| {},
        &stop,
    )
    .unwrap();
    let meta = risuko_bt::parse_torrent(&created.bytes).unwrap();

    let downloads = tmp.path().join("downloads");
    let root = downloads.join("Pack");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.bin"), b"aaaa").unwrap();
    std::fs::write(root.join("c.bin"), b"cc").unwrap();

    let opts = TaskManager::seed_in_place_options(&downloads.to_string_lossy());
    assert_eq!(adopt_earlier_layout(&meta, &opts), 0);
    assert!(root.join("a.bin").exists());
    assert!(!root.join("Pack/a.bin").exists());
}

#[tokio::test]
async fn seed_created_torrent_uses_new_torrent_paths_and_rejects_checked_duplicate() {
    use risuko_bt::create::{create_torrent, CreateOptions};
    let (mgr, dir) = make_test_manager_with_engine().await;
    let source = dir.path().join("source");
    let file = source.join("mine.bin");
    std::fs::create_dir_all(&source).unwrap();
    std::fs::write(&file, vec![3u8; STAMPED_PIECE]).unwrap();
    let stop = std::sync::atomic::AtomicBool::new(false);
    let created = create_torrent(&file, &CreateOptions::default(), |_, _| {}, &stop).unwrap();
    let hash = created.info_hash_v1.unwrap().to_hex();

    let mut checking = saved_torrent_task("checking", TaskStatus::Active, &hash);
    checking.bt_recheck = check_from(TaskStatus::Complete);
    mgr.tasks.write().await.push(checking);
    let _guard = mgr.mark_updating("checking").unwrap();

    let err = mgr
        .seed_created_torrent(
            created.bytes.clone(),
            &source.to_string_lossy(),
            created.stamps.clone(),
        )
        .await
        .unwrap_err();
    assert!(err.contains(ALREADY_REGISTERED), "{err}");
    drop(_guard);

    let source_dir = source.to_string_lossy().into_owned();
    let held = mgr.torrent_adds.clone().lock_owned().await;
    let mut seed_fut =
        std::pin::pin!(mgr.seed_created_torrent(created.bytes, &source_dir, created.stamps,));
    assert!(futures_util::poll!(&mut seed_fut).is_pending());
    drop(held);
    let gid = seed_fut.await.unwrap();
    assert!(!gid.is_empty());
}
