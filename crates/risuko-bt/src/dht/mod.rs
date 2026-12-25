use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use risuko_util::sync::Mutex;
use tokio::task::{AbortHandle, JoinSet};

use crate::core::Id20;
use crate::external_ip::ExternalIp;
use address::valid_routing_addr;
pub(crate) use address::{public_dht_endpoint, public_ip};
use node_id::node_id_valid;
use persist::SavedIds;
use server::InboundDhtState;
use table::{RoutingLiveness, RoutingTable};
use transport::{Link, Pending};

mod address;
mod announce;
mod krpc;
mod limiter;
mod lookup;
mod maintenance;
mod node_id;
mod persist;
mod query;
mod server;
mod shared;
mod start;
mod store;
mod table;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
mod transport;

pub use shared::DhtRouteSwap;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum DhtTarget {
    Addr(SocketAddr),
    Host(String, u16),
}

impl DhtTarget {
    fn is_v6(&self) -> bool {
        matches!(self, Self::Addr(addr) if addr.is_ipv6())
    }
}

const K: usize = 8;
const MAX_ROUND_QUERIES: usize = 50;
const CROSS_FAMILY_MIN_NODES: usize = K * 2;

pub const DEFAULT_BOOTSTRAP: &[&str] = &[
    "router.bittorrent.com:6881",
    "router.utorrent.com:6881",
    "dht.transmissionbt.com:6881",
    "dht.libtorrent.org:25401",
    "router.bitcomet.com:6881",
];

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DhtOptions {
    pub port: Option<u16>,
    pub routing_state_path: Option<PathBuf>,
}

pub struct Dht {
    link: Link,
    external: ExternalIp,
    pending: Pending,
    server: Arc<InboundDhtState>,
    bootstrap_hosts: Mutex<Vec<DhtTarget>>,
    router_addrs: Mutex<HashSet<SocketAddr>>,
    port_pinged: Mutex<HashMap<SocketAddr, Instant>>,
    tasks: Mutex<JoinSet<()>>,
    lookups: Mutex<Vec<AbortHandle>>,
    routing_state_path: Option<PathBuf>,
    saved_ids: SavedIds,
    shutdown: AtomicBool,
    announce_v6: AtomicBool,
    v6_unreachable_since: Mutex<Option<Instant>>,
    regeneration_interval: Duration,
}

impl std::fmt::Debug for Dht {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Dht").finish_non_exhaustive()
    }
}

impl Drop for Dht {
    fn drop(&mut self) {
        if !self.shutdown.swap(true, Ordering::AcqRel) {
            self.persist_configured_routing_state();
        }
        self.cancel_lookups();
    }
}

impl Dht {
    pub fn cancel_lookups(&self) {
        for lookup in std::mem::take(&mut *self.lookups.lock()) {
            lookup.abort();
        }
    }

    pub async fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        self.cancel_lookups();
        self.tasks.lock().abort_all();
        self.persist_routing_state().await;
    }

    fn is_running(&self) -> bool {
        !self.shutdown.load(Ordering::Acquire)
    }

    fn table(&self, v6: bool) -> &Mutex<RoutingTable> {
        self.server.table(v6)
    }

    fn node_id(&self, v6: bool) -> Id20 {
        self.server.node_id(v6)
    }

    pub fn node_id_compliant(&self) -> Option<bool> {
        if self.link.is_proxied() {
            return None;
        }
        let elected = self.external.external_v4()?;
        Some(node_id_valid(&self.node_id(false), IpAddr::V4(elected)))
    }

    #[cfg(test)]
    pub(crate) fn active_lookup_count(&self) -> usize {
        self.lookups
            .lock()
            .iter()
            .filter(|lookup| !lookup.is_finished())
            .count()
    }

    #[cfg(test)]
    pub fn local_port(&self) -> Option<u16> {
        self.local_port_for(false)
    }

    pub fn local_port_for(&self, ipv6: bool) -> Option<u16> {
        let socket = self.link.socket(ipv6)?;
        socket.local_addr().ok().map(|addr| addr.port())
    }

    pub fn set_private(&self, info_hash: Id20, private: bool) {
        self.server.set_private(info_hash, private);
    }

    pub fn set_announce_v6(&self, enabled: bool) {
        self.announce_v6.store(enabled, Ordering::Release);
    }

    pub fn announce_v6(&self) -> bool {
        self.announce_v6.load(Ordering::Acquire)
    }

    pub fn routing_table_len(&self) -> usize {
        self.table(false).lock().live_len() + self.table(true).lock().live_len()
    }

    pub fn routing_snapshot(&self) -> Vec<(Id20, SocketAddr)> {
        let mut routes = self.table(false).lock().snapshot();
        routes.extend(self.table(true).lock().snapshot());
        routes
    }

    fn add_routing(&self, id: Id20, addr: SocketAddr) {
        if valid_routing_addr(addr) {
            self.table(addr.is_ipv6()).lock().add(id, addr);
        }
    }

    fn add_routing_questionable(&self, id: Id20, addr: SocketAddr) {
        if valid_routing_addr(addr) {
            self.table(addr.is_ipv6()).lock().add_with_liveness(
                id,
                addr,
                RoutingLiveness::Questionable,
            );
        }
    }

    fn record_failure(&self, addr: SocketAddr) {
        self.table(addr.is_ipv6()).lock().record_failure(addr);
    }

    fn closest_routing(&self, target: &Id20, n: usize) -> Vec<SocketAddr> {
        let mut nodes = self.table(false).lock().closest_nodes(target, n);
        if self.ipv6_usable() {
            nodes.extend(self.table(true).lock().closest_nodes(target, n));
        }
        nodes.sort_by_key(|(id, _)| id.distance(target));
        nodes.truncate(n);
        nodes.into_iter().map(|(_, addr)| addr).collect()
    }

    pub fn add_bootstrap_nodes<I>(&self, nodes: I)
    where
        I: IntoIterator<Item = (Id20, SocketAddr)>,
    {
        for (id, addr) in nodes {
            self.add_routing_questionable(id, addr);
        }
    }

    pub fn add_bootstrap_hosts<I>(&self, hosts: I)
    where
        I: IntoIterator<Item = (String, u16)>,
    {
        let mut targets = self.bootstrap_hosts.lock();
        for (host, port) in hosts {
            if host.is_empty() || port == 0 {
                continue;
            }
            let target = DhtTarget::Host(host, port);
            if !targets.contains(&target) {
                targets.push(target);
            }
        }
        targets.truncate(MAX_ROUND_QUERIES);
    }
}
