use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddrV4};

use md5::{Digest, Md5};

use super::routing::KadId;

const MAGIC: u32 = 0x395f_2ec1;
const HEADER_LEN: usize = 16;
const MIN_VERSION: u8 = 6;
const MAX_PEERS: usize = 4096;
const PLAIN_FIRST_BYTES: [u8; 6] = [0xc5, 0xe5, 0xe4, 0xa3, 0xb2, 0xd4];

struct Rc4 {
    state: [u8; 256],
    i: u8,
    j: u8,
}

impl Rc4 {
    fn new(key: &[u8]) -> Self {
        let mut state = [0u8; 256];
        for (index, slot) in state.iter_mut().enumerate() {
            *slot = index as u8;
        }
        let mut j = 0u8;
        for index in 0..256 {
            j = j
                .wrapping_add(state[index])
                .wrapping_add(key[index % key.len()]);
            state.swap(index, usize::from(j));
        }
        Self { state, i: 0, j: 0 }
    }

    fn apply(&mut self, data: &mut [u8]) {
        for byte in data {
            self.i = self.i.wrapping_add(1);
            self.j = self.j.wrapping_add(self.state[usize::from(self.i)]);
            self.state.swap(usize::from(self.i), usize::from(self.j));
            let at = self.state[usize::from(self.i)].wrapping_add(self.state[usize::from(self.j)]);
            *byte ^= self.state[usize::from(at)];
        }
    }
}

fn cipher(secret: &[u8], salt: &[u8]) -> Rc4 {
    let mut hasher = Md5::new();
    hasher.update(secret);
    hasher.update(salt);
    Rc4::new(&hasher.finalize())
}

fn word(bytes: &[u8]) -> u32 {
    u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]])
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    NodeId,
    ReceiverKey,
}

fn marker(mode: Mode) -> u8 {
    loop {
        let random: u8 = rand::random();
        let byte = match mode {
            Mode::NodeId => random & 0xfc,
            Mode::ReceiverKey => (random & 0xfc) | 0x02,
        };
        if !PLAIN_FIRST_BYTES.contains(&byte) {
            return byte;
        }
    }
}

fn seal(payload: &[u8], mode: Mode, secret: &[u8], receiver_key: u32, sender_key: u32) -> Vec<u8> {
    let salt: [u8; 2] = rand::random();
    let mut out = Vec::with_capacity(HEADER_LEN + payload.len());
    out.push(marker(mode));
    out.extend_from_slice(&salt);
    out.extend_from_slice(&MAGIC.to_le_bytes());
    out.push(0);
    out.extend_from_slice(&receiver_key.to_le_bytes());
    out.extend_from_slice(&sender_key.to_le_bytes());
    out.extend_from_slice(payload);
    cipher(secret, &salt).apply(&mut out[3..]);
    out
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct Opened {
    pub payload: Vec<u8>,
    pub receiver_key: u32,
    pub sender_key: u32,
}

fn open(datagram: &[u8], secret: &[u8]) -> Option<Opened> {
    let mut stream = cipher(secret, datagram.get(1..3)?);
    let mut head = [0u8; 5];
    head.copy_from_slice(datagram.get(3..8)?);
    stream.apply(&mut head);
    if word(&head) != MAGIC {
        return None;
    }
    let padding = usize::from(head[4]);
    let mut rest = datagram[8..].to_vec();
    if rest.len() <= padding + 8 {
        return None;
    }
    stream.apply(&mut rest);
    let rest = &rest[padding..];
    Some(Opened {
        receiver_key: word(&rest[..4]),
        sender_key: word(&rest[4..8]),
        payload: rest[8..].to_vec(),
    })
}

pub(super) fn is_plain(datagram: &[u8]) -> bool {
    datagram.len() <= 8 || PLAIN_FIRST_BYTES.contains(&datagram[0])
}

#[derive(Clone, Copy, Default)]
struct Peer {
    id: Option<KadId>,
    version: u8,
    their_key: u32,
    plain_only: bool,
}

pub(super) struct Crypt {
    secret: u32,
    my_id: KadId,
    peers: parking_lot::Mutex<HashMap<SocketAddrV4, Peer>>,
    #[cfg(test)]
    pub seen: testing::Seen,
}

impl Crypt {
    pub fn new(my_wire_id: KadId) -> Self {
        Self {
            secret: rand::random(),
            my_id: my_wire_id,
            peers: parking_lot::Mutex::new(HashMap::new()),
            #[cfg(test)]
            seen: testing::Seen::default(),
        }
    }

    // the key this node hands to one address, so a reply can be told from a forged one
    fn my_key_for(&self, ip: Ipv4Addr) -> u32 {
        let mut hasher = Md5::new();
        hasher.update(ip.octets());
        hasher.update(self.secret.to_le_bytes());
        let digest: [u8; 16] = hasher.finalize().into();
        let mixed = digest
            .as_chunks::<4>()
            .0
            .iter()
            .fold(0u32, |acc, part| acc ^ u32::from_le_bytes(*part));
        mixed % 0xffff_fffe + 1
    }

    fn update(&self, addr: SocketAddrV4, change: impl FnOnce(&mut Peer)) {
        let mut peers = self.peers.lock();
        if peers.len() >= MAX_PEERS && !peers.contains_key(&addr) {
            let stale: Vec<SocketAddrV4> = peers.keys().take(MAX_PEERS / 4).copied().collect();
            for key in stale {
                peers.remove(&key);
            }
        }
        change(peers.entry(addr).or_default());
    }

    pub fn learn(&self, addr: SocketAddrV4, wire_id: KadId, version: u8) {
        self.update(addr, |peer| {
            if peer.id != Some(wire_id) {
                peer.plain_only = false;
            }
            peer.id = Some(wire_id);
            peer.version = version;
        });
    }

    pub fn went_unanswered(&self, addr: SocketAddrV4) {
        if let Some(peer) = self.peers.lock().get_mut(&addr) {
            peer.plain_only = true;
        }
    }

    pub fn open(&self, datagram: &[u8], from: SocketAddrV4) -> Option<Opened> {
        let by_id = |datagram: &[u8]| {
            let opened = open(datagram, &self.my_id);
            #[cfg(test)]
            self.seen.count(&self.seen.by_id, opened.is_some());
            opened
        };
        let by_key = |datagram: &[u8]| {
            let opened = open(datagram, &self.my_key_for(*from.ip()).to_le_bytes());
            #[cfg(test)]
            self.seen.count(&self.seen.by_key, opened.is_some());
            opened
        };
        let opened = match datagram.first()? & 0x02 {
            0 => by_id(datagram).or_else(|| by_key(datagram)),
            _ => by_key(datagram).or_else(|| by_id(datagram)),
        };
        #[cfg(test)]
        self.seen.count(&self.seen.unreadable, opened.is_none());
        let opened = opened?;
        if opened.sender_key != 0 {
            self.update(from, |peer| peer.their_key = opened.sender_key);
        }
        Some(opened)
    }

    pub fn seal_request(&self, to: SocketAddrV4, payload: &[u8]) -> Option<Vec<u8>> {
        let peer = self.peers.lock().get(&to).copied()?;
        let id = peer
            .id
            .filter(|_| peer.version >= MIN_VERSION && !peer.plain_only)?;
        Some(seal(
            payload,
            Mode::NodeId,
            &id,
            peer.their_key,
            self.my_key_for(*to.ip()),
        ))
    }

    pub fn seal_reply(&self, to: SocketAddrV4, payload: &[u8], their_key: u32) -> Vec<u8> {
        #[cfg(test)]
        self.seen.count(&self.seen.replies, true);
        seal(
            payload,
            Mode::ReceiverKey,
            &their_key.to_le_bytes(),
            their_key,
            self.my_key_for(*to.ip()),
        )
    }
}

#[cfg(test)]
impl Crypt {
    pub fn key_from(&self, addr: SocketAddrV4) -> u32 {
        self.peers
            .lock()
            .get(&addr)
            .map_or(0, |peer| peer.their_key)
    }

    pub fn seals_for(&self, addr: SocketAddrV4) -> bool {
        self.seal_request(addr, &[0xe4, 0x60]).is_some()
    }
}

#[cfg(test)]
pub(super) mod testing {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;

    #[derive(Default)]
    pub struct Seen {
        pub by_id: AtomicUsize,
        pub by_key: AtomicUsize,
        pub replies: AtomicUsize,
        pub unreadable: AtomicUsize,
    }

    impl Seen {
        pub fn count(&self, counter: &AtomicUsize, happened: bool) {
            if happened {
                counter.fetch_add(1, Ordering::Relaxed);
            }
        }

        pub fn read(&self) -> (usize, usize, usize) {
            let get = |counter: &AtomicUsize| counter.load(Ordering::Relaxed);
            (get(&self.by_id), get(&self.by_key), get(&self.replies))
        }
    }

    pub fn seal_for_node(payload: &[u8], wire_id: &KadId, sender_key: u32) -> Vec<u8> {
        seal(payload, Mode::NodeId, wire_id, 0, sender_key)
    }

    pub fn seal_with_key(payload: &[u8], key: u32) -> Vec<u8> {
        seal(
            payload,
            Mode::ReceiverKey,
            &key.to_le_bytes(),
            key,
            0x0bad_f00d,
        )
    }

    pub fn open_with_key(datagram: &[u8], key: u32) -> Option<Opened> {
        open(datagram, &key.to_le_bytes())
    }

    pub fn open_for_node(datagram: &[u8], wire_id: &KadId) -> Option<Opened> {
        open(datagram, wire_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(last: u8) -> SocketAddrV4 {
        SocketAddrV4::new(Ipv4Addr::new(203, 0, 113, last), 4672)
    }

    #[test]
    fn the_stream_cipher_matches_the_published_vectors() {
        for (key, plain, expected) in [
            ("Key", "Plaintext", "bbf316e8d940af0ad3"),
            ("Wiki", "pedia", "1021bf0420"),
            ("Secret", "Attack at dawn", "45a01f645fc35b383552544b9bf5"),
        ] {
            let mut data = plain.as_bytes().to_vec();
            Rc4::new(key.as_bytes()).apply(&mut data);
            assert_eq!(hex::encode(data), expected, "{key}");
        }
    }

    #[test]
    fn a_request_sealed_for_a_node_opens_only_with_that_node_id() {
        let (alice_id, bob_id) = ([7u8; 16], [9u8; 16]);
        let alice = Crypt::new(alice_id);
        let bob = Crypt::new(bob_id);
        assert_eq!(alice.seal_request(addr(2), b"hello"), None);
        alice.learn(addr(2), bob_id, 5);
        assert_eq!(alice.seal_request(addr(2), b"hello"), None);
        alice.learn(addr(2), bob_id, 8);

        let payload = [0xe4, 0x11, 1, 2, 3];
        let sealed = alice.seal_request(addr(2), &payload).unwrap();
        assert_eq!(sealed.len(), payload.len() + HEADER_LEN);
        assert_eq!(sealed[0] & 0x03, 0);
        assert!(!is_plain(&sealed));
        let opened = bob.open(&sealed, addr(1)).unwrap();
        assert_eq!(opened.payload, payload);
        assert_eq!(opened.receiver_key, 0);
        assert_eq!(opened.sender_key, alice.my_key_for(*addr(2).ip()));
        assert_eq!(Crypt::new([8u8; 16]).open(&sealed, addr(1)), None);
    }

    #[test]
    fn a_reply_is_sealed_with_the_key_the_asker_sent_and_names_it_back() {
        let (alice_id, bob_id) = ([7u8; 16], [9u8; 16]);
        let alice = Crypt::new(alice_id);
        let bob = Crypt::new(bob_id);
        alice.learn(addr(2), bob_id, 8);
        let request = alice.seal_request(addr(2), &[0xe4, 0x60]).unwrap();
        let asked = bob.open(&request, addr(1)).unwrap();

        let reply = bob.seal_reply(addr(1), &[0xe4, 0x61, 0x40, 0x12], asked.sender_key);
        assert_eq!(reply[0] & 0x03, 2);
        let answered = alice.open(&reply, addr(2)).unwrap();
        assert_eq!(answered.payload, [0xe4, 0x61, 0x40, 0x12]);
        assert_eq!(answered.receiver_key, asked.sender_key);
        assert_eq!(answered.sender_key, bob.my_key_for(*addr(1).ip()));
        assert_eq!(alice.open(&reply, addr(3)), None, "a key is per address");

        let again = alice.seal_request(addr(2), &[0xe4, 0x60]).unwrap();
        assert_eq!(
            bob.open(&again, addr(1)).unwrap().receiver_key,
            answered.sender_key
        );
    }

    #[test]
    fn plain_packets_and_damaged_ones_are_told_apart() {
        assert!(is_plain(&[0xe4, 0x60]));
        assert!(is_plain(&[0xe5, 1, 2, 3, 4, 5, 6, 7, 8, 9]));
        assert!(is_plain(&[0x10, 1, 2, 3, 4, 5, 6, 7]));
        let bob_id = [9u8; 16];
        let bob = Crypt::new(bob_id);
        let sealed = testing::seal_for_node(&[0xe4, 0x60], &bob_id, 77);
        for cut in 0..=HEADER_LEN {
            assert_eq!(bob.open(&sealed[..cut], addr(1)), None, "{cut}");
        }
        let mut flipped = sealed.clone();
        flipped[4] ^= 1;
        assert_eq!(bob.open(&flipped, addr(1)), None);
        for _ in 0..2000 {
            assert!(!PLAIN_FIRST_BYTES.contains(&marker(Mode::NodeId)));
            assert_eq!(marker(Mode::ReceiverKey) & 0x03, 2);
        }
    }

    #[test]
    fn padding_announced_by_the_sender_is_skipped() {
        let bob_id = [9u8; 16];
        let salt = [0x12, 0x34];
        let mut packet = vec![0x40, salt[0], salt[1]];
        packet.extend_from_slice(&MAGIC.to_le_bytes());
        packet.push(3);
        packet.extend_from_slice(&[0xaa, 0xbb, 0xcc]);
        packet.extend_from_slice(&5u32.to_le_bytes());
        packet.extend_from_slice(&6u32.to_le_bytes());
        packet.extend_from_slice(&[0xe4, 0x60]);
        cipher(&bob_id, &salt).apply(&mut packet[3..]);
        let opened = Crypt::new(bob_id).open(&packet, addr(1)).unwrap();
        assert_eq!(
            (opened.receiver_key, opened.sender_key, opened.payload),
            (5, 6, vec![0xe4, 0x60])
        );
    }

    #[test]
    fn a_node_that_ignores_a_sealed_request_is_asked_in_plain_next_time() {
        let alice = Crypt::new([7u8; 16]);
        alice.learn(addr(2), [9u8; 16], 8);
        assert!(alice.seal_request(addr(2), b"x").is_some());
        alice.went_unanswered(addr(2));
        assert_eq!(alice.seal_request(addr(2), b"x"), None);
        alice.learn(addr(2), [1u8; 16], 8);
        assert!(alice.seal_request(addr(2), b"x").is_some());
        assert_ne!(alice.my_key_for(*addr(2).ip()), 0);
        assert_ne!(
            alice.my_key_for(*addr(2).ip()),
            alice.my_key_for(*addr(3).ip())
        );
    }
}
