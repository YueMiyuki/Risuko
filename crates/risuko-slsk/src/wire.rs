use std::io::{Read, Write};

use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use tokio::io::{AsyncRead, AsyncReadExt};

use crate::error::SlskError;

pub const MAX_FRAME: usize = 32 << 20;
#[cfg(test)]
pub const MAX_INFLATED: usize = 256 << 20;
pub const MAX_INFLATED_SEARCH: usize = 16 << 20;
pub const MAX_INFLATED_FOLDER: usize = 32 << 20;
pub const MAX_SHARE_LIST: usize = 128 << 20;
pub const MAX_INFLATED_SHARES: usize = 512 << 20;
pub const MAX_INIT_FRAME: usize = 1024;

#[derive(Default)]
pub struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn u8(mut self, value: u8) -> Self {
        self.buf.push(value);
        self
    }

    pub fn bool(self, value: bool) -> Self {
        self.u8(u8::from(value))
    }

    pub fn u32(mut self, value: u32) -> Self {
        self.buf.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn u64(mut self, value: u64) -> Self {
        self.buf.extend_from_slice(&value.to_le_bytes());
        self
    }

    pub fn str(mut self, value: &str) -> Self {
        self.buf
            .extend_from_slice(&(value.len() as u32).to_le_bytes());
        self.buf.extend_from_slice(value.as_bytes());
        self
    }

    pub fn raw(mut self, value: &[u8]) -> Self {
        self.buf.extend_from_slice(value);
        self
    }

    pub fn finish(self) -> Vec<u8> {
        self.buf
    }

    pub fn frame32(self, code: u32) -> Vec<u8> {
        frame(&code.to_le_bytes(), &self.buf)
    }

    pub fn frame8(self, code: u8) -> Vec<u8> {
        frame(&[code], &self.buf)
    }
}

fn frame(code: &[u8], body: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + code.len() + body.len());
    out.extend_from_slice(&((code.len() + body.len()) as u32).to_le_bytes());
    out.extend_from_slice(code);
    out.extend_from_slice(body);
    out
}

pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], SlskError> {
        let end = self
            .pos
            .checked_add(len)
            .filter(|end| *end <= self.buf.len())
            .ok_or(SlskError::Malformed("truncated message"))?;
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    pub fn u8(&mut self) -> Result<u8, SlskError> {
        Ok(self.take(1)?[0])
    }

    pub fn bool(&mut self) -> Result<bool, SlskError> {
        Ok(self.u8()? != 0)
    }

    pub fn u32(&mut self) -> Result<u32, SlskError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    pub fn u64(&mut self) -> Result<u64, SlskError> {
        let bytes = self.take(8)?;
        let mut array = [0u8; 8];
        array.copy_from_slice(bytes);
        Ok(u64::from_le_bytes(array))
    }

    pub fn str(&mut self) -> Result<String, SlskError> {
        let len = self.u32()? as usize;
        let bytes = self.take(len)?;
        Ok(decode_text(bytes))
    }

    pub fn rest(&mut self) -> &'a [u8] {
        let slice = &self.buf[self.pos..];
        self.pos = self.buf.len();
        slice
    }

    pub fn count(&mut self, min_item: usize) -> Result<usize, SlskError> {
        let count = self.u32()? as usize;
        if count.saturating_mul(min_item.max(1)) > self.remaining() {
            return Err(SlskError::Malformed("implausible item count"));
        }
        Ok(count)
    }
}

fn decode_text(bytes: &[u8]) -> String {
    match std::str::from_utf8(bytes) {
        Ok(text) => text.to_string(),
        Err(_) => bytes.iter().map(|byte| char::from(*byte)).collect(),
    }
}

pub async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Vec<u8>, SlskError> {
    read_frame_max(reader, MAX_FRAME).await
}

pub async fn read_frame_max<R: AsyncRead + Unpin>(
    reader: &mut R,
    max: usize,
) -> Result<Vec<u8>, SlskError> {
    let mut len = [0u8; 4];
    reader.read_exact(&mut len).await?;
    let len = u32::from_le_bytes(len) as usize;
    if len > max {
        return Err(SlskError::Malformed("frame too large"));
    }
    let mut body = Vec::with_capacity(len.min(64 * 1024));
    let read = reader.take(len as u64).read_to_end(&mut body).await?;
    if read != len {
        return Err(SlskError::Io(std::io::ErrorKind::UnexpectedEof.into()));
    }
    Ok(body)
}

pub fn compress(data: &[u8]) -> Vec<u8> {
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::fast());
    if encoder.write_all(data).is_err() {
        return Vec::new();
    }
    encoder.finish().unwrap_or_default()
}

#[cfg(test)]
pub fn decompress(data: &[u8]) -> Result<Vec<u8>, SlskError> {
    decompress_max(data, MAX_INFLATED)
}

pub fn decompress_max(data: &[u8], max: usize) -> Result<Vec<u8>, SlskError> {
    let mut out = Vec::new();
    let read = ZlibDecoder::new(data)
        .take(max as u64 + 1)
        .read_to_end(&mut out)
        .map_err(|_| SlskError::Malformed("invalid compressed payload"))?;
    if read > max {
        return Err(SlskError::Malformed("compressed payload too large"));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_larger_than_the_limit_are_refused_without_allocating_them() {
        let mut huge = (u32::MAX).to_le_bytes().to_vec();
        huge.extend_from_slice(&[0u8; 8]);
        assert!(read_frame(&mut huge.as_slice()).await.is_err());
        let mut declared = 1_000_000u32.to_le_bytes().to_vec();
        declared.extend_from_slice(b"short");
        assert!(read_frame(&mut declared.as_slice()).await.is_err());
        let mut small = 4u32.to_le_bytes().to_vec();
        small.extend_from_slice(b"abcd");
        assert!(read_frame_max(&mut small.as_slice(), 2).await.is_err());
        assert_eq!(
            read_frame_max(&mut small.as_slice(), 4).await.unwrap(),
            b"abcd"
        );
    }

    #[test]
    fn decompression_stops_at_the_given_limit() {
        let packed = compress(&vec![0u8; 100_000]);
        assert!(packed.len() < 1000);
        assert!(decompress_max(&packed, 99_999).is_err());
        assert_eq!(decompress_max(&packed, 100_000).unwrap().len(), 100_000);
    }

    #[test]
    fn round_trips_every_primitive() {
        let bytes = Writer::new()
            .u8(7)
            .bool(true)
            .u32(0xdead_beef)
            .u64(1 << 40)
            .str("héllo")
            .finish();
        let mut reader = Reader::new(&bytes);
        assert_eq!(reader.u8().unwrap(), 7);
        assert!(reader.bool().unwrap());
        assert_eq!(reader.u32().unwrap(), 0xdead_beef);
        assert_eq!(reader.u64().unwrap(), 1 << 40);
        assert_eq!(reader.str().unwrap(), "héllo");
        assert_eq!(reader.remaining(), 0);
    }

    #[test]
    fn truncated_input_is_an_error_not_a_panic() {
        let mut reader = Reader::new(&[5, 0, 0, 0, b'a']);
        assert!(reader.str().is_err());
        assert!(Reader::new(&[1, 2]).u32().is_err());
    }

    #[test]
    fn implausible_counts_are_rejected_before_allocating() {
        let bytes = Writer::new().u32(u32::MAX).finish();
        assert!(Reader::new(&bytes).count(1).is_err());
    }

    #[test]
    fn latin1_text_is_decoded() {
        let mut reader = Reader::new(&[1, 0, 0, 0, 0xe9]);
        assert_eq!(reader.str().unwrap(), "é");
    }

    #[test]
    fn framing_prefixes_length_and_code() {
        let framed = Writer::new().u32(9).frame32(26);
        assert_eq!(framed, [8, 0, 0, 0, 26, 0, 0, 0, 9, 0, 0, 0]);
        assert_eq!(Writer::new().frame8(1), [1, 0, 0, 0, 1]);
    }

    #[test]
    fn compression_round_trips_and_bounds_output() {
        let data = vec![42u8; 100_000];
        let packed = compress(&data);
        assert!(packed.len() < data.len());
        assert_eq!(decompress(&packed).unwrap(), data);
        assert!(decompress(b"garbage").is_err());
    }

    #[tokio::test]
    async fn oversized_frames_are_refused() {
        let mut input: &[u8] = &[0xff, 0xff, 0xff, 0x7f];
        assert!(read_frame(&mut input).await.is_err());
    }
}
