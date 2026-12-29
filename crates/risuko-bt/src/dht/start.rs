use std::collections::{HashMap, HashSet};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;
use std::time::Duration;

use rand::RngExt;
use risuko_util::sync::Mutex;
use tokio::task::JoinSet;

use super::node_id::{initial_node_id, MIN_REGENERATION_INTERVAL};
use super::persist::{load_routing_state_file, RoutingState};
use super::server::InboundDhtState;
use super::table::{RoutingLiveness, RoutingTable};
use super::transport::{proxy_reader_loop, reader_loop, Link, Pending};
use super::{Dht, DhtOptions, DEFAULT_BOOTSTRAP};
use crate::core::Id20;
use crate::external_ip::ExternalIp;

impl Dht {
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

    pub(super) async fn spawn_with_options(
        proxy: Option<risuko_http::ProxyConnector>,
        options: DhtOptions,
    ) -> std::io::Result<Arc<Self>> {
        Self::spawn_with_external(
            proxy,
            options,
            ExternalIp::shared().clone(),
            MIN_REGENERATION_INTERVAL,
        )
        .await
    }

    pub(super) async fn spawn_with_external(
        proxy: Option<risuko_http::ProxyConnector>,
        options: DhtOptions,
        external: ExternalIp,
        regeneration_interval: Duration,
    ) -> std::io::Result<Arc<Self>> {
        let link = Link::open(proxy, options.port).await?;
        let loaded = load_saved(options.routing_state_path.clone()).await;

        let proxied = link.is_proxied();
        let elected = external.addresses();
        let fallback_id = random_id();
        let table = |saved: Option<Id20>, elected: Option<IpAddr>| {
            let id = initial_node_id(saved, elected, proxied, fallback_id);
            Arc::new(Mutex::new(RoutingTable::new(id)))
        };
        let routing = table(loaded.ids.v4, elected.v4.map(IpAddr::V4));
        let routing6 = table(loaded.ids.v6, elected.v6.map(IpAddr::V6));
        for (id, addr) in loaded.contacts {
            let table = if addr.is_ipv6() { &routing6 } else { &routing };
            table
                .lock()
                .add_with_liveness(id, addr, RoutingLiveness::Questionable);
        }

        let dht = Arc::new(Self {
            link,
            external,
            pending: Pending::default(),
            server: Arc::new(InboundDhtState::with_routing6(routing, routing6)),
            bootstrap_hosts: Mutex::new(Vec::new()),
            router_addrs: Mutex::new(HashSet::new()),
            port_pinged: Mutex::new(HashMap::new()),
            tasks: Mutex::new(JoinSet::new()),
            lookups: Mutex::new(Vec::new()),
            routing_state_path: options.routing_state_path,
            saved_ids: loaded.ids,
            shutdown: AtomicBool::new(false),
            announce_v6: AtomicBool::new(false),
            v6_unreachable_since: Mutex::new(None),
            regeneration_interval,
        });
        dht.start_tasks();
        tracing::debug!(
            "DHT started: id={}, bootstrap={} nodes, ipv6={}",
            dht.node_id(false),
            DEFAULT_BOOTSTRAP.len(),
            dht.link.socket(true).is_some(),
        );
        Ok(dht)
    }

    fn start_tasks(self: &Arc<Self>) {
        let mut tasks = self.tasks.lock();
        match &self.link {
            Link::Direct { v4, v6 } => {
                for socket in std::iter::once(v4).chain(v6) {
                    tasks.spawn(reader_loop(
                        socket.clone(),
                        self.pending.clone(),
                        self.server.clone(),
                        self.external.clone(),
                    ));
                }
                tasks.spawn(super::maintenance::follow_external_addresses(
                    Arc::downgrade(self),
                    self.external.subscribe(),
                ));
            }
            Link::Proxied(association) => {
                tasks.spawn(proxy_reader_loop(association.clone(), self.pending.clone()));
            }
        }
        tasks.spawn(super::maintenance::keep_routes_fresh(Arc::downgrade(self)));
    }
}

async fn load_saved(path: Option<PathBuf>) -> RoutingState {
    let Some(path) = path else {
        return RoutingState::default();
    };
    let shown = path.display().to_string();
    let loaded = tokio::task::spawn_blocking(move || load_routing_state_file(&path))
        .await
        .map_err(std::io::Error::other)
        .and_then(|loaded| loaded);
    loaded.unwrap_or_else(|error| {
        tracing::warn!(path = %shown, "failed to load DHT routing state: {error}");
        RoutingState::default()
    })
}

fn random_id() -> Id20 {
    let mut id = [0u8; 20];
    rand::rng().fill(&mut id[..]);
    Id20(id)
}
