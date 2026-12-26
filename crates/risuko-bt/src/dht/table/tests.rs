use std::net::SocketAddr;
use std::time::Instant;

use crate::core::Id20;
use crate::dht::address::{public_dht_endpoint, valid_routing_addr};
use crate::dht::node_id::IdPlan;
use crate::dht::table::{RoutingLiveness, RoutingNode, RoutingTable, BUCKET_SIZE, ROUTING_STALE};
use crate::dht::test_support::{far_id, ip, routed};
use crate::dht::{node_id, K};

#[test]
fn routing_table_inserts_dedupes_and_indexes_distance() {
    let me = Id20::from_slice(&[0u8; 20]).unwrap();
    let mut rt = RoutingTable::new(me);
    let n1 = Id20::from_slice(&[1u8; 20]).unwrap();
    let addr: SocketAddr = "127.0.0.1:1".parse().unwrap();
    rt.add(n1, addr);
    rt.add(n1, addr);
    assert_eq!(rt.len(), 1);
    let n2 = Id20::from_slice(&[2u8; 20]).unwrap();
    rt.add(n2, "127.0.0.2:1".parse().unwrap());
    assert_eq!(rt.len(), 2);
    rt.add(me, addr);
    assert_eq!(rt.len(), 2);
}

#[test]
fn routing_endpoint_validation_rejects_non_routable_addresses() {
    for raw in [
        "0.0.0.0:6881",
        "255.255.255.255:6881",
        "224.0.0.1:6881",
        "127.0.0.1:0",
    ] {
        let addr: SocketAddr = raw.parse().unwrap();
        assert!(!valid_routing_addr(addr), "accepted {raw}");
    }
    assert!(valid_routing_addr("192.0.2.1:6881".parse().unwrap()));
}

#[test]
fn routing_table_caps_bucket_at_k() {
    let me = Id20::from_slice(&[0u8; 20]).unwrap();
    let mut rt = RoutingTable::new(me);
    for i in 1..=20u8 {
        let mut id = [0u8; 20];
        id[0] = 0x80;
        id[19] = i;
        rt.add(
            Id20::from_slice(&id).unwrap(),
            SocketAddr::from(([127, 0, 0, i], 1)),
        );
    }
    assert_eq!(rt.len(), BUCKET_SIZE);
}

#[test]
fn routing_refresh_marks_stale_contacts_before_evicting_them() {
    let me = Id20::from_slice(&[0u8; 20]).unwrap();
    let mut rt = RoutingTable::new(me);
    let mut id = [0u8; 20];
    id[0] = 0x80;
    id[19] = 1;
    rt.add(
        Id20::from_slice(&id).unwrap(),
        "127.0.0.1:6881".parse().unwrap(),
    );
    rt.buckets[0].nodes[0].last_seen = Instant::now() - ROUTING_STALE;

    let first = rt.refresh_stale(Instant::now(), 1);
    assert_eq!(first.len(), 1);
    assert_eq!(
        rt.buckets[0].nodes[0].liveness,
        RoutingLiveness::Questionable
    );

    rt.buckets[0].nodes[0].last_seen = Instant::now() - ROUTING_STALE;
    let second = rt.refresh_stale(Instant::now(), 1);
    assert_eq!(second.len(), 1);
    assert_eq!(rt.buckets[0].nodes[0].liveness, RoutingLiveness::Bad);
    assert!(rt.refresh_stale(Instant::now(), 1).is_empty());
    assert!(rt.snapshot().is_empty());
}

#[test]
fn public_dht_endpoint_rejects_cgnat_and_special_use_ranges() {
    for ip in [
        "0.0.0.1",
        "100.64.0.1",
        "100.127.255.254",
        "100::1",
        "192.0.0.1",
        "192.31.196.1",
        "192.52.193.1",
        "192.88.99.1",
        "192.175.48.1",
        "198.18.0.1",
        "239.255.255.1",
        "240.0.0.1",
    ] {
        assert!(
            !public_dht_endpoint(SocketAddr::new(ip.parse().unwrap(), 6881)),
            "special-use address {ip}"
        );
    }
    assert!(public_dht_endpoint("8.8.8.8:6881".parse().unwrap()));
}

#[test]
fn routing_ignores_hearsay_and_keeps_fresh_nodes_in_full_buckets() {
    let our_id = Id20([0u8; 20]);
    let far = |n: u8| {
        let mut id = [0u8; 20];
        id[0] = 0x80;
        id[19] = n;
        Id20(id)
    };
    let addr = |n: u8| SocketAddr::from(([8, 8, 8, n], 6881));
    let mut table = RoutingTable::new(our_id);
    for n in 1..=BUCKET_SIZE as u8 {
        table.add(far(n), addr(n));
    }
    table.add_with_liveness(far(100), addr(100), RoutingLiveness::Questionable);
    table.add_with_liveness(far(1), addr(200), RoutingLiveness::Questionable);
    table.add(far(101), addr(101));
    let nodes: Vec<_> = table.buckets.iter().flat_map(|b| b.nodes.iter()).collect();
    assert_eq!(nodes.len(), BUCKET_SIZE);
    assert!(nodes.iter().all(|n| n.liveness == RoutingLiveness::Good));
    assert!(nodes.iter().any(|n| n.id == far(1) && n.addr == addr(1)));

    let bucket = table
        .buckets
        .iter_mut()
        .find(|b| !b.nodes.is_empty())
        .unwrap();
    bucket.nodes[0].liveness = RoutingLiveness::Bad;
    let dead = bucket.nodes[0].id;
    table.add_with_liveness(dead, addr(250), RoutingLiveness::Questionable);
    let state = table
        .buckets
        .iter()
        .flat_map(|b| b.nodes.iter())
        .find(|n| n.id == dead)
        .map(|n| n.liveness);
    assert_eq!(state, Some(RoutingLiveness::Bad));
}

#[test]
fn routing_table_keeps_one_node_per_ip_across_buckets() {
    let mut table = RoutingTable::new(Id20([0u8; 20]));
    let host: SocketAddr = "8.8.8.8:6881".parse().unwrap();
    for last in 1..=BUCKET_SIZE as u8 {
        table.add(far_id(0x80, last), host);
    }
    table.add(far_id(0x40, 1), host);
    assert_eq!(table.len(), 1);

    let other: SocketAddr = "9.9.9.9:6881".parse().unwrap();
    table.add(far_id(0x80, 100), other);
    table.add(
        far_id(0x80, 101),
        "[2001:4860:4860::8888]:6881".parse().unwrap(),
    );
    assert_eq!(table.len(), 3);
}

#[test]
fn routing_table_groups_ipv6_contacts_by_prefix() {
    let mut table = RoutingTable::new(Id20([0u8; 20]));
    for last in 1..=4u8 {
        table.add(
            far_id(0x80, last),
            format!("[2001:4860:4860::{last}]:6881").parse().unwrap(),
        );
    }
    assert_eq!(table.len(), 1);
}

#[test]
fn verified_response_from_the_same_endpoint_replaces_the_old_id() {
    let mut table = RoutingTable::new(Id20([0u8; 20]));
    let host: SocketAddr = "8.8.8.8:6881".parse().unwrap();
    table.add(far_id(0x80, 1), host);
    table.add(far_id(0x80, 2), host);
    assert_eq!(table.snapshot(), vec![(far_id(0x80, 2), host)]);
}

#[test]
fn same_ip_on_another_port_does_not_displace_a_good_node() {
    let mut table = RoutingTable::new(Id20([0u8; 20]));
    let first: SocketAddr = "8.8.8.8:6881".parse().unwrap();
    let second: SocketAddr = "8.8.8.8:6882".parse().unwrap();
    table.add(far_id(0x80, 1), first);
    table.add(far_id(0x80, 2), second);
    table.add_with_liveness(far_id(0x80, 3), second, RoutingLiveness::Questionable);
    assert_eq!(table.snapshot(), vec![(far_id(0x80, 1), first)]);
}

#[test]
fn questionable_node_is_replaced_by_a_verified_node_on_the_same_ip() {
    let mut table = RoutingTable::new(Id20([0u8; 20]));
    let first: SocketAddr = "8.8.8.8:6881".parse().unwrap();
    let second: SocketAddr = "8.8.8.8:6882".parse().unwrap();
    table.add_with_liveness(far_id(0x80, 1), first, RoutingLiveness::Questionable);
    table.add(far_id(0x80, 2), second);
    assert_eq!(table.snapshot(), vec![(far_id(0x80, 2), second)]);
}

#[test]
fn good_node_is_not_repointed_to_a_claimant_address() {
    let mut table = RoutingTable::new(Id20([0u8; 20]));
    let real: SocketAddr = "8.8.8.8:6881".parse().unwrap();
    let attacker: SocketAddr = "9.9.9.9:6881".parse().unwrap();
    let victim = far_id(0x80, 1);
    table.add(victim, real);
    table.add(victim, attacker);
    assert_eq!(table.snapshot(), vec![(victim, real)]);

    table.buckets[0].nodes[0].liveness = RoutingLiveness::Bad;
    table.add(victim, attacker);
    assert_eq!(table.snapshot(), vec![(victim, attacker)]);
}

#[test]
fn repeated_failures_demote_a_node_to_questionable_then_bad() {
    let mut table = RoutingTable::new(Id20([0u8; 20]));
    let addr: SocketAddr = "8.8.8.8:6881".parse().unwrap();
    let id = far_id(0x80, 1);
    let target = far_id(0x80, 9);
    table.add(id, addr);
    assert_eq!(table.closest_good_nodes(&target, K).len(), 1);

    table.record_failure(addr);
    assert!(table.closest_good_nodes(&target, K).is_empty());
    assert_eq!(table.closest_nodes(&target, K).len(), 1);

    table.add(id, addr);
    table.record_failure(addr);
    assert_eq!(table.closest_nodes(&target, K).len(), 1);
    table.record_failure(addr);
    assert!(table.closest_nodes(&target, K).is_empty());
    assert!(table.snapshot().is_empty());
}

#[test]
fn idle_buckets_are_refreshed_inside_their_own_range() {
    let our_id = Id20([0x11u8; 20]);
    let mut table = RoutingTable::new(our_id);
    let far = |first: u8, last: u8| {
        let mut distance = [0u8; 20];
        distance[0] = first;
        distance[19] = last;
        our_id.distance(&Id20(distance))
    };
    for last in 1..=BUCKET_SIZE as u8 {
        table.add(far(0x80, last), SocketAddr::from(([8, 8, 8, last], 6881)));
    }
    for last in 1..=BUCKET_SIZE as u8 {
        table.add(far(0x40, last), SocketAddr::from(([9, 9, 9, last], 6881)));
    }
    table.add(far(0x01, 1), SocketAddr::from(([1, 1, 1, 1], 6881)));
    assert!(table.buckets.len() > 2);
    assert_eq!(table.stale_refresh_target(Instant::now()), None);

    let later = Instant::now() + ROUTING_STALE * 2;
    let mut refreshed = Vec::new();
    while let Some(target) = table.stale_refresh_target(later) {
        let distance = our_id.distance(&target);
        let owners: Vec<usize> = table
            .buckets
            .iter()
            .enumerate()
            .filter(|(_, bucket)| bucket.matches(&distance))
            .map(|(idx, _)| idx)
            .collect();
        assert_eq!(owners.len(), 1);
        refreshed.push(owners[0]);
    }
    refreshed.sort_unstable();
    refreshed.dedup();
    assert_eq!(refreshed.len(), table.buckets.len());
}

#[test]
fn refresh_of_the_bucket_holding_our_id_is_a_self_lookup() {
    let our_id = Id20([0x22u8; 20]);
    let mut table = RoutingTable::new(our_id);
    table.buckets[0].last_changed = Instant::now() - ROUTING_STALE;
    assert_eq!(table.stale_refresh_target(Instant::now()), Some(our_id));
    assert_eq!(table.stale_refresh_target(Instant::now()), None);
}

#[test]
fn adding_a_node_marks_its_bucket_as_changed() {
    let mut table = RoutingTable::new(Id20([0u8; 20]));
    let Some(long_ago) = Instant::now().checked_sub(ROUTING_STALE * 2) else {
        return;
    };
    table.buckets[0].last_changed = long_ago;
    table.add(far_id(0x80, 1), "8.8.8.8:6881".parse().unwrap());
    assert_eq!(table.stale_refresh_target(Instant::now()), None);
}

fn id_at_distance(from: &Id20, first: u8, last: u8) -> Id20 {
    let mut distance = [0u8; 20];
    distance[0] = first;
    distance[19] = last;
    from.distance(&Id20(distance))
}

#[test]
fn routing_entries_are_verified_when_the_id_matches_the_source_ip() {
    let mut table = RoutingTable::new(Id20([0u8; 20]));
    let compliant_ip = ip("93.184.216.34");
    let compliant = node_id::generate_node_id(compliant_ip);
    table.add(compliant, SocketAddr::new(compliant_ip, 6881));
    let random = far_id(0x80, 1);
    table.add(random, "8.8.8.8:6881".parse().unwrap());
    let local = far_id(0x80, 2);
    table.add(local, "192.168.1.9:6881".parse().unwrap());

    assert!(routed(&table, &compliant).unwrap().verified);
    assert!(!routed(&table, &random).unwrap().verified);
    assert!(routed(&table, &local).unwrap().verified);
}

fn full_far_bucket(our_id: Id20, liveness: &[RoutingLiveness]) -> (RoutingTable, Vec<Id20>) {
    let mut table = RoutingTable::new(our_id);
    let mut ids = Vec::new();
    for (index, liveness) in liveness.iter().enumerate() {
        let id = id_at_distance(&our_id, 0x80, index as u8 + 1);
        table.add_with_liveness(
            id,
            SocketAddr::from(([8, 8, 8, index as u8 + 1], 6881)),
            *liveness,
        );
        ids.push(id);
    }
    assert_eq!(table.len(), liveness.len());
    (table, ids)
}

fn verified_newcomer() -> (Id20, SocketAddr, Id20) {
    let ip = ip("93.184.216.34");
    let newcomer = node_id::derive_node_id(ip, [7u8; 20]);
    let mut table_id = newcomer.0;
    table_id[0] ^= 0x80;
    (newcomer, SocketAddr::new(ip, 6881), Id20(table_id))
}

#[test]
fn a_verified_newcomer_replaces_the_oldest_unverified_questionable_entry() {
    let (newcomer, addr, our_id) = verified_newcomer();
    let mut states = vec![RoutingLiveness::Good; 4];
    states.extend([RoutingLiveness::Questionable; 4]);
    let (mut table, ids) = full_far_bucket(our_id, &states);

    table.add_with_liveness(newcomer, addr, RoutingLiveness::Questionable);

    assert_eq!(table.len(), BUCKET_SIZE);
    assert!(routed(&table, &newcomer).unwrap().verified);
    assert!(routed(&table, &ids[4]).is_none());
    for id in ids[..4].iter().chain(&ids[5..]) {
        assert!(routed(&table, id).is_some());
    }
}

#[test]
fn an_unverified_newcomer_does_not_replace_a_questionable_entry() {
    let (_, _, our_id) = verified_newcomer();
    let mut states = vec![RoutingLiveness::Good; 4];
    states.extend([RoutingLiveness::Questionable; 4]);
    let (mut table, ids) = full_far_bucket(our_id, &states);

    let stranger = id_at_distance(&our_id, 0x80, 99);
    table.add_with_liveness(
        stranger,
        "9.9.9.9:6881".parse().unwrap(),
        RoutingLiveness::Questionable,
    );

    assert!(routed(&table, &stranger).is_none());
    assert!(ids.iter().all(|id| routed(&table, id).is_some()));
}

#[test]
fn a_verified_newcomer_never_evicts_an_unverified_good_entry() {
    let (newcomer, addr, our_id) = verified_newcomer();
    let (mut table, ids) = full_far_bucket(our_id, &[RoutingLiveness::Good; BUCKET_SIZE]);

    table.add_with_liveness(newcomer, addr, RoutingLiveness::Questionable);

    assert!(routed(&table, &newcomer).is_none());
    assert!(ids.iter().all(|id| routed(&table, id).is_some()));
}

#[test]
fn a_bad_entry_is_replaced_before_any_unverified_questionable_one() {
    let (newcomer, addr, our_id) = verified_newcomer();
    let mut states = vec![RoutingLiveness::Good; 5];
    states.extend([RoutingLiveness::Questionable, RoutingLiveness::Bad]);
    states.push(RoutingLiveness::Questionable);
    let (mut table, ids) = full_far_bucket(our_id, &states);

    table.add_with_liveness(newcomer, addr, RoutingLiveness::Questionable);

    assert!(routed(&table, &ids[6]).is_none());
    assert!(routed(&table, &ids[5]).is_some());
    assert!(routed(&table, &ids[7]).is_some());
    assert!(routed(&table, &newcomer).is_some());
}

#[test]
fn a_good_unverified_newcomer_still_replaces_the_oldest_questionable_entry() {
    let our_id = Id20([0u8; 20]);
    let mut states = vec![RoutingLiveness::Good; 7];
    states.push(RoutingLiveness::Questionable);
    let (mut table, ids) = full_far_bucket(our_id, &states);

    let fresh = id_at_distance(&our_id, 0x80, 99);
    table.add(fresh, "9.9.9.9:6881".parse().unwrap());

    assert!(routed(&table, &ids[7]).is_none());
    assert!(routed(&table, &fresh).is_some());
}

#[test]
fn a_proxied_table_never_follows_an_elected_address() {
    let mut table = RoutingTable::new(Id20([0x10; 20]));
    let plan = table.follow_external_address(
        Some(ip("93.184.216.34")),
        true,
        node_id::MIN_REGENERATION_INTERVAL,
        Instant::now(),
    );
    assert_eq!(plan, IdPlan::Keep);
    assert_eq!(table.our_id, Id20([0x10; 20]));
    assert_eq!(table.id_changed, None);
}

#[test]
fn rebuilding_for_a_new_node_id_keeps_every_node_and_its_state() {
    let mut table = RoutingTable::new(Id20([0x10; 20]));
    let mut expected = Vec::new();
    for index in 0..BUCKET_SIZE as u8 {
        let id = Id20([0x20 + index; 20]);
        let addr = SocketAddr::from(([8, 8, 8, index + 1], 6881));
        if index % 2 == 0 {
            table.add(id, addr);
        } else {
            table.add_with_liveness(id, addr, RoutingLiveness::Questionable);
        }
        expected.push(id);
    }
    table.record_failure(SocketAddr::from(([8, 8, 8, 2], 6881)));
    let before: Vec<RoutingNode> = expected
        .iter()
        .map(|id| routed(&table, id).unwrap())
        .collect();

    let elected = ip("93.184.216.34");
    let plan = table.follow_external_address(
        Some(elected),
        false,
        node_id::MIN_REGENERATION_INTERVAL,
        Instant::now(),
    );
    assert!(matches!(plan, IdPlan::Replace(_)));

    assert_eq!(table.len(), BUCKET_SIZE);
    for old in before {
        let node = routed(&table, &old.id).expect("node survives the rebuild");
        assert_eq!(node.addr, old.addr);
        assert_eq!(node.liveness, old.liveness);
        assert_eq!(node.failures, old.failures);
        assert_eq!(node.last_seen, old.last_seen);
        assert_eq!(node.verified, old.verified);
    }
    let probe = id_at_distance(&table.our_id, 0x80, 1);
    table.add(probe, "9.9.9.9:6881".parse().unwrap());
    assert!(routed(&table, &probe).is_some());
}

#[test]
fn a_rebuild_drops_bad_nodes_and_never_files_a_node_under_our_own_id() {
    let mut table = RoutingTable::new(Id20([0x10; 20]));
    let dead = Id20([0x21; 20]);
    let new_id = Id20([0x31; 20]);
    table.add(Id20([0x20; 20]), "8.8.8.1:6881".parse().unwrap());
    table.add(dead, "8.8.8.2:6881".parse().unwrap());
    table.add(new_id, "8.8.8.3:6881".parse().unwrap());
    let dead_addr: SocketAddr = "8.8.8.2:6881".parse().unwrap();
    table.record_failure(dead_addr);
    table.record_failure(dead_addr);

    table.set_node_id(new_id, Instant::now());

    assert_eq!(table.len(), 1);
    assert!(routed(&table, &dead).is_none());
    assert!(routed(&table, &new_id).is_none());
}

#[test]
fn a_rebuild_keeps_good_nodes_ahead_of_questionable_ones_when_a_bucket_overflows() {
    let mut table = RoutingTable::new(Id20([0u8; 20]));
    let mut good = Vec::new();
    let mut doubtful = Vec::new();
    for index in 1..=12u8 {
        let id = far_id(index, 0);
        let addr = SocketAddr::from(([8, 8, 8, index], 6881));
        if index <= 6 {
            table.add(id, addr);
            good.push(id);
        } else {
            table.add_with_liveness(id, addr, RoutingLiveness::Questionable);
            doubtful.push(id);
        }
    }
    assert_eq!(table.len(), 12);

    table.set_node_id(Id20([0xff; 20]), Instant::now());

    assert_eq!(table.len(), BUCKET_SIZE);
    assert!(good.iter().all(|id| routed(&table, id).is_some()));
    assert_eq!(
        doubtful
            .iter()
            .filter(|id| routed(&table, id).is_some())
            .count(),
        2
    );
}
