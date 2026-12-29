use std::collections::BTreeMap;

use risuko_engine::engine::events::EngineEvent;
use risuko_engine::engine::policy::RetryRules;
use risuko_engine::engine::task::TaskKind;
use serde_json::json;

use super::low_speed::{LowSpeed, LowSpeedRules};
use super::sample::Sample;
use super::traffic::Traffic;
use super::*;
use crate::storage::AppStorage;
use crate::ENGINE_TESTS;

fn policies_with(settings: Value) -> (tempfile::TempDir, Arc<Policies>) {
    let tmp = tempfile::tempdir().unwrap();
    let mut config = ConfigManager::with_dir(tmp.path().join("config")).unwrap();
    config
        .set_user_config_map(settings.as_object().unwrap())
        .unwrap();
    let storage = Arc::new(AppStorage::new(tmp.path().join("data")));
    let policies = Policies::new(
        Arc::new(Mutex::new(config)),
        Arc::new(DownloadStatsManager::new(storage)),
        &tmp.path().join("config"),
        &Handle::current(),
    );
    (tmp, policies)
}

fn sample(gid: &str, kind: TaskKind) -> Sample {
    Sample {
        gid: gid.into(),
        kind,
        is_seeding: false,
        is_checking: false,
        total: 1000,
        completed: 0,
        download_speed: 0,
        upload_speed: 0,
    }
}

fn torrent(completed: u64) -> Sample {
    Sample {
        completed,
        ..sample("g", TaskKind::Torrent)
    }
}

#[tokio::test]
async fn the_device_stays_awake_only_while_something_can_happen() {
    let start = Instant::now();
    let at = |minute: u64| start + Duration::from_secs(minute * 60);
    let seed = |upload_speed| Sample {
        is_seeding: true,
        upload_speed,
        ..torrent(1000)
    };
    let mut seeding = Traffic::default();
    assert!(!seeding.is_moving(&[seed(0)], 0, at(0), false));
    assert!(seeding.is_moving(&[seed(9)], 0, at(1), false));
    assert!(!seeding.is_moving(&[seed(0)], 0, at(2), false));

    let alone = [torrent(0)];
    let mut computer = Traffic::default();
    assert!(computer.is_moving(&alone, 0, at(0), false));
    assert!(computer.is_moving(&alone, 0, at(60), false));
    let mut phone = Traffic::default();
    assert!(phone.is_moving(&alone, 1, at(0), true));
    assert!(phone.is_moving(&alone, 0, at(14), true));
    assert!(!phone.is_moving(&alone, 0, at(15), true));
    let checking = Sample {
        is_checking: true,
        ..torrent(0)
    };
    assert!(phone.is_moving(&[checking], 0, at(16), true));
    assert!(phone.is_moving(&[], 1, at(17), true));
    assert!(!phone.is_moving(&[], 1, at(18), true));
}

#[tokio::test]
async fn a_slow_download_starts_again_after_some_strikes() {
    let settings = json!({ "auto-detect-low-speed-tasks": true, "low-speed-strike-threshold": 2 });
    let rules = || LowSpeedRules::from_config(settings.as_object().unwrap());
    let start = Instant::now();
    let mut low_speed = LowSpeed::default();
    let mut find = |tasks: &[Sample], second| {
        low_speed.find(rules(), tasks, start + Duration::from_secs(second))
    };
    let slow = [sample("http", TaskKind::Http), torrent(0)];
    assert!(find(&slow, 0).is_empty());
    assert_eq!(find(&slow, 1), ["http"]);
    for second in 2..31 {
        assert!(find(&slow, second).is_empty());
    }
    assert_eq!(find(&slow, 31), ["http"]);
    assert!(LowSpeedRules::from_config(&Map::new()).is_none());
}

#[tokio::test]
async fn files_found_by_a_check_do_not_count_as_downloaded() {
    let (_tmp, policies) = policies_with(json!({}));
    let recorder = &policies.recorder;
    let received = async || {
        recorder.flush().await;
        let months = recorder.stats.with_store(|store| store.monthly.clone());
        let months = months.await.into_values();
        months.flat_map(BTreeMap::into_values).sum::<u64>()
    };
    let magnet = Sample {
        total: 0,
        ..torrent(0)
    };
    for sample in [magnet, torrent(100), torrent(150)] {
        recorder.record(&[sample]).await;
    }
    assert_eq!(received().await, 50);

    recorder.record(&[torrent(170)]).await;
    for read in [0, 800] {
        let checking = Sample {
            is_checking: true,
            ..torrent(read)
        };
        recorder.record(&[checking]).await;
    }
    for completed in [800, 830] {
        recorder.record(&[torrent(completed)]).await;
    }
    assert_eq!(received().await, 50 + 20 + 30);

    recorder.count_anew(vec!["g".into()]).await;
    recorder.record(&[torrent(900)]).await;
    recorder.record(&[torrent(910)]).await;
    assert_eq!(received().await, 100 + 10);

    recorder.count_anew(vec!["g".into()]).await;
    recorder.cancel_count_anew("g");
    recorder.record(&[torrent(940)]).await;
    assert_eq!(received().await, 100 + 10 + 30);
}

#[tokio::test]
async fn running_tasks_never_push_out_each_others_speeds() {
    let (_tmp, policies) = policies_with(json!({}));
    let recorder = &policies.recorder;
    let tasks: Vec<Sample> = (0..250)
        .map(|i| sample(&format!("g{i}"), TaskKind::Http))
        .collect();
    recorder.record(&tasks).await;
    recorder.record(&tasks).await;
    let known = |gid: &str| recorder.speeds(gid).0.len();
    assert!(tasks.iter().all(|task| known(&task.gid) == 2));
    recorder.record(&[sample("new", TaskKind::Http)]).await;
    assert_eq!(known("new"), 1);
    assert_eq!(
        tasks.iter().filter(|task| known(&task.gid) > 0).count(),
        199
    );
}

#[tokio::test(start_paused = true)]
async fn a_burst_of_changes_is_told_once_and_a_retry_without_task_ends() {
    let _turn = ENGINE_TESTS.lock().await;
    let (_tmp, policies) = policies_with(json!({ "auto-retry": true }));
    let mut events = policies.subscribe();
    for _ in 0..100 {
        policies.refresh();
    }
    assert_eq!(events.recv().await, Some(CoreEvent::TaskListChanged));
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert!(events.try_recv().is_err());

    let rules = policies.user_config(RetryRules::from_config);
    assert!(lock(&policies.retries).plan("gone", &rules, Some("503")));
    policies.refresh();
    let expected = [
        CoreEvent::KeepAwake { awake: true },
        CoreEvent::TaskListChanged,
        CoreEvent::KeepAwake { awake: false },
        CoreEvent::TaskListChanged,
    ];
    for event in expected {
        assert_eq!(events.recv().await, Some(event));
    }
    assert_eq!(policies.pending_retries(), 0);
}

#[tokio::test]
async fn only_a_check_that_starts_a_download_holds_off_the_shutdown() {
    let _turn = ENGINE_TESTS.lock().await;
    let (_tmp, policies) = policies_with(json!({}));
    let mut events = policies.subscribe();
    for (missing, paused, is_download) in [(0, false, false), (7, true, false), (7, false, true)] {
        lock(&policies.marks).announced_seeders.insert("g".into());
        let countdown = tokio::spawn(std::future::pending::<()>());
        *lock(&policies.shutdown) = Some(countdown.abort_handle());
        policies.emit(AppEvent::Task(EngineEvent::BtFilesChecked {
            gid: "g".into(),
            missing,
            paused,
        }));
        while events.recv().await != Some(CoreEvent::TaskListChanged) {}
        assert_eq!(lock(&policies.shutdown).is_none(), is_download);
        let is_announced = lock(&policies.marks).announced_seeders.contains("g");
        assert_eq!(is_announced, missing == 0);
    }
}
