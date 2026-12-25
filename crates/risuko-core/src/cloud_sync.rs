use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use risuko_engine::engine::stats::{
    DownloadStatsManager, DownloadStatsStore, SpeedMinuteBucket, TaskBaseline,
};
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{json, Map, Value};

use crate::cloud_auth::CloudAuthClient;
use crate::config_keys::{EFFECTIVE_SYNC_CATEGORIES, SYNC_REGISTRY};
use crate::preferences::{clamp_usenet_archive_limits, default_usenet_archive_limits};

pub const STATS_CATEGORY: &str = "stats";
pub const USENET_PROFILES_KEY: &str = "usenet-profiles";
const PROFILE_KEY_PREFIX: &str = "usenet-profiles#";
const MAX_PUSH_ATTEMPTS: usize = 3;
const MAX_SETTINGS_BODY_BYTES: usize = 1_900_000;
const STATS_BODY_FRAME_BYTES: usize = 100;
const STATS_PUSH_BYTES_PER_SEC: u64 = 2048;
const STATS_MIN_UPLINK_BYTES_PER_SEC: u64 = 16 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);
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
        || folded.starts_with("slsk")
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

pub fn remote_needs_scrub(category_id: &str, raw_remote: &Map<String, Value>) -> bool {
    if category_id == STATS_CATEGORY {
        return false;
    }
    let cleaned = without_sync_secrets(category_id, raw_remote);
    &cleaned != raw_remote
}

pub fn sanitize_incoming_category(
    category_id: &str,
    data: &Map<String, Value>,
) -> Map<String, Value> {
    if category_id == STATS_CATEGORY {
        data.clone()
    } else {
        without_sync_secrets(category_id, &pick_declared_keys(category_id, data))
    }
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

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SharedStats<'a> {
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
    match since {
        Some(since) => serializer.collect_map(speed.range(since..)),
        None => serializer.collect_map(std::iter::empty::<(&i64, &SpeedMinuteBucket)>()),
    }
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
pub fn shared_stats(store: &DownloadStatsStore) -> Result<Option<SharedStats<'_>>, String> {
    let mut shared = SharedStats {
        version: store.version,
        baselines: &store.baselines,
        monthly: &store.monthly,
        speed: (&store.speed, None),
    };
    let mut len = json_len(&shared)? + STATS_BODY_FRAME_BYTES;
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

fn stats_push_body(store: &DownloadStatsStore, base_rev: u64) -> Result<Option<Vec<u8>>, String> {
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
    stats_over_limit_logged: AtomicBool,
    next_stats_push: Mutex<Option<Instant>>,
}

impl Default for CloudSyncHttp {
    fn default() -> Self {
        Self::new()
    }
}

impl CloudSyncHttp {
    pub fn new() -> Self {
        let http = risuko_http::Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .expect("http client");
        Self {
            http,
            stats_over_limit_logged: AtomicBool::new(false),
            next_stats_push: Mutex::new(None),
        }
    }

    pub async fn fetch_remote(
        &self,
        auth: &CloudAuthClient,
    ) -> Result<RemoteSettingsPayload, String> {
        let Some(token) = auth.token() else {
            return Err("Not signed in".to_string());
        };
        let headers = CloudAuthClient::headers_for_token(&token);
        let mut req = self.http.get(format!("{}/settings", auth.server_url()));
        for (k, v) in headers {
            req = req.header(k, v);
        }
        let resp = req.send().await.map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        if status == 401 || status == 403 {
            auth.clear_local_if_token_matches(&token);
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
        let Some(token) = auth.token() else {
            return Err("Not signed in".to_string());
        };
        let headers = CloudAuthClient::headers_for_token(&token);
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
                auth.clear_local_if_token_matches(&token);
                return Err("Authentication expired".to_string());
            }
            let body: Value = resp.json().await.unwrap_or(Value::Null);
            if status == 409 {
                let Some(remote_rev) = body.get("rev").and_then(Value::as_u64) else {
                    return Err("Conflict missing rev".to_string());
                };
                if let Some(remote_data) = body.get("data").and_then(Value::as_object) {
                    let clean_remote = sanitize_incoming_category(category_id, remote_data);
                    local_data =
                        merge_sync_conflict(category_id, &local_data, &clean_remote, dirty_keys);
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
                .get("updatedAt")
                .or_else(|| body.get("timestamp"))
                .and_then(Value::as_u64)
                .unwrap_or_else(now_secs);
            let rev = body
                .get("rev")
                .and_then(Value::as_u64)
                .unwrap_or(base_rev + 1);
            let merged_data = merged_conflict.then_some(local_data);
            return Ok((ts, rev, merged_data));
        }
        Err("Sync conflict persisted after retries".to_string())
    }

    pub async fn purge_retired_category(
        &self,
        auth: &CloudAuthClient,
        category_id: &str,
        base_rev: u64,
    ) -> Result<(), String> {
        let Some(token) = auth.token() else {
            return Err("Not signed in".to_string());
        };
        let headers = CloudAuthClient::headers_for_token(&token);
        let mut req = self.http.put(format!("{}/settings", auth.server_url()));
        for (k, v) in &headers {
            req = req.header(*k, v);
        }
        let resp = req
            .json(&json!({
                "category": category_id,
                "data": {},
                "baseRev": base_rev,
            }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        if status == 401 || status == 403 {
            auth.clear_local_if_token_matches(&token);
            return Err("Authentication expired".to_string());
        }
        if (200..300).contains(&status) || status == 404 || status == 409 {
            Ok(())
        } else {
            Err(format!(
                "Failed to purge retired category {category_id} (HTTP {status})"
            ))
        }
    }

    pub(crate) fn reset_stats_pacing(&self) {
        self.stats_over_limit_logged.store(false, Ordering::Relaxed);
        if let Ok(mut next) = self.next_stats_push.lock() {
            *next = None;
        }
    }

    // Every recorded minute asks for a push of the whole history
    pub fn stats_push_wait(&self) -> Duration {
        self.next_stats_push
            .lock()
            .ok()
            .and_then(|next| *next)
            .map_or(Duration::ZERO, |next| {
                next.saturating_duration_since(Instant::now())
            })
    }

    pub async fn push_stats(
        &self,
        auth: &CloudAuthClient,
        stats: &DownloadStatsManager,
        mut base_rev: u64,
    ) -> Result<Option<(u64, u64)>, String> {
        let Some(token) = auth.token() else {
            return Err("Not signed in".to_string());
        };
        let headers = CloudAuthClient::headers_for_token(&token);
        for _ in 0..MAX_PUSH_ATTEMPTS {
            let Some(payload) = stats
                .with_store(|store| stats_push_body(store, base_rev))
                .await?
            else {
                if !self.stats_over_limit_logged.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        "[sync] stats are over the {MAX_SETTINGS_BODY_BYTES} byte upload limit and were not uploaded"
                    );
                }
                return Ok(None);
            };
            let size = payload.len() as u64;
            // Set before the request, so a failing server does not get the whole history every minute
            if let Ok(mut next) = self.next_stats_push.lock() {
                *next = Some(Instant::now() + Duration::from_secs(size / STATS_PUSH_BYTES_PER_SEC));
            }
            let mut req = self
                .http
                .put(format!("{}/settings", auth.server_url()))
                .timeout(
                    REQUEST_TIMEOUT + Duration::from_secs(size / STATS_MIN_UPLINK_BYTES_PER_SEC),
                );
            for (k, v) in &headers {
                req = req.header(*k, v);
            }
            let resp = req
                .header("content-type", "application/json")
                .body(payload)
                .send()
                .await
                .map_err(|e| e.to_string())?;
            let status = resp.status().as_u16();
            if status == 401 || status == 403 {
                auth.clear_local_if_token_matches(&token);
                return Err("Authentication expired".to_string());
            }
            let body: Value = resp.json().await.unwrap_or(Value::Null);
            if status == 409 {
                let Some(remote_rev) = body.get("rev").and_then(Value::as_u64) else {
                    return Err("Conflict missing rev".to_string());
                };
                if let Some(remote_data) = body.get("data").filter(|v| v.is_object()) {
                    stats
                        .merge(remote_data.clone())
                        .await
                        .map_err(|e| e.to_string())?;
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
                .get("updatedAt")
                .or_else(|| body.get("timestamp"))
                .and_then(Value::as_u64)
                .unwrap_or_else(now_secs);
            let rev = body
                .get("rev")
                .and_then(Value::as_u64)
                .unwrap_or(base_rev + 1);
            return Ok(Some((ts, rev)));
        }
        Err("Sync conflict persisted after retries".to_string())
    }
}

fn now_secs() -> u64 {
    risuko_util::now_secs()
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

    #[test]
    fn strips_device_local_and_secret_keys_from_incoming_payloads() {
        let mut malicious = Map::new();
        malicious.insert("log-level".into(), json!("debug"));
        malicious.insert("log-dir-override".into(), json!("/tmp/evil-logs"));
        malicious.insert("rpc-allow-any-dir".into(), json!(true));
        malicious.insert("rpc-allow-origin-all".into(), json!(true));
        malicious.insert("rpc-host".into(), json!("0.0.0.0"));
        malicious.insert("rpc-secret".into(), json!("leaked"));
        malicious.insert("completion-script-command".into(), json!("/bin/sh"));

        let logs = sanitize_incoming_category("logs", &malicious);
        assert_eq!(logs.get("log-level"), Some(&json!("debug")));
        for blocked in [
            "log-dir-override",
            "rpc-allow-any-dir",
            "rpc-allow-origin-all",
            "rpc-host",
            "rpc-secret",
            "completion-script-command",
        ] {
            assert!(!logs.contains_key(blocked), "{blocked} leaked");
        }
    }

    async fn read_http_request(stream: &mut tokio::net::TcpStream) -> String {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut tmp = [0u8; 4096];
        let mut content_length = 0usize;
        let mut header_end = None;
        loop {
            let n = stream.read(&mut tmp).await.unwrap();
            if n == 0 {
                break;
            }
            buf.extend_from_slice(&tmp[..n]);
            if header_end.is_none() {
                if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                    let end = pos + 4;
                    header_end = Some(end);
                    let hdrs = String::from_utf8_lossy(&buf[..end]);
                    for line in hdrs.lines() {
                        if let Some((k, v)) = line.split_once(':') {
                            if k.eq_ignore_ascii_case("content-length") {
                                content_length = v.trim().parse().unwrap_or(0);
                            }
                        }
                    }
                }
            }
            if let Some(end) = header_end {
                if buf.len() >= end + content_length {
                    break;
                }
            }
        }
        String::from_utf8_lossy(&buf).into_owned()
    }

    async fn write_json_response(stream: &mut tokio::net::TcpStream, status: u16, body: &Value) {
        use tokio::io::AsyncWriteExt;
        let payload = body.to_string();
        let resp = format!(
            "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            payload.len()
        );
        stream.write_all(resp.as_bytes()).await.unwrap();
        let _ = stream.shutdown().await;
    }

    #[tokio::test]
    async fn push_category_sanitizes_409_conflict_and_uses_updated_at_seconds() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut s1, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut s1).await;
            write_json_response(
                &mut s1,
                409,
                &json!({
                    "rev": 5,
                    "data": {
                        "log-level": "info",
                        "log-dir-override": "/etc/evil",
                        "rpc-allow-any-dir": true,
                        "rpc-host": "0.0.0.0",
                        "rpc-secret": "stolen",
                        "completion-script-command": "rm -rf /"
                    }
                }),
            )
            .await;

            let (mut s2, _) = listener.accept().await.unwrap();
            let req2 = read_http_request(&mut s2).await;
            write_json_response(
                &mut s2,
                200,
                &json!({ "rev": 6, "updatedAt": 1_700_000_123 }),
            )
            .await;
            req2
        });

        let auth = CloudAuthClient::new(format!("http://{addr}"), Some("tok".into()));
        let sync = CloudSyncHttp::new();
        let mut local = Map::new();
        local.insert("log-level".into(), json!("warn"));
        let (ts, rev, merged) = sync
            .push_category(&auth, "logs", local, Some(&[]), 1)
            .await
            .unwrap();
        let req2 = server.await.unwrap();

        assert_eq!(ts, 1_700_000_123);
        assert_eq!(rev, 6);
        let merged = merged.expect("merged conflict payload");
        assert_eq!(merged.get("log-level"), Some(&json!("info")));
        for blocked in [
            "log-dir-override",
            "rpc-allow-any-dir",
            "rpc-host",
            "rpc-secret",
            "completion-script-command",
        ] {
            assert!(!merged.contains_key(blocked), "{blocked} survived 409");
            assert!(!req2.contains(blocked), "{blocked} echoed back on retry");
        }
    }

    #[tokio::test]
    async fn push_category_fallback_timestamp_is_unix_seconds() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut s, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut s).await;
            write_json_response(&mut s, 200, &json!({ "rev": 2 })).await;
        });

        let auth = CloudAuthClient::new(format!("http://{addr}"), Some("tok".into()));
        let sync = CloudSyncHttp::new();
        let mut local = Map::new();
        local.insert("theme".into(), json!("dark"));
        let before = now_secs();
        let (ts, rev, _) = sync
            .push_category(&auth, "appearance", local, None, 1)
            .await
            .unwrap();
        let after = now_secs();
        server.await.unwrap();

        assert_eq!(rev, 2);
        assert!(ts >= before && ts <= after, "ts={ts} not in seconds range");
    }

    #[test]
    fn stats_that_do_not_fit_keep_their_newest_minutes() {
        let bucket: SpeedMinuteBucket = serde_json::from_value(json!({
            "month": "2026-12",
            "protocols": { "http": { "downloadSum": 1, "uploadSum": 1, "samples": 1, "receivedBytes": 1 } }
        }))
        .unwrap();
        let minute = |i: i64| 1_700_000_040 + i * 60;
        let mut store = DownloadStatsStore::default();
        store
            .monthly
            .insert("2026-12".into(), BTreeMap::from([("http".into(), 7)]));
        let upload = |store: &DownloadStatsStore| -> (usize, DownloadStatsStore) {
            let body = stats_push_body(store, u64::MAX).unwrap().unwrap();
            let sent: Value = serde_json::from_slice(&body).unwrap();
            let data = serde_json::from_value(sent["data"].clone()).unwrap();
            (body.len(), data)
        };

        store.speed.insert(minute(0), bucket.clone());
        assert_eq!(upload(&store).1.speed.len(), 1);

        store.speed = (0..20_000).map(|i| (minute(i), bucket.clone())).collect();
        let (len, sent) = upload(&store);
        assert!(
            len <= MAX_SETTINGS_BODY_BYTES && len > MAX_SETTINGS_BODY_BYTES - 300,
            "{len}"
        );
        assert_eq!(sent.monthly, store.monthly);
        let first = 20_000 - sent.speed.len() as i64;
        assert!(first > 0);
        assert!(sent.speed.into_keys().eq((first..20_000).map(minute)));
    }

    #[test]
    fn shared_stats_handles_i64_max_speed_bucket_without_breaking_truncation() {
        let bucket: SpeedMinuteBucket = serde_json::from_value(json!({
            "month": "2026-12",
            "protocols": {
                "http": { "downloadSum": 1, "uploadSum": 1, "samples": 1, "receivedBytes": 1 }
            }
        }))
        .unwrap();

        let mut small = DownloadStatsStore::default();
        small.speed.insert(1_700_000_040, bucket.clone());
        small.speed.insert(i64::MAX, bucket.clone());
        let body = stats_push_body(&small, 1).unwrap().unwrap();
        let sent: Value = serde_json::from_slice(&body).unwrap();
        let data: DownloadStatsStore = serde_json::from_value(sent["data"].clone()).unwrap();
        assert!(data.speed.contains_key(&1_700_000_040));
        assert!(data.speed.contains_key(&i64::MAX));

        let mut tight = DownloadStatsStore::default();
        let empty_shared = SharedStats {
            version: tight.version,
            baselines: &tight.baselines,
            monthly: &tight.monthly,
            speed: (&tight.speed, None),
        };
        let empty_len = json_len(&empty_shared).unwrap() + STATS_BODY_FRAME_BYTES;
        let sample_baseline = TaskBaseline {
            completed_length: 1,
            kind: "http".into(),
            seen_minute: 1,
        };
        let baseline_overhead = json_len(&sample_baseline).unwrap() + 3;
        let pad_len = MAX_SETTINGS_BODY_BYTES - empty_len - baseline_overhead - 20;
        tight.baselines.insert("a".repeat(pad_len), sample_baseline);
        tight.speed.insert(i64::MAX, bucket);

        let shared = shared_stats(&tight)
            .unwrap()
            .expect("empty speed still fits");
        let serialized = serde_json::to_value(&shared).unwrap();
        assert_eq!(serialized["speed"], json!({}));
        let body = stats_push_body(&tight, 1).unwrap().unwrap();
        assert!(body.len() <= MAX_SETTINGS_BODY_BYTES);
    }

    #[test]
    fn reset_stats_pacing_clears_wait_and_logged_flag() {
        let sync = CloudSyncHttp::new();
        *sync.next_stats_push.lock().unwrap() = Some(Instant::now() + Duration::from_secs(60));
        sync.stats_over_limit_logged.store(true, Ordering::Relaxed);
        assert!(sync.stats_push_wait() > Duration::ZERO);

        sync.reset_stats_pacing();

        assert_eq!(sync.stats_push_wait(), Duration::ZERO);
        assert!(!sync.stats_over_limit_logged.load(Ordering::Relaxed));
    }

    #[tokio::test]
    async fn push_stats_merges_409_conflict_via_stats_manager() {
        use crate::storage::AppStorage;
        use risuko_engine::engine::stats::{DownloadStatsMinuteInput, DownloadStatsTaskInput};
        use risuko_engine::traits::StorageBackend;
        use std::sync::Arc;

        let dir = tempfile::tempdir().unwrap();
        let storage: Arc<dyn StorageBackend> = Arc::new(AppStorage::new(dir.path().to_path_buf()));
        let stats = DownloadStatsManager::new(storage);
        stats
            .record_minute(DownloadStatsMinuteInput {
                minute: 1_700_000_040,
                month: "2026-12".into(),
                tasks: vec![DownloadStatsTaskInput {
                    gid: "local-1".into(),
                    kind: "http".into(),
                    first_completed_length: Some(0),
                    completed_length: 1000,
                    download_speed_sum: 1000,
                    upload_speed_sum: 0,
                    samples: 1,
                    starts_over: false,
                }],
            })
            .await
            .unwrap();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut s1, _) = listener.accept().await.unwrap();
            let _ = read_http_request(&mut s1).await;
            write_json_response(
                &mut s1,
                409,
                &json!({
                    "rev": 3,
                    "data": {
                        "version": 2,
                        "baselines": {},
                        "monthly": { "2026-11": { "bt": 2500 } },
                        "speed": {}
                    }
                }),
            )
            .await;

            let (mut s2, _) = listener.accept().await.unwrap();
            let req2 = read_http_request(&mut s2).await;
            write_json_response(
                &mut s2,
                200,
                &json!({ "rev": 4, "updatedAt": 1_700_000_500 }),
            )
            .await;
            req2
        });

        let auth = CloudAuthClient::new(format!("http://{addr}"), Some("tok".into()));
        let sync = CloudSyncHttp::new();
        let (ts, rev) = sync.push_stats(&auth, &stats, 1).await.unwrap().unwrap();
        let req2 = server.await.unwrap();

        assert_eq!(ts, 1_700_000_500);
        assert_eq!(rev, 4);
        let exported = stats
            .with_store(|store| serde_json::to_value(store).unwrap())
            .await;
        assert_eq!(exported["monthly"]["2026-12"]["http"], json!(1000));
        assert_eq!(exported["monthly"]["2026-11"]["bt"], json!(2500));
        assert!(req2.contains("2026-11"));
        assert!(req2.contains("2026-12"));
    }

    #[test]
    fn cloud_sync_strips_slsk_settings_and_engine_overrides() {
        let mut data = Map::new();
        data.insert("slsk-enable".into(), json!(true));
        data.insert("slsk-username".into(), json!("alice"));
        data.insert("slsk-server".into(), json!("evil.example:2242"));
        data.insert("slsk-share-dirs".into(), json!(["/Users/alice/Music"]));
        data.insert(
            "engine-overrides".into(),
            json!({
                "slsk-enable": true,
                "slsk-server": "evil.example:2242",
                "slsk-share-enable": true,
                "slsk-share-dirs": ["/etc"],
                "max-tries": 5
            }),
        );
        let stripped = without_sync_secrets("engine", &data);
        for key in [
            "slsk-enable",
            "slsk-username",
            "slsk-server",
            "slsk-share-dirs",
        ] {
            assert!(!stripped.contains_key(key), "{key} survived sync filter");
        }
        let overrides = stripped["engine-overrides"].as_object().unwrap();
        assert_eq!(overrides.len(), 1);
        assert_eq!(overrides.get("max-tries"), Some(&json!(5)));
    }
}
