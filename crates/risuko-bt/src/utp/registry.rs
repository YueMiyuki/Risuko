use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::Arc;

use bytes::Bytes;
use risuko_util::sync::Mutex;
use tokio::sync::mpsc;

use super::packet::{PacketType, UtpHeader};

const INCOMING_QUEUE_PACKETS: usize = 1024;

pub(super) type ConnKey = (SocketAddr, u16);
pub(super) type Packet = (UtpHeader, Bytes);
pub(super) type Entries = HashMap<ConnKey, Registration>;

// Tells a connection apart from a later one that reuses its key
#[derive(Clone)]
pub(super) struct ConnectionToken(Arc<()>);

impl ConnectionToken {
    pub(super) fn matches(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

pub(super) struct Registration {
    pub(super) sender: mpsc::Sender<Packet>,
    pub(super) token: ConnectionToken,
    pub(super) is_proxied: bool,
}

impl Registration {
    pub(super) fn new(is_proxied: bool) -> (Self, mpsc::Receiver<Packet>) {
        let (sender, incoming) = mpsc::channel(INCOMING_QUEUE_PACKETS);
        let registration = Self {
            sender,
            token: ConnectionToken(Arc::new(())),
            is_proxied,
        };
        (registration, incoming)
    }
}

#[derive(Clone, Default)]
pub(super) struct Registry(Arc<Mutex<Entries>>);

impl Registry {
    pub(super) fn lock(&self) -> risuko_util::sync::MutexGuard<'_, Entries> {
        self.0.lock()
    }

    pub(super) fn remove(&self, key: ConnKey, token: &ConnectionToken) {
        remove(&mut self.0.lock(), key, token);
    }

    // Hands the packet back when no connection claims it. A reset may carry either of a
    // connection's two ids, so it is offered to all three candidates and never handed back
    pub(super) fn deliver(
        &self,
        src: SocketAddr,
        packet: Packet,
        via_proxy: bool,
    ) -> Option<Packet> {
        let entries = self.0.lock();
        let find = |id: u16| {
            let entry = entries.get(&(src, id));
            entry.filter(|entry| !via_proxy || entry.is_proxied)
        };
        let id = packet.0.connection_id;
        if packet.0.packet_type == PacketType::Reset {
            for id in [id, id.wrapping_sub(1), id.wrapping_add(1)] {
                if let Some(entry) = find(id) {
                    let _ = entry.sender.try_send(packet.clone());
                }
            }
            return None;
        }
        match find(id) {
            Some(entry) => {
                let _ = entry.sender.try_send(packet);
                None
            }
            None => Some(packet),
        }
    }
}

pub(super) fn remove(entries: &mut Entries, key: ConnKey, token: &ConnectionToken) {
    if entries
        .get(&key)
        .is_some_and(|entry| entry.token.matches(token))
    {
        entries.remove(&key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stale_cleanup_preserves_reused_connection_registration() {
        let registry = Registry::default();
        let key: ConnKey = ("127.0.0.1:9".parse().unwrap(), 7);
        let (stale, _) = Registration::new(false);
        let (current, _) = Registration::new(true);
        registry.lock().insert(key, current);

        registry.remove(key, &stale.token);

        assert!(registry.lock().contains_key(&key));
    }
}
