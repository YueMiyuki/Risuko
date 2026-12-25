use std::net::{Ipv4Addr, SocketAddrV4};

use super::tags::decode_tags;
use super::*;

fn contacts_of(payload: &[u8]) -> (KadId, Vec<KadWireContact>) {
    parse_routing_response(payload, 32).unwrap()
}

fn sources_of(payload: &[u8]) -> (KadId, Vec<KadSourceRecord>) {
    parse_source_search_response(payload).unwrap()
}

fn decode_all(payload: &[u8]) -> Result<Vec<KadTag>, WireError> {
    let mut cursor = Cursor(payload);
    let tags = decode_tags(&mut cursor)?;
    cursor.finish("test tags")?;
    Ok(tags)
}

fn id(value: u8) -> KadId {
    [value; 16]
}

#[test]
fn packet_rejects_compressed_and_oversized_datagrams() {
    assert!(KadPacket::decode(&[KAD_PROTOCOL_COMPRESSED, OP_PING, 0x78]).is_err());
    let mut data = vec![KAD_PROTOCOL, OP_PING];
    data.resize(MAX_DATAGRAM_SIZE + 1, 0);
    assert!(matches!(
        KadPacket::decode(&data),
        Err(WireError::TooLarge(_))
    ));
}

fn zlib(opcode: u8, data: &[u8]) -> Vec<u8> {
    use std::io::Write;
    let mut enc = flate2::write::ZlibEncoder::new(
        vec![KAD_PROTOCOL_COMPRESSED, opcode],
        flate2::Compression::fast(),
    );
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

#[test]
fn compressed_packet_is_inflated_and_bombs_are_rejected() {
    let packet = KadPacket::decode(&zlib(OP_SEARCH_RES, &[0xab; 300])).unwrap();
    assert_eq!(packet.opcode, OP_SEARCH_RES);
    assert_eq!(packet.payload, vec![0xab; 300]);

    let bomb = zlib(OP_SEARCH_RES, &vec![0u8; MAX_INFLATED_SIZE + 10]);
    assert!(bomb.len() < MAX_DATAGRAM_SIZE);
    assert!(matches!(
        KadPacket::decode(&bomb),
        Err(WireError::TooLarge(_))
    ));
    assert!(KadPacket::decode(&zlib(OP_PING, &[]))
        .unwrap()
        .payload
        .is_empty());
}

#[test]
fn source_request_uses_little_endian_fields() {
    let packet = build_source_search_request(&id(0x11), 0x0102_0304_0506_0708, 0x1234);
    assert_eq!(packet.encode()[..2], [KAD_PROTOCOL, OP_SEARCH_SOURCE_REQ]);
    assert_eq!(&packet.payload[16..18], &[0x34, 0x12]);
    assert_eq!(&packet.payload[18..26], &[8, 7, 6, 5, 4, 3, 2, 1]);
    assert_eq!(
        parse_source_search_request(&packet.payload).unwrap(),
        (id(0x11), 0x1234, 0x0102_0304_0506_0708)
    );
}

#[test]
fn kad_id_fields_reverse_each_little_endian_u32_chunk_on_wire() {
    let canonical: KadId = [
        0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e, 0x0f,
        0x10,
    ];
    let wire = [
        0x04, 0x03, 0x02, 0x01, 0x08, 0x07, 0x06, 0x05, 0x0c, 0x0b, 0x0a, 0x09, 0x10, 0x0f, 0x0e,
        0x0d,
    ];

    let hello = build_hello_request(&canonical, 4672, 4662, 8);
    assert_eq!(&hello.payload[..16], &wire);
    assert_eq!(parse_hello(&hello.payload).unwrap().id, canonical);

    let routing = build_routing_request(0, &canonical, &canonical);
    assert_eq!(&routing.payload[1..17], &wire);
    assert_eq!(&routing.payload[17..33], &wire);
    assert_eq!(
        parse_routing_request(&routing.payload).unwrap(),
        (0, canonical, canonical)
    );

    let source_request = build_source_search_request(&canonical, 42, 0);
    assert_eq!(&source_request.payload[..16], &wire);
    assert_eq!(
        parse_source_search_request(&source_request.payload)
            .unwrap()
            .0,
        canonical
    );

    let mut bootstrap = Vec::new();
    bootstrap.extend_from_slice(&wire);
    bootstrap.extend_from_slice(&4662u16.to_le_bytes());
    bootstrap.push(8);
    bootstrap.extend_from_slice(&0u16.to_le_bytes());
    assert_eq!(
        parse_bootstrap_response(&bootstrap).unwrap().0.id,
        canonical
    );

    let source = KadSourceRecord {
        id: canonical,
        tags: Vec::new(),
    };
    let response = build_source_search_response(&canonical, &[source]);
    assert_eq!(&response.payload[..16], &wire);
    assert_eq!(&response.payload[16..18], &[1, 0]);
    assert_eq!(&response.payload[18..34], &wire);
    let (target, sources) = sources_of(&response.payload);
    assert_eq!(target, canonical);
    assert_eq!(sources[0].id, canonical);
}

#[test]
fn routing_contacts_reverse_ids_without_reversing_ipv4_octets() {
    let canonical: KadId = [
        0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80, 0x90, 0xa0, 0xb0, 0xc0, 0xd0, 0xe0, 0xf0,
        0xff,
    ];
    let contact = KadWireContact {
        id: canonical,
        ip: Ipv4Addr::new(1, 2, 3, 4),
        udp_port: 4672,
        tcp_port: 4662,
        version: 8,
    };
    let packet = build_routing_response(&canonical, std::slice::from_ref(&contact));
    assert_eq!(&packet.payload[..16], &id_to_wire(&canonical));
    assert_eq!(&packet.payload[17..33], &id_to_wire(&canonical));
    let (target, contacts) = contacts_of(&packet.payload);
    assert_eq!(target, canonical);
    assert_eq!(contacts[0], contact);
    assert_eq!(contacts[0].ip, Ipv4Addr::new(1, 2, 3, 4));
}

#[test]
fn routing_contact_round_trip() {
    let contact = KadWireContact {
        id: id(7),
        ip: Ipv4Addr::new(1, 2, 3, 4),
        udp_port: 4672,
        tcp_port: 4662,
        version: 8,
    };
    let packet = build_routing_response(&id(9), std::slice::from_ref(&contact));
    assert_eq!(contacts_of(&packet.payload), (id(9), vec![contact]));
}

#[test]
fn kad_contact_ip_uses_a_little_endian_host_order_scalar() {
    let mut payload = Vec::new();
    payload.extend_from_slice(&id(9));
    payload.push(1);
    payload.extend_from_slice(&id(7));
    payload.extend_from_slice(&[4, 3, 2, 1]);
    payload.extend_from_slice(&4672u16.to_le_bytes());
    payload.extend_from_slice(&4662u16.to_le_bytes());
    payload.push(8);
    assert_eq!(contacts_of(&payload).1[0].ip, Ipv4Addr::new(1, 2, 3, 4));
}

#[test]
fn bootstrap_and_hello_layouts_round_trip() {
    let contact = KadWireContact {
        id: id(2),
        ip: Ipv4Addr::new(9, 8, 7, 6),
        udp_port: 4672,
        tcp_port: 4662,
        version: 8,
    };
    let mut bootstrap = Vec::new();
    bootstrap.extend_from_slice(&id(1));
    bootstrap.extend_from_slice(&4662u16.to_le_bytes());
    bootstrap.push(8);
    bootstrap.extend_from_slice(&1u16.to_le_bytes());
    let routing = build_routing_response(&id(9), std::slice::from_ref(&contact));
    bootstrap.extend_from_slice(&routing.payload[17..]);
    let (sender, contacts) = parse_bootstrap_response(&bootstrap).unwrap();
    assert_eq!(sender.id, id(1));
    assert_eq!(sender.tcp_port, 4662);
    assert_eq!(contacts, vec![contact]);

    let hello = build_hello_request(&id(3), 4672, 4662, 8);
    assert_eq!(
        &hello.payload[19..],
        &[1, TAGTYPE_UINT16, 1, 0, TAG_SOURCE_UDP_PORT, 0x40, 0x12,]
    );
    let parsed = parse_hello(&hello.payload).unwrap();
    assert_eq!(parsed.id, id(3));
    assert_eq!((parsed.tcp_port, parsed.version), (4662, 8));
    assert_eq!(tag_uint(&parsed.tags, TAG_SOURCE_UDP_PORT), Some(4672));
}

fn record(tags: Vec<KadTag>) -> Option<SocketAddrV4> {
    let record = KadSourceRecord { id: id(7), tags };
    let response = build_source_search_response(&id(9), &[record]);
    sources_of(&response.payload).1[0].direct_addr()
}

#[test]
fn a_direct_source_needs_one_plain_number_for_each_endpoint_tag() {
    let kind = KadTag::uint(TAG_SOURCE_TYPE, 1);
    let ip = u64::from(u32::from_be_bytes([1, 2, 3, 4]));
    let port = KadTag::uint(TAG_SOURCE_PORT, 4662);
    let good = vec![kind.clone(), KadTag::uint(TAG_SOURCE_IP, ip), port.clone()];
    let expected = SocketAddrV4::new(Ipv4Addr::new(1, 2, 3, 4), 4662);
    assert_eq!(record(good.clone()), Some(expected));
    assert_eq!(record([vec![kind.clone()], good].concat()), None);
    let oversized = KadTag::uint(TAG_SOURCE_IP, (1 << 32) | ip);
    assert_eq!(record(vec![kind, oversized, port]), None);
}

#[test]
fn tags_keep_numbers_and_skip_everything_else() {
    let mut numeric = Vec::new();
    KadTag::uint(TAG_SOURCE_PORT, 4662).encode(&mut numeric);
    assert_eq!(&numeric[..4], &[0x08, 1, 0, TAG_SOURCE_PORT]);

    let mut payload = vec![7];
    payload.extend_from_slice(&[0x02, 1, 0, 0x42, 1, 0, b'x']);
    payload.extend_from_slice(&[0x0a, 1, 0, 0x43, 3, 0xde, 0xad, 0xbe]);
    // eMule writes one byte more than eight booleans need
    payload.extend_from_slice(&[0x06, 1, 0, 0x40, 8, 0, 0x55, 0]);
    payload.extend_from_slice(&[0x05, 1, 0, 0x41, 1]);
    payload.extend_from_slice(&[0x13, 1, 0, 0x44, b'a', b'b', b'c']);
    payload.extend_from_slice(&[0x07, 1, 0, 0x45, 2, 0, 0, 0, 9, 9]);
    payload.extend_from_slice(&numeric);
    let tags = decode_all(&payload).unwrap();
    assert_eq!(tags.len(), 7);
    assert!(tags[..6].iter().all(|tag| tag.value.is_none()));
    assert_eq!(tag_uint(&tags, TAG_SOURCE_PORT), Some(4662));

    for unknown in [0x0f, 0x27, 0x88] {
        let bad = vec![1, unknown, 1, 0, TAG_SOURCE_PORT, 0, 0];
        assert_eq!(decode_all(&bad), Err(WireError::InvalidTagType(unknown)));
    }
    let truncated = vec![1, 0x0a, 1, 0, 0x42, 3, 0xde, 0xad];
    assert!(decode_all(&truncated).is_err());
}

#[test]
fn find_value_response_limit_rejects_extra_contacts() {
    let contacts = (1..=3)
        .map(|index| KadWireContact {
            id: id(index),
            ip: Ipv4Addr::new(8, 8, 8, index),
            udp_port: 4672,
            tcp_port: 4662,
            version: 8,
        })
        .collect::<Vec<_>>();
    let packet = build_routing_response(&id(9), &contacts);

    assert_eq!(contacts_of(&packet.payload).1.len(), 3);
    assert!(matches!(
        parse_routing_response(&packet.payload, 2),
        Err(WireError::InvalidCount {
            context: "routing contact",
            count: 3,
        })
    ));
}

#[test]
fn source_response_rejects_trailing_and_truncated_records() {
    let response = build_source_search_response(&id(2), &[]);
    assert!(parse_source_search_response(&response.payload).is_ok());
    let mut truncated = response.payload.clone();
    truncated.pop();
    assert!(parse_source_search_response(&truncated).is_err());
    let mut trailing = response.payload;
    trailing.push(1);
    assert!(parse_source_search_response(&trailing).is_err());
}

#[test]
fn pong_requires_its_observed_udp_port() {
    assert_eq!(parse_pong(&4672u16.to_le_bytes()).unwrap(), 4672);
    assert!(parse_pong(&[]).is_err());
    assert!(parse_pong(&[1]).is_err());
    assert!(parse_pong(&[0, 0, 1]).is_err());
}

#[test]
fn publish_source_request_roundtrips_target_source_and_tags() {
    let file: KadId = std::array::from_fn(|i| i as u8);
    let source: KadId = std::array::from_fn(|i| 100 + i as u8);
    let tags = vec![
        KadTag::uint(TAG_SOURCE_TYPE, 1),
        KadTag::uint(TAG_SOURCE_PORT, 4662),
        KadTag::typed(TAG_SOURCE_UDP_PORT, 4672, TAGTYPE_UINT16),
        KadTag::uint(TAG_FILESIZE, 5_000_000_000),
    ];
    let packet = build_publish_source_request(&file, &source, &tags);
    assert_eq!(packet.opcode, OP_PUBLISH_SOURCE_REQ);
    assert_eq!(&packet.payload[..4], &[3, 2, 1, 0]);
    let (target, id, decoded) = parse_publish_source_request(&packet.payload).unwrap();
    assert_eq!((target, id), (file, source));
    assert_eq!(decoded, tags);
    assert_eq!(tag_uint(&decoded, TAG_FILESIZE), Some(5_000_000_000));
    let mut response = packet.payload[..16].to_vec();
    response.push(0);
    assert_eq!(parse_publish_response(&response).unwrap(), file);
}
