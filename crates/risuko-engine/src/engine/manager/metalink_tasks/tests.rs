use super::*;
use crate::engine::manager::test_support::*;

#[test]
fn metalink_file_concurrency_follows_global_limit() {
    let mut o = Map::new();
    assert_eq!(metalink_file_concurrency(&o), 5);
    o.insert("max-concurrent-downloads".into(), serde_json::json!("3"));
    assert_eq!(metalink_file_concurrency(&o), 3);
    o.insert("max-concurrent-downloads".into(), serde_json::json!(0));
    assert_eq!(metalink_file_concurrency(&o), 1);
}

#[test]
fn metalink_completion_follows_file_state() {
    let file = |selected: &str, len: u64, done: u64| DownloadFile {
        index: "1".to_string(),
        path: "/dl/a".to_string(),
        length: len.to_string(),
        completed_length: done.to_string(),
        selected: selected.to_string(),
        uris: Vec::new(),
    };
    let mut task = DownloadTask::new_http(
        "g".into(),
        vec!["http://example.com/a".into()],
        "/dl".into(),
        None,
        Map::new(),
    );
    task.files = vec![
        file("true", 10, 10),
        file("true", 10, 4),
        file("false", 0, 0),
    ];
    let ok = |idx: usize| {
        (
            idx,
            "n".to_string(),
            Ok(std::path::PathBuf::from("/dl/n")),
            "http",
        )
    };

    assert!(!metalink_all_selected_done(&task, &[ok(0)]));
    assert!(metalink_all_selected_done(&task, &[ok(1)]));
    task.files[1] = file("true", 10, 10);
    assert!(metalink_all_selected_done(&task, &[]));
    task.files = vec![file("false", 0, 0)];
    assert!(!metalink_all_selected_done(&task, &[]));
}

async fn run_metalink_finish(mgr: &TaskManager, gid: &str, results: Vec<MetalinkFileResult>) {
    let epoch = next_worker_epoch();
    let files: Vec<_> = results
        .iter()
        .map(|(i, _, result, _)| {
            let file = MetalinkWorkerFile::new(*i, Counters::new(0, 1));
            if let Ok(path) = result {
                file.finished.set(path.clone()).unwrap();
            }
            file
        })
        .collect();
    let mut ad = Counters::new(0, 0).to_active_plain(epoch);
    ad.metalink_files = files.clone();
    mgr.active_downloads
        .write()
        .await
        .insert(gid.to_string(), ad);
    metalink_finish(
        &mgr.tasks,
        &mgr.active_downloads,
        &mgr.events,
        gid,
        epoch,
        &files,
        results,
    )
    .await;
}

#[tokio::test]
async fn a_metalink_file_that_failed_at_the_end_is_not_finished() {
    let mut task = DownloadTask::new_metalink(
        "gm".into(),
        "/dl".into(),
        None,
        Map::new(),
        vec![mk_metalink_file("1", 100, 0), mk_metalink_file("2", 100, 0)],
    );
    task.status = TaskStatus::Active;
    let mgr = make_test_manager(vec![task]);
    let epoch = next_worker_epoch();
    let files: Vec<_> = [100, 40]
        .into_iter()
        .map(|done| Counters::resuming(100, done, 1))
        .enumerate()
        .map(|(i, counters)| MetalinkWorkerFile::new(i, counters))
        .collect();
    let mut active = Counters::new(0, 0).to_active_plain(epoch);
    active.metalink_files = files.clone();
    mgr.active_downloads
        .write()
        .await
        .insert("gm".into(), active);

    metalink_finish(
        &mgr.tasks,
        &mgr.active_downloads,
        &mgr.events,
        "gm",
        epoch,
        &files,
        vec![
            (0, "a".into(), Err("rename failed".into()), "http"),
            (1, "b".into(), Err("all mirrors failed".into()), "http"),
        ],
    )
    .await;

    let task = &mgr.tasks.read().await[0];
    let done: Vec<&str> = task.files.iter().map(|f| &*f.completed_length).collect();
    assert_eq!(done, ["99", "40"]);
    assert_eq!(task.status, TaskStatus::Paused);
}

#[test]
fn a_metalink_file_counts_as_finished_only_after_its_last_step() {
    let mut files = vec![mk_metalink_file("1", 100, 0)];
    let worker = MetalinkWorkerFile::new(0, Counters::resuming(100, 100, 1));
    worker.write_progress(&mut files);
    assert!(!files[0].has_all_bytes());
    assert_eq!(files[0].path, "/dl/1.bin");

    *worker.adopted.lock() = Some("1.1.bin".into());
    worker.write_progress(&mut files);
    assert!(!files[0].has_all_bytes());
    assert_eq!(Path::new(&files[0].path), Path::new("/dl/1.1.bin"));

    worker.finished.set("/dl/1.2.bin".into()).unwrap();
    worker.write_progress(&mut files);
    assert!(files[0].has_all_bytes());
    assert_eq!(files[0].path, "/dl/1.2.bin");
}

struct HaltingServer {
    port: u16,
    halts: Arc<std::sync::atomic::AtomicBool>,
    starts: Arc<risuko_util::sync::Mutex<Vec<usize>>>,
}

// Stops in the middle of the file for as long as it halts
async fn halting_server(data: Arc<Vec<u8>>) -> HaltingServer {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let server = HaltingServer {
        port: listener.local_addr().unwrap().port(),
        halts: Arc::new(true.into()),
        starts: Arc::default(),
    };
    let (halts, starts) = (server.halts.clone(), server.starts.clone());
    let answer = move |mut stream: tokio::net::TcpStream| {
        let (data, halts, starts) = (data.clone(), halts.clone(), starts.clone());
        async move {
            let mut head = Vec::new();
            while !head.ends_with(b"\r\n\r\n") {
                head.push(stream.read_u8().await?);
            }
            let head = String::from_utf8_lossy(&head).to_lowercase();
            let range = head.split("range: bytes=").nth(1).unwrap_or("0-");
            let (start, end) = range.split_once('-').unwrap();
            let start: usize = start.parse().unwrap();
            let end = end.split_whitespace().next().and_then(|n| n.parse().ok());
            let end = end.map_or(data.len(), |last: usize| (last + 1).min(data.len()));
            starts.lock().push(start);
            let answer = format!(
                "HTTP/1.1 206 Partial Content\r\nETag: \"v1\"\r\nAccept-Ranges: bytes\r\n\
                 Content-Length: {}\r\nContent-Range: bytes {start}-{}/{}\r\n\
                 Connection: close\r\n\r\n",
                end - start,
                end - 1,
                data.len(),
            );
            stream.write_all(answer.as_bytes()).await?;
            if head.starts_with("head") {
                return Ok(());
            }
            let middle = (data.len() / 2).clamp(start, end);
            stream.write_all(&data[start..middle]).await?;
            while halts.load(Ordering::Relaxed) && middle < end {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            stream.write_all(&data[middle..end]).await
        }
    };
    tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            tokio::spawn(answer(stream));
        }
    });
    server
}

#[tokio::test]
async fn a_metalink_file_that_took_another_name_goes_on_after_a_pause() {
    let dir = tempfile::tempdir().unwrap();
    let data: Arc<Vec<u8>> = Arc::new((0..400_000u32).map(|i| (i % 251) as u8).collect());
    let server = halting_server(data.clone()).await;
    let wanted = dir.path().join("film.bin");
    let taken = dir.path().join("film.1.bin");
    let mut file = mk_metalink_file("1", data.len() as u64, 0);
    file.path = wanted.to_string_lossy().into_owned();
    file.uris[0].uri = format!("http://127.0.0.1:{}/film.bin", server.port);
    let save_dir = dir.path().to_string_lossy().into_owned();
    let task = DownloadTask::new_metalink("gm".into(), save_dir, None, Map::new(), vec![file]);
    let mgr = make_test_manager(vec![task]);
    let other = PartClaim::acquire(&dir.path().join("film.bin.part")).unwrap();

    mgr.try_start_next().await;
    wait_for("half of the file", async || {
        mgr.update_progress().await;
        task_of(&mgr, "gm").await.completed_length >= 200_000
    })
    .await;
    mgr.pause("gm").await.unwrap();
    wait_for_workers_to_exit(&mgr).await;
    let paused = task_of(&mgr, "gm").await;
    assert_eq!(paused.status, TaskStatus::Paused);
    assert_eq!(Path::new(&paused.files[0].path), taken);

    drop(other);
    server.halts.store(false, Ordering::Relaxed);
    server.starts.lock().clear();
    mgr.unpause("gm").await.unwrap();
    mgr.try_start_next().await;
    wait_for("the whole file", async || {
        task_of(&mgr, "gm").await.status == TaskStatus::Complete
    })
    .await;
    let done = &task_of(&mgr, "gm").await.files[0];
    assert!(done.has_all_bytes() && Path::new(&done.path) == taken);
    assert_eq!(std::fs::read(&taken).unwrap(), *data);
    assert!(!wanted.exists());
    let starts = server.starts.lock().clone();
    assert!(starts.iter().any(|start| *start > 0), "{starts:?}");
}

#[tokio::test]
async fn metalink_parks_paused_when_a_file_fails() {
    let mut task = DownloadTask::new_metalink(
        "gm".into(),
        "/dl".into(),
        None,
        Map::new(),
        vec![
            mk_metalink_file("1", 100, 100),
            mk_metalink_file("2", 100, 0),
        ],
    );
    task.status = TaskStatus::Active;
    let mgr = make_test_manager(vec![task]);

    run_metalink_finish(
        &mgr,
        "gm",
        vec![
            (0, "a".into(), Ok(std::path::PathBuf::from("/dl/a")), "http"),
            (1, "b".into(), Err("all mirrors failed".into()), "http"),
        ],
    )
    .await;

    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "gm").unwrap();
    assert_eq!(t.status, TaskStatus::Paused);
    assert_ne!(t.status, TaskStatus::Complete);
    assert!(t.error_code.is_some());
}

#[tokio::test]
async fn metalink_completes_when_all_files_ok() {
    let mut task = DownloadTask::new_metalink(
        "gm".into(),
        "/dl".into(),
        None,
        Map::new(),
        vec![
            mk_metalink_file("1", 100, 100),
            mk_metalink_file("2", 100, 100),
        ],
    );
    task.status = TaskStatus::Active;
    let mgr = make_test_manager(vec![task]);

    run_metalink_finish(
        &mgr,
        "gm",
        vec![
            (0, "a".into(), Ok(std::path::PathBuf::from("/dl/a")), "http"),
            (1, "b".into(), Ok(std::path::PathBuf::from("/dl/b")), "http"),
        ],
    )
    .await;

    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "gm").unwrap();
    assert_eq!(t.status, TaskStatus::Complete);
    assert!(t.error_code.is_none());
}

#[tokio::test]
async fn metalink_all_cancelled_does_not_complete() {
    let mut task = DownloadTask::new_metalink(
        "gm".into(),
        "/dl".into(),
        None,
        Map::new(),
        vec![mk_metalink_file("1", 100, 0), mk_metalink_file("2", 100, 0)],
    );
    task.status = TaskStatus::Active;
    let mgr = make_test_manager(vec![task]);

    run_metalink_finish(
        &mgr,
        "gm",
        vec![
            (0, "a".into(), Err("download cancelled".into()), "http"),
            (1, "b".into(), Err("download cancelled".into()), "http"),
        ],
    )
    .await;

    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "gm").unwrap();
    assert_ne!(t.status, TaskStatus::Complete);
    assert_eq!(t.status, TaskStatus::Paused);
    assert!(t.error_code.is_none());
}

#[test]
fn the_metalink_error_label_follows_the_mirror_the_worker_uses() {
    let ftp_only = vec!["sftp://a/f.iso".to_string(), "ftp://b/f.iso".to_string()];
    assert_eq!(metalink_mirror_label(&ftp_only), "ftp");
    let web = vec!["https://a/f.iso".to_string(), "http://b/f.iso".to_string()];
    assert_eq!(metalink_mirror_label(&web), "http");
    let web_first = vec!["https://a/f.iso".to_string(), "ftp://b/f.iso".to_string()];
    assert_eq!(metalink_mirror_label(&web_first), "http");
    assert_eq!(metalink_mirror_label(&[]), "http");
}

#[test]
fn an_ftp_login_failure_is_only_recognised_under_the_ftp_label() {
    let text = "FTP login failed: Invalid response: [530] 530 Login incorrect.";
    assert_eq!(
        classify_error(text, "ftp"),
        crate::engine::error_code::ErrorCode::FTP_LOGIN_FAILED
    );
    assert_ne!(
        classify_error(text, "http"),
        crate::engine::error_code::ErrorCode::FTP_LOGIN_FAILED
    );
}

#[tokio::test]
async fn metalink_reports_the_login_failure_code_for_an_ftp_mirror() {
    let mut task = DownloadTask::new_metalink(
        "gm".into(),
        "/dl".into(),
        None,
        Map::new(),
        vec![mk_metalink_file("1", 100, 0)],
    );
    task.status = TaskStatus::Active;
    let mgr = make_test_manager(vec![task]);

    run_metalink_finish(
        &mgr,
        "gm",
        vec![(
            0,
            "a".into(),
            Err("FTP login failed: Invalid response: [530] 530 Login incorrect.".into()),
            "ftp",
        )],
    )
    .await;

    let tasks = mgr.tasks.read().await;
    let t = tasks.iter().find(|t| t.gid == "gm").unwrap();
    assert_eq!(t.status, TaskStatus::Paused);
    assert_eq!(
        t.error_code,
        Some(crate::engine::error_code::ErrorCode::FTP_LOGIN_FAILED.to_string())
    );
}
