use std::collections::{BTreeMap, HashMap};
use std::sync::Arc;

use risuko_util::sync::Mutex;
use tokio::sync::watch;

use super::error::NntpError;
use super::profile::{validate_provider_profile, UsenetProviderProfile};

// Connections per provider, shared by every task. Tasks may hold different
// snapshots of a profile, so the smallest limit among holders and waiters counts
#[derive(Default)]
pub struct ProviderConnectionCapacityRegistry {
    providers: Mutex<HashMap<String, Arc<Gate>>>,
}

#[derive(Default)]
struct Gate {
    state: Mutex<GateState>,
    changed: watch::Sender<()>,
}

#[derive(Default)]
struct GateState {
    next_ticket: u64,
    waiting: BTreeMap<u64, usize>,
    leased: BTreeMap<u64, usize>,
}

impl GateState {
    fn has_room(&self, limit: usize) -> bool {
        let others = self.waiting.values().chain(self.leased.values()).copied();
        self.leased.len() < others.fold(limit, usize::min)
    }

    fn lease(&mut self, limit: usize) -> u64 {
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        self.leased.insert(ticket, limit);
        ticket
    }
}

impl ProviderConnectionCapacityRegistry {
    fn gate(&self, profile: &UsenetProviderProfile) -> Result<Arc<Gate>, NntpError> {
        validate_provider_profile(profile).map_err(NntpError::InvalidProfile)?;
        let mut providers = self.providers.lock();
        Ok(providers.entry(profile.id.clone()).or_default().clone())
    }

    pub fn try_acquire(
        &self,
        profile: &UsenetProviderProfile,
    ) -> Result<Option<ProviderConnectionLease>, NntpError> {
        let gate = self.gate(profile)?;
        let limit = profile.max_connections as usize;
        let ticket = {
            let mut state = gate.state.lock();
            (state.waiting.is_empty() && state.has_room(limit)).then(|| state.lease(limit))
        };
        Ok(ticket.map(|ticket| ProviderConnectionLease { gate, ticket }))
    }

    pub(super) async fn acquire(
        &self,
        profile: &UsenetProviderProfile,
    ) -> Result<ProviderConnectionLease, NntpError> {
        let gate = self.gate(profile)?;
        let limit = profile.max_connections as usize;
        let mut changed = gate.changed.subscribe();
        let waiter = {
            let mut state = gate.state.lock();
            let ticket = state.next_ticket;
            state.next_ticket += 1;
            state.waiting.insert(ticket, limit);
            Waiter {
                gate: &gate,
                ticket,
            }
        };
        gate.changed.send_replace(());
        loop {
            let ticket = {
                let mut state = gate.state.lock();
                let is_next = state.waiting.keys().next() == Some(&waiter.ticket);
                (is_next && state.has_room(limit)).then(|| {
                    state.waiting.remove(&waiter.ticket);
                    state.lease(limit)
                })
            };
            if let Some(ticket) = ticket {
                drop(waiter);
                return Ok(ProviderConnectionLease {
                    gate: gate.clone(),
                    ticket,
                });
            }
            let _ = changed.changed().await;
        }
    }
}

struct Waiter<'a> {
    gate: &'a Gate,
    ticket: u64,
}

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        self.gate.state.lock().waiting.remove(&self.ticket);
        self.gate.changed.send_replace(());
    }
}

pub struct ProviderConnectionLease {
    gate: Arc<Gate>,
    ticket: u64,
}

impl ProviderConnectionLease {
    // Resolves once somebody else is waiting for a connection of this provider
    pub(super) async fn wanted(&self) {
        let mut changed = self.gate.changed.subscribe();
        while self.gate.state.lock().waiting.is_empty() {
            if changed.changed().await.is_err() {
                return;
            }
        }
    }
}

impl Drop for ProviderConnectionLease {
    fn drop(&mut self) {
        self.gate.state.lock().leased.remove(&self.ticket);
        self.gate.changed.send_replace(());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::usenet::testing::profile;
    use std::time::Duration;
    use tokio::time::timeout;

    #[tokio::test]
    async fn capacity_registry_honors_overlapping_profile_snapshots() {
        let registry = Arc::new(ProviderConnectionCapacityRegistry::default());
        let mut high = profile("shared", 119, 0);
        high.max_connections = 2;
        let low = profile("shared", 119, 0);

        let first = registry.acquire(&high).await.unwrap();
        let waiting = registry.clone();
        let mut lower = tokio::spawn(async move { waiting.acquire(&low).await.unwrap() });
        assert!(
            timeout(Duration::from_millis(100), &mut lower)
                .await
                .is_err(),
            "a lower live profile snapshot did not constrain new streams"
        );
        assert!(registry.try_acquire(&high).unwrap().is_none());
        timeout(Duration::from_secs(3), first.wanted())
            .await
            .unwrap();

        drop(first);
        drop(
            timeout(Duration::from_secs(3), lower)
                .await
                .unwrap()
                .unwrap(),
        );

        let one = registry.acquire(&high).await.unwrap();
        let two = timeout(Duration::from_secs(3), registry.acquire(&high))
            .await
            .expect("capacity did not return to the remaining profile snapshot")
            .unwrap();
        drop((one, two));
    }
}
