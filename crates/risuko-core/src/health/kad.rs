use risuko_engine::engine::ed2k::kad::{KadHealthSnapshot, KadState};
use risuko_engine::engine::options::EngineOptions;
use serde_json::json;

use super::{HealthCheck, HealthFix};

const ID: &str = "ed2k-kad";

fn restart() -> Option<HealthFix> {
    Some(HealthFix::restart_engine())
}

fn advanced() -> Option<HealthFix> {
    Some(HealthFix::open_pref("advanced"))
}

fn disabled() -> HealthCheck {
    HealthCheck::skipped(ID, "Kad is off")
}

pub(super) fn check(options: &EngineOptions, kad: Option<&KadHealthSnapshot>) -> HealthCheck {
    let configured_port = match options.ed2k_kad_port_checked() {
        Ok(port) => port,
        Err(error) => {
            let message = format!("Kad configuration error: {error}");
            return HealthCheck::fail(ID, message, advanced());
        }
    };
    let is_enabled = options.ed2k_enable_kad();
    let Some(kad) = kad else {
        if !is_enabled {
            return disabled();
        }
        let message =
            format!("Kad is enabled on UDP {configured_port}, but the engine is not running");
        return HealthCheck::warn(ID, message, restart());
    };
    from_snapshot(kad, is_enabled, configured_port).with_details(json!({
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

fn from_snapshot(kad: &KadHealthSnapshot, is_enabled: bool, configured_port: u16) -> HealthCheck {
    let port = kad.udp_port;
    let contacts = kad.routing_contacts;
    let error = kad.last_error.as_deref().unwrap_or("unknown error");
    let warn = |message: String, fix| HealthCheck::warn(ID, message, fix);

    if kad.bound && !is_enabled {
        let message = format!("Kad remains bound on UDP {port} until the engine is restarted");
        return warn(message, restart());
    }
    if kad.bound && configured_port != port {
        let message = format!(
            "Kad is running on UDP {port}; configured UDP {configured_port} applies after restart"
        );
        return warn(message, restart());
    }
    match kad.state {
        KadState::Disabled if !is_enabled => disabled(),
        KadState::Disabled => warn(
            format!("Kad is enabled on UDP {configured_port}, but the service is not running"),
            restart(),
        ),
        KadState::Ready if !kad.bound => {
            warn(format!("Kad is not bound on UDP {port}"), advanced())
        }
        KadState::Ready if contacts == 0 => warn(
            format!("Kad is bound on UDP {port} but has not learned any routing contacts yet"),
            None,
        ),
        KadState::Ready => HealthCheck::ok(
            ID,
            format!("Kad ready on UDP {port} ({contacts} routing contacts)"),
        ),
        KadState::Bootstrapping => warn(
            format!("Kad is bootstrapping on UDP {port} ({contacts} routing contacts)"),
            None,
        ),
        KadState::Searching => warn(
            format!("Kad is searching on UDP {port} ({contacts} routing contacts)"),
            None,
        ),
        KadState::Timeout => warn(
            "Kad lookup timed out; eD2K server discovery remains available".into(),
            advanced(),
        ),
        KadState::Error if kad.bound => warn(
            format!(
                "Kad lookup failed on UDP {port}: {error}; eD2K server discovery remains available"
            ),
            advanced(),
        ),
        KadState::Error => HealthCheck::fail(
            ID,
            format!("Kad could not bind UDP {port}: {error}"),
            advanced(),
        ),
        KadState::Stopped => warn("Kad service is stopped".into(), restart()),
    }
}
