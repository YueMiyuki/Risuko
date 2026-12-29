use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, HashMap};

use serde::{Deserialize, Serialize};

pub(super) const STATS_VERSION: u32 = 2;
pub const SPEED_RETENTION_SECS: i64 = 365 * 24 * 60 * 60;
pub(super) const SPEED_DAY_SECS: i64 = 24 * 60 * 60;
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

impl SpeedMinuteBucket {
    fn protocol(&mut self, name: &str) -> &mut SpeedAggregate {
        let at = self
            .protocols
            .binary_search_by(|(other, _)| (**other).cmp(name))
            .unwrap_or_else(|at| {
                self.protocols.reserve_exact(1);
                self.protocols
                    .insert(at, (name.into(), SpeedAggregate::default()));
                at
            });
        &mut self.protocols[at].1
    }
}

mod protocol_map {
    use std::collections::BTreeMap;

    use serde::{Deserialize, Deserializer, Serializer};

    use super::SpeedAggregate;

    pub fn serialize<S: Serializer>(
        list: &[(Box<str>, SpeedAggregate)],
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_map(list.iter().map(|(name, total)| (name, total)))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<(Box<str>, SpeedAggregate)>, D::Error> {
        let map = BTreeMap::<Box<str>, SpeedAggregate>::deserialize(deserializer)?;
        Ok(map.into_iter().collect())
    }
}

pub(super) type Speed = BTreeMap<i64, SpeedMinuteBucket>;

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

impl DownloadStatsStore {
    // `minute` is the start of a minute
    pub(super) fn record(&mut self, minute: i64, month: &str, tasks: Vec<DownloadStatsTaskInput>) {
        let month = if is_valid_month(month.trim()) {
            month.trim()
        } else {
            "unknown"
        };
        for task in tasks {
            let gid = task.gid.trim();
            if gid.is_empty() {
                continue;
            }
            let kind = match task.kind.trim() {
                "" => "unknown".to_string(),
                kind => kind.to_ascii_lowercase(),
            };
            let first = task.first_completed_length.unwrap_or(task.completed_length);
            let baseline = self
                .baselines
                .entry(gid.to_string())
                .or_insert_with(|| TaskBaseline {
                    completed_length: first,
                    ..TaskBaseline::default()
                });
            if task.starts_over {
                baseline.completed_length = first;
            }
            let received = task
                .completed_length
                .saturating_sub(baseline.completed_length);
            baseline.completed_length = task.completed_length;
            baseline.kind.clone_from(&kind);
            baseline.seen_minute = minute;

            if received > 0 {
                let total = self
                    .monthly
                    .entry(month.to_string())
                    .or_default()
                    .entry(kind.clone())
                    .or_default();
                *total = total.saturating_add(received);
            }

            let bucket = self
                .speed
                .entry(minute)
                .or_insert_with(|| SpeedMinuteBucket {
                    month: month.to_string(),
                    protocols: Vec::new(),
                });
            let speed = bucket.protocol(&kind);
            speed.download_sum = speed.download_sum.saturating_add(task.download_speed_sum);
            speed.upload_sum = speed.upload_sum.saturating_add(task.upload_speed_sum);
            speed.samples = speed.samples.saturating_add(task.samples.max(1));
            speed.received_bytes = speed.received_bytes.saturating_add(received);
        }

        let cutoff = minute.saturating_sub(BASELINE_RETENTION_SECS);
        self.baselines.retain(|_, baseline| {
            if baseline.seen_minute == 0 {
                baseline.seen_minute = minute;
            }
            baseline.seen_minute >= cutoff
        });
    }

    // Keeps the larger number of each pair, so that merging the same data twice changes nothing;
    // returns whether anything changed and the minutes that did
    pub(super) fn merge(&mut self, incoming: Self) -> (bool, Vec<i64>) {
        let mut changed = false;
        for (gid, theirs) in incoming.baselines {
            match self.baselines.get_mut(&gid) {
                Some(ours) => {
                    let seen_minute = ours.seen_minute.max(theirs.seen_minute);
                    changed |= seen_minute > ours.seen_minute;
                    if theirs.completed_length > ours.completed_length {
                        *ours = theirs;
                        changed = true;
                    }
                    ours.seen_minute = seen_minute;
                }
                None => {
                    self.baselines.insert(gid, theirs);
                    changed = true;
                }
            }
        }
        for (month, protocols) in incoming.monthly {
            changed |= !self.monthly.contains_key(&month);
            let ours = self.monthly.entry(month).or_default();
            for (protocol, bytes) in protocols {
                changed |= ours.get(&protocol).is_none_or(|current| bytes > *current);
                let total = ours.entry(protocol).or_default();
                *total = (*total).max(bytes);
            }
        }
        let mut minutes = Vec::new();
        for (minute, bucket) in incoming.speed {
            if merge_bucket(&mut self.speed, minute, bucket) {
                minutes.push(minute);
            }
        }
        (changed || !minutes.is_empty(), minutes)
    }
}

pub(super) fn merge_bucket(speed: &mut Speed, minute: i64, theirs: SpeedMinuteBucket) -> bool {
    let ours = match speed.entry(minute) {
        Entry::Vacant(entry) => {
            entry.insert(theirs);
            return true;
        }
        Entry::Occupied(entry) => entry.into_mut(),
    };
    let mut changed = false;
    if ours.month.is_empty() && !theirs.month.is_empty() {
        ours.month = theirs.month;
        changed = true;
    }
    for (protocol, theirs) in theirs.protocols {
        let known = ours.protocols.len();
        let total = ours.protocol(&protocol);
        let before = total.clone();
        total.download_sum = total.download_sum.max(theirs.download_sum);
        total.upload_sum = total.upload_sum.max(theirs.upload_sum);
        total.samples = total.samples.max(theirs.samples);
        total.received_bytes = total.received_bytes.max(theirs.received_bytes);
        changed |= *total != before || ours.protocols.len() != known;
    }
    changed
}

pub(super) fn is_valid_month(month: &str) -> bool {
    month.split_once('-').is_some_and(|(year, number)| {
        year.len() == 4
            && number.len() == 2
            && year.bytes().all(|b| b.is_ascii_digit())
            && matches!(number.parse::<u8>(), Ok(1..=12))
    })
}
