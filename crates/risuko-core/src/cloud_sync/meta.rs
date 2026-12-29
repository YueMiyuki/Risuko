use std::collections::{BTreeMap, BTreeSet, HashMap};

use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{Map, Value};

use super::merge::{profile_dirty_key, USENET_PROFILES_KEY};
use crate::config_keys::categories_for_key;

const TIMESTAMPS_KEY: &str = "cloud-sync-category-timestamps";
const REVS_KEY: &str = "cloud-sync-category-revs";
const DIRTY_KEY: &str = "cloud-sync-dirty-keys";

#[derive(Debug, Default)]
pub(crate) struct SyncMeta {
    pub timestamps: BTreeMap<String, u64>,
    pub revs: BTreeMap<String, u64>,
    pub dirty: BTreeMap<String, Vec<String>>,
}

fn entries<T: DeserializeOwned>(value: Option<&Value>) -> BTreeMap<String, T> {
    let map = value.and_then(Value::as_object);
    map.into_iter()
        .flatten()
        .filter_map(|(key, value)| Some((key.clone(), T::deserialize(value).ok()?)))
        .collect()
}

fn insert(updates: &mut Map<String, Value>, key: &str, value: &impl Serialize) {
    if let Ok(value) = serde_json::to_value(value) {
        updates.insert(key.into(), value);
    }
}

impl SyncMeta {
    pub(crate) fn read(user: &Map<String, Value>) -> Self {
        Self {
            timestamps: entries(user.get(TIMESTAMPS_KEY)),
            revs: entries(user.get(REVS_KEY)),
            dirty: entries(user.get(DIRTY_KEY)),
        }
    }

    pub(crate) fn write(&self, updates: &mut Map<String, Value>) {
        insert(updates, TIMESTAMPS_KEY, &self.timestamps);
        insert(updates, REVS_KEY, &self.revs);
        insert(updates, DIRTY_KEY, &self.dirty);
    }

    // Keys changed while the request was on its way stay dirty
    pub(crate) fn settle(
        &mut self,
        category: &str,
        timestamp: Option<u64>,
        rev: Option<u64>,
        synced: &[String],
    ) {
        let dirty = self.dirty.entry(category.to_string()).or_default();
        dirty.retain(|key| !synced.contains(key));
        let is_still_dirty = !dirty.is_empty();
        if let Some(timestamp) = timestamp {
            let own = self.timestamps.entry(category.to_string()).or_default();
            *own = if is_still_dirty {
                timestamp.max(*own)
            } else {
                timestamp
            };
        }
        if let Some(rev) = rev {
            self.revs.insert(category.to_string(), rev);
        }
    }
}

fn changed_profile_ids<'a>(before: Option<&'a Value>, after: Option<&'a Value>) -> Vec<&'a str> {
    fn by_id(list: Option<&Value>) -> HashMap<&str, &Value> {
        let profiles = list.and_then(Value::as_array).into_iter().flatten();
        profiles
            .filter_map(|p| Some((p.get("id")?.as_str()?, p)))
            .filter(|(id, _)| !id.is_empty())
            .collect()
    }
    let (before, after) = (by_id(before), by_id(after));
    let ids: BTreeSet<&str> = before.keys().chain(after.keys()).copied().collect();
    ids.into_iter()
        .filter(|id| before.get(id) != after.get(id))
        .collect()
}

pub(crate) fn mark_dirty_keys(
    user_updates: &mut Map<String, Value>,
    previous_user: &Map<String, Value>,
    system_updates: &Map<String, Value>,
) {
    // A new server address clears these in the same save
    let current = |key: &str| user_updates.get(key).or_else(|| previous_user.get(key));
    let mut timestamps: BTreeMap<String, u64> = entries(current(TIMESTAMPS_KEY));
    let mut dirty: BTreeMap<String, Vec<String>> = entries(current(DIRTY_KEY));
    let now = risuko_util::now_secs();
    let mut has_changes = false;

    for key in user_updates.keys().chain(system_updates.keys()) {
        let names = if key == USENET_PROFILES_KEY {
            let before = previous_user.get(key);
            let after = user_updates.get(key);
            let ids = changed_profile_ids(before, after);
            if !ids.is_empty() {
                ids.into_iter().map(profile_dirty_key).collect()
            } else if before != after {
                vec![key.clone()]
            } else {
                Vec::new()
            }
        } else {
            vec![key.clone()]
        };
        if names.is_empty() {
            continue;
        }
        for category in categories_for_key(key) {
            let list = dirty.entry(category.clone()).or_default();
            for name in &names {
                if !list.contains(name) {
                    list.push(name.clone());
                }
            }
            timestamps.insert(category, now);
            has_changes = true;
        }
    }

    if has_changes {
        insert(user_updates, DIRTY_KEY, &dirty);
        insert(user_updates, TIMESTAMPS_KEY, &timestamps);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn marks_the_usenet_profiles_that_differ() {
        let previous = object(json!({ "usenet-profiles": [
            {"id": "p1", "host": "a.example"},
            {"id": "p2", "host": "b.example"},
            {"id": "p3", "host": "c.example"}
        ]}));
        let mut updates = object(json!({ "usenet-profiles": [
            {"id": "p1", "host": "a.example"},
            {"id": "p2", "host": "b2.example"},
            {"id": "p4", "host": "d.example"}
        ]}));
        let before = risuko_util::now_secs();
        mark_dirty_keys(&mut updates, &previous, &Map::new());

        let meta = SyncMeta::read(&updates);
        assert!((before..=risuko_util::now_secs()).contains(&meta.timestamps["usenet"]));
        let expected = ["p2", "p3", "p4"].map(profile_dirty_key);
        assert_eq!(meta.dirty["usenet"], expected);
    }
}
