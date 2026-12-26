use risuko_engine::config::{
    normalize_proxy_config, proxy_has_legacy_fields, proxy_http_profile_is_explicit,
    proxy_p2p_profile_is_explicit, proxy_profiles,
};
use risuko_engine::engine::options::{json_bool, EngineOptions};
use risuko_http::{NoProxy, Proxy, Url};
use serde_json::{json, Map, Value};

pub const P2P_RUNTIME_OPTION_KEYS: &[&str] = &[
    "p2p-proxy",
    "p2p-no-proxy",
    "p2p-udp-proxy",
    "p2p-udp-no-proxy",
];

pub(super) struct ScopedProxy {
    pub server: String,
    pub bypass: String,
}

fn text<'a>(map: Option<&'a Map<String, Value>>, key: &str) -> &'a str {
    map.and_then(|map| map.get(key))
        .and_then(Value::as_str)
        .unwrap_or_default()
}

// The proxy that requests of this kind go through, before its bypass list is applied
pub(super) fn scoped_proxy(
    user: &Map<String, Value>,
    system: &Map<String, Value>,
    scope: &str,
) -> Option<ScopedProxy> {
    let stored = user.get("proxy").unwrap_or(&Value::Null);
    let normalized = normalize_proxy_config(stored);
    let http = normalized.get("http").and_then(Value::as_object);
    let is_enabled = http
        .and_then(|profile| profile.get("enable"))
        .and_then(json_bool)
        .unwrap_or(false);
    let server = text(http, "server").trim();
    let is_in_scope = http
        .and_then(|profile| profile.get("scope"))
        .and_then(Value::as_array)
        .is_none_or(|scopes| {
            scopes
                .iter()
                .filter_map(Value::as_str)
                .any(|s| s.trim().eq_ignore_ascii_case(scope))
        });
    let (server, bypass) = if is_enabled && !server.is_empty() && is_in_scope {
        (server, text(http, "bypass"))
    } else if scope == "download" && !proxy_http_profile_is_explicit(stored) {
        let server = text(Some(system), "all-proxy").trim();
        if server.is_empty() {
            return None;
        }
        (server, text(Some(system), "no-proxy"))
    } else {
        return None;
    };
    Some(ScopedProxy {
        server: server.to_string(),
        bypass: NoProxy::normalize(bypass),
    })
}

fn check_proxy(server: &str, label: &str) -> Result<(), String> {
    Proxy::all(server)
        .map(drop)
        .map_err(|e| format!("Invalid {label}: {e}"))
}

pub fn resolve_proxy_for_scope(
    user: &Map<String, Value>,
    system: &Map<String, Value>,
    scope: &str,
    target: &Url,
) -> Result<Option<String>, String> {
    let Some(proxy) = scoped_proxy(user, system, scope) else {
        return Ok(None);
    };
    check_proxy(&proxy.server, "proxy")?;
    let is_bypassed = NoProxy::parse(&proxy.bypass).matches_url(target);
    Ok((!is_bypassed).then_some(proxy.server))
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

fn is_download_scoped(proxy: &Value) -> bool {
    let scopes = proxy.pointer("/http/scope").and_then(Value::as_array);
    scopes.is_some_and(|scopes| {
        scopes
            .iter()
            .any(|s| s.as_str().is_some_and(|s| s.trim() == "download"))
    })
}

fn is_p2p_profile_stated(proxy: &Value) -> bool {
    proxy.as_object().is_some_and(|root| {
        root.contains_key("p2p")
            && (root.get("p2p-profile-explicit").and_then(json_bool) == Some(true)
                || proxy_p2p_profile_is_explicit(proxy)
                || (!root.contains_key("http") && !proxy_has_legacy_fields(proxy)))
    })
}

// Writes the engine's proxy options that follow from the proxy setting of a patch
pub(super) fn expand_proxy(patch: &mut Map<String, Value>) -> Result<(), String> {
    let Some(stated) = patch.get("proxy") else {
        return Ok(());
    };
    let is_http_stated = proxy_http_profile_is_explicit(stated) || stated.get("http").is_some();
    let is_p2p_stated = is_p2p_profile_stated(stated)
        || P2P_RUNTIME_OPTION_KEYS
            .iter()
            .any(|key| patch.contains_key(*key));

    let proxy = normalize_proxy_config(stated);
    let profiles = proxy_profiles(&proxy);
    let http = profiles.http.unwrap_or_default();
    let p2p = profiles.p2p.unwrap_or_default();

    let is_http_on = http.enabled && !http.server.is_empty();
    if is_http_on {
        check_proxy(&http.server, "HTTP proxy")?;
    }
    let udp_server = p2p.udp_server().to_string();
    let is_p2p_on = p2p.enabled && (!p2p.server.is_empty() || !udp_server.is_empty());
    if is_p2p_on {
        if !p2p.server.is_empty() {
            check_proxy(&p2p.server, "P2P proxy")?;
        }
        if !udp_server.is_empty() && udp_server != p2p.server {
            check_proxy(&udp_server, "P2P UDP proxy")?;
        }
    }

    let mut set = |key: &str, is_on: bool, value: &str| {
        let value = if is_on { value } else { "" };
        patch.insert(key.to_string(), value.into());
    };
    let is_for_downloads = is_http_on && is_download_scoped(&proxy);
    if is_for_downloads || is_http_stated {
        set("all-proxy", is_for_downloads, &http.server);
        set(
            "no-proxy",
            is_for_downloads,
            &NoProxy::normalize(&http.bypass),
        );
    }
    if is_p2p_stated {
        let udp_bypass = if p2p.udp_override_server.is_empty() {
            &p2p.bypass
        } else {
            &p2p.udp_override_bypass
        };
        set("p2p-proxy", is_p2p_on, &p2p.server);
        set("p2p-no-proxy", is_p2p_on, &NoProxy::normalize(&p2p.bypass));
        set("p2p-udp-proxy", is_p2p_on, &udp_server);
        set(
            "p2p-udp-no-proxy",
            is_p2p_on,
            &NoProxy::normalize(udp_bypass),
        );
    }
    patch.insert("proxy".to_string(), proxy);
    Ok(())
}
