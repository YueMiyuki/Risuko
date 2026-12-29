use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::ops::{Range, RangeInclusive};

use serde::{Deserialize, Serialize};

use super::state::State;
use super::store::{Speed, TaskBaseline, SPEED_DAY_SECS, SPEED_RETENTION_SECS, STATS_VERSION};
use crate::traits::{keep_unreadable_copy, StorageBackend};

// The main record holds baselines and monthly totals. Speed is in one file per 30 days, and the
// minutes of the newest day are in a file of their own so that a minute rewrites little
pub(super) const MAIN_KEY: &str = "download_history_stats";
pub(super) const LIVE_KEY: &str = "download_history_speed_live";
const PART_KEY_PREFIX: &str = "download_history_speed_";
const PART_SECS: i64 = 30 * 24 * 60 * 60;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct StoredMain<'a> {
    version: u32,
    baselines: &'a HashMap<String, TaskBaseline>,
    monthly: &'a BTreeMap<String, BTreeMap<String, u64>>,
    // Empty since version 2, older builds still require it
    speed: Speed,
    speed_parts: &'a BTreeSet<i64>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    speed_live: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct StoredIndex {
    #[serde(default)]
    pub(super) speed_parts: Vec<i64>,
    #[serde(default)]
    pub(super) speed_live: bool,
}

pub(super) struct Writes {
    parts: Vec<(i64, Vec<u8>)>,
    live: Option<Vec<u8>>,
    main: Vec<u8>,
}

pub(super) struct Unsaved {
    pub(super) parts: Vec<i64>,
    pub(super) had_live: bool,
    pub(super) error: String,
}

impl Writes {
    pub(super) fn take(state: &mut State) -> Result<Self, String> {
        let mut speed_parts = state.speed_parts.clone();
        let mut parts = Vec::with_capacity(state.dirty_parts.len());
        for &part in &state.dirty_parts {
            let buckets: BTreeMap<_, _> = state.store.speed.range(part_range(part)).collect();
            if buckets.is_empty() {
                speed_parts.remove(&part);
            } else {
                speed_parts.insert(part);
            }
            parts.push((part, stored_bytes(&buckets)?));
        }
        let live = if state.live_day.is_some() || state.wipe_live {
            let buckets: BTreeMap<_, _> = state
                .live_day
                .into_iter()
                .flat_map(|day| state.store.speed.range(day_range(day)))
                .collect();
            Some(stored_bytes(&buckets)?)
        } else {
            None
        };
        let main = stored_bytes(&StoredMain {
            version: STATS_VERSION,
            baselines: &state.store.baselines,
            monthly: &state.store.monthly,
            speed: Speed::new(),
            speed_parts: &speed_parts,
            speed_live: state.live_day.is_some(),
        })?;
        state.speed_parts = speed_parts;
        state.dirty_parts.clear();
        state.wipe_live = false;
        Ok(Self { parts, live, main })
    }

    // The main record goes last, so that it never lists what is not there yet
    pub(super) fn write(self, storage: &dyn StorageBackend) -> Result<(), Unsaved> {
        let had_live = self.live.is_some();
        let failed = |parts, had_live, error| Unsaved {
            parts,
            had_live,
            error,
        };
        let mut parts = self.parts.into_iter();
        while let Some((part, bytes)) = parts.next() {
            if let Err(e) = storage.save_json(&part_key(part), &bytes) {
                let rest = std::iter::once(part).chain(parts.map(|(part, _)| part));
                return Err(failed(rest.collect(), had_live, e));
            }
        }
        if let Some(live) = self.live {
            storage
                .save_json(LIVE_KEY, &live)
                .map_err(|e| failed(Vec::new(), true, e))?;
        }
        storage
            .save_json(MAIN_KEY, &self.main)
            .map_err(|e| failed(Vec::new(), had_live, e))
    }
}

fn stored_bytes<T: Serialize>(data: &T) -> Result<Vec<u8>, String> {
    #[derive(Serialize)]
    struct Stored<'a, T> {
        data: &'a T,
    }
    serde_json::to_vec(&Stored { data }).map_err(|e| format!("Serialize stats failed: {e}"))
}

// An error means the file may be fine but cannot be read now, damaged contents are set aside
pub(super) fn read_speed(storage: &dyn StorageBackend, key: &str) -> Result<Option<Speed>, String> {
    let Some(value) = storage.load(key)? else {
        return Ok(None);
    };
    let data = value.get("data").unwrap_or(&value);
    Ok(Some(Speed::deserialize(data).unwrap_or_else(|e| {
        tracing::warn!("Skipping unreadable stats partition {key}: {e}");
        keep_unreadable_copy(storage, key, &value);
        Speed::new()
    })))
}

pub(super) fn parts_holding_data(storage: &dyn StorageBackend, now: i64) -> Vec<i64> {
    recent_parts(now)
        .filter(|&part| match storage.load(&part_key(part)) {
            Ok(Some(value)) => !value
                .get("data")
                .unwrap_or(&value)
                .as_object()
                .is_some_and(serde_json::Map::is_empty),
            Ok(None) => false,
            Err(_) => true,
        })
        .collect()
}

pub(super) fn part_key(part: i64) -> String {
    format!("{PART_KEY_PREFIX}{part}")
}

pub(super) fn part_of(minute: i64) -> i64 {
    minute.div_euclid(PART_SECS)
}

pub(super) fn recent_parts(now: i64) -> RangeInclusive<i64> {
    part_of(now.saturating_sub(SPEED_RETENTION_SECS))..=part_of(now)
}

fn part_range(part: i64) -> Range<i64> {
    let start = part.saturating_mul(PART_SECS);
    start..start.saturating_add(PART_SECS)
}

pub(super) fn day_of(minute: i64) -> i64 {
    minute.div_euclid(SPEED_DAY_SECS)
}

pub(super) fn day_range(day: i64) -> Range<i64> {
    let start = day.saturating_mul(SPEED_DAY_SECS);
    start..start.saturating_add(SPEED_DAY_SECS)
}
