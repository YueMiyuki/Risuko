mod answer;
mod bootstrap;
mod lookup;
mod obfuscation;
mod routing;
mod rpc;
mod service;
mod shortlist;
mod state;
mod wire;

use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use thiserror::Error;

pub use lookup::{KadLookup, KadSource};
pub(crate) use routing::is_public_ipv4;
pub use routing::KadId;
pub use service::KadService;
pub use wire::WireError;

const KAD_VERSION: u8 = 0x08;

#[derive(Debug, Error)]
pub enum KadError {
    #[error("Kad UDP bind failed: {0}")]
    Bind(#[source] std::io::Error),
    #[error("Kad UDP I/O failed: {0}")]
    Io(#[source] std::io::Error),
    #[error("Kad wire error: {0}")]
    Wire(#[from] WireError),
    #[error("Kad state error: {0}")]
    State(#[source] std::io::Error),
    #[error("Kad lookup cancelled")]
    Cancelled,
}

impl KadError {
    fn timed_out(what: &'static str) -> Self {
        Self::Io(std::io::Error::new(std::io::ErrorKind::TimedOut, what))
    }
}

// how long one request and a whole lookup may take
#[derive(Debug, Clone, Copy)]
struct Timing {
    request_timeout: Duration,
    deadline: Duration,
    retries: usize,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            request_timeout: Duration::from_secs(3),
            deadline: Duration::from_secs(45),
            retries: 1,
        }
    }
}

#[derive(Debug, Clone)]
pub struct KadConfig {
    config_dir: PathBuf,
    bind_addr: Ipv4Addr,
    udp_port: u16,
    tcp_port: u16,
    proxy: Option<risuko_http::ProxyConnector>,
    timing: Timing,
    // the bundled seeds unless a test names its own
    seeds: Option<Vec<SocketAddrV4>>,
    #[cfg(test)]
    allow_private_contacts: bool,
}

impl KadConfig {
    pub fn new(config_dir: impl Into<PathBuf>, udp_port: u16, tcp_port: u16) -> Self {
        Self {
            config_dir: config_dir.into(),
            bind_addr: Ipv4Addr::UNSPECIFIED,
            udp_port,
            tcp_port,
            proxy: None,
            timing: Timing::default(),
            seeds: None,
            #[cfg(test)]
            allow_private_contacts: false,
        }
    }

    pub fn with_proxy(mut self, proxy: Option<risuko_http::ProxyConnector>) -> Self {
        self.proxy = proxy;
        self
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum KadState {
    Disabled,
    Bootstrapping,
    Searching,
    Ready,
    Timeout,
    Error,
    Stopped,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KadHealthSnapshot {
    pub enabled: bool,
    #[serde(default)]
    pub bound: bool,
    pub state: KadState,
    pub udp_port: u16,
    pub node_id: String,
    pub routing_contacts: usize,
    pub cached_contacts: usize,
    pub last_bootstrap_at_ms: Option<u64>,
    pub last_lookup_at_ms: Option<u64>,
    pub last_lookup_success: Option<bool>,
    pub last_error: Option<String>,
}

impl KadHealthSnapshot {
    pub fn disabled(port: u16) -> Self {
        Self {
            enabled: false,
            bound: false,
            state: KadState::Disabled,
            udp_port: port,
            node_id: String::new(),
            routing_contacts: 0,
            cached_contacts: 0,
            last_bootstrap_at_ms: None,
            last_lookup_at_ms: None,
            last_lookup_success: None,
            last_error: None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KadLookupStatus {
    pub state: KadState,
    pub queried_nodes: usize,
    pub discovered_sources: usize,
    pub contacts: usize,
    pub error: Option<String>,
}

impl Default for KadLookupStatus {
    fn default() -> Self {
        Self {
            state: KadState::Bootstrapping,
            queried_nodes: 0,
            discovered_sources: 0,
            contacts: 0,
            error: None,
        }
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_millis() as u64)
}

#[cfg(test)]
mod tests;
