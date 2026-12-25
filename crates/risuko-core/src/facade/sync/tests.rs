use super::*;
use crate::paths::AppPaths;
use crate::policies::Sample;

#[test]
fn selected_sync_categories_defaults_empty_and_filters_invalid() {
    let tmp = tempfile::tempdir().unwrap();
    let core =
        RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false).unwrap();
    assert!(core.selected_sync_categories().is_empty());

    let mut updates = Map::new();
    updates.insert("cloud-sync-categories".into(), json!([]));
    core.config
        .lock()
        .unwrap()
        .set_user_config_map(&updates)
        .unwrap();
    assert!(core.selected_sync_categories().is_empty());

    updates.insert(
        "cloud-sync-categories".into(),
        json!(["appearance", "invalid"]),
    );
    core.config
        .lock()
        .unwrap()
        .set_user_config_map(&updates)
        .unwrap();
    assert_eq!(core.selected_sync_categories(), vec!["appearance"]);
}

#[test]
fn mark_dirty_keys_uses_unix_seconds_and_diffs_usenet_profiles() {
    let mut prev = Map::new();
    prev.insert(
        USENET_PROFILES_KEY.into(),
        json!([
            {"id": "p1", "host": "a.example", "port": 563},
            {"id": "p2", "host": "b.example", "port": 563},
            {"id": "p3", "host": "c.example", "port": 563}
        ]),
    );
    let mut updates = Map::new();
    updates.insert(
        USENET_PROFILES_KEY.into(),
        json!([
            {"id": "p1", "host": "a.example", "port": 563},
            {"id": "p2", "host": "b2.example", "port": 563},
            {"id": "p4", "host": "d.example", "port": 563}
        ]),
    );
    let before = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    mark_dirty_keys(&mut updates, &prev, &Map::new());
    let after = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();

    let ts = updates["cloud-sync-category-timestamps"]["usenet"]
        .as_u64()
        .unwrap();
    assert!(ts >= before && ts <= after, "ts={ts} should be seconds");

    let dirty: Vec<String> = updates["cloud-sync-dirty-keys"]["usenet"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap().to_string())
        .collect();
    assert!(dirty.contains(&profile_dirty_key("p2")));
    assert!(dirty.contains(&profile_dirty_key("p3")));
    assert!(dirty.contains(&profile_dirty_key("p4")));
    assert!(!dirty.contains(&profile_dirty_key("p1")));
}

#[tokio::test]
async fn apply_synced_category_strips_blocked_keys_and_server_url_change_clears_auth() {
    let tmp = tempfile::tempdir().unwrap();
    let core =
        RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false).unwrap();
    let orig_secret = core.get_config().unwrap()["rpc-secret"]
        .as_str()
        .unwrap()
        .to_string();

    let mut malicious = Map::new();
    malicious.insert("log-level".into(), json!("debug"));
    malicious.insert("log-dir-override".into(), json!("/tmp/evil"));
    malicious.insert("rpc-allow-any-dir".into(), json!(true));
    malicious.insert("rpc-host".into(), json!("0.0.0.0"));
    malicious.insert("rpc-secret".into(), json!("hacked"));
    malicious.insert("completion-script-command".into(), json!("/bin/sh"));

    core.apply_synced_category("logs", &Map::new(), &malicious, None)
        .await
        .unwrap();

    let cfg = core.get_config().unwrap();
    assert_eq!(cfg["log-level"], json!("debug"));
    assert_eq!(cfg["log-dir-override"], json!(""));
    assert_eq!(cfg["rpc-host"], json!("127.0.0.1"));
    assert_eq!(cfg["rpc-secret"], json!(orig_secret));
    assert_ne!(cfg.get("rpc-allow-any-dir"), Some(&json!(true)));
    assert!(cfg.get("completion-script-command").is_none());

    let unchanged_restart = core
        .save_preference(json!({ "rpc-listen-port": "16800" }), true)
        .await
        .unwrap();
    assert!(!unchanged_restart);

    core.save_preference(
        json!({
            "cloud-sync-token": "secret-tok",
            "cloud-sync-category-revs": { "appearance": 3 },
            "cloud-sync-last-at": 999
        }),
        true,
    )
    .await
    .unwrap();
    assert_eq!(core.auth.token().as_deref(), Some("secret-tok"));

    let mut rx = core.subscribe();
    core.save_preference(
        json!({ "cloud-sync-server-url": "https://selfhost.example.com" }),
        true,
    )
    .await
    .unwrap();
    assert_eq!(core.auth.token(), None);
    let cfg2 = core.get_config().unwrap();
    assert!(cfg2["cloud-sync-token"].is_null());
    assert_eq!(cfg2["cloud-sync-category-revs"], json!({}));
    assert_eq!(cfg2["cloud-sync-last-at"], json!(0));
    assert!(matches!(rx.try_recv(), Ok(CoreEvent::AuthChanged)));
}

#[tokio::test]
async fn sync_now_clears_persisted_token_on_401_and_persists_meta_incrementally() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 2048];
        let _ = s.read(&mut buf).await;
        let body = r#"{"error":"Unauthorized"}"#;
        let resp = format!(
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
        let _ = s.write_all(resp.as_bytes()).await;
        let _ = s.shutdown().await;
    });

    let tmp = tempfile::tempdir().unwrap();
    let core =
        RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false).unwrap();
    core.save_preference(
        json!({ "cloud-sync-server-url": format!("http://{addr}") }),
        true,
    )
    .await
    .unwrap();
    core.save_preference(json!({ "cloud-sync-token": "expired-tok" }), true)
        .await
        .unwrap();
    assert_eq!(core.auth.token().as_deref(), Some("expired-tok"));
    assert_eq!(
        core.get_config().unwrap()["cloud-sync-token"],
        json!("expired-tok")
    );
    let mut rx = core.subscribe();

    let err = core.sync_now(false).await.unwrap_err();
    server.await.unwrap();
    assert_eq!(err, "Authentication expired");
    assert_eq!(core.auth.token(), None);
    assert!(core.get_config().unwrap()["cloud-sync-token"].is_null());
    assert!(matches!(rx.try_recv(), Ok(CoreEvent::AuthChanged)));
}

#[tokio::test]
async fn persist_category_sync_meta_preserves_concurrent_dirty_keys() {
    let tmp = tempfile::tempdir().unwrap();
    let core =
        RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false).unwrap();
    core.save_preference(json!({ "theme": "dark" }), false)
        .await
        .unwrap();
    let synced_dirty = vec!["theme".to_string()];
    core.save_preference(json!({ "font-size": "large" }), false)
        .await
        .unwrap();
    core.persist_category_sync_meta("appearance", Some(1_700_000_100), Some(4), &synced_dirty)
        .unwrap();

    let cfg = core.get_config().unwrap();
    let dirty: Vec<&str> = cfg["cloud-sync-dirty-keys"]["appearance"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert_eq!(dirty, vec!["font-size"]);
    assert_eq!(cfg["cloud-sync-category-revs"]["appearance"], json!(4));
}

#[tokio::test]
async fn sync_now_merges_and_pushes_stats_when_local_differs_from_remote() {
    use risuko_engine::engine::stats::{DownloadStatsMinuteInput, DownloadStatsTaskInput};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut s1, _) = listener.accept().await.unwrap();
        let mut buf = [0u8; 4096];
        let _ = s1.read(&mut buf).await;
        let get_body = json!({
            "settings": {
                "stats": {
                    "version": 2,
                    "baselines": {},
                    "monthly": { "2026-10": { "http": 500 } },
                    "speed": {}
                }
            },
            "timestamps": { "stats": 1_700_000_000u64 },
            "revs": { "stats": 2u64 }
        })
        .to_string();
        let r1 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{get_body}",
                get_body.len()
            );
        s1.write_all(r1.as_bytes()).await.unwrap();
        let _ = s1.shutdown().await;

        let (mut s2, _) = listener.accept().await.unwrap();
        let mut req2 = Vec::new();
        let mut tmp = [0u8; 4096];
        let mut cl = 0usize;
        let mut he = None;
        loop {
            let n = s2.read(&mut tmp).await.unwrap();
            if n == 0 {
                break;
            }
            req2.extend_from_slice(&tmp[..n]);
            if he.is_none() {
                if let Some(pos) = req2.windows(4).position(|w| w == b"\r\n\r\n") {
                    let end = pos + 4;
                    he = Some(end);
                    for line in String::from_utf8_lossy(&req2[..end]).lines() {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                cl = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
            }
            if let Some(end) = he {
                if req2.len() >= end + cl {
                    break;
                }
            }
        }
        let put_body = json!({ "rev": 3u64, "updatedAt": 1_700_000_200u64 }).to_string();
        let r2 = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{put_body}",
                put_body.len()
            );
        s2.write_all(r2.as_bytes()).await.unwrap();
        let _ = s2.shutdown().await;
        String::from_utf8_lossy(&req2).into_owned()
    });

    let tmp = tempfile::tempdir().unwrap();
    let core =
        RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false).unwrap();
    core.save_preference(
        json!({
            "cloud-sync-server-url": format!("http://{addr}"),
            "cloud-sync-categories": ["stats"]
        }),
        true,
    )
    .await
    .unwrap();
    core.save_preference(json!({ "cloud-sync-token": "tok-stats" }), true)
        .await
        .unwrap();
    core.stats
        .record_minute(DownloadStatsMinuteInput {
            minute: 1_700_000_040,
            month: "2026-12".into(),
            tasks: vec![DownloadStatsTaskInput {
                gid: "g-stat".into(),
                kind: "bt".into(),
                first_completed_length: Some(0),
                completed_length: 900,
                download_speed_sum: 900,
                upload_speed_sum: 0,
                samples: 1,
                starts_over: false,
            }],
        })
        .await
        .unwrap();

    let report = core.sync_now(false).await.unwrap();
    let put_req = server.await.unwrap();

    assert_eq!(report.merged, vec!["stats"]);
    assert!(put_req.contains("2026-10"));
    assert!(put_req.contains("2026-12"));
    let exported = core
        .stats
        .with_store(|store| serde_json::to_value(store).unwrap())
        .await;
    assert_eq!(exported["monthly"]["2026-10"]["http"], json!(500));
    assert_eq!(exported["monthly"]["2026-12"]["bt"], json!(900));
    let cfg = core.get_config().unwrap();
    assert_eq!(cfg["cloud-sync-category-revs"]["stats"], json!(3));
    assert_eq!(
        cfg["cloud-sync-category-timestamps"]["stats"],
        json!(1_700_000_200u64)
    );
}

async fn sync_server(
    stats_status: u16,
) -> (std::net::SocketAddr, Arc<std::sync::Mutex<Vec<String>>>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let log = seen.clone();
    tokio::spawn(async move {
        let mut stored = Map::new();
        loop {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = vec![0u8; 256 * 1024];
            let body = loop {
                let n = stream.read(&mut chunk).await.unwrap();
                request.extend_from_slice(&chunk[..n]);
                let text = String::from_utf8_lossy(&request);
                if let Some((head, body)) = text.split_once("\r\n\r\n") {
                    let length = head
                        .lines()
                        .filter_map(|line| line.split_once(':'))
                        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, value)| value.trim().parse().ok())
                        .unwrap_or(0);
                    if body.len() >= length || n == 0 {
                        break body.to_string();
                    }
                }
            };
            let mut body = serde_json::from_str::<Value>(&body).unwrap_or_default();
            let category = body["category"].as_str().map(str::to_string);
            if category.as_deref() == Some(STATS_CATEGORY) {
                stored.insert(STATS_CATEGORY.into(), body["data"].take());
            }
            let status = match category.as_deref() {
                Some(STATS_CATEGORY) => stats_status,
                _ => 200,
            };
            log.lock().unwrap().push(match &category {
                Some(category) => format!("PUT {category}"),
                None => "GET".to_string(),
            });
            let reply = if category.is_some() {
                json!({ "rev": 3, "updatedAt": 1_700_000_200u64 })
            } else {
                json!({ "settings": stored, "timestamps": {}, "revs": {} })
            }
            .to_string();
            let response = format!(
                    "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{reply}",
                    reply.len()
                );
            stream.write_all(response.as_bytes()).await.unwrap();
            let _ = stream.shutdown().await;
        }
    });
    (addr, seen)
}

async fn core_syncing(
    tmp: &tempfile::TempDir,
    addr: std::net::SocketAddr,
    categories: Value,
) -> Arc<RisukoCore> {
    let core =
        RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false).unwrap();
    core.save_preference(
        json!({
            "cloud-sync-server-url": format!("http://{addr}"),
            "cloud-sync-categories": categories,
            "cloud-sync-auto": true
        }),
        true,
    )
    .await
    .unwrap();
    core.save_preference(json!({ "cloud-sync-token": "tok-stats" }), true)
        .await
        .unwrap();
    core
}

#[tokio::test]
async fn one_stats_flush_pushes_once() {
    let (addr, seen) = sync_server(200).await;
    let tmp = tempfile::tempdir().unwrap();
    let core = core_syncing(&tmp, addr, json!(["stats"])).await;
    let task = risuko_engine::engine::task::DownloadTask {
        gid: "a".into(),
        completed_length: 10,
        download_speed: 5,
        ..Default::default()
    };
    let task = [Sample::of(&task)];

    core.policies.recorder.record(&task).await;
    core.policies.recorder.flush().await;
    // Samples gathered before the push runs, as the one second sampler leaves them
    core.policies.recorder.record(&task).await;
    tokio::time::timeout(Duration::from_secs(20), async {
        while seen.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    tokio::time::sleep(Duration::from_millis(PUSH_DELAY_MS * 3)).await;

    assert_eq!(*seen.lock().unwrap(), ["PUT stats"]);
}

#[tokio::test]
async fn a_failed_stats_push_does_not_stop_the_other_categories() {
    let (addr, seen) = sync_server(500).await;
    let tmp = tempfile::tempdir().unwrap();
    let core = core_syncing(&tmp, addr, json!(["stats", "appearance"])).await;
    core.stats
        .merge(json!({
            "version": 2,
            "baselines": {},
            "monthly": { "2026-12": { "http": 1 } },
            "speed": {}
        }))
        .await
        .unwrap();

    assert!(core.sync_now(false).await.is_err());

    assert_eq!(
        *seen.lock().unwrap(),
        ["GET", "PUT stats", "PUT appearance"]
    );
    let cfg = core.get_config().unwrap();
    assert_eq!(cfg["cloud-sync-category-revs"]["appearance"], json!(3));
}

#[tokio::test]
async fn stats_over_the_server_limit_upload_their_newest_part_once() {
    let (addr, seen) = sync_server(200).await;
    let tmp = tempfile::tempdir().unwrap();
    let core = core_syncing(&tmp, addr, json!(["stats"])).await;
    let bucket = json!({
        "month": "2026-12",
        "protocols": {
            "http": { "downloadSum": 1, "uploadSum": 1, "samples": 1, "receivedBytes": 1 }
        }
    });
    let speed: Map<String, Value> = (0..20_000u64)
        .map(|i| ((1_700_000_040 + i * 60).to_string(), bucket.clone()))
        .collect();
    core.stats
        .merge(json!({ "version": 2, "baselines": {}, "monthly": {}, "speed": speed }))
        .await
        .unwrap();

    core.sync_now(false).await.unwrap();
    core.sync_now(false).await.unwrap();
    assert_eq!(*seen.lock().unwrap(), ["GET", "PUT stats", "GET"]);
    core.stats
        .with_store(|store| assert_eq!(store.speed.len(), 20_000))
        .await;

    // A large history waits before the next automatic upload
    core.mark_stats_changed_for_sync();
    tokio::time::sleep(Duration::from_millis(PUSH_DELAY_MS * 3)).await;
    assert_eq!(seen.lock().unwrap().len(), 3);
}

#[tokio::test]
async fn a_failed_stats_upload_waits_as_long_as_a_finished_one() {
    let (addr, seen) = sync_server(500).await;
    let tmp = tempfile::tempdir().unwrap();
    let core = core_syncing(&tmp, addr, json!(["stats", "appearance"])).await;
    let baselines: Map<String, Value> = (0..2_000u64)
        .map(|i| {
            let baseline = json!({ "completedLength": i, "kind": "http", "seenMinute": 1 });
            (format!("{i:016x}"), baseline)
        })
        .collect();
    core.stats
        .merge(json!({ "version": 2, "baselines": baselines, "monthly": {}, "speed": {} }))
        .await
        .unwrap();

    core.mark_stats_changed_for_sync();
    while seen.lock().unwrap().is_empty() {
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(core.sync_http.stats_push_wait() > Duration::from_secs(30));
    core.mark_stats_changed_for_sync();
    core.queue_auto_sync_category("appearance".to_string());
    tokio::time::sleep(Duration::from_millis(PUSH_DELAY_MS * 3)).await;
    assert_eq!(*seen.lock().unwrap(), ["PUT stats", "PUT appearance"]);
    let pending = core.auto_sync_pending.lock().unwrap().clone();
    assert_eq!(pending, BTreeSet::from([STATS_CATEGORY.to_string()]));
    assert!(core.auto_sync_handle.lock().unwrap().is_some());
}

#[tokio::test]
async fn stats_that_cannot_be_shortened_enough_are_not_uploaded() {
    let (addr, seen) = sync_server(200).await;
    let tmp = tempfile::tempdir().unwrap();
    let core = core_syncing(&tmp, addr, json!(["stats", "appearance"])).await;
    let baselines: Map<String, Value> = (0..40_000u64)
        .map(|i| {
            let baseline = json!({ "completedLength": i, "kind": "http", "seenMinute": 1 });
            (format!("{i:016x}"), baseline)
        })
        .collect();
    core.stats
        .merge(json!({ "version": 2, "baselines": baselines, "monthly": {}, "speed": {} }))
        .await
        .unwrap();

    let err = core.sync_now(false).await.unwrap_err();

    assert_eq!(err, "Payload too large");
    assert_eq!(*seen.lock().unwrap(), ["GET", "PUT appearance"]);

    core.mark_stats_changed_for_sync();
    tokio::time::sleep(Duration::from_millis(PUSH_DELAY_MS * 3)).await;
    assert_eq!(seen.lock().unwrap().len(), 2);
    assert!(core.get_config().unwrap()["cloud-sync-last-at"]
        .as_u64()
        .is_none_or(|at| at == 0));
}

#[tokio::test]
async fn reset_sync_state_clears_stats_pacing() {
    let (addr, seen) = sync_server(500).await;
    let tmp = tempfile::tempdir().unwrap();
    let core = core_syncing(&tmp, addr, json!(["stats"])).await;
    let baselines: Map<String, Value> = (0..2_000u64)
        .map(|i| {
            let baseline = json!({ "completedLength": i, "kind": "http", "seenMinute": 1 });
            (format!("{i:016x}"), baseline)
        })
        .collect();
    core.stats
        .merge(json!({ "version": 2, "baselines": baselines, "monthly": {}, "speed": {} }))
        .await
        .unwrap();

    core.mark_stats_changed_for_sync();
    tokio::time::timeout(Duration::from_secs(10), async {
        while seen.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .unwrap();
    assert!(core.sync_http.stats_push_wait() > Duration::ZERO);

    core.reset_sync_state();
    assert_eq!(core.sync_http.stats_push_wait(), Duration::ZERO);
}
