use std::net::{Ipv4Addr, Ipv6Addr};

use crate::upnp::MapProto;

pub(super) const PCP_VERSION: u8 = 2;
pub(super) const NATPMP_VERSION: u8 = 0;
const PCP_OPCODE_MAP: u8 = 1;
pub(super) const NATPMP_OPCODE_EXTERNAL: u8 = 0;
pub(super) const RESPONSE_BIT: u8 = 0x80;
const PCP_HEADER_LEN: usize = 24;
pub(super) const PCP_MAP_LEN: usize = PCP_HEADER_LEN + 36;
const NATPMP_MAP_RESPONSE_LEN: usize = 16;
const NATPMP_EXTERNAL_RESPONSE_LEN: usize = 12;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Granted {
    pub(super) external_port: u16,
    pub(super) lifetime: u32,
    pub(super) external_ip: Option<Ipv4Addr>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Reply {
    Granted(Granted),
    Refused(u16),
    Downgrade,
}

pub(super) fn proto_number(proto: MapProto) -> u8 {
    match proto {
        MapProto::Tcp => 6,
        MapProto::Udp => 17,
    }
}

pub(super) fn natpmp_opcode(proto: MapProto) -> u8 {
    match proto {
        MapProto::Udp => 1,
        MapProto::Tcp => 2,
    }
}

pub(super) fn pcp_map_request(
    nonce: &[u8; 12],
    proto: MapProto,
    port: u16,
    client: Ipv4Addr,
    lifetime: u32,
) -> [u8; PCP_MAP_LEN] {
    let mut buf = [0u8; PCP_MAP_LEN];
    buf[0] = PCP_VERSION;
    buf[1] = PCP_OPCODE_MAP;
    buf[4..8].copy_from_slice(&lifetime.to_be_bytes());
    buf[8..24].copy_from_slice(&client.to_ipv6_mapped().octets());
    buf[24..36].copy_from_slice(nonce);
    buf[36] = proto_number(proto);
    buf[40..42].copy_from_slice(&port.to_be_bytes());
    let suggested = if lifetime == 0 { 0 } else { port };
    buf[42..44].copy_from_slice(&suggested.to_be_bytes());
    buf[44..60].copy_from_slice(&Ipv4Addr::UNSPECIFIED.to_ipv6_mapped().octets());
    buf
}

pub(super) fn parse_pcp_map_response(
    buf: &[u8],
    nonce: &[u8; 12],
    proto: MapProto,
    port: u16,
) -> Option<Reply> {
    if buf.first() == Some(&NATPMP_VERSION) && buf.len() >= 4 {
        return Some(Reply::Downgrade);
    }
    if buf.len() < PCP_MAP_LEN
        || buf[0] != PCP_VERSION
        || buf[1] != (RESPONSE_BIT | PCP_OPCODE_MAP)
        || &buf[24..36] != nonce
    {
        return None;
    }
    let result = buf[3];
    if result != 0 {
        return Some(Reply::Refused(result.into()));
    }
    if buf[36] != proto_number(proto) || buf[40..42] != port.to_be_bytes() {
        return None;
    }
    let lifetime = u32::from_be_bytes(buf[4..8].try_into().ok()?);
    let external_port = u16::from_be_bytes([buf[42], buf[43]]);
    let external_ip = Ipv6Addr::from(<[u8; 16]>::try_from(&buf[44..60]).ok()?).to_ipv4_mapped();
    Some(Reply::Granted(Granted {
        external_port,
        lifetime,
        external_ip,
    }))
}

pub(super) fn natpmp_map_request(
    proto: MapProto,
    port: u16,
    external_port: u16,
    lifetime: u32,
) -> [u8; 12] {
    let mut buf = [0u8; 12];
    buf[0] = NATPMP_VERSION;
    buf[1] = natpmp_opcode(proto);
    buf[4..6].copy_from_slice(&port.to_be_bytes());
    buf[6..8].copy_from_slice(&external_port.to_be_bytes());
    buf[8..12].copy_from_slice(&lifetime.to_be_bytes());
    buf
}

pub(super) fn parse_natpmp_map_response(buf: &[u8], proto: MapProto, port: u16) -> Option<Reply> {
    if buf.len() < 4 || buf[0] != NATPMP_VERSION || buf[1] != RESPONSE_BIT | natpmp_opcode(proto) {
        return None;
    }
    let result = u16::from_be_bytes([buf[2], buf[3]]);
    if result != 0 {
        return Some(Reply::Refused(result));
    }
    if buf.len() < NATPMP_MAP_RESPONSE_LEN || buf[8..10] != port.to_be_bytes() {
        return None;
    }
    Some(Reply::Granted(Granted {
        external_port: u16::from_be_bytes([buf[10], buf[11]]),
        lifetime: u32::from_be_bytes(buf[12..16].try_into().ok()?),
        external_ip: None,
    }))
}

pub(super) fn parse_natpmp_external_response(buf: &[u8]) -> Option<Option<Ipv4Addr>> {
    if buf.len() < 4 || buf[0] != NATPMP_VERSION || buf[1] != RESPONSE_BIT | NATPMP_OPCODE_EXTERNAL
    {
        return None;
    }
    if u16::from_be_bytes([buf[2], buf[3]]) != 0 {
        return Some(None);
    }
    if buf.len() < NATPMP_EXTERNAL_RESPONSE_LEN {
        return None;
    }
    Some(Some(Ipv4Addr::new(buf[8], buf[9], buf[10], buf[11])))
}
