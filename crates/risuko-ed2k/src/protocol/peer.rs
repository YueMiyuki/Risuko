use std::net::Ipv4Addr;

use bytes::Bytes;

use super::{clip_utf8, put_string, put_tags, Ed2kPacket, Tag, PROTO_EDONKEY, PROTO_EMULE};

pub const OP_HELLO: u8 = 0x01;
pub const OP_HELLO_ANSWER: u8 = 0x4c;
pub const OP_FILE_REQUEST: u8 = 0x58;
pub const OP_FILE_NAME_ANSWER: u8 = 0x59;
pub const OP_FILE_STATUS_REQUEST: u8 = 0x4f;
pub const OP_FILE_STATUS: u8 = 0x50;
pub const OP_HASHSET_REQUEST: u8 = 0x51;
pub const OP_HASHSET_ANSWER: u8 = 0x52;
pub const OP_SLOT_REQUEST: u8 = 0x54;
pub const OP_SLOT_GIVEN: u8 = 0x55;
pub const OP_CANCEL_TRANSFER: u8 = 0x56;
pub const OP_SLOT_TAKEN: u8 = 0x57;
pub const OP_FILE_REQ_ANS_NOFILE: u8 = 0x48;
pub const OP_END_OF_DOWNLOAD: u8 = 0x49;
pub const OP_REQUEST_PARTS: u8 = 0x47;
pub const OP_SENDING_PART: u8 = 0x46;
pub const OP_REQUEST_PARTS_I64: u8 = 0xa3;
pub const OP_SENDING_PART_I64: u8 = 0xa2;
pub const OP_EMULE_QUEUE_RANKING: u8 = 0x60;
pub const OP_PUBLIC_IP_REQ: u8 = 0x97;
pub const OP_PUBLIC_IP_ANSWER: u8 = 0x98;

const TAG_NAME: u8 = 0x01;
const TAG_PORT: u8 = 0x0f;
const TAG_VERSION: u8 = 0x11;
const CT_EMULE_MISCOPTIONS1: u8 = 0xfa;
const CT_EMULE_VERSION: u8 = 0xfb;
const CT_EMULE_MISCOPTIONS2: u8 = 0xfe;
const MISC2_LARGE_FILES: u32 = 1 << 4;

const OUR_EMULE_VERSION: u32 = (0xff << 24) | (50 << 10);
const OUR_MISC_OPTIONS1: u32 = 0;
const OUR_MISC_OPTIONS2: u32 = MISC2_LARGE_FILES;

pub fn new_user_hash() -> [u8; 16] {
    let mut hash: [u8; 16] = rand::random();
    hash[5] = 14;
    hash[14] = 111;
    hash
}

pub fn is_user_hash(hash: &[u8; 16]) -> bool {
    hash[5] == 14 && hash[14] == 111
}

pub struct Hello<'a> {
    pub user_hash: &'a [u8; 16],
    pub client_id: u32,
    pub port: u16,
    pub server: Option<std::net::SocketAddrV4>,
}

impl Hello<'_> {
    pub fn build(&self, answer: bool) -> Ed2kPacket {
        let mut payload = Vec::with_capacity(96);
        if !answer {
            payload.push(0x10);
        }
        payload.extend_from_slice(self.user_hash);
        payload.extend_from_slice(&self.client_id.to_le_bytes());
        payload.extend_from_slice(&self.port.to_le_bytes());
        put_tags(
            &mut payload,
            &[
                Tag::Str(TAG_NAME, "Risuko"),
                Tag::U32(TAG_VERSION, 0x3c),
                Tag::U32(TAG_PORT, u32::from(self.port)),
                Tag::U32(CT_EMULE_VERSION, OUR_EMULE_VERSION),
                Tag::U32(CT_EMULE_MISCOPTIONS1, OUR_MISC_OPTIONS1),
                Tag::U32(CT_EMULE_MISCOPTIONS2, OUR_MISC_OPTIONS2),
            ],
        );
        let (ip, port) = self
            .server
            .map_or(([0; 4], 0), |s| (s.ip().octets(), s.port()));
        payload.extend_from_slice(&ip);
        payload.extend_from_slice(&port.to_le_bytes());
        let opcode = if answer { OP_HELLO_ANSWER } else { OP_HELLO };
        Ed2kPacket::edonkey(opcode, payload)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PeerCaps {
    pub emule_version: Option<u32>,
    pub misc_options2: u32,
}

impl PeerCaps {
    pub fn large_files(&self) -> bool {
        self.misc_options2 & MISC2_LARGE_FILES != 0
    }

    // `body` is a hello without its leading hash size byte: hash, id, port, tags
    fn parse(body: &[u8]) -> Self {
        let mut caps = Self::default();
        let Some((count, mut rest)) = body.get(22..).and_then(|b| b.split_first_chunk::<4>())
        else {
            return caps;
        };
        for _ in 0..u32::from_le_bytes(*count) {
            let Some((id, value, tail)) = read_tag(rest) else {
                break;
            };
            rest = tail;
            match (id, value) {
                (Some(CT_EMULE_VERSION), Some(v)) => caps.emule_version = Some(v),
                (Some(CT_EMULE_MISCOPTIONS2), Some(v)) => caps.misc_options2 = v,
                _ => {}
            }
        }
        caps
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HelloInfo {
    pub user_hash: [u8; 16],
    pub client_id: u32,
    pub port: u16,
    pub caps: PeerCaps,
}

pub fn parse_hello(payload: &[u8], answer: bool) -> Option<HelloInfo> {
    let body = match answer {
        true => payload,
        false => payload.strip_prefix(&[16])?,
    };
    if body.len() < 26 {
        return None;
    }
    let (user_hash, rest) = body.split_first_chunk::<16>()?;
    let (client_id, rest) = rest.split_first_chunk::<4>()?;
    Some(HelloInfo {
        user_hash: *user_hash,
        client_id: u32::from_le_bytes(*client_id),
        port: u16::from_le_bytes(*rest.first_chunk()?),
        caps: PeerCaps::parse(body),
    })
}

type TagRead<'a> = (Option<u8>, Option<u32>, &'a [u8]);

fn read_tag(buf: &[u8]) -> Option<TagRead<'_>> {
    let (&ty, buf) = buf.split_first()?;
    let (id, buf) = if ty & 0x80 != 0 {
        let (&id, buf) = buf.split_first()?;
        (Some(id), buf)
    } else {
        let (len, buf) = buf.split_first_chunk::<2>()?;
        let (name, buf) = buf.split_at_checked(usize::from(u16::from_le_bytes(*len)))?;
        ((name.len() == 1).then(|| name[0]), buf)
    };
    let int = |n: usize| {
        let (bytes, tail) = buf.split_at_checked(n)?;
        let mut word = [0u8; 8];
        word[..n].copy_from_slice(bytes);
        Some((u32::try_from(u64::from_le_bytes(word)).ok(), tail))
    };
    let skip = |prefix: usize, size: fn(usize) -> usize| {
        let (bytes, tail) = buf.split_at_checked(prefix)?;
        let mut word = [0u8; 8];
        word[..prefix].copy_from_slice(bytes);
        Some((None, tail.get(size(u64::from_le_bytes(word) as usize)..)?))
    };
    let fixed = |n: usize| Some((None, buf.get(n..)?));
    let (value, tail) = match ty & 0x7f {
        0x01 => fixed(16)?,
        0x02 => skip(2, |len| len)?,
        0x03 => int(4)?,
        0x04 => fixed(4)?,
        0x05 | 0x09 => int(1)?,
        0x06 => skip(2, |bits| bits.div_ceil(8))?,
        0x07 => skip(4, |len| len)?,
        0x08 => int(2)?,
        0x0a => skip(1, |len| len)?,
        0x0b => int(8)?,
        short @ 0x11..=0x20 => fixed(usize::from(short - 0x10))?,
        _ => return None,
    };
    Some((id, value, tail))
}

#[derive(Debug)]
pub enum PeerMessage {
    HelloAnswer(PeerCaps),
    FileStatus {
        file_hash: [u8; 16],
        parts: Vec<bool>,
    },
    Hashset {
        file_hash: [u8; 16],
        hashes: Vec<[u8; 16]>,
    },
    SlotGiven,
    SlotTaken,
    QueueRank(u16),
    NoFile,
    Data {
        file_hash: [u8; 16],
        start: u64,
        data: Bytes,
    },
}

impl PeerMessage {
    pub fn parse(packet: &Ed2kPacket) -> Option<Self> {
        let payload = &packet.payload;
        Some(match (packet.protocol, packet.opcode) {
            (PROTO_EDONKEY, OP_HELLO_ANSWER) => {
                (payload.len() >= 17).then(|| Self::HelloAnswer(PeerCaps::parse(payload)))?
            }
            (PROTO_EDONKEY, OP_FILE_STATUS) => parse_file_status(payload)?,
            (PROTO_EDONKEY, OP_HASHSET_ANSWER) => parse_hashset_answer(payload)?,
            (PROTO_EDONKEY, OP_SLOT_GIVEN) => Self::SlotGiven,
            (PROTO_EDONKEY, OP_SLOT_TAKEN | OP_CANCEL_TRANSFER) => Self::SlotTaken,
            (PROTO_EDONKEY, OP_FILE_REQ_ANS_NOFILE) => Self::NoFile,
            (PROTO_EMULE, OP_EMULE_QUEUE_RANKING) => {
                Self::QueueRank(payload.first_chunk().map_or(0, |r| u16::from_le_bytes(*r)))
            }
            (PROTO_EDONKEY, OP_SENDING_PART) => parse_sending_part(payload, 4)?,
            (PROTO_EMULE, OP_SENDING_PART_I64) => parse_sending_part(payload, 8)?,
            _ => return None,
        })
    }
}

fn le_word(bytes: &[u8]) -> u64 {
    let mut word = [0u8; 8];
    word[..bytes.len()].copy_from_slice(bytes);
    u64::from_le_bytes(word)
}

fn parse_sending_part(payload: &Bytes, width: usize) -> Option<PeerMessage> {
    let header = 16 + 2 * width;
    let (file_hash, rest) = payload.split_first_chunk::<16>()?;
    let start = le_word(rest.get(..width)?);
    let end = le_word(rest.get(width..2 * width)?);
    let data = payload.slice(header..);
    (end.checked_sub(start)? == data.len() as u64).then_some(PeerMessage::Data {
        file_hash: *file_hash,
        start,
        data,
    })
}

fn parse_file_status(payload: &[u8]) -> Option<PeerMessage> {
    let (file_hash, rest) = payload.split_first_chunk::<16>()?;
    let (count, bits) = rest.split_first_chunk::<2>()?;
    let count = usize::from(u16::from_le_bytes(*count));
    let bits = bits.get(..count.div_ceil(8))?;
    Some(PeerMessage::FileStatus {
        file_hash: *file_hash,
        parts: (0..count)
            .map(|i| bits[i / 8] & (1 << (i % 8)) != 0)
            .collect(),
    })
}

fn parse_hashset_answer(payload: &[u8]) -> Option<PeerMessage> {
    let (file_hash, rest) = payload.split_first_chunk::<16>()?;
    let (count, rest) = rest.split_first_chunk::<2>()?;
    let hashes = rest.get(..usize::from(u16::from_le_bytes(*count)) * 16)?;
    Some(PeerMessage::Hashset {
        file_hash: *file_hash,
        hashes: hashes.as_chunks::<16>().0.to_vec(),
    })
}

fn about(opcode: u8, file_hash: &[u8; 16]) -> Ed2kPacket {
    Ed2kPacket::edonkey(opcode, file_hash.to_vec())
}

pub fn build_file_request(file_hash: &[u8; 16]) -> Ed2kPacket {
    about(OP_FILE_REQUEST, file_hash)
}

pub fn build_file_status_request(file_hash: &[u8; 16]) -> Ed2kPacket {
    about(OP_FILE_STATUS_REQUEST, file_hash)
}

pub fn build_hashset_request(file_hash: &[u8; 16]) -> Ed2kPacket {
    about(OP_HASHSET_REQUEST, file_hash)
}

pub fn build_slot_request(file_hash: &[u8; 16]) -> Ed2kPacket {
    about(OP_SLOT_REQUEST, file_hash)
}

pub fn build_no_file(file_hash: &[u8; 16]) -> Ed2kPacket {
    about(OP_FILE_REQ_ANS_NOFILE, file_hash)
}

pub fn build_slot_given() -> Ed2kPacket {
    Ed2kPacket::edonkey(OP_SLOT_GIVEN, Vec::new())
}

pub fn build_slot_taken() -> Ed2kPacket {
    Ed2kPacket::edonkey(OP_SLOT_TAKEN, Vec::new())
}

// three starts followed by three ends, unused ones zero
pub fn build_request_parts(
    file_hash: &[u8; 16],
    ranges: &[(u64, u64)],
    large: bool,
) -> Result<Ed2kPacket, String> {
    if ranges.len() > 3 {
        return Err("at most 3 ranges per request".to_string());
    }
    let mut payload = file_hash.to_vec();
    let word = |i: usize, is_end: bool| ranges.get(i).map_or(0, |r| if is_end { r.1 } else { r.0 });
    for is_end in [false, true] {
        for i in 0..3 {
            let value = word(i, is_end);
            if large {
                payload.extend_from_slice(&value.to_le_bytes());
            } else {
                let value = u32::try_from(value)
                    .map_err(|_| "range needs a peer with large-file support".to_string())?;
                payload.extend_from_slice(&value.to_le_bytes());
            }
        }
    }
    Ok(match large {
        true => Ed2kPacket::new(PROTO_EMULE, OP_REQUEST_PARTS_I64, payload),
        false => Ed2kPacket::edonkey(OP_REQUEST_PARTS, payload),
    })
}

// the file and up to three ranges, unused ones are zero
pub type PartsRequest = ([u8; 16], [(u64, u64); 3]);

pub fn parse_request_parts(payload: &[u8], wide: bool) -> Option<PartsRequest> {
    let width = if wide { 8 } else { 4 };
    let (file_hash, rest) = payload.split_first_chunk::<16>()?;
    let rest = rest.get(..6 * width)?;
    let word = |i: usize| le_word(&rest[i * width..(i + 1) * width]);
    let ranges = std::array::from_fn(|i| (word(i), word(i + 3)));
    Some((*file_hash, ranges))
}

pub fn build_file_name_answer(file_hash: &[u8; 16], name: &str) -> Ed2kPacket {
    let mut payload = file_hash.to_vec();
    put_string(&mut payload, clip_utf8(name, usize::from(u16::MAX)));
    Ed2kPacket::edonkey(OP_FILE_NAME_ANSWER, payload)
}

pub fn build_hashset_answer(file_hash: &[u8; 16], hashes: &[[u8; 16]]) -> Ed2kPacket {
    let count = hashes.len().min(usize::from(u16::MAX));
    let mut payload = file_hash.to_vec();
    payload.extend_from_slice(&(count as u16).to_le_bytes());
    payload.extend_from_slice(hashes[..count].as_flattened());
    Ed2kPacket::edonkey(OP_HASHSET_ANSWER, payload)
}

pub fn build_queue_ranking(rank: u16) -> Ed2kPacket {
    let mut payload = rank.to_le_bytes().to_vec();
    payload.extend_from_slice(&[0; 10]);
    Ed2kPacket::new(PROTO_EMULE, OP_EMULE_QUEUE_RANKING, payload)
}

pub fn build_sending_part(file_hash: &[u8; 16], start: u64, data: &[u8]) -> Ed2kPacket {
    let end = start + data.len() as u64;
    let wide = end > u64::from(u32::MAX);
    let width = if wide { 8 } else { 4 };
    let mut payload = Vec::with_capacity(16 + 2 * width + data.len());
    payload.extend_from_slice(file_hash);
    payload.extend_from_slice(&start.to_le_bytes()[..width]);
    payload.extend_from_slice(&end.to_le_bytes()[..width]);
    payload.extend_from_slice(data);
    match wide {
        true => Ed2kPacket::new(PROTO_EMULE, OP_SENDING_PART_I64, payload),
        false => Ed2kPacket::edonkey(OP_SENDING_PART, payload),
    }
}

pub fn build_public_ip_answer(ip: Ipv4Addr) -> Ed2kPacket {
    Ed2kPacket::new(PROTO_EMULE, OP_PUBLIC_IP_ANSWER, ip.octets().to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data_of(packet: &Ed2kPacket) -> Option<(u64, Bytes)> {
        match PeerMessage::parse(packet)? {
            PeerMessage::Data { start, data, .. } => Some((start, data)),
            _ => None,
        }
    }

    #[test]
    fn request_parts_uses_32_bit_offsets_for_plain_peers() {
        let packet = build_request_parts(&[9; 16], &[(1, 2), (3, 4)], false).unwrap();
        assert_eq!(packet.opcode, OP_REQUEST_PARTS);
        let mut expected = vec![9; 16];
        for word in [1u32, 3, 0, 2, 4, 0] {
            expected.extend_from_slice(&word.to_le_bytes());
        }
        assert_eq!(&packet.payload[..], &expected[..]);
        assert!(build_request_parts(&[9; 16], &[(0, 1 << 32)], false).is_err());
    }

    #[test]
    fn wide_offsets_survive_both_directions() {
        let start = 5u64 << 30;
        let request = build_request_parts(&[1; 16], &[(start, start + 3)], true).unwrap();
        assert_eq!(request.opcode, OP_REQUEST_PARTS_I64);
        let (_, ranges) = parse_request_parts(&request.payload, true).unwrap();
        assert_eq!(ranges[0], (start, start + 3));

        let part = build_sending_part(&[1; 16], start, b"abc");
        assert_eq!(part.opcode, OP_SENDING_PART_I64);
        assert_eq!(data_of(&part), Some((start, Bytes::from_static(b"abc"))));
    }

    #[test]
    fn data_packets_need_a_matching_range_and_protocol() {
        let part = build_sending_part(&[1; 16], 0, b"abc");
        assert!(data_of(&part).is_some());
        let short = Ed2kPacket::edonkey(
            OP_SENDING_PART,
            part.payload.slice(..part.payload.len() - 1),
        );
        assert!(data_of(&short).is_none());
        let foreign = Ed2kPacket::new(PROTO_EMULE, OP_SENDING_PART, part.payload.clone());
        assert!(PeerMessage::parse(&foreign).is_none());
    }

    #[test]
    fn hello_advertises_only_large_file_support() {
        let packet = Hello {
            user_hash: &new_user_hash(),
            client_id: 1,
            port: 4662,
            server: None,
        }
        .build(false);
        let hello = parse_hello(&packet.payload, false).unwrap();
        assert!(is_user_hash(&hello.user_hash));
        assert_eq!((hello.client_id, hello.port), (1, 4662));
        assert_eq!(hello.caps.misc_options2, MISC2_LARGE_FILES);
        assert_eq!(hello.caps.emule_version, Some(OUR_EMULE_VERSION));
    }

    #[test]
    fn caps_parsing_tolerates_long_names_and_garbage() {
        let mut body = vec![0u8; 22];
        body.extend_from_slice(&3u32.to_le_bytes());
        body.extend_from_slice(&[0x02, 3, 0, b'a', b'b', b'c', 1, 0, b'x']);
        body.extend_from_slice(&[0x89, CT_EMULE_MISCOPTIONS2, 16]);
        body.extend_from_slice(&[0x7e, 0xff]);
        assert!(PeerCaps::parse(&body).large_files());
        assert_eq!(PeerCaps::parse(&[0; 5]), PeerCaps::default());
    }

    #[test]
    fn oversized_names_are_cut_at_a_char_boundary() {
        let name = "é".repeat(40_000);
        let packet = build_file_name_answer(&[0; 16], &name);
        let len = u16::from_le_bytes([packet.payload[16], packet.payload[17]]);
        assert_eq!(len, u16::MAX - 1);
        assert_eq!(packet.payload.len(), 18 + usize::from(len));
    }
}
