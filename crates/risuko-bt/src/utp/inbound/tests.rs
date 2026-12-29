use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use tokio::sync::mpsc;

use super::*;

fn gate_ip(i: usize) -> IpAddr {
    IpAddr::from([10, 0, (i / 250) as u8, (i % 250) as u8 + 1])
}

fn gate_key(ip: IpAddr, id: u16) -> ConnKey {
    (SocketAddr::new(ip, 6881), id)
}

fn admit_one(
    gate: &Arc<InboundGate>,
    entries: &mut Entries,
    tx: &mpsc::Sender<UtpStream>,
    ip: IpAddr,
    id: u16,
) -> Option<Inbound> {
    let key = gate_key(ip, id);
    let (registration, _) = Registration::new(false);
    let inbound = gate.admit(tx, key, &registration.token, entries)?;
    entries.insert(key, registration);
    Some(inbound)
}

#[tokio::test]
async fn a_full_half_open_pool_evicts_the_oldest_instead_of_refusing_new_syns() {
    let gate = InboundGate::new();
    let (tx, _rx) = mpsc::channel(1);
    let mut registry = Entries::new();
    let mut held: Vec<_> = (0..MAX_PENDING_INBOUND)
        .map(|i| {
            admit_one(&gate, &mut registry, &tx, gate_ip(i), i as u16)
                .expect("room for another source")
        })
        .collect();
    assert_eq!(gate.pending.in_use(), MAX_PENDING_INBOUND);

    let newcomer_ip = gate_ip(MAX_PENDING_INBOUND);
    let newcomer = admit_one(&gate, &mut registry, &tx, newcomer_ip, 9999)
        .expect("a new SYN must displace the oldest half-open connection");
    assert!(!registry.contains_key(&gate_key(gate_ip(0), 0)));
    assert!(registry.contains_key(&gate_key(gate_ip(1), 1)));
    assert!(registry.contains_key(&gate_key(newcomer_ip, 9999)));
    assert_eq!(gate.pending.in_use(), MAX_PENDING_INBOUND);
    assert_eq!(gate.half_open.lock().entries.len(), MAX_PENDING_INBOUND);

    held.remove(0);
    assert_eq!(gate.pending.in_use(), MAX_PENDING_INBOUND);
    held.pop();
    assert_eq!(gate.pending.in_use(), MAX_PENDING_INBOUND - 1);
    drop(held);
    drop(newcomer);
    assert_eq!(gate.pending.in_use(), 0);
    assert!(gate.half_open.lock().entries.is_empty());
}

#[tokio::test]
async fn a_source_over_its_own_share_cannot_evict_other_half_open_connections() {
    let gate = InboundGate::new();
    let (tx, _rx) = mpsc::channel(1);
    let mut registry = Entries::new();
    let noisy = gate_ip(0);
    let mut held = Vec::new();
    for id in 0..MAX_PENDING_INBOUND_PER_IP as u16 {
        held.push(admit_one(&gate, &mut registry, &tx, noisy, id).unwrap());
    }
    for i in 1..=MAX_PENDING_INBOUND - MAX_PENDING_INBOUND_PER_IP {
        held.push(admit_one(&gate, &mut registry, &tx, gate_ip(i), 1000 + i as u16).unwrap());
    }
    assert_eq!(gate.pending.in_use(), MAX_PENDING_INBOUND);
    let before = registry.len();
    assert!(admit_one(&gate, &mut registry, &tx, noisy, 5000).is_none());
    assert_eq!(registry.len(), before);
    assert_eq!(gate.pending.in_use(), MAX_PENDING_INBOUND);
}

#[tokio::test]
async fn half_open_connections_from_one_ipv6_prefix_share_one_source_share() {
    let gate = InboundGate::new();
    let (tx, _rx) = mpsc::channel(1);
    let mut registry = Entries::new();
    let in_prefix = |i: usize| -> IpAddr {
        format!("2001:db8:7:9:{:x}::{:x}", i + 1, i + 1)
            .parse()
            .unwrap()
    };
    let mut held = Vec::new();
    for i in 0..MAX_PENDING_INBOUND_PER_IP {
        let admitted = admit_one(&gate, &mut registry, &tx, in_prefix(i), i as u16);
        held.push(admitted.expect("room for another address in the prefix"));
    }
    let last = MAX_PENDING_INBOUND_PER_IP;
    assert!(admit_one(&gate, &mut registry, &tx, in_prefix(last), last as u16).is_none());
    assert_eq!(gate.pending.in_use(), MAX_PENDING_INBOUND_PER_IP);
    let other_prefix: IpAddr = "2001:db8:7:a::1".parse().unwrap();
    assert!(admit_one(&gate, &mut registry, &tx, other_prefix, 4000).is_some());
}

#[test]
fn live_connections_from_one_ipv6_prefix_share_one_source_share() {
    let gate = InboundGate::new();
    let in_prefix = |i: usize| -> IpAddr {
        format!("2001:db8:7:9:{:x}::{:x}", i + 1, i + 1)
            .parse()
            .unwrap()
    };
    let held: Vec<_> = (0..MAX_LIVE_INBOUND_PER_IP)
        .map(|i| {
            gate.live
                .try_acquire(in_prefix(i))
                .expect("room in the prefix")
        })
        .collect();
    assert!(gate
        .live
        .try_acquire(in_prefix(MAX_LIVE_INBOUND_PER_IP))
        .is_none());
    assert!(gate
        .live
        .try_acquire("2001:db8:7:a::1".parse().unwrap())
        .is_some());
    drop(held);
}
