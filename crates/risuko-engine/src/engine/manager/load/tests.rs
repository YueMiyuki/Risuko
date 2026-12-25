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
            index: index + 1,
            path: format!("/home/user/Downloads/{}", file.name),
            length: u64::from(PER_FILE) * 739_574,
            completed_length: 0,
            selected: true,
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
            index: i + 1,
            path: format!(
                "/home/user/Downloads/Some.Large.Collection/Disc {:02}/{:05} - Track Title Number {i}.flac",
                i / 500 + 1,
                i + 1
            ),
            length: 31457280,
            completed_length: 0,
            selected: true,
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
