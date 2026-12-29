use risuko_engine::engine::ed2k::kad::{KadHealthSnapshot, KadState};
use risuko_engine::engine::options::EngineOptions;
use serde_json::json;

use super::{HealthCheck, HealthFix};
use crate::i18n::I18n;

const ID: &str = "ed2k-kad";

fn restart() -> Option<HealthFix> {
    Some(HealthFix::restart_engine())
}

fn advanced() -> Option<HealthFix> {
    Some(HealthFix::open_pref("advanced"))
}

fn disabled(t: &I18n) -> HealthCheck {
    HealthCheck::skipped(ID, t.t("health.results.kad-off"))
}

pub(super) fn check(
    options: &EngineOptions,
    kad: Option<&KadHealthSnapshot>,
    t: &I18n,
) -> HealthCheck {
    let Ok(configured_port) = options.ed2k_kad_port_checked() else {
        let message = t.t("preferences.ed2k-kad-port-invalid");
        return HealthCheck::fail(ID, message, advanced());
    };
    let is_enabled = options.ed2k_enable_kad();
    let Some(kad) = kad else {
        if !is_enabled {
            return disabled(t);
        }
        return HealthCheck::warn(ID, t.t("health.results.kad-no-engine"), restart());
    };
    from_snapshot(kad, is_enabled, configured_port, t).with_details(json!({
        "enabled": kad.enabled,
        "bound": kad.bound,
        "state": kad.state,
        "port": kad.udp_port,
        "routingContacts": kad.routing_contacts,
        "cachedContacts": kad.cached_contacts,
        "lastBootstrapAtMs": kad.last_bootstrap_at_ms,
        "lastLookupAtMs": kad.last_lookup_at_ms,
        "lastLookupSuccess": kad.last_lookup_success,
        "lastError": kad.last_error,
    }))
}

fn from_snapshot(
    kad: &KadHealthSnapshot,
    is_enabled: bool,
    configured_port: u16,
    t: &I18n,
) -> HealthCheck {
    let port = kad.udp_port.to_string();
    let wanted = configured_port.to_string();
    let contacts = kad.routing_contacts.to_string();
    let error = kad.last_error.clone();
    let error = error.unwrap_or_else(|| t.t("health.log-levels.unknown"));
    let args = [
        ("port", port.as_str()),
        ("wanted", &wanted),
        ("count", &contacts),
        ("error", &error),
    ];
    let warn = |key: &str, fix| HealthCheck::warn(ID, t.t_args(key, &args), fix);

    if kad.bound && !is_enabled {
        return warn("health.results.kad-leaving", restart());
    }
    if kad.bound && configured_port != kad.udp_port {
        return warn("health.results.kad-moving", restart());
    }
    match kad.state {
        KadState::Disabled if !is_enabled => disabled(t),
        KadState::Disabled => warn("health.results.kad-not-running", restart()),
        KadState::Ready if !kad.bound => warn("health.results.kad-unbound", advanced()),
        KadState::Ready if kad.routing_contacts == 0 => {
            warn("health.results.kad-no-contacts", None)
        }
        KadState::Ready => HealthCheck::ok(ID, t.t_args("health.results.kad-ready", &args)),
        KadState::Bootstrapping => warn("health.results.kad-connecting", None),
        KadState::Searching => warn("health.results.kad-searching", None),
        KadState::Timeout => warn("health.results.kad-timeout", advanced()),
        KadState::Error if kad.bound => warn("health.results.kad-failed", advanced()),
        KadState::Error => {
            let message = t.t_args("health.results.kad-port-failed", &args);
            HealthCheck::fail(ID, message, advanced())
        }
        KadState::Stopped => warn("health.results.kad-stopped", restart()),
    }
}
