use std::net::{Ipv4Addr, SocketAddrV4};

use super::{put_tags, Ed2kPacket, Tag, PROTO_EDONKEY};

const OP_LOGIN: u8 = 0x01;
const OP_OFFER_FILES: u8 = 0x15;
const OP_GET_SOURCES: u8 = 0x19;
const OP_SERVER_LIST: u8 = 0x32;
const OP_SERVER_STATUS: u8 = 0x34;
const OP_CALLBACK_REQUESTED: u8 = 0x35;
const OP_SERVER_MESSAGE: u8 = 0x38;
const OP_ID_CHANGE: u8 = 0x40;
const OP_FOUND_SOURCES: u8 = 0x42;

const TAG_NAME: u8 = 0x01;
const TAG_PORT: u8 = 0x0f;
const TAG_VERSION: u8 = 0x11;
const TAG_EMULE_UDP_PORT: u8 = 0x21;
const FT_FILENAME: u8 = 0x01;
const FT_FILESIZE: u8 = 0x02;
const FT_FILESIZE_HI: u8 = 0x3a;

pub const SRV_TCPFLG_COMPRESSION: u32 = 0x01;
pub const SRV_TCPFLG_LARGEFILES: u32 = 0x100;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEvent {
    Connected {
        client_id: u32,
        flags: u32,
    },
    Message(String),
    Status {
        users: u32,
        files: u32,
    },
    FoundSources {
        file_hash: [u8; 16],
        sources: Vec<(u32, u16)>,
    },
    CallbackRequested(SocketAddrV4),
}

// None for packets of no interest and for malformed ones
pub fn parse_server_packet(packet: &Ed2kPacket) -> Option<ServerEvent> {
    let payload = &packet.payload[..];
    match packet.opcode {
        OP_ID_CHANGE => {
            let (id, rest) = payload.split_first_chunk::<4>()?;
            Some(ServerEvent::Connected {
                client_id: u32::from_le_bytes(*id),
                flags: rest.first_chunk().map_or(0, |f| u32::from_le_bytes(*f)),
            })
        }
        OP_SERVER_MESSAGE => {
            let (len, rest) = payload.split_first_chunk::<2>()?;
            let text = rest.get(..usize::from(u16::from_le_bytes(*len)))?;
            Some(ServerEvent::Message(String::from_utf8(text.to_vec()).ok()?))
        }
        OP_SERVER_STATUS => {
            let (users, rest) = payload.split_first_chunk::<4>()?;
            Some(ServerEvent::Status {
                users: u32::from_le_bytes(*users),
                files: u32::from_le_bytes(*rest.first_chunk()?),
            })
        }
        OP_FOUND_SOURCES => {
            let (file_hash, rest) = payload.split_first_chunk::<16>()?;
            let (&count, rest) = rest.split_first()?;
            let entries = rest.get(..usize::from(count) * 6)?;
            let sources = entries
                .as_chunks::<6>()
                .0
                .iter()
                .map(|&[a, b, c, d, p, q]| {
                    (u32::from_le_bytes([a, b, c, d]), u16::from_le_bytes([p, q]))
                })
                .collect();
            Some(ServerEvent::FoundSources {
                file_hash: *file_hash,
                sources,
            })
        }
        OP_CALLBACK_REQUESTED => {
            let &[a, b, c, d, p, q] = payload.first_chunk()?;
            let port = u16::from_le_bytes([p, q]);
            (port != 0).then(|| {
                ServerEvent::CallbackRequested(SocketAddrV4::new(Ipv4Addr::new(a, b, c, d), port))
            })
        }
        OP_SERVER_LIST => None,
        _ => None,
    }
}

pub fn build_login(
    client_hash: &[u8; 16],
    client_port: u16,
    kad_udp_port: Option<u16>,
) -> Ed2kPacket {
    let mut payload = client_hash.to_vec();
    payload.extend_from_slice(&0u32.to_le_bytes());
    payload.extend_from_slice(&client_port.to_le_bytes());
    let mut tags = vec![
        Tag::Str(TAG_NAME, "Risuko"),
        Tag::U32(TAG_VERSION, 0x3c),
        Tag::U32(TAG_PORT, u32::from(client_port)),
    ];
    if let Some(port) = kad_udp_port {
        tags.push(Tag::U32(TAG_EMULE_UDP_PORT, u32::from(port)));
    }
    put_tags(&mut payload, &tags);
    Ed2kPacket::new(PROTO_EDONKEY, OP_LOGIN, payload)
}

pub fn build_get_sources(file_hash: &[u8; 16]) -> Ed2kPacket {
    Ed2kPacket::edonkey(OP_GET_SOURCES, file_hash.to_vec())
}

pub struct OfferEntry<'a> {
    pub file_hash: [u8; 16],
    pub client_id: u32,
    pub client_port: u16,
    pub name: &'a str,
    pub size: u64,
}

pub fn build_offer_files(entries: &[OfferEntry<'_>]) -> Ed2kPacket {
    let mut payload = (entries.len() as u32).to_le_bytes().to_vec();
    for entry in entries {
        payload.extend_from_slice(&entry.file_hash);
        payload.extend_from_slice(&entry.client_id.to_le_bytes());
        payload.extend_from_slice(&entry.client_port.to_le_bytes());
        let mut tags = vec![
            Tag::Str(FT_FILENAME, entry.name),
            Tag::U32(FT_FILESIZE, entry.size as u32),
        ];
        if entry.size > u64::from(u32::MAX) {
            tags.push(Tag::U32(FT_FILESIZE_HI, (entry.size >> 32) as u32));
        }
        put_tags(&mut payload, &tags);
    }
    Ed2kPacket::edonkey(OP_OFFER_FILES, payload)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_advertises_the_kad_udp_port_only_when_kad_is_running() {
        let port_tag = [TAG_EMULE_UDP_PORT, 0x40, 0x12, 0, 0];
        let advertises = |packet: Ed2kPacket| packet.payload.windows(5).any(|w| w == port_tag);
        assert!(advertises(build_login(&[1; 16], 4662, Some(4672))));
        assert!(!advertises(build_login(&[1; 16], 4662, None)));
    }

    #[test]
    fn offer_packet_carries_name_size_and_high_size_tags() {
        let size = (1u64 << 32) + 5;
        let packet = build_offer_files(&[OfferEntry {
            file_hash: [7; 16],
            client_id: 0x0403_0201,
            client_port: 4662,
            name: "a",
            size,
        }]);
        let mut expected = vec![1, 0, 0, 0];
        expected.extend_from_slice(&[7; 16]);
        expected.extend_from_slice(&[1, 2, 3, 4, 0x36, 0x12, 3, 0, 0, 0]);
        expected.extend_from_slice(&[0x02, 1, 0, FT_FILENAME, 1, 0, b'a']);
        expected.extend_from_slice(&[0x03, 1, 0, FT_FILESIZE, 5, 0, 0, 0]);
        expected.extend_from_slice(&[0x03, 1, 0, FT_FILESIZE_HI, 1, 0, 0, 0]);
        assert_eq!(&packet.payload[..], &expected[..]);
    }

    #[test]
    fn a_callback_request_names_the_requester() {
        let packet = Ed2kPacket::edonkey(OP_CALLBACK_REQUESTED, vec![10, 0, 0, 2, 0x36, 0x12]);
        assert_eq!(
            parse_server_packet(&packet),
            Some(ServerEvent::CallbackRequested(
                "10.0.0.2:4662".parse().unwrap()
            ))
        );
        let no_port = Ed2kPacket::edonkey(OP_CALLBACK_REQUESTED, vec![10, 0, 0, 2, 0, 0]);
        assert_eq!(parse_server_packet(&no_port), None);
    }
}
