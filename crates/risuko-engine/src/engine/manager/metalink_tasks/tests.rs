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

fn metalink_task(files: Vec<DownloadFile>) -> DownloadTask {
    let mut task = DownloadTask::new_metalink("gm".into(), "/dl".into(), None, Map::new(), files);
    task.status = TaskStatus::Active;
    task
}

fn runner_of(task: &DownloadTask) -> MetalinkRunner {
    let cookies = CookieStore::new(Path::new("/none"));
    MetalinkRunner::new(task, &test_job("gm"), Arc::default(), &cookies)
}

async fn status_after(files: Vec<DownloadFile>, saved: &[usize], ended: Ended) -> DownloadTask {
    let task = metalink_task(files);
    let runner = runner_of(&task);
    for file in &runner.files {
        if saved.contains(&file.index) {
            file.saved.set("/dl/saved".into()).unwrap();
        }
    }
    let mgr = make_test_manager(vec![task]);
    finish(&mgr.tasks, &mgr.events, &test_job("gm"), &runner, ended).await;
    task_of(&mgr, "gm").await
}

#[tokio::test]
async fn a_metalink_is_complete_once_every_selected_file_is() {
    let files = || vec![mk_metalink_file(1, 100, 100), mk_metalink_file(2, 100, 0)];
    let ok = || Ok(PathBuf::from("/dl"));

    let done = status_after(files(), &[1], ok()).await;
    assert_eq!(done.status, TaskStatus::Complete);
    assert_eq!(done.completed_length, 200);

    let one_selected_later = status_after(files(), &[], ok()).await;
    assert_eq!(one_selected_later.status, TaskStatus::Paused);

    let failure = Failure {
        message: "1 file(s) failed: 2.bin — FTP login failed".into(),
        code: Some(ErrorCode::FTP_LOGIN_FAILED),
    };
    let failed = status_after(files(), &[], Err(failure)).await;
    assert_eq!(failed.status, TaskStatus::Paused);
    let code = ErrorCode::FTP_LOGIN_FAILED.to_string();
    assert_eq!(failed.error_code, Some(code));
}

#[test]
fn a_metalink_file_counts_as_finished_only_after_its_last_step() {
    let mut task = metalink_task(vec![mk_metalink_file(1, 100, 40)]);
    let runner = runner_of(&task);
    let file = &runner.files[0];
    file.job.progress.completed.store(100, Ordering::Relaxed);
    file.show(&mut task.files);
    assert!(!task.files[0].has_all_bytes());
    assert_eq!(task.files[0].path, "/dl/1.bin");

    *file.job.taken_name.lock() = Some("1.1.bin".into());
    file.show(&mut task.files);
    assert!(!task.files[0].has_all_bytes());
    assert_eq!(Path::new(&task.files[0].path), Path::new("/dl/1.1.bin"));

    file.saved.set("/dl/1.2.bin".into()).unwrap();
    file.show(&mut task.files);
    assert!(task.files[0].has_all_bytes());
    assert_eq!(task.files[0].path, "/dl/1.2.bin");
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
    let mut file = mk_metalink_file(1, data.len() as u64, 0);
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
