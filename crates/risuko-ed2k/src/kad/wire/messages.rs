use std::net::{Ipv4Addr, SocketAddrV4};

use super::tags::{decode_tags, encode_tags, tag_uint};
use super::{id_to_wire, Cursor, KadPacket, KadTag, WireError, TAG_SOURCE_IP, TAG_SOURCE_PORT};
use super::{TAG_SOURCE_TYPE, TAG_SOURCE_UDP_PORT};
use crate::kad::routing::{Contact, KadId};

pub(crate) const OP_BOOTSTRAP_REQ: u8 = 0x01;
pub(crate) const OP_BOOTSTRAP_RES: u8 = 0x09;
pub(crate) const OP_HELLO_REQ: u8 = 0x11;
pub(crate) const OP_HELLO_RES: u8 = 0x19;
pub(crate) const OP_HELLO_RES_ACK: u8 = 0x22;
pub(crate) const OP_ROUTING_REQ: u8 = 0x21;
pub(crate) const OP_ROUTING_RES: u8 = 0x29;
pub(crate) const OP_SEARCH_SOURCE_REQ: u8 = 0x34;
pub(crate) const OP_SEARCH_RES: u8 = 0x3b;
pub(crate) const OP_PUBLISH_SOURCE_REQ: u8 = 0x44;
pub(crate) const OP_PUBLISH_RES: u8 = 0x4b;
pub(crate) const OP_PING: u8 = 0x60;
pub(crate) const OP_PONG: u8 = 0x61;

const MAX_BOOTSTRAP_CONTACTS: usize = 64;
const MAX_ROUTING_RESPONSE_CONTACTS: usize = 32;
const MAX_SOURCE_RECORDS: usize = 300;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KadWireContact {
    pub id: KadId,
    pub ip: Ipv4Addr,
    pub udp_port: u16,
    pub tcp_port: u16,
    pub version: u8,
}

impl KadWireContact {
    pub fn to_contact(&self) -> Contact {
        Contact::new(
            self.id,
            SocketAddrV4::new(self.ip, self.udp_port),
            self.tcp_port,
            self.version,
        )
    }

    fn read(cursor: &mut Cursor<'_>) -> Result<Self, WireError> {
        Ok(Self {
            id: cursor.id("contact id")?,
            ip: Ipv4Addr::from(cursor.u32("contact ip")?.to_be_bytes()),
            udp_port: cursor.u16("contact udp port")?,
            tcp_port: cursor.u16("contact tcp port")?,
            version: cursor.u8("contact version")?,
        })
    }

    fn write(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&id_to_wire(&self.id));
        out.extend_from_slice(&u32::from_be_bytes(self.ip.octets()).to_le_bytes());
        out.extend_from_slice(&self.udp_port.to_le_bytes());
        out.extend_from_slice(&self.tcp_port.to_le_bytes());
        out.push(self.version);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KadSourceRecord {
    pub id: KadId,
    pub tags: Vec<KadTag>,
}

impl KadSourceRecord {
    // where the source takes connections, for the two types that take them directly
    pub fn direct_addr(&self) -> Option<SocketAddrV4> {
        if !matches!(tag_uint(&self.tags, TAG_SOURCE_TYPE)?, 1 | 4) {
            return None;
        }
        let ip = u32::try_from(tag_uint(&self.tags, TAG_SOURCE_IP)?).ok()?;
        let port = u16::try_from(tag_uint(&self.tags, TAG_SOURCE_PORT)?).ok()?;
        Some(SocketAddrV4::new(Ipv4Addr::from(ip.to_be_bytes()), port))
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Hello {
    pub id: KadId,
    pub tcp_port: u16,
    pub version: u8,
    pub tags: Vec<KadTag>,
}

fn hello(opcode: u8, node_id: &KadId, udp_port: u16, tcp_port: u16, version: u8) -> KadPacket {
    let mut payload = id_to_wire(node_id).to_vec();
    payload.extend_from_slice(&tcp_port.to_le_bytes());
    payload.push(version);
    encode_tags(
        &mut payload,
        &[KadTag::uint(TAG_SOURCE_UDP_PORT, u64::from(udp_port))],
    );
    KadPacket::new(opcode, payload)
}

pub(crate) fn build_hello_request(
    node_id: &KadId,
    udp_port: u16,
    tcp_port: u16,
    version: u8,
) -> KadPacket {
    hello(OP_HELLO_REQ, node_id, udp_port, tcp_port, version)
}

pub(crate) fn build_hello_response(
    node_id: &KadId,
    udp_port: u16,
    tcp_port: u16,
    version: u8,
) -> KadPacket {
    hello(OP_HELLO_RES, node_id, udp_port, tcp_port, version)
}

pub(crate) fn parse_hello(payload: &[u8]) -> Result<Hello, WireError> {
    let mut cursor = Cursor(payload);
    let hello = Hello {
        id: cursor.id("hello node id")?,
        tcp_port: cursor.u16("hello tcp port")?,
        version: cursor.u8("hello version")?,
        tags: decode_tags(&mut cursor)?,
    };
    cursor.finish("hello trailing bytes")?;
    Ok(hello)
}

pub(crate) fn build_hello_ack(node_id: &KadId) -> KadPacket {
    let mut payload = id_to_wire(node_id).to_vec();
    payload.push(0);
    KadPacket::new(OP_HELLO_RES_ACK, payload)
}

pub(crate) fn build_bootstrap_request() -> KadPacket {
    KadPacket::new(OP_BOOTSTRAP_REQ, Vec::new())
}

pub(crate) fn build_bootstrap_response(
    node_id: &KadId,
    tcp_port: u16,
    version: u8,
    contacts: &[KadWireContact],
) -> KadPacket {
    let mut payload = id_to_wire(node_id).to_vec();
    payload.extend_from_slice(&tcp_port.to_le_bytes());
    payload.push(version);
    let contacts = &contacts[..contacts.len().min(MAX_BOOTSTRAP_CONTACTS)];
    payload.extend_from_slice(&(contacts.len() as u16).to_le_bytes());
    for contact in contacts {
        contact.write(&mut payload);
    }
    KadPacket::new(OP_BOOTSTRAP_RES, payload)
}

// the answering node, its address not yet known, and the contacts it passes on
pub(crate) fn parse_bootstrap_response(
    payload: &[u8],
) -> Result<(KadWireContact, Vec<KadWireContact>), WireError> {
    let mut cursor = Cursor(payload);
    let sender = KadWireContact {
        id: cursor.id("bootstrap node id")?,
        ip: Ipv4Addr::UNSPECIFIED,
        udp_port: 0,
        tcp_port: cursor.u16("bootstrap tcp port")?,
        version: cursor.u8("bootstrap version")?,
    };
    let count = usize::from(cursor.u16("bootstrap contact count")?);
    if count > MAX_BOOTSTRAP_CONTACTS {
        return Err(WireError::InvalidCount {
            context: "bootstrap contact",
            count,
        });
    }
    let contacts = (0..count)
        .map(|_| KadWireContact::read(&mut cursor))
        .collect::<Result<_, _>>()?;
    cursor.finish("bootstrap response trailing bytes")?;
    Ok((sender, contacts))
}

pub(crate) fn build_routing_request(kind: u8, target: &KadId, receiver: &KadId) -> KadPacket {
    let mut payload = vec![kind & 0x1f];
    payload.extend_from_slice(&id_to_wire(target));
    payload.extend_from_slice(&id_to_wire(receiver));
    KadPacket::new(OP_ROUTING_REQ, payload)
}

pub(crate) fn parse_routing_request(payload: &[u8]) -> Result<(u8, KadId, KadId), WireError> {
    let mut cursor = Cursor(payload);
    let kind = cursor.u8("routing request kind")? & 0x1f;
    let target = cursor.id("routing request target")?;
    let receiver = cursor.id("routing request receiver")?;
    cursor.finish("routing request trailing bytes")?;
    Ok((kind, target, receiver))
}

pub(crate) fn build_routing_response(target: &KadId, contacts: &[KadWireContact]) -> KadPacket {
    let mut payload = id_to_wire(target).to_vec();
    let contacts = &contacts[..contacts.len().min(MAX_ROUTING_RESPONSE_CONTACTS)];
    payload.push(contacts.len() as u8);
    for contact in contacts {
        contact.write(&mut payload);
    }
    KadPacket::new(OP_ROUTING_RES, payload)
}

pub(crate) fn parse_routing_response(
    payload: &[u8],
    max_contacts: usize,
) -> Result<(KadId, Vec<KadWireContact>), WireError> {
    let mut cursor = Cursor(payload);
    let target = cursor.id("routing target")?;
    let count = usize::from(cursor.u8("routing contact count")?);
    if count > max_contacts.min(MAX_ROUTING_RESPONSE_CONTACTS) {
        return Err(WireError::InvalidCount {
            context: "routing contact",
            count,
        });
    }
    let contacts = (0..count)
        .map(|_| KadWireContact::read(&mut cursor))
        .collect::<Result<_, _>>()?;
    cursor.finish("routing response trailing bytes")?;
    Ok((target, contacts))
}

pub(crate) fn build_source_search_request(
    file_hash: &KadId,
    file_size: u64,
    start: u16,
) -> KadPacket {
    let mut payload = id_to_wire(file_hash).to_vec();
    payload.extend_from_slice(&(start & 0x7fff).to_le_bytes());
    payload.extend_from_slice(&file_size.to_le_bytes());
    KadPacket::new(OP_SEARCH_SOURCE_REQ, payload)
}

pub(crate) fn parse_source_search_response(
    payload: &[u8],
) -> Result<(KadId, Vec<KadSourceRecord>), WireError> {
    let mut cursor = Cursor(payload);
    let target = cursor.id("source response target")?;
    let count = usize::from(cursor.u16("source response count")?);
    if count > MAX_SOURCE_RECORDS {
        return Err(WireError::InvalidCount {
            context: "source response",
            count,
        });
    }
    let sources = (0..count)
        .map(|_| {
            Ok(KadSourceRecord {
                id: cursor.id("source id")?,
                tags: decode_tags(&mut cursor)?,
            })
        })
        .collect::<Result<_, _>>()?;
    cursor.finish("source response trailing bytes")?;
    Ok((target, sources))
}

pub(crate) fn build_publish_source_request(
    file_hash: &KadId,
    source_id: &KadId,
    tags: &[KadTag],
) -> KadPacket {
    let mut payload = id_to_wire(file_hash).to_vec();
    payload.extend_from_slice(&id_to_wire(source_id));
    encode_tags(&mut payload, tags);
    KadPacket::new(OP_PUBLISH_SOURCE_REQ, payload)
}

pub(crate) fn parse_publish_response(payload: &[u8]) -> Result<KadId, WireError> {
    Cursor(payload).id("publish response target")
}

pub(crate) fn build_ping() -> KadPacket {
    KadPacket::new(OP_PING, Vec::new())
}

pub(crate) fn build_pong(observed_port: u16) -> KadPacket {
    KadPacket::new(OP_PONG, observed_port.to_le_bytes().to_vec())
}

pub(crate) fn parse_pong(payload: &[u8]) -> Result<u16, WireError> {
    let mut cursor = Cursor(payload);
    let observed_port = cursor.u16("pong UDP port")?;
    cursor.finish("pong trailing bytes")?;
    Ok(observed_port)
}

// what only other nodes send us, for tests that play them
#[cfg(test)]
pub(crate) fn build_source_search_response(
    target: &KadId,
    sources: &[KadSourceRecord],
) -> KadPacket {
    let mut payload = id_to_wire(target).to_vec();
    payload.extend_from_slice(&(sources.len() as u16).to_le_bytes());
    for source in sources {
        payload.extend_from_slice(&id_to_wire(&source.id));
        encode_tags(&mut payload, &source.tags);
    }
    KadPacket::new(OP_SEARCH_RES, payload)
}

#[cfg(test)]
pub(crate) fn parse_source_search_request(payload: &[u8]) -> Result<(KadId, u16, u64), WireError> {
    let mut cursor = Cursor(payload);
    let request = (
        cursor.id("source request target")?,
        cursor.u16("source request start position")? & 0x7fff,
        cursor.u64("source request size")?,
    );
    cursor.finish("source request trailing bytes")?;
    Ok(request)
}

#[cfg(test)]
pub(crate) fn parse_publish_source_request(
    payload: &[u8],
) -> Result<(KadId, KadId, Vec<KadTag>), WireError> {
    let mut cursor = Cursor(payload);
    let request = (
        cursor.id("publish target")?,
        cursor.id("publish source id")?,
        decode_tags(&mut cursor)?,
    );
    cursor.finish("publish request trailing bytes")?;
    Ok(request)
}
