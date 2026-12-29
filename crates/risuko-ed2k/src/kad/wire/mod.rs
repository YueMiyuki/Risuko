mod messages;
mod tags;

use thiserror::Error;

use super::routing::KadId;

pub(crate) use messages::*;
pub(crate) use tags::*;

pub(crate) const KAD_PROTOCOL: u8 = 0xe4;
pub(crate) const KAD_PROTOCOL_COMPRESSED: u8 = 0xe5;
pub(crate) const MAX_DATAGRAM_SIZE: usize = 64 * 1024;
const MAX_INFLATED_SIZE: usize = 64 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum WireError {
    #[error("truncated {0}")]
    Truncated(&'static str),
    #[error("invalid Kad protocol 0x{0:02x}")]
    InvalidProtocol(u8),
    #[error("Kad datagram is too large ({0} bytes)")]
    TooLarge(usize),
    #[error("invalid {0}")]
    InvalidValue(&'static str),
    #[error("unsupported tag type 0x{0:02x}")]
    InvalidTagType(u8),
    #[error("invalid {context} count {count}")]
    InvalidCount { context: &'static str, count: usize },
}

// Kad sends ids as four little endian words
pub(crate) fn id_to_wire(id: &KadId) -> KadId {
    let mut wire = *id;
    for chunk in wire.as_chunks_mut::<4>().0 {
        chunk.reverse();
    }
    wire
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KadPacket {
    pub opcode: u8,
    pub payload: Vec<u8>,
}

impl KadPacket {
    pub fn new(opcode: u8, payload: Vec<u8>) -> Self {
        Self { opcode, payload }
    }

    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.payload.len() + 2);
        out.extend_from_slice(&[KAD_PROTOCOL, self.opcode]);
        out.extend_from_slice(&self.payload);
        out
    }

    pub fn decode(data: &[u8]) -> Result<Self, WireError> {
        if data.len() > MAX_DATAGRAM_SIZE {
            return Err(WireError::TooLarge(data.len()));
        }
        let &[protocol, opcode, ref payload @ ..] = data else {
            return Err(WireError::Truncated("Kad packet header"));
        };
        match protocol {
            KAD_PROTOCOL => Ok(Self::new(opcode, payload.to_vec())),
            KAD_PROTOCOL_COMPRESSED => {
                use std::io::Read;
                let mut inflated = Vec::new();
                flate2::read::ZlibDecoder::new(payload)
                    .take(MAX_INFLATED_SIZE as u64 + 1)
                    .read_to_end(&mut inflated)
                    .map_err(|_| WireError::InvalidValue("compressed Kad packet"))?;
                if inflated.len() > MAX_INFLATED_SIZE {
                    return Err(WireError::TooLarge(inflated.len()));
                }
                Ok(Self::new(opcode, inflated))
            }
            protocol => Err(WireError::InvalidProtocol(protocol)),
        }
    }
}

struct Cursor<'a>(&'a [u8]);

impl<'a> Cursor<'a> {
    fn take(&mut self, len: usize, context: &'static str) -> Result<&'a [u8], WireError> {
        let (taken, rest) = self
            .0
            .split_at_checked(len)
            .ok_or(WireError::Truncated(context))?;
        self.0 = rest;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self, context: &'static str) -> Result<[u8; N], WireError> {
        let (taken, rest) = self
            .0
            .split_first_chunk::<N>()
            .ok_or(WireError::Truncated(context))?;
        self.0 = rest;
        Ok(*taken)
    }

    fn u8(&mut self, context: &'static str) -> Result<u8, WireError> {
        self.array::<1>(context).map(|b| b[0])
    }

    fn u16(&mut self, context: &'static str) -> Result<u16, WireError> {
        self.array(context).map(u16::from_le_bytes)
    }

    fn u32(&mut self, context: &'static str) -> Result<u32, WireError> {
        self.array(context).map(u32::from_le_bytes)
    }

    fn u64(&mut self, context: &'static str) -> Result<u64, WireError> {
        self.array(context).map(u64::from_le_bytes)
    }

    fn id(&mut self, context: &'static str) -> Result<KadId, WireError> {
        self.array(context).map(|wire| id_to_wire(&wire))
    }

    fn finish(&self, context: &'static str) -> Result<(), WireError> {
        match self.0.is_empty() {
            true => Ok(()),
            false => Err(WireError::InvalidValue(context)),
        }
    }
}

#[cfg(test)]
mod tests;
