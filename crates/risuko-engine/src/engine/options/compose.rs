use serde_json::{Map, Value};

use super::{EngineOptions, TASK_P2P_PROXY_OVERRIDE_KEY};
use crate::config::{self, parse_proxy};

// User settings that the engine reads next to those of system.json
const USER_KEYS: [&str; 22] = [
    "rpc-host",
    "m3u8-output-format",
    "media-format",
    "youtube-format",
    "enable-seeding",
    "keep-seeding",
    "bt-create-subfolder",
    "bt-enable-upnp",
    "bt-upnp-lease",
    "bt-encryption-policy",
    "bt-listen-v6",
    "bt-enable-lsd",
    "purge-record-on-start",
    "task-routing-rules",
    "file-category-dirs",
    "max-worker-retries",
    "usenet-profiles",
    "usenet-archive-limits",
    "usenet-cleanup-mode",
    "pbh-enable",
    "pbh-listen-port",
    "pbh-rpc-secret",
];

// They mean the same, and the first one set counts
pub(crate) const MEDIA_FORMAT_KEYS: [&str; 3] = ["media-format", "youtube-format", "yt-format"];

const HTTP_ROUTE_KEYS: [&str; 2] = ["all-proxy", "no-proxy"];
const P2P_ROUTE_KEYS: [&str; 4] = [
    "p2p-proxy",
    "p2p-no-proxy",
    "p2p-udp-proxy",
    "p2p-udp-no-proxy",
];

fn is_reserved_engine_key(key: &str) -> bool {
    let key = key.to_ascii_lowercase();
    key.starts_with("rpc-")
        || key.starts_with("slsk-")
        || key.ends_with("-port")
        || key.ends_with("-secret")
}

fn apply_engine_overrides(global: &mut Map<String, Value>, user: &Map<String, Value>) {
    match user.get("engine-overrides") {
        Some(Value::Object(overrides)) => global.extend(
            overrides
                .iter()
                .filter(|(key, _)| !is_reserved_engine_key(key))
                .map(|(key, value)| (key.clone(), value.clone())),
        ),
        Some(other) => {
            tracing::warn!("Ignoring invalid engine-overrides value: expected object, got {other}")
        }
        None => {}
    }
}

fn set_route<const N: usize>(map: &mut Map<String, Value>, keys: [&str; N], route: [&str; N]) {
    for (key, value) in keys.into_iter().zip(route) {
        map.insert(key.into(), value.into());
    }
}

impl EngineOptions {
    pub fn from_config(system: &Map<String, Value>, user: &Map<String, Value>) -> Self {
        let mut global = system.clone();
        for key in USER_KEYS {
            if let Some(value) = user.get(key) {
                global.insert(key.into(), value.clone());
            }
        }
        apply_engine_overrides(&mut global, user);

        if let Some(proxy) = user.get("proxy") {
            let (http, p2p) = parse_proxy(proxy);
            if http.enabled || config::proxy_http_profile_is_explicit(proxy) {
                let route = if http.is_for_downloads() {
                    http.route()
                } else {
                    ["", ""]
                };
                set_route(&mut global, HTTP_ROUTE_KEYS, route);
            }
            if config::proxy_p2p_profile_is_explicit(proxy) {
                set_route(&mut global, P2P_ROUTE_KEYS, p2p.route());
            }
        }

        Self { global }
    }

    // A task's own proxy settings; P2P follows the HTTP ones unless the task says otherwise
    pub fn merge_task_options(&self, task: &Map<String, Value>) -> Map<String, Value> {
        let mut merged = self.global.clone();
        merged.extend(task.clone());
        let has = |key: &str| task.contains_key(key);
        if MEDIA_FORMAT_KEYS.iter().any(|key| has(key)) {
            merged.retain(|key, _| has(key) || !MEDIA_FORMAT_KEYS.contains(&key.as_str()));
        }
        let [all_proxy, no_proxy] = HTTP_ROUTE_KEYS;
        let [p2p_tcp, p2p_bypass, p2p_udp, p2p_udp_bypass] = P2P_ROUTE_KEYS;
        let proxy = task.get("proxy");
        let mut has_own_p2p = P2P_ROUTE_KEYS.iter().any(|key| has(key));
        let mut has_own_udp = has(p2p_udp) || has(p2p_udp_bypass);

        match proxy {
            Some(Value::String(server)) => {
                for key in [all_proxy, p2p_tcp] {
                    merged.insert(key.into(), server.as_str().into());
                }
                for (key, value) in [
                    (no_proxy, ""),
                    (p2p_bypass, ""),
                    (p2p_udp, server.as_str()),
                    (p2p_udp_bypass, ""),
                ] {
                    if !has(key) {
                        merged.insert(key.into(), value.into());
                    }
                }
            }
            Some(profiles @ Value::Object(map)) => {
                let (http, p2p) = parse_proxy(profiles);
                set_route(&mut merged, HTTP_ROUTE_KEYS, http.route());
                set_route(&mut merged, P2P_ROUTE_KEYS, p2p.route());
                if let Some(own) = map.get("p2p") {
                    has_own_p2p = true;
                    has_own_udp |= own.get("udp").is_some_and(Value::is_object);
                }
            }
            _ => {}
        }

        let has_own_http = proxy.is_some() || has(all_proxy) || has(no_proxy);
        let mut copy = |from: &str, to: &str| {
            if let Some(value) = merged.get(from).cloned() {
                merged.insert(to.into(), value);
            }
        };
        if has_own_http && !has_own_p2p {
            copy(all_proxy, p2p_tcp);
            copy(no_proxy, p2p_bypass);
            copy(all_proxy, p2p_udp);
            copy(no_proxy, p2p_udp_bypass);
        }
        if has_own_p2p && !has_own_udp {
            copy(p2p_tcp, p2p_udp);
            copy(p2p_bypass, p2p_udp_bypass);
        }
        if has_own_http || has_own_p2p {
            merged.insert(TASK_P2P_PROXY_OVERRIDE_KEY.into(), true.into());
        }
        merged
    }

    pub fn p2p_proxy_connector(&self) -> Result<risuko_http::ProxyConnector, String> {
        let [tcp, bypass, udp, udp_bypass] =
            P2P_ROUTE_KEYS.map(|key| self.get_str(key).unwrap_or(""));
        build_p2p_proxy_connector(tcp, bypass, udp, udp_bypass)
    }
}

pub(crate) fn build_p2p_proxy_connector(
    tcp_server: &str,
    tcp_bypass: &str,
    udp_server: &str,
    udp_bypass: &str,
) -> Result<risuko_http::ProxyConnector, String> {
    let (tcp_server, tcp_bypass) = (tcp_server.trim(), tcp_bypass.trim());
    let (mut udp_server, mut udp_bypass) = (udp_server.trim(), udp_bypass.trim());
    if udp_server.is_empty() {
        (udp_server, udp_bypass) = (tcp_server, tcp_bypass);
    }

    let proxy = |server: &str, bypass: &str, network: &str| {
        risuko_http::Proxy::all_with_bypass(server, bypass)
            .map(risuko_http::ProxyConnector::from_proxy)
            .map_err(|error| format!("invalid P2P {network} proxy: {error}"))
    };
    let tcp = if tcp_server.is_empty() {
        risuko_http::ProxyConnector::direct()
    } else {
        proxy(tcp_server, tcp_bypass, "TCP")?
    };
    if udp_server.is_empty() || (udp_server, udp_bypass) == (tcp_server, tcp_bypass) {
        return Ok(tcp);
    }
    Ok(tcp.with_udp_proxy(Some(proxy(udp_server, udp_bypass, "UDP")?)))
}
