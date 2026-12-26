mod peer;
mod server;

use std::io;

use bytes::{Buf, Bytes, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt};

pub use peer::*;
pub use server::*;

pub const PROTO_EDONKEY: u8 = 0xe3;
pub const PROTO_EMULE: u8 = 0xc5;
pub const PROTO_PACKED: u8 = 0xd4;

pub const MAX_FRAME_LEN: usize = 2_000_000;

const TAG_STRING: u8 = 0x02;
const TAG_UINT32: u8 = 0x03;

#[derive(Debug, Clone)]
pub struct Ed2kPacket {
    pub protocol: u8,
    pub opcode: u8,
    pub payload: Bytes,
}

impl Ed2kPacket {
    pub fn new(protocol: u8, opcode: u8, payload: impl Into<Bytes>) -> Self {
        Self {
            protocol,
            opcode,
            payload: payload.into(),
        }
    }

    pub fn edonkey(opcode: u8, payload: impl Into<Bytes>) -> Self {
        Self::new(PROTO_EDONKEY, opcode, payload)
    }

    pub fn encode(&self) -> Vec<u8> {
        let data_len = 1 + self.payload.len();
        let mut buf = Vec::with_capacity(5 + data_len);
        buf.push(self.protocol);
        buf.extend_from_slice(&(data_len as u32).to_le_bytes());
        buf.push(self.opcode);
        buf.extend_from_slice(&self.payload);
        buf
    }

    pub fn decode(buf: &mut BytesMut) -> io::Result<Option<Self>> {
        if buf.len() < 5 {
            return Ok(None);
        }
        let invalid = |what| Err(io::Error::new(io::ErrorKind::InvalidData, what));
        let protocol = buf[0];
        if !matches!(protocol, PROTO_EDONKEY | PROTO_EMULE | PROTO_PACKED) {
            return invalid("Unknown ed2k protocol byte");
        }
        let data_len = u32::from_le_bytes([buf[1], buf[2], buf[3], buf[4]]) as usize;
        if data_len == 0 {
            return invalid("Zero-length ed2k packet");
        }
        if data_len > MAX_FRAME_LEN {
            return invalid("Oversized ed2k packet");
        }
        if buf.len() < 5 + data_len {
            return Ok(None);
        }
        buf.advance(5);
        let opcode = buf.get_u8();
        let payload = buf.split_to(data_len - 1).freeze();
        Ok(Some(Self {
            protocol,
            opcode,
            payload,
        }))
    }
}

// cancel safe: bytes already read stay in `buf`
pub async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
    buf: &mut BytesMut,
) -> io::Result<Ed2kPacket> {
    loop {
        if let Some(packet) = Ed2kPacket::decode(buf)? {
            return Ok(packet);
        }
        if buf.capacity() - buf.len() < 4096 {
            buf.reserve(if buf.is_empty() { 4096 } else { 65536 });
        }
        if reader.read_buf(buf).await? == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "connection closed",
            ));
        }
    }
}

fn clip_utf8(s: &str, max: usize) -> &str {
    &s[..s.floor_char_boundary(max)]
}

fn put_string(out: &mut Vec<u8>, value: &str) {
    let bytes = clip_utf8(value, usize::from(u16::MAX)).as_bytes();
    out.extend_from_slice(&(bytes.len() as u16).to_le_bytes());
    out.extend_from_slice(bytes);
}

enum Tag<'a> {
    Str(u8, &'a str),
    U32(u8, u32),
}

fn put_tags(out: &mut Vec<u8>, tags: &[Tag<'_>]) {
    out.extend_from_slice(&(tags.len() as u32).to_le_bytes());
    for tag in tags {
        let (kind, name) = match tag {
            Tag::Str(name, _) => (TAG_STRING, *name),
            Tag::U32(name, _) => (TAG_UINT32, *name),
        };
        out.extend_from_slice(&[kind, 1, 0, name]);
        match tag {
            Tag::Str(_, value) => put_string(out, value),
            Tag::U32(_, value) => out.extend_from_slice(&value.to_le_bytes()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decode_rejects_oversized_and_unknown_frames() {
        let mut oversized = vec![PROTO_EDONKEY];
        oversized.extend_from_slice(&(MAX_FRAME_LEN as u32 + 1).to_le_bytes());
        assert!(Ed2kPacket::decode(&mut BytesMut::from(&oversized[..])).is_err());

        let unknown = [0x00, 1, 0, 0, 0, 0x40];
        assert!(Ed2kPacket::decode(&mut BytesMut::from(&unknown[..])).is_err());
    }
}
