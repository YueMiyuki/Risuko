use std::collections::{HashMap, HashSet};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::cloud_auth::CloudAuthClient;
use crate::config_keys::{EFFECTIVE_SYNC_CATEGORIES, SYNC_REGISTRY};
use crate::preferences::{clamp_usenet_archive_limits, default_usenet_archive_limits};

pub const STATS_CATEGORY: &str = "stats";
pub const USENET_PROFILES_KEY: &str = "usenet-profiles";
const PROFILE_KEY_PREFIX: &str = "usenet-profiles#";
const MAX_PUSH_ATTEMPTS: usize = 3;
pub const PUSH_DELAY_MS: u64 = 500;
const PUSH_RETRY_BASE_MS: u64 = 30_000;
const PUSH_RETRY_MAX_MS: u64 = 10 * 60_000;

const SECRET_OPTION_PARTS: &[&str] = &[
    "passwd",
    "password",
    "passphrase",
    "secret",
    "token",
    "cookie",
    "private-key",
    "authorization",
];

const PROXY_SERVER_PATHS: &[&[&str]] = &[
    &["all-proxy"],
    &["p2p-proxy"],
    &["p2p-udp-proxy"],
    &["proxy", "server"],
    &["proxy", "http", "server"],
    &["proxy", "p2p", "server"],
    &["proxy", "p2p", "udp", "server"],
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyncStep {
    Skip,
    Pull,
    Push,
    Merge,
}

#[derive(Debug, Clone, Copy, Default)]
pub struct SyncSide {
    pub has_data: bool,
    pub timestamp: Option<u64>,
    pub rev: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SyncReport {
    pub pushed: Vec<String>,
    pub pulled: Vec<String>,
    pub merged: Vec<String>,
    pub last_sync_at: u64,
}

pub fn profile_dirty_key(id: &str) -> String {
    format!("{PROFILE_KEY_PREFIX}{id}")
}

pub fn push_retry_delay_ms(attempt: u32) -> u64 {
    let exp = attempt.saturating_sub(1).min(10);
    PUSH_RETRY_BASE_MS
        .saturating_mul(1u64 << exp)
        .min(PUSH_RETRY_MAX_MS)
}

pub fn plan_category_sync(
    local: SyncSide,
    remote: SyncSide,
    dirty_keys: Option<&[String]>,
) -> SyncStep {
    let has_remote = remote.timestamp.is_some();
    if !local.has_data {
        return if has_remote && remote.has_data {
            SyncStep::Pull
        } else {
            SyncStep::Skip
        };
    }
    if !has_remote {
        return SyncStep::Push;
    }
    let Some(local_ts) = local.timestamp else {
        return if remote.has_data {
            SyncStep::Pull
        } else {
            SyncStep::Skip
        };
    };
    let remote_ts = remote.timestamp.unwrap_or(0);
    let remote_changed = match remote.rev {
        None => remote_ts > local_ts,
        Some(r) => r != local.rev.unwrap_or(0),
    };
    let local_changed = match dirty_keys {
        Some(keys) => !keys.is_empty(),
        None => local_ts > remote_ts,
    };
    if local_changed {
        if remote_changed && remote.rev.is_some() {
            SyncStep::Merge
        } else {
            SyncStep::Push
        }
    } else if remote_changed && remote.has_data {
        SyncStep::Pull
    } else {
        SyncStep::Skip
    }
}

pub fn strip_proxy_credentials(server: &str) -> String {
    let trimmed = server.trim();
    let scheme_end = trimmed.find("://").map(|i| i + 3).unwrap_or(0);
    let rest = &trimmed[scheme_end..];
    match rest.rfind('@') {
        Some(at) => format!("{}{}", &trimmed[..scheme_end], &rest[at + 1..]),
        None => server.to_string(),
    }
}

pub fn strip_url_credentials(url: &str) -> String {
    let scheme_end = url.find("://").map(|i| i + 3).unwrap_or(0);
    let rest = &url[scheme_end..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    match authority.rfind('@') {
        Some(at) => format!("{}{}", &url[..scheme_end], &rest[at + 1..]),
        None => url.to_string(),
    }
}

pub fn is_secret_option(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    lower == "header" || SECRET_OPTION_PARTS.iter().any(|p| lower.contains(p))
}

pub fn is_private_tracker(url: &str) -> bool {
    let trimmed = url.trim();
    let Some(scheme_pos) = trimmed.find("://") else {
        return true;
    };
    let rest = &trimmed[scheme_pos + 3..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    if authority.is_empty() || authority.contains('@') {
        return true;
    }
    let tail = &rest[authority_end..];
    if tail.contains('?') {
        return true;
    }
    let path = tail.split('#').next().unwrap_or("");
    path.split('/').any(|seg| {
        seg.len() >= 20
            && seg
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

fn rewrite_path_strip(val: &mut Value, path: &[&str]) {
    if path.is_empty() {
        if let Some(s) = val.as_str() {
            *val = Value::String(strip_proxy_credentials(s));
        }
        return;
    }
    if let Some(obj) = val.as_object_mut() {
        if let Some(child) = obj.get_mut(path[0]) {
            rewrite_path_strip(child, &path[1..]);
        }
    }
}

fn rewrite_path_prefer_local(val: &mut Value, local: Option<&Value>, path: &[&str]) {
    if path.is_empty() {
        if let (Some(incoming_s), Some(local_s)) = (val.as_str(), local.and_then(Value::as_str)) {
            if strip_proxy_credentials(local_s) == incoming_s {
                *val = Value::String(local_s.to_string());
            }
        }
        return;
    }
    if let Some(obj) = val.as_object_mut() {
        if let Some(child) = obj.get_mut(path[0]) {
            let local_child = local.and_then(|l| l.get(path[0]));
            rewrite_path_prefer_local(child, local_child, &path[1..]);
        }
    }
}

pub fn is_device_local_or_blocked_override(key: &str) -> bool {
    if SYNC_REGISTRY.device_local_keys.iter().any(|k| k == key) {
        return true;
    }
    let folded: String = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    folded.starts_with("risukocompletionscript")
        || matches!(
            folded.as_str(),
            "usenetprofiles" | "uploadsinkid" | "risukoseedinplace" | "risukorpcuntrusted"
        )
}

pub fn without_sync_secrets(category_id: &str, data: &Map<String, Value>) -> Map<String, Value> {
    let mut out = data.clone();
    for secret_key in &SYNC_REGISTRY.secret_sync_keys {
        out.remove(secret_key);
    }
    for local_key in &SYNC_REGISTRY.device_local_keys {
        out.remove(local_key);
    }
    if category_id == "network" {
        let mut root = Value::Object(out);
        for path in PROXY_SERVER_PATHS {
            rewrite_path_strip(&mut root, path);
        }
        return root.as_object().cloned().unwrap_or_default();
    }
    if category_id == "engine" {
        if let Some(overrides) = out.get("engine-overrides").and_then(Value::as_object) {
            let mut cleaned = Map::new();
            for (k, v) in overrides {
                if is_secret_option(k) || is_device_local_or_blocked_override(k) {
                    continue;
                }
                if let Some(s) = v.as_str() {
                    let sanitized = if k.to_ascii_lowercase().contains("proxy") {
                        strip_proxy_credentials(s)
                    } else if s.contains("://") {
                        strip_url_credentials(s)
                    } else {
                        s.to_string()
                    };
                    cleaned.insert(k.clone(), Value::String(sanitized));
                } else {
                    cleaned.insert(k.clone(), v.clone());
                }
            }
            out.insert("engine-overrides".to_string(), Value::Object(cleaned));
        }
    }
    if category_id == "tracker" {
        if let Some(list) = out.get("bt-tracker").and_then(Value::as_str) {
            let kept: Vec<&str> = list
                .split([',', '\r', '\n'])
                .map(str::trim)
                .filter(|s| !s.is_empty() && !is_private_tracker(s))
                .collect();
            out.insert("bt-tracker".to_string(), Value::String(kept.join(",")));
        }
    }
    out
}

pub fn keep_local_sync_secrets(
    category_id: &str,
    local: &Map<String, Value>,
    incoming: &Map<String, Value>,
) -> Map<String, Value> {
    let mut cleaned = without_sync_secrets(category_id, incoming);
    if category_id == "tracker" {
        if let Some(incoming_list) = cleaned.get("bt-tracker").and_then(Value::as_str) {
            let mut entries: Vec<String> = incoming_list
                .split([',', '\r', '\n'])
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .collect();
            if let Some(local_list) = local.get("bt-tracker").and_then(Value::as_str) {
                for entry in local_list.split([',', '\r', '\n']).map(str::trim) {
                    if !entry.is_empty()
                        && is_private_tracker(entry)
                        && !entries.iter().any(|e| e == entry)
                    {
                        entries.push(entry.to_string());
                    }
                }
            }
            cleaned.insert("bt-tracker".to_string(), Value::String(entries.join(",")));
        }
    } else if category_id == "network" {
        let mut root = Value::Object(cleaned);
        let local_val = Value::Object(local.clone());
        for path in PROXY_SERVER_PATHS {
            rewrite_path_prefer_local(&mut root, Some(&local_val), path);
        }
        return root.as_object().cloned().unwrap_or_default();
    } else if category_id == "engine" {
        if let Some(overrides) = cleaned
            .get("engine-overrides")
            .and_then(Value::as_object)
            .cloned()
        {
            let local_overrides = local
                .get("engine-overrides")
                .and_then(Value::as_object)
                .cloned()
                .unwrap_or_default();
            let mut merged = overrides;
            for (k, v) in &local_overrides {
                if is_secret_option(k) || is_device_local_or_blocked_override(k) {
                    merged.insert(k.clone(), v.clone());
                } else if let (Some(inc_s), Some(loc_s)) =
                    (merged.get(k).and_then(Value::as_str), v.as_str())
                {
                    let stripped = if k.to_ascii_lowercase().contains("proxy") {
                        strip_proxy_credentials(loc_s)
                    } else if loc_s.contains("://") {
                        strip_url_credentials(loc_s)
                    } else {
                        loc_s.to_string()
                    };
                    if stripped == inc_s {
                        merged.insert(k.clone(), Value::String(loc_s.to_string()));
                    }
                }
            }
            cleaned.insert("engine-overrides".to_string(), Value::Object(merged));
        }
    }
    cleaned
}

pub fn merge_profiles(
    local: Option<&Value>,
    remote: Option<&Value>,
    dirty_ids: Option<&HashSet<String>>,
) -> Value {
    let mut by_id: Vec<(String, Map<String, Value>)> = Vec::new();
    let collect = |v: Option<&Value>| -> Vec<(String, Map<String, Value>)> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        if let Some(arr) = v.and_then(Value::as_array) {
            for item in arr {
                if let Some(obj) = item.as_object() {
                    if let Some(id) = obj.get("id").and_then(Value::as_str) {
                        if !id.is_empty() && seen.insert(id.to_string()) {
                            out.push((id.to_string(), obj.clone()));
                        }
                    }
                }
            }
        }
        out
    };
    let updated_at = |obj: &Map<String, Value>| -> u64 {
        obj.get("updatedAt")
            .and_then(|v| v.as_u64().or_else(|| v.as_f64().map(|f| f as u64)))
            .unwrap_or(0)
    };

    for (id, profile) in collect(local) {
        by_id.push((id, profile));
    }
    for (id, remote_prof) in collect(remote) {
        if let Some((_, local_prof)) = by_id.iter_mut().find(|(k, _)| k == &id) {
            let keep_local = match dirty_ids {
                Some(ids) => ids.contains(&id),
                None => updated_at(local_prof) >= updated_at(&remote_prof),
            };
            if !keep_local {
                *local_prof = remote_prof;
            }
        } else {
            by_id.push((id, remote_prof));
        }
    }
    Value::Array(by_id.into_iter().map(|(_, p)| Value::Object(p)).collect())
}

pub fn merge_sync_conflict(
    category_id: &str,
    local: &Map<String, Value>,
    remote: &Map<String, Value>,
    dirty_keys: Option<&[String]>,
) -> Map<String, Value> {
    let mut merged = remote.clone();
    let keys: Vec<String> = match dirty_keys {
        Some(dk) => dk.to_vec(),
        None => local.keys().cloned().collect(),
    };
    for key in &keys {
        if category_id == "usenet"
            && (key == USENET_PROFILES_KEY || key.starts_with(PROFILE_KEY_PREFIX))
        {
            continue;
        }
        if let Some(val) = local.get(key) {
            merged.insert(key.clone(), val.clone());
        }
    }
    if category_id == "usenet" {
        let dirty_ids: Option<HashSet<String>> = dirty_keys.and_then(|dk| {
            let ids: HashSet<String> = dk
                .iter()
                .filter_map(|k| k.strip_prefix(PROFILE_KEY_PREFIX))
                .map(str::to_string)
                .collect();
            if ids.is_empty() && dk.iter().any(|k| k == USENET_PROFILES_KEY) {
                None
            } else {
                Some(ids)
            }
        });
        let profiles = merge_profiles(
            local.get(USENET_PROFILES_KEY),
            remote.get(USENET_PROFILES_KEY),
            dirty_ids.as_ref(),
        );
        merged.insert(USENET_PROFILES_KEY.to_string(), profiles);
    }
    merged
}

pub fn merge_usenet_category_for_apply(
    local: &Map<String, Value>,
    remote: &Map<String, Value>,
    dirty_keys: Option<&[String]>,
) -> Map<String, Value> {
    let mut out = remote.clone();
    let mut adjusted = false;
    if let Some(limits) = out.get("usenet-archive-limits") {
        let (clamped, did_adjust) =
            clamp_usenet_archive_limits(limits, default_usenet_archive_limits());
        out.insert("usenet-archive-limits".to_string(), clamped);
        adjusted = did_adjust;
    }
    let dirty_ids: Option<HashSet<String>> = dirty_keys.and_then(|dk| {
        let ids: HashSet<String> = dk
            .iter()
            .filter_map(|k| k.strip_prefix(PROFILE_KEY_PREFIX))
            .map(str::to_string)
            .collect();
        if ids.is_empty() && dk.iter().any(|k| k == USENET_PROFILES_KEY) {
            None
        } else {
            Some(ids)
        }
    });
    let merged_profiles = merge_profiles(
        local.get(USENET_PROFILES_KEY),
        remote.get(USENET_PROFILES_KEY),
        dirty_ids.as_ref(),
    );
    out.insert(USENET_PROFILES_KEY.to_string(), merged_profiles);
    let already_adjusted = out
        .get("usenet-limits-adjusted")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    out.insert(
        "usenet-limits-adjusted".to_string(),
        Value::Bool(adjusted || already_adjusted),
    );
    out
}

pub fn pick_declared_keys(category_id: &str, data: &Map<String, Value>) -> Map<String, Value> {
    if category_id == STATS_CATEGORY {
        return data.clone();
    }
    let Some(cat) = EFFECTIVE_SYNC_CATEGORIES
        .iter()
        .find(|c| c.id == category_id)
    else {
        return Map::new();
    };
    let mut out = Map::new();
    for key in &cat.keys {
        if let Some(v) = data.get(key) {
            out.insert(key.clone(), v.clone());
        }
    }
    out
}

#[derive(Debug, Clone, Deserialize)]
pub struct RemoteSettingsPayload {
    #[serde(default)]
    pub settings: HashMap<String, Value>,
    #[serde(default)]
    pub timestamps: HashMap<String, u64>,
    #[serde(default)]
    pub revs: HashMap<String, u64>,
}

pub struct CloudSyncHttp {
    http: risuko_http::Client,
}

impl Default for CloudSyncHttp {
    fn default() -> Self {
        Self::new()
    }
}

impl CloudSyncHttp {
    pub fn new() -> Self {
        let http = risuko_http::Client::builder()
            .timeout(Duration::from_secs(15))
            .build()
            .expect("http client");
        Self { http }
    }

    pub async fn fetch_remote(
        &self,
        auth: &CloudAuthClient,
    ) -> Result<RemoteSettingsPayload, String> {
        let headers = auth.auth_headers();
        if headers.is_empty() {
            return Err("Not signed in".to_string());
        }
        let mut req = self.http.get(format!("{}/settings", auth.server_url()));
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        if status == 401 || status == 403 {
            auth.clear_local();
            return Err("Authentication expired".to_string());
        }
        if !resp.status().is_success() {
            return Err(format!("GET /settings failed with HTTP {status}"));
        }
        resp.json().await.map_err(|e| e.to_string())
    }

    pub async fn push_category(
        &self,
        auth: &CloudAuthClient,
        category_id: &str,
        mut local_data: Map<String, Value>,
        dirty_keys: Option<&[String]>,
        mut base_rev: u64,
    ) -> Result<(u64, u64, Option<Map<String, Value>>), String> {
        let headers = auth.auth_headers();
        if headers.is_empty() {
            return Err("Not signed in".to_string());
        }
        let mut merged_conflict = false;
        for _ in 0..MAX_PUSH_ATTEMPTS {
            let payload_data = if category_id == STATS_CATEGORY {
                local_data.clone()
            } else {
                without_sync_secrets(category_id, &local_data)
            };
            let mut req = self.http.put(format!("{}/settings", auth.server_url()));
            for (k, v) in &headers {
                req = req.header(*k, v);
            }
            let resp = req
                .json(&json!({
                    "category": category_id,
                    "data": payload_data,
                    "baseRev": base_rev,
                }))
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            if status == 401 || status == 403 {
                auth.clear_local();
                return Err("Authentication expired".to_string());
            }
            let body: Value = resp.json().await.unwrap_or(Value::Null);
            if status == 409 {
                let Some(remote_rev) = body.get("rev").and_then(Value::as_u64) else {
                    return Err("Conflict missing rev".to_string());
                };
                if let Some(remote_data) = body.get("data").and_then(Value::as_object) {
                    local_data =
                        merge_sync_conflict(category_id, &local_data, remote_data, dirty_keys);
                    merged_conflict = true;
                }
                base_rev = remote_rev;
                continue;
            }
            if !(200..300).contains(&status) {
                return Err(body
                    .get("error")
                    .and_then(Value::as_str)
                    .unwrap_or("Sync upload failed")
                    .to_string());
            }
            let ts = body
                .get("timestamp")
                .and_then(Value::as_u64)
                .unwrap_or_else(now_ms);
            let rev = body
                .get("rev")
                .and_then(Value::as_u64)
                .unwrap_or(base_rev + 1);
            let merged_data = merged_conflict.then_some(local_data);
            return Ok((ts, rev, merged_data));
        }
        Err("Sync conflict persisted after retries".to_string())
    }
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scrubs_and_restores_proxy_and_private_tracker_secrets() {
        let mut net = Map::new();
        net.insert(
            "all-proxy".into(),
            json!("http://alice:s3cret@proxy.example:8080"),
        );
        let scrubbed = without_sync_secrets("network", &net);
        assert_eq!(scrubbed["all-proxy"], "http://proxy.example:8080");
        let restored = keep_local_sync_secrets("network", &net, &scrubbed);
        assert_eq!(
            restored["all-proxy"],
            "http://alice:s3cret@proxy.example:8080"
        );

        assert!(is_private_tracker(
            "https://pt.example.com/announce/0123456789abcdef0123456789abcdef"
        ));
        assert!(!is_private_tracker(
            "udp://tracker.opentrackr.org:1337/announce"
        ));
    }

    #[test]
    fn plans_sync_steps_and_merges_usenet_profiles() {
        assert_eq!(
            plan_category_sync(
                SyncSide {
                    has_data: true,
                    timestamp: Some(10),
                    rev: Some(1)
                },
                SyncSide {
                    has_data: true,
                    timestamp: Some(20),
                    rev: Some(2)
                },
                Some(&["theme".to_string()])
            ),
            SyncStep::Merge
        );
        let merged = merge_profiles(
            Some(&json!([{"id": "a", "host": "local", "updatedAt": 100}])),
            Some(&json!([
                {"id": "a", "host": "remote", "updatedAt": 200},
                {"id": "b", "host": "new", "updatedAt": 50}
            ])),
            Some(&HashSet::from(["a".to_string()])),
        );
        let arr = merged.as_array().unwrap();
        assert_eq!(arr.len(), 2);
        assert_eq!(arr[0]["host"], "local");
        assert_eq!(arr[1]["host"], "new");
    }
}
