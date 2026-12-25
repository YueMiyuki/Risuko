use std::collections::BTreeMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use bytes::Bytes;
use risuko_util::sync::{Mutex, RwLock};
use tokio::sync::mpsc;

use super::conn::ConnState;
use super::dontfrag::UdpSender;
use super::driver::{self, DatagramTransport, Driver, Inbound, Role};
use super::packet::UtpHeader;
use super::registry::{self, ConnKey, ConnectionToken, Entries, Registration, Registry};
use super::slots::{Denied, IpSlot, IpSlots};
use super::stream::UtpStream;

const MAX_PENDING_INBOUND: usize = 256;
pub(super) const MAX_PENDING_INBOUND_PER_IP: usize = 8;
const MAX_LIVE_INBOUND: usize = 1024;
const MAX_LIVE_INBOUND_PER_IP: usize = 16;

pub(super) type InboundFilter = Arc<dyn Fn(IpAddr) -> bool + Send + Sync>;

// Limits what a source that only sent a SYN can make us hold
pub(super) struct InboundGate {
    pub(super) pending: Arc<IpSlots>,
    pub(super) live: Arc<IpSlots>,
    pub(super) filter: RwLock<Option<InboundFilter>>,
    half_open: Mutex<HalfOpenSet>,
}

#[derive(Default)]
struct HalfOpenSet {
    next: u64,
    entries: BTreeMap<u64, HalfOpen>,
}

struct HalfOpen {
    key: ConnKey,
    token: ConnectionToken,
    _slot: IpSlot,
}

pub(super) struct HalfOpenTicket {
    gate: Arc<InboundGate>,
    seq: u64,
}

impl Drop for HalfOpenTicket {
    fn drop(&mut self) {
        self.gate.half_open.lock().entries.remove(&self.seq);
    }
}

impl InboundGate {
    pub(super) fn new() -> Arc<Self> {
        Self::with_limits(
            (MAX_PENDING_INBOUND, MAX_PENDING_INBOUND_PER_IP),
            (MAX_LIVE_INBOUND, MAX_LIVE_INBOUND_PER_IP),
        )
    }

    pub(super) fn with_limits(pending: (usize, usize), live: (usize, usize)) -> Arc<Self> {
        Arc::new(Self {
            pending: IpSlots::new(pending.0, pending.1),
            live: IpSlots::new(live.0, live.1),
            filter: RwLock::new(None),
            half_open: Mutex::new(HalfOpenSet::default()),
        })
    }

    fn admit(
        self: &Arc<Self>,
        accept_tx: &mpsc::Sender<UtpStream>,
        key: ConnKey,
        token: &ConnectionToken,
        entries: &mut Entries,
    ) -> Option<Inbound> {
        let ip = key.0.ip();
        if self
            .filter
            .read()
            .as_ref()
            .is_some_and(|admits| !admits(ip))
        {
            return None;
        }
        let live = self.live.try_acquire(ip)?;
        let mut half_open = self.half_open.lock();
        let slot = match self.pending.acquire(ip) {
            Ok(slot) => slot,
            Err(Denied::PerIp) => return None,
            Err(Denied::Total) => {
                let (_, oldest) = half_open.entries.pop_first()?;
                registry::remove(entries, oldest.key, &oldest.token);
                drop(oldest);
                self.pending.acquire(ip).ok()?
            }
        };
        let seq = half_open.next;
        half_open.next += 1;
        half_open.entries.insert(
            seq,
            HalfOpen {
                key,
                token: token.clone(),
                _slot: slot,
            },
        );
        Some(Inbound {
            accept_tx: accept_tx.clone(),
            half_open: HalfOpenTicket {
                gate: self.clone(),
                seq,
            },
            live,
        })
    }

    pub(super) fn open(
        self: &Arc<Self>,
        sender: &Arc<UdpSender>,
        registry: &Registry,
        accept_tx: &mpsc::Sender<UtpStream>,
        src: SocketAddr,
        syn: &UtpHeader,
    ) {
        let key = (src, syn.connection_id.wrapping_add(1));
        let (token, incoming, inbound) = {
            let mut entries = registry.lock();
            if let Some(existing) = entries.get(&key) {
                let _ = existing.sender.try_send((syn.clone(), Bytes::new()));
                return;
            }
            let (registration, incoming) = Registration::new(false);
            let token = registration.token.clone();
            let Some(inbound) = self.admit(accept_tx, key, &token, &mut entries) else {
                return;
            };
            entries.insert(key, registration);
            (token, incoming, inbound)
        };

        let shared = driver::Shared::new(ConnState::responder(src, syn));
        let driver = Driver {
            transport: DatagramTransport::Direct(sender.clone()),
            remote: src,
            registry: registry.clone(),
            key,
            token,
        };
        tokio::spawn(driver.run(shared, incoming, Role::Responder(inbound)));
    }
}

#[cfg(test)]
mod tests;
