use std::time::{Duration, Instant};

use futures_util::{stream, StreamExt};
use risuko_engine::config::parse_keep_seeding_option;
use risuko_engine::engine::options::{json_bool, EngineOptions};
use risuko_http::{NoProxy, Url};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use tokio::sync::Mutex;

pub const MAX_HISTORY_DIRECTORIES: usize = 5;
pub const MAX_BT_TRACKER_LENGTH: usize = 6144;
pub const AUTO_SYNC_TRACKER_INTERVAL_MS: u64 = 12 * 60 * 60 * 1000;

const MAX_TRACKER_SOURCE_URLS: usize = 64;
const MAX_TRACKER_SOURCE_BYTES: usize = 4 * 1024 * 1024;
const MAX_TRACKER_SOURCE_CONCURRENCY: usize = 8;

#[derive(Debug, Clone, Copy)]
pub struct TrackerSourceOption {
    pub label: &'static str,
    pub url: &'static str,
    pub cdn: bool,
}

pub const TRACKER_SOURCE_OPTIONS: &[TrackerSourceOption] = &[
    TrackerSourceOption {
        label: "ngosang/trackers_best",
        url: "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best.txt",
        cdn: false,
    },
    TrackerSourceOption {
        label: "ngosang/trackers_best (CDN)",
        url: "https://cdn.jsdelivr.net/gh/ngosang/trackerslist@master/trackers_best.txt",
        cdn: true,
    },
    TrackerSourceOption {
        label: "ngosang/trackers_best_ip",
        url: "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_best_ip.txt",
        cdn: false,
    },
    TrackerSourceOption {
        label: "ngosang/trackers_best_ip (CDN)",
        url: "https://cdn.jsdelivr.net/gh/ngosang/trackerslist@master/trackers_best_ip.txt",
        cdn: true,
    },
    TrackerSourceOption {
        label: "ngosang/trackers_all",
        url: "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_all.txt",
        cdn: false,
    },
    TrackerSourceOption {
        label: "ngosang/trackers_all (CDN)",
        url: "https://cdn.jsdelivr.net/gh/ngosang/trackerslist@master/trackers_all.txt",
        cdn: true,
    },
    TrackerSourceOption {
        label: "ngosang/trackers_all_ip",
        url: "https://raw.githubusercontent.com/ngosang/trackerslist/master/trackers_all_ip.txt",
        cdn: false,
    },
    TrackerSourceOption {
        label: "ngosang/trackers_all_ip (CDN)",
        url: "https://cdn.jsdelivr.net/gh/ngosang/trackerslist@master/trackers_all_ip.txt",
        cdn: true,
    },
    TrackerSourceOption {
        label: "XIU2/best",
        url: "https://raw.githubusercontent.com/XIU2/TrackersListCollection/master/best.txt",
        cdn: false,
    },
    TrackerSourceOption {
        label: "XIU2/best (CDN)",
        url: "https://cf.trackerslist.com/best.txt",
        cdn: true,
    },
    TrackerSourceOption {
        label: "XIU2/all",
        url: "https://raw.githubusercontent.com/XIU2/TrackersListCollection/master/all.txt",
        cdn: false,
    },
    TrackerSourceOption {
        label: "XIU2/all (CDN)",
        url: "https://cf.trackerslist.com/all.txt",
        cdn: true,
    },
    TrackerSourceOption {
        label: "XIU2/http",
        url: "https://raw.githubusercontent.com/XIU2/TrackersListCollection/master/http.txt",
        cdn: false,
    },
    TrackerSourceOption {
        label: "XIU2/http (CDN)",
        url: "https://cf.trackerslist.com/http.txt",
        cdn: true,
    },
];

pub const UA_PRESETS: &[(&str, &str)] = &[
    ("aria2", "aria2/1.37.0"),
    ("transmission", "Transmission/4.0.6"),
    (
        "chrome",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/134.0.0.0 Safari/537.36",
    ),
    (
        "firefox",
        "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:136.0) Gecko/20100101 Firefox/136.0",
    ),
    ("du", "netdisk;P2SP;3.0.20.138"),
];

pub const DOH_PROVIDERS: &[(&str, &str, &str)] = &[
    (
        "cloudflare",
        "https://cloudflare-dns.com/dns-query",
        "1.1.1.1,1.0.0.1",
    ),
    ("google", "https://dns.google/dns-query", "8.8.8.8,8.8.4.4"),
    (
        "quad9",
        "https://dns.quad9.net/dns-query",
        "9.9.9.9,149.112.112.112",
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
    NoProxy::parse(value).normalized().to_string()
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
    }) || [
        "p2p-proxy",
        "p2p-no-proxy",
        "p2p-udp-proxy",
        "p2p-udp-no-proxy",
    ]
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
        .unwrap_or(false);

    if enabled && !server.is_empty() && scope_match {
        let bypass = http
            .and_then(|p| p.get("bypass"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        if NoProxy::parse(bypass).matches_url(target) {
            return Ok(None);
        }
        return Ok(Some(server.to_string()));
    }

    if scope == "download" {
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
type TrackerCacheMap = std::collections::HashMap<TrackerCacheKey, (Instant, Vec<String>)>;

#[derive(Default)]
pub struct TrackerCache {
    entries: Mutex<TrackerCacheMap>,
}

fn resolve_proxy_bypass_for_scope(
    user: &Map<String, Value>,
    system: &Map<String, Value>,
    scope: &str,
) -> String {
    let proxy_val = user.get("proxy").unwrap_or(&Value::Null);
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
        .unwrap_or(false);
    if enabled && !server.is_empty() && scope_match {
        let bypass = http
            .and_then(|p| p.get("bypass"))
            .and_then(Value::as_str)
            .unwrap_or_default();
        return normalize_proxy_bypass(bypass);
    }
    if scope == "download" {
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

        let cache_key: TrackerCacheKey = targets
            .iter()
            .map(|(u, p, b)| (u.as_str().to_string(), p.clone(), b.clone()))
            .collect();
        {
            let cache = self.entries.lock().await;
            if let Some((at, data)) = cache.get(&cache_key) {
                if at.elapsed() < Duration::from_secs(600) {
                    return Ok(data.clone());
                }
            }
        }

        let mut indexed: Vec<(usize, Result<String, String>)> =
            stream::iter(targets.into_iter().enumerate())
                .map(|(idx, (url, proxy, bypass))| async move {
                    (idx, fetch_one_tracker_source(url, proxy, bypass).await)
                })
                .buffer_unordered(MAX_TRACKER_SOURCE_CONCURRENCY)
                .collect()
                .await;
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

        let mut cache = self.entries.lock().await;
        cache.insert(cache_key, (Instant::now(), results.clone()));
        Ok(results)
    }
}

async fn fetch_one_tracker_source(
    url: Url,
    proxy_url: Option<String>,
    bypass: String,
) -> Result<String, String> {
    if !risuko_bt::webseed::is_allowed_webseed_url(&url) {
        return Err("Tracker source URL refused".to_string());
    }
    let mut builder = risuko_http::Client::builder()
        .user_agent(risuko_engine::engine::USER_AGENT)
        .redirect(
            risuko_http::Policy::limited(10).allow_only(risuko_bt::webseed::is_allowed_webseed_url),
        )
        .timeout(Duration::from_secs(30))
        .gzip(true)
        .brotli(true)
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
                    "bypass": "localhost; 10.0.0.0/8",
                    "udp": {
                        "server": "socks5://127.0.0.1:1081",
                        "bypass": "  192.168.0.0/16 ;  localhost  "
                    }
                }
            }
        }))
        .unwrap();
        let expected = normalize_proxy_bypass("  192.168.0.0/16 ;  localhost  ");
        assert_eq!(
            prepared["p2p-udp-no-proxy"].as_str(),
            Some(expected.as_str())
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
