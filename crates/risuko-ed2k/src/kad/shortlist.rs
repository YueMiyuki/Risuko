use std::collections::HashSet;

use super::routing::{self, Contact, KadId, NodeId};

const MIN_SOURCE_SEARCH_VERSION: u8 = 3;
pub(super) const MAX_QUERIES: usize = 64;
const MAX_SHORTLIST: usize = 256;
const MAX_SHORTLIST_ENTRIES_PER_IP: usize = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum NodeState {
    Unqueried,
    InFlight,
    Responded,
    Failed,
}

struct Entry {
    contact: Contact,
    state: NodeState,
    asked_for_sources: bool,
}

// the closest nodes known for one target, nearest first
pub(super) struct Shortlist {
    target: KadId,
    entries: Vec<Entry>,
    known: HashSet<NodeId>,
    pub queried: usize,
}

impl Shortlist {
    pub fn new(target: KadId, contacts: Vec<Contact>) -> Self {
        let mut list = Self {
            target,
            entries: Vec::new(),
            known: HashSet::new(),
            queried: 0,
        };
        for contact in contacts {
            list.add(contact);
        }
        list
    }

    pub fn add(&mut self, contact: Contact) {
        if !self.known.insert(contact.id) {
            return;
        }
        let ip = contact.addr.ip();
        if routing::is_public_ipv4(*ip) {
            let same_ip = self.entries.iter().filter(|e| e.contact.addr.ip() == ip);
            if same_ip.count() >= MAX_SHORTLIST_ENTRIES_PER_IP {
                return;
            }
        }
        let target = self.target;
        let at = self.entries.partition_point(|entry| {
            routing::compare_distance(&target, &entry.contact.id.0, &contact.id.0).is_lt()
        });
        self.entries.insert(
            at,
            Entry {
                contact,
                state: NodeState::Unqueried,
                asked_for_sources: false,
            },
        );
        self.entries.truncate(MAX_SHORTLIST);
    }

    // the nodes that matter: the closest ones that have not failed
    fn window(&mut self) -> impl Iterator<Item = &mut Entry> {
        self.entries
            .iter_mut()
            .filter(|entry| entry.state != NodeState::Failed)
            .take(routing::K)
    }

    pub fn set_state(&mut self, id: NodeId, state: NodeState) {
        if let Some(entry) = self.entries.iter_mut().find(|e| e.contact.id == id) {
            entry.state = state;
        }
    }

    pub fn next_unqueried(&mut self) -> Option<Contact> {
        if self.queried >= MAX_QUERIES {
            return None;
        }
        let entry = self.window().find(|e| e.state == NodeState::Unqueried)?;
        entry.state = NodeState::InFlight;
        let contact = entry.contact.clone();
        self.queried += 1;
        Some(contact)
    }

    pub fn has_unqueried(&mut self) -> bool {
        self.window().any(|e| e.state == NodeState::Unqueried)
    }

    pub fn closest_responded(&mut self) -> Vec<Contact> {
        self.window()
            .filter(|e| {
                e.state == NodeState::Responded && e.contact.version >= MIN_SOURCE_SEARCH_VERSION
            })
            .map(|e| e.contact.clone())
            .collect()
    }

    // nodes far from the target are only asked once the lookup has nowhere closer to go
    pub fn next_to_ask_for_sources(&mut self, converged: bool) -> Option<Contact> {
        let target = self.target;
        let entry = self.window().find(|e| {
            e.state == NodeState::Responded
                && (converged || routing::xor_distance(&target, &e.contact.id.0)[0] == 0)
                && !e.asked_for_sources
                && e.contact.version >= MIN_SOURCE_SEARCH_VERSION
        })?;
        entry.asked_for_sources = true;
        Some(entry.contact.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::net::SocketAddrV4;

    use super::*;

    #[test]
    fn far_nodes_are_asked_for_sources_only_once_routing_has_converged() {
        let mut shortlist = Shortlist::new([0; 16], Vec::new());
        let mut near = [0; 16];
        near[1] = 1;
        for (index, id) in [[0x80; 16], near].into_iter().enumerate() {
            let addr = SocketAddrV4::new([127, 0, 0, 1].into(), 4000 + index as u16);
            shortlist.add(Contact::new(id, addr, 4662, 8));
            shortlist.set_state(NodeId(id), NodeState::Responded);
        }
        let next = shortlist.next_to_ask_for_sources(false).expect("near node");
        assert_eq!(next.id, NodeId(near));
        assert!(shortlist.next_to_ask_for_sources(false).is_none());
        let next = shortlist.next_to_ask_for_sources(true).expect("far node");
        assert_eq!(next.id, NodeId([0x80; 16]));
    }

    #[test]
    fn one_lookup_queries_each_node_once_and_stops_at_its_limit() {
        let contact = |index: u8| {
            let addr = SocketAddrV4::new([8, 8, index, 1].into(), 4672);
            Contact::new([index; 16], addr, 4662, 8)
        };
        let mut shortlist = Shortlist::new([0; 16], vec![contact(1), contact(1)]);
        assert!(shortlist.next_unqueried().is_some());
        assert!(shortlist.next_unqueried().is_none());
        for index in 2..=200 {
            shortlist.add(contact(index));
            if let Some(next) = shortlist.next_unqueried() {
                shortlist.set_state(next.id, NodeState::Failed);
            }
        }
        assert_eq!(shortlist.queried, MAX_QUERIES);
    }
}
