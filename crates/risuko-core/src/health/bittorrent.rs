use std::fmt::Display;

use risuko_engine::engine::options::EngineOptions;
use risuko_engine::engine::torrent::BtHealthSnapshot;
use serde_json::json;

use super::{setting_line, trackers, EngineSnapshot, HealthCheck};
use crate::i18n::I18n;

const DHT_BOOTSTRAP_SECS: u64 = 60;
const DHT_SPARSE_NODES: usize = 8;

pub(super) async fn checks(
    options: &EngineOptions,
    snapshot: &EngineSnapshot,
    is_slow: bool,
    t: &I18n,
) -> Vec<HealthCheck> {
    let bt = snapshot.bt.as_ref();
    let encryption = setting_line("bt-encryption-policy", options.bt_encryption_policy(), t);
    let mut checks = vec![
        HealthCheck::ok("encryption-policy", encryption),
        port_forwarding(options.bt_enable_upnp(), bt, t),
        local_discovery(options.bt_enable_lsd(), bt, t),
    ];
    if let Some(bt) = bt {
        checks.push(session(bt, t));
        checks.push(dht(bt, t));
    }
    checks.push(tuning(options, t));
    checks.push(trackers::check(&snapshot.tracker_urls, options, is_slow, t).await);
    checks
}

fn port_forwarding(is_enabled: bool, bt: Option<&BtHealthSnapshot>, t: &I18n) -> HealthCheck {
    const ID: &str = "upnp";
    if !is_enabled {
        return HealthCheck::skipped(ID, t.t("health.results.port-forwarding-off"));
    }
    let Some(bt) = bt else {
        return HealthCheck::skipped(ID, t.t("health.results.port-forwarding-later"));
    };
    if bt.upnp_mappings + bt.natpmp_mappings > 0 {
        let message = t.t_args(
            "health.results.port-forwarding-on",
            &[
                ("upnp", &bt.upnp_mappings.to_string()),
                ("natpmp", &bt.natpmp_mappings.to_string()),
            ],
        );
        return HealthCheck::ok(ID, message).with_details(json!({
            "mappings": bt.upnp_mappings,
            "natpmpMappings": bt.natpmp_mappings,
            "listenPort": bt.listen_port,
        }));
    }
    if bt.upnp_attempts == 0 || bt.natpmp_attempts == 0 {
        return HealthCheck::skipped(ID, t.t("health.results.port-forwarding-asking"));
    }
    HealthCheck::warn(ID, t.t("health.results.port-forwarding-refused"), None)
}

fn local_discovery(is_enabled: bool, bt: Option<&BtHealthSnapshot>, t: &I18n) -> HealthCheck {
    const ID: &str = "lsd";
    match (is_enabled, bt) {
        (false, _) => HealthCheck::skipped(ID, t.t("health.results.lsd-off")),
        (true, None) => HealthCheck::skipped(ID, t.t("health.results.lsd-later")),
        (true, Some(bt)) if bt.lsd_active => HealthCheck::ok(ID, t.t("health.results.lsd-on")),
        (true, Some(_)) => HealthCheck::warn(ID, t.t("health.results.lsd-failed"), None),
    }
}

fn session(bt: &BtHealthSnapshot, t: &I18n) -> HealthCheck {
    let message = t.t_args(
        "health.results.bt-session",
        &[
            ("port", &bt.listen_port.to_string()),
            ("count", &bt.torrents.to_string()),
        ],
    );
    HealthCheck::ok("bt-session", message).with_details(json!({
        "listenPort": bt.listen_port,
        "torrents": bt.torrents,
    }))
}

fn dht(bt: &BtHealthSnapshot, t: &I18n) -> HealthCheck {
    const ID: &str = "dht";
    let is_bootstrapping = risuko_engine::engine::engine_uptime()
        .is_none_or(|uptime| uptime.as_secs() < DHT_BOOTSTRAP_SECS);
    let nodes = bt.dht_nodes;
    let count = nodes.to_string();
    let count = [("count", count.as_str())];
    let check = if !bt.dht_active {
        HealthCheck::skipped(ID, t.t("health.results.dht-off"))
    } else if nodes == 0 && is_bootstrapping {
        HealthCheck::skipped(ID, t.t("health.results.dht-starting"))
    } else if nodes == 0 {
        HealthCheck::warn(ID, t.t("health.results.dht-none"), None)
    } else if nodes < DHT_SPARSE_NODES {
        HealthCheck::warn(ID, t.t_args("health.results.dht-few", &count), None)
    } else {
        HealthCheck::ok(ID, t.t_args("health.results.dht-ready", &count))
    };
    check.with_details(json!({
        "active": bt.dht_active,
        "nodes": nodes,
        "nodeIdCompliant": bt.dht_node_id_compliant,
    }))
}

fn or_default(value: Option<impl Display>, t: &I18n) -> String {
    value.map_or_else(|| t.t("health.results.default-value"), |v| v.to_string())
}

fn tuning(options: &EngineOptions, t: &I18n) -> HealthCheck {
    let max_peers = options.bt_max_peers_per_torrent();
    let max_outstanding = options.bt_max_outstanding_per_peer();
    let message = t.t_args(
        "health.results.bt-limits",
        &[
            ("peers", &or_default(max_peers, t)),
            ("requests", &or_default(max_outstanding, t)),
        ],
    );
    HealthCheck::ok("bt-tuning", message).with_details(json!({
        "maxPeersPerTorrent": max_peers,
        "maxOutstandingPerPeer": max_outstanding,
    }))
}
