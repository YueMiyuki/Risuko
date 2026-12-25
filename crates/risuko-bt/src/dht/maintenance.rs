use std::net::IpAddr;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use tokio::sync::watch;
use tokio::task::JoinSet;

use super::node_id::IdPlan;
use super::Dht;
use crate::core::Id20;
use crate::external_ip::ExternalAddresses;

pub(super) const ROUTING_REFRESH_INTERVAL: Duration = Duration::from_secs(2 * 60);
pub(super) const ROUTING_PERSIST_INTERVAL: Duration = Duration::from_secs(5 * 60);
const REFRESH_PINGS_PER_TICK: usize = 64;
const REFRESH_PINGS_IN_FLIGHT: usize = 16;

pub(super) async fn keep_routes_fresh(dht: Weak<Dht>) {
    let mut interval = tokio::time::interval(ROUTING_REFRESH_INTERVAL);
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    interval.tick().await;
    let mut last_persist = tokio::time::Instant::now();
    loop {
        interval.tick().await;
        let Some(dht) = dht.upgrade().filter(|dht| dht.is_running()) else {
            return;
        };
        if last_persist.elapsed() >= ROUTING_PERSIST_INTERVAL {
            last_persist = tokio::time::Instant::now();
            dht.persist_routing_state().await;
        }
        if !dht.link.is_proxied() {
            dht.refresh().await;
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct ExternalFollow {
    pub(super) regenerated_v4: bool,
    pub(super) regenerated_v6: bool,
    pub(super) retry_after: Option<Duration>,
}

pub(super) async fn follow_external_addresses(
    dht: Weak<Dht>,
    mut updates: watch::Receiver<ExternalAddresses>,
) {
    loop {
        let addresses = *updates.borrow_and_update();
        let retry_after = {
            let Some(dht) = dht.upgrade().filter(|dht| dht.is_running()) else {
                return;
            };
            let outcome = dht.follow_external(addresses, Instant::now());
            for (v6, regenerated) in [
                (false, outcome.regenerated_v4),
                (true, outcome.regenerated_v6 && dht.ipv6_usable()),
            ] {
                if regenerated {
                    tracing::debug!(
                        v6,
                        "DHT node id regenerated for the elected external address"
                    );
                    let dht = dht.clone();
                    tokio::spawn(async move { dht.bootstrap_for(dht.node_id(v6)).await });
                }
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

impl Dht {
    pub(super) fn follow_external(
        &self,
        addresses: ExternalAddresses,
        now: Instant,
    ) -> ExternalFollow {
        let proxied = self.link.is_proxied();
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

    async fn refresh(self: &Arc<Self>) {
        let target = self.next_refresh_target();
        let mut stale = self.refresh_routing(REFRESH_PINGS_PER_TICK).into_iter();
        let mut pings = JoinSet::new();
        loop {
            while pings.len() < REFRESH_PINGS_IN_FLIGHT {
                let Some((id, addr)) = stale.next() else {
                    break;
                };
                let dht = self.clone();
                pings.spawn(async move { dht.ping_node(addr, Some(id)).await });
            }
            if pings.join_next().await.is_none() {
                break;
            }
        }
        if let Some(target) = target {
            self.bootstrap_for(target).await;
        }
    }

    fn next_refresh_target(&self) -> Option<Id20> {
        let now = Instant::now();
        let target = self.table(false).lock().stale_refresh_target(now);
        if target.is_some() || !self.ipv6_usable() {
            return target;
        }
        self.table(true).lock().stale_refresh_target(now)
    }

    pub(super) fn refresh_routing(&self, limit: usize) -> Vec<(Id20, std::net::SocketAddr)> {
        let now = Instant::now();
        let mut routes = self.table(false).lock().refresh_stale(now, limit);
        let remaining = limit.saturating_sub(routes.len());
        routes.extend(self.table(true).lock().refresh_stale(now, remaining));
        routes
    }
}
