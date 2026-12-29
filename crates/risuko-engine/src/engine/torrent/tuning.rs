use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value};

use super::bt;
use crate::engine::options::{build_p2p_proxy_connector, EngineOptions};

pub const DHT_ROUTING_STATE_FILENAME: &str = "dht-routing.state";

#[derive(Clone, Debug, Default)]
pub struct BtTuning {
    pub max_outstanding_per_peer: Option<usize>,
    pub max_peers_per_torrent: Option<usize>,
    pub hash_fail_ban_strikes: Option<u8>,
    pub max_connections: Option<usize>,
    pub download_limiter: Option<Arc<bt::limiter::RateLimiter>>,
    pub upload_limiter: Option<Arc<bt::limiter::RateLimiter>>,
    pub enable_upnp: Option<bool>,
    pub upnp_lease: Option<Duration>,
    pub encryption_policy: Option<String>,
    pub listen_ipv6: Option<bool>,
    pub enable_lsd: Option<bool>,
    pub listen_ports: Vec<u16>,
    pub dht_port: Option<u16>,
    pub dht_routing_state_path: Option<PathBuf>,
    pub p2p_proxy: Option<risuko_http::ProxyConnector>,
    pub finished_signal: Option<Arc<tokio::sync::Notify>>,
}

impl BtTuning {
    pub fn from_options(
        options: &EngineOptions,
        download_limiter: Arc<bt::limiter::RateLimiter>,
        upload_limiter: Arc<bt::limiter::RateLimiter>,
        p2p_proxy: Option<risuko_http::ProxyConnector>,
    ) -> Self {
        Self {
            max_outstanding_per_peer: options.bt_max_outstanding_per_peer(),
            max_peers_per_torrent: options.bt_max_peers_per_torrent(),
            hash_fail_ban_strikes: options.bt_hash_fail_ban_strikes(),
            max_connections: Some(options.bt_max_connections()),
            download_limiter: Some(download_limiter),
            upload_limiter: Some(upload_limiter),
            enable_upnp: Some(options.bt_enable_upnp()),
            upnp_lease: options.bt_upnp_lease(),
            encryption_policy: Some(options.bt_encryption_policy().to_string()),
            listen_ipv6: Some(options.bt_listen_v6()),
            enable_lsd: Some(options.bt_enable_lsd()),
            listen_ports: options.bt_listen_ports(),
            dht_port: options.dht_listen_port(),
            dht_routing_state_path: None,
            p2p_proxy,
            finished_signal: None,
        }
    }

    pub fn with_config_dir(mut self, config_dir: &Path) -> Self {
        self.dht_routing_state_path = Some(config_dir.join(DHT_ROUTING_STATE_FILENAME));
        self
    }

    pub fn dht_options(&self) -> bt::dht::DhtOptions {
        bt::dht::DhtOptions {
            port: self.dht_port,
            routing_state_path: self.dht_routing_state_path.clone(),
        }
    }

    pub fn session_options(&self, listen_port: u16) -> bt::SessionOptions {
        bt::SessionOptions {
            listen: Some(bt::ListenerOptions {
                listen_addr: Some((Ipv4Addr::UNSPECIFIED, listen_port).into()),
                enable_upnp_port_forwarding: self.enable_upnp.unwrap_or(true),
                upnp_lease: self.upnp_lease,
                listen_ipv6: self.listen_ipv6.unwrap_or(false),
            }),
            max_outstanding_requests_per_peer: self.max_outstanding_per_peer,
            max_peers_per_torrent: self.max_peers_per_torrent,
            max_connections: self.max_connections,
            hash_fail_ban_strikes: self.hash_fail_ban_strikes,
            download_limiter: self.download_limiter.clone(),
            upload_limiter: self.upload_limiter.clone(),
            disable_local_service_discovery: !self.enable_lsd.unwrap_or(true),
            lazy_discovery: true,
            encryption: encryption_policy_from_str(self.encryption_policy.as_deref()),
            p2p_proxy: self.p2p_proxy.clone(),
            dht: self.dht_options(),
            finished_signal: self.finished_signal.clone(),
            ..Default::default()
        }
    }
}

pub fn task_limit(options: &Map<String, Value>, key: &str) -> u64 {
    options
        .get(key)
        .map(crate::engine::speed_limiter::parse_speed_limit)
        .unwrap_or(0)
}

fn encryption_policy_from_str(s: Option<&str>) -> bt::EncryptionPolicy {
    match s {
        Some("plaintext") => bt::EncryptionPolicy::PlaintextOnly,
        Some("require") => bt::EncryptionPolicy::RequireEncryption,
        _ => bt::EncryptionPolicy::Prefer,
    }
}

pub(crate) fn p2p_proxy_from_options(
    options: &Map<String, Value>,
) -> Result<Option<risuko_http::ProxyConnector>, String> {
    let text = |key: &str| options.get(key).and_then(Value::as_str).unwrap_or("");
    let (tcp, udp) = (text("p2p-proxy"), text("p2p-udp-proxy"));
    if tcp.trim().is_empty() && udp.trim().is_empty() {
        return Ok(None);
    }
    let (tcp_bypass, udp_bypass) = (text("p2p-no-proxy"), text("p2p-udp-no-proxy"));
    build_p2p_proxy_connector(tcp, tcp_bypass, udp, udp_bypass).map(Some)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn tuning_from(key: &str, value: Value) -> BtTuning {
        let mut system = Map::new();
        system.insert(key.into(), value);
        BtTuning::from_options(
            &EngineOptions::from_config(&system, &Map::new()),
            Arc::new(bt::limiter::RateLimiter::unlimited()),
            Arc::new(bt::limiter::RateLimiter::unlimited()),
            None,
        )
    }

    #[test]
    fn the_session_gets_the_first_dht_port_and_the_state_file_in_the_config_dir() {
        for port in [json!(26701), json!("26701-26710")] {
            let tuning = tuning_from("dht-listen-port", port).with_config_dir(Path::new("cfg"));
            let expected = bt::dht::DhtOptions {
                port: Some(26701),
                routing_state_path: Some(Path::new("cfg").join(DHT_ROUTING_STATE_FILENAME)),
            };
            assert_eq!(tuning.session_options(0).dht, expected);
        }
    }

    #[test]
    fn only_the_known_encryption_policies_leave_the_preferred_one() {
        use bt::EncryptionPolicy::{PlaintextOnly, Prefer, RequireEncryption};
        for (name, policy) in [
            (Some("plaintext"), PlaintextOnly),
            (Some("prefer"), Prefer),
            (Some("require"), RequireEncryption),
            (Some("REQUIRE"), Prefer),
            (Some("garbage"), Prefer),
            (None, Prefer),
        ] {
            assert_eq!(encryption_policy_from_str(name), policy, "{name:?}");
        }
    }
}
