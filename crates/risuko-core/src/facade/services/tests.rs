use super::*;
use crate::facade::test_support::core_open_to_websites;
use crate::paths::AppPaths;
use crate::ENGINE_TESTS;
use std::time::Duration;

#[tokio::test]
async fn a_send_shows_up_at_once_and_again_when_it_failed() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(tmp.path().to_path_buf());
    let core = RisukoCore::boot_with_paths(paths, false).unwrap();
    core.auth.set_token(Some("tok".into()));
    let mut events = core.subscribe();

    core.share_start_send(Vec::new()).await.unwrap_err();

    let updates = std::iter::from_fn(|| events.try_recv().ok())
        .filter(|event| matches!(event, CoreEvent::ShareUpdated))
        .count();
    assert_eq!(updates, 2);
    let status = core.share_list()[0].status;
    assert_eq!(status, crate::share_service::ShareStatus::Error);
}

#[tokio::test]
async fn a_cloud_upload_after_the_last_download_keeps_the_computer_awake() {
    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (core, _) = core_open_to_websites(&tmp).await;
    let silent = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", silent.local_addr().unwrap());
    let sink = json!({
        "id": "nas",
        "label": "NAS",
        "createdAt": 0,
        "config": { "kind": "webdav", "endpoint": endpoint },
    });
    let sink = serde_json::from_value(sink).unwrap();
    core.add_upload_sink(sink, None).await.unwrap();
    let movie = tmp.path().join("movie.bin");
    std::fs::write(&movie, b"done").unwrap();
    let mut events = core.subscribe();
    let mut awake = async || {
        let changed = async {
            loop {
                if let CoreEvent::DownloadActivityChanged { downloading } =
                    events.recv().await.unwrap()
                {
                    break downloading;
                }
            }
        };
        tokio::time::timeout(Duration::from_secs(10), changed).await
    };

    core.upload_sinks
        .enqueue_for_file("g", movie, "movie.bin".into(), None, "http", None, true)
        .await;
    assert_eq!(awake().await, Ok(true));
    core.stop_engine().await.unwrap();
    assert_eq!(awake().await, Ok(false));
    core.start_engine().await.unwrap();
    assert_eq!(awake().await, Ok(true));
    let jobs = core.list_upload_jobs().await;
    core.cancel_upload_job(jobs[0]["id"].as_str().unwrap())
        .await
        .unwrap();
    assert_eq!(awake().await, Ok(false));
    let _ = core.stop_engine().await;
}
