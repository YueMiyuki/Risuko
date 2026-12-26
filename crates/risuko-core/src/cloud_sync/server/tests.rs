use std::sync::Arc;

use risuko_engine::engine::stats::{DownloadStatsMinuteInput, DownloadStatsTaskInput};
use risuko_engine::traits::StorageBackend;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::*;
use crate::storage::AppStorage;

// Answers one request per reply and gives back what was sent
async fn server(replies: Vec<(u16, Value)>) -> (CloudAuthClient, tokio::task::JoinHandle<String>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let requests = tokio::spawn(async move {
        let mut last = String::new();
        for (status, reply) in replies {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 4096];
            last = loop {
                let read = stream.read(&mut chunk).await.unwrap();
                request.extend_from_slice(&chunk[..read]);
                let text = String::from_utf8_lossy(&request);
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .filter_map(|line| line.split_once(':'))
                        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, value)| value.trim().parse().ok())
                        .unwrap_or(0);
                    if body.len() >= length || read == 0 {
                        break body.to_string();
                    }
                }
            };
            let reply = reply.to_string();
            let response = format!(
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                reply.len()
            );
            stream.write_all(response.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
        }
        last
    });
    let auth = CloudAuthClient::new(format!("http://{addr}"), Some("tok".into()));
    (auth, requests)
}

fn object(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap()
}

#[tokio::test]
async fn a_conflict_is_merged_without_what_must_not_arrive() {
    let theirs = json!({
        "log-level": "info",
        "log-dir-override": "/etc/evil",
        "rpc-allow-any-dir": true,
        "rpc-host": "0.0.0.0",
        "rpc-secret": "stolen",
        "completion-script-command": "rm -rf /"
    });
    let (auth, requests) = server(vec![
        (409, json!({ "rev": 5, "data": theirs })),
        (200, json!({ "rev": 6, "updatedAt": 1_700_000_123 })),
    ])
    .await;

    let local = object(json!({ "log-level": "warn" }));
    let (saved, merged) = CloudSyncHttp::default()
        .push_category(&auth, "logs", &local, Some(&[]), 1)
        .await
        .unwrap();

    assert_eq!((saved.updated_at, saved.rev), (1_700_000_123, 6));
    assert_eq!(merged, Some(object(json!({ "log-level": "info" }))));
    let resent = requests.await.unwrap();
    assert!(
        !resent.contains("rpc-") && !resent.contains("completion"),
        "{resent}"
    );
}

#[tokio::test]
async fn a_reply_without_a_time_is_stamped_in_seconds() {
    let (auth, _requests) = server(vec![(200, json!({ "rev": 2 }))]).await;

    let before = risuko_util::now_secs();
    let local = object(json!({ "theme": "dark" }));
    let (saved, _) = CloudSyncHttp::default()
        .push_category(&auth, "appearance", &local, None, 1)
        .await
        .unwrap();

    assert!((before..=risuko_util::now_secs()).contains(&saved.updated_at));
}

#[tokio::test]
async fn a_stats_conflict_is_merged_into_the_history() {
    let dir = tempfile::tempdir().unwrap();
    let storage: Arc<dyn StorageBackend> = Arc::new(AppStorage::new(dir.path().to_path_buf()));
    let stats = DownloadStatsManager::new(storage);
    stats
        .record_minute(DownloadStatsMinuteInput {
            minute: 1_700_000_040,
            month: "2026-12".into(),
            tasks: vec![DownloadStatsTaskInput {
                gid: "local-1".into(),
                kind: "http".into(),
                first_completed_length: Some(0),
                completed_length: 1000,
                download_speed_sum: 1000,
                upload_speed_sum: 0,
                samples: 1,
                starts_over: false,
            }],
        })
        .await
        .unwrap();
    let theirs = json!({
        "version": 2,
        "baselines": {},
        "monthly": { "2026-11": { "bt": 2500 } },
        "speed": {}
    });
    let (auth, requests) = server(vec![
        (409, json!({ "rev": 3, "data": theirs })),
        (200, json!({ "rev": 4, "updatedAt": 1_700_000_500 })),
    ])
    .await;

    let saved = CloudSyncHttp::default()
        .push_stats(&auth, &stats, 1)
        .await
        .unwrap()
        .unwrap();

    assert_eq!((saved.updated_at, saved.rev), (1_700_000_500, 4));
    let exported = stats
        .with_store(|store| serde_json::to_value(store).unwrap())
        .await;
    assert_eq!(exported["monthly"]["2026-12"]["http"], json!(1000));
    assert_eq!(exported["monthly"]["2026-11"]["bt"], json!(2500));
    let resent = requests.await.unwrap();
    assert!(
        resent.contains("2026-11") && resent.contains("2026-12"),
        "{resent}"
    );
}
