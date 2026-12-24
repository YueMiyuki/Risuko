use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::{Range, RangeInclusive};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{Mutex, MutexGuard, OwnedMutexGuard};

use crate::traits::StorageBackend;

const STATS_STORE_KEY: &str = "download_history_stats";
const SPEED_PART_KEY_PREFIX: &str = "download_history_speed_";
const SPEED_LIVE_KEY: &str = "download_history_speed_live";
const STATS_VERSION: u32 = 2;
pub const SPEED_RETENTION_SECS: i64 = 365 * 24 * 60 * 60;
const SPEED_PARTITION_SECS: i64 = 30 * 24 * 60 * 60;
const SPEED_DAY_SECS: i64 = 24 * 60 * 60;
const BASELINE_RETENTION_SECS: i64 = 30 * 24 * 60 * 60;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskBaseline {
    pub completed_length: u64,
    pub kind: String,
    #[serde(default)]
    pub seen_minute: i64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedAggregate {
    pub download_sum: u64,
    pub upload_sum: u64,
    pub samples: u64,
    pub received_bytes: u64,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedMinuteBucket {
    pub month: String,
    // Sorted by name, a BTreeMap node per minute costs hundreds of bytes
    #[serde(with = "protocol_map")]
    pub protocols: Vec<(Box<str>, SpeedAggregate)>,
}

mod protocol_map {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serializer};

    use super::SpeedAggregate;

    pub fn serialize<S: Serializer>(
        list: &[(Box<str>, SpeedAggregate)],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_map(list.iter().map(|(name, agg)| (name, agg)))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<(Box<str>, SpeedAggregate)>, D::Error> {
        let map = BTreeMap::<Box<str>, SpeedAggregate>::deserialize(deserializer)?;
        Ok(map.into_iter().collect())
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadStatsStore {
    pub version: u32,
    pub baselines: HashMap<String, TaskBaseline>,
    pub monthly: BTreeMap<String, BTreeMap<String, u64>>,
    pub speed: BTreeMap<i64, SpeedMinuteBucket>,
}

impl Default for DownloadStatsStore {
    fn default() -> Self {
        Self {
            version: STATS_VERSION,
            baselines: HashMap::new(),
            monthly: BTreeMap::new(),
            speed: BTreeMap::new(),
        }
    }
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadStatsMinuteInput {
    pub minute: i64,
    pub month: String,
    pub tasks: Vec<DownloadStatsTaskInput>,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadStatsTaskInput {
    pub gid: String,
    pub kind: String,
    #[serde(default)]
    pub first_completed_length: Option<u64>,
    pub completed_length: u64,
    pub download_speed_sum: u64,
    pub upload_speed_sum: u64,
    pub samples: u64,
    #[serde(default)]
    pub starts_over: bool,
}

#[derive(Clone, Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadStatsQuery {
    pub start: i64,
    pub end: i64,
    pub start_month: String,
    pub end_month: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadStatsView {
    pub monthly: Vec<MonthlyProtocolTotal>,
    pub speed: Vec<SpeedPoint>,
    pub protocol_totals: Vec<ProtocolTotal>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MonthlyProtocolTotal {
    pub month: String,
    pub total: u64,
    pub protocols: Vec<ProtocolTotal>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolTotal {
    pub protocol: String,
    pub received_bytes: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SpeedPoint {
    pub minute: i64,
    pub protocols: Vec<ProtocolSpeedPoint>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ProtocolSpeedPoint {
    pub protocol: String,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub received_bytes: u64,
    pub samples: u64,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredMain<'a> {
    version: u32,
    baselines: &'a HashMap<String, TaskBaseline>,
    monthly: &'a BTreeMap<String, BTreeMap<String, u64>>,
    speed: BTreeMap<i64, SpeedMinuteBucket>,
    speed_parts: &'a BTreeSet<i64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    speed_live: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredIndex {
    #[serde(default)]
    speed_parts: Vec<i64>,
    #[serde(default)]
    speed_live: bool,
}

#[derive(Default)]
struct StatsState {
    store: DownloadStatsStore,
    speed_parts: BTreeSet<i64>,
    dirty_parts: BTreeSet<i64>,
    live_day: Option<i64>,
    wipe_live: bool,
    unread_parts: BTreeSet<i64>,
    unread_live: Option<bool>,
}

struct StatsWrites {
    parts: Vec<(i64, Vec<u8>)>,
    live: Option<Vec<u8>>,
    main: Vec<u8>,
}

impl StatsState {
    fn reset(&mut self, stored_parts: Vec<i64>) {
        self.store = DownloadStatsStore::default();
        self.dirty_parts.extend(self.speed_parts.iter().copied());
        self.dirty_parts.extend(stored_parts);
        self.live_day = None;
        self.wipe_live = true;
        self.unread_parts.clear();
        self.unread_live = None;
    }

    fn take_writes(&mut self) -> Result<StatsWrites, String> {
        let mut speed_parts = self.speed_parts.clone();
        let mut parts = Vec::with_capacity(self.dirty_parts.len());
        for &part in &self.dirty_parts {
            let buckets: BTreeMap<_, _> = self.store.speed.range(partition_range(part)).collect();
            if buckets.is_empty() {
                speed_parts.remove(&part);
            } else {
                speed_parts.insert(part);
            }
            parts.push((part, stored_bytes(&buckets)?));
        }
        let live = if self.live_day.is_some() || self.wipe_live {
            let buckets: BTreeMap<_, _> = self
                .live_day
                .into_iter()
                .flat_map(|day| self.store.speed.range(day_range(day)))
                .collect();
            Some(stored_bytes(&buckets)?)
        } else {
            None
        };
        let main = stored_bytes(&StoredMain {
            version: STATS_VERSION,
            baselines: &self.store.baselines,
            monthly: &self.store.monthly,
            speed: BTreeMap::new(),
            speed_parts: &speed_parts,
            speed_live: self.live_day.is_some(),
        })?;
        self.speed_parts = speed_parts;
        self.dirty_parts.clear();
        self.wipe_live = false;
        Ok(StatsWrites { parts, live, main })
    }
}

pub struct DownloadStatsManager {
    state: Arc<Mutex<StatsState>>,
    persist_lock: Arc<Mutex<()>>,
    storage: Arc<dyn StorageBackend>,
}

impl DownloadStatsManager {
    pub fn new(storage: Arc<dyn StorageBackend>) -> Self {
        Self {
            state: Arc::new(Mutex::new(StatsState::default())),
            persist_lock: Arc::new(Mutex::new(())),
            storage,
        }
    }

    pub fn load(&self) -> Result<(), String> {
        self.load_at(current_secs())
    }

    fn load_at(&self, now: i64) -> Result<(), String> {
        // `try_lock` avoids the `blocking_lock()` panic on a Tokio worker
        let persist = self
            .persist_lock
            .try_lock()
            .map_err(|_| "stats store busy during load".to_string())?;
        let Some(val) = self.storage.load(STATS_STORE_KEY)? else {
            return Ok(());
        };
        let data_val = val.get("data").unwrap_or(&val);
        let parsed = DownloadStatsStore::deserialize(data_val)
            .and_then(|store| StoredIndex::deserialize(data_val).map(|index| (store, index)));
        let (mut data, index) = parsed.map_err(|e| {
            crate::traits::keep_unreadable_copy(self.storage.as_ref(), STATS_STORE_KEY, &val);
            format!("Failed to parse stats data: {e}")
        })?;
        data.version = STATS_VERSION;

        let mut speed_parts = BTreeSet::new();
        let mut dirty_parts = BTreeSet::new();
        let mut unread = BTreeSet::new();
        if data.speed.is_empty() {
            for part in index.speed_parts {
                if !self.load_partition(part, &mut data.speed, &mut speed_parts, &mut unread) {
                    tracing::warn!("Stats partition {} is missing", partition_key(part));
                }
            }
        } else {
            dirty_parts.extend(data.speed.keys().map(|minute| speed_partition(*minute)));
            for part in recent_partitions(now) {
                self.load_partition(part, &mut data.speed, &mut speed_parts, &mut unread);
            }
        }

        let mut loaded = StatsState {
            store: data,
            speed_parts,
            dirty_parts,
            unread_parts: unread,
            unread_live: Some(index.speed_live),
            ..StatsState::default()
        };
        let recovered_part = self.read_live(&mut loaded);

        let mut state = self
            .state
            .try_lock()
            .map_err(|_| "stats store busy during load".to_string())?;
        *state = loaded;
        if !state.dirty_parts.is_empty() {
            if let Err(e) = self.save_locked(&persist, state) {
                tracing::warn!("Failed to save download stats in partitions: {e}");
            }
        } else if recovered_part {
            let main = stored_bytes(&StoredMain {
                version: STATS_VERSION,
                baselines: &state.store.baselines,
                monthly: &state.store.monthly,
                speed: BTreeMap::new(),
                speed_parts: &state.speed_parts,
                speed_live: state.live_day.is_some(),
            });
            drop(state);
            let _ = &persist;
            if let Err(e) = main.and_then(|bytes| self.storage.save_json(STATS_STORE_KEY, &bytes)) {
                tracing::warn!("Failed to save recovered stats index: {e}");
            }
        }
        Ok(())
    }

    pub async fn record_minute(&self, input: DownloadStatsMinuteInput) -> Result<(), String> {
        if input.tasks.is_empty() {
            return Ok(());
        }

        let minute = input.minute - input.minute.rem_euclid(60);
        let month = normalize_month(&input.month);
        let day = speed_day(minute);
        let persist = Arc::clone(&self.persist_lock).lock_owned().await;
        self.reread_live_offloaded(&persist).await;
        let day_changed = {
            let mut guard = self.state.lock().await;
            let state = &mut *guard;
            let store = &mut state.store;

            for task in input.tasks {
                let gid = task.gid.trim();
                if gid.is_empty() {
                    continue;
                }
                let kind = normalize_kind(&task.kind);
                let samples = task.samples.max(1);
                let first_completed_length =
                    task.first_completed_length.unwrap_or(task.completed_length);
                let baseline =
                    store
                        .baselines
                        .entry(gid.to_string())
                        .or_insert_with(|| TaskBaseline {
                            completed_length: first_completed_length,
                            kind: kind.clone(),
                            seen_minute: minute,
                        });
                if task.starts_over {
                    baseline.completed_length = first_completed_length;
                }

                let received = task
                    .completed_length
                    .saturating_sub(baseline.completed_length);
                baseline.completed_length = task.completed_length;
                baseline.kind = kind.clone();
                baseline.seen_minute = minute;

                if received > 0 {
                    *store
                        .monthly
                        .entry(month.clone())
                        .or_default()
                        .entry(kind.clone())
                        .or_default() += received;
                }

                let bucket = store
                    .speed
                    .entry(minute)
                    .or_insert_with(|| SpeedMinuteBucket {
                        month: month.clone(),
                        protocols: Vec::new(),
                    });
                let speed = aggregate_mut(&mut bucket.protocols, &kind);
                speed.download_sum = speed.download_sum.saturating_add(task.download_speed_sum);
                speed.upload_sum = speed.upload_sum.saturating_add(task.upload_speed_sum);
                speed.samples = speed.samples.saturating_add(samples);
                speed.received_bytes = speed.received_bytes.saturating_add(received);
            }

            prune_baselines(&mut store.baselines, minute);
            if state.live_day != Some(day) {
                let previous = state.live_day.replace(day);
                state.dirty_parts.extend(
                    previous
                        .into_iter()
                        .chain([day])
                        .map(|day| speed_partition(day_range(day).start)),
                );
                prune_speed(state, minute);
                true
            } else {
                false
            }
        };
        if day_changed && self.reread_parts_offloaded(&persist).await {
            let mut guard = self.state.lock().await;
            prune_speed(&mut guard, minute);
        }
        let writes = {
            let mut guard = self.state.lock().await;
            guard.take_writes()?
        };
        self.persist_writes(persist, writes).await
    }

    pub async fn query(&self, query: DownloadStatsQuery) -> Result<DownloadStatsView, String> {
        let query = normalize_query(query)?;
        let state = self.state.lock().await;
        Ok(build_view(&state.store, query))
    }

    pub async fn export(&self) -> Value {
        let state = self.state.lock().await;
        serde_json::to_value(&state.store).unwrap_or(Value::Null)
    }

    pub async fn with_store<R>(&self, read: impl FnOnce(&DownloadStatsStore) -> R) -> R {
        read(&self.state.lock().await.store)
    }

    pub async fn merge(&self, value: Value) -> Result<bool, String> {
        let data_val = value.get("data").cloned().unwrap_or(value);
        let mut incoming: DownloadStatsStore = serde_json::from_value(data_val)
            .map_err(|e| format!("Failed to parse stats data: {e}"))?;
        let persist = Arc::clone(&self.persist_lock).lock_owned().await;
        self.reread_live_offloaded(&persist).await;
        let (newest, changed) = {
            let mut guard = self.state.lock().await;
            let state = &mut *guard;
            let newest = state
                .store
                .speed
                .keys()
                .next_back()
                .max(incoming.speed.keys().next_back())
                .copied();
            if let Some(newest) = newest {
                // Expired minutes would be inserted and pruned again on every merge
                incoming.speed = incoming
                    .speed
                    .split_off(&newest.saturating_sub(SPEED_RETENTION_SECS));
            }
            let changed = merge_store(&mut state.store, incoming, &mut state.dirty_parts);
            if let Some(newest) = newest {
                prune_speed(state, newest);
            }
            (newest, changed)
        };
        if self.reread_parts_offloaded(&persist).await {
            if let Some(newest) = newest {
                let mut guard = self.state.lock().await;
                prune_speed(&mut guard, newest);
            }
        }
        let writes = {
            let mut guard = self.state.lock().await;
            let state = &mut *guard;
            if !changed && state.dirty_parts.is_empty() && !state.wipe_live {
                return Ok(false);
            }
            state.take_writes()?
        };
        self.persist_writes(persist, writes).await?;
        Ok(changed)
    }

    pub async fn clear(&self) -> Result<(), String> {
        let persist = Arc::clone(&self.persist_lock).lock_owned().await;
        let storage = Arc::clone(&self.storage);
        let now = current_secs();
        let (persist, stored_parts) = tokio::task::spawn_blocking(move || {
            let stored_parts = partitions_holding_data(storage.as_ref(), now);
            (persist, stored_parts)
        })
        .await
        .map_err(|e| format!("Failed to scan stats partitions: {e}"))?;
        let writes = {
            let mut state = self.state.lock().await;
            state.reset(stored_parts);
            state.take_writes()?
        };
        self.persist_writes(persist, writes).await
    }

    pub fn clear_sync(&self) -> Result<(), String> {
        self.clear_sync_at(current_secs())
    }

    fn clear_sync_at(&self, now: i64) -> Result<(), String> {
        let persist = self
            .persist_lock
            .try_lock()
            .map_err(|_| "stats store busy during clear".to_string())?;
        let stored_parts = partitions_holding_data(self.storage.as_ref(), now);
        let mut state = self
            .state
            .try_lock()
            .map_err(|_| "stats store busy during clear".to_string())?;
        state.reset(stored_parts);
        self.save_locked(&persist, state)
    }

    fn load_partition(
        &self,
        part: i64,
        speed: &mut BTreeMap<i64, SpeedMinuteBucket>,
        speed_parts: &mut BTreeSet<i64>,
        unread: &mut BTreeSet<i64>,
    ) -> bool {
        let key = partition_key(part);
        apply_loaded_partition(
            part,
            &key,
            load_buckets_from(self.storage.as_ref(), &key),
            speed,
            speed_parts,
            unread,
        )
    }

    fn read_live(&self, state: &mut StatsState) -> bool {
        let Some(flagged) = state.unread_live else {
            return false;
        };
        let live = match load_buckets_from(self.storage.as_ref(), SPEED_LIVE_KEY) {
            Ok(live) => live.unwrap_or_default(),
            Err(e) => {
                tracing::warn!("Skipping stats key {SPEED_LIVE_KEY}: {e}");
                return false;
            }
        };
        state.unread_live = None;
        let speed = &mut state.store.speed;
        // An older build drops the flag, so a partition sharing a minute also counts
        if !flagged && !live.keys().any(|minute| speed.contains_key(minute)) {
            return false;
        }
        state.live_day = live.keys().next_back().map(|minute| speed_day(*minute));
        let mut recovered_part = false;
        // The main record lags the live day's partition after an interrupted save
        if let Some(day) = state.live_day {
            let part = speed_partition(day_range(day).start);
            if !state.speed_parts.contains(&part) {
                self.load_partition(part, speed, &mut state.speed_parts, &mut state.unread_parts);
                recovered_part = state.speed_parts.contains(&part);
            }
        }
        for (minute, bucket) in live {
            insert_bucket(speed, minute, bucket);
        }
        recovered_part
    }

    // The next write replaces the live day, so this is the last chance to keep it
    async fn reread_live_offloaded(&self, _persist: &OwnedMutexGuard<()>) {
        let Some(flagged) = self.state.lock().await.unread_live else {
            return;
        };
        let storage = Arc::clone(&self.storage);
        let loaded = tokio::task::spawn_blocking(move || {
            load_buckets_from(storage.as_ref(), SPEED_LIVE_KEY)
        })
        .await;
        let live = match loaded {
            Ok(Ok(live)) => live.unwrap_or_default(),
            Ok(Err(e)) => {
                tracing::warn!("Skipping stats key {SPEED_LIVE_KEY}: {e}");
                self.state.lock().await.unread_live = None;
                return;
            }
            Err(e) => {
                tracing::warn!("Skipping stats key {SPEED_LIVE_KEY}: {e}");
                self.state.lock().await.unread_live = None;
                return;
            }
        };

        let missing_part = {
            let mut guard = self.state.lock().await;
            guard.unread_live = None;
            if !flagged
                && !live
                    .keys()
                    .any(|minute| guard.store.speed.contains_key(minute))
            {
                return;
            }
            guard.live_day = live.keys().next_back().map(|minute| speed_day(*minute));
            guard
                .live_day
                .map(|day| speed_partition(day_range(day).start))
                .filter(|part| !guard.speed_parts.contains(part))
        };

        let loaded_part = if let Some(part) = missing_part {
            let storage = Arc::clone(&self.storage);
            let key = partition_key(part);
            let res = tokio::task::spawn_blocking(move || {
                let res = load_buckets_from(storage.as_ref(), &key);
                (key, res)
            })
            .await
            .ok();
            res.map(|(key, res)| (part, key, res))
        } else {
            None
        };

        let mut guard = self.state.lock().await;
        let state = &mut *guard;
        if let Some((part, key, res)) = loaded_part {
            if !state.speed_parts.contains(&part) {
                apply_loaded_partition(
                    part,
                    &key,
                    res,
                    &mut state.store.speed,
                    &mut state.speed_parts,
                    &mut state.unread_parts,
                );
            }
        }
        for (minute, bucket) in live {
            insert_bucket(&mut state.store.speed, minute, bucket);
        }
    }

    // Writing a partition that could not be read at start would drop the days it holds
    async fn reread_parts_offloaded(&self, _persist: &OwnedMutexGuard<()>) -> bool {
        let parts: Vec<i64> = {
            let mut guard = self.state.lock().await;
            let parts: Vec<i64> = (&guard.dirty_parts & &guard.unread_parts)
                .into_iter()
                .collect();
            for &part in &parts {
                guard.unread_parts.remove(&part);
            }
            parts
        };
        if parts.is_empty() {
            return false;
        }
        let storage = Arc::clone(&self.storage);
        let loaded = tokio::task::spawn_blocking(move || {
            parts
                .into_iter()
                .map(|part| {
                    let res = load_buckets_from(storage.as_ref(), &partition_key(part));
                    (part, res)
                })
                .collect::<Vec<_>>()
        })
        .await;
        let Ok(loaded) = loaded else {
            return false;
        };
        let mut guard = self.state.lock().await;
        let mut read_any = false;
        for (part, res) in loaded {
            match res {
                Ok(buckets) => {
                    for (minute, bucket) in buckets.unwrap_or_default() {
                        insert_bucket(&mut guard.store.speed, minute, bucket);
                        read_any = true;
                    }
                }
                Err(e) => tracing::warn!("Replacing unreadable stats partition {part}: {e}"),
            }
        }
        read_any
    }

    async fn persist_writes(
        &self,
        persist: OwnedMutexGuard<()>,
        writes: StatsWrites,
    ) -> Result<(), String> {
        let storage = Arc::clone(&self.storage);
        let state = Arc::clone(&self.state);
        tokio::task::spawn_blocking(move || {
            let result = write_stats(storage.as_ref(), writes);
            let outcome = match result {
                Ok(()) => Ok(()),
                Err((unsaved, had_live, e)) => {
                    if !unsaved.is_empty() || had_live {
                        let mut guard = state.blocking_lock();
                        guard.dirty_parts.extend(unsaved);
                        if had_live && guard.live_day.is_none() {
                            guard.wipe_live = true;
                        }
                    }
                    Err(e)
                }
            };
            drop(persist);
            outcome
        })
        .await
        .map_err(|e| format!("Failed to save download stats: {e}"))?
    }

    fn save_locked(
        &self,
        _persist: &MutexGuard<'_, ()>,
        mut state: MutexGuard<'_, StatsState>,
    ) -> Result<(), String> {
        let writes = state.take_writes()?;
        drop(state);
        if let Err((unsaved, had_live, e)) = write_stats(self.storage.as_ref(), writes) {
            if let Ok(mut state) = self.state.try_lock() {
                state.dirty_parts.extend(unsaved);
                if had_live && state.live_day.is_none() {
                    state.wipe_live = true;
                }
            }
            return Err(e);
        }
        Ok(())
    }
}

fn load_buckets_from(
    storage: &dyn StorageBackend,
    key: &str,
) -> Result<Option<BTreeMap<i64, SpeedMinuteBucket>>, String> {
    let Some(val) = storage.load(key)? else {
        return Ok(None);
    };
    let data = val.get("data").unwrap_or(&val);
    Ok(Some(BTreeMap::deserialize(data).unwrap_or_else(|e| {
        tracing::warn!("Skipping unreadable stats partition {key}: {e}");
        crate::traits::keep_unreadable_copy(storage, key, &val);
        BTreeMap::new()
    })))
}

fn apply_loaded_partition(
    part: i64,
    key: &str,
    loaded: Result<Option<BTreeMap<i64, SpeedMinuteBucket>>, String>,
    speed: &mut BTreeMap<i64, SpeedMinuteBucket>,
    speed_parts: &mut BTreeSet<i64>,
    unread: &mut BTreeSet<i64>,
) -> bool {
    match loaded {
        Ok(Some(buckets)) => {
            if !buckets.is_empty() {
                speed_parts.insert(part);
            }
            for (minute, bucket) in buckets {
                speed.entry(minute).or_insert(bucket);
            }
            true
        }
        Ok(None) => false,
        Err(e) => {
            tracing::warn!("Skipping stats partition {key}: {e}");
            speed_parts.insert(part);
            unread.insert(part);
            true
        }
    }
}

fn partitions_holding_data(storage: &dyn StorageBackend, now: i64) -> Vec<i64> {
    recent_partitions(now)
        .filter(|&part| match storage.load(&partition_key(part)) {
            Ok(Some(val)) => !val
                .get("data")
                .unwrap_or(&val)
                .as_object()
                .is_some_and(serde_json::Map::is_empty),
            Ok(None) => false,
            Err(_) => true,
        })
        .collect()
}

fn write_stats(
    storage: &dyn StorageBackend,
    writes: StatsWrites,
) -> Result<(), (Vec<i64>, bool, String)> {
    let had_live = writes.live.is_some();
    let mut parts = writes.parts.into_iter();
    while let Some((part, bytes)) = parts.next() {
        if let Err(e) = storage.save_json(&partition_key(part), &bytes) {
            let unsaved = std::iter::once(part)
                .chain(parts.map(|(part, _)| part))
                .collect();
            return Err((unsaved, had_live, e));
        }
    }
    if let Some(live) = writes.live {
        storage
            .save_json(SPEED_LIVE_KEY, &live)
            .map_err(|e| (Vec::new(), true, e))?;
    }
    storage
        .save_json(STATS_STORE_KEY, &writes.main)
        .map_err(|e| (Vec::new(), had_live, e))
}

fn build_view(store: &DownloadStatsStore, query: DownloadStatsQuery) -> DownloadStatsView {
    let start = query.start.min(query.end);
    let end = query.start.max(query.end);
    let mut monthly: BTreeMap<String, BTreeMap<String, u64>> = BTreeMap::new();
    let mut speed_protocols: BTreeMap<String, ()> = BTreeMap::new();
    let mut speed = Vec::new();

    for (minute, bucket) in store.speed.range(start..=end) {
        let mut point_protocols = Vec::new();
        for (protocol, agg) in &bucket.protocols {
            speed_protocols.entry(protocol.to_string()).or_default();
            point_protocols.push(ProtocolSpeedPoint {
                protocol: protocol.to_string(),
                download_speed: avg(agg.download_sum, agg.samples),
                upload_speed: avg(agg.upload_sum, agg.samples),
                received_bytes: agg.received_bytes,
                samples: agg.samples,
            });
        }
        speed.push(SpeedPoint {
            minute: *minute,
            protocols: point_protocols,
        });
    }

    for (month, protocols) in &store.monthly {
        if month >= &query.start_month && month <= &query.end_month {
            monthly.insert(month.clone(), protocols.clone());
        }
    }

    let monthly = monthly
        .into_iter()
        .map(|(month, protocols)| {
            let protocols = protocol_totals(protocols);
            let total = protocols.iter().map(|p| p.received_bytes).sum();
            MonthlyProtocolTotal {
                month,
                total,
                protocols,
            }
        })
        .collect::<Vec<_>>();

    let mut protocol_map: BTreeMap<String, u64> = BTreeMap::new();
    for month in &monthly {
        for item in &month.protocols {
            *protocol_map.entry(item.protocol.clone()).or_default() += item.received_bytes;
        }
    }
    for protocol in speed_protocols.keys() {
        protocol_map.entry(protocol.clone()).or_default();
    }
    let protocol_totals = protocol_totals(protocol_map);

    DownloadStatsView {
        monthly,
        speed,
        protocol_totals,
    }
}

fn merge_store(
    store: &mut DownloadStatsStore,
    incoming: DownloadStatsStore,
    dirty_parts: &mut BTreeSet<i64>,
) -> bool {
    let mut changed = false;
    for (gid, baseline) in incoming.baselines {
        changed |= !store.baselines.contains_key(&gid);
        store
            .baselines
            .entry(gid)
            .and_modify(|current| {
                changed |= baseline.completed_length > current.completed_length
                    || baseline.seen_minute > current.seen_minute;
                let seen_minute = current.seen_minute.max(baseline.seen_minute);
                if baseline.completed_length > current.completed_length {
                    *current = baseline.clone();
                }
                current.seen_minute = seen_minute;
            })
            .or_insert(baseline);
    }

    for (month, protocols) in incoming.monthly {
        changed |= !store.monthly.contains_key(&month);
        let target = store.monthly.entry(month).or_default();
        for (protocol, bytes) in protocols {
            changed |= target.get(&protocol).is_none_or(|current| bytes > *current);
            let target_bytes = target.entry(protocol).or_default();
            *target_bytes = (*target_bytes).max(bytes);
        }
    }

    for (minute, bucket) in incoming.speed {
        if insert_bucket(&mut store.speed, minute, bucket) {
            dirty_parts.insert(speed_partition(minute));
            changed = true;
        }
    }
    changed
}

fn insert_bucket(
    speed: &mut BTreeMap<i64, SpeedMinuteBucket>,
    minute: i64,
    bucket: SpeedMinuteBucket,
) -> bool {
    let target = match speed.entry(minute) {
        Entry::Vacant(entry) => {
            entry.insert(bucket);
            return true;
        }
        Entry::Occupied(entry) => entry.into_mut(),
    };
    let mut changed = false;
    if target.month.is_empty() && !bucket.month.is_empty() {
        target.month = bucket.month;
        changed = true;
    }
    for (protocol, agg) in bucket.protocols {
        let len = target.protocols.len();
        let target_agg = aggregate_mut(&mut target.protocols, &protocol);
        let before = target_agg.clone();
        target_agg.download_sum = target_agg.download_sum.max(agg.download_sum);
        target_agg.upload_sum = target_agg.upload_sum.max(agg.upload_sum);
        target_agg.samples = target_agg.samples.max(agg.samples);
        target_agg.received_bytes = target_agg.received_bytes.max(agg.received_bytes);
        changed |= *target_agg != before;
        changed |= target.protocols.len() != len;
    }
    changed
}

fn aggregate_mut<'a>(
    protocols: &'a mut Vec<(Box<str>, SpeedAggregate)>,
    name: &str,
) -> &'a mut SpeedAggregate {
    let at = protocols
        .binary_search_by(|(other, _)| (**other).cmp(name))
        .unwrap_or_else(|at| {
            protocols.reserve_exact(1);
            protocols.insert(at, (name.into(), SpeedAggregate::default()));
            at
        });
    &mut protocols[at].1
}

fn protocol_totals(protocols: BTreeMap<String, u64>) -> Vec<ProtocolTotal> {
    let mut result = protocols
        .into_iter()
        .map(|(protocol, received_bytes)| ProtocolTotal {
            protocol,
            received_bytes,
        })
        .collect::<Vec<_>>();
    result.sort_by(|a, b| {
        b.received_bytes
            .cmp(&a.received_bytes)
            .then_with(|| a.protocol.cmp(&b.protocol))
    });
    result
}

fn prune_speed(state: &mut StatsState, current_minute: i64) {
    let cutoff = current_minute.saturating_sub(SPEED_RETENTION_SECS);
    while let Some(entry) = state.store.speed.first_entry() {
        if *entry.key() >= cutoff {
            break;
        }
        state.dirty_parts.insert(speed_partition(*entry.key()));
        entry.remove();
    }
    let cutoff_part = speed_partition(cutoff);
    state
        .dirty_parts
        .extend(state.speed_parts.range(..cutoff_part).copied());
    state.unread_parts.retain(|&part| part >= cutoff_part);
    if state.live_day.is_some_and(|day| day < speed_day(cutoff)) {
        state.live_day = None;
        state.wipe_live = true;
    }
}

fn prune_baselines(baselines: &mut HashMap<String, TaskBaseline>, current_minute: i64) {
    let cutoff = current_minute.saturating_sub(BASELINE_RETENTION_SECS);
    baselines.retain(|_, baseline| {
        if baseline.seen_minute == 0 {
            baseline.seen_minute = current_minute;
        }
        baseline.seen_minute >= cutoff
    });
}

fn current_secs() -> i64 {
    i64::try_from(crate::engine::util::now_secs()).unwrap_or(i64::MAX)
}

fn speed_partition(minute: i64) -> i64 {
    minute.div_euclid(SPEED_PARTITION_SECS)
}

fn recent_partitions(now: i64) -> RangeInclusive<i64> {
    speed_partition(now.saturating_sub(SPEED_RETENTION_SECS))..=speed_partition(now)
}

fn partition_range(part: i64) -> Range<i64> {
    let start = part.saturating_mul(SPEED_PARTITION_SECS);
    start..start.saturating_add(SPEED_PARTITION_SECS)
}

fn partition_key(part: i64) -> String {
    format!("{SPEED_PART_KEY_PREFIX}{part}")
}

fn speed_day(minute: i64) -> i64 {
    minute.div_euclid(SPEED_DAY_SECS)
}

fn day_range(day: i64) -> Range<i64> {
    let start = day.saturating_mul(SPEED_DAY_SECS);
    start..start.saturating_add(SPEED_DAY_SECS)
}

fn stored_bytes<T: Serialize>(data: &T) -> Result<Vec<u8>, String> {
    #[derive(Serialize)]
    struct Stored<'a, T> {
        data: &'a T,
    }
    serde_json::to_vec(&Stored { data }).map_err(|e| format!("Serialize stats failed: {e}"))
}

fn avg(sum: u64, samples: u64) -> u64 {
    sum.checked_div(samples).unwrap_or(0)
}

fn normalize_kind(kind: &str) -> String {
    let trimmed = kind.trim().to_ascii_lowercase();
    if trimmed.is_empty() {
        "unknown".to_string()
    } else {
        trimmed
    }
}

fn normalize_month(month: &str) -> String {
    let trimmed = month.trim();
    if is_valid_month(trimmed) {
        trimmed.to_string()
    } else {
        "unknown".to_string()
    }
}

fn normalize_query(mut query: DownloadStatsQuery) -> Result<DownloadStatsQuery, String> {
    query.start_month = validate_query_month(&query.start_month, "startMonth")?;
    query.end_month = validate_query_month(&query.end_month, "endMonth")?;
    if query.start_month > query.end_month {
        std::mem::swap(&mut query.start_month, &mut query.end_month);
    }
    Ok(query)
}

fn validate_query_month(month: &str, field: &str) -> Result<String, String> {
    let trimmed = month.trim();
    if is_valid_month(trimmed) {
        Ok(trimmed.to_string())
    } else {
        Err(format!("Invalid {field}: expected YYYY-MM"))
    }
}

fn is_valid_month(month: &str) -> bool {
    if month.len() != 7 || month.as_bytes().get(4) != Some(&b'-') {
        return false;
    }
    if !month[..4].bytes().all(|b| b.is_ascii_digit())
        || !month[5..].bytes().all(|b| b.is_ascii_digit())
    {
        return false;
    }
    matches!(month[5..].parse::<u8>(), Ok(1..=12))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::traits::FileStorage;
    use serde_json::json;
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

    const LIVE: &str = "download_history_speed_live";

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

            let busy = BusyKeyStorage::new(&dir, SPEED_LIVE_KEY.to_string());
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

        let mut main = stored(&*storage, STATS_STORE_KEY);
        assert_eq!(main["speedLive"], json!(true));
        main.as_object_mut().unwrap().remove("speedLive");
        storage
            .save(STATS_STORE_KEY, &json!({ "data": main }))
            .unwrap();
        assert_eq!(reloaded_view(storage.clone()).await, before);

        storage
            .save(&part_key(656), &json!({ "data": {} }))
            .unwrap();
        storage
            .save(
                STATS_STORE_KEY,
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
        assert_eq!(stored(&*storage, LIVE), json!({}));
        assert!(stored(&*storage, STATS_STORE_KEY)
            .get("speedLive")
            .is_none());
        assert_eq!(reloaded_view(storage.clone()).await["speed"], json!([]));

        record_at(&mgr, &[BASE + 120]).await;
        assert_eq!(keys(&*storage, LIVE), minutes(&[BASE + 120]));
        assert_eq!(keys(&*storage, &part_key(656)), minutes(&[BASE + 120]));

        let fresh = DownloadStatsManager::new(storage.clone());
        fresh.load_at(BASE + DAY).unwrap();
        fresh.clear_sync_at(BASE + DAY).unwrap();
        assert_eq!(stored(&*storage, LIVE), json!({}));
    }

    #[tokio::test]
    async fn a_second_flush_of_the_first_minute_survives_a_reload() {
        let dir = TempDir::new().unwrap();
        let storage = file_storage(&dir);
        let mgr = DownloadStatsManager::new(storage.clone());
        record_at(&mgr, &[BASE, BASE]).await;
        assert_eq!(reloaded_view(storage).await, whole_view(&mgr).await);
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

        let mut remote = mgr.export().await;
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

    #[tokio::test]
    async fn protocols_hold_no_spare_room_and_stay_sorted() {
        fn check(mgr_speed: &BTreeMap<i64, SpeedMinuteBucket>) {
            for bucket in mgr_speed.values() {
                assert_eq!(bucket.protocols.capacity(), bucket.protocols.len());
                assert!(bucket
                    .protocols
                    .windows(2)
                    .all(|pair| pair[0].0 < pair[1].0));
            }
        }

        let dir = TempDir::new().unwrap();
        let storage = file_storage(&dir);
        let mgr = DownloadStatsManager::new(storage.clone());
        let kinds = ["torrent", "http", "ed2k"];
        let tasks = kinds.map(|kind| DownloadStatsTaskInput {
            kind: kind.to_string(),
            ..task(kind, 100, 10)
        });
        record_at(&mgr, &[BASE]).await;
        mgr.record_minute(at(BASE + 60, tasks.into()))
            .await
            .unwrap();
        mgr.with_store(|store| check(&store.speed)).await;

        let loaded = DownloadStatsManager::new(storage);
        loaded.load_at(BASE + DAY).unwrap();
        loaded.with_store(|store| check(&store.speed)).await;
        assert_eq!(whole_view(&loaded).await, whole_view(&mgr).await);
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
        let exported = mgr.export().await;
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

    #[tokio::test]
    async fn first_minute_counts_observed_delta() {
        let dir = TempDir::new().unwrap();
        let storage: Arc<dyn StorageBackend> = Arc::new(FileStorage::new(dir.path().to_path_buf()));
        let mgr = DownloadStatsManager::new(storage);

        mgr.record_minute(DownloadStatsMinuteInput {
            minute: 1_700_000_000,
            month: "2023-11".to_string(),
            tasks: vec![DownloadStatsTaskInput {
                first_completed_length: Some(100),
                ..task("a", 160, 20)
            }],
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
        assert_eq!(view.protocol_totals[0].received_bytes, 60);
    }

    #[tokio::test]
    async fn query_rejects_invalid_months() {
        let dir = TempDir::new().unwrap();
        let storage: Arc<dyn StorageBackend> = Arc::new(FileStorage::new(dir.path().to_path_buf()));
        let mgr = DownloadStatsManager::new(storage);

        let err = mgr
            .query(DownloadStatsQuery {
                start: 0,
                end: 0,
                start_month: "2023-1".to_string(),
                end_month: "abcd-ef".to_string(),
            })
            .await
            .unwrap_err();
        assert!(err.contains("startMonth"));
    }

    #[test]
    fn unreadable_data_is_kept_when_load_fails() {
        let dir = TempDir::new().unwrap();
        let storage: Arc<dyn StorageBackend> = Arc::new(FileStorage::new(dir.path().to_path_buf()));
        let stored = serde_json::json!({
            "data": {"version": 1, "baselines": 5, "monthly": {}, "speed": {}}
        });
        storage.save(STATS_STORE_KEY, &stored).unwrap();

        assert!(DownloadStatsManager::new(storage).load().is_err());

        let prefix = format!("{STATS_STORE_KEY}.unreadable-");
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

    #[test]
    fn normalize_month_rejects_non_digit_or_bad_month() {
        assert_eq!(normalize_month("2023-11"), "2023-11");
        assert_eq!(normalize_month("abcd-ef"), "unknown");
        assert_eq!(normalize_month("0000-00"), "unknown");
        assert_eq!(normalize_month("2023-13"), "unknown");
    }

    #[test]
    fn protocol_totals_include_monthly_protocols_without_speed() {
        let mut store = DownloadStatsStore::default();
        store
            .monthly
            .entry("2023-11".to_string())
            .or_default()
            .insert("http".to_string(), 100);
        store
            .monthly
            .entry("2023-11".to_string())
            .or_default()
            .insert("torrent".to_string(), 50);
        store.speed.insert(
            1_700_000_000,
            SpeedMinuteBucket {
                month: "2023-11".to_string(),
                protocols: vec![(
                    "http".into(),
                    SpeedAggregate {
                        received_bytes: 10,
                        ..SpeedAggregate::default()
                    },
                )],
            },
        );

        let view = build_view(
            &store,
            DownloadStatsQuery {
                start: 1_699_999_000,
                end: 1_700_001_000,
                start_month: "2023-11".to_string(),
                end_month: "2023-11".to_string(),
            },
        );

        assert_eq!(view.protocol_totals.len(), 2);
        assert_eq!(view.protocol_totals[0].protocol, "http");
        assert_eq!(view.protocol_totals[0].received_bytes, 100);
        assert_eq!(view.protocol_totals[1].protocol, "torrent");
        assert_eq!(view.protocol_totals[1].received_bytes, 50);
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

        let main = stored(&*storage, STATS_STORE_KEY);
        assert_eq!(main["speed"], json!({}));
        assert_eq!(main["speedParts"], json!([656]));
        assert_eq!(keys(&*storage, &part_key(656)), minutes(&[BASE]));
        assert_eq!(keys(&*storage, LIVE), minutes(&[BASE, BASE + 60]));

        mgr.record_minute(at(BASE + 40 * DAY, vec![task("a", 200, 30)]))
            .await
            .unwrap();

        let main = stored(&*storage, STATS_STORE_KEY);
        assert_eq!(main["speedParts"], json!([656, 657]));
        assert_eq!(keys(&*storage, &part_key(656)), minutes(&[BASE, BASE + 60]));
        assert_eq!(keys(&*storage, LIVE), minutes(&[BASE + 40 * DAY]));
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
            BTreeMap::from([(STATS_STORE_KEY.to_string(), 1), (LIVE.to_string(), 1)])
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
                STATS_STORE_KEY,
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

        let main = stored(&*storage, STATS_STORE_KEY);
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

        let exported = mgr.export().await;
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

        let old: OldStore = serde_json::from_value(stored(&*storage, STATS_STORE_KEY)).unwrap();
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

        let main = stored(&*storage, STATS_STORE_KEY);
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

        let exported = mgr.export().await;
        let gids: Vec<_> = exported["baselines"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(gids, vec!["b".to_string()]);

        mgr.record_minute(at(BASE + 31 * DAY + 60, vec![task("a", 300, 10)]))
            .await
            .unwrap();
        assert_eq!(mgr.export().await["monthly"], json!({}));
    }

    #[tokio::test]
    async fn a_missing_partition_does_not_fail_the_load() {
        let dir = TempDir::new().unwrap();
        let storage = file_storage(&dir);
        storage
            .save(
                STATS_STORE_KEY,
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

        let exported = mgr.export().await;
        let minutes: Vec<_> = exported["speed"]
            .as_object()
            .unwrap()
            .keys()
            .cloned()
            .collect();
        assert_eq!(minutes, vec![BASE.to_string()]);
    }

    #[tokio::test]
    async fn clear_empties_every_listed_partition() {
        async fn record_two_partitions(mgr: &DownloadStatsManager) {
            mgr.record_minute(at(BASE, vec![task("a", 100, 10)]))
                .await
                .unwrap();
            mgr.record_minute(at(BASE + 40 * DAY, vec![task("a", 200, 20)]))
                .await
                .unwrap();
        }

        fn assert_cleared(storage: &dyn StorageBackend) {
            assert_eq!(stored(storage, STATS_STORE_KEY)["speedParts"], json!([]));
            assert_eq!(stored(storage, &part_key(656)), json!({}));
            assert_eq!(stored(storage, &part_key(657)), json!({}));
        }

        let dir = TempDir::new().unwrap();
        let storage = file_storage(&dir);
        let mgr = DownloadStatsManager::new(storage.clone());

        record_two_partitions(&mgr).await;
        mgr.clear().await.unwrap();
        assert_cleared(&*storage);

        record_two_partitions(&mgr).await;
        let fresh = DownloadStatsManager::new(storage.clone());
        fresh.load().unwrap();
        fresh.clear_sync().unwrap();
        assert_cleared(&*storage);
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
                STATS_STORE_KEY,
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
        assert_eq!(
            stored(&*storage, STATS_STORE_KEY)["speedParts"],
            json!([656, 657])
        );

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
                STATS_STORE_KEY,
                &json!({"data": {"version": 2, "baselines": 5, "monthly": {}, "speed": {}}}),
            )
            .unwrap();

        let mgr = DownloadStatsManager::new(storage.clone());
        assert!(mgr.load_at(now).is_err());
        mgr.clear_sync_at(now).unwrap();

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
    async fn clear_waits_for_in_flight_save_and_is_not_overwritten() {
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

        let clear_mgr = Arc::clone(&mgr);
        let clear_task = tokio::spawn(async move { clear_mgr.clear().await });

        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        assert!(
            !clear_task.is_finished(),
            "clear must wait for the earlier save to finish"
        );

        release_tx.send(()).unwrap();
        save_task.await.unwrap().unwrap();
        clear_task.await.unwrap().unwrap();

        assert_eq!(stored(&*storage, STATS_STORE_KEY)["monthly"], json!({}));
        assert_eq!(stored(&*storage, STATS_STORE_KEY)["speedParts"], json!([]));
        assert_eq!(stored(&*storage, &part_key(656)), json!({}));

        let reloaded = DownloadStatsManager::new(storage);
        reloaded.load().unwrap();
        let view = whole_view(&reloaded).await;
        assert_eq!(view["monthly"], json!([]));
        assert_eq!(view["speed"], json!([]));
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

        assert_eq!(stored(&*storage, STATS_STORE_KEY)["monthly"], json!({}));
        assert_eq!(stored(&*storage, STATS_STORE_KEY)["speedParts"], json!([]));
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
    async fn noop_merge_skips_writes_and_pruning_wipes_expired_live_day() {
        let dir = TempDir::new().unwrap();
        let counting = Arc::new(CountingStorage {
            inner: FileStorage::new(dir.path().to_path_buf()),
            saves: Default::default(),
        });
        let mgr = DownloadStatsManager::new(counting.clone());
        record_at(&mgr, &[BASE]).await;

        counting.saves.lock().unwrap().clear();
        let snapshot = mgr.export().await;
        assert!(!mgr.merge(snapshot).await.unwrap());
        assert!(counting.saves.lock().unwrap().is_empty());

        let newer = BASE + 366 * DAY;
        assert!(mgr
            .merge(json!({
                "version": 2,
                "baselines": {},
                "monthly": {},
                "speed": { newer.to_string(): bucket_json(10, 50) }
            }))
            .await
            .unwrap());
        assert_eq!(stored(&*counting, LIVE), json!({}));
        assert!(stored(&*counting, STATS_STORE_KEY)
            .get("speedLive")
            .is_none());

        mgr.clear().await.unwrap();
        counting.saves.lock().unwrap().clear();
        assert!(!mgr
            .merge(json!({
                "version": 2,
                "baselines": {},
                "monthly": {},
                "speed": {}
            }))
            .await
            .unwrap());
        assert!(counting.saves.lock().unwrap().is_empty());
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
        assert_eq!(stored(&*crashing, LIVE), json!({}));
        assert!(stored(&*crashing, STATS_STORE_KEY)
            .get("speedLive")
            .is_none());
    }

    #[tokio::test(flavor = "current_thread")]
    async fn reread_live_and_reread_parts_run_off_the_tokio_worker_thread() {
        let dir = TempDir::new().unwrap();
        let storage = file_storage(&dir);
        let writer = DownloadStatsManager::new(storage.clone());
        record_at(&writer, &[BASE, BASE + 60, BASE + DAY]).await;

        struct ThreadCheckStorage {
            inner: FileStorage,
            busy: std::sync::Mutex<BTreeSet<String>>,
            worker_thread: std::thread::ThreadId,
            reread_threads: std::sync::Mutex<Vec<(String, std::thread::ThreadId)>>,
        }
        impl StorageBackend for ThreadCheckStorage {
            fn load(&self, key: &str) -> Result<Option<Value>, String> {
                if self.busy.lock().unwrap().remove(key) {
                    return Err("busy".to_string());
                }
                if key == SPEED_LIVE_KEY || key == part_key(656) {
                    self.reread_threads
                        .lock()
                        .unwrap()
                        .push((key.to_string(), std::thread::current().id()));
                }
                self.inner.load(key)
            }
            fn save(&self, key: &str, value: &Value) -> Result<(), String> {
                self.inner.save(key, value)
            }
        }

        let worker_thread = std::thread::current().id();
        let checked = Arc::new(ThreadCheckStorage {
            inner: FileStorage::new(dir.path().to_path_buf()),
            busy: std::sync::Mutex::new(BTreeSet::from([
                SPEED_LIVE_KEY.to_string(),
                part_key(656),
            ])),
            worker_thread,
            reread_threads: Default::default(),
        });
        let mgr = DownloadStatsManager::new(checked.clone());
        mgr.load_at(BASE + DAY).unwrap();
        checked.reread_threads.lock().unwrap().clear();

        mgr.record_minute(at(BASE + 2 * DAY, vec![task("a", 500, 10)]))
            .await
            .unwrap();

        let reads = checked.reread_threads.lock().unwrap().clone();
        assert!(reads.iter().any(|(k, _)| k == SPEED_LIVE_KEY), "{reads:?}");
        assert!(reads.iter().any(|(k, _)| k == &part_key(656)), "{reads:?}");
        for (key, tid) in &reads {
            assert_ne!(*tid, checked.worker_thread, "{key} read on worker thread");
        }
    }

    #[tokio::test]
    async fn load_persists_index_when_live_recovers_an_unlisted_partition() {
        let dir = TempDir::new().unwrap();
        let crashing = Arc::new(CrashingStorage {
            inner: FileStorage::new(dir.path().to_path_buf()),
            saves_left: usize::MAX.into(),
        });
        let mgr = DownloadStatsManager::new(crashing.clone());
        record_at(&mgr, &[BASE]).await;

        // Crash before writing STATS_STORE_KEY so part 657 is unlisted on disk
        *crashing.saves_left.lock().unwrap() = 3;
        assert!(mgr
            .record_minute(at(BASE + 30 * DAY, vec![task("a", 200, 10)]))
            .await
            .is_err());
        assert_eq!(
            stored(&*crashing, STATS_STORE_KEY)["speedParts"],
            json!([656])
        );

        *crashing.saves_left.lock().unwrap() = usize::MAX;
        let recovered = DownloadStatsManager::new(crashing.clone());
        recovered.load_at(BASE + 30 * DAY).unwrap();
        assert_eq!(
            stored(&*crashing, STATS_STORE_KEY)["speedParts"],
            json!([656, 657])
        );
    }
}
