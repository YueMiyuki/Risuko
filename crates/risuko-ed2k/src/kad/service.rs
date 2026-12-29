use std::collections::HashSet;
use std::net::SocketAddrV4;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use risuko_util::sync::Mutex;
use tokio::sync::Notify;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use super::answer::Me;
use super::bootstrap::bundled_seeds;
use super::obfuscation::Crypt;
use super::routing::{self, Contact, InsertResult, NodeId, RoutingTable};
use super::rpc::{Answers, Expect, Rpc, Socket};
use super::state;
use super::wire::*;
use super::{now_ms, KadConfig, KadError, KadHealthSnapshot, KadState, KAD_VERSION};

mod publish;

const MAX_LIVENESS_PROBES: usize = routing::ALPHA;
const CHECKPOINT_DEBOUNCE: Duration = Duration::from_secs(2);
const WARM_ROUTING_WINDOW_MS: u64 = 10 * 60 * 1000;

// the routing table and the file it is saved to
struct Table {
    config_dir: PathBuf,
    node_id: NodeId,
    routing: Arc<Mutex<RoutingTable>>,
    changed: Notify,
}

impl Table {
    async fn save(&self) {
        let contacts = self.routing.lock().contacts();
        let (dir, node_id) = (self.config_dir.clone(), self.node_id);
        match tokio::task::spawn_blocking(move || state::save(&dir, node_id, &contacts)).await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => tracing::warn!("[ed2k-kad] failed to persist state: {error}"),
            Err(error) => tracing::warn!("[ed2k-kad] state checkpoint task failed: {error}"),
        }
    }

    // saves a while after the last change of a burst
    async fn checkpoint(self: Arc<Self>, shutdown: CancellationToken) {
        loop {
            let burst_end = async {
                self.changed.notified().await;
                while tokio::time::timeout(CHECKPOINT_DEBOUNCE, self.changed.notified())
                    .await
                    .is_ok()
                {}
            };
            tokio::select! {
                _ = shutdown.cancelled() => return,
                _ = burst_end => {}
            }
            // not dropped on shutdown, or its write could land after the final one
            self.save().await;
        }
    }
}

pub struct KadService {
    pub(super) rpc: Arc<Rpc>,
    table: Arc<Table>,
    pub(super) tcp_port: u16,
    udp_port: u16,
    proxied: bool,
    health: Mutex<KadHealthSnapshot>,
    published_at_ms: AtomicU64,
    pub(super) seeds: Vec<SocketAddrV4>,
    pub(super) seed_cursor: AtomicUsize,
    probing: Mutex<HashSet<NodeId>>,
    pub(super) tasks: TaskTracker,
    #[cfg(test)]
    allow_private_contacts: bool,
}

impl Drop for KadService {
    fn drop(&mut self) {
        self.rpc.shutdown.cancel();
    }
}

impl KadService {
    pub async fn bind(config: KadConfig) -> Result<Arc<Self>, KadError> {
        if config.udp_port == 0 {
            return Err(KadError::Bind(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "Kad UDP port must be in 1..=65535",
            )));
        }
        let loaded = load_identity(config.config_dir.clone())
            .await
            .map_err(KadError::State)?;
        let proxied = config.proxy.is_some();
        let bind_addr = SocketAddrV4::new(config.bind_addr, config.udp_port);
        let socket = Socket::bind(config.proxy, bind_addr)
            .await
            .map_err(KadError::Bind)?;
        let udp_port = match socket.bound_port() {
            Some(port) => port.map_err(KadError::Bind)?,
            None => config.udp_port,
        };
        let node_id = loaded.node_id;
        let crypt = Crypt::new(id_to_wire(&node_id.0));
        let mut routing = RoutingTable::new(node_id);
        for contact in loaded.contacts {
            crypt.learn(contact.addr, id_to_wire(&contact.id.0), contact.version);
            let _ = routing.insert(contact);
        }
        let cached_contacts = routing.len();
        let health = KadHealthSnapshot {
            bound: true,
            state: KadState::Bootstrapping,
            enabled: true,
            node_id: node_id.to_string(),
            routing_contacts: cached_contacts,
            cached_contacts,
            ..KadHealthSnapshot::disabled(udp_port)
        };
        let rpc = Rpc::new(Arc::new(socket), crypt, config.timing);
        let table = Arc::new(Table {
            config_dir: config.config_dir,
            node_id,
            routing: Arc::new(Mutex::new(routing)),
            changed: Notify::new(),
        });
        #[cfg(test)]
        let allow_private = config.allow_private_contacts;
        #[cfg(not(test))]
        let allow_private = false;
        let answers = Answers {
            me: Me {
                node_id: node_id.0,
                tcp_port: config.tcp_port,
                udp_port: if proxied { 0 } else { udp_port },
                version: KAD_VERSION,
            },
            routing: Arc::downgrade(&table.routing),
            allow_private,
        };
        let tasks = TaskTracker::new();
        tasks.spawn(rpc.clone().dispatch(answers));
        tasks.spawn(table.clone().checkpoint(rpc.shutdown.clone()));
        Ok(Arc::new(Self {
            rpc,
            table,
            tcp_port: config.tcp_port,
            udp_port,
            proxied,
            health: Mutex::new(health),
            published_at_ms: AtomicU64::new(0),
            seeds: config.seeds.unwrap_or_else(bundled_seeds),
            seed_cursor: AtomicUsize::new(0),
            probing: Mutex::new(HashSet::new()),
            tasks,
            #[cfg(test)]
            allow_private_contacts: allow_private,
        }))
    }

    pub async fn shutdown(&self) {
        self.rpc.shutdown.cancel();
        self.tasks.close();
        self.tasks.wait().await;
        self.rpc.close();
        self.table.save().await;
        self.update_health(|health| {
            health.state = KadState::Stopped;
            health.bound = false;
        });
    }

    pub(super) fn node_id(&self) -> NodeId {
        self.table.node_id
    }

    pub fn udp_port(&self) -> u16 {
        self.udp_port
    }

    pub fn advertised_udp_port(&self) -> Option<u16> {
        (!self.proxied).then_some(self.udp_port)
    }

    pub async fn health_snapshot(&self) -> KadHealthSnapshot {
        self.health.lock().clone()
    }

    pub(super) fn contact_count(&self) -> usize {
        self.table.routing.lock().len()
    }

    pub(super) fn cached_targets(&self, limit: usize) -> Vec<SocketAddrV4> {
        let contacts = self.table.routing.lock().contacts();
        contacts
            .into_iter()
            .map(|contact| contact.addr)
            .filter(|addr| addr.port() != 0)
            .take(limit)
            .collect()
    }

    pub(super) fn closest_known(
        &self,
        target: NodeId,
        limit: usize,
    ) -> Result<Vec<Contact>, KadError> {
        let contacts = self
            .table
            .routing
            .lock()
            .closest_with_replacements(target, limit);
        if contacts.is_empty() {
            return Err(KadError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "Kad routing table is empty",
            )));
        }
        Ok(contacts)
    }

    pub(super) fn mark_failed(&self, id: NodeId) {
        self.table.routing.lock().mark_failed(id);
    }

    // takes the contacts of a routing reply into the table and returns the valid ones
    pub(super) fn learn_referrals(
        self: &Arc<Self>,
        reply: &KadPacket,
        max_contacts: usize,
    ) -> Vec<Contact> {
        let Ok((_, contacts)) = parse_routing_response(&reply.payload, max_contacts) else {
            return Vec::new();
        };
        contacts
            .into_iter()
            .filter_map(|wire| {
                let contact = wire.to_contact();
                self.insert_contact(wire, false).then_some(contact)
            })
            .collect()
    }

    fn is_valid(&self, contact: &Contact) -> bool {
        #[cfg(test)]
        if self.allow_private_contacts {
            return contact.is_valid_for_routing_allow_private(self.node_id());
        }
        contact.is_valid_for_routing(self.node_id())
    }

    // `direct` when the node answered us itself; false for a contact that may not be used
    pub(super) fn insert_contact(self: &Arc<Self>, wire: KadWireContact, direct: bool) -> bool {
        let contact = wire.to_contact();
        if !self.is_valid(&contact) {
            return false;
        }
        self.rpc
            .crypt
            .learn(contact.addr, id_to_wire(&wire.id), wire.version);
        let (inserted, oldest) = {
            let mut routing = self.table.routing.lock();
            let oldest = routing.liveness_probe_target(&contact);
            let inserted = match direct {
                true => routing.insert(contact),
                false => routing.insert_hearsay(contact),
            };
            (inserted, oldest)
        };
        match inserted {
            InsertResult::Inserted | InsertResult::Updated => self.table.changed.notify_one(),
            InsertResult::Rejected => {
                if let Some(oldest) = oldest {
                    self.probe_liveness(oldest);
                }
            }
            InsertResult::Known | InsertResult::SelfContact => {}
        }
        true
    }

    // the oldest contact of a full bucket makes way only if it no longer answers
    fn probe_liveness(self: &Arc<Self>, contact: Contact) {
        if self.rpc.shutdown.is_cancelled() {
            return;
        }
        {
            let mut probing = self.probing.lock();
            if probing.len() >= MAX_LIVENESS_PROBES || !probing.insert(contact.id) {
                return;
            }
        }
        let service = self.clone();
        self.tasks.spawn(async move {
            let cancel = service.rpc.shutdown.child_token();
            let window = service.rpc.timing.request_timeout * 2 + Duration::from_millis(50);
            let result = service
                .rpc
                .request(
                    contact.addr,
                    build_ping(),
                    Expect::Pong,
                    &cancel,
                    Instant::now() + window,
                )
                .await;
            if !matches!(result, Err(KadError::Cancelled)) {
                let changed = {
                    let mut routing = service.table.routing.lock();
                    match result {
                        Ok(_) => routing.mark_alive(contact.id),
                        Err(_) => routing.remove_if_unchanged(&contact).is_some(),
                    }
                };
                if changed {
                    service.table.changed.notify_one();
                }
            }
            service.probing.lock().remove(&contact.id);
        });
    }

    pub(super) fn update_health(&self, change: impl FnOnce(&mut KadHealthSnapshot)) {
        let contacts = self.contact_count();
        let mut health = self.health.lock();
        health.routing_contacts = contacts;
        change(&mut health);
    }

    pub(super) fn begin_lookup(&self) {
        self.update_health(|health| {
            if health.routing_contacts == 0 || health.state != KadState::Ready {
                health.state = KadState::Bootstrapping;
                health.last_error = None;
            }
        });
    }

    pub(super) fn finish_lookup(&self, state: KadState, error: Option<String>) {
        self.update_health(|health| {
            health.state = state;
            health.last_lookup_at_ms = Some(now_ms());
            health.last_lookup_success = Some(state == KadState::Ready);
            health.last_error = error;
        });
    }

    // a table that just served a lookup or a publish needs no bootstrap
    pub(super) fn routing_is_warm(&self) -> bool {
        let recent = |at: u64| now_ms().saturating_sub(at) < WARM_ROUTING_WINDOW_MS;
        let looked_up = {
            let health = self.health.lock();
            health.last_lookup_success == Some(true) && health.last_lookup_at_ms.is_some_and(recent)
        };
        let published_at = self.published_at_ms.load(Ordering::Relaxed);
        (looked_up || (published_at != 0 && recent(published_at)))
            && self.contact_count() >= routing::K
    }

    #[cfg(test)]
    pub(crate) async fn bind_with_seed_for_test(
        config_dir: &std::path::Path,
        udp_port: u16,
        seed: SocketAddrV4,
    ) -> Result<Arc<Self>, KadError> {
        let mut config = KadConfig::new(config_dir, udp_port, 4662);
        config.bind_addr = std::net::Ipv4Addr::LOCALHOST;
        config.seeds = Some(vec![seed]);
        config.allow_private_contacts = true;
        Self::bind(config).await
    }

    #[cfg(test)]
    pub(super) fn routing(&self) -> &Mutex<RoutingTable> {
        &self.table.routing
    }
}

// the node id and the contacts of the last run, saved at once when the id is new
async fn load_identity(config_dir: PathBuf) -> std::io::Result<state::LoadedKadState> {
    tokio::task::spawn_blocking(move || {
        let loaded = state::load(&config_dir)?;
        if !loaded.is_saved {
            state::save(&config_dir, loaded.node_id, &loaded.contacts)?;
        }
        Ok(loaded)
    })
    .await
    .map_err(std::io::Error::other)?
}
