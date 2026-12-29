use super::{Cursor, WireError};

pub(crate) const TAG_SOURCE_IP: u8 = 0xfe;
pub(crate) const TAG_SOURCE_PORT: u8 = 0xfd;
pub(crate) const TAG_SOURCE_UDP_PORT: u8 = 0xfc;
pub(crate) const TAG_SOURCE_TYPE: u8 = 0xff;
pub(crate) const TAG_FILESIZE: u8 = 0x02;
pub(crate) const TAG_ENCRYPTION: u8 = 0xf3;
pub(crate) const TAG_MISC_OPTIONS: u8 = 0xf2;
pub(crate) const MISC_OPTION_WANTS_ACK: u64 = 0x04;

const TAGTYPE_HASH16: u8 = 0x01;
const TAGTYPE_STRING: u8 = 0x02;
const TAGTYPE_UINT32: u8 = 0x03;
const TAGTYPE_FLOAT32: u8 = 0x04;
const TAGTYPE_BOOL: u8 = 0x05;
const TAGTYPE_BOOLARRAY: u8 = 0x06;
const TAGTYPE_BLOB: u8 = 0x07;
pub(crate) const TAGTYPE_UINT16: u8 = 0x08;
const TAGTYPE_UINT8: u8 = 0x09;
const TAGTYPE_BSOB: u8 = 0x0a;
const TAGTYPE_UINT64: u8 = 0x0b;

const MAX_NAME_LEN: usize = 4096;
const MAX_TAGS: usize = 128;

// only numbers under a one byte name matter to us, the rest is skipped
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct KadTag {
    pub id: Option<u8>,
    pub value: Option<u64>,
    wire_type: u8,
}

impl KadTag {
    // the narrowest integer type that holds the value
    pub fn uint(id: u8, value: u64) -> Self {
        let wire_type = match value {
            0..=0xff => TAGTYPE_UINT8,
            0x100..=0xffff => TAGTYPE_UINT16,
            0x1_0000..=0xffff_ffff => TAGTYPE_UINT32,
            _ => TAGTYPE_UINT64,
        };
        Self::typed(id, value, wire_type)
    }

    pub fn typed(id: u8, value: u64, wire_type: u8) -> Self {
        Self {
            id: Some(id),
            value: Some(value),
            wire_type,
        }
    }

    pub fn encode(&self, out: &mut Vec<u8>) {
        let (Some(id), Some(value)) = (self.id, self.value) else {
            return;
        };
        let width = match self.wire_type {
            TAGTYPE_UINT8 => 1,
            TAGTYPE_UINT16 => 2,
            TAGTYPE_UINT32 => 4,
            _ => 8,
        };
        out.extend_from_slice(&[self.wire_type, 1, 0, id]);
        out.extend_from_slice(&value.to_le_bytes()[..width]);
    }

    fn decode(cursor: &mut Cursor<'_>) -> Result<Self, WireError> {
        let wire_type = cursor.u8("tag type")?;
        let len = usize::from(cursor.u16("tag name length")?);
        if len == 0 || len > MAX_NAME_LEN {
            return Err(WireError::InvalidValue("tag name length"));
        }
        let name = cursor.take(len, "tag name")?;
        let id = (len == 1).then(|| name[0]);
        let skip = match wire_type {
            TAGTYPE_HASH16 => 16,
            TAGTYPE_STRING => usize::from(cursor.u16("string tag length")?),
            TAGTYPE_FLOAT32 => 4,
            TAGTYPE_BOOL => 1,
            // eMule reads one byte more than eight booleans need, even for none
            TAGTYPE_BOOLARRAY => usize::from(cursor.u16("bool array count")?) / 8 + 1,
            TAGTYPE_BLOB => cursor.u32("blob length")? as usize,
            TAGTYPE_BSOB => usize::from(cursor.u8("bsob length")?),
            short @ 0x11..=0x26 => usize::from(short - 0x10),
            TAGTYPE_UINT8 | TAGTYPE_UINT16 | TAGTYPE_UINT32 | TAGTYPE_UINT64 => 0,
            other => return Err(WireError::InvalidTagType(other)),
        };
        let value = match wire_type {
            TAGTYPE_UINT8 => Some(u64::from(cursor.u8("uint8 tag")?)),
            TAGTYPE_UINT16 => Some(u64::from(cursor.u16("uint16 tag")?)),
            TAGTYPE_UINT32 => Some(u64::from(cursor.u32("uint32 tag")?)),
            TAGTYPE_UINT64 => Some(cursor.u64("uint64 tag")?),
            _ => {
                cursor.take(skip, "tag value")?;
                None
            }
        };
        Ok(Self {
            id,
            value,
            wire_type,
        })
    }
}

pub(super) fn decode_tags(cursor: &mut Cursor<'_>) -> Result<Vec<KadTag>, WireError> {
    let count = usize::from(cursor.u8("tag count")?);
    if count > MAX_TAGS {
        return Err(WireError::InvalidCount {
            context: "tag",
            count,
        });
    }
    (0..count).map(|_| KadTag::decode(cursor)).collect()
}

pub(super) fn encode_tags(out: &mut Vec<u8>, tags: &[KadTag]) {
    let count = u8::try_from(tags.len()).unwrap_or(u8::MAX);
    out.push(count);
    for tag in tags.iter().take(usize::from(count)) {
        tag.encode(out);
    }
}

// the value of the number tag `id`, None when it is missing, repeated or not a number
pub(crate) fn tag_uint(tags: &[KadTag], id: u8) -> Option<u64> {
    let mut matching = tags.iter().filter(|tag| tag.id == Some(id));
    let first = matching.next()?;
    matching.next().is_none().then_some(first.value)?
}
