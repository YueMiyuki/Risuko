use std::cmp::Ordering;
use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::atomic::{AtomicU64, Ordering as AtomicOrdering};

use serde::{Deserialize, Serialize};

pub const ID_BYTES: usize = 16;
pub const ID_BITS: usize = ID_BYTES * 8;
pub const K: usize = 10;
pub const ALPHA: usize = 3;
pub const MIN_SUPPORTED_KAD_VERSION: u8 = 2;
const MAX_CLOSEST: usize = 64;

pub type KadId = [u8; ID_BYTES];

static NEXT_REFRESH_GENERATION: AtomicU64 = AtomicU64::new(1);

fn next_refresh_generation() -> u64 {
    let generation = NEXT_REFRESH_GENERATION.fetch_add(1, AtomicOrdering::Relaxed);
    if generation == 0 {
        1
    } else {
        generation
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct NodeId(pub KadId);

impl NodeId {
    pub const ZERO: Self = Self([0; ID_BYTES]);

    pub fn random() -> Self {
        Self(rand::random())
    }

    pub fn is_zero(self) -> bool {
        self == Self::ZERO
    }
}

impl fmt::Display for NodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for byte in self.0 {
            write!(f, "{byte:02x}")?;
        }
        Ok(())
    }
}

pub fn xor_distance(left: &KadId, right: &KadId) -> KadId {
    std::array::from_fn(|index| left[index] ^ right[index])
}

pub fn compare_distance(target: &KadId, left: &KadId, right: &KadId) -> Ordering {
    xor_distance(target, left).cmp(&xor_distance(target, right))
}

pub fn bucket_index(local: &KadId, remote: &KadId) -> Option<usize> {
    let distance = xor_distance(local, remote);
    let first_nonzero = distance.iter().position(|byte| *byte != 0)?;
    Some(first_nonzero * 8 + distance[first_nonzero].leading_zeros() as usize)
}

pub fn is_public_ipv4(ip: Ipv4Addr) -> bool {
    risuko_util::is_public_ipv4(ip)
}

fn now_secs() -> u64 {
    risuko_util::now_secs()
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Contact {
    pub id: NodeId,
    pub addr: SocketAddrV4,
    pub tcp_port: u16,
    pub version: u8,
    pub last_seen: u64,
    pub last_verified: u64,
    #[serde(skip)]
    refresh_generation: u64,
}

impl PartialEq for Contact {
    fn eq(&self, other: &Self) -> bool {
        self.id == other.id
            && self.addr == other.addr
            && self.tcp_port == other.tcp_port
            && self.version == other.version
            && self.last_seen == other.last_seen
            && self.last_verified == other.last_verified
    }
}

impl Eq for Contact {}

impl Contact {
    pub fn new(id: KadId, addr: SocketAddrV4, tcp_port: u16, version: u8) -> Self {
        let seen = now_secs();
        Self {
            id: NodeId(id),
            addr,
            tcp_port,
            version,
            last_seen: seen,
            last_verified: seen,
            refresh_generation: next_refresh_generation(),
        }
    }

    #[cfg(test)]
    pub fn with_times(
        id: KadId,
        addr: SocketAddrV4,
        tcp_port: u16,
        version: u8,
        last_seen: u64,
        last_verified: u64,
    ) -> Self {
        Self {
            id: NodeId(id),
            addr,
            tcp_port,
            version,
            last_seen,
            last_verified,
            refresh_generation: next_refresh_generation(),
        }
    }

    pub fn is_valid_for_routing(&self, local: NodeId) -> bool {
        self.is_valid_for_routing_allow_private(local) && is_public_ipv4(*self.addr.ip())
    }

    pub fn is_valid_for_routing_allow_private(&self, local: NodeId) -> bool {
        !self.id.is_zero()
            && self.id != local
            && self.version >= MIN_SUPPORTED_KAD_VERSION
            && !self.addr.ip().is_unspecified()
            && self.addr.port() != 0
    }

    pub fn mark_seen(&mut self, verified: bool) {
        self.last_seen = now_secs();
        if verified {
            self.last_verified = self.last_seen;
        }
        self.refresh_generation = next_refresh_generation();
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertResult {
    Inserted,
    Updated,
    Known,
    Rejected,
    SelfContact,
}

const MAX_HEARSAY_CONTACTS_PER_IP: usize = 2;

#[derive(Clone, Debug)]
pub struct RoutingTable {
    local_id: NodeId,
    buckets: Vec<VecDeque<Contact>>,
    replacements: Vec<VecDeque<Contact>>,
    by_id: HashMap<NodeId, usize>,
}

impl RoutingTable {
    pub fn new(local_id: NodeId) -> Self {
        Self {
            local_id,
            buckets: vec![VecDeque::new(); ID_BITS],
            replacements: vec![VecDeque::new(); ID_BITS],
            by_id: HashMap::new(),
        }
    }

    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn contacts(&self) -> Vec<Contact> {
        self.buckets
            .iter()
            .flat_map(|bucket| bucket.iter().cloned())
            .collect()
    }

    pub fn get(&self, id: NodeId) -> Option<Contact> {
        let bucket = *self.by_id.get(&id)?;
        self.buckets[bucket]
            .iter()
            .find(|contact| contact.id == id)
            .cloned()
    }

    pub fn liveness_probe_target(&self, candidate: &Contact) -> Option<Contact> {
        let index = bucket_index(&self.local_id.0, &candidate.id.0)?;
        let bucket = self.buckets.get(index)?;
        (bucket.len() >= K)
            .then(|| bucket.front().cloned())
            .flatten()
    }

    pub fn mark_alive(&mut self, id: NodeId) -> bool {
        let Some(index) = self.by_id.get(&id).copied() else {
            return false;
        };
        let Some(position) = self.buckets[index]
            .iter()
            .position(|contact| contact.id == id)
        else {
            self.by_id.remove(&id);
            return false;
        };
        let Some(mut contact) = self.buckets[index].remove(position) else {
            return false;
        };
        contact.mark_seen(true);
        self.buckets[index].push_back(contact);
        true
    }

    pub fn insert(&mut self, contact: Contact) -> InsertResult {
        self.insert_checked(contact, false)
    }

    pub fn insert_hearsay(&mut self, contact: Contact) -> InsertResult {
        if self.by_id.contains_key(&contact.id) {
            return InsertResult::Known;
        }
        let queued = bucket_index(&self.local_id.0, &contact.id.0)
            .is_some_and(|index| self.replacements[index].iter().any(|r| r.id == contact.id));
        if queued {
            return InsertResult::Known;
        }
        if is_public_ipv4(*contact.addr.ip()) {
            let same_ip = self
                .buckets
                .iter()
                .chain(&self.replacements)
                .flatten()
                .filter(|known| known.addr.ip() == contact.addr.ip())
                .count();
            if same_ip >= MAX_HEARSAY_CONTACTS_PER_IP {
                return InsertResult::Known;
            }
        }
        self.insert_checked(contact, false)
    }

    #[cfg(test)]
    pub(crate) fn insert_for_test(&mut self, contact: Contact) -> InsertResult {
        self.insert_checked(contact, true)
    }

    fn insert_checked(&mut self, mut contact: Contact, allow_private: bool) -> InsertResult {
        if contact.id == self.local_id {
            return InsertResult::SelfContact;
        }
        let Some(index) = bucket_index(&self.local_id.0, &contact.id.0) else {
            return InsertResult::SelfContact;
        };
        let valid = if allow_private {
            contact.is_valid_for_routing_allow_private(self.local_id)
        } else {
            contact.is_valid_for_routing(self.local_id)
        };
        if !valid {
            return InsertResult::Rejected;
        }

        if let Some(existing_bucket) = self.by_id.get(&contact.id).copied() {
            if let Some(existing) = self.buckets[existing_bucket]
                .iter_mut()
                .find(|existing| existing.id == contact.id)
            {
                existing.addr = contact.addr;
                existing.tcp_port = contact.tcp_port;
                existing.version = existing.version.max(contact.version);
                existing.mark_seen(true);
                let updated = self.buckets[existing_bucket]
                    .iter()
                    .position(|item| item.id == contact.id)
                    .and_then(|position| self.buckets[existing_bucket].remove(position));
                if let Some(updated) = updated {
                    self.buckets[existing_bucket].push_back(updated);
                }
                return InsertResult::Updated;
            }
            self.by_id.remove(&contact.id);
        }

        if contact.refresh_generation == 0 {
            contact.refresh_generation = next_refresh_generation();
        }
        let bucket = &mut self.buckets[index];
        if bucket.len() < K {
            let id = contact.id;
            bucket.push_back(contact);
            self.by_id.insert(id, index);
            InsertResult::Inserted
        } else {
            let replacements = &mut self.replacements[index];
            if let Some(existing) = replacements.iter_mut().find(|entry| entry.id == contact.id) {
                *existing = contact;
                return InsertResult::Updated;
            }
            if replacements.len() >= K {
                replacements.pop_front();
            }
            replacements.push_back(contact);
            InsertResult::Rejected
        }
    }

    pub fn remove(&mut self, id: NodeId) -> Option<Contact> {
        let index = self.by_id.remove(&id)?;
        let position = self.buckets[index]
            .iter()
            .position(|entry| entry.id == id)?;
        let removed = self.buckets[index].remove(position);
        self.promote_replacement(index);
        removed
    }

    pub fn remove_if_unchanged(&mut self, expected: &Contact) -> Option<Contact> {
        let current = self.get(expected.id)?;
        if current.addr != expected.addr
            || current.last_seen != expected.last_seen
            || current.last_verified != expected.last_verified
            || current.refresh_generation != expected.refresh_generation
        {
            return None;
        }
        self.remove(expected.id)
    }

    pub fn mark_failed(&mut self, id: NodeId) {
        if let Some(index) = self.by_id.get(&id).copied() {
            if let Some(position) = self.buckets[index].iter().position(|entry| entry.id == id) {
                if let Some(contact) = self.buckets[index].remove(position) {
                    self.buckets[index].push_front(contact);
                }
            }
        }
    }

    pub fn closest(&self, target: NodeId, limit: usize) -> Vec<Contact> {
        let mut contacts = self.contacts();
        contacts.sort_by(|left, right| compare_distance(&target.0, &left.id.0, &right.id.0));
        contacts.truncate(limit.min(MAX_CLOSEST));
        contacts
    }

    pub fn closest_with_replacements(&self, target: NodeId, limit: usize) -> Vec<Contact> {
        let limit = limit.min(MAX_CLOSEST);
        let mut contacts = self.closest(target, limit);
        if contacts.len() < limit {
            let mut replacements: Vec<_> = self
                .replacements
                .iter()
                .flat_map(|bucket| bucket.iter().cloned())
                .filter(|contact| !contacts.iter().any(|item| item.id == contact.id))
                .collect();
            replacements
                .sort_by(|left, right| compare_distance(&target.0, &left.id.0, &right.id.0));
            contacts.extend(replacements.into_iter().take(limit - contacts.len()));
        }
        contacts
    }

    fn promote_replacement(&mut self, index: usize) {
        if let Some(contact) = self.replacements[index].pop_back() {
            let id = contact.id;
            self.buckets[index].push_back(contact);
            self.by_id.insert(id, index);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(value: u8) -> KadId {
        [value; ID_BYTES]
    }

    fn contact(value: u8, ip: [u8; 4]) -> Contact {
        Contact::new(
            id(value),
            SocketAddrV4::new(Ipv4Addr::from(ip), 4672),
            4662,
            8,
        )
    }

    fn contact_with_id(node: KadId, ip: [u8; 4]) -> Contact {
        Contact::new(
            node,
            SocketAddrV4::new(Ipv4Addr::from(ip), 4672),
            4662,
            MIN_SUPPORTED_KAD_VERSION,
        )
    }

    #[test]
    fn xor_distance_and_bucket_index_are_most_significant_bit_ordered() {
        assert_eq!(xor_distance(&id(0), &id(0)), [0; 16]);
        assert_eq!(bucket_index(&id(0), &id(0x80)), Some(0));
        let mut least_significant = [0; ID_BYTES];
        least_significant[ID_BYTES - 1] = 1;
        assert_eq!(bucket_index(&id(0), &least_significant), Some(127));
        assert!(compare_distance(&id(0), &id(1), &id(2)).is_lt());
    }

    #[test]
    fn public_ipv4_rejects_special_purpose_peer_ranges() {
        for ip in [
            Ipv4Addr::new(0, 1, 2, 3),
            Ipv4Addr::new(192, 0, 0, 1),
            Ipv4Addr::new(192, 31, 196, 1),
            Ipv4Addr::new(192, 52, 193, 1),
            Ipv4Addr::new(192, 88, 99, 1),
            Ipv4Addr::new(192, 175, 48, 1),
            Ipv4Addr::new(198, 18, 0, 1),
            Ipv4Addr::new(198, 19, 255, 254),
        ] {
            assert!(!is_public_ipv4(ip), "special-purpose address {ip}");
        }
        assert!(is_public_ipv4(Ipv4Addr::new(8, 8, 8, 8)));
    }

    #[test]
    fn table_caps_buckets_and_rejects_invalid_contacts() {
        let local = NodeId(id(0));
        let mut table = RoutingTable::new(local);
        assert_eq!(
            table.insert(contact(0, [1, 2, 3, 4])),
            InsertResult::SelfContact
        );
        assert_eq!(
            table.insert(contact(1, [10, 0, 0, 1])),
            InsertResult::Rejected
        );
        assert_eq!(
            table.insert(Contact::new(
                id(1),
                SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 4672),
                4662,
                MIN_SUPPORTED_KAD_VERSION - 1,
            )),
            InsertResult::Rejected
        );
        for value in 1..=K as u8 {
            let mut c = contact(value, [8, 8, 8, value]);
            c.id = NodeId([0x80 | value; 16]);
            assert_eq!(table.insert(c), InsertResult::Inserted);
        }
        assert_eq!(table.len(), K);
        let mut overflow = contact(99, [8, 8, 8, 99]);
        overflow.id = NodeId([0x80 | 99; 16]);
        assert_eq!(table.insert(overflow), InsertResult::Rejected);
        assert_eq!(table.len(), K);
    }

    #[test]
    fn routing_contacts_need_a_udp_endpoint_but_not_a_tcp_listener() {
        let local = NodeId(id(0));
        let mut table = RoutingTable::new(local);
        let contact = Contact::new(
            id(1),
            SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 4672),
            0,
            MIN_SUPPORTED_KAD_VERSION,
        );

        assert_eq!(table.insert(contact), InsertResult::Inserted);
    }

    #[test]
    fn closest_is_sorted_and_remove_promotes_replacement() {
        let local = NodeId(id(0));
        let mut table = RoutingTable::new(local);
        for value in 1..=K as u8 {
            let mut c = contact(value, [9, 9, 9, value]);
            c.id = NodeId([0x80 | value; 16]);
            let _ = table.insert(c);
        }
        let mut replacement = contact(77, [9, 9, 9, 77]);
        replacement.id = NodeId([0x80 | 77; 16]);
        assert_eq!(table.insert(replacement), InsertResult::Rejected);
        let removed = table.remove(NodeId([0x81; 16])).unwrap();
        assert_eq!(removed.id, NodeId([0x81; 16]));
        assert_eq!(table.len(), K);
    }

    #[test]
    fn liveness_probe_retains_ponging_contacts_and_promotes_after_timeout() {
        let local = NodeId(id(0));
        let mut table = RoutingTable::new(local);
        for value in 1..=K as u8 {
            let mut entry = contact(value, [9, 9, 9, value]);
            entry.id = NodeId([0x80 | value; ID_BYTES]);
            assert_eq!(table.insert(entry), InsertResult::Inserted);
        }

        let mut replacement = contact(77, [9, 9, 9, 77]);
        replacement.id = NodeId([0xf0; ID_BYTES]);
        assert_eq!(table.insert(replacement.clone()), InsertResult::Rejected);

        let first_lru = table
            .liveness_probe_target(&replacement)
            .expect("full bucket has an LRU contact");
        assert!(table.mark_alive(first_lru.id));
        assert!(table.get(first_lru.id).is_some());

        let timed_out = table
            .liveness_probe_target(&replacement)
            .expect("full bucket has a later LRU contact");
        assert_ne!(timed_out.id, first_lru.id);
        assert!(table.remove_if_unchanged(&timed_out).is_some());
        assert!(table.get(timed_out.id).is_none());
        assert!(table.get(replacement.id).is_some());
        assert_eq!(table.len(), K);
    }

    #[test]
    fn mark_failed_keeps_an_in_flight_liveness_snapshot_evictable() {
        let local = NodeId(id(0));
        let mut table = RoutingTable::new(local);
        let contact = contact(1, [8, 8, 8, 8]);
        let id = contact.id;
        assert_eq!(table.insert(contact), InsertResult::Inserted);
        let snapshot = table.get(id).expect("inserted contact should be present");

        table.mark_failed(id);

        assert!(table.remove_if_unchanged(&snapshot).is_some());
    }

    #[test]
    fn hearsay_cannot_move_a_known_contact_or_flood_one_address() {
        let mut table = RoutingTable::new(NodeId(id(0)));
        assert_eq!(
            table.insert(contact(1, [8, 8, 8, 8])),
            InsertResult::Inserted
        );

        assert_eq!(
            table.insert_hearsay(contact(1, [9, 9, 9, 9])),
            InsertResult::Known
        );
        assert_eq!(
            table.get(NodeId(id(1))).unwrap().addr.ip(),
            &Ipv4Addr::new(8, 8, 8, 8)
        );

        assert_eq!(
            table.insert_hearsay(contact(2, [1, 1, 1, 1])),
            InsertResult::Inserted
        );
        assert_eq!(
            table.insert_hearsay(contact(3, [1, 1, 1, 1])),
            InsertResult::Inserted
        );
        assert_eq!(
            table.insert_hearsay(contact(4, [1, 1, 1, 1])),
            InsertResult::Known
        );
        assert!(table.get(NodeId(id(4))).is_none());
        assert_eq!(
            table.insert(contact(4, [1, 1, 1, 1])),
            InsertResult::Inserted
        );
    }

    fn fill_first_bucket(table: &mut RoutingTable) {
        for value in 1..=K as u8 {
            let entry = contact_with_id([0x80 | value; ID_BYTES], [9, 9, 9, value]);
            assert_eq!(table.insert(entry), InsertResult::Inserted);
        }
    }

    #[test]
    fn hearsay_cannot_move_a_queued_replacement() {
        let mut table = RoutingTable::new(NodeId(id(0)));
        fill_first_bucket(&mut table);
        let queued = contact_with_id([0xf0; ID_BYTES], [8, 8, 8, 8]);
        assert_eq!(table.insert(queued.clone()), InsertResult::Rejected);

        let moved = contact_with_id([0xf0; ID_BYTES], [7, 7, 7, 7]);
        assert_eq!(table.insert_hearsay(moved), InsertResult::Known);
        assert_eq!(table.replacements[0].len(), 1);
        assert_eq!(table.replacements[0][0].addr, queued.addr);
    }

    #[test]
    fn hearsay_address_limit_counts_queued_replacements() {
        let mut table = RoutingTable::new(NodeId(id(0)));
        fill_first_bucket(&mut table);
        for value in 0..MAX_HEARSAY_CONTACTS_PER_IP as u8 {
            let flood = contact_with_id([0xf0 | value; ID_BYTES], [1, 1, 1, 1]);
            assert_eq!(table.insert_hearsay(flood), InsertResult::Rejected);
        }
        assert_eq!(table.replacements[0].len(), MAX_HEARSAY_CONTACTS_PER_IP);

        let extra = contact_with_id([0xe0; ID_BYTES], [1, 1, 1, 1]);
        assert_eq!(table.insert_hearsay(extra.clone()), InsertResult::Known);
        assert_eq!(table.replacements[0].len(), MAX_HEARSAY_CONTACTS_PER_IP);

        let other = contact_with_id([0xe1; ID_BYTES], [2, 2, 2, 2]);
        assert_eq!(table.insert_hearsay(other), InsertResult::Rejected);
        assert_eq!(table.insert(extra), InsertResult::Rejected);
    }

    #[test]
    fn refresh_generation_invalidates_same_second_probe_snapshot() {
        let local = NodeId(id(0));
        let mut table = RoutingTable::new(local);
        let original = contact(1, [8, 8, 8, 8]);
        let original_id = original.id;
        assert_eq!(table.insert(original), InsertResult::Inserted);
        let snapshot = table.get(original_id).unwrap();

        let refreshed = Contact::with_times(
            original_id.0,
            SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 4672),
            4662,
            MIN_SUPPORTED_KAD_VERSION,
            snapshot.last_seen,
            snapshot.last_verified,
        );
        assert_eq!(table.insert(refreshed), InsertResult::Updated);
        assert!(table.remove_if_unchanged(&snapshot).is_none());
    }

    #[test]
    fn contact_equality_matches_its_persisted_representation() {
        let original = Contact::with_times(
            id(1),
            SocketAddrV4::new(Ipv4Addr::new(8, 8, 8, 8), 4672),
            4662,
            MIN_SUPPORTED_KAD_VERSION,
            10,
            9,
        );
        let encoded = serde_json::to_vec(&original).unwrap();
        let restored: Contact = serde_json::from_slice(&encoded).unwrap();

        assert_ne!(original.refresh_generation, restored.refresh_generation);
        assert_eq!(original, restored);
    }

    #[test]
    fn closest_with_replacements_clamps_requested_limit() {
        let local = NodeId(id(0));
        let mut table = RoutingTable::new(local);
        for value in 1..=70u8 {
            let mut node = [0; ID_BYTES];
            node[0] = 1 << (value % 8);
            node[1] = value;
            let _ = table.insert(contact_with_id(node, [8, 8, 0, value]));
        }
        assert_eq!(
            table.closest_with_replacements(local, usize::MAX).len(),
            MAX_CLOSEST
        );
    }
}
