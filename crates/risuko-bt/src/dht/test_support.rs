use std::net::IpAddr;

use crate::core::Id20;
use crate::dht::table::{RoutingNode, RoutingTable};

pub(super) fn far_id(first: u8, last: u8) -> Id20 {
    let mut id = [0u8; 20];
    id[0] = first;
    id[19] = last;
    Id20(id)
}

pub(super) fn routed(table: &RoutingTable, id: &Id20) -> Option<RoutingNode> {
    table
        .buckets
        .iter()
        .flat_map(|bucket| bucket.nodes.iter())
        .find(|node| node.id == *id)
        .cloned()
}

pub(super) fn ip(text: &str) -> IpAddr {
    text.parse().unwrap()
}
