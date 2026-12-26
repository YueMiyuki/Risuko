use std::time::{SystemTime, UNIX_EPOCH};

use risuko_core::engine::usenet::UsenetProviderProfile;
use serde_json::{json, Value};

pub const KEY: &str = "usenet-profiles";

pub fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |since| {
        u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
    })
}

// The list is changed entry by entry: what this version cannot read is kept as it is
pub fn all(prefs: &Value) -> Vec<Value> {
    prefs[KEY].as_array().cloned().unwrap_or_default()
}

pub fn visible(all: &[Value]) -> Vec<UsenetProviderProfile> {
    let mut profiles: Vec<UsenetProviderProfile> = all
        .iter()
        .filter_map(|value| serde_json::from_value(value.clone()).ok())
        .filter(|profile: &UsenetProviderProfile| profile.deleted_at.is_none())
        .collect();
    profiles.sort_by_cached_key(|profile| (profile.priority, profile.name.to_lowercase()));
    profiles
}

fn change(mut all: Vec<Value>, id: &str, changes: Value) -> Vec<Value> {
    let found = all.iter_mut().find(|value| value["id"] == id);
    if let (Some(Value::Object(entry)), Value::Object(changes)) = (found, changes) {
        entry.extend(changes);
    }
    all
}

pub fn upsert(mut all: Vec<Value>, profile: &UsenetProviderProfile) -> Vec<Value> {
    let value = json!(profile);
    if all.iter().any(|known| known["id"] == profile.id.as_str()) {
        return change(all, &profile.id, value);
    }
    all.push(value);
    all
}

pub fn switch(all: Vec<Value>, id: &str, is_on: bool, now: u64) -> Vec<Value> {
    change(all, id, json!({ "enabled": is_on, "updatedAt": now }))
}

// Kept as a marked entry so cloud sync can tell other devices
pub fn remove(all: Vec<Value>, id: &str, now: u64) -> Vec<Value> {
    let gone = json!({ "enabled": false, "deletedAt": now, "updatedAt": now });
    change(all, id, gone)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removing_marks_the_entry_and_keeps_what_it_cannot_read() {
        let strange = json!({ "id": "x", "later": true });
        let known = json!({
            "id": "a", "name": "A", "host": "news", "port": 563,
            "securityMode": "implicit-tls", "enabled": true, "priority": 0,
            "maxConnections": 4, "allowPlain": false, "later": 1,
        });
        let after = remove(vec![strange.clone(), known], "a", 7);
        assert_eq!(after[0], strange);
        assert_eq!(after[1]["deletedAt"], 7);
        assert_eq!(after[1]["later"], 1);
        assert!(visible(&after).is_empty());
    }
}
