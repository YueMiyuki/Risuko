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
        return HealthCheck::skipped(ID, "UPnP / NAT-PMP enabled (BT session not started yet)");
    };
    if bt.upnp_mappings + bt.natpmp_mappings > 0 {
        let message = format!(
            "Port forwarding active — {} UPnP, {} NAT-PMP/PCP mapping(s) confirmed",
            bt.upnp_mappings, bt.natpmp_mappings
        );
        return HealthCheck::ok(ID, message).with_details(json!({
            "mappings": bt.upnp_mappings,
            "natpmpMappings": bt.natpmp_mappings,
            "listenPort": bt.listen_port,
        }));
    }
    if bt.upnp_attempts == 0 || bt.natpmp_attempts == 0 {
        return HealthCheck::skipped(ID, "UPnP / NAT-PMP negotiating with router…");
    }
    HealthCheck::warn(
        ID,
        "UPnP / NAT-PMP enabled but the router answered neither — it may not support them or has them disabled",
        None,
    )
}

fn local_discovery(is_enabled: bool, bt: Option<&BtHealthSnapshot>) -> HealthCheck {
    const ID: &str = "lsd";
    match (is_enabled, bt) {
        (false, _) => HealthCheck::skipped(ID, "Local Service Discovery disabled"),
        (true, None) => HealthCheck::skipped(ID, "LSD enabled (BT session not started yet)"),
        (true, Some(bt)) if bt.lsd_active => HealthCheck::ok(ID, "Local Service Discovery active"),
        (true, Some(_)) => HealthCheck::warn(
            ID,
            "LSD enabled but listener failed to start (no multicast?)",
            None,
        ),
    }
}

fn session(bt: &BtHealthSnapshot) -> HealthCheck {
    let message = format!(
        "BT listening on port {} — {} torrent(s) loaded",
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
        let message = "DHT enabled but no nodes in routing table (UDP blocked?)";
        HealthCheck::warn(ID, message, None)
    } else if nodes < DHT_SPARSE_NODES {
        let message = format!("DHT routing table sparse: {nodes} node(s)");
        HealthCheck::warn(ID, message, None)
    } else {
        HealthCheck::ok(ID, format!("DHT healthy — {nodes} nodes in routing table"))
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
        "Max peers/torrent: {}, max outstanding/peer: {}",
        or_default(max_peers),
        or_default(max_outstanding),
    );
    HealthCheck::ok("bt-tuning", message).with_details(json!({
        "maxPeersPerTorrent": max_peers,
        "maxOutstandingPerPeer": max_outstanding,
    }))
}
