use super::*;
use crate::facade::test_support::core_open_to_websites;
use crate::ENGINE_TESTS;
use risuko_engine::engine::stats::DownloadStatsStore;

#[test]
fn task_views_move_the_tasks_and_keep_their_order() {
    let task = |gid: &str, status: &str| json!({ "gid": gid, "status": status });
    let gids = |tasks: &[Value]| -> Vec<String> {
        tasks
            .iter()
            .map(|t| t["gid"].as_str().unwrap().to_string())
            .collect()
    };
    let lists = || {
        (
            vec![task("a", "active")],
            vec![task("w", "waiting"), task("p", "paused")],
            vec![json!({ "gid": "s", "status": "scheduled", "startAt": "1" })],
            vec![task("c", "complete"), task("e", "error")],
        )
    };
    for (view, expected) in [
        (TaskViewFilter::All, vec!["a", "w", "p", "s", "c", "e"]),
        (TaskViewFilter::Active, vec!["a"]),
        (TaskViewFilter::Waiting, vec!["w", "p"]),
        (TaskViewFilter::Scheduled, vec!["s"]),
        (TaskViewFilter::Completed, vec!["c"]),
        (TaskViewFilter::Stopped, vec!["e"]),
    ] {
        let (active, waiting, scheduled, stopped) = lists();
        let before: Vec<*const u8> = [&active, &waiting, &scheduled, &stopped]
            .into_iter()
            .flatten()
            .map(|t| t["gid"].as_str().unwrap().as_ptr())
            .collect();
        let (counts, tasks) = arrange_task_view(view, active, waiting, scheduled, stopped);
        assert_eq!(gids(&tasks), expected);
        assert!(tasks
            .iter()
            .all(|t| before.contains(&t["gid"].as_str().unwrap().as_ptr())));
        assert_eq!(
            [
                counts.all,
                counts.active,
                counts.waiting,
                counts.paused,
                counts.scheduled,
                counts.missed,
                counts.completed,
                counts.stopped
            ],
            [6, 1, 2, 1, 1, 1, 1, 1]
        );
    }
}

#[tokio::test]
async fn a_batch_of_adds_shares_session_saves() {
    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (core, _) = core_open_to_websites(&tmp).await;
    core.start_engine().await.unwrap();
    let session = core.paths.config_dir.join(engine::SESSION_FILENAME);
    let saved = || std::fs::read_to_string(&session).unwrap_or_default();
    let options = json!({ "pause": "true", "dir": tmp.path().to_string_lossy() });

    let add = |name: &str| {
        let uri = format!("http://127.0.0.1:1/{name}");
        core.add_uri(vec![uri], None, Some(options.clone()))
    };
    core.add_batch(async {
        add("first.bin").await.unwrap();
        assert!(!saved().contains("first.bin"));
        // A slow batch must not lose what it has added if the app is killed
        while !saved().contains("first.bin") {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        add("second.bin").await.unwrap();
    })
    .await;

    assert!(saved().contains("first.bin") && saved().contains("second.bin"));
    let _ = core.stop_engine().await;
}

#[test]
fn a_batch_handles_running_tasks_after_the_queued_ones() {
    let gids = ["run1", "wait1", "run2", "wait2"].map(String::from);
    let active = json!([{ "gid": "run1" }, { "gid": "run2" }, { "gid": "other" }]);
    assert_eq!(
        running_last(&gids, &active),
        ["wait1", "wait2", "run1", "run2"]
    );
}

#[test]
fn missed_schedules_respects_flag_and_five_minute_grace_window() {
    let now = 1_700_000_500u64;
    assert!(is_missed_schedule_task(
        &json!({ "scheduleMissed": true, "startAt": (now - 10).to_string() }),
        now
    ));
    assert!(!is_missed_schedule_task(
        &json!({ "scheduleMissed": false, "startAt": (now - 600).to_string() }),
        now
    ));
    assert!(!is_missed_schedule_task(
        &json!({ "startAt": (now - 120).to_string() }),
        now
    ));
    assert!(!is_missed_schedule_task(
        &json!({ "startAt": (now + 120).to_string() }),
        now
    ));
    assert!(is_missed_schedule_task(
        &json!({ "startAt": (now - 301).to_string() }),
        now
    ));
}

#[test]
fn pending_starts_leave_out_only_missed_schedules() {
    let now = 1_700_000_500u64;
    let tasks = [
        json!({ "startAt": (now + 7200).to_string() }),
        json!({ "startAt": (now - 120).to_string() }),
        json!({ "startAt": (now - 60).to_string(), "scheduleMissed": true }),
        json!({ "startAt": (now + 3600).to_string() }),
        json!({}),
    ];
    assert_eq!(
        pending_starts(&tasks, now),
        [now - 120, now + 3600, now + 7200]
    );
}

#[test]
fn infer_magnet_name_uses_metadata_or_display_name() {
    let single = vec![engine::torrent::TorrentFileInfo {
        index: 0,
        torrent_index: 0,
        path: "ubuntu.iso".into(),
        length: 100,
    }];
    assert_eq!(
        infer_magnet_name(
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
            &single
        )
        .as_deref(),
        Some("ubuntu.iso")
    );

    let multi = vec![
        engine::torrent::TorrentFileInfo {
            index: 0,
            torrent_index: 0,
            path: "Album/01.flac".into(),
            length: 10,
        },
        engine::torrent::TorrentFileInfo {
            index: 1,
            torrent_index: 1,
            path: "Album/02.flac".into(),
            length: 10,
        },
    ];
    assert_eq!(
        infer_magnet_name(
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=My%20Release",
            &multi
        )
        .as_deref(),
        Some("My Release")
    );
    assert_eq!(
        infer_magnet_name(
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
            &multi
        )
        .as_deref(),
        Some("Album")
    );
}

#[tokio::test]
async fn a_check_of_the_files_reports_what_it_found() {
    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (core, _) = core_open_to_websites(&tmp).await;
    let movie = tmp.path().join("movie.bin");
    let content = vec![7u8; 300_000];
    std::fs::write(&movie, &content).unwrap();
    let request = json!({
        "path": movie,
        "outputDir": tmp.path(),
        "version": "v1",
        "pieceLength": 16_384,
    });
    let request = serde_json::from_value(request).unwrap();
    let torrent = core.create_torrent("made".into(), request, |_| {});
    let torrent = torrent.await.unwrap().output;
    let options = json!({ "pause": "true", "dir": tmp.path(), "keep-seeding": "false" });
    let added = core.add_torrent_files(vec![torrent], Some(options)).await;
    let gid = added.unwrap().remove(0).gid.unwrap();
    let mut events = core.subscribe();
    let mut result = async || {
        core.check_task_files(&gid).await.unwrap();
        let result = async {
            loop {
                match events.recv().await.unwrap() {
                    CoreEvent::FilesChecked(found) => {
                        break (found.name, found.missing, found.paused)
                    }
                    CoreEvent::DownloadComplete { .. } => break ("done".into(), 0, false),
                    _ => {}
                }
            }
        };
        let result = tokio::time::timeout(Duration::from_secs(20), result).await;
        result.expect("the check said nothing")
    };
    let mut damaged = content.clone();
    damaged[40_000] = 0;
    let name = || "movie.bin".to_string();

    std::fs::write(&movie, &damaged).unwrap();
    assert_eq!(result().await, (name(), 16_384, true));
    let found = |store: &DownloadStatsStore| store.baselines[&gid].completed_length;
    assert_eq!(core.stats.with_store(found).await, 300_000 - 16_384);
    std::fs::write(&movie, &content).unwrap();
    assert_eq!(result().await, ("done".into(), 0, false));
    assert_eq!(result().await, (name(), 0, false));
    std::fs::write(&movie, &damaged).unwrap();
    assert_eq!(result().await, (name(), 16_384, false));
    let _ = core.stop_engine().await;
}

#[test]
fn infers_out_name_from_uri() {
    assert_eq!(
        infer_out_from_uri("https://example.com/files/my%20archive.zip?token=1"),
        "my archive.zip"
    );
    let fallback = infer_out_from_uri("https://example.com/download?id=42");
    assert!(fallback.starts_with("download-"));
    assert_eq!(fallback.len(), "download-".len() + 8);
}

#[tokio::test]
async fn fast_paused_check_does_not_count_disk_bytes_or_leave_stale_checked_entry() {
    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (core, _) = core_open_to_websites(&tmp).await;
    let movie = tmp.path().join("movie.bin");
    let content = vec![7u8; 300_000];
    std::fs::write(&movie, &content).unwrap();
    let request = serde_json::from_value(json!({
        "path": movie,
        "outputDir": tmp.path(),
        "version": "v1",
        "pieceLength": 16_384,
    }))
    .unwrap();
    let torrent = core
        .create_torrent("fast-check".into(), request, |_| {})
        .await
        .unwrap()
        .output;
    let options = json!({ "pause": "true", "dir": tmp.path(), "keep-seeding": "false" });
    let gid = core
        .add_torrent_files(vec![torrent], Some(options))
        .await
        .unwrap()
        .remove(0)
        .gid
        .unwrap();

    let mut damaged = content.clone();
    damaged[40_000] = 0;
    std::fs::write(&movie, &damaged).unwrap();

    let mut events = core.subscribe_lossless();
    core.check_task_files(&gid).await.unwrap();
    let checked = tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            if let Some(CoreEvent::FilesChecked(found)) = events.recv().await {
                if found.gid == gid {
                    break found;
                }
            }
        }
    })
    .await
    .expect("check event missing");
    assert!(checked.paused);
    assert_eq!(checked.missing, 16_384);

    let monthly_total = async || {
        core.stats
            .with_store(|store| {
                store
                    .monthly
                    .values()
                    .flat_map(std::collections::BTreeMap::values)
                    .copied()
                    .sum::<u64>()
            })
            .await
    };
    assert_eq!(monthly_total().await, 0);
    let baseline = core
        .stats
        .with_store(|store| store.baselines[&gid].completed_length)
        .await;
    assert_eq!(baseline, 300_000 - 16_384);

    core.policies
        .record_active_samples(&[json!({
            "gid": gid,
            "kind": "torrent",
            "totalLength": "300000",
            "completedLength": "300000",
        })])
        .await;
    core.policies.flush_stats().await;
    assert_eq!(monthly_total().await, 16_384);

    core.policies
        .record_active_samples(&[json!({
            "gid": "missing-gid",
            "kind": "http",
            "totalLength": "100",
            "completedLength": "50",
        })])
        .await;
    core.policies.flush_stats().await;
    assert!(core.check_task_files("missing-gid").await.is_err());
    core.policies
        .record_active_samples(&[json!({
            "gid": "missing-gid",
            "kind": "http",
            "totalLength": "100",
            "completedLength": "80",
        })])
        .await;
    core.policies.flush_stats().await;
    assert_eq!(monthly_total().await, 16_384 + 30);

    core.stats.clear().await.unwrap();
    core.policies
        .record_active_samples(&[json!({
            "gid": gid,
            "kind": "torrent",
            "totalLength": "300000",
            "completedLength": "100000",
        })])
        .await;
    core.policies.flush_stats().await;
    assert_eq!(monthly_total().await, 0);
    core.policies.handle_engine_event(
        &core.runtime_handle(),
        "engine:bt-files-checked",
        json!({ "gid": gid, "missing": 16_384, "paused": true }),
    );
    let checked_again = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Some(CoreEvent::FilesChecked(found)) = events.recv().await {
                if found.gid == gid {
                    break found;
                }
            }
        }
    })
    .await
    .expect("rpc check event missing");
    assert!(checked_again.paused);
    assert_eq!(monthly_total().await, 0);
    let _ = core.stop_engine().await;
}
