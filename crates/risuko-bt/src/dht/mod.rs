use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use rand::RngExt;
use risuko_http::ProxyAssociation;
use risuko_util::sync::Mutex;
use tokio::net::UdpSocket;
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::core::Id20;
use crate::external_ip::{ExternalAddresses, ExternalIp};
use node_id::{initial_node_id, node_id_valid, IdPlan};
use persist::{load_routing_state_file, RoutingState, SavedIds};
use server::InboundDhtState;
pub(crate) use table::{public_dht_endpoint, public_ip};
use table::{RoutingLiveness, RoutingTable};
use transport::{bind_direct_sockets, proxy_reader_loop, reader_loop, PendingMap};

mod krpc;
mod lookup;
mod node_id;
mod persist;
mod server;
mod table;
#[cfg(test)]
mod test_support;
#[cfg(test)]
mod tests;
mod transport;

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum DhtTarget {
    Addr(SocketAddr),
    Host(String, u16),
}

const K: usize = 8;
const MAX_ROUND_QUERIES: usize = 50;
const ROUTING_REFRESH_INTERVAL: Duration = Duration::from_secs(2 * 60);
const ROUTING_PERSIST_INTERVAL: Duration = Duration::from_secs(5 * 60);
const REFRESH_PINGS_PER_TICK: usize = 64;
const REFRESH_PINGS_IN_FLIGHT: usize = 16;
const CROSS_FAMILY_MIN_NODES: usize = K * 2;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DhtOptions {
    pub port: Option<u16>,
    pub routing_state_path: Option<PathBuf>,
}

#[derive(Default)]
struct SharedDhtState {
    dht: Option<Arc<Dht>>,
    proxy_requested: Option<bool>,
    options: DhtOptions,
}

static SHARED_DHT: std::sync::OnceLock<tokio::sync::Mutex<SharedDhtState>> =
    std::sync::OnceLock::new();

fn shared_dht_cell() -> &'static tokio::sync::Mutex<SharedDhtState> {
    SHARED_DHT.get_or_init(|| tokio::sync::Mutex::new(SharedDhtState::default()))
}

fn shared_dht_install_lock() -> &'static tokio::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
}

pub const DEFAULT_BOOTSTRAP: &[&str] = &[
    "router.bittorrent.com:6881",
    "router.utorrent.com:6881",
    "dht.transmissionbt.com:6881",
    "dht.libtorrent.org:25401",
    "router.bitcomet.com:6881",
];

fn target_is_v6(target: &DhtTarget) -> bool {
    matches!(target, DhtTarget::Addr(addr) if addr.is_ipv6())
}

pub struct Dht {
    sock: Option<Arc<UdpSocket>>,
    sock6: Option<Arc<UdpSocket>>,
    proxy_datagram: Option<Arc<ProxyAssociation>>,
    external: ExternalIp,
    pending: Arc<Mutex<PendingMap>>,
    routing: Arc<Mutex<RoutingTable>>,
    routing6: Arc<Mutex<RoutingTable>>,
    bootstrap_hosts: Mutex<Vec<DhtTarget>>,
    router_addrs: Mutex<HashSet<SocketAddr>>,
    port_pinged: Mutex<HashMap<SocketAddr, Instant>>,
    server: Arc<InboundDhtState>,
    reader_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    reader6_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    lookup_handles: Mutex<Vec<tokio::task::JoinHandle<()>>>,
    refresh_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    identity_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    routing_state_path: Option<PathBuf>,
    saved_ids: SavedIds,
    shutdown: AtomicBool,
    announce_v6: AtomicBool,
    v6_unreachable_since: Mutex<Option<Instant>>,
    regeneration_interval: Duration,
}

#[derive(Debug, Default)]
struct ExternalFollow {
    regenerated_v4: bool,
    regenerated_v6: bool,
    retry_after: Option<Duration>,
}

async fn follow_external_addresses(
    dht: Weak<Dht>,
    mut updates: watch::Receiver<ExternalAddresses>,
) {
    loop {
        let addresses = *updates.borrow_and_update();
        let retry_after = {
            let Some(dht) = dht.upgrade() else {
                return;
            };
            if dht.shutdown.load(Ordering::Acquire) {
                return;
            }
            let outcome = dht.follow_external(addresses, Instant::now());
            for (v6, regenerated) in [
                (false, outcome.regenerated_v4),
                (true, outcome.regenerated_v6 && dht.ipv6_usable()),
            ] {
                if !regenerated {
                    continue;
                }
                tracing::debug!(
                    v6,
                    "DHT node id regenerated for the elected external address"
                );
                let dht = dht.clone();
                tokio::spawn(async move { dht.bootstrap_for(dht.node_id(v6)).await });
            }
            outcome.retry_after
        };
        let changed = match retry_after {
            Some(wait) => tokio::time::timeout(wait, updates.changed())
                .await
                .unwrap_or(Ok(())),
            None => updates.changed().await,
        };
        if changed.is_err() {
            return;
        }
    }
}

pub struct DhtRouteSwap {
    previous: Option<Arc<Dht>>,
    previous_proxy_requested: Option<bool>,
    previous_options: DhtOptions,
    next: Option<Arc<Dht>>,
}

impl DhtRouteSwap {
    pub fn next(&self) -> Option<Arc<Dht>> {
        self.next.clone()
    }

    pub async fn commit(self) {
        let owns_current = {
            let guard = shared_dht_cell().lock().await;
            match (&guard.dht, &self.next) {
                (None, None) => true,
                (Some(current), Some(next)) => Arc::ptr_eq(current, next),
                _ => false,
            }
        };
        if owns_current {
            if let Some(previous) = self.previous {
                let kept = self
                    .next
                    .as_ref()
                    .is_some_and(|next| Arc::ptr_eq(next, &previous));
                if !kept {
                    previous.shutdown().await;
                }
            }
        } else {
            tracing::debug!("ignoring stale DHT route commit");
            if let Some(next) = self.next {
                next.shutdown().await;
            }
        }
    }

    pub async fn rollback(self) -> Option<Arc<Dht>> {
        let restored = {
            let mut guard = shared_dht_cell().lock().await;
            let owns_current = match (&guard.dht, &self.next) {
                (None, None) => true,
                (Some(current), Some(next)) => Arc::ptr_eq(current, next),
                _ => false,
            };
            if !owns_current {
                tracing::debug!("ignoring stale DHT route rollback");
                let current = guard.dht.clone();
                drop(guard);
                if let Some(next) = self.next {
                    next.shutdown().await;
                }
                return current;
            }
            let current = guard.dht.take();
            guard.dht = self.previous.clone();
            guard.proxy_requested = self.previous_proxy_requested;
            guard.options = self.previous_options.clone();
            (current, guard.dht.clone())
        };

        if let Some(current) = restored.0 {
            if self
                .previous
                .as_ref()
                .is_none_or(|previous| !Arc::ptr_eq(previous, &current))
            {
                current.shutdown().await;
            }
        }
        restored.1
    }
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
        self.stop_tasks();
    }
}

impl Dht {
    fn stop_tasks(&self) {
        self.abort_lookups();
        for slot in [
            &self.reader_handle,
            &self.reader6_handle,
            &self.refresh_handle,
            &self.identity_handle,
        ] {
            if let Some(handle) = slot.lock().take() {
                handle.abort();
            }
        }
    }

    fn abort_lookups(&self) {
        let handles = std::mem::take(&mut *self.lookup_handles.lock());
        for handle in handles {
            handle.abort();
        }
    }

    pub fn cancel_lookups(&self) {
        self.abort_lookups();
    }

    pub async fn shutdown(&self) {
        self.shutdown.store(true, Ordering::Release);
        self.stop_tasks();
        self.persist_routing_state().await;
    }

    pub async fn current_shared() -> Option<Arc<Dht>> {
        shared_dht_cell().lock().await.dht.clone()
    }

    #[cfg(test)]
    pub async fn shared() -> Option<Arc<Dht>> {
        if let Some(dht) = Self::current_shared().await {
            return Some(dht);
        }

        if shared_dht_cell().lock().await.proxy_requested == Some(true) {
            return None;
        }
        Self::shared_with_proxy(None, DhtOptions::default()).await
    }

    #[cfg(test)]
    pub async fn replace_shared_with_proxy(
        proxy: Option<risuko_http::ProxyConnector>,
    ) -> Option<Arc<Dht>> {
        let swap = Self::prepare_shared_with_proxy(proxy, DhtOptions::default())
            .await
            .ok()?;
        let next = swap.next();
        swap.commit().await;
        next
    }

    pub async fn prepare_shared_with_proxy(
        proxy: Option<risuko_http::ProxyConnector>,
        options: DhtOptions,
    ) -> Result<DhtRouteSwap, String> {
        let _install_guard = shared_dht_install_lock().lock().await;
        let requested_proxy = proxy.is_some();
        let (previous, previous_proxy_requested, previous_options) = {
            let mut guard = shared_dht_cell().lock().await;
            let snapshot = (
                guard.dht.clone(),
                guard.proxy_requested,
                guard.options.clone(),
            );
            guard.proxy_requested = Some(requested_proxy);
            snapshot
        };
        let keeps_route = !requested_proxy
            && previous_proxy_requested == Some(false)
            && previous_options == options
            && previous
                .as_ref()
                .is_some_and(|dht| !dht.shutdown.load(Ordering::Acquire));
        if keeps_route {
            return Ok(DhtRouteSwap {
                next: previous.clone(),
                previous,
                previous_proxy_requested,
                previous_options,
            });
        }
        let next = match Self::spawn_warm(proxy, options.clone(), previous.as_ref()).await {
            Ok(dht) => Some(dht),
            Err(error) => {
                let mut guard = shared_dht_cell().lock().await;
                guard.dht = previous.clone();
                guard.proxy_requested = previous_proxy_requested.or(Some(requested_proxy));
                return Err(error.to_string());
            }
        };
        {
            let mut guard = shared_dht_cell().lock().await;
            guard.dht = next.clone();
            guard.options = options;
        }

        if let Some(previous) = previous.as_ref() {
            previous.cancel_lookups();
        }

        Ok(DhtRouteSwap {
            previous,
            previous_proxy_requested,
            previous_options,
            next,
        })
    }

    async fn spawn_warm(
        proxy: Option<risuko_http::ProxyConnector>,
        options: DhtOptions,
        previous: Option<&Arc<Dht>>,
    ) -> std::io::Result<Arc<Dht>> {
        let preserved = previous
            .map(|dht| dht.routing_snapshot())
            .unwrap_or_default();
        let dht = Dht::spawn_with_options(proxy, options).await?;
        dht.add_bootstrap_nodes(preserved);
        #[cfg(not(test))]
        {
            let warm = dht.clone();
            tokio::spawn(async move { warm.bootstrap().await });
        }
        Ok(dht)
    }

    pub async fn shared_with_proxy(
        proxy: Option<risuko_http::ProxyConnector>,
        options: DhtOptions,
    ) -> Option<Arc<Dht>> {
        let _install_guard = shared_dht_install_lock().lock().await;
        let requested_proxy = proxy.is_some();
        let (previous, previous_proxy_requested) = {
            let guard = shared_dht_cell().lock().await;
            if guard.proxy_requested == Some(requested_proxy)
                && guard.options == options
                && guard
                    .dht
                    .as_ref()
                    .is_some_and(|dht| !dht.shutdown.load(Ordering::Acquire))
            {
                return guard.dht.clone();
            }
            if guard.proxy_requested == Some(true) && !requested_proxy && guard.dht.is_none() {
                return None;
            }
            let previous = guard.dht.clone();
            let previous_proxy_requested = guard.proxy_requested;
            (previous, previous_proxy_requested)
        };
        let next = match Self::spawn_warm(proxy, options.clone(), previous.as_ref()).await {
            Ok(dht) => Some(dht),
            Err(error) => {
                let mut guard = shared_dht_cell().lock().await;
                guard.dht = previous.clone();
                guard.proxy_requested = previous_proxy_requested.or(Some(requested_proxy));
                tracing::warn!(
                    proxied = requested_proxy,
                    "DHT runtime initialization failed: {error}"
                );
                None
            }
        };
        if next.is_some() {
            let mut guard = shared_dht_cell().lock().await;
            guard.proxy_requested = Some(requested_proxy);
            guard.options = options;
            guard.dht = next.clone();
        }

        if next.is_some() {
            if let Some(previous) = previous {
                previous.cancel_lookups();
                previous.shutdown().await;
            }
        }
        next
    }

    #[cfg(test)]
    pub async fn spawn() -> std::io::Result<Arc<Self>> {
        Self::spawn_with_options(None, DhtOptions::default()).await
    }

    #[cfg(test)]
    pub async fn spawn_with_routing_state(
        state_path: impl Into<PathBuf>,
    ) -> std::io::Result<Arc<Self>> {
        let options = DhtOptions {
            routing_state_path: Some(state_path.into()),
            ..Default::default()
        };
        Self::spawn_with_options(None, options).await
    }

    pub(crate) async fn spawn_with_options(
        proxy: Option<risuko_http::ProxyConnector>,
        options: DhtOptions,
    ) -> std::io::Result<Arc<Self>> {
        Self::spawn_with_external(
            proxy,
            options,
            ExternalIp::shared().clone(),
            node_id::MIN_REGENERATION_INTERVAL,
        )
        .await
    }

    async fn spawn_with_external(
        proxy: Option<risuko_http::ProxyConnector>,
        options: DhtOptions,
        external: ExternalIp,
        regeneration_interval: Duration,
    ) -> std::io::Result<Arc<Self>> {
        let DhtOptions {
            port,
            routing_state_path,
        } = options;
        let proxy_datagram = match proxy {
            Some(connector) => {
                let has_explicit_bypass = connector
                    .udp_no_proxy()
                    .is_some_and(|matcher| !matcher.is_empty());
                let result = if has_explicit_bypass {
                    connector.bind_udp_with_bypass().await
                } else {
                    connector.bind_udp().await
                };
                let datagram = result.map_err(|error| {
                    std::io::Error::new(std::io::ErrorKind::Unsupported, error.to_string())
                })?;
                Some(Arc::new(ProxyAssociation::new(
                    connector,
                    has_explicit_bypass,
                    datagram,
                )))
            }
            None => None,
        };

        let (sock, sock6) = if proxy_datagram.is_none() {
            let (sock, sock6) = bind_direct_sockets(port).await?;
            (Some(sock), sock6)
        } else {
            (None, None)
        };
        let pending: Arc<Mutex<PendingMap>> = Arc::new(Mutex::new(Default::default()));

        let mut loaded = RoutingState::default();
        if let Some(path) = routing_state_path.clone() {
            let log_path = path.clone();
            match tokio::task::spawn_blocking(move || load_routing_state_file(&path)).await {
                Ok(Ok(state)) => loaded = state,
                Ok(Err(error)) => {
                    tracing::warn!(path = %log_path.display(), "failed to load DHT routing state: {error}");
                }
                Err(error) => {
                    tracing::warn!(path = %log_path.display(), "DHT routing state load task failed: {error}");
                }
            }
        }
        let proxied = proxy_datagram.is_some();
        let elected = external.addresses();
        let fallback_id = random_id();
        let routing = Arc::new(Mutex::new(RoutingTable::new(initial_node_id(
            loaded.ids.v4,
            elected.v4.map(IpAddr::V4),
            proxied,
            fallback_id,
        ))));
        let routing6 = Arc::new(Mutex::new(RoutingTable::new(initial_node_id(
            loaded.ids.v6,
            elected.v6.map(IpAddr::V6),
            proxied,
            fallback_id,
        ))));
        for (id, addr) in loaded.contacts {
            let table = if addr.is_ipv6() { &routing6 } else { &routing };
            table
                .lock()
                .add_with_liveness(id, addr, RoutingLiveness::Questionable);
        }
        let server = Arc::new(InboundDhtState::with_routing6(
            routing.clone(),
            routing6.clone(),
        ));
        let this = Arc::new(Self {
            sock: sock.clone(),
            sock6: sock6.clone(),
            proxy_datagram: proxy_datagram.clone(),
            external: external.clone(),
            pending: pending.clone(),
            routing,
            routing6,
            bootstrap_hosts: Mutex::new(Vec::new()),
            router_addrs: Mutex::new(HashSet::new()),
            port_pinged: Mutex::new(HashMap::new()),
            server: server.clone(),
            reader_handle: Mutex::new(None),
            reader6_handle: Mutex::new(None),
            lookup_handles: Mutex::new(Vec::new()),
            refresh_handle: Mutex::new(None),
            identity_handle: Mutex::new(None),
            routing_state_path,
            saved_ids: loaded.ids,
            shutdown: AtomicBool::new(false),
            announce_v6: AtomicBool::new(false),
            v6_unreachable_since: Mutex::new(None),
            regeneration_interval,
        });

        let reader_sock = sock.clone();
        let pending_reader = pending.clone();
        let reader_handle = if let Some(datagram) = proxy_datagram.clone() {
            tokio::spawn(async move { proxy_reader_loop(datagram, pending_reader).await })
        } else {
            let server_reader = server.clone();
            let external = external.clone();
            tokio::spawn(async move {
                reader_loop(
                    reader_sock.expect("direct DHT socket"),
                    pending_reader,
                    server_reader,
                    external,
                )
                .await
            })
        };
        *this.reader_handle.lock() = Some(reader_handle);

        if proxy_datagram.is_none() {
            if let Some(s6) = sock6 {
                let pending6 = pending.clone();
                let server6 = server.clone();
                let external6 = external.clone();
                let reader6_handle =
                    tokio::spawn(
                        async move { reader_loop(s6, pending6, server6, external6).await },
                    );
                *this.reader6_handle.lock() = Some(reader6_handle);
            }
        }

        let weak = Arc::downgrade(&this);
        let refresh_handle = tokio::spawn(async move {
            let mut interval = tokio::time::interval(ROUTING_REFRESH_INTERVAL);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            interval.tick().await;
            let mut last_persist = tokio::time::Instant::now();
            loop {
                interval.tick().await;
                let Some(dht) = weak.upgrade() else {
                    return;
                };
                if dht.shutdown.load(Ordering::Acquire) {
                    return;
                }
                if last_persist.elapsed() >= ROUTING_PERSIST_INTERVAL {
                    last_persist = tokio::time::Instant::now();
                    dht.persist_routing_state().await;
                }
                if dht.proxy_datagram.is_some() {
                    continue;
                }
                let refresh_target = dht.next_refresh_target();
                let mut stale = dht.refresh_routing(REFRESH_PINGS_PER_TICK).into_iter();
                let mut pings: JoinSet<()> = JoinSet::new();
                loop {
                    while pings.len() < REFRESH_PINGS_IN_FLIGHT {
                        let Some((id, addr)) = stale.next() else {
                            break;
                        };
                        let dht = dht.clone();
                        pings.spawn(async move {
                            dht.ping_node(addr, Some(id)).await;
                        });
                    }
                    if pings.join_next().await.is_none() {
                        break;
                    }
                }
                if let Some(target) = refresh_target {
                    dht.bootstrap_for(target).await;
                }
            }
        });
        *this.refresh_handle.lock() = Some(refresh_handle);

        if !proxied {
            let identity_handle = tokio::spawn(follow_external_addresses(
                Arc::downgrade(&this),
                external.subscribe(),
            ));
            *this.identity_handle.lock() = Some(identity_handle);
        }

        tracing::debug!(
            "DHT started: id={}, bootstrap={} nodes, ipv6={}",
            this.node_id(false),
            DEFAULT_BOOTSTRAP.len(),
            this.sock6.is_some(),
        );
        Ok(this)
    }

    fn table(&self, v6: bool) -> &Mutex<RoutingTable> {
        if v6 {
            &self.routing6
        } else {
            &self.routing
        }
    }

    fn node_id(&self, v6: bool) -> Id20 {
        self.table(v6).lock().our_id
    }

    fn node_id_for(&self, target: &DhtTarget) -> Id20 {
        self.node_id(target_is_v6(target))
    }

    pub fn node_id_compliant(&self) -> Option<bool> {
        if self.proxy_datagram.is_some() {
            return None;
        }
        let elected = self.external.external_v4()?;
        Some(node_id_valid(&self.node_id(false), IpAddr::V4(elected)))
    }

    fn follow_external(&self, addresses: ExternalAddresses, now: Instant) -> ExternalFollow {
        let proxied = self.proxy_datagram.is_some();
        let mut outcome = ExternalFollow::default();
        for (v6, elected) in [
            (false, addresses.v4.map(IpAddr::V4)),
            (true, addresses.v6.map(IpAddr::V6)),
        ] {
            let plan = self.table(v6).lock().follow_external_address(
                elected,
                proxied,
                self.regeneration_interval,
                now,
            );
            match plan {
                IdPlan::Keep => {}
                IdPlan::Replace(_) if v6 => outcome.regenerated_v6 = true,
                IdPlan::Replace(_) => outcome.regenerated_v4 = true,
                IdPlan::Wait(wait) => {
                    outcome.retry_after = Some(outcome.retry_after.map_or(wait, |w| w.min(wait)));
                }
            }
        }
        outcome
    }

    #[cfg(test)]
    pub(crate) fn active_lookup_count(&self) -> usize {
        self.lookup_handles
            .lock()
            .iter()
            .filter(|handle| !handle.is_finished())
            .count()
    }

    #[cfg(test)]
    pub fn local_port(&self) -> Option<u16> {
        self.sock
            .as_ref()
            .and_then(|socket| socket.local_addr().ok())
            .map(|addr| addr.port())
    }

    pub fn local_port_for(&self, ipv6: bool) -> Option<u16> {
        let socket = if ipv6 {
            self.sock6.as_ref()
        } else {
            self.sock.as_ref()
        }?;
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

fn random_id() -> Id20 {
    let mut b = [0u8; 20];
    rand::rng().fill(&mut b[..]);
    Id20::from_slice(&b).expect("20 bytes")
}
