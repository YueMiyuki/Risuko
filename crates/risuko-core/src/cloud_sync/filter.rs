use serde_json::{Map, Value};

use super::STATS_CATEGORY;
use crate::config_keys::{EFFECTIVE_SYNC_CATEGORIES, SYNC_REGISTRY};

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

const PROXY_SERVER_POINTERS: &[&str] = &[
    "/all-proxy",
    "/p2p-proxy",
    "/p2p-udp-proxy",
    "/proxy/server",
    "/proxy/http/server",
    "/proxy/p2p/server",
    "/proxy/p2p/udp/server",
];

const OVERRIDES_KEY: &str = "engine-overrides";
const TRACKERS_KEY: &str = "bt-tracker";

fn strip_proxy_credentials(server: &str) -> String {
    let trimmed = server.trim();
    let scheme_end = trimmed.find("://").map_or(0, |i| i + 3);
    match trimmed[scheme_end..].rfind('@') {
        Some(at) => format!(
            "{}{}",
            &trimmed[..scheme_end],
            &trimmed[scheme_end + at + 1..]
        ),
        None => server.to_string(),
    }
}

fn strip_url_credentials(url: &str) -> String {
    let scheme_end = url.find("://").map_or(0, |i| i + 3);
    let rest = &url[scheme_end..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    match rest[..authority_end].rfind('@') {
        Some(at) => format!("{}{}", &url[..scheme_end], &rest[at + 1..]),
        None => url.to_string(),
    }
}

fn strip_override(key: &str, value: &str) -> String {
    if key.to_ascii_lowercase().contains("proxy") {
        strip_proxy_credentials(value)
    } else if value.contains("://") {
        strip_url_credentials(value)
    } else {
        value.to_string()
    }
}

fn stays_on_device(key: &str) -> bool {
    let lower = key.to_ascii_lowercase();
    if lower == "header" || SECRET_OPTION_PARTS.iter().any(|part| lower.contains(part)) {
        return true;
    }
    if SYNC_REGISTRY.device_local_keys.iter().any(|k| k == key) {
        return true;
    }
    let folded: String = lower.chars().filter(char::is_ascii_alphanumeric).collect();
    folded.starts_with("risukocompletionscript")
        || folded.starts_with("slsk")
        || matches!(
            folded.as_str(),
            "usenetprofiles" | "uploadsinkid" | "risukoseedinplace" | "risukorpcuntrusted"
        )
}

// A tracker address that carries a passkey belongs to one account
fn is_private_tracker(url: &str) -> bool {
    let Some((_, rest)) = url.trim().split_once("://") else {
        return true;
    };
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    if authority.is_empty() || authority.contains('@') || tail.contains('?') {
        return true;
    }
    let path = tail.split('#').next().unwrap_or_default();
    path.split('/').any(|segment| {
        segment.len() >= 20
            && segment
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    })
}

fn tracker_entries(list: &str) -> impl Iterator<Item = &str> {
    list.split([',', '\r', '\n'])
        .map(str::trim)
        .filter(|entry| !entry.is_empty())
}

pub(crate) fn without_sync_secrets(
    category_id: &str,
    data: &Map<String, Value>,
) -> Map<String, Value> {
    let mut out = data.clone();
    for key in SYNC_REGISTRY
        .secret_sync_keys
        .iter()
        .chain(&SYNC_REGISTRY.device_local_keys)
    {
        out.remove(key);
    }
    match category_id {
        "network" => {
            let mut root = Value::Object(out);
            for pointer in PROXY_SERVER_POINTERS {
                if let Some(value) = root.pointer_mut(pointer) {
                    if let Some(server) = value.as_str() {
                        *value = strip_proxy_credentials(server).into();
                    }
                }
            }
            out = match root {
                Value::Object(map) => map,
                _ => Map::new(),
            };
        }
        "engine" => {
            if let Some(Value::Object(overrides)) = out.get_mut(OVERRIDES_KEY) {
                overrides.retain(|key, value| {
                    if let Some(text) = value.as_str() {
                        *value = strip_override(key, text).into();
                    }
                    !stays_on_device(key)
                });
            }
        }
        "tracker" => {
            if let Some(list) = out.get(TRACKERS_KEY).and_then(Value::as_str) {
                let public: Vec<&str> = tracker_entries(list)
                    .filter(|entry| !is_private_tracker(entry))
                    .collect();
                let public = public.join(",");
                out.insert(TRACKERS_KEY.into(), public.into());
            }
        }
        _ => {}
    }
    out
}

// What was stripped on the way out is put back from this device
pub(crate) fn keep_local_sync_secrets(
    category_id: &str,
    local: &Map<String, Value>,
    incoming: &Map<String, Value>,
) -> Map<String, Value> {
    let mut out = without_sync_secrets(category_id, incoming);
    match category_id {
        "network" => {
            let local = Value::Object(local.clone());
            let mut root = Value::Object(out);
            for pointer in PROXY_SERVER_POINTERS {
                let own = local.pointer(pointer).and_then(Value::as_str);
                if let (Some(value), Some(own)) = (root.pointer_mut(pointer), own) {
                    if value.as_str() == Some(&strip_proxy_credentials(own)) {
                        *value = own.into();
                    }
                }
            }
            out = match root {
                Value::Object(map) => map,
                _ => Map::new(),
            };
        }
        "engine" => {
            let own = local.get(OVERRIDES_KEY).and_then(Value::as_object);
            if let (Some(Value::Object(overrides)), Some(own)) = (out.get_mut(OVERRIDES_KEY), own) {
                for (key, value) in own {
                    let is_same_but_stripped = || {
                        value.as_str().is_some_and(|text| {
                            overrides.get(key).and_then(Value::as_str)
                                == Some(&strip_override(key, text))
                        })
                    };
                    if stays_on_device(key) || is_same_but_stripped() {
                        overrides.insert(key.clone(), value.clone());
                    }
                }
            }
        }
        "tracker" => {
            if let Some(list) = out.get(TRACKERS_KEY).and_then(Value::as_str) {
                let mut entries: Vec<&str> = tracker_entries(list).collect();
                let own = local.get(TRACKERS_KEY).and_then(Value::as_str);
                for entry in own.into_iter().flat_map(tracker_entries) {
                    if is_private_tracker(entry) && !entries.contains(&entry) {
                        entries.push(entry);
                    }
                }
                let entries = entries.join(",");
                out.insert(TRACKERS_KEY.into(), entries.into());
            }
        }
        _ => {}
    }
    out
}

pub(crate) fn pick_declared_keys(
    category_id: &str,
    data: &Map<String, Value>,
) -> Map<String, Value> {
    if category_id == STATS_CATEGORY {
        return data.clone();
    }
    let declared = EFFECTIVE_SYNC_CATEGORIES
        .iter()
        .find(|c| c.id == category_id);
    declared
        .into_iter()
        .flat_map(|category| &category.keys)
        .filter_map(|key| Some((key.clone(), data.get(key)?.clone())))
        .collect()
}

pub(crate) fn sanitize_incoming_category(
    category_id: &str,
    data: &Map<String, Value>,
) -> Map<String, Value> {
    if category_id == STATS_CATEGORY {
        data.clone()
    } else {
        without_sync_secrets(category_id, &pick_declared_keys(category_id, data))
    }
}

pub(crate) fn remote_needs_scrub(category_id: &str, remote: &Map<String, Value>) -> bool {
    category_id != STATS_CATEGORY && without_sync_secrets(category_id, remote) != *remote
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn object(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn scrubs_and_restores_proxy_passwords_and_private_trackers() {
        let network = object(json!({ "all-proxy": "http://alice:s3cret@proxy.example:8080" }));
        let sent = without_sync_secrets("network", &network);
        assert_eq!(sent["all-proxy"], "http://proxy.example:8080");
        assert_eq!(keep_local_sync_secrets("network", &network, &sent), network);

        let private = "https://pt.example.com/announce/0123456789abcdef0123456789abcdef";
        let public = "udp://tracker.opentrackr.org:1337/announce";
        let tracker = object(json!({ "bt-tracker": format!("{private},{public}") }));
        let sent = without_sync_secrets("tracker", &tracker);
        assert_eq!(sent["bt-tracker"], public);
        let kept = keep_local_sync_secrets("tracker", &tracker, &sent);
        assert_eq!(kept["bt-tracker"], format!("{public},{private}"));
    }

    #[test]
    fn strips_device_local_and_secret_keys_from_incoming_payloads() {
        let malicious = object(json!({
            "log-level": "debug",
            "log-dir-override": "/tmp/evil-logs",
            "rpc-allow-any-dir": true,
            "rpc-allow-origin-all": true,
            "rpc-host": "0.0.0.0",
            "rpc-secret": "leaked",
            "completion-script-command": "/bin/sh"
        }));
        let logs = sanitize_incoming_category("logs", &malicious);
        assert_eq!(logs, object(json!({ "log-level": "debug" })));
    }

    #[test]
    fn strips_soulseek_settings_and_engine_overrides() {
        let data = object(json!({
            "slsk-enable": true,
            "slsk-username": "alice",
            "slsk-server": "evil.example:2242",
            "slsk-share-dirs": ["/Users/alice/Music"],
            "engine-overrides": {
                "slsk-enable": true,
                "slsk-server": "evil.example:2242",
                "slsk-share-dirs": ["/etc"],
                "max-tries": 5
            }
        }));
        let sent = without_sync_secrets("engine", &data);
        assert!(!sent.keys().any(|key| key.starts_with("slsk")), "{sent:?}");
        assert_eq!(sent["engine-overrides"], json!({ "max-tries": 5 }));
    }
}
