use super::files::{LIVE_KEY, MAIN_KEY};
use super::*;
use crate::traits::FileStorage;
use serde::Deserialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use tempfile::TempDir;

const DAY: i64 = 24 * 60 * 60;
const PART_SECS: i64 = 30 * DAY;
const BASE: i64 = 656 * PART_SECS;

fn part_key(part: i64) -> String {
    format!("download_history_speed_{part}")
}

fn file_storage(dir: &TempDir) -> Arc<dyn StorageBackend> {
    Arc::new(FileStorage::new(dir.path().to_path_buf()))
}

fn at(minute: i64, tasks: Vec<DownloadStatsTaskInput>) -> DownloadStatsMinuteInput {
    DownloadStatsMinuteInput {
        minute,
        month: "2023-11".to_string(),
        tasks,
    }
}

fn stored(storage: &dyn StorageBackend, key: &str) -> Value {
    storage.load(key).unwrap().unwrap()["data"].clone()
}

async fn as_json(mgr: &DownloadStatsManager) -> Value {
    mgr.with_store(|store| serde_json::to_value(store).unwrap())
        .await
}

async fn whole_view(mgr: &DownloadStatsManager) -> Value {
    let view = mgr
        .query(DownloadStatsQuery {
            start: 0,
            end: i64::MAX,
            start_month: "1970-01".to_string(),
            end_month: "9999-12".to_string(),
        })
        .await
        .unwrap();
    serde_json::to_value(view).unwrap()
}

fn bucket_json(download_sum: u64, received: u64) -> Value {
    json!({
        "month": "2023-11",
        "protocols": {
            "http": {
                "downloadSum": download_sum,
                "uploadSum": 0,
                "samples": 2,
                "receivedBytes": received
            }
        }
    })
}

fn keys(storage: &dyn StorageBackend, key: &str) -> Vec<String> {
    stored(storage, key)
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect()
}

fn minutes(list: &[i64]) -> Vec<String> {
    list.iter().map(i64::to_string).collect()
}

async fn record_at(mgr: &DownloadStatsManager, list: &[i64]) {
    for (step, &minute) in list.iter().enumerate() {
        let completed = 100 + 50 * step as u64;
        mgr.record_minute(at(minute, vec![task("a", completed, 10)]))
            .await
            .unwrap();
    }
}

async fn reloaded_view(storage: Arc<dyn StorageBackend>) -> Value {
    let mgr = DownloadStatsManager::new(storage);
    mgr.load_at(BASE + 2 * DAY).unwrap();
    whole_view(&mgr).await
}

struct CrashingStorage {
    inner: FileStorage,
    saves_left: std::sync::Mutex<usize>,
}

impl StorageBackend for CrashingStorage {
    fn load(&self, key: &str) -> Result<Option<Value>, String> {
        self.inner.load(key)
    }

    fn save(&self, key: &str, value: &Value) -> Result<(), String> {
        let mut left = self.saves_left.lock().unwrap();
        *left = left.checked_sub(1).ok_or("crashed")?;
        self.inner.save(key, value)
    }
}

#[tokio::test]
async fn a_crash_between_the_day_change_writes_loses_and_doubles_nothing() {
    let next = BASE + DAY;
    for writes_before_crash in 0..=3 {
        let dir = TempDir::new().unwrap();
        let crashing = Arc::new(CrashingStorage {
            inner: FileStorage::new(dir.path().to_path_buf()),
            saves_left: usize::MAX.into(),
        });
        let mgr = DownloadStatsManager::new(crashing.clone());
        record_at(&mgr, &[BASE, BASE + 60]).await;
        let before = whole_view(&mgr).await;

        *crashing.saves_left.lock().unwrap() = writes_before_crash;
        let saved = mgr.record_minute(at(next, vec![task("a", 250, 10)])).await;
        assert_eq!(saved.is_ok(), writes_before_crash == 3);

        let view = reloaded_view(file_storage(&dir)).await;
        let points = view["speed"].as_array().unwrap();
        assert_eq!(points[..2], before["speed"].as_array().unwrap()[..]);
        assert_eq!(points.len(), if writes_before_crash == 0 { 2 } else { 3 });

        *crashing.saves_left.lock().unwrap() = usize::MAX;
        mgr.record_minute(at(next + 60, vec![task("a", 300, 10)]))
            .await
            .unwrap();
        assert_eq!(
            reloaded_view(file_storage(&dir)).await,
            whole_view(&mgr).await
        );
    }
}

#[tokio::test]
async fn a_restart_picks_up_a_partition_the_main_record_missed() {
    let dir = TempDir::new().unwrap();
    let crashing = Arc::new(CrashingStorage {
        inner: FileStorage::new(dir.path().to_path_buf()),
        saves_left: usize::MAX.into(),
    });
    let mgr = DownloadStatsManager::new(crashing.clone());
    record_at(&mgr, &[BASE]).await;

    // Both interrupted before the main record, the first on a new partition
    *crashing.saves_left.lock().unwrap() = 3;
    assert!(mgr
        .record_minute(at(BASE + 30 * DAY, vec![task("a", 200, 10)]))
        .await
        .is_err());

    *crashing.saves_left.lock().unwrap() = usize::MAX;
    let mgr = DownloadStatsManager::new(crashing.clone());
    mgr.load_at(BASE + 30 * DAY).unwrap();
    *crashing.saves_left.lock().unwrap() = 2;
    assert!(mgr
        .record_minute(at(BASE + 31 * DAY, vec![task("a", 250, 10)]))
        .await
        .is_err());

    let view = reloaded_view(file_storage(&dir)).await;
    assert_eq!(view["speed"].as_array().unwrap().len(), 3);
}

struct BusyKeyStorage {
    inner: FileStorage,
    key: String,
    busy: std::sync::atomic::AtomicBool,
}

impl BusyKeyStorage {
    fn new(dir: &TempDir, key: String) -> Arc<Self> {
        Arc::new(Self {
            inner: FileStorage::new(dir.path().to_path_buf()),
            key,
            busy: true.into(),
        })
    }
}

impl StorageBackend for BusyKeyStorage {
    fn load(&self, key: &str) -> Result<Option<Value>, String> {
        let busy = &self.busy;
        if key == self.key && busy.swap(false, std::sync::atomic::Ordering::SeqCst) {
            return Err("in use by another process".to_string());
        }
        self.inner.load(key)
    }

    fn save(&self, key: &str, value: &Value) -> Result<(), String> {
        self.inner.save(key, value)
    }
}

#[tokio::test]
async fn a_partition_that_was_busy_at_start_keeps_its_days() {
    let dir = TempDir::new().unwrap();
    let storage = file_storage(&dir);
    let writer = DownloadStatsManager::new(storage.clone());
    record_at(&writer, &[BASE, BASE + DAY, BASE + 2 * DAY]).await;

    let mgr = DownloadStatsManager::new(BusyKeyStorage::new(&dir, part_key(656)));
    mgr.load_at(BASE + 2 * DAY).unwrap();
    record_at(&mgr, &[BASE + 30 * DAY]).await;

    let view = reloaded_view(storage).await;
    assert_eq!(view["speed"].as_array().unwrap().len(), 4);
}

#[tokio::test]
async fn a_live_day_that_was_busy_at_start_keeps_its_minutes() {
    for next in [BASE + 120, BASE + DAY] {
        let dir = TempDir::new().unwrap();
        let storage = file_storage(&dir);
        let writer = DownloadStatsManager::new(storage.clone());
        record_at(&writer, &[BASE, BASE + 60]).await;

        let busy = BusyKeyStorage::new(&dir, LIVE_KEY.to_string());
        let mgr = DownloadStatsManager::new(busy);
        mgr.load_at(BASE + 60).unwrap();
        record_at(&mgr, &[next]).await;

        let view = reloaded_view(storage).await;
        assert_eq!(view["speed"].as_array().unwrap().len(), 3);
    }
}

#[tokio::test]
async fn an_older_build_recording_keeps_the_live_day_and_clearing_drops_it() {
    let dir = TempDir::new().unwrap();
    let storage = file_storage(&dir);
    let writer = DownloadStatsManager::new(storage.clone());
    record_at(&writer, &[BASE, BASE + 60]).await;
    let before = whole_view(&writer).await;

    let mut main = stored(&*storage, MAIN_KEY);
    assert_eq!(main["speedLive"], json!(true));
    main.as_object_mut().unwrap().remove("speedLive");
    storage.save(MAIN_KEY, &json!({ "data": main })).unwrap();
    assert_eq!(reloaded_view(storage.clone()).await, before);

    storage
        .save(&part_key(656), &json!({ "data": {} }))
        .unwrap();
    storage
        .save(
            MAIN_KEY,
            &json!({"data": {"version": 2, "baselines": {}, "monthly": {}, "speed": {}, "speedParts": []}}),
        )
        .unwrap();
    assert_eq!(reloaded_view(storage).await["speed"], json!([]));
}

#[tokio::test]
async fn clear_empties_the_live_key() {
    let dir = TempDir::new().unwrap();
    let storage = file_storage(&dir);
    let mgr = DownloadStatsManager::new(storage.clone());

    record_at(&mgr, &[BASE, BASE + 60]).await;
    mgr.clear().await.unwrap();
    assert_eq!(stored(&*storage, LIVE_KEY), json!({}));
    assert!(stored(&*storage, MAIN_KEY).get("speedLive").is_none());
    assert_eq!(reloaded_view(storage.clone()).await["speed"], json!([]));

    record_at(&mgr, &[BASE + 120]).await;
    assert_eq!(keys(&*storage, LIVE_KEY), minutes(&[BASE + 120]));
    assert_eq!(keys(&*storage, &part_key(656)), minutes(&[BASE + 120]));

    let fresh = DownloadStatsManager::new(storage.clone());
    fresh.load_at(BASE + DAY).unwrap();
    fresh.write_now(|shared| clear(shared, BASE + DAY)).unwrap();
    assert_eq!(stored(&*storage, LIVE_KEY), json!({}));
}

#[tokio::test]
async fn a_merge_without_changes_rewrites_no_partition() {
    let dir = TempDir::new().unwrap();
    let writer = DownloadStatsManager::new(file_storage(&dir));
    record_at(&writer, &[BASE, BASE + 40 * DAY]).await;

    let counting = Arc::new(CountingStorage {
        inner: FileStorage::new(dir.path().to_path_buf()),
        saves: Default::default(),
    });
    let mgr = DownloadStatsManager::new(counting.clone());
    mgr.load_at(BASE + 41 * DAY).unwrap();

    let mut remote = as_json(&mgr).await;
    assert!(!mgr.merge(remote.clone()).await.unwrap());
    let saves = counting.saves.lock().unwrap().clone();
    assert!(!saves.contains_key(&part_key(656)));
    assert!(!saves.contains_key(&part_key(657)));

    let expired = (BASE - 366 * DAY).to_string();
    let mut stale = remote.clone();
    stale["speed"][expired] = bucket_json(1, 1);
    assert!(!mgr.merge(stale).await.unwrap());

    remote["monthly"]["1999-01"] = json!({ "http": 1 });
    assert!(mgr.merge(remote.clone()).await.unwrap());
    remote["baselines"]["a"]["completedLength"] = json!(1_000);
    assert!(mgr.merge(remote.clone()).await.unwrap());

    remote["speed"][BASE.to_string()]["protocols"]["http"]["uploadSum"] = json!(5);
    assert!(mgr.merge(remote).await.unwrap());
    let saves = counting.saves.lock().unwrap().clone();
    assert_eq!(saves.get(&part_key(656)), Some(&1));
    assert!(!saves.contains_key(&part_key(657)));
}

struct CountingStorage {
    inner: FileStorage,
    saves: std::sync::Mutex<BTreeMap<String, usize>>,
}

impl StorageBackend for CountingStorage {
    fn load(&self, key: &str) -> Result<Option<Value>, String> {
        self.inner.load(key)
    }

    fn save(&self, key: &str, value: &Value) -> Result<(), String> {
        *self
            .saves
            .lock()
            .unwrap()
            .entry(key.to_string())
            .or_default() += 1;
        self.inner.save(key, value)
    }
}

fn task(gid: &str, completed: u64, dl: u64) -> DownloadStatsTaskInput {
    DownloadStatsTaskInput {
        gid: gid.to_string(),
        kind: "http".to_string(),
        first_completed_length: None,
        completed_length: completed,
        download_speed_sum: dl,
        upload_speed_sum: 0,
        samples: 1,
        starts_over: false,
    }
}

#[tokio::test]
async fn baselines_deltas_and_merge_are_idempotent() {
    let dir = TempDir::new().unwrap();
    let storage: Arc<dyn StorageBackend> = Arc::new(FileStorage::new(dir.path().to_path_buf()));
    let mgr = DownloadStatsManager::new(storage);

    mgr.record_minute(DownloadStatsMinuteInput {
        minute: 1_700_000_000,
        month: "2023-11".to_string(),
        tasks: vec![task("a", 100, 10)],
    })
    .await
    .unwrap();
    let view = mgr
        .query(DownloadStatsQuery {
            start: 1_699_999_000,
            end: 1_700_000_500,
            start_month: "2023-11".to_string(),
            end_month: "2023-11".to_string(),
        })
        .await
        .unwrap();
    assert_eq!(
        view.protocol_totals
            .first()
            .map(|p| p.received_bytes)
            .unwrap_or(0),
        0
    );

    mgr.record_minute(DownloadStatsMinuteInput {
        minute: 1_700_000_060,
        month: "2023-11".to_string(),
        tasks: vec![task("a", 160, 20)],
    })
    .await
    .unwrap();
    let exported = as_json(&mgr).await;
    mgr.merge(exported.clone()).await.unwrap();
    mgr.merge(exported).await.unwrap();
    let view = mgr
        .query(DownloadStatsQuery {
            start: 1_699_999_000,
            end: 1_700_001_000,
            start_month: "2023-11".to_string(),
            end_month: "2023-11".to_string(),
        })
        .await
        .unwrap();
    assert_eq!(view.protocol_totals[0].received_bytes, 60);
    assert_eq!(view.monthly[0].protocols[0].received_bytes, 60);
}

#[test]
fn unreadable_data_is_kept_when_load_fails() {
    let dir = TempDir::new().unwrap();
    let storage: Arc<dyn StorageBackend> = Arc::new(FileStorage::new(dir.path().to_path_buf()));
    let stored = serde_json::json!({
        "data": {"version": 1, "baselines": 5, "monthly": {}, "speed": {}}
    });
    storage.save(MAIN_KEY, &stored).unwrap();

    assert!(DownloadStatsManager::new(storage).load().is_err());

    let prefix = format!("{MAIN_KEY}.unreadable-");
    let backups: Vec<_> = std::fs::read_dir(dir.path())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with(&prefix))
        })
        .collect();
    assert_eq!(backups.len(), 1);
    let kept: Value = serde_json::from_slice(&std::fs::read(&backups[0]).unwrap()).unwrap();
    assert_eq!(kept, stored);
}

#[tokio::test]
async fn a_lost_main_record_does_not_take_the_speed_history_with_it() {
    let dir = TempDir::new().unwrap();
    let storage = file_storage(&dir);
    let writer = DownloadStatsManager::new(storage.clone());
    record_at(&writer, &[BASE, BASE + DAY]).await;
    std::fs::remove_file(dir.path().join(format!("{MAIN_KEY}.json"))).unwrap();

    let mgr = DownloadStatsManager::new(storage.clone());
    mgr.load_at(BASE + DAY).unwrap();
    record_at(&mgr, &[BASE + DAY + 60]).await;

    let view = reloaded_view(storage).await;
    assert_eq!(view["speed"].as_array().unwrap().len(), 3);
}

#[tokio::test]
async fn a_minute_writes_the_main_file_and_one_partition() {
    let dir = TempDir::new().unwrap();
    let storage = file_storage(&dir);
    let mgr = DownloadStatsManager::new(storage.clone());

    mgr.record_minute(at(BASE, vec![task("a", 100, 10)]))
        .await
        .unwrap();
    mgr.record_minute(at(BASE + 60, vec![task("a", 160, 20)]))
        .await
        .unwrap();

    let main = stored(&*storage, MAIN_KEY);
    assert_eq!(main["speed"], json!({}));
    assert_eq!(main["speedParts"], json!([656]));
    assert_eq!(keys(&*storage, &part_key(656)), minutes(&[BASE]));
    assert_eq!(keys(&*storage, LIVE_KEY), minutes(&[BASE, BASE + 60]));

    mgr.record_minute(at(BASE + 40 * DAY, vec![task("a", 200, 30)]))
        .await
        .unwrap();

    let main = stored(&*storage, MAIN_KEY);
    assert_eq!(main["speedParts"], json!([656, 657]));
    assert_eq!(keys(&*storage, &part_key(656)), minutes(&[BASE, BASE + 60]));
    assert_eq!(keys(&*storage, LIVE_KEY), minutes(&[BASE + 40 * DAY]));
}

#[tokio::test]
async fn only_the_live_day_is_rewritten() {
    let dir = TempDir::new().unwrap();
    let writer = DownloadStatsManager::new(file_storage(&dir));
    for minute in [BASE, BASE + 30 * DAY, BASE + 60 * DAY] {
        writer
            .record_minute(at(minute, vec![task("a", 100, 10)]))
            .await
            .unwrap();
    }

    let counting = Arc::new(CountingStorage {
        inner: FileStorage::new(dir.path().to_path_buf()),
        saves: Default::default(),
    });
    let mgr = DownloadStatsManager::new(counting.clone());
    mgr.load().unwrap();
    assert!(counting.saves.lock().unwrap().is_empty());

    mgr.record_minute(at(BASE + 60 * DAY + 60, vec![task("a", 200, 20)]))
        .await
        .unwrap();

    let saves = counting.saves.lock().unwrap().clone();
    assert_eq!(
        saves,
        BTreeMap::from([(MAIN_KEY.to_string(), 1), (LIVE_KEY.to_string(), 1)])
    );
}

#[tokio::test]
async fn a_version_1_file_is_migrated() {
    let dir = TempDir::new().unwrap();
    let storage = file_storage(&dir);
    let speed = serde_json::Map::from_iter([
        (BASE.to_string(), bucket_json(100, 10)),
        ((BASE + 60).to_string(), bucket_json(200, 20)),
        ((BASE + 35 * DAY).to_string(), bucket_json(300, 30)),
    ]);
    storage
        .save(
            MAIN_KEY,
            &json!({
                "data": {
                    "version": 1,
                    "baselines": {"a": {"completedLength": 500, "kind": "http"}},
                    "monthly": {"2023-11": {"http": 400}},
                    "speed": speed
                }
            }),
        )
        .unwrap();

    let mgr = DownloadStatsManager::new(storage.clone());
    mgr.load().unwrap();
    let before = whole_view(&mgr).await;
    assert_eq!(before["speed"].as_array().unwrap().len(), 3);

    mgr.record_minute(at(BASE + 35 * DAY + 60, vec![task("a", 600, 40)]))
        .await
        .unwrap();

    let view = whole_view(&mgr).await;
    let points = view["speed"].as_array().unwrap();
    assert_eq!(points.len(), 4);
    assert_eq!(points[..3], before["speed"].as_array().unwrap()[..]);
    assert_eq!(
        view["monthly"],
        json!([{
            "month": "2023-11",
            "total": 500,
            "protocols": [{"protocol": "http", "receivedBytes": 500}]
        }])
    );

    let main = stored(&*storage, MAIN_KEY);
    assert_eq!(main["speed"], json!({}));
    assert_eq!(main["speedParts"], json!([656, 657]));
    let first: Vec<_> = stored(&*storage, &part_key(656))
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(first, vec![BASE.to_string(), (BASE + 60).to_string()]);
    let second: Vec<_> = stored(&*storage, &part_key(657))
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        second,
        vec![
            (BASE + 35 * DAY).to_string(),
            (BASE + 35 * DAY + 60).to_string()
        ]
    );

    let reloaded = DownloadStatsManager::new(storage);
    reloaded.load().unwrap();
    assert_eq!(whole_view(&reloaded).await, view);
}

#[tokio::test]
async fn export_and_merge_keep_their_shape() {
    let dir = TempDir::new().unwrap();
    let mgr = DownloadStatsManager::new(file_storage(&dir));
    for (minute, completed) in [(BASE, 100), (BASE + 60, 150), (BASE + 40 * DAY, 300)] {
        mgr.record_minute(at(minute, vec![task("a", completed, 10)]))
            .await
            .unwrap();
    }

    let exported = as_json(&mgr).await;
    assert_eq!(exported["speed"].as_object().unwrap().len(), 3);
    assert!(exported.get("speedParts").is_none());
    serde_json::from_value::<DownloadStatsStore>(exported.clone()).unwrap();

    let other_dir = TempDir::new().unwrap();
    let other = DownloadStatsManager::new(file_storage(&other_dir));
    other.merge(exported).await.unwrap();
    assert_eq!(whole_view(&other).await, whole_view(&mgr).await);
}

#[tokio::test]
async fn an_old_app_version_can_read_the_main_file() {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct OldBaseline {
        completed_length: u64,
        kind: String,
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct OldStore {
        version: u32,
        baselines: HashMap<String, OldBaseline>,
        monthly: BTreeMap<String, BTreeMap<String, u64>>,
        speed: BTreeMap<i64, SpeedMinuteBucket>,
    }

    let dir = TempDir::new().unwrap();
    let storage = file_storage(&dir);
    let mgr = DownloadStatsManager::new(storage.clone());
    mgr.record_minute(at(BASE, vec![task("a", 100, 10)]))
        .await
        .unwrap();
    mgr.record_minute(at(BASE + 60, vec![task("a", 160, 20)]))
        .await
        .unwrap();

    let old: OldStore = serde_json::from_value(stored(&*storage, MAIN_KEY)).unwrap();
    assert!(old.version >= 1);
    assert_eq!(old.baselines["a"].completed_length, 160);
    assert_eq!(old.baselines["a"].kind, "http");
    assert_eq!(
        old.monthly,
        BTreeMap::from([(
            "2023-11".to_string(),
            BTreeMap::from([("http".to_string(), 60)])
        )])
    );
    assert!(old.speed.is_empty());
}

#[tokio::test]
async fn pruning_empties_and_forgets_old_partitions() {
    let dir = TempDir::new().unwrap();
    let storage = file_storage(&dir);
    let mgr = DownloadStatsManager::new(storage.clone());

    mgr.record_minute(at(BASE, vec![task("a", 100, 10)]))
        .await
        .unwrap();
    mgr.record_minute(at(BASE + 366 * DAY, vec![task("a", 200, 20)]))
        .await
        .unwrap();

    let main = stored(&*storage, MAIN_KEY);
    assert_eq!(main["speedParts"], json!([668]));
    assert_eq!(stored(&*storage, &part_key(656)), json!({}));
}

#[tokio::test]
async fn baselines_not_seen_for_thirty_days_are_dropped() {
    let dir = TempDir::new().unwrap();
    let mgr = DownloadStatsManager::new(file_storage(&dir));

    mgr.record_minute(at(BASE, vec![task("a", 100, 10)]))
        .await
        .unwrap();
    mgr.record_minute(at(BASE + 31 * DAY, vec![task("b", 50, 10)]))
        .await
        .unwrap();

    let gids: Vec<_> = as_json(&mgr).await["baselines"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(gids, vec!["b".to_string()]);

    mgr.record_minute(at(BASE + 31 * DAY + 60, vec![task("a", 300, 10)]))
        .await
        .unwrap();
    assert_eq!(as_json(&mgr).await["monthly"], json!({}));
}

#[tokio::test]
async fn a_missing_partition_does_not_fail_the_load() {
    let dir = TempDir::new().unwrap();
    let storage = file_storage(&dir);
    storage
        .save(
            MAIN_KEY,
            &json!({
                "data": {
                    "version": 2,
                    "baselines": {},
                    "monthly": {},
                    "speed": {},
                    "speedParts": [655, 656]
                }
            }),
        )
        .unwrap();
    storage
        .save(
            &part_key(656),
            &json!({"data": {BASE.to_string(): bucket_json(100, 10)}}),
        )
        .unwrap();

    let mgr = DownloadStatsManager::new(storage);
    mgr.load().unwrap();

    let exported = as_json(&mgr).await;
    let minutes: Vec<_> = exported["speed"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(minutes, vec![BASE.to_string()]);
}

#[tokio::test]
async fn a_downgrade_and_upgrade_keeps_earlier_history() {
    let now = BASE + 45 * DAY;
    let dir = TempDir::new().unwrap();
    let storage = file_storage(&dir);
    let writer = DownloadStatsManager::new(storage.clone());
    for (minute, completed) in [(BASE, 100), (BASE + 60, 150), (BASE + 40 * DAY, 300)] {
        writer
            .record_minute(at(minute, vec![task("a", completed, 10)]))
            .await
            .unwrap();
    }
    storage
        .save(
            MAIN_KEY,
            &json!({
                "data": {
                    "version": 1,
                    "baselines": {"a": {"completedLength": 300, "kind": "http"}},
                    "monthly": {"2023-11": {"http": 200}},
                    "speed": {now.to_string(): bucket_json(500, 50)}
                }
            }),
        )
        .unwrap();

    let mgr = DownloadStatsManager::new(storage.clone());
    mgr.load_at(now).unwrap();

    let view = whole_view(&mgr).await;
    let minutes: Vec<_> = view["speed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|point| point["minute"].clone())
        .collect();
    assert_eq!(
        minutes,
        vec![
            json!(BASE),
            json!(BASE + 60),
            json!(BASE + 40 * DAY),
            json!(now)
        ]
    );
    assert_eq!(stored(&*storage, MAIN_KEY)["speedParts"], json!([656, 657]));

    let reloaded = DownloadStatsManager::new(storage);
    reloaded.load_at(now).unwrap();
    assert_eq!(whole_view(&reloaded).await, view);
}

#[tokio::test]
async fn clear_reaches_partitions_the_main_file_does_not_list() {
    let now = BASE + 45 * DAY;
    let dir = TempDir::new().unwrap();
    let storage = file_storage(&dir);
    let writer = DownloadStatsManager::new(storage.clone());
    for minute in [BASE, BASE + 40 * DAY] {
        writer
            .record_minute(at(minute, vec![task("a", 100, 10)]))
            .await
            .unwrap();
    }
    storage
        .save(
            MAIN_KEY,
            &json!({"data": {"version": 2, "baselines": 5, "monthly": {}, "speed": {}}}),
        )
        .unwrap();

    let mgr = DownloadStatsManager::new(storage.clone());
    assert!(mgr.load_at(now).is_err());
    mgr.write_now(|shared| clear(shared, now)).unwrap();

    assert_eq!(stored(&*storage, &part_key(656)), json!({}));
    assert_eq!(stored(&*storage, &part_key(657)), json!({}));
}

struct SaveGate {
    entered: tokio::sync::oneshot::Sender<()>,
    release: std::sync::mpsc::Receiver<()>,
}

struct BlockingFirstSaveStorage {
    inner: FileStorage,
    gate: std::sync::Mutex<Option<SaveGate>>,
}

impl StorageBackend for BlockingFirstSaveStorage {
    fn load(&self, key: &str) -> Result<Option<Value>, String> {
        self.inner.load(key)
    }

    fn save(&self, key: &str, value: &Value) -> Result<(), String> {
        let gate = self.gate.lock().unwrap().take();
        if let Some(gate) = gate {
            let _ = gate.entered.send(());
            let _ = gate.release.recv();
        }
        self.inner.save(key, value)
    }
}

#[tokio::test]
async fn clear_waits_even_if_in_flight_save_future_is_aborted() {
    let dir = TempDir::new().unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let storage: Arc<dyn StorageBackend> = Arc::new(BlockingFirstSaveStorage {
        inner: FileStorage::new(dir.path().to_path_buf()),
        gate: std::sync::Mutex::new(Some(SaveGate {
            entered: entered_tx,
            release: release_rx,
        })),
    });
    let mgr = Arc::new(DownloadStatsManager::new(storage.clone()));

    let save_mgr = Arc::clone(&mgr);
    let save_task = tokio::spawn(async move {
        save_mgr
            .record_minute(at(
                BASE,
                vec![DownloadStatsTaskInput {
                    first_completed_length: Some(0),
                    ..task("a", 500, 100)
                }],
            ))
            .await
    });

    entered_rx.await.unwrap();
    save_task.abort();
    let _ = save_task.await;

    let clear_mgr = Arc::clone(&mgr);
    let clear_task = tokio::spawn(async move { clear_mgr.clear().await });

    tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    assert!(
        !clear_task.is_finished(),
        "clear must wait for the orphaned blocking write to finish"
    );

    release_tx.send(()).unwrap();
    clear_task.await.unwrap().unwrap();

    assert_eq!(stored(&*storage, MAIN_KEY)["monthly"], json!({}));
    assert_eq!(stored(&*storage, MAIN_KEY)["speedParts"], json!([]));
    assert_eq!(stored(&*storage, &part_key(656)), json!({}));

    let reloaded = DownloadStatsManager::new(storage);
    reloaded.load().unwrap();
    let view = whole_view(&reloaded).await;
    assert_eq!(view["monthly"], json!([]));
    assert_eq!(view["speed"], json!([]));
}

struct FailingFirstSaveStorage {
    inner: FileStorage,
    gate: std::sync::Mutex<Option<SaveGate>>,
}

impl StorageBackend for FailingFirstSaveStorage {
    fn load(&self, key: &str) -> Result<Option<Value>, String> {
        self.inner.load(key)
    }

    fn save(&self, key: &str, value: &Value) -> Result<(), String> {
        let gate = self.gate.lock().unwrap().take();
        if let Some(gate) = gate {
            let _ = gate.entered.send(());
            let _ = gate.release.recv();
            return Err("disk full".to_string());
        }
        self.inner.save(key, value)
    }
}

#[tokio::test]
async fn aborted_failed_save_restores_dirty_partitions_for_next_save() {
    let dir = TempDir::new().unwrap();
    let (entered_tx, entered_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = std::sync::mpsc::channel();
    let storage: Arc<dyn StorageBackend> = Arc::new(FailingFirstSaveStorage {
        inner: FileStorage::new(dir.path().to_path_buf()),
        gate: std::sync::Mutex::new(Some(SaveGate {
            entered: entered_tx,
            release: release_rx,
        })),
    });
    let mgr = Arc::new(DownloadStatsManager::new(storage.clone()));

    let save_mgr = Arc::clone(&mgr);
    let save_task = tokio::spawn(async move {
        save_mgr
            .record_minute(at(
                BASE,
                vec![DownloadStatsTaskInput {
                    first_completed_length: Some(0),
                    ..task("a", 500, 100)
                }],
            ))
            .await
    });

    entered_rx.await.unwrap();
    save_task.abort();
    let _ = save_task.await;

    release_tx.send(()).unwrap();

    mgr.record_minute(at(BASE + 40 * DAY, vec![task("a", 700, 200)]))
        .await
        .unwrap();

    let part_656 = stored(&*storage, &part_key(656));
    assert!(part_656.get(BASE.to_string()).is_some());
    let part_657 = stored(&*storage, &part_key(657));
    assert!(part_657.get((BASE + 40 * DAY).to_string()).is_some());

    let reloaded = DownloadStatsManager::new(storage);
    reloaded.load().unwrap();
    let view = whole_view(&reloaded).await;
    let minutes: Vec<_> = view["speed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|point| point["minute"].clone())
        .collect();
    assert_eq!(minutes, vec![json!(BASE), json!(BASE + 40 * DAY)]);
}

#[tokio::test]
async fn merge_prunes_unread_expired_and_preserves_unread_boundary_partition() {
    let dir = TempDir::new().unwrap();
    let storage = file_storage(&dir);
    let writer = DownloadStatsManager::new(storage.clone());
    let old_min = BASE;
    let boundary_kept = BASE + 45 * DAY;
    let boundary_expired = BASE + 40 * DAY;
    // Record boundary_expired last so live holds it while boundary_kept lives only in part 657
    record_at(&writer, &[old_min, boundary_kept, boundary_expired]).await;

    struct BusyTwoParts {
        inner: FileStorage,
        busy: std::sync::Mutex<BTreeSet<String>>,
    }
    impl StorageBackend for BusyTwoParts {
        fn load(&self, key: &str) -> Result<Option<Value>, String> {
            if self.busy.lock().unwrap().remove(key) {
                return Err("busy".to_string());
            }
            self.inner.load(key)
        }
        fn save(&self, key: &str, value: &Value) -> Result<(), String> {
            self.inner.save(key, value)
        }
    }

    let busy_storage: Arc<dyn StorageBackend> = Arc::new(BusyTwoParts {
        inner: FileStorage::new(dir.path().to_path_buf()),
        busy: std::sync::Mutex::new(BTreeSet::from([part_key(656), part_key(657)])),
    });
    let mgr = DownloadStatsManager::new(busy_storage);
    mgr.load_at(boundary_kept).unwrap();

    let incoming_minute = boundary_expired + 366 * DAY;
    let incoming = json!({
        "version": 2,
        "baselines": {},
        "monthly": {},
        "speed": {
            incoming_minute.to_string(): bucket_json(10, 50)
        }
    });
    assert!(mgr.merge(incoming).await.unwrap());

    assert_eq!(stored(&*storage, &part_key(656)), json!({}));
    assert_eq!(keys(&*storage, &part_key(657)), minutes(&[boundary_kept]));
    let view = reloaded_view(storage).await;
    let pts: Vec<i64> = view["speed"]
        .as_array()
        .unwrap()
        .iter()
        .map(|p| p["minute"].as_i64().unwrap())
        .collect();
    assert_eq!(pts, vec![boundary_kept, incoming_minute]);
}

#[tokio::test]
async fn failed_clear_persist_restores_wipe_live_for_next_save() {
    let dir = TempDir::new().unwrap();
    let crashing = Arc::new(CrashingStorage {
        inner: FileStorage::new(dir.path().to_path_buf()),
        saves_left: usize::MAX.into(),
    });
    let mgr = DownloadStatsManager::new(crashing.clone());
    record_at(&mgr, &[BASE, BASE + 60]).await;

    *crashing.saves_left.lock().unwrap() = 1;
    assert!(mgr.clear().await.is_err());

    *crashing.saves_left.lock().unwrap() = usize::MAX;
    mgr.merge(json!({
        "version": 2,
        "baselines": {},
        "monthly": {},
        "speed": {}
    }))
    .await
    .unwrap();
    assert_eq!(stored(&*crashing, LIVE_KEY), json!({}));
    assert!(stored(&*crashing, MAIN_KEY).get("speedLive").is_none());
}

#[tokio::test]
async fn a_minute_from_a_clock_that_runs_ahead_does_not_cost_the_history() {
    let dir = TempDir::new().unwrap();
    let mgr = DownloadStatsManager::new(file_storage(&dir));
    record_at(&mgr, &[BASE, BASE + 60]).await;
    let ahead = (current_secs() + 3 * 365 * DAY).to_string();
    let mut remote = json!({ "version": 2, "baselines": {}, "monthly": {}, "speed": {} });
    remote["speed"][ahead] = bucket_json(1, 1);
    assert!(!mgr.merge(remote).await.unwrap());
    let view = whole_view(&mgr).await;
    assert_eq!(view["speed"].as_array().unwrap().len(), 2);
}

#[tokio::test]
async fn a_main_record_that_was_busy_at_start_is_not_overwritten() {
    let dir = TempDir::new().unwrap();
    let storage = file_storage(&dir);
    let writer = DownloadStatsManager::new(storage.clone());
    record_at(&writer, &[BASE, BASE + 60]).await;

    let mgr = DownloadStatsManager::new(BusyKeyStorage::new(&dir, MAIN_KEY.to_string()));
    assert!(mgr.load_at(BASE + 60).is_err());
    record_at(&mgr, &[BASE + 120]).await;

    let view = reloaded_view(storage).await;
    assert_eq!(view["speed"].as_array().unwrap().len(), 3);
}
