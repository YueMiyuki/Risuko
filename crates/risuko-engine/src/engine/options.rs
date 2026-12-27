use std::collections::HashMap;
use std::time::Duration;

use serde_json::{Map, Value};

use super::speed_limiter::parse_speed_limit;
use crate::config::defaults;

mod compose;

pub(crate) use compose::{build_p2p_proxy_connector, MEDIA_FORMAT_KEYS};

const MAX_LISTEN_PORT_CANDIDATES: usize = 256;
pub(crate) const TASK_P2P_PROXY_OVERRIDE_KEY: &str = "risuko-task-p2p-proxy-override";

#[derive(Debug, Clone)]
pub struct PbhRpcConfig {
    pub port: u16,
    pub secret: String,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum SeedGoal {
    Off,
    Forever,
    Limited { ratio: f64, minutes: u64 },
}

impl SeedGoal {
    pub fn global(enabled: bool, keep: bool, ratio: f64, minutes: u64) -> Self {
        if !enabled {
            return Self::Off;
        }
        if keep {
            return Self::Forever;
        }
        let ratio = if ratio.is_finite() && ratio > 0.0 {
            ratio
        } else if minutes == 0 {
            defaults::DEFAULT_SEED_RATIO
        } else {
            0.0
        };
        Self::Limited { ratio, minutes }
    }
}

pub fn parse_seed_ratio(value: &Value) -> Option<f64> {
    value
        .as_f64()
        .or_else(|| value.as_str()?.trim().parse().ok())
        .filter(|ratio| ratio.is_finite() && *ratio >= 0.0)
}

pub fn json_u64(value: &Value) -> Option<u64> {
    value
        .as_u64()
        .or_else(|| value.as_str()?.trim().parse().ok())
}

pub fn json_bool(value: &Value) -> Option<bool> {
    match value {
        Value::Bool(flag) => Some(*flag),
        Value::Number(n) => n
            .as_i64()
            .map(|v| v != 0)
            .or_else(|| n.as_u64().map(|v| v != 0)),
        Value::String(s) => match s.trim().to_ascii_lowercase().as_str() {
            "true" | "1" | "yes" | "on" => Some(true),
            "false" | "0" | "no" | "off" => Some(false),
            _ => None,
        },
        _ => None,
    }
}

#[derive(Debug, Clone)]
pub struct EngineOptions {
    pub global: Map<String, Value>,
}

impl EngineOptions {
    pub fn get_str(&self, key: &str) -> Option<&str> {
        self.global.get(key).and_then(Value::as_str)
    }

    fn get_u64(&self, key: &str) -> Option<u64> {
        self.global.get(key).and_then(json_u64)
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.global.get(key).and_then(json_bool)
    }

    pub fn set(&mut self, key: String, value: Value) {
        self.global.insert(key, value);
    }

    fn flag(&self, key: &str, default: bool) -> bool {
        self.get_bool(key).unwrap_or(default)
    }

    fn text(&self, key: &str) -> &str {
        self.get_str(key).unwrap_or("").trim()
    }

    fn speed(&self, key: &str) -> u64 {
        self.global.get(key).map_or(0, parse_speed_limit)
    }

    fn nonzero(&self, key: &str) -> Option<u64> {
        self.get_u64(key).filter(|&value| value != 0)
    }

    fn port(&self, key: &str, default: u16) -> u16 {
        self.nonzero(key)
            .and_then(|port| u16::try_from(port).ok())
            .unwrap_or(default)
    }

    // For ports where a wrong value has to be reported rather than replaced
    fn checked_port(&self, key: &str, default: u16) -> Result<u16, String> {
        let Some(value) = self.global.get(key) else {
            return Ok(default);
        };
        json_u64(value)
            .and_then(|port| u16::try_from(port).ok())
            .filter(|&port| port != 0)
            .ok_or_else(|| format!("invalid {key} value {value}: expected an integer in 1..=65535"))
    }

    fn count(&self, key: &str, default: u16, max: u64) -> usize {
        let value = self.get_u64(key).unwrap_or(u64::from(default));
        value.clamp(1, max) as usize
    }

    pub fn dir(&self) -> String {
        self.get_str("dir").unwrap_or(".").to_string()
    }

    pub fn max_concurrent_downloads(&self) -> usize {
        self.count(
            "max-concurrent-downloads",
            defaults::DEFAULT_CONCURRENT_DOWNLOADS,
            u64::from(u16::MAX),
        )
    }

    pub fn max_overall_download_limit(&self) -> u64 {
        self.speed("max-overall-download-limit")
    }

    fn max_overall_upload_limit(&self) -> u64 {
        self.speed("max-overall-upload-limit")
    }

    // Zero asks the system for any free port
    pub fn rpc_listen_port(&self) -> u16 {
        self.get_u64("rpc-listen-port")
            .and_then(|port| u16::try_from(port).ok())
            .unwrap_or(defaults::DEFAULT_RPC_PORT)
    }

    pub fn rpc_host(&self) -> String {
        self.get_str("rpc-host")
            .unwrap_or(defaults::DEFAULT_RPC_HOST)
            .to_string()
    }

    pub fn rpc_secret(&self) -> String {
        self.get_str("rpc-secret").unwrap_or("").to_string()
    }

    fn pbh_listen_port_checked(&self) -> Result<u16, String> {
        self.checked_port("pbh-listen-port", defaults::DEFAULT_PBH_LISTEN_PORT)
    }

    pub fn pbh_rpc_config(&self, rpc_port: u16) -> Result<Option<PbhRpcConfig>, String> {
        if !self.flag("pbh-enable", false) {
            return Ok(None);
        }
        let port = self.pbh_listen_port_checked()?;
        if port == rpc_port {
            return Err(format!(
                "pbh-listen-port ({port}) must differ from rpc-listen-port ({rpc_port})"
            ));
        }
        let secret = self.get_str("pbh-rpc-secret").unwrap_or("").to_string();
        if secret.is_empty() {
            return Err("pbh-rpc-secret must be non-empty when pbh-enable is true".to_string());
        }
        Ok(Some(PbhRpcConfig { port, secret }))
    }

    fn seed_ratio(&self) -> f64 {
        self.global
            .get("seed-ratio")
            .and_then(parse_seed_ratio)
            .unwrap_or(0.0)
    }

    fn seed_time(&self) -> u64 {
        self.get_u64("seed-time").unwrap_or(0)
    }

    fn keep_seeding(&self) -> bool {
        self.flag("keep-seeding", false)
    }

    pub fn seed_goal(&self) -> SeedGoal {
        SeedGoal::global(
            self.flag("enable-seeding", false),
            self.keep_seeding(),
            self.seed_ratio(),
            self.seed_time(),
        )
    }

    pub fn bt_max_outstanding_per_peer(&self) -> Option<usize> {
        self.nonzero("bt-max-outstanding-per-peer")
            .map(|v| v as usize)
    }

    pub fn bt_max_peers_per_torrent(&self) -> Option<usize> {
        self.nonzero("bt-max-peers-per-torrent").map(|v| v as usize)
    }

    pub fn bt_max_connections(&self) -> usize {
        self.get_u64("bt-max-connections")
            .unwrap_or(u64::from(defaults::DEFAULT_BT_CONNECTIONS))
            .clamp(20, 5000) as usize
    }

    pub fn bt_hash_fail_ban_strikes(&self) -> Option<u8> {
        let strikes = self.nonzero("bt-ban-corrupt-strikes").unwrap_or(3);
        self.flag("bt-ban-corrupt-peers", true)
            .then(|| u8::try_from(strikes).unwrap_or(u8::MAX))
    }

    pub fn effective_bt_upload_limit(&self) -> u64 {
        risuko_bt::limiter::tightest(
            self.speed("bt-upload-rate-limit"),
            self.max_overall_upload_limit(),
        )
    }

    pub fn bt_enable_upnp(&self) -> bool {
        self.flag("bt-enable-upnp", true)
    }

    pub fn bt_upnp_lease(&self) -> Option<Duration> {
        self.nonzero("bt-upnp-lease").map(Duration::from_secs)
    }

    pub fn bt_encryption_policy(&self) -> &'static str {
        match self.get_str("bt-encryption-policy").unwrap_or("prefer") {
            "plaintext" => "plaintext",
            "require" => "require",
            _ if self.flag("bt-force-encryption", false) => "require",
            _ => "prefer",
        }
    }

    pub fn bt_listen_ports(&self) -> Vec<u16> {
        let Some(raw) = self.port_list("listen-port") else {
            return Vec::new();
        };
        let mut ports = Vec::new();
        for part in raw.split(',') {
            let (low, high) = part.split_once('-').unwrap_or((part, part));
            let (Ok(low), Ok(high)) = (low.trim().parse::<u16>(), high.trim().parse::<u16>())
            else {
                continue;
            };
            for port in low.max(1)..=high {
                if ports.contains(&port) {
                    continue;
                }
                if ports.len() >= MAX_LISTEN_PORT_CANDIDATES {
                    tracing::warn!(
                        "listen-port {raw:?} has more than {MAX_LISTEN_PORT_CANDIDATES} ports; using the first {MAX_LISTEN_PORT_CANDIDATES}"
                    );
                    return ports;
                }
                ports.push(port);
            }
        }
        ports
    }

    pub fn dht_listen_port(&self) -> Option<u16> {
        self.port_list("dht-listen-port")?
            .split([',', '-'])
            .next()
            .and_then(|first| first.trim().parse::<u16>().ok())
            .filter(|&port| port != 0)
    }

    fn port_list(&self, key: &str) -> Option<String> {
        match self.global.get(key)? {
            Value::Number(n) => Some(n.to_string()),
            Value::String(s) => Some(s.clone()),
            _ => None,
        }
    }

    pub fn bt_listen_v6(&self) -> bool {
        self.flag("bt-listen-v6", false)
    }

    pub fn bt_enable_lsd(&self) -> bool {
        self.flag("bt-enable-lsd", true)
    }

    pub fn purge_record_on_start(&self) -> bool {
        self.flag("purge-record-on-start", false)
    }

    pub fn ed2k_servers(&self) -> Vec<String> {
        self.text("ed2k-server")
            .split(',')
            .map(str::trim)
            .filter(|server| !server.is_empty())
            .map(str::to_string)
            .collect()
    }

    pub fn ed2k_port(&self) -> u16 {
        self.port("ed2k-port", defaults::DEFAULT_ED2K_PORT)
    }

    pub fn ed2k_enable_kad(&self) -> bool {
        self.flag("ed2k-enable-kad", true)
    }

    pub fn ed2k_enable_upload(&self) -> bool {
        self.flag("ed2k-enable-upload", true)
    }

    pub fn ed2k_kad_port_checked(&self) -> Result<u16, String> {
        self.checked_port("ed2k-kad-port", defaults::DEFAULT_ED2K_KAD_PORT)
    }

    pub fn ed2k_kad_port(&self) -> u16 {
        self.ed2k_kad_port_checked()
            .unwrap_or(defaults::DEFAULT_ED2K_KAD_PORT)
    }

    pub fn slsk_enabled(&self) -> bool {
        self.flag("slsk-enable", false)
    }

    pub fn slsk_username(&self) -> String {
        self.text("slsk-username").to_string()
    }

    pub fn slsk_server(&self) -> String {
        match self.text("slsk-server") {
            "" => defaults::DEFAULT_SLSK_SERVER.to_string(),
            server => server.to_string(),
        }
    }

    pub fn slsk_port(&self) -> u16 {
        self.port("slsk-listen-port", defaults::DEFAULT_SLSK_PORT)
    }

    pub fn slsk_download_dir(&self) -> Option<String> {
        Some(self.text("slsk-download-dir"))
            .filter(|dir| !dir.is_empty())
            .map(str::to_string)
    }

    pub fn slsk_parent_folder(&self) -> bool {
        self.flag("slsk-file-in-parent-folder", false)
    }

    pub fn slsk_share_enabled(&self) -> bool {
        self.flag("slsk-share-enable", false)
    }

    pub fn slsk_share_dirs(&self) -> Vec<String> {
        let dirs: Vec<&str> = match self.global.get("slsk-share-dirs") {
            Some(Value::Array(items)) => items.iter().filter_map(Value::as_str).collect(),
            Some(Value::String(text)) => text.lines().collect(),
            _ => Vec::new(),
        };
        dirs.into_iter()
            .map(str::trim)
            .filter(|dir| !dir.is_empty())
            .map(str::to_string)
            .collect()
    }

    pub fn slsk_upload_slots(&self) -> usize {
        self.count("slsk-upload-slots", defaults::DEFAULT_SLSK_SLOTS, 64)
    }

    pub fn slsk_queue_per_user(&self) -> usize {
        let default = defaults::DEFAULT_SLSK_QUEUE_PER_USER;
        self.count("slsk-max-queued-per-user", default, 1000)
    }

    pub fn task_routing_rules(&self) -> Vec<super::routing::TaskRoutingRule> {
        self.global
            .get("task-routing-rules")
            .map(super::routing::parse_rules)
            .unwrap_or_default()
    }

    pub fn file_category_dirs(&self) -> HashMap<String, String> {
        let dirs = self
            .global
            .get("file-category-dirs")
            .and_then(Value::as_object);
        dirs.into_iter()
            .flatten()
            .filter_map(|(category, dir)| Some((category.clone(), dir.as_str()?.to_string())))
            .collect()
    }
}

#[cfg(test)]
#[path = "options/tests.rs"]
mod tests;
