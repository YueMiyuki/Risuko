use std::collections::HashSet;

use serde_json::{Map, Value};

use crate::preferences::{clamp_usenet_archive_limits, default_usenet_archive_limits};

pub(super) const USENET_PROFILES_KEY: &str = "usenet-profiles";
const PROFILE_KEY_PREFIX: &str = "usenet-profiles#";
const LIMITS_KEY: &str = "usenet-archive-limits";
const ADJUSTED_KEY: &str = "usenet-limits-adjusted";

pub(super) fn profile_dirty_key(id: &str) -> String {
    format!("{PROFILE_KEY_PREFIX}{id}")
}

// None lets the newer profile win, which is all an older dirty list can say
fn dirty_profile_ids(dirty: Option<&[String]>) -> Option<HashSet<&str>> {
    let dirty = dirty?;
    let ids: HashSet<&str> = dirty
        .iter()
        .filter_map(|key| key.strip_prefix(PROFILE_KEY_PREFIX))
        .collect();
    let is_whole_list = ids.is_empty() && dirty.iter().any(|key| key == USENET_PROFILES_KEY);
    (!is_whole_list).then_some(ids)
}

fn profiles(list: Option<&Value>) -> impl Iterator<Item = (&str, &Value)> {
    let mut seen = HashSet::new();
    list.and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|profile| Some((profile.get("id")?.as_str()?, profile)))
        .filter(move |(id, _)| !id.is_empty() && seen.insert(*id))
}

fn updated_at(profile: &Value) -> u64 {
    let at = profile.get("updatedAt");
    at.and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
        .unwrap_or(0)
}

fn merge_profiles(
    local: Option<&Value>,
    remote: Option<&Value>,
    dirty_ids: Option<&HashSet<&str>>,
) -> Value {
    let mut merged: Vec<(&str, &Value)> = profiles(local).collect();
    for (id, theirs) in profiles(remote) {
        let Some((_, ours)) = merged.iter_mut().find(|(ours, _)| *ours == id) else {
            merged.push((id, theirs));
            continue;
        };
        let keep_ours = match dirty_ids {
            Some(ids) => ids.contains(id),
            None => updated_at(ours) >= updated_at(theirs),
        };
        if !keep_ours {
            *ours = theirs;
        }
    }
    Value::Array(merged.into_iter().map(|(_, p)| p.clone()).collect())
}

pub(crate) fn merge_sync_conflict(
    category_id: &str,
    local: &Map<String, Value>,
    remote: &Map<String, Value>,
    dirty_keys: Option<&[String]>,
) -> Map<String, Value> {
    let mut merged = remote.clone();
    let keys: Vec<&String> = match dirty_keys {
        Some(dirty) => dirty.iter().collect(),
        None => local.keys().collect(),
    };
    for key in keys {
        if let Some(value) = local.get(key) {
            merged.insert(key.clone(), value.clone());
        }
    }
    if category_id == "usenet" {
        let list = merge_profiles(
            local.get(USENET_PROFILES_KEY),
            remote.get(USENET_PROFILES_KEY),
            dirty_profile_ids(dirty_keys).as_ref(),
        );
        merged.insert(USENET_PROFILES_KEY.into(), list);
    }
    merged
}

pub(crate) fn merge_usenet_category_for_apply(
    local: &Map<String, Value>,
    remote: &Map<String, Value>,
    dirty_keys: Option<&[String]>,
) -> Map<String, Value> {
    let mut out = remote.clone();
    let mut is_adjusted = out.get(ADJUSTED_KEY).and_then(Value::as_bool) == Some(true);
    if let Some(limits) = out.get_mut(LIMITS_KEY) {
        let (clamped, was_clamped) =
            clamp_usenet_archive_limits(limits, default_usenet_archive_limits());
        *limits = clamped;
        is_adjusted |= was_clamped;
    }
    let list = merge_profiles(
        local.get(USENET_PROFILES_KEY),
        remote.get(USENET_PROFILES_KEY),
        dirty_profile_ids(dirty_keys).as_ref(),
    );
    out.insert(USENET_PROFILES_KEY.into(), list);
    out.insert(ADJUSTED_KEY.into(), is_adjusted.into());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn dirty_profiles_win_and_new_ones_are_added() {
        let merged = merge_profiles(
            Some(&json!([{"id": "a", "host": "local", "updatedAt": 100}])),
            Some(&json!([
                {"id": "a", "host": "remote", "updatedAt": 200},
                {"id": "b", "host": "new", "updatedAt": 50}
            ])),
            Some(&HashSet::from(["a"])),
        );
        assert_eq!(merged[0]["host"], "local");
        assert_eq!(merged[1]["host"], "new");
        assert_eq!(merged.as_array().map(Vec::len), Some(2));
    }
}
