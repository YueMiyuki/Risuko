use std::collections::HashMap;

use risuko_engine::engine::options::{json_bool, EngineOptions};
use risuko_engine::engine::rpc::{is_loopback_host, ALLOW_ORIGIN_ALL_KEY};
use serde_json::{json, Map, Value};

use super::{HealthCheck, HealthFix, HealthPlatformContext};
use crate::i18n::I18n;

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub(super) fn general(
    options: &EngineOptions,
    live: Option<&HashMap<String, Value>>,
    is_running: bool,
    t: &I18n,
) -> Vec<HealthCheck> {
    let (host, port) = (options.rpc_host(), options.rpc_listen_port());
    let address = format!("{host}:{port}");
    let endpoint = t.t_args("health.results.rpc-address", &[("address", &address)]);
    vec![
        engine_running(is_running, t),
        HealthCheck::ok("app-version", format!("Risuko {APP_VERSION}"))
            .with_details(json!({ "version": APP_VERSION })),
        HealthCheck::ok("rpc-endpoint", endpoint)
            .with_details(json!({ "host": host, "port": port })),
        rpc_secret(options, live, t),
    ]
}

fn engine_running(is_running: bool, t: &I18n) -> HealthCheck {
    const ID: &str = "engine-running";
    if !is_running {
        let fix = Some(HealthFix::restart_engine());
        return HealthCheck::fail(ID, t.t("health.results.engine-stopped"), fix);
    }
    let uptime = risuko_engine::engine::engine_uptime().unwrap_or_default();
    HealthCheck::ok(ID, t.t("health.results.engine-running"))
        .with_details(json!({ "uptimeSeconds": uptime.as_secs() }))
}

// What the engine started with stays in force until it restarts
fn started_open_to_websites(live: &HashMap<String, Value>) -> bool {
    let secret = live.get("rpc-secret").and_then(Value::as_str);
    let is_allowed = live.get(ALLOW_ORIGIN_ALL_KEY).and_then(json_bool);
    is_allowed.unwrap_or(false) && secret.unwrap_or("").is_empty()
}

fn rpc_secret(
    options: &EngineOptions,
    live: Option<&HashMap<String, Value>>,
    t: &I18n,
) -> HealthCheck {
    const ID: &str = "rpc-secret";
    let has_no_secret = options.rpc_secret().is_empty();
    if has_no_secret && !is_loopback_host(&options.rpc_host()) {
        return HealthCheck::warn(
            ID,
            t.t("health.results.rpc-open"),
            Some(HealthFix::open_pref("advanced")),
        );
    }
    let is_open_to_websites = (has_no_secret
        && options.get_bool(ALLOW_ORIGIN_ALL_KEY).unwrap_or(false))
        || live.is_some_and(started_open_to_websites);
    if is_open_to_websites {
        let warning = t.t("preferences.rpc-allow-origin-all-warning");
        let fix = Some(HealthFix::open_pref(ALLOW_ORIGIN_ALL_KEY));
        return HealthCheck::warn(ID, warning, fix);
    }
    HealthCheck::ok(ID, t.t("health.results.rpc-protected"))
}

pub(super) fn system(
    platform: &HealthPlatformContext,
    prevents_sleep: bool,
    t: &I18n,
) -> Vec<HealthCheck> {
    const SLEEP: &str = "sleep-inhibit";
    let vault = if platform.vault_enabled {
        t.t("preferences.vault-enabled")
    } else {
        t.t("preferences.vault-disabled")
    };
    let autostart = platform.autostart_enabled.map(|is_enabled| {
        if is_enabled {
            HealthCheck::ok("autostart", t.t("health.results.login-on"))
        } else {
            HealthCheck::skipped("autostart", t.t("health.results.login-off"))
        }
    });
    let sleep = match (prevents_sleep, platform.sleep_inhibit_active) {
        (false, _) => HealthCheck::skipped(SLEEP, t.t("health.results.awake-off")),
        (true, true) => HealthCheck::ok(SLEEP, t.t("health.results.awake-now")),
        (true, false) => HealthCheck::skipped(SLEEP, t.t("health.results.awake-on")),
    };
    [
        Some(HealthCheck::ok("vault", vault)),
        autostart,
        Some(sleep),
    ]
    .into_iter()
    .flatten()
    .collect()
}

pub(super) fn config(
    system: &Map<String, Value>,
    user: &Map<String, Value>,
    options: &EngineOptions,
    started_with: Option<&HashMap<String, Value>>,
    t: &I18n,
) -> Vec<HealthCheck> {
    let confinement = if options.get_bool("rpc-allow-any-dir").unwrap_or(false) {
        HealthCheck::warn(
            "rpc-path-confinement",
            t.t("health.results.rpc-any-path"),
            Some(HealthFix::open_pref("rpc-allow-any-dir")),
        )
    } else {
        HealthCheck::ok(
            "rpc-path-confinement",
            t.t("health.results.rpc-folders-only"),
        )
    };
    vec![startup_drift(system, user, started_with, t), confinement]
}

fn startup_drift(
    system: &Map<String, Value>,
    user: &Map<String, Value>,
    started_with: Option<&HashMap<String, Value>>,
    t: &I18n,
) -> HealthCheck {
    const ID: &str = "startup-key-drift";
    let Some(started_with) = started_with else {
        return HealthCheck::skipped(ID, t.t("health.results.engine-waiting"));
    };
    let drifted: Vec<&String> = risuko_engine::config::keys::startup_only_keys()
        .iter()
        .filter(|key| {
            let current = system.get(*key).or_else(|| user.get(*key));
            current.unwrap_or(&Value::Null) != started_with.get(*key).unwrap_or(&Value::Null)
        })
        .collect();
    if drifted.is_empty() {
        return HealthCheck::ok(ID, t.t("health.results.settings-current"));
    }
    let count = drifted.len().to_string();
    let message = t.t_args("health.results.settings-changed", &[("count", &count)]);
    HealthCheck::warn(ID, message, Some(HealthFix::restart_engine()))
        .with_details(json!({ "keys": drifted }))
}
