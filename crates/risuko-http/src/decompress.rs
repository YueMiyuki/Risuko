use std::io::{self, BufRead, Read};

use bytes::{Buf, Bytes, BytesMut};
use flate2::bufread::{MultiGzDecoder, ZlibDecoder};
use futures_util::StreamExt;
use http_body::Frame;
use http_body_util::{BodyExt, StreamBody};

use crate::body::RespBody;
use crate::error::Error;

const OUTPUT_CHUNK: usize = 64 * 1024;

#[derive(Clone, Copy)]
pub(crate) enum Encoding {
    Gzip,
    Deflate,
}

impl Encoding {
    pub(crate) fn from_header(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "gzip" | "x-gzip" => Some(Self::Gzip),
            "deflate" | "x-deflate" => Some(Self::Deflate),
            _ => None,
        }
    }
}

// The part of the body that has arrived; the decoders resume after `WouldBlock`
#[derive(Default)]
struct Feed {
    chunk: Bytes,
    has_ended: bool,
}

impl Read for Feed {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let n = self.fill_buf()?.len().min(out.len());
        out[..n].copy_from_slice(&self.chunk[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for Feed {
    fn fill_buf(&mut self) -> io::Result<&[u8]> {
        if self.chunk.is_empty() && !self.has_ended {
            return Err(io::ErrorKind::WouldBlock.into());
        }
        Ok(&self.chunk)
    }

    fn consume(&mut self, n: usize) {
        self.chunk.advance(n);
    }
}

enum Decoder {
    Gzip(MultiGzDecoder<Feed>),
    Deflate(ZlibDecoder<Feed>),
}

impl Decoder {
    fn feed(&mut self) -> &mut Feed {
        match self {
            Self::Gzip(decoder) => decoder.get_mut(),
            Self::Deflate(decoder) => decoder.get_mut(),
        }
    }

    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        match self {
            Self::Gzip(decoder) => decoder.read(out),
            Self::Deflate(decoder) => decoder.read(out),
        }
    }
}

pub(crate) fn decode(body: RespBody, encoding: Encoding) -> RespBody {
    let decoder = match encoding {
        Encoding::Gzip => Decoder::Gzip(MultiGzDecoder::new(Feed::default())),
        Encoding::Deflate => Decoder::Deflate(ZlibDecoder::new(Feed::default())),
    };
    let state = (body.into_data_stream(), decoder, BytesMut::new(), false);
    let frames = futures_util::stream::try_unfold(
        state,
        |(mut body, mut decoder, mut out, mut has_data)| async move {
            loop {
                // An empty body is an empty answer, not a truncated stream
                if decoder.feed().has_ended && !has_data {
                    return Ok(None);
                }
                out.resize(OUTPUT_CHUNK, 0);
                match decoder.read(&mut out) {
                    Ok(0) => return Ok(None),
                    Ok(n) => {
                        let frame = Frame::data(out.split_to(n).freeze());
                        return Ok(Some((frame, (body, decoder, out, has_data))));
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => match body.next().await {
                        Some(chunk) => {
                            let chunk = chunk?;
                            has_data |= !chunk.is_empty();
                            decoder.feed().chunk = chunk;
                        }
                        None => decoder.feed().has_ended = true,
                    },
                    Err(e) => return Err(Error::Body(format!("decompression failed: {e}"))),
                }
            }
        },
    );
    BodyExt::boxed(StreamBody::new(Box::pin(frames)))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    use flate2::write::{GzEncoder, ZlibEncoder};
    use flate2::{Compression, GzBuilder};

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

    async fn decoded(data: &[u8], chunk_size: usize, encoding: Encoding) -> Option<Vec<u8>> {
        let chunks: Vec<Result<Frame<Bytes>, Error>> = data
            .chunks(chunk_size)
            .map(|c| Ok(Frame::data(Bytes::copy_from_slice(c))))
            .collect();
        let body = BodyExt::boxed(StreamBody::new(futures_util::stream::iter(chunks)));
        let collected = decode(body, encoding).collect().await.ok()?;
        Some(collected.to_bytes().to_vec())
    }

    #[tokio::test]
    async fn gzip_reads_every_member_and_optional_header_field_byte_by_byte() {
        let mut encoder = GzBuilder::new()
            .filename("test.txt")
            .comment("risuko")
            .extra(b"EX12".to_vec())
            .write(Vec::new(), Compression::default());
        encoder.write_all(b"hello ").unwrap();
        let mut data = encoder.finish().unwrap();
        data.extend(gzip(b"world"));
        assert_eq!(
            decoded(&data, 1, Encoding::Gzip).await.unwrap(),
            b"hello world"
        );
    }

    #[tokio::test]
    async fn output_larger_than_one_chunk_arrives_whole() {
        let payload = vec![b'r'; 3 * OUTPUT_CHUNK + 7];
        for (data, encoding) in [
            (gzip(&payload), Encoding::Gzip),
            (zlib(&payload), Encoding::Deflate),
        ] {
            assert_eq!(decoded(&data, 7, encoding).await.unwrap(), payload);
        }
    }

    #[tokio::test]
    async fn everything_a_chunk_holds_arrives_before_the_next_one() {
        let payload = vec![b'r'; 3 * OUTPUT_CHUNK + 7];
        let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
        encoder.write_all(&payload).unwrap();
        encoder.flush().unwrap();
        let sent = Ok::<_, Error>(Frame::data(Bytes::from(encoder.get_ref().clone())));
        let stalled = futures_util::stream::iter([sent]).chain(futures_util::stream::pending());
        let mut body = decode(
            BodyExt::boxed(StreamBody::new(Box::pin(stalled))),
            Encoding::Deflate,
        );
        let mut received = 0;
        while received < payload.len() {
            let frame = tokio::time::timeout(std::time::Duration::from_secs(5), body.frame())
                .await
                .unwrap_or_else(|_| panic!("held back after {received} bytes"));
            received += frame.unwrap().unwrap().into_data().unwrap().len();
        }
    }

    #[tokio::test]
    async fn damaged_and_truncated_streams_are_errors_but_an_empty_body_is_not() {
        let good = gzip(b"integrity check");
        let mut damaged = good.clone();
        damaged[good.len() - 6] ^= 0xff;
        assert_eq!(decoded(&damaged, 64, Encoding::Gzip).await, None);
        for (data, encoding) in [
            (good, Encoding::Gzip),
            (zlib(b"integrity check"), Encoding::Deflate),
        ] {
            for length in [1, 8, data.len() - 1] {
                assert_eq!(
                    decoded(&data[..length], 3, encoding).await,
                    None,
                    "{length}"
                );
            }
            assert_eq!(decoded(b"", 1, encoding).await, Some(Vec::new()));
        }
    }
}
