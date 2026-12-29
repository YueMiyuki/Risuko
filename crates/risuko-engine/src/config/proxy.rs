use risuko_http::NoProxy;
use serde_json::{json, Map, Value};

use crate::engine::options::json_bool;

const SCOPES: [&str; 3] = ["download", "update-app", "update-trackers"];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyHttpProfile {
    pub enabled: bool,
    pub server: String,
    pub bypass: String,
    pub scope: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyP2pProfile {
    pub enabled: bool,
    pub server: String,
    pub bypass: String,
    pub udp_override_server: String,
    pub udp_override_bypass: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProxyProfiles {
    pub http: Option<ProxyHttpProfile>,
    pub p2p: Option<ProxyP2pProfile>,
}

impl ProxyHttpProfile {
    fn read(map: &Map<String, Value>) -> Self {
        let scope = map.get("scope").and_then(Value::as_array);
        Self {
            enabled: is_on(map.get("enable")),
            server: text(map, "server").trim().to_string(),
            bypass: text(map, "bypass").to_string(),
            scope: scope
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect(),
        }
    }

    // Reads what any version saved, including the flat fields from before there were two profiles
    fn parse(proxy: &Value) -> Self {
        let mut source = Map::new();
        if let Some(root) = proxy.as_object() {
            if proxy_has_legacy_fields(proxy) {
                source = root.clone();
            }
            if let Some(nested) = root.get("http").and_then(Value::as_object) {
                source.extend(nested.clone());
            }
        }
        Self {
            bypass: bypass_list(source.get("bypass")),
            scope: scopes(source.get("scope")),
            ..Self::read(&source)
        }
    }

    fn untouched() -> Self {
        Self {
            scope: SCOPES.map(str::to_string).to_vec(),
            ..Self::default()
        }
    }

    pub(crate) fn is_for_downloads(&self) -> bool {
        self.scope.iter().any(|scope| scope == "download")
    }

    // The values for all-proxy and no-proxy, both empty while the profile is off
    pub(crate) fn route(&self) -> [&str; 2] {
        if self.enabled && !self.server.is_empty() {
            [&self.server, &self.bypass]
        } else {
            ["", ""]
        }
    }
}

impl ProxyP2pProfile {
    fn read(map: &Map<String, Value>) -> Self {
        let empty = Map::new();
        let udp = map.get("udp").and_then(Value::as_object).unwrap_or(&empty);
        Self {
            enabled: is_on(map.get("enable")),
            server: text(map, "server").trim().to_string(),
            bypass: text(map, "bypass").to_string(),
            udp_override_server: text(udp, "server").trim().to_string(),
            udp_override_bypass: text(udp, "bypass").to_string(),
        }
    }

    fn parse(proxy: &Value) -> Self {
        let Some(map) = proxy.get("p2p").and_then(Value::as_object) else {
            return Self::default();
        };
        let udp_bypass = map.get("udp").and_then(|udp| udp.get("bypass"));
        Self {
            bypass: bypass_list(map.get("bypass")),
            udp_override_bypass: bypass_list(udp_bypass),
            ..Self::read(map)
        }
    }

    pub fn udp_server(&self) -> &str {
        if self.udp_override_server.is_empty() {
            &self.server
        } else {
            &self.udp_override_server
        }
    }

    pub fn udp_bypass(&self) -> &str {
        if self.udp_override_server.is_empty() {
            &self.bypass
        } else {
            &self.udp_override_bypass
        }
    }

    // The values for p2p-proxy, p2p-no-proxy, p2p-udp-proxy and p2p-udp-no-proxy
    pub(crate) fn route(&self) -> [&str; 4] {
        let [mut tcp, mut udp] = [["", ""], ["", ""]];
        if self.enabled && !self.server.is_empty() {
            tcp = [&self.server, &self.bypass];
        }
        if self.enabled && !self.udp_server().is_empty() {
            udp = [self.udp_server(), self.udp_bypass()];
        }
        [tcp[0], tcp[1], udp[0], udp[1]]
    }
}

pub(crate) fn parse_proxy(proxy: &Value) -> (ProxyHttpProfile, ProxyP2pProfile) {
    (
        ProxyHttpProfile::parse(proxy),
        ProxyP2pProfile::parse(proxy),
    )
}

pub fn normalize_proxy_config(proxy: &Value) -> Value {
    let (http, p2p) = parse_proxy(proxy);
    json!({
        "http": {
            "enable": http.enabled,
            "server": http.server,
            "bypass": http.bypass,
            "scope": http.scope,
        },
        "p2p": {
            "enable": p2p.enabled,
            "server": p2p.server,
            "bypass": p2p.bypass,
            "udp": { "server": p2p.udp_override_server, "bypass": p2p.udp_override_bypass },
        },
    })
}

pub fn proxy_profiles(normalized: &Value) -> ProxyProfiles {
    let profile = |name: &str| normalized.get(name).and_then(Value::as_object);
    ProxyProfiles {
        http: profile("http").map(ProxyHttpProfile::read),
        p2p: profile("p2p").map(ProxyP2pProfile::read),
    }
}

pub fn proxy_has_legacy_fields(proxy: &Value) -> bool {
    proxy.as_object().is_some_and(|root| {
        ["enable", "server", "bypass", "scope"]
            .iter()
            .any(|key| root.contains_key(*key))
    })
}

// A profile still at its defaults leaves the route that system.json holds alone
pub fn proxy_http_profile_is_explicit(proxy: &Value) -> bool {
    proxy_has_legacy_fields(proxy)
        || ProxyHttpProfile::parse(proxy) != ProxyHttpProfile::untouched()
}

pub fn proxy_p2p_profile_is_explicit(proxy: &Value) -> bool {
    ProxyP2pProfile::parse(proxy) != ProxyP2pProfile::default()
}

fn text<'a>(map: &'a Map<String, Value>, key: &str) -> &'a str {
    map.get(key).and_then(Value::as_str).unwrap_or("")
}

fn is_on(value: Option<&Value>) -> bool {
    value.and_then(json_bool) == Some(true)
}

fn bypass_list(value: Option<&Value>) -> String {
    let raw = match value {
        Some(Value::String(list)) => list.clone(),
        Some(Value::Array(hosts)) => hosts
            .iter()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(","),
        _ => String::new(),
    };
    NoProxy::normalize(raw)
}

fn scopes(value: Option<&Value>) -> Vec<String> {
    let lists: Vec<&str> = match value {
        None | Some(Value::Null) => return SCOPES.map(str::to_string).to_vec(),
        Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).collect(),
        Some(Value::String(list)) => vec![list],
        Some(_) => Vec::new(),
    };
    let mut known = Vec::new();
    for scope in lists.iter().flat_map(|list| list.split([',', '\r', '\n'])) {
        let scope = scope.trim().to_ascii_lowercase();
        if SCOPES.contains(&scope.as_str()) && !known.contains(&scope) {
            known.push(scope);
        }
    }
    known
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalize_proxy_config_migrates_legacy_fields_into_http() {
        let normalized = normalize_proxy_config(&json!({
            "enable": "true",
            "server": " http://proxy.example:8080 ",
            "bypass": " Example.COM,\n127.0.0.1, example.com ",
            "scope": ["download", "download", "unsupported"]
        }));

        assert_eq!(
            normalized,
            json!({
                "http": {
                    "enable": true,
                    "server": "http://proxy.example:8080",
                    "bypass": "example.com,127.0.0.1",
                    "scope": ["download"]
                },
                "p2p": {
                    "enable": false,
                    "server": "",
                    "bypass": "",
                    "udp": {
                        "server": "",
                        "bypass": ""
                    }
                }
            })
        );
    }

    #[test]
    fn normalize_proxy_config_fills_nested_defaults_independently() {
        let normalized = normalize_proxy_config(&json!({
            "http": {
                "enable": 1,
                "server": "http://proxy.example:8080",
                "bypass": " .Example.com, example.com:443 ",
                "scope": "download, update-trackers"
            },
            "p2p": {
                "enable": "on",
                "server": "socks5h://proxy.example:1080",
                "bypass": "10.0.0.0/8"
            }
        }));

        assert_eq!(
            normalized.get("http").and_then(|v| v.get("scope")),
            Some(&json!(["download", "update-trackers"]))
        );
        assert_eq!(
            normalized.get("http").and_then(|v| v.get("bypass")),
            Some(&json!("example.com,example.com:443"))
        );
        assert_eq!(
            normalized.get("p2p"),
            Some(&json!({
                "enable": true,
                "server": "socks5h://proxy.example:1080",
                "bypass": "10.0.0.0/8",
                "udp": {
                    "server": "",
                    "bypass": ""
                }
            }))
        );
    }

    #[test]
    fn normalize_proxy_config_keeps_an_independent_udp_override() {
        let normalized = normalize_proxy_config(&json!({
            "p2p": {
                "enable": true,
                "server": "http://tcp.example:8080",
                "bypass": "tcp.example",
                "udp": {
                    "server": "socks5h://udp.example:1080",
                    "bypass": "udp.example"
                }
            }
        }));

        assert_eq!(
            normalized.get("p2p").and_then(|p| p.get("udp")),
            Some(&json!({
                "server": "socks5h://udp.example:1080",
                "bypass": "udp.example"
            }))
        );
    }

    #[test]
    fn normalize_proxy_config_accepts_array_bypass_values() {
        let normalized = normalize_proxy_config(&json!({
            "http": { "bypass": [" Example.com ", "127.0.0.1", 42] },
            "p2p": { "bypass": ["10.0.0.0/8", "10.0.0.0/8"] }
        }));

        assert_eq!(
            normalized.get("http").and_then(|v| v.get("bypass")),
            Some(&json!("example.com,127.0.0.1"))
        );
        assert_eq!(
            normalized.get("p2p").and_then(|v| v.get("bypass")),
            Some(&json!("10.0.0.0/8"))
        );
    }

    #[test]
    fn normalize_proxy_config_migrates_legacy_http_fields_alongside_p2p() {
        let normalized = normalize_proxy_config(&json!({
            "enable": true,
            "server": "http://legacy.example:8080",
            "p2p": {
                "enable": true,
                "server": "socks5://p2p.example:1080"
            }
        }));

        assert_eq!(
            normalized.get("http").and_then(|v| v.get("server")),
            Some(&json!("http://legacy.example:8080"))
        );
        assert_eq!(
            normalized.get("p2p").and_then(|v| v.get("server")),
            Some(&json!("socks5://p2p.example:1080"))
        );
    }

    #[test]
    fn normalize_proxy_config_merges_partial_nested_http_over_legacy() {
        let normalized = normalize_proxy_config(&json!({
            "enable": true,
            "server": "http://legacy.example:8080",
            "bypass": "legacy.example",
            "scope": ["download", "update-app"],
            "http": { "bypass": "nested.example" }
        }));

        assert_eq!(
            normalized.get("http"),
            Some(&json!({
                "enable": true,
                "server": "http://legacy.example:8080",
                "bypass": "nested.example",
                "scope": ["download", "update-app"]
            }))
        );
    }

    #[test]
    fn normalize_proxy_config_keeps_explicit_empty_scope_disabled() {
        let normalized = normalize_proxy_config(&json!({
            "http": { "scope": [], "bypass": "invalid host, ," },
            "p2p": { "bypass": "example.com\nexample.com" }
        }));

        assert_eq!(
            normalized.get("http").and_then(|v| v.get("scope")),
            Some(&json!([]))
        );
        assert_eq!(
            normalized.get("http").and_then(|v| v.get("bypass")),
            Some(&json!(""))
        );
        assert_eq!(
            normalized.get("p2p").and_then(|v| v.get("bypass")),
            Some(&json!("example.com"))
        );
    }

    #[test]
    fn normalize_proxy_config_treats_null_scope_as_default() {
        let normalized = normalize_proxy_config(&json!({
            "http": { "scope": null }
        }));

        assert_eq!(
            normalized.get("http").and_then(|http| http.get("scope")),
            Some(&json!(["download", "update-app", "update-trackers"]))
        );
    }

    #[test]
    fn proxy_profiles_trims_servers_and_keeps_bypass_and_scope_as_stored() {
        let profiles = proxy_profiles(&json!({
            "http": {
                "enable": "on",
                "server": " http://proxy.example:8080 ",
                "bypass": " a.example\na.example ",
                "scope": [" download ", "update-app", 1]
            },
            "p2p": {
                "enable": true,
                "server": " socks5://tcp.example:1080 ",
                "bypass": " tcp.example ",
                "udp": {
                    "server": " socks5h://udp.example:1080 ",
                    "bypass": " udp.example "
                }
            }
        }));

        assert_eq!(
            profiles,
            ProxyProfiles {
                http: Some(ProxyHttpProfile {
                    enabled: true,
                    server: "http://proxy.example:8080".into(),
                    bypass: " a.example\na.example ".into(),
                    scope: vec![" download ".into(), "update-app".into()],
                }),
                p2p: Some(ProxyP2pProfile {
                    enabled: true,
                    server: "socks5://tcp.example:1080".into(),
                    bypass: " tcp.example ".into(),
                    udp_override_server: "socks5h://udp.example:1080".into(),
                    udp_override_bypass: " udp.example ".into(),
                }),
            }
        );
    }

    #[test]
    fn proxy_profiles_are_present_only_for_object_profiles() {
        assert_eq!(proxy_profiles(&Value::Null), ProxyProfiles::default());
        assert_eq!(
            proxy_profiles(&json!({ "http": "http://proxy.example:8080", "p2p": null })),
            ProxyProfiles::default()
        );
        assert_eq!(
            proxy_profiles(&json!({ "http": {}, "p2p": { "udp": "ignored" } })),
            ProxyProfiles {
                http: Some(ProxyHttpProfile::default()),
                p2p: Some(ProxyP2pProfile::default()),
            }
        );
        assert_eq!(
            proxy_profiles(&json!({ "p2p": {} })),
            ProxyProfiles {
                http: None,
                p2p: Some(ProxyP2pProfile::default()),
            }
        );
    }

    #[test]
    fn p2p_udp_route_uses_the_override_only_when_it_has_a_server() {
        let mut p2p = ProxyP2pProfile {
            enabled: true,
            server: "socks5://tcp.example:1080".into(),
            bypass: "tcp.example".into(),
            udp_override_server: "socks5h://udp.example:1080".into(),
            udp_override_bypass: "udp.example".into(),
        };
        assert_eq!(p2p.udp_server(), "socks5h://udp.example:1080");
        assert_eq!(p2p.udp_bypass(), "udp.example");

        p2p.udp_override_bypass.clear();
        assert_eq!(p2p.udp_server(), "socks5h://udp.example:1080");
        assert_eq!(p2p.udp_bypass(), "");

        p2p.udp_override_server.clear();
        p2p.udp_override_bypass = "ignored.example".into();
        assert_eq!(p2p.udp_server(), "socks5://tcp.example:1080");
        assert_eq!(p2p.udp_bypass(), "tcp.example");

        p2p.server.clear();
        assert_eq!(p2p.udp_server(), "");
        assert_eq!(p2p.udp_bypass(), "tcp.example");
    }
}
