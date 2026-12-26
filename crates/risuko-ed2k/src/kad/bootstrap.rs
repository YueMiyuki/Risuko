use std::collections::HashSet;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::stream::{FuturesUnordered, StreamExt};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use super::routing::{self, is_public_ipv4};
use super::rpc::Expect;
use super::wire::*;
use super::{now_ms, KadError, KadService, KAD_VERSION};

const MAX_SEEDS: usize = 32;
const SEEDS_PER_PASS: usize = 8;
const GRACE: Duration = Duration::from_millis(500);

impl KadService {
    // asks cached contacts and some seeds for contacts, until enough have answered
    pub(super) async fn bootstrap(
        self: &Arc<Self>,
        cancel: &CancellationToken,
        deadline: Instant,
        mut progress: impl FnMut(usize),
    ) -> Result<(), KadError> {
        let mut targets = self.cached_targets(routing::K);
        targets.sort_unstable();
        targets.extend(self.next_seeds());
        let mut seen = HashSet::new();
        let mut probes: FuturesUnordered<_> = targets
            .into_iter()
            .filter(|target| seen.insert(*target))
            .map(|target| self.probe(target, cancel, deadline))
            .collect();
        let mut hellos = FuturesUnordered::new();
        let mut answered = 0;
        let grace = tokio::time::sleep_until(deadline.into());
        tokio::pin!(grace);
        while !probes.is_empty() || !hellos.is_empty() {
            tokio::select! {
                Some(reply) = probes.next() => {
                    let Some((peer, contacts)) = reply else {
                        continue;
                    };
                    answered += 1;
                    progress(contacts);
                    hellos.push(self.hello_contact(peer, cancel, deadline));
                    if answered == routing::ALPHA {
                        grace.as_mut().reset(deadline.min(Instant::now() + GRACE).into());
                    }
                }
                Some(()) = hellos.next() => {}
                _ = &mut grace, if answered >= routing::ALPHA => break,
            }
        }
        if self.rpc.is_cancelled(cancel) {
            return Err(KadError::Cancelled);
        }
        if answered == 0 {
            return Err(KadError::timed_out("Kad bootstrap produced no responses"));
        }
        Ok(())
    }

    // the address that answered and the size of the table afterwards
    async fn probe(
        self: &Arc<Self>,
        target: SocketAddrV4,
        cancel: &CancellationToken,
        deadline: Instant,
    ) -> Option<(SocketAddrV4, usize)> {
        let request = build_bootstrap_request();
        let reply = self
            .rpc
            .request(target, request, Expect::Bootstrap, cancel, deadline)
            .await
            .ok()?;
        let (mut peer, referrals) = parse_bootstrap_response(&reply.payload).ok()?;
        peer.ip = *target.ip();
        peer.udp_port = target.port();
        if !self.insert_contact(peer, true) {
            return None;
        }
        for contact in referrals {
            self.insert_contact(contact, false);
        }
        let contacts = self.contact_count();
        self.update_health(|health| health.last_bootstrap_at_ms = Some(now_ms()));
        Some((target, contacts))
    }

    fn next_seeds(&self) -> Vec<SocketAddrV4> {
        let count = self.seeds.len();
        if count == 0 {
            return Vec::new();
        }
        let start = self
            .seed_cursor
            .fetch_add(SEEDS_PER_PASS, Ordering::Relaxed);
        (0..count.min(SEEDS_PER_PASS))
            .map(|offset| self.seeds[(start + offset) % count])
            .collect()
    }

    pub(super) async fn hello_contact(
        self: &Arc<Self>,
        target: SocketAddrV4,
        cancel: &CancellationToken,
        deadline: Instant,
    ) {
        let node_id = self.node_id().0;
        let udp_port = self.advertised_udp_port().unwrap_or(0);
        let request = build_hello_request(&node_id, udp_port, self.tcp_port, KAD_VERSION);
        let reply = self
            .rpc
            .request(target, request, Expect::Hello, cancel, deadline)
            .await;
        let Ok(Ok(hello)) = reply.map(|packet| parse_hello(&packet.payload)) else {
            return;
        };
        let udp_port = tag_uint(&hello.tags, TAG_SOURCE_UDP_PORT)
            .and_then(|port| u16::try_from(port).ok())
            .filter(|port| *port != 0)
            .unwrap_or(target.port());
        let contact = KadWireContact {
            id: hello.id,
            ip: *target.ip(),
            udp_port,
            tcp_port: hello.tcp_port,
            version: hello.version,
        };
        self.insert_contact(contact, true);
        // the last step of the handshake other nodes use to rule out a forged address
        if tag_uint(&hello.tags, TAG_MISC_OPTIONS)
            .is_some_and(|options| options & MISC_OPTION_WANTS_ACK != 0)
        {
            self.rpc
                .send_sealed(target, &build_hello_ack(&node_id))
                .await;
        }
    }
}

pub(super) fn bundled_seeds() -> Vec<SocketAddrV4> {
    #[derive(Deserialize)]
    struct SeedFile {
        version: u32,
        seeds: Vec<Seed>,
    }
    #[derive(Deserialize)]
    struct Seed {
        ip: Ipv4Addr,
        udp_port: u16,
    }
    let Ok(file) = serde_json::from_str::<SeedFile>(include_str!("seeds.json")) else {
        return Vec::new();
    };
    if file.version != 1 {
        return Vec::new();
    }
    file.seeds
        .into_iter()
        .filter(|seed| seed.udp_port != 0 && is_public_ipv4(seed.ip))
        .take(MAX_SEEDS)
        .map(|seed| SocketAddrV4::new(seed.ip, seed.udp_port))
        .collect()
}
