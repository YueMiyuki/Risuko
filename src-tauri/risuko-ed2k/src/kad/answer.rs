use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::time::{Duration, Instant};

use super::routing::{KadId, NodeId, RoutingTable};
use super::wire::{
    self, KadPacket, KadWireContact, OP_BOOTSTRAP_REQ, OP_HELLO_REQ, OP_PING, OP_ROUTING_REQ,
};

const BOOTSTRAP_CONTACTS: usize = 20;
const MAX_ROUTING_CONTACTS: usize = 11;
const SOURCE_WINDOW: Duration = Duration::from_secs(10);
const SOURCE_REPLIES: u32 = 10;
const BOOTSTRAP_INTERVAL: Duration = Duration::from_secs(60);
const REPLIES_PER_SECOND: u32 = 50;
const MAX_TRACKED_SOURCES: usize = 2048;

pub(super) struct Me {
    pub node_id: KadId,
    pub tcp_port: u16,
    pub udp_port: u16,
    pub version: u8,
}

pub(super) fn is_request(opcode: u8) -> bool {
    matches!(
        opcode,
        OP_PING | OP_HELLO_REQ | OP_BOOTSTRAP_REQ | OP_ROUTING_REQ
    )
}

fn contacts_near(
    routing: &RoutingTable,
    target: NodeId,
    limit: usize,
    asker: SocketAddrV4,
) -> Vec<KadWireContact> {
    routing
        .closest(target, limit + 1)
        .into_iter()
        .filter(|contact| contact.addr != asker)
        .take(limit)
        .map(|contact| KadWireContact {
            id: contact.id.0,
            ip: *contact.addr.ip(),
            udp_port: contact.addr.port(),
            tcp_port: contact.tcp_port,
            version: contact.version,
        })
        .collect()
}

pub(super) fn answer(
    packet: &KadPacket,
    asker: SocketAddrV4,
    me: &Me,
    routing: &RoutingTable,
) -> Option<KadPacket> {
    match packet.opcode {
        OP_PING => Some(wire::build_pong(asker.port())),
        OP_HELLO_REQ => {
            wire::parse_hello(&packet.payload).ok()?;
            Some(wire::build_hello_response(
                &me.node_id,
                me.udp_port,
                me.tcp_port,
                me.version,
            ))
        }
        OP_BOOTSTRAP_REQ => Some(wire::build_bootstrap_response(
            &me.node_id,
            me.tcp_port,
            me.version,
            &contacts_near(routing, NodeId::random(), BOOTSTRAP_CONTACTS, asker),
        )),
        OP_ROUTING_REQ => {
            let (kind, target, asked_node) = wire::parse_routing_request(&packet.payload).ok()?;
            let wanted = usize::from(kind).min(MAX_ROUTING_CONTACTS);
            if asked_node != me.node_id || wanted == 0 {
                return None;
            }
            Some(wire::build_routing_response(
                &target,
                &contacts_near(routing, NodeId(target), wanted, asker),
            ))
        }
        _ => None,
    }
}

struct Spent {
    window: Instant,
    replies: u32,
    bootstrap: Option<Instant>,
}

// replies are larger than requests, so a forged sender must not be able to aim them at a victim
pub(super) struct ReplyBudget {
    sources: HashMap<Ipv4Addr, Spent>,
    second: (Instant, u32),
}

impl ReplyBudget {
    pub fn new(now: Instant) -> Self {
        Self {
            sources: HashMap::new(),
            second: (now, 0),
        }
    }

    pub fn allow(&mut self, source: Ipv4Addr, bootstrap: bool, now: Instant) -> bool {
        if now.duration_since(self.second.0) >= Duration::from_secs(1) {
            self.second = (now, 0);
        }
        if self.second.1 >= REPLIES_PER_SECOND {
            return false;
        }
        if self.sources.len() >= MAX_TRACKED_SOURCES && !self.sources.contains_key(&source) {
            self.sources.retain(|_, spent| {
                now.duration_since(spent.window) < SOURCE_WINDOW
                    || spent
                        .bootstrap
                        .is_some_and(|at| now.duration_since(at) < BOOTSTRAP_INTERVAL)
            });
            if self.sources.len() >= MAX_TRACKED_SOURCES {
                return false;
            }
        }
        let spent = self.sources.entry(source).or_insert(Spent {
            window: now,
            replies: 0,
            bootstrap: None,
        });
        if now.duration_since(spent.window) >= SOURCE_WINDOW {
            spent.window = now;
            spent.replies = 0;
        }
        if spent.replies >= SOURCE_REPLIES {
            return false;
        }
        if bootstrap {
            if spent
                .bootstrap
                .is_some_and(|at| now.duration_since(at) < BOOTSTRAP_INTERVAL)
            {
                return false;
            }
            spent.bootstrap = Some(now);
        }
        spent.replies += 1;
        self.second.1 += 1;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::super::routing::Contact;
    use super::*;

    fn me() -> Me {
        Me {
            node_id: [7u8; 16],
            tcp_port: 4662,
            udp_port: 4672,
            version: 8,
        }
    }

    fn table(contacts: u8) -> RoutingTable {
        let mut routing = RoutingTable::new(NodeId([7u8; 16]));
        for index in 1..=contacts {
            let addr = SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, index), 4672);
            let _ = routing.insert(Contact::new([index; 16], addr, 4662, 8));
        }
        routing
    }

    fn asker() -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::new(9, 9, 9, 9), 5000)
    }

    #[test]
    fn a_ping_is_answered_with_the_port_it_came_from() {
        let reply = answer(&wire::build_ping(), asker(), &me(), &table(0)).unwrap();
        assert_eq!(reply.opcode, wire::OP_PONG);
        assert_eq!(wire::parse_pong(&reply.payload).unwrap(), 5000);
    }

    #[test]
    fn a_hello_is_answered_with_our_identity_and_a_broken_one_is_ignored() {
        let hello = wire::build_hello_request(&[3u8; 16], 4672, 4662, 8);
        let reply = answer(&hello, asker(), &me(), &table(0)).unwrap();
        assert_eq!(reply.opcode, wire::OP_HELLO_RES);
        let (id, tcp_port, version, _) = wire::parse_hello(&reply.payload).unwrap();
        assert_eq!((id, tcp_port, version), ([7u8; 16], 4662, 8));

        let broken = KadPacket::new(OP_HELLO_REQ, vec![1, 2, 3]);
        assert!(answer(&broken, asker(), &me(), &table(0)).is_none());
    }

    #[test]
    fn a_bootstrap_request_gets_known_contacts_but_never_the_asker_itself() {
        let mut routing = table(5);
        let _ = routing.insert(Contact::new([99u8; 16], asker(), 4662, 8));
        let reply = answer(&wire::build_bootstrap_request(), asker(), &me(), &routing).unwrap();
        let (sender, contacts) = wire::parse_bootstrap_response(&reply.payload).unwrap();
        assert_eq!((sender.id, sender.tcp_port), ([7u8; 16], 4662));
        assert_eq!(contacts.len(), 5);
        assert!(contacts.iter().all(|contact| contact.id != [99u8; 16]));
    }

    #[test]
    fn a_lookup_is_answered_only_when_it_names_this_node() {
        let routing = table(20);
        let target = [4u8; 16];
        let request = wire::build_routing_request(2, &target, &[7u8; 16]);
        let reply = answer(&request, asker(), &me(), &routing).unwrap();
        let parsed = wire::parse_routing_response(&reply.payload).unwrap();
        assert_eq!(parsed.target, target);
        assert_eq!(parsed.contacts.len(), 2);

        let wide = wire::build_routing_request(0x1f, &target, &[7u8; 16]);
        let reply = answer(&wide, asker(), &me(), &routing).unwrap();
        assert_eq!(
            wire::parse_routing_response(&reply.payload)
                .unwrap()
                .contacts
                .len(),
            MAX_ROUTING_CONTACTS
        );

        let stale = wire::build_routing_request(2, &target, &[8u8; 16]);
        assert!(answer(&stale, asker(), &me(), &routing).is_none());
        let none = wire::build_routing_request(0, &target, &[7u8; 16]);
        assert!(answer(&none, asker(), &me(), &routing).is_none());
    }

    #[test]
    fn requests_that_ask_us_to_store_or_search_are_left_unanswered() {
        for opcode in [
            wire::OP_SEARCH_SOURCE_REQ,
            wire::OP_PUBLISH_SOURCE_REQ,
            wire::OP_PONG,
            wire::OP_HELLO_RES,
        ] {
            assert!(!is_request(opcode));
            let packet = KadPacket::new(opcode, Vec::new());
            assert!(answer(&packet, asker(), &me(), &table(3)).is_none());
        }
    }

    #[test]
    fn one_address_cannot_draw_unlimited_replies() {
        let start = Instant::now();
        let mut budget = ReplyBudget::new(start);
        let source = Ipv4Addr::new(9, 9, 9, 9);
        assert!(budget.allow(source, true, start));
        assert!(!budget.allow(source, true, start + Duration::from_secs(30)));
        assert!(budget.allow(source, true, start + Duration::from_secs(61)));

        let mut budget = ReplyBudget::new(start);
        let granted = (0..30)
            .filter(|_| budget.allow(source, false, start))
            .count();
        assert_eq!(granted, SOURCE_REPLIES as usize);
        assert!(budget.allow(source, false, start + SOURCE_WINDOW));
    }

    #[test]
    fn the_node_as_a_whole_has_a_reply_ceiling() {
        let start = Instant::now();
        let mut budget = ReplyBudget::new(start);
        let granted = (0..200u32)
            .filter(|index| budget.allow(Ipv4Addr::from(0x0808_0000 + index), false, start))
            .count();
        assert_eq!(granted, REPLIES_PER_SECOND as usize);
        assert!(budget.allow(
            Ipv4Addr::new(8, 8, 9, 9),
            false,
            start + Duration::from_secs(1)
        ));

        let mut crowded = ReplyBudget::new(start);
        for index in 0..MAX_TRACKED_SOURCES as u32 {
            let at = start + Duration::from_millis(u64::from(index) * 25);
            assert!(crowded.allow(Ipv4Addr::from(0x0900_0000 + index), false, at));
        }
        let later = start + Duration::from_secs(120);
        assert!(crowded.allow(Ipv4Addr::new(10, 0, 0, 1), false, later));
        assert!(crowded.sources.len() < MAX_TRACKED_SOURCES);
    }
}
