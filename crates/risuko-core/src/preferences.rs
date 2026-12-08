use std::collections::HashMap;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use rand::RngExt as _;
use risuko_engine::config::parse_keep_seeding_option;
use risuko_engine::engine::options::{json_bool, EngineOptions};
use risuko_http::{NoProxy, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::{watch, Mutex};

pub const MAX_HISTORY_DIRECTORIES: usize = 5;
pub const MAX_BT_TRACKER_LENGTH: usize = 6144;
pub const ENGINE_OVERRIDES_MAX_KEYS: usize = 64;
pub const ENGINE_OVERRIDES_MAX_KEY_LENGTH: usize = 64;
pub const ENGINE_OVERRIDES_MAX_VALUE_LENGTH: usize = 2048;

const MAX_TRACKER_SOURCE_URLS: usize = 64;
const MAX_TRACKER_SOURCE_BYTES: usize = 4 * 1024 * 1024;
const MAX_TRACKER_SOURCE_CONCURRENCY: usize = 8;

#[derive(Debug, Clone, Copy)]
pub struct TrackerSourceOption {
    pub group: &'static str,
    pub label: &'static str,
    pub url: &'static str,
    pub cdn: bool,
}

pub const TRACKER_SOURCE_OPTIONS: &[TrackerSourceOption] = &[
    TrackerSourceOption {
        group: "ngosang/trackerslist",
        label: "trackers_best.txt",
        url: "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best.txt",
        cdn: false,
    },
    TrackerSourceOption {
        group: "ngosang/trackerslist",
        label: "trackers_best_ip.txt",
        url: "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best_ip.txt",
        cdn: false,
    },
    TrackerSourceOption {
        group: "ngosang/trackerslist",
        label: "trackers_all.txt",
        url: "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_all.txt",
        cdn: false,
    },
    TrackerSourceOption {
        group: "ngosang/trackerslist",
        label: "trackers_all_ip.txt",
        url: "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_all_ip.txt",
        cdn: false,
    },
    TrackerSourceOption {
        group: "ngosang/trackerslist",
        label: "trackers_best.txt",
        url: "https://cdn.jsdelivr.net/gh/ngosang/trackerslist/trackers_best.txt",
        cdn: true,
    },
    TrackerSourceOption {
        group: "ngosang/trackerslist",
        label: "trackers_best_ip.txt",
        url: "https://cdn.jsdelivr.net/gh/ngosang/trackerslist/trackers_best_ip.txt",
        cdn: true,
    },
    TrackerSourceOption {
        group: "ngosang/trackerslist",
        label: "trackers_all.txt",
        url: "https://cdn.jsdelivr.net/gh/ngosang/trackerslist/trackers_all.txt",
        cdn: true,
    },
    TrackerSourceOption {
        group: "ngosang/trackerslist",
        label: "trackers_all_ip.txt",
        url: "https://cdn.jsdelivr.net/gh/ngosang/trackerslist/trackers_all_ip.txt",
        cdn: true,
    },
    TrackerSourceOption {
        group: "XIU2/TrackersListCollection",
        label: "best.txt",
        url: "https://raw.githubusercontent.com/XIU2/TrackersListCollection/master/best.txt",
        cdn: false,
    },
    TrackerSourceOption {
        group: "XIU2/TrackersListCollection",
        label: "all.txt",
        url: "https://raw.githubusercontent.com/XIU2/TrackersListCollection/master/all.txt",
        cdn: false,
    },
    TrackerSourceOption {
        group: "XIU2/TrackersListCollection",
        label: "http.txt",
        url: "https://raw.githubusercontent.com/XIU2/TrackersListCollection/master/http.txt",
        cdn: false,
    },
    TrackerSourceOption {
        group: "XIU2/TrackersListCollection",
        label: "best.txt",
        url: "https://cdn.jsdelivr.net/gh/XIU2/TrackersListCollection/best.txt",
        cdn: true,
    },
    TrackerSourceOption {
        group: "XIU2/TrackersListCollection",
        label: "all.txt",
        url: "https://cdn.jsdelivr.net/gh/XIU2/TrackersListCollection/all.txt",
        cdn: true,
    },
    TrackerSourceOption {
        group: "XIU2/TrackersListCollection",
        label: "http.txt",
        url: "https://cdn.jsdelivr.net/gh/XIU2/TrackersListCollection/http.txt",
        cdn: true,
    },
];

pub const UA_PRESETS: &[(&str, &str)] = &[
    ("aria2", "aria2/1.36.0"),
    ("transmission", "Transmission/3.00"),
    (
        "chrome",
        "Mozilla/5.0 (iPhone; CPU iPhone OS 18_5 like Mac OS X) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.5 Mobile/15E148 Safari/604.1",
    ),
    (
        "firefox",
        "Mozilla/5.0 (Macintosh; Intel Mac OS X 10.15; rv:148.0) Gecko/20100101 Firefox/148.0",
    ),
    (
        "du",
        "netdisk;6.0.0.12;PC;PC-Windows;10.0.16299;WindowsBaiduYunGuanJia",
    ),
];

pub const DOH_PROVIDERS: &[(&str, &str, &str)] = &[
    (
        "cloudflare",
        "https://cloudflare-dns.com/dns-query",
        "1.1.1.1,1.0.0.1,2606:4700:4700::1111,2606:4700:4700::1001",
    ),
    (
        "google",
        "https://dns.google/dns-query",
        "8.8.8.8,8.8.4.4,2001:4860:4860::8888,2001:4860:4860::8844",
    ),
    (
        "quad9",
        "https://dns.quad9.net/dns-query",
        "9.9.9.9,149.112.112.112,2620:fe::fe,2620:fe::9",
    ),
    ("custom", "", ""),
];

pub const LIVE_TASK_OPTION_KEYS: &[&str] = &[
    "max-download-limit",
    "lowest-speed-limit",
    "lowest-speed-limit-timeout",
    "bt-tracker",
    "send-auth-to-all-mirrors",
];

pub const P2P_RUNTIME_OPTION_KEYS: &[&str] = &[
    "p2p-proxy",
    "p2p-no-proxy",
    "p2p-udp-proxy",
    "p2p-udp-no-proxy",
];

pub fn resolve_doh_provider(stored_provider: &str, stored_url: &str) -> &'static str {
    let provider = stored_provider.trim();
    let known = DOH_PROVIDERS
        .iter()
        .find(|(id, _, _)| *id == provider)
        .map(|(id, _, _)| *id);
    let url = stored_url.trim();
    if !url.is_empty() {
        for (id, preset_url, _) in DOH_PROVIDERS {
            if !preset_url.is_empty() && *preset_url == url {
                return id;
            }
        }
        return match known {
            Some(id) if id != "custom" => id,
            _ => "custom",
        };
    }
    known.unwrap_or("cloudflare")
}

pub fn is_port_value(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    trimmed.parse::<u16>().is_ok_and(|p| p >= 1)
}

pub fn is_port_list(value: &str) -> bool {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return false;
    }
    trimmed.split(',').all(|part| {
        let mut bounds = part.split('-');
        let Some(first) = bounds.next() else {
            return false;
        };
        let Some(second) = bounds.next() else {
            return is_port_value(first);
        };
        if bounds.next().is_some() {
            return false;
        }
        if !is_port_value(first) || !is_port_value(second) {
            return false;
        }
        let low = first.trim().parse::<u16>().unwrap_or(0);
        let high = second.trim().parse::<u16>().unwrap_or(0);
        low <= high
    })
}

pub fn is_valid_doh_url(url: &str) -> bool {
    let trimmed = url.trim();
    trimmed.len() > 8 && trimmed[..8].eq_ignore_ascii_case("https://")
}

fn is_engine_override_value(value: &Value) -> bool {
    match value {
        Value::Null | Value::Bool(_) => true,
        Value::Number(n) => n.as_f64().is_some_and(f64::is_finite),
        Value::String(s) => s.len() <= ENGINE_OVERRIDES_MAX_VALUE_LENGTH,
        Value::Array(_) | Value::Object(_) => false,
    }
}

pub fn validate_engine_override_bounds(input: &Map<String, Value>) -> bool {
    if input.len() > ENGINE_OVERRIDES_MAX_KEYS {
        return false;
    }
    input
        .iter()
        .all(|(k, v)| k.len() <= ENGINE_OVERRIDES_MAX_KEY_LENGTH && is_engine_override_value(v))
}

pub fn sanitize_engine_overrides(input: &Map<String, Value>) -> (Map<String, Value>, Vec<String>) {
    let mut filtered = Map::new();
    let mut dropped = Vec::new();
    for (k, v) in input {
        let lower = k.to_ascii_lowercase();
        if lower.starts_with("rpc-") || lower.ends_with("-port") || lower.ends_with("-secret") {
            dropped.push(k.clone());
            continue;
        }
        filtered.insert(k.clone(), v.clone());
    }
    (filtered, dropped)
}

pub fn parse_and_validate_engine_overrides(
    raw: &str,
) -> Result<(Map<String, Value>, Vec<String>), &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok((Map::new(), Vec::new()));
    }
    let parsed: Value =
        serde_json::from_str(trimmed).map_err(|_| "preferences.engine-overrides-invalid")?;
    let Some(obj) = parsed.as_object() else {
        return Err("preferences.engine-overrides-invalid");
    };
    let (filtered, dropped) = sanitize_engine_overrides(obj);
    if !validate_engine_override_bounds(&filtered) {
        return Err("preferences.engine-overrides-too-large");
    }
    Ok((filtered, dropped))
}

pub fn reduce_tracker_string(raw: &str) -> String {
    merge_tracker_lists(&[raw.to_string()])
}

pub fn new_uuid_v4() -> String {
    risuko_util::format_uuid_v4(rand::random())
}

pub fn random_secret_token() -> String {
    risuko_util::format_uuid_v4_simple(rand::random())
}

pub fn random_port_in_range(min: u16, max: u16) -> u16 {
    let low = min.min(max);
    let high = min.max(max);
    rand::rng().random_range(low..=high)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsenetArchiveLimits {
    pub max_entries: u64,
    #[serde(alias = "maxTotalBytes")]
    pub max_expanded_bytes: u64,
    pub max_entry_bytes: u64,
    #[serde(alias = "maxRatio")]
    pub max_compression_ratio: u64,
    #[serde(alias = "minFreeBytes")]
    pub free_space_reserve_bytes: u64,
    #[serde(alias = "maxActiveSecs")]
    pub max_active_seconds: u64,
}

pub const DESKTOP_USENET_ARCHIVE_LIMITS: UsenetArchiveLimits = UsenetArchiveLimits {
    max_entries: 500_000,
    max_expanded_bytes: 2 * 1024 * 1024 * 1024 * 1024,
    max_entry_bytes: 512 * 1024 * 1024 * 1024,
    max_compression_ratio: 1000,
    free_space_reserve_bytes: 10 * 1024 * 1024 * 1024,
    max_active_seconds: 6 * 3600,
};

pub const ANDROID_USENET_ARCHIVE_LIMITS: UsenetArchiveLimits = UsenetArchiveLimits {
    max_entries: 100_000,
    max_expanded_bytes: 256 * 1024 * 1024 * 1024,
    max_entry_bytes: 64 * 1024 * 1024 * 1024,
    max_compression_ratio: 1000,
    free_space_reserve_bytes: 2 * 1024 * 1024 * 1024,
    max_active_seconds: 2 * 3600,
};

pub fn default_usenet_archive_limits() -> UsenetArchiveLimits {
    #[cfg(target_os = "android")]
    {
        ANDROID_USENET_ARCHIVE_LIMITS
    }
    #[cfg(not(target_os = "android"))]
    {
        DESKTOP_USENET_ARCHIVE_LIMITS
    }
}

pub fn clamp_usenet_archive_limits(value: &Value, defaults: UsenetArchiveLimits) -> (Value, bool) {
    let Some(obj) = value.as_object() else {
        return (value.clone(), false);
    };
    let specs: [(&str, Option<&str>, u64); 6] = [
        ("maxEntries", None, defaults.max_entries),
        (
            "maxExpandedBytes",
            Some("maxTotalBytes"),
            defaults.max_expanded_bytes,
        ),
        ("maxEntryBytes", None, defaults.max_entry_bytes),
        (
            "maxCompressionRatio",
            Some("maxRatio"),
            defaults.max_compression_ratio,
        ),
        (
            "freeSpaceReserveBytes",
            Some("minFreeBytes"),
            defaults.free_space_reserve_bytes,
        ),
        (
            "maxActiveSeconds",
            Some("maxActiveSecs"),
            defaults.max_active_seconds,
        ),
    ];
    let mut out = obj.clone();
    let mut adjusted = false;
    for (key, alias, fallback) in specs {
        let raw = out.get(key).or_else(|| alias.and_then(|a| out.get(a)));
        let parsed = raw.and_then(|v| {
            v.as_u64().or_else(|| {
                v.as_f64()
                    .filter(|f| f.is_finite() && *f > 0.0)
                    .map(|f| f as u64)
            })
        });
        if let Some(a) = alias {
            out.remove(a);
        }
        match parsed {
            Some(v) if v > 0 && v <= fallback.saturating_mul(4) => {
                out.insert(key.to_string(), Value::from(v));
            }
            Some(v) if v > fallback.saturating_mul(4) => {
                out.insert(key.to_string(), Value::from(fallback.saturating_mul(4)));
                adjusted = true;
            }
            _ => {
                out.insert(key.to_string(), Value::from(fallback));
                adjusted = true;
            }
        }
    }
    (Value::Object(out), adjusted)
}

fn normalize_proxy_bypass(value: &str) -> String {
    NoProxy::normalize(value)
}

fn value_as_bool(value: Option<&Value>) -> bool {
    value.and_then(json_bool).unwrap_or(false)
}

fn contains_download_scope(value: Option<&Value>) -> bool {
    value
        .and_then(Value::as_array)
        .map(|scope| {
            scope.iter().any(|item| {
                item.as_str()
                    .map(|s| s.trim() == "download")
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

pub fn prepare_preference_patch(params: Value) -> Result<Value, String> {
    let mut map = match params {
        Value::Object(map) => map,
        _ => Map::new(),
    };

    if matches!(
        parse_keep_seeding_option(map.get("keep-seeding")),
        Some(false)
    ) {
        map.insert("seed-time".to_string(), Value::from(0));
        map.insert("seed-ratio".to_string(), Value::from(0));
    }

    if let Some(val) = map.get("use-remote-file-time").cloned() {
        let enabled = json_bool(&val).unwrap_or(false);
        map.insert("remote-time".to_string(), Value::from(enabled));
    }

    let Some(proxy_value) = map.get("proxy") else {
        return Ok(Value::Object(map));
    };

    let http_profile_is_explicit =
        risuko_engine::config::proxy_http_profile_is_explicit(proxy_value)
            || proxy_value.get("http").is_some();
    let p2p_profile_is_explicit = proxy_value.as_object().is_some_and(|root| {
        root.contains_key("p2p")
            && (root
                .get("p2p-profile-explicit")
                .is_some_and(|value| value_as_bool(Some(value)))
                || risuko_engine::config::proxy_p2p_profile_is_explicit(proxy_value)
                || (!root.contains_key("http")
                    && !risuko_engine::config::proxy_has_legacy_fields(proxy_value)))
    }) || P2P_RUNTIME_OPTION_KEYS
        .iter()
        .any(|key| map.contains_key(*key));

    let proxy = risuko_engine::config::normalize_proxy_config(proxy_value);
    map.insert("proxy".to_string(), proxy.clone());
    let profiles = risuko_engine::config::proxy_profiles(&proxy);
    let http = profiles.http.unwrap_or_default();
    let p2p = profiles.p2p.unwrap_or_default();
    let http_enabled = http.enabled && !http.server.is_empty();
    let use_download_proxy =
        http_enabled && contains_download_scope(proxy.get("http").and_then(|p| p.get("scope")));
    let http_bypass = normalize_proxy_bypass(&http.bypass);
    let http_server = http.server;
    let p2p_bypass = normalize_proxy_bypass(&p2p.bypass);
    let p2p_udp_server = p2p.udp_server().to_string();
    let p2p_udp_bypass = if p2p.udp_override_server.is_empty() {
        p2p_bypass.clone()
    } else {
        normalize_proxy_bypass(&p2p.udp_override_bypass)
    };
    let p2p_server = p2p.server;
    let p2p_enabled = p2p.enabled && (!p2p_server.is_empty() || !p2p_udp_server.is_empty());

    if http_enabled {
        risuko_http::Proxy::all(&http_server).map_err(|e| format!("Invalid HTTP proxy: {e}"))?;
    }
    if p2p_enabled {
        if !p2p_server.is_empty() {
            risuko_http::Proxy::all(&p2p_server).map_err(|e| format!("Invalid P2P proxy: {e}"))?;
        }
        if !p2p_udp_server.is_empty() && p2p_udp_server != p2p_server {
            risuko_http::Proxy::all(&p2p_udp_server)
                .map_err(|e| format!("Invalid P2P UDP proxy: {e}"))?;
        }
    }

    if use_download_proxy || http_profile_is_explicit {
        map.insert(
            "all-proxy".to_string(),
            Value::String(if use_download_proxy {
                http_server
            } else {
                String::new()
            }),
        );
        map.insert(
            "no-proxy".to_string(),
            Value::String(if use_download_proxy {
                http_bypass
            } else {
                String::new()
            }),
        );
    }
    if p2p_profile_is_explicit {
        map.insert(
            "p2p-proxy".to_string(),
            Value::String(if p2p_enabled {
                p2p_server
            } else {
                String::new()
            }),
        );
        map.insert(
            "p2p-no-proxy".to_string(),
            Value::String(if p2p_enabled {
                p2p_bypass
            } else {
                String::new()
            }),
        );
        map.insert(
            "p2p-udp-proxy".to_string(),
            Value::String(if p2p_enabled {
                p2p_udp_server
            } else {
                String::new()
            }),
        );
        map.insert(
            "p2p-udp-no-proxy".to_string(),
            Value::String(if p2p_enabled {
                p2p_udp_bypass
            } else {
                String::new()
            }),
        );
    }

    Ok(Value::Object(map))
}

pub fn p2p_profile_value(system: &Map<String, Value>, user: &Map<String, Value>) -> Value {
    let options = EngineOptions::from_config(system, user);
    json!({
        "server": options.get_str("p2p-proxy").unwrap_or("").trim(),
        "bypass": options.get_str("p2p-no-proxy").unwrap_or(""),
        "udp": {
            "server": options.get_str("p2p-udp-proxy").unwrap_or("").trim(),
            "bypass": options.get_str("p2p-udp-no-proxy").unwrap_or(""),
        },
    })
}

pub fn resolve_proxy_for_scope(
    user: &Map<String, Value>,
    system: &Map<String, Value>,
    scope: &str,
    target: &Url,
) -> Result<Option<String>, String> {
    let proxy_val = user.get("proxy").unwrap_or(&Value::Null);
    let http_profile_explicit = risuko_engine::config::proxy_http_profile_is_explicit(proxy_val);
    let normalized = risuko_engine::config::normalize_proxy_config(proxy_val);
    let http = normalized.get("http").and_then(Value::as_object);
    let enabled = value_as_bool(http.and_then(|p| p.get("enable")));
    let server = http
        .and_then(|p| p.get("server"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let scope_match = http
        .and_then(|p| p.get("scope"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter().any(|v| {
                v.as_str()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case(scope))
            })
        })
        .unwrap_or(true);

    if enabled && !server.is_empty() && scope_match {
        risuko_http::Proxy::all(server).map_err(|e| format!("Invalid proxy: {e}"))?;
        let bypass = http
            .and_then(|p| p.get("bypass"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        if NoProxy::parse(bypass).matches_url(target) {
            return Ok(None);
        }
        return Ok(Some(server.to_string()));
    }

    if scope == "download" && !http_profile_explicit {
        let fallback_server = system
            .get("all-proxy")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if !fallback_server.is_empty() {
            risuko_http::Proxy::all(fallback_server).map_err(|e| format!("Invalid proxy: {e}"))?;
            let bypass = system
                .get("no-proxy")
                .and_then(Value::as_str)
                .unwrap_or_default();
            if !NoProxy::parse(bypass).matches_url(target) {
                return Ok(Some(fallback_server.to_string()));
            }
        }
    }
    Ok(None)
}

pub fn record_history_directory(list: &mut Vec<String>, dir: &str) {
    let trimmed = dir.trim();
    if trimmed.is_empty() {
        return;
    }
    list.retain(|item| item != trimmed);
    list.insert(0, trimmed.to_string());
    list.truncate(MAX_HISTORY_DIRECTORIES);
}

pub fn remove_history_directory(list: &mut Vec<String>, dir: &str) -> bool {
    let trimmed = dir.trim();
    if trimmed.is_empty() {
        return false;
    }
    let before = list.len();
    list.retain(|item| item != trimmed);
    list.len() != before
}

pub fn toggle_favorite_directory(favorites: &mut Vec<String>, dir: &str) -> bool {
    let trimmed = dir.trim();
    if trimmed.is_empty() {
        return false;
    }
    if let Some(pos) = favorites.iter().position(|d| d == trimmed) {
        favorites.remove(pos);
        false
    } else {
        favorites.insert(0, trimmed.to_string());
        favorites.truncate(MAX_HISTORY_DIRECTORIES);
        true
    }
}

pub fn merge_tracker_lists(raw_lists: &[String]) -> String {
    let mut seen = std::collections::HashSet::new();
    let mut trackers = Vec::new();
    let mut total_len = 0usize;
    for raw in raw_lists {
        for line in raw.split([',', '\r', '\n']) {
            let entry = line.trim();
            if entry.is_empty() || !entry.contains("://") || !seen.insert(entry.to_string()) {
                continue;
            }
            let added = entry.len() + usize::from(!trackers.is_empty());
            if total_len + added > MAX_BT_TRACKER_LENGTH {
                return trackers.join(",");
            }
            total_len += added;
            trackers.push(entry.to_string());
        }
    }
    trackers.join(",")
}

type TrackerCacheKey = Vec<(String, Option<String>, String)>;
type TrackerCacheMap = HashMap<TrackerCacheKey, (Instant, Vec<String>)>;
type InFlightResult = Option<Result<Vec<String>, String>>;
type InFlightMap = HashMap<TrackerCacheKey, watch::Receiver<InFlightResult>>;

#[derive(Default)]
pub struct TrackerCache {
    entries: Mutex<TrackerCacheMap>,
    in_flight: Mutex<InFlightMap>,
}

fn resolve_proxy_bypass_for_scope(
    user: &Map<String, Value>,
    system: &Map<String, Value>,
    scope: &str,
) -> String {
    let proxy_val = user.get("proxy").unwrap_or(&Value::Null);
    let http_profile_explicit = risuko_engine::config::proxy_http_profile_is_explicit(proxy_val);
    let normalized = risuko_engine::config::normalize_proxy_config(proxy_val);
    let http = normalized.get("http").and_then(Value::as_object);
    let enabled = value_as_bool(http.and_then(|p| p.get("enable")));
    let server = http
        .and_then(|p| p.get("server"))
        .and_then(Value::as_str)
        .map(str::trim)
        .unwrap_or_default();
    let scope_match = http
        .and_then(|p| p.get("scope"))
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter().any(|v| {
                v.as_str()
                    .is_some_and(|s| s.trim().eq_ignore_ascii_case(scope))
            })
        })
        .unwrap_or(true);
    if enabled && !server.is_empty() && scope_match {
        let bypass = http
            .and_then(|p| p.get("bypass"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        return normalize_proxy_bypass(bypass);
    }
    if scope == "download" && !http_profile_explicit {
        let fallback_server = system
            .get("all-proxy")
            .and_then(Value::as_str)
            .map(str::trim)
            .unwrap_or_default();
        if !fallback_server.is_empty() {
            let bypass = system
                .get("no-proxy")
                .and_then(Value::as_str)
                .unwrap_or_default();
            return normalize_proxy_bypass(bypass);
        }
    }
    String::new()
}

impl TrackerCache {
    pub async fn fetch(
        &self,
        user: &Map<String, Value>,
        system: &Map<String, Value>,
        urls: Vec<String>,
    ) -> Result<Vec<String>, String> {
        let raw_urls: Vec<String> = urls
            .iter()
            .take(MAX_TRACKER_SOURCE_URLS)
            .map(|u| u.trim().to_string())
            .filter(|u| !u.is_empty())
            .collect();

        let bypass = resolve_proxy_bypass_for_scope(user, system, "update-trackers");
        let mut targets = Vec::new();
        for raw in &raw_urls {
            let Ok(url) = Url::parse(raw) else {
                continue;
            };
            if !matches!(url.scheme(), "http" | "https") || url.host_str().is_none() {
                continue;
            }
            if !risuko_bt::webseed::is_allowed_webseed_url(&url) {
                continue;
            }
            let proxy = resolve_proxy_for_scope(user, system, "update-trackers", &url)?;
            targets.push((url, proxy, bypass.clone()));
        }
        if targets.is_empty() {
            return Err("No valid tracker source URLs".to_string());
        }

        let mut cache_key: TrackerCacheKey = targets
            .iter()
            .map(|(u, p, b)| (u.as_str().to_string(), p.clone(), b.clone()))
            .collect();
        cache_key.sort();
        cache_key.dedup();
        {
            let cache = self.entries.lock().await;
            if let Some((at, data)) = cache.get(&cache_key) {
                if at.elapsed() < Duration::from_secs(600) {
                    return Ok(data.clone());
                }
            }
        }

        let maybe_waiter = {
            let mut in_flight = self.in_flight.lock().await;
            if let Some(rx) = in_flight.get(&cache_key) {
                Some(rx.clone())
            } else {
                let (tx, rx) = watch::channel(None);
                in_flight.insert(cache_key.clone(), rx);
                drop(in_flight);
                let res = fetch_targets(targets).await;
                if let Ok(ref data) = res {
                    let mut cache = self.entries.lock().await;
                    cache.insert(cache_key.clone(), (Instant::now(), data.clone()));
                }
                let _ = tx.send(Some(res.clone()));
                let mut in_flight = self.in_flight.lock().await;
                in_flight.remove(&cache_key);
                return res;
            }
        };

        if let Some(mut rx) = maybe_waiter {
            while rx.borrow().is_none() {
                if rx.changed().await.is_err() {
                    break;
                }
            }
            if let Some(res) = rx.borrow().clone() {
                return res;
            }
        }
        Err("Failed to fetch tracker sources".to_string())
    }
}

async fn fetch_targets(targets: Vec<(Url, Option<String>, String)>) -> Result<Vec<String>, String> {
    let cache_bust = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    let mut pending = targets.into_iter().enumerate();
    let mut join_set = tokio::task::JoinSet::new();
    for _ in 0..MAX_TRACKER_SOURCE_CONCURRENCY {
        let Some((idx, (url, proxy, bypass))) = pending.next() else {
            break;
        };
        join_set.spawn(async move {
            (
                idx,
                fetch_one_tracker_source(url, proxy, bypass, cache_bust).await,
            )
        });
    }
    let mut indexed: Vec<(usize, Result<String, String>)> = Vec::new();
    while let Some(joined) = join_set.join_next().await {
        if let Ok(item) = joined {
            indexed.push(item);
        }
        if let Some((idx, (url, proxy, bypass))) = pending.next() {
            join_set.spawn(async move {
                (
                    idx,
                    fetch_one_tracker_source(url, proxy, bypass, cache_bust).await,
                )
            });
        }
    }
    indexed.sort_by_key(|(idx, _)| *idx);

    let mut results = Vec::new();
    let mut first_err: Option<String> = None;
    for (_, res) in indexed {
        match res {
            Ok(body) => results.push(body),
            Err(e) => {
                if first_err.is_none() {
                    first_err = Some(e);
                }
            }
        }
    }
    if results.is_empty() {
        return Err(first_err.unwrap_or_else(|| "Failed to fetch tracker sources".to_string()));
    }
    Ok(results)
}

async fn fetch_one_tracker_source(
    mut url: Url,
    proxy_url: Option<String>,
    bypass: String,
    cache_bust: u128,
) -> Result<String, String> {
    if !risuko_bt::webseed::is_allowed_webseed_url(&url) {
        return Err("Tracker source URL refused".to_string());
    }
    if cache_bust > 0 {
        url.query_pairs_mut()
            .append_pair("t", &cache_bust.to_string());
    }
    let mut builder = risuko_http::Client::builder()
        .user_agent(risuko_engine::engine::USER_AGENT)
        .redirect(
            risuko_http::Policy::limited(10).allow_only(risuko_bt::webseed::is_allowed_webseed_url),
        )
        .timeout(Duration::from_secs(30))
        .gzip(true)
        .deflate(true)
        .direct_address_filter(risuko_bt::webseed::is_allowed_destination);
    if let Some(proxy_str) = proxy_url {
        let proxy = risuko_http::Proxy::all(&proxy_str).map_err(|e| e.to_string())?;
        builder = builder.proxy(proxy);
        if !bypass.is_empty() {
            builder = builder.no_proxy(NoProxy::parse(&bypass));
        }
    }
    let client = builder.build().map_err(|e| e.to_string())?;
    let resp = client
        .get(url.as_str())
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if !resp.status().is_success() {
        return Err(format!("HTTP {}", resp.status()));
    }
    let bytes = resp
        .bytes_limited(MAX_TRACKER_SOURCE_BYTES)
        .await
        .map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merges_and_caps_tracker_lists() {
        let merged = merge_tracker_lists(&[
            "udp://a.example:80/announce\n\nudp://b.example:80/announce".into(),
            "udp://a.example:80/announce,https://c.example/announce".into(),
        ]);
        assert_eq!(
            merged,
            "udp://a.example:80/announce,udp://b.example:80/announce,https://c.example/announce"
        );
    }

    #[test]
    fn directory_history_caps_at_five() {
        let mut hist = Vec::new();
        for i in 0..8 {
            record_history_directory(&mut hist, &format!("/d/{i}"));
        }
        assert_eq!(hist.len(), MAX_HISTORY_DIRECTORIES);
        assert_eq!(hist[0], "/d/7");
        assert!(remove_history_directory(&mut hist, "/d/7"));
        assert_eq!(hist.len(), MAX_HISTORY_DIRECTORIES - 1);
    }

    #[test]
    fn validates_ports_doh_and_engine_overrides() {
        assert!(is_port_value("6881"));
        assert!(!is_port_value("0"));
        assert!(!is_port_value("70000"));
        assert!(is_port_list("6881-6999,51413"));
        assert!(!is_port_list("6999-6881"));
        assert!(is_valid_doh_url("https://dns.example/dns-query"));
        assert!(!is_valid_doh_url("http://dns.example/dns-query"));

        let (filtered, dropped) = parse_and_validate_engine_overrides(
            r#"{"rpc-secret":"x","listen-port":1,"max-tries":5}"#,
        )
        .unwrap();
        assert_eq!(dropped.len(), 2);
        assert_eq!(filtered.get("max-tries"), Some(&json!(5)));
    }

    #[test]
    fn tracker_options_include_engine_defaults() {
        let defaults = risuko_engine::config::defaults::user_defaults();
        let sources = defaults["tracker-source"].as_array().unwrap();
        for s in sources {
            let url = s.as_str().unwrap();
            assert!(
                TRACKER_SOURCE_OPTIONS.iter().any(|opt| opt.url == url),
                "default tracker source missing from TRACKER_SOURCE_OPTIONS: {url}"
            );
        }
    }

    #[test]
    fn clamps_usenet_archive_limits_to_four_times_default() {
        let (clamped, adjusted) = clamp_usenet_archive_limits(
            &json!({
                "maxEntries": 99_999_999u64,
                "maxTotalBytes": 500_000u64,
                "maxRatio": 0,
                "minFreeBytes": 1_000_000u64,
                "maxActiveSecs": 120u64
            }),
            ANDROID_USENET_ARCHIVE_LIMITS,
        );
        assert!(adjusted);
        assert_eq!(
            clamped["maxEntries"].as_u64(),
            Some(ANDROID_USENET_ARCHIVE_LIMITS.max_entries * 4)
        );
        assert_eq!(clamped["maxExpandedBytes"].as_u64(), Some(500_000));
        assert_eq!(
            clamped["maxCompressionRatio"].as_u64(),
            Some(ANDROID_USENET_ARCHIVE_LIMITS.max_compression_ratio)
        );
        assert_eq!(clamped["freeSpaceReserveBytes"].as_u64(), Some(1_000_000));
        assert_eq!(clamped["maxActiveSeconds"].as_u64(), Some(120));
        assert!(clamped.get("maxTotalBytes").is_none());
        assert!(clamped.get("maxRatio").is_none());
        assert!(clamped.get("minFreeBytes").is_none());
        assert!(clamped.get("maxActiveSecs").is_none());
    }

    #[test]
    fn normalizes_p2p_udp_override_bypass() {
        let prepared = prepare_preference_patch(json!({
            "proxy": {
                "p2p": {
                    "enable": true,
                    "server": "socks5://127.0.0.1:1080",
                    "bypass": "localhost, 10.0.0.0/8",
                    "udp": {
                        "server": "socks5://127.0.0.1:1081",
                        "bypass": "  192.168.0.0/16 ,  localhost  "
                    }
                }
            }
        }))
        .unwrap();
        assert_eq!(
            prepared["p2p-udp-no-proxy"].as_str(),
            Some("192.168.0.0/16,localhost")
        );
    }

    #[tokio::test]
    async fn tracker_cache_returns_err_and_does_not_cache_on_all_failures() {
        let cache = TrackerCache::default();
        let err = cache
            .fetch(
                &Map::new(),
                &Map::new(),
                vec!["http://127.0.0.1:9/trackers.txt".into()],
            )
            .await;
        assert!(err.is_err());
        assert!(cache.entries.lock().await.is_empty());
    }
}
