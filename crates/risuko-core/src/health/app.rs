use std::collections::HashMap;

use risuko_engine::engine::options::{json_bool, EngineOptions};
use risuko_engine::engine::rpc::{is_loopback_host, ALLOW_ORIGIN_ALL_KEY};
use serde_json::{json, Map, Value};

use super::{HealthCheck, HealthFix, HealthPlatformContext};

const APP_VERSION: &str = env!("CARGO_PKG_VERSION");

pub(super) fn general(
    options: &EngineOptions,
    live: Option<&HashMap<String, Value>>,
    is_running: bool,
    locale: &str,
) -> Vec<HealthCheck> {
    let (host, port) = (options.rpc_host(), options.rpc_listen_port());
    vec![
        engine_running(is_running),
        HealthCheck::ok("app-version", format!("Risuko {APP_VERSION}"))
            .with_details(json!({ "version": APP_VERSION })),
        HealthCheck::ok("rpc-endpoint", format!("RPC listens on {host}:{port}"))
            .with_details(json!({ "host": host, "port": port })),
        rpc_secret(options, live, locale),
    ]
}

fn engine_running(is_running: bool) -> HealthCheck {
    const ID: &str = "engine-running";
    if !is_running {
        let fix = Some(HealthFix::restart_engine());
        return HealthCheck::fail(ID, "Engine is not running", fix);
    }
    let uptime = risuko_engine::engine::engine_uptime().unwrap_or_default();
    HealthCheck::ok(ID, "Engine is running")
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
    locale: &str,
) -> HealthCheck {
    const ID: &str = "rpc-secret";
    let has_no_secret = options.rpc_secret().is_empty();
    if has_no_secret && !is_loopback_host(&options.rpc_host()) {
        return HealthCheck::warn(
            ID,
            "RPC is open to the network without a secret",
            Some(HealthFix::open_pref("advanced")),
        );
    }
    let is_open_to_websites = (has_no_secret
        && options.get_bool(ALLOW_ORIGIN_ALL_KEY).unwrap_or(false))
        || live.is_some_and(started_open_to_websites);
    if is_open_to_websites {
        let warning = crate::i18n::I18n::new(locale).t("preferences.rpc-allow-origin-all-warning");
        let fix = Some(HealthFix::open_pref(ALLOW_ORIGIN_ALL_KEY));
        return HealthCheck::warn(ID, warning, fix);
    }
    HealthCheck::ok(
        ID,
        "RPC is protected by a secret or open to this computer only",
    )
}

pub(super) fn system(platform: &HealthPlatformContext, prevents_sleep: bool) -> Vec<HealthCheck> {
    let vault = if platform.vault_enabled {
        "Secrets are in the system keychain"
    } else {
        "No system keychain, secrets are in a file"
    };
    let autostart = platform.autostart_enabled.map(|is_enabled| {
        if is_enabled {
            HealthCheck::ok("autostart", "Opens at login")
        } else {
            HealthCheck::skipped("autostart", "Does not open at login")
        }
    });
    let sleep = match (prevents_sleep, platform.sleep_inhibit_active) {
        (false, _) => HealthCheck::skipped(
            "sleep-inhibit",
            "Keeping the computer awake is off in settings",
        ),
        (true, true) => HealthCheck::ok("sleep-inhibit", "Keeping the computer awake"),
        (true, false) => {
            HealthCheck::skipped("sleep-inhibit", "Keeps the computer awake during downloads")
        }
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
) -> Vec<HealthCheck> {
    let confinement = if options.get_bool("rpc-allow-any-dir").unwrap_or(false) {
        HealthCheck::warn(
            "rpc-path-confinement",
            "RPC clients can write to any local path",
            Some(HealthFix::open_pref("rpc-allow-any-dir")),
        )
    } else {
        HealthCheck::ok(
            "rpc-path-confinement",
            "RPC clients can only save in the download folders",
        )
    };
    vec![startup_drift(system, user, started_with), confinement]
}

fn startup_drift(
    system: &Map<String, Value>,
    user: &Map<String, Value>,
    started_with: Option<&HashMap<String, Value>>,
) -> HealthCheck {
    const ID: &str = "startup-key-drift";
    let Some(started_with) = started_with else {
        return HealthCheck::skipped(ID, "Engine has not started yet");
    };
    let drifted: Vec<&String> = risuko_engine::config::keys::startup_only_keys()
        .iter()
        .filter(|key| {
            let current = system.get(*key).or_else(|| user.get(*key));
            current.unwrap_or(&Value::Null) != started_with.get(*key).unwrap_or(&Value::Null)
        })
        .collect();
    if drifted.is_empty() {
        return HealthCheck::ok(ID, "The running engine uses the current settings");
    }
    let message = format!(
        "{} startup-only key(s) changed since the engine started — restart to apply",
        drifted.len()
    );
    HealthCheck::warn(ID, message, Some(HealthFix::restart_engine()))
        .with_details(json!({ "keys": drifted }))
}
