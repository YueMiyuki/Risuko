use bytes::Bytes;
use flate2::{Crc, Decompress, FlushDecompress, Status};
use futures_util::StreamExt;
use http_body::Frame;
use http_body_util::{BodyDataStream, BodyExt, StreamBody};

use crate::body::RespBody;
use crate::error::Error;

const OUT_CHUNK_CAP: usize = 64 * 1024;

#[derive(Clone, Copy)]
enum Mode {
    Gzip,
    Zlib,
}

enum GzipPhase {
    Header,
    ExtraLen,
    Extra(usize),
    Name,
    Comment,
    HeaderCrc,
    Deflate,
    Trailer,
}

struct DecompressState {
    stream: BodyDataStream<RespBody>,
    mode: Mode,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
    saw_any: bool,
    gzip_phase: GzipPhase,
    gzip_flags: u8,
    header_crc: Crc,
    data_crc: Crc,
    deflate: Decompress,
    zlib_done: bool,
}

impl DecompressState {
    fn new(body: RespBody, mode: Mode) -> Self {
        Self {
            stream: body.into_data_stream(),
            mode,
            buf: Vec::new(),
            pos: 0,
            eof: false,
            saw_any: false,
            gzip_phase: GzipPhase::Header,
            gzip_flags: 0,
            header_crc: Crc::new(),
            data_crc: Crc::new(),
            deflate: Decompress::new(matches!(mode, Mode::Zlib)),
            zlib_done: false,
        }
    }

    fn avail(&self) -> &[u8] {
        &self.buf[self.pos..]
    }

    fn consume(&mut self, n: usize) {
        self.pos += n;
        if self.pos == self.buf.len() {
            self.buf.clear();
            self.pos = 0;
        } else if self.pos >= 16 * 1024 {
            self.buf.drain(..self.pos);
            self.pos = 0;
        }
    }

    async fn fill(&mut self) -> Result<bool, Error> {
        if self.eof {
            return Ok(false);
        }
        loop {
            match self.stream.next().await {
                Some(Ok(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    self.saw_any = true;
                    if self.pos > 0 && self.pos == self.buf.len() {
                        self.buf.clear();
                        self.pos = 0;
                    }
                    self.buf.extend_from_slice(&chunk);
                    return Ok(true);
                }
                Some(Err(err)) => return Err(err),
                None => {
                    self.eof = true;
                    return Ok(false);
                }
            }
        }
    }

    fn next_gzip_header_phase(&self, after: u8) -> GzipPhase {
        if after < 1 && (self.gzip_flags & 0x04) != 0 {
            GzipPhase::ExtraLen
        } else if after < 2 && (self.gzip_flags & 0x08) != 0 {
            GzipPhase::Name
        } else if after < 3 && (self.gzip_flags & 0x10) != 0 {
            GzipPhase::Comment
        } else if after < 4 && (self.gzip_flags & 0x02) != 0 {
            GzipPhase::HeaderCrc
        } else {
            GzipPhase::Deflate
        }
    }

    async fn step_gzip(&mut self) -> Result<Option<Bytes>, Error> {
        let mut out = vec![0u8; OUT_CHUNK_CAP];
        loop {
            match self.gzip_phase {
                GzipPhase::Header => {
                    while self.avail().len() < 10 {
                        if !self.fill().await? {
                            if self.avail().is_empty() {
                                return Ok(None);
                            }
                            return Err(Error::Body("truncated gzip header".into()));
                        }
                    }
                    let hdr = self.avail()[..10].to_vec();
                    if hdr[0] != 0x1f || hdr[1] != 0x8b || hdr[2] != 0x08 {
                        return Err(Error::Body("invalid gzip header".into()));
                    }
                    if (hdr[3] & 0xe0) != 0 {
                        return Err(Error::Body("invalid gzip header flags".into()));
                    }
                    self.gzip_flags = hdr[3];
                    self.header_crc = Crc::new();
                    self.header_crc.update(&hdr);
                    self.data_crc = Crc::new();
                    self.deflate.reset(false);
                    self.consume(10);
                    self.gzip_phase = self.next_gzip_header_phase(0);
                }
                GzipPhase::ExtraLen => {
                    while self.avail().len() < 2 {
                        if !self.fill().await? {
                            return Err(Error::Body("truncated gzip extra length".into()));
                        }
                    }
                    let len_bytes = [self.avail()[0], self.avail()[1]];
                    self.header_crc.update(&len_bytes);
                    self.consume(2);
                    let xlen = u16::from_le_bytes(len_bytes) as usize;
                    self.gzip_phase = GzipPhase::Extra(xlen);
                }
                GzipPhase::Extra(mut rem) => {
                    while rem > 0 {
                        if self.avail().is_empty() && !self.fill().await? {
                            return Err(Error::Body("truncated gzip extra field".into()));
                        }
                        let take = rem.min(self.buf.len() - self.pos);
                        self.header_crc.update(&self.buf[self.pos..self.pos + take]);
                        self.consume(take);
                        rem -= take;
                    }
                    self.gzip_phase = self.next_gzip_header_phase(1);
                }
                GzipPhase::Name => {
                    self.skip_cstring().await?;
                    self.gzip_phase = self.next_gzip_header_phase(2);
                }
                GzipPhase::Comment => {
                    self.skip_cstring().await?;
                    self.gzip_phase = self.next_gzip_header_phase(3);
                }
                GzipPhase::HeaderCrc => {
                    while self.avail().len() < 2 {
                        if !self.fill().await? {
                            return Err(Error::Body("truncated gzip header crc".into()));
                        }
                    }
                    let expected = u16::from_le_bytes([self.avail()[0], self.avail()[1]]);
                    self.consume(2);
                    if (self.header_crc.sum() as u16) != expected {
                        return Err(Error::Body("gzip header crc mismatch".into()));
                    }
                    self.gzip_phase = GzipPhase::Deflate;
                }
                GzipPhase::Deflate => {
                    if self.avail().is_empty() && !self.eof {
                        let _ = self.fill().await?;
                    }
                    let flush = if self.eof && self.avail().is_empty() {
                        FlushDecompress::Finish
                    } else {
                        FlushDecompress::None
                    };
                    let before_in = self.deflate.total_in();
                    let before_out = self.deflate.total_out();
                    let status = self
                        .deflate
                        .decompress(&self.buf[self.pos..], &mut out, flush)
                        .map_err(|e| Error::Body(format!("gzip decompress failed: {e}")))?;
                    let consumed = (self.deflate.total_in() - before_in) as usize;
                    let produced = (self.deflate.total_out() - before_out) as usize;
                    self.consume(consumed);
                    if produced > 0 {
                        self.data_crc.update(&out[..produced]);
                    }
                    if status == Status::StreamEnd {
                        self.gzip_phase = GzipPhase::Trailer;
                    }
                    if produced > 0 {
                        out.truncate(produced);
                        return Ok(Some(Bytes::from(out)));
                    }
                    if status == Status::StreamEnd {
                        continue;
                    }
                    if consumed == 0 && !self.fill().await? {
                        return Err(Error::Body("unexpected EOF in gzip stream".into()));
                    }
                }
                GzipPhase::Trailer => {
                    while self.avail().len() < 8 {
                        if !self.fill().await? {
                            return Err(Error::Body("truncated gzip trailer".into()));
                        }
                    }
                    let t = &self.avail()[..8];
                    let expected_crc = u32::from_le_bytes([t[0], t[1], t[2], t[3]]);
                    let expected_isize = u32::from_le_bytes([t[4], t[5], t[6], t[7]]);
                    self.consume(8);
                    if self.data_crc.sum() != expected_crc
                        || self.data_crc.amount() != expected_isize
                    {
                        return Err(Error::Body("gzip trailer crc/size mismatch".into()));
                    }
                    self.gzip_phase = GzipPhase::Header;
                }
            }
        }
    }

    async fn skip_cstring(&mut self) -> Result<(), Error> {
        loop {
            if self.avail().is_empty() && !self.fill().await? {
                return Err(Error::Body("truncated gzip header string".into()));
            }
            if let Some(nul) = self.buf[self.pos..].iter().position(|&b| b == 0) {
                let take = nul + 1;
                self.header_crc.update(&self.buf[self.pos..self.pos + take]);
                self.consume(take);
                return Ok(());
            }
            let take = self.buf.len() - self.pos;
            self.header_crc.update(&self.buf[self.pos..self.pos + take]);
            self.consume(take);
        }
    }

    async fn step_zlib(&mut self) -> Result<Option<Bytes>, Error> {
        if self.zlib_done {
            return Ok(None);
        }
        let mut out = vec![0u8; OUT_CHUNK_CAP];
        loop {
            if self.avail().is_empty() && !self.eof {
                let _ = self.fill().await?;
            }
            if !self.saw_any && self.eof {
                self.zlib_done = true;
                return Ok(None);
            }
            let flush = if self.eof && self.avail().is_empty() {
                FlushDecompress::Finish
            } else {
                FlushDecompress::None
            };
            let before_in = self.deflate.total_in();
            let before_out = self.deflate.total_out();
            let status = self
                .deflate
                .decompress(&self.buf[self.pos..], &mut out, flush)
                .map_err(|e| Error::Body(format!("deflate decompress failed: {e}")))?;
            let consumed = (self.deflate.total_in() - before_in) as usize;
            let produced = (self.deflate.total_out() - before_out) as usize;
            self.consume(consumed);
            if status == Status::StreamEnd {
                self.zlib_done = true;
            }
            if produced > 0 {
                out.truncate(produced);
                return Ok(Some(Bytes::from(out)));
            }
            if self.zlib_done {
                return Ok(None);
            }
            if consumed == 0 && !self.fill().await? {
                return Err(Error::Body("unexpected EOF in deflate stream".into()));
            }
        }
    }

    async fn next_chunk(&mut self) -> Result<Option<Bytes>, Error> {
        match self.mode {
            Mode::Gzip => self.step_gzip().await,
            Mode::Zlib => self.step_zlib().await,
        }
    }
}

pub(crate) fn maybe_decompress(body: RespBody, encoding: Option<&str>) -> RespBody {
    let mode = match encoding {
        Some("gzip" | "x-gzip") => Mode::Gzip,
        Some("deflate" | "x-deflate") => Mode::Zlib,
        _ => return body,
    };
    let state = DecompressState::new(body, mode);
    let stream = futures_util::stream::try_unfold(state, |mut state| async move {
        match state.next_chunk().await? {
            Some(bytes) => Ok(Some((Frame::data(bytes), state))),
            None => Ok(None),
        }
    });
    BodyExt::boxed(StreamBody::new(stream))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::write::{GzEncoder, ZlibEncoder};
    use flate2::{Compression, GzBuilder};
    use http_body_util::{Full, StreamBody};

    use super::*;

    fn gzip(data: &[u8]) -> Vec<u8> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn zlib(data: &[u8]) -> Vec<u8> {
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(data).unwrap();
        encoder.finish().unwrap()
    }

    fn chunked_body(data: &[u8], chunk_size: usize) -> RespBody {
        let chunks: Vec<Result<Frame<Bytes>, Error>> = data
            .chunks(chunk_size)
            .map(|c| Ok(Frame::data(Bytes::copy_from_slice(c))))
            .collect();
        BodyExt::boxed(StreamBody::new(futures_util::stream::iter(chunks)))
    }

    #[tokio::test]
    async fn gzip_decodes_every_member() {
        let mut data = gzip(b"hello ");
        data.extend(gzip(b"world"));
        let body: RespBody = Full::new(Bytes::from(data))
            .map_err(|never| match never {})
            .boxed();
        let decoded = maybe_decompress(body, Some("gzip"))
            .collect()
            .await
            .unwrap()
            .to_bytes();
        assert_eq!(&decoded[..], b"hello world");
    }

    #[tokio::test]
    async fn gzip_decodes_byte_by_byte_with_optional_headers() {
        let mut enc = GzBuilder::new()
            .filename("test.txt")
            .comment("risuko")
            .extra(b"EX12".to_vec())
            .write(Vec::new(), Compression::default());
        enc.write_all(b"chunked payload across header fields")
            .unwrap();
        let data = enc.finish().unwrap();
        let decoded = maybe_decompress(chunked_body(&data, 1), Some("gzip"))
            .collect()
            .await
            .unwrap()
            .to_bytes();
        assert_eq!(&decoded[..], b"chunked payload across header fields");
    }

    #[tokio::test]
    async fn gzip_rejects_corrupted_crc() {
        let mut data = gzip(b"integrity check");
        let last = data.len() - 6;
        data[last] ^= 0xff;
        let body: RespBody = Full::new(Bytes::from(data))
            .map_err(|never| match never {})
            .boxed();
        assert!(maybe_decompress(body, Some("gzip"))
            .collect()
            .await
            .is_err());
    }

    #[tokio::test]
    async fn zlib_decodes_chunked_stream() {
        let payload = b"zlib deflate stream test".repeat(128);
        let data = zlib(&payload);
        let decoded = maybe_decompress(chunked_body(&data, 7), Some("deflate"))
            .collect()
            .await
            .unwrap()
            .to_bytes();
        assert_eq!(&decoded[..], &payload[..]);
    }
}
