use std::collections::{BTreeMap, HashMap};

use risuko_engine::engine::stats::{DownloadStatsStore, SpeedMinuteBucket, TaskBaseline};
use serde::{Serialize, Serializer};

use super::STATS_CATEGORY;

pub(super) const MAX_SETTINGS_BODY_BYTES: usize = 1_900_000;
const BODY_FRAME_BYTES: usize = 100;

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SharedStats<'a> {
    version: u32,
    baselines: &'a HashMap<String, TaskBaseline>,
    monthly: &'a BTreeMap<String, BTreeMap<String, u64>>,
    #[serde(serialize_with = "minutes_since")]
    speed: (&'a BTreeMap<i64, SpeedMinuteBucket>, Option<i64>),
}

fn minutes_since<S: Serializer>(
    (speed, since): &(&BTreeMap<i64, SpeedMinuteBucket>, Option<i64>),
    serializer: S,
) -> Result<S::Ok, S::Error> {
    let kept = since.map(|since| speed.range(since..));
    serializer.collect_map(kept.into_iter().flatten())
}

fn json_len<T: Serialize>(value: &T) -> Result<usize, String> {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    let mut count = Count(0);
    serde_json::to_writer(&mut count, value).map_err(|e| format!("Serialize stats failed: {e}"))?;
    Ok(count.0)
}

// The newest minutes that fit, every device keeps its own older ones
pub(crate) fn shared_stats(store: &DownloadStatsStore) -> Result<Option<SharedStats<'_>>, String> {
    let mut shared = SharedStats {
        version: store.version,
        baselines: &store.baselines,
        monthly: &store.monthly,
        speed: (&store.speed, None),
    };
    let mut len = json_len(&shared)? + BODY_FRAME_BYTES;
    if len > MAX_SETTINGS_BODY_BYTES {
        return Ok(None);
    }
    for (minute, bucket) in store.speed.iter().rev() {
        let quotes_colon_comma = 4;
        len += json_len(minute)? + json_len(bucket)? + quotes_colon_comma;
        if len > MAX_SETTINGS_BODY_BYTES {
            break;
        }
        shared.speed.1 = Some(*minute);
    }
    Ok(Some(shared))
}

pub(super) fn push_body(
    store: &DownloadStatsStore,
    base_rev: u64,
) -> Result<Option<Vec<u8>>, String> {
    #[derive(Serialize)]
    #[serde(rename_all = "camelCase")]
    struct Body<'a> {
        category: &'a str,
        data: SharedStats<'a>,
        base_rev: u64,
    }

    let Some(data) = shared_stats(store)? else {
        return Ok(None);
    };
    let body = Body {
        category: STATS_CATEGORY,
        data,
        base_rev,
    };
    serde_json::to_vec(&body)
        .map(Some)
        .map_err(|e| format!("Serialize stats failed: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn bucket() -> SpeedMinuteBucket {
        serde_json::from_value(json!({
            "month": "2026-12",
            "protocols": {
                "http": { "downloadSum": 1, "uploadSum": 1, "samples": 1, "receivedBytes": 1 }
            }
        }))
        .unwrap()
    }

    fn sent(store: &DownloadStatsStore) -> (usize, DownloadStatsStore) {
        let body = push_body(store, u64::MAX).unwrap().unwrap();
        let value: Value = serde_json::from_slice(&body).unwrap();
        let data = serde_json::from_value(value["data"].clone()).unwrap();
        (body.len(), data)
    }

    #[test]
    fn stats_that_do_not_fit_keep_their_newest_minutes() {
        let minute = |i: i64| 1_700_000_040 + i * 60;
        let mut store = DownloadStatsStore::default();
        store
            .monthly
            .insert("2026-12".into(), BTreeMap::from([("http".into(), 7)]));
        store.speed.insert(minute(0), bucket());
        assert_eq!(sent(&store).1.speed.len(), 1);

        store.speed = (0..20_000).map(|i| (minute(i), bucket())).collect();
        let (len, data) = sent(&store);
        assert!(
            len <= MAX_SETTINGS_BODY_BYTES && len > MAX_SETTINGS_BODY_BYTES - 300,
            "{len}"
        );
        assert_eq!(data.monthly, store.monthly);
        let first = 20_000 - data.speed.len() as i64;
        assert!(first > 0);
        assert!(data.speed.into_keys().eq((first..20_000).map(minute)));
    }
}
