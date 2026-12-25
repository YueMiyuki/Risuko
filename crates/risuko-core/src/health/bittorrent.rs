use std::fmt::Display;

use risuko_engine::engine::options::EngineOptions;
use risuko_engine::engine::torrent::BtHealthSnapshot;
use serde_json::json;

use super::{trackers, EngineSnapshot, HealthCheck};

const DHT_BOOTSTRAP_SECS: u64 = 60;
const DHT_SPARSE_NODES: usize = 8;

pub(super) async fn checks(
    options: &EngineOptions,
    snapshot: &EngineSnapshot,
    is_slow: bool,
) -> Vec<HealthCheck> {
    let bt = snapshot.bt.as_ref();
    let mut checks = vec![
        HealthCheck::ok(
            "encryption-policy",
            format!("Encryption: {}", options.bt_encryption_policy()),
        ),
        port_forwarding(options.bt_enable_upnp(), bt),
        local_discovery(options.bt_enable_lsd(), bt),
    ];
    if let Some(bt) = bt {
        checks.push(session(bt));
        checks.push(dht(bt));
    }
    checks.push(tuning(options));
    checks.push(trackers::check(&snapshot.tracker_urls, options, is_slow).await);
    checks
}

fn port_forwarding(is_enabled: bool, bt: Option<&BtHealthSnapshot>) -> HealthCheck {
    const ID: &str = "upnp";
    if !is_enabled {
        return HealthCheck::skipped(ID, "UPnP / NAT-PMP port forwarding disabled");
    }
    let Some(bt) = bt else {
        return HealthCheck::skipped(ID, "Port forwarding starts with the first torrent");
    };
    if bt.upnp_mappings + bt.natpmp_mappings > 0 {
        let message = format!(
            "The router forwards the port (UPnP: {}, NAT-PMP or PCP: {})",
            bt.upnp_mappings, bt.natpmp_mappings
        );
        return HealthCheck::ok(ID, message).with_details(json!({
            "mappings": bt.upnp_mappings,
            "natpmpMappings": bt.natpmp_mappings,
            "listenPort": bt.listen_port,
        }));
    }
    if bt.upnp_attempts == 0 || bt.natpmp_attempts == 0 {
        return HealthCheck::skipped(ID, "Asking the router to forward the port…");
    }
    HealthCheck::warn(
        ID,
        "The router answers neither UPnP nor NAT-PMP, or has them turned off",
        None,
    )
}

fn local_discovery(is_enabled: bool, bt: Option<&BtHealthSnapshot>) -> HealthCheck {
    const ID: &str = "lsd";
    match (is_enabled, bt) {
        (false, _) => HealthCheck::skipped(ID, "Local Service Discovery disabled"),
        (true, None) => {
            HealthCheck::skipped(ID, "Local Service Discovery starts with the first torrent")
        }
        (true, Some(bt)) if bt.lsd_active => HealthCheck::ok(ID, "Local Service Discovery active"),
        (true, Some(_)) => HealthCheck::warn(
            ID,
            "Local Service Discovery could not start, multicast may be blocked",
            None,
        ),
    }
}

fn session(bt: &BtHealthSnapshot) -> HealthCheck {
    let message = format!(
        "Listening on port {}, torrents loaded: {}",
        bt.listen_port, bt.torrents
    );
    HealthCheck::ok("bt-session", message).with_details(json!({
        "listenPort": bt.listen_port,
        "torrents": bt.torrents,
    }))
}

fn dht(bt: &BtHealthSnapshot) -> HealthCheck {
    const ID: &str = "dht";
    let is_bootstrapping = risuko_engine::engine::engine_uptime()
        .is_none_or(|uptime| uptime.as_secs() < DHT_BOOTSTRAP_SECS);
    let nodes = bt.dht_nodes;
    let check = if !bt.dht_active {
        HealthCheck::skipped(ID, "DHT disabled")
    } else if nodes == 0 && is_bootstrapping {
        HealthCheck::skipped(ID, "DHT bootstrapping…")
    } else if nodes == 0 {
        let message = "DHT found no nodes, UDP may be blocked";
        HealthCheck::warn(ID, message, None)
    } else if nodes < DHT_SPARSE_NODES {
        let message = format!("DHT knows only a few nodes: {nodes}");
        HealthCheck::warn(ID, message, None)
    } else {
        HealthCheck::ok(ID, format!("DHT knows {nodes} nodes"))
    };
    check.with_details(json!({
        "active": bt.dht_active,
        "nodes": nodes,
        "nodeIdCompliant": bt.dht_node_id_compliant,
    }))
}

fn or_default(value: Option<impl Display>) -> String {
    value.map_or_else(|| "default".to_string(), |v| v.to_string())
}

fn tuning(options: &EngineOptions) -> HealthCheck {
    let max_peers = options.bt_max_peers_per_torrent();
    let max_outstanding = options.bt_max_outstanding_per_peer();
    let message = format!(
        "Peers per torrent: {}, open requests per peer: {}",
        or_default(max_peers),
        or_default(max_outstanding),
    );
    HealthCheck::ok("bt-tuning", message).with_details(json!({
        "maxPeersPerTorrent": max_peers,
        "maxOutstandingPerPeer": max_outstanding,
    }))
}
