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

fn bench_http_task(i: usize) -> DownloadTask {
    let mut options = Map::new();
    options.insert("out".into(), Value::from(format!("package-{i}.tar.gz")));
    let mut task = DownloadTask::new_http(
        format!("{i:016x}"),
        vec![format!(
            "https://downloads.example.com/releases/v{i}/package-{i}.tar.gz"
        )],
        "/home/user/Downloads".into(),
        None,
        options,
    );
    task.status = TaskStatus::Complete;
    task.total_length = 52_428_800;
    task.completed_length = 52_428_800;
    task
}

fn bench_usenet_task(articles: u32) -> DownloadTask {
    const PER_FILE: u32 = 1000;
    let file_count = articles.div_ceil(PER_FILE);
    let names: Vec<String> = (1..=file_count)
        .map(|n| format!("Some.Release.Name.2026.1080p.WEB.H264-GROUP.part{n:03}.rar"))
        .collect();
    let usenet_files: Vec<UsenetTaskFile> = names
        .iter()
        .enumerate()
        .map(|(f, name)| {
            let count = PER_FILE.min(articles - f as u32 * PER_FILE);
            UsenetTaskFile {
                name: name.clone(),
                subject: format!("[{}/{file_count}] - \"{name}\" yEnc (1/{count})", f + 1),
                groups: vec!["alt.binaries.example".into(), "alt.binaries.test".into()],
                segments: (1..=count)
                    .map(|number| UsenetTaskSegment {
                        number,
                        bytes: 739_574,
                        message_id: format!(
                            "<Part{number}of{count}.{:016X}{:08X}@powerpost2000AA.local>",
                            (f as u64 + 1).wrapping_mul(0x9E37_79B9_7F4A_7C15),
                            number.wrapping_mul(0x85EB_CA6B)
                        ),
                    })
                    .collect(),
            }
        })
        .collect();
    let files = usenet_files
        .iter()
        .enumerate()
        .map(|(index, file)| DownloadFile {
            index: (index + 1).to_string(),
            path: format!("/home/user/Downloads/{}", file.name),
            length: (u64::from(PER_FILE) * 739_574).to_string(),
            completed_length: "0".into(),
            selected: "true".into(),
            uris: Vec::new(),
        })
        .collect();
    let mut task = DownloadTask::new_usenet(
        "usenet0000000000".into(),
        "/home/user/Downloads".into(),
        None,
        Some("Some.Release.Name.2026.1080p.WEB.H264-GROUP".into()),
        Map::new(),
        files,
    )
    .with_usenet_data(UsenetTaskData {
        options: UsenetTaskOptions::default(),
        files: usenet_files,
    });
    task.status = TaskStatus::Paused;
    task.usenet_stage = Some("fetching".into());
    task
}

fn bench_torrent_task(file_count: usize) -> DownloadTask {
    let mut task = DownloadTask::new_torrent(
        "torrent000000000".into(),
        "/home/user/Downloads".into(),
        None,
        Map::new(),
    );
    task.status = TaskStatus::Paused;
    task.info_hash = Some("0123456789abcdef0123456789abcdef01234567".into());
    task.bt_name = Some("Some.Large.Collection".into());
    task.bt_announce_list = vec![
        vec!["udp://tracker.example.org:1337/announce".into()],
        vec!["https://tracker.example.net/announce".into()],
    ];
    task.files = (0..file_count)
        .map(|i| DownloadFile {
            index: (i + 1).to_string(),
            path: format!(
                "/home/user/Downloads/Some.Large.Collection/Disc {:02}/{:05} - Track Title Number {i}.flac",
                i / 500 + 1,
                i + 1
            ),
            length: "31457280".into(),
            completed_length: "0".into(),
            selected: "true".into(),
            uris: Vec::new(),
        })
        .collect();
    task
}

#[tokio::test]
#[ignore = "benchmark"]
async fn measure_what_saving_the_session_costs() {
    const SAVES: u32 = 20;
    let http = || (0..1000).map(bench_http_task).collect::<Vec<_>>();
    let cases = [
        ("1000 http", http()),
        ("1000 http + usenet 70k articles", {
            let mut tasks = http();
            tasks.push(bench_usenet_task(70_000));
            tasks
        }),
        ("1000 http + usenet 70k + torrent 10k files", {
            let mut tasks = http();
            tasks.push(bench_usenet_task(70_000));
            tasks.push(bench_torrent_task(10_000));
            tasks
        }),
    ];
    let build = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    for (label, tasks) in cases {
        let dir = tempfile::TempDir::new().unwrap();
        let path = dir.path().join(crate::engine::session::SESSION_FILENAME);
        let mgr = make_test_manager_in(&dir, tasks);
        mgr.tasks.write().await[0].status = TaskStatus::Active;
        mgr.save_session().await.unwrap();

        let mut saves = Vec::new();
        for _ in 0..SAVES {
            mgr.tasks.write().await[0].completed_length += 1;
            let start = std::time::Instant::now();
            mgr.save_session().await.unwrap();
            saves.push(start.elapsed());
        }
        assert_eq!(mgr.saved_rev.load(Ordering::Relaxed), mgr.tasks.rev());

        let (mut held, mut hash, mut write) = (Duration::ZERO, Duration::ZERO, Duration::ZERO);
        for _ in 0..SAVES {
            mgr.tasks.write().await[0].completed_length += 1;
            let tasks = mgr.tasks.read().await;
            let start = std::time::Instant::now();
            let data = SessionManager::encode(&tasks).unwrap();
            drop(tasks);
            held += start.elapsed();
            let start = std::time::Instant::now();
            let mut hasher = std::hash::DefaultHasher::new();
            std::hash::Hash::hash(&data, &mut hasher);
            std::hint::black_box(std::hash::Hasher::finish(&hasher));
            hash += start.elapsed();
            let start = std::time::Instant::now();
            crate::traits::write_file_atomically(&path, &data).unwrap();
            write += start.elapsed();
        }

        let ms = |d: Duration| d.as_secs_f64() * 1000.0;
        let mean = |d: Duration| ms(d) / f64::from(SAVES);
        let total: Duration = saves.iter().sum();
        saves.sort();
        println!(
            "[{build}] {label}: file {} bytes ({:.2} MB); save_session mean {:.2} ms, median {:.2} ms, min {:.2} ms, max {:.2} ms; encode under read lock mean {:.2} ms; hash mean {:.2} ms; atomic write mean {:.2} ms",
            std::fs::metadata(&path).unwrap().len(),
            std::fs::metadata(&path).unwrap().len() as f64 / 1_000_000.0,
            mean(total),
            ms(saves[saves.len() / 2]),
            ms(saves[0]),
            ms(saves[saves.len() - 1]),
            mean(held),
            mean(hash),
            mean(write),
        );
    }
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
fn deduplicate_session_gids_reassigns_duplicates_without_dropping_tasks() {
    let mut tasks = vec![
        make_task("dup", TaskStatus::Paused),
        make_task("keep", TaskStatus::Waiting),
        make_task("dup", TaskStatus::Complete),
    ];
    tasks[0].out = "first.bin".into();
    tasks[2].out = "second.bin".into();

    assert!(deduplicate_session_gids(&mut tasks));
    assert!(!deduplicate_session_gids(&mut tasks));

    assert_eq!(tasks.len(), 3);
    assert_eq!(tasks[0].gid, "dup");
    assert_eq!(tasks[0].out, "first.bin");
    assert_eq!(tasks[1].gid, "keep");
    assert_eq!(tasks[2].out, "second.bin");
    assert_ne!(tasks[2].gid, "dup");
    assert_ne!(tasks[2].gid, "keep");
}

#[test]
fn deduplicate_session_gids_migrates_m3u8_temp_dirs_without_stealing_owner_dir() {
    let dir = tempfile::TempDir::new().unwrap();
    let dl_dir = dir.path().to_string_lossy().into_owned();
    let make_m3u8 = |gid: &str, out: &str, status: TaskStatus| {
        let mut task = DownloadTask::new_simple_protocol(
            gid.into(),
            TaskKind::M3u8,
            "https://e.com/p.m3u8".into(),
            out.into(),
            0,
            dl_dir.clone(),
            None,
            Map::new(),
        );
        task.status = status;
        task
    };

    let hash = "0123456789abcdef";
    // Case 1: HTTP owner keeps "dup1", duplicate M3U8 migrates its resume dir
    let case1_old = dir.path().join(format!(".m3u8_a.ts_dup1_{hash}"));
    std::fs::create_dir_all(&case1_old).unwrap();
    std::fs::write(case1_old.join("seg0"), b"c1").unwrap();

    // Case 2: M3U8 owner with different filename keeps its dir, duplicate M3U8 migrates its own
    let case2_owner = dir.path().join(format!(".m3u8_first.ts_dup2_{hash}"));
    let case2_dup = dir.path().join(format!(".m3u8_second.ts_dup2_{hash}"));
    std::fs::create_dir_all(&case2_owner).unwrap();
    std::fs::create_dir_all(&case2_dup).unwrap();
    std::fs::write(case2_owner.join("seg0"), b"c2-owner").unwrap();
    std::fs::write(case2_dup.join("seg0"), b"c2-dup").unwrap();

    // Case 3: M3U8 owner sharing the same dir + filename keeps its resume dir intact
    let case3_shared = dir.path().join(format!(".m3u8_shared.ts_dup3_{hash}"));
    std::fs::create_dir_all(&case3_shared).unwrap();
    std::fs::write(case3_shared.join("seg0"), b"c3-owner").unwrap();

    let mut tasks = vec![
        make_task("dup1", TaskStatus::Paused),
        make_m3u8("dup1", "a.ts", TaskStatus::Paused),
        make_m3u8("dup2", "first.ts", TaskStatus::Paused),
        make_m3u8("dup2", "second.ts", TaskStatus::Paused),
        make_m3u8("dup3", "shared.ts", TaskStatus::Paused),
        make_m3u8("dup3", "shared.ts", TaskStatus::Paused),
    ];

    assert!(deduplicate_session_gids(&mut tasks));

    assert!(!case1_old.exists());
    let case1_new = dir
        .path()
        .join(format!(".m3u8_a.ts_{}_{hash}", tasks[1].gid));
    assert_eq!(std::fs::read(case1_new.join("seg0")).unwrap(), b"c1");

    assert!(case2_owner.exists());
    assert!(!case2_dup.exists());
    let case2_new = dir
        .path()
        .join(format!(".m3u8_second.ts_{}_{hash}", tasks[3].gid));
    assert_eq!(std::fs::read(case2_new.join("seg0")).unwrap(), b"c2-dup");

    assert!(case3_shared.exists());
    let case3_stolen = dir
        .path()
        .join(format!(".m3u8_shared.ts_{}_{hash}", tasks[5].gid));
    assert!(!case3_stolen.exists());
    assert_eq!(
        tasks[5].m3u8_staging_migration,
        Some(M3u8StagingMigration {
            source_gid: "dup3".to_string(),
            shared_with_owner: true,
            migrated_dirs: Vec::new(),
            blocked_dirs: Vec::new(),
        })
    );
}

#[test]
fn deduplicate_session_gids_preserves_mapping_across_partial_failure_and_recovers() {
    let dir = tempfile::TempDir::new().unwrap();
    let dl_dir = dir.path().to_string_lossy().into_owned();
    let mut m3u8 = DownloadTask::new_simple_protocol(
        "dup".into(),
        TaskKind::M3u8,
        "https://e.com/p.m3u8".into(),
        "a.ts".into(),
        0,
        dl_dir,
        None,
        Map::new(),
    );
    m3u8.status = TaskStatus::Paused;

    let hash1 = "0123456789abcdef";
    let hash2 = "fedcba9876543210";
    let old1 = dir.path().join(format!(".m3u8_a.ts_dup_{hash1}"));
    let old2 = dir.path().join(format!(".m3u8_a.ts_dup_{hash2}"));
    std::fs::create_dir_all(&old1).unwrap();
    std::fs::create_dir_all(&old2).unwrap();
    std::fs::write(old1.join("seg0"), b"seg-one").unwrap();
    std::fs::write(old2.join("seg1"), b"seg-two").unwrap();

    let expected_fresh = derive_duplicate_gid("dup", 1, &HashSet::from(["dup".to_string()]));
    let new1_name = format!(".m3u8_a.ts_{expected_fresh}_{hash1}");
    let blocker_name = format!(".m3u8_a.ts_{expected_fresh}_{hash2}");
    let blocker = dir.path().join(&blocker_name);
    std::fs::create_dir_all(&blocker).unwrap();

    let mut tasks = vec![make_task("dup", TaskStatus::Paused), m3u8];

    assert!(deduplicate_session_gids(&mut tasks));
    assert_eq!(tasks[0].gid, "dup");
    assert_eq!(tasks[1].gid, expected_fresh);
    assert_eq!(
        tasks[1].m3u8_staging_migration,
        Some(M3u8StagingMigration {
            source_gid: "dup".to_string(),
            shared_with_owner: false,
            migrated_dirs: vec![new1_name.clone()],
            blocked_dirs: vec![blocker_name],
        })
    );
    assert!(!old1.exists());
    assert!(old2.exists());
    let new1 = dir.path().join(&new1_name);
    assert_eq!(std::fs::read(new1.join("seg0")).unwrap(), b"seg-one");

    assert!(!deduplicate_session_gids(&mut tasks));
    assert_eq!(tasks[1].gid, expected_fresh);
    assert!(tasks[1].m3u8_staging_migration.is_some());

    std::fs::remove_dir_all(&blocker).unwrap();
    tasks.insert(1, make_task("dup", TaskStatus::Complete));

    assert!(deduplicate_session_gids(&mut tasks));
    assert_ne!(tasks[1].gid, "dup");
    assert_ne!(tasks[1].gid, expected_fresh);
    assert_eq!(tasks[2].gid, expected_fresh);
    assert_eq!(tasks[2].m3u8_staging_migration, None);
    assert!(!old2.exists());
    let new2 = dir
        .path()
        .join(format!(".m3u8_a.ts_{expected_fresh}_{hash2}"));
    assert_eq!(std::fs::read(new1.join("seg0")).unwrap(), b"seg-one");
    assert_eq!(std::fs::read(new2.join("seg1")).unwrap(), b"seg-two");
}

#[test]
fn deduplicate_session_gids_is_deterministic_across_restart_before_session_save() {
    let dir = tempfile::TempDir::new().unwrap();
    let dl_dir = dir.path().to_string_lossy().into_owned();
    let mut m3u8 = DownloadTask::new_simple_protocol(
        "dup".into(),
        TaskKind::M3u8,
        "https://e.com/p.m3u8".into(),
        "video.ts".into(),
        0,
        dl_dir,
        None,
        Map::new(),
    );
    m3u8.status = TaskStatus::Paused;

    let hash = "0123456789abcdef";
    let old_dir = dir.path().join(format!(".m3u8_video.ts_dup_{hash}"));
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::write(old_dir.join("seg0"), b"persisted-seg").unwrap();

    let original_session = vec![make_task("dup", TaskStatus::Paused), m3u8];

    let mut first_run = original_session.clone();
    assert!(deduplicate_session_gids(&mut first_run));
    let first_gid = first_run[1].gid.clone();
    assert_ne!(first_gid, "dup");
    assert!(!old_dir.exists());
    let migrated_dir = dir
        .path()
        .join(format!(".m3u8_video.ts_{first_gid}_{hash}"));
    assert_eq!(
        std::fs::read(migrated_dir.join("seg0")).unwrap(),
        b"persisted-seg"
    );

    let mut restarted = original_session;
    assert!(deduplicate_session_gids(&mut restarted));
    assert_eq!(restarted[1].gid, first_gid);
    assert_eq!(restarted[1].m3u8_staging_migration, None);
    assert_eq!(
        std::fs::read(migrated_dir.join("seg0")).unwrap(),
        b"persisted-seg"
    );
}

#[test]
fn deduplicate_session_gids_finishes_pending_migration_when_owner_was_removed() {
    let dir = tempfile::TempDir::new().unwrap();
    let dl_dir = dir.path().to_string_lossy().into_owned();
    let target_gid = "1234567890abcdef";
    let hash1 = "0123456789abcdef";
    let hash2 = "fedcba9876543210";
    let moved1_name = format!(".m3u8_video.ts_{target_gid}_{hash1}");
    let moved1 = dir.path().join(&moved1_name);
    let remaining2 = dir.path().join(format!(".m3u8_video.ts_dup_{hash2}"));
    std::fs::create_dir_all(&moved1).unwrap();
    std::fs::create_dir_all(&remaining2).unwrap();
    std::fs::write(moved1.join("seg0"), b"already-moved").unwrap();
    std::fs::write(remaining2.join("seg1"), b"still-old").unwrap();

    let mut m3u8 = DownloadTask::new_simple_protocol(
        target_gid.into(),
        TaskKind::M3u8,
        "https://e.com/p.m3u8".into(),
        "video.ts".into(),
        0,
        dl_dir,
        None,
        Map::new(),
    );
    m3u8.status = TaskStatus::Paused;
    m3u8.m3u8_staging_migration = Some(M3u8StagingMigration {
        source_gid: "dup".to_string(),
        shared_with_owner: false,
        migrated_dirs: vec![moved1_name],
        blocked_dirs: Vec::new(),
    });

    let mut tasks = vec![m3u8];
    assert!(deduplicate_session_gids(&mut tasks));
    assert_eq!(tasks[0].gid, target_gid);
    assert_eq!(tasks[0].m3u8_staging_migration, None);
    assert!(!remaining2.exists());
    let moved2 = dir
        .path()
        .join(format!(".m3u8_video.ts_{target_gid}_{hash2}"));
    assert_eq!(
        std::fs::read(moved1.join("seg0")).unwrap(),
        b"already-moved"
    );
    assert_eq!(std::fs::read(moved2.join("seg1")).unwrap(), b"still-old");
}

#[tokio::test]
async fn deduplicate_session_gids_persists_repaired_session_on_startup_and_preserves_unowned_target_on_remove(
) {
    let dir = tempfile::TempDir::new().unwrap();
    let dl_dir = dir.path().join("downloads");
    std::fs::create_dir_all(&dl_dir).unwrap();
    let dl_dir_str = dl_dir.to_string_lossy().into_owned();

    let hash1 = "0123456789abcdef";
    let hash2 = "fedcba9876543210";
    let old_dir = dl_dir.join(format!(".m3u8_clip.ts_dup_{hash1}"));
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::write(old_dir.join("seg0"), b"startup-seg").unwrap();

    let mut m3u8 = DownloadTask::new_simple_protocol(
        "dup".into(),
        TaskKind::M3u8,
        "https://e.com/clip.m3u8".into(),
        "clip.ts".into(),
        0,
        dl_dir_str.clone(),
        None,
        Map::new(),
    );
    m3u8.status = TaskStatus::Paused;

    let session = SessionManager::new(dir.path());
    session
        .save(&[make_task("dup", TaskStatus::Paused), m3u8])
        .unwrap();

    let mgr = make_test_manager_with_system_in(&dir, Map::new()).await;

    let persisted = session.load();
    assert_eq!(persisted.len(), 2);
    assert_eq!(persisted[0].gid, "dup");
    assert_ne!(persisted[1].gid, "dup");
    assert_eq!(persisted[1].m3u8_staging_migration, None);
    let migrated_dir = dl_dir.join(format!(".m3u8_clip.ts_{}_{hash1}", persisted[1].gid));
    assert!(!old_dir.exists());
    assert_eq!(
        std::fs::read(migrated_dir.join("seg0")).unwrap(),
        b"startup-seg"
    );

    let pending_source = "pendingold";
    let pending_gid = "pendingtarget01";
    let owned_name = format!(".m3u8_part.ts_{pending_gid}_{hash1}");
    let foreign_name = format!(".m3u8_part.ts_{pending_gid}_{hash2}");
    let pending_old_dir = dl_dir.join(format!(".m3u8_part.ts_{pending_source}_{hash2}"));
    let pending_owned_dir = dl_dir.join(&owned_name);
    let pending_foreign_dir = dl_dir.join(&foreign_name);
    std::fs::create_dir_all(&pending_old_dir).unwrap();
    std::fs::create_dir_all(&pending_owned_dir).unwrap();
    std::fs::create_dir_all(&pending_foreign_dir).unwrap();
    std::fs::write(pending_foreign_dir.join("keep"), b"pre-existing").unwrap();

    let mut pending_task = DownloadTask::new_simple_protocol(
        pending_gid.into(),
        TaskKind::M3u8,
        "https://e.com/part.m3u8".into(),
        "part.ts".into(),
        0,
        dl_dir_str,
        None,
        Map::new(),
    );
    pending_task.status = TaskStatus::Paused;
    pending_task.m3u8_staging_migration = Some(M3u8StagingMigration {
        source_gid: pending_source.to_string(),
        shared_with_owner: false,
        migrated_dirs: vec![owned_name],
        blocked_dirs: vec![foreign_name],
    });
    mgr.tasks.write().await.push(pending_task);

    mgr.remove(pending_gid).await.unwrap();
    assert!(!pending_old_dir.exists());
    assert!(!pending_owned_dir.exists());
    assert_eq!(
        std::fs::read(pending_foreign_dir.join("keep")).unwrap(),
        b"pre-existing"
    );
}

#[test]
fn deduplicate_session_gids_keeps_shared_alias_for_multiple_duplicate_m3u8_tasks() {
    let dir = tempfile::TempDir::new().unwrap();
    let dl_dir = dir.path().to_string_lossy().into_owned();
    let hash1 = "0123456789abcdef";
    let hash2 = "fedcba9876543210";
    let old1 = dir.path().join(format!(".m3u8_shared.ts_dup_{hash1}"));
    let old2 = dir.path().join(format!(".m3u8_shared.ts_dup_{hash2}"));
    std::fs::create_dir_all(&old1).unwrap();
    std::fs::create_dir_all(&old2).unwrap();

    let make_m3u8 = |uri: &str| {
        let mut task = DownloadTask::new_simple_protocol(
            "dup".into(),
            TaskKind::M3u8,
            uri.into(),
            "shared.ts".into(),
            0,
            dl_dir.clone(),
            None,
            Map::new(),
        );
        task.status = TaskStatus::Paused;
        task
    };

    let mut tasks = vec![
        make_task("dup", TaskStatus::Paused),
        make_m3u8("https://e.com/ep1.m3u8"),
        make_m3u8("https://e.com/ep2.m3u8"),
    ];

    assert!(deduplicate_session_gids(&mut tasks));
    assert_eq!(tasks[0].gid, "dup");
    assert_ne!(tasks[1].gid, "dup");
    assert_ne!(tasks[2].gid, "dup");
    assert_ne!(tasks[1].gid, tasks[2].gid);
    assert!(old1.exists());
    assert!(old2.exists());
    assert_eq!(
        tasks[1].m3u8_staging_migration,
        Some(M3u8StagingMigration {
            source_gid: "dup".to_string(),
            shared_with_owner: true,
            migrated_dirs: Vec::new(),
            blocked_dirs: Vec::new(),
        })
    );
    assert_eq!(
        tasks[2].m3u8_staging_migration,
        Some(M3u8StagingMigration {
            source_gid: "dup".to_string(),
            shared_with_owner: true,
            migrated_dirs: Vec::new(),
            blocked_dirs: Vec::new(),
        })
    );
}

#[test]
fn can_adopt_shared_m3u8_source_respects_paused_owner_and_variant_differences() {
    let dir = tempfile::TempDir::new().unwrap();
    let dl_dir = dir.path().to_string_lossy().into_owned();

    let mut owner = DownloadTask::new_simple_protocol(
        "dup".into(),
        TaskKind::M3u8,
        "https://e.com/master.m3u8".into(),
        "video.ts".into(),
        0,
        dl_dir.clone(),
        None,
        Map::new(),
    );
    owner.status = TaskStatus::Paused;
    owner.uris.push("https://e.com/mirror.m3u8".into());
    owner.options.insert(
        "m3u8-variant-url".into(),
        Value::String("https://e.com/720p.m3u8".into()),
    );

    let tasks = vec![owner];

    assert!(!can_adopt_shared_m3u8_source(
        &tasks,
        "fresh",
        "dup",
        &dl_dir,
        "https://e.com/master.m3u8",
        "video.ts",
        Some("https://e.com/720p.m3u8"),
    ));
    assert!(can_adopt_shared_m3u8_source(
        &tasks,
        "fresh",
        "dup",
        &dl_dir,
        "https://e.com/master.m3u8",
        "video.ts",
        Some("https://e.com/1080p.m3u8"),
    ));
    assert!(!can_adopt_shared_m3u8_source(
        &tasks,
        "fresh",
        "dup",
        &dl_dir,
        "https://e.com/master.m3u8",
        "video.ts",
        None,
    ));
    assert!(can_adopt_shared_m3u8_source(
        &tasks,
        "fresh",
        "dup",
        &dl_dir,
        "https://e.com/other.m3u8",
        "video.ts",
        Some("https://e.com/720p.m3u8"),
    ));

    let mut default_owner = DownloadTask::new_simple_protocol(
        "dup".into(),
        TaskKind::M3u8,
        "https://e.com/master.m3u8".into(),
        "video.ts".into(),
        0,
        dl_dir.clone(),
        None,
        Map::new(),
    );
    default_owner.status = TaskStatus::Paused;
    assert!(!can_adopt_shared_m3u8_source(
        &[default_owner],
        "fresh",
        "dup",
        &dl_dir,
        "https://e.com/master.m3u8",
        "video.ts",
        Some("https://e.com/720p.m3u8"),
    ));
}

#[test]
fn deduplicate_session_gids_keeps_markers_until_save_when_final_retry_crashes() {
    let dir = tempfile::TempDir::new().unwrap();
    let dl_dir = dir.path().to_string_lossy().into_owned();
    let hash = "fedcba9876543210";
    let fresh = "0123456789abcdef";
    let old_dir = dir.path().join(format!(".m3u8_a.ts_dup_{hash}"));
    let target_name = format!(".m3u8_a.ts_{fresh}_{hash}");
    let target_dir = dir.path().join(&target_name);
    std::fs::create_dir_all(&old_dir).unwrap();
    std::fs::write(old_dir.join("seg0"), b"saved-segments").unwrap();

    let mut pending = DownloadTask::new_simple_protocol(
        fresh.into(),
        TaskKind::M3u8,
        "https://e.com/p.m3u8".into(),
        "a.ts".into(),
        0,
        dl_dir.clone(),
        None,
        Map::new(),
    );
    pending.status = TaskStatus::Paused;
    pending.m3u8_staging_migration = Some(M3u8StagingMigration {
        source_gid: "dup".to_string(),
        shared_with_owner: false,
        migrated_dirs: Vec::new(),
        blocked_dirs: vec![target_name.clone()],
    });
    let saved_before_retry = vec![pending];

    let mut interrupted = saved_before_retry.clone();
    let (changed, markers) = deduplicate_session_gids_with_markers(&mut interrupted);
    assert!(changed);
    assert_eq!(interrupted[0].m3u8_staging_migration, None);
    assert_eq!(markers, vec![(dl_dir.clone(), vec![target_name.clone()])]);
    assert!(!old_dir.exists());
    assert!(target_dir.join(".risuko-migrated-from").exists());

    let mut restarted = saved_before_retry;
    let (changed_after_crash, markers_after_crash) =
        deduplicate_session_gids_with_markers(&mut restarted);
    assert!(changed_after_crash);
    assert_eq!(restarted[0].m3u8_staging_migration, None);
    assert_eq!(
        markers_after_crash,
        vec![(dl_dir.clone(), vec![target_name.clone()])]
    );
    assert_eq!(
        std::fs::read(target_dir.join("seg0")).unwrap(),
        b"saved-segments"
    );

    for (d, dirs) in markers_after_crash {
        crate::engine::m3u8::clear_migration_markers(&d, &dirs);
    }
    assert!(!target_dir.join(".risuko-migrated-from").exists());
}

#[test]
fn same_m3u8_temp_dir_namespace_matches_filesystem_case_sensitivity() {
    let dir = tempfile::TempDir::new().unwrap();
    let dl_dir = dir.path().to_string_lossy().into_owned();
    let probe_file = dir.path().join("CaseProbe.txt");
    std::fs::write(&probe_file, b"x").unwrap();

    let mut upper = DownloadTask::new_simple_protocol(
        "dup".into(),
        TaskKind::M3u8,
        "https://e.com/p.m3u8".into(),
        "Video.ts".into(),
        0,
        dl_dir.clone(),
        None,
        Map::new(),
    );
    upper.status = TaskStatus::Paused;
    let mut lower = DownloadTask::new_simple_protocol(
        "dup".into(),
        TaskKind::M3u8,
        "https://e.com/p.m3u8".into(),
        "video.ts".into(),
        0,
        dl_dir,
        None,
        Map::new(),
    );
    lower.status = TaskStatus::Paused;

    let expected = crate::engine::m3u8::dir_case_insensitivity(dir.path()) != Some(false);
    assert_eq!(
        same_m3u8_temp_dir_namespace(&upper, &lower, "dup"),
        expected
    );
    assert_eq!(same_m3u8_legacy_namespace(&upper, &lower), expected);

    let mut repaired = vec![upper, lower];
    assert!(deduplicate_session_gids(&mut repaired));
    if expected {
        assert_eq!(
            repaired[1]
                .m3u8_staging_migration
                .as_ref()
                .map(|m| m.shared_with_owner),
            Some(true)
        );
    }
}

#[test]
fn deduplicate_session_gids_recovers_partial_migration_ownership_after_crash_before_save() {
    let dir = tempfile::TempDir::new().unwrap();
    let dl_dir = dir.path().to_string_lossy().into_owned();
    let hash1 = "0123456789abcdef";
    let hash2 = "fedcba9876543210";

    let old1 = dir.path().join(format!(".m3u8_a.ts_dup_{hash1}"));
    let old2 = dir.path().join(format!(".m3u8_a.ts_dup_{hash2}"));
    std::fs::create_dir_all(&old1).unwrap();
    std::fs::create_dir_all(&old2).unwrap();
    std::fs::write(old1.join("seg0"), b"moved-before-crash").unwrap();

    let expected_fresh = derive_duplicate_gid("dup", 1, &HashSet::from(["dup".to_string()]));
    let moved1_name = format!(".m3u8_a.ts_{expected_fresh}_{hash1}");
    let blocker_name = format!(".m3u8_a.ts_{expected_fresh}_{hash2}");
    let blocker = dir.path().join(&blocker_name);
    std::fs::create_dir_all(&blocker).unwrap();
    std::fs::write(blocker.join("keep"), b"foreign").unwrap();

    let mut m3u8 = DownloadTask::new_simple_protocol(
        "dup".into(),
        TaskKind::M3u8,
        "https://e.com/p.m3u8".into(),
        "a.ts".into(),
        0,
        dl_dir,
        None,
        Map::new(),
    );
    m3u8.status = TaskStatus::Paused;
    let original = vec![make_task("dup", TaskStatus::Paused), m3u8];

    let mut first_run = original.clone();
    assert!(deduplicate_session_gids(&mut first_run));
    assert!(!old1.exists());

    let mut restarted = original;
    assert!(deduplicate_session_gids(&mut restarted));
    assert_eq!(restarted[1].gid, expected_fresh);
    assert_eq!(
        restarted[1].m3u8_staging_migration,
        Some(M3u8StagingMigration {
            source_gid: "dup".to_string(),
            shared_with_owner: false,
            migrated_dirs: vec![moved1_name.clone()],
            blocked_dirs: vec![blocker_name],
        })
    );

    plan_m3u8_temp_cleanup(
        &restarted[1],
        |other| !matches!(other.status, TaskStatus::Complete | TaskStatus::Removed),
        &restarted,
    )
    .execute();
    assert!(!old2.exists());
    assert!(!dir.path().join(&moved1_name).exists());
    assert_eq!(std::fs::read(blocker.join("keep")).unwrap(), b"foreign");
}

#[tokio::test]
async fn gid_index_selects_first_match_and_updates_after_move() {
    let mut first = make_task("dup", TaskStatus::Paused);
    first.out = "first.bin".into();
    let other = make_task("other", TaskStatus::Waiting);
    let mut second = make_task("dup", TaskStatus::Complete);
    second.out = "second.bin".into();
    let mgr = make_test_manager(vec![first, other, second]);

    let status = mgr
        .tell_status("dup", &["status".to_string()])
        .await
        .unwrap();
    assert_eq!(status["status"], "paused");

    let both = mgr
        .tell_statuses(&["dup".to_string()], &["status".to_string()])
        .await;
    let statuses: Vec<&str> = both
        .as_array()
        .unwrap()
        .iter()
        .map(|row| row["status"].as_str().unwrap())
        .collect();
    assert_eq!(statuses, vec!["paused", "complete"]);

    {
        let mut tasks = mgr.tasks.write().await;
        let moved = tasks.remove(2);
        tasks.insert(0, moved);
    }

    let status_after_move = mgr
        .tell_status("dup", &["status".to_string()])
        .await
        .unwrap();
    assert_eq!(status_after_move["status"], "complete");
}
