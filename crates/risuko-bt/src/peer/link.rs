use std::io;

use bytes::BytesMut;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;

use crate::utp::UtpStream;
use crate::wire::mse::{self, MseRc4};

pub(super) type Reader = Box<dyn AsyncRead + Unpin + Send>;
pub(super) type Writer = Box<dyn AsyncWrite + Unpin + Send>;

pub(super) struct RecvHalf {
    pub(super) io: Reader,
    pub(super) buf: BytesMut,
    pub(super) cipher: Option<MseRc4>,
}

pub(super) struct SendHalf {
    pub(super) io: Writer,
    pub(super) cipher: Option<MseRc4>,
    // A TLS tunnel holds bytes back until flushed, while a µTP flush waits for every ack
    pub(super) needs_flush: bool,
}

pub(super) struct Link {
    pub(super) recv: RecvHalf,
    pub(super) send: SendHalf,
    pub(super) utp: bool,
}

impl Link {
    fn new(io: Reader, writer: Writer) -> Self {
        Self {
            recv: RecvHalf {
                io,
                buf: BytesMut::new(),
                cipher: None,
            },
            send: SendHalf {
                io: writer,
                cipher: None,
                needs_flush: false,
            },
            utp: false,
        }
    }

    pub(super) fn tcp(stream: TcpStream) -> Self {
        let (reader, writer) = stream.into_split();
        Self::new(Box::new(reader), Box::new(writer))
    }

    pub(super) fn utp(stream: UtpStream) -> Self {
        let (reader, writer) = tokio::io::split(stream);
        let mut link = Self::new(Box::new(reader), Box::new(writer));
        link.utp = true;
        link
    }

    pub(super) fn proxied(stream: risuko_http::BoxedIo) -> Self {
        let (reader, writer) = tokio::io::split(stream);
        let mut link = Self::new(Box::new(reader), Box::new(writer));
        link.send.needs_flush = true;
        link
    }
}

impl RecvHalf {
    async fn fill(&mut self) -> io::Result<()> {
        self.buf.reserve(512);
        match self.io.read_buf(&mut self.buf).await? {
            0 => Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "eof during handshake",
            )),
            _ => Ok(()),
        }
    }

    pub(super) async fn take(&mut self, len: usize) -> io::Result<BytesMut> {
        while self.buf.len() < len {
            self.fill().await?;
        }
        Ok(self.buf.split_to(len))
    }

    pub(super) async fn find(&mut self, needle: &[u8], limit: usize) -> io::Result<usize> {
        let mut from = 0;
        loop {
            if let Some(at) = mse::find_subsequence_from(&self.buf, needle, from) {
                return Ok(at);
            }
            if self.buf.len() >= limit {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "mse sync pattern not found",
                ));
            }
            from = mse::scan_start_after_append(self.buf.len(), needle.len());
            self.fill().await?;
        }
    }
}

impl SendHalf {
    pub(super) async fn send(&mut self, mut bytes: Vec<u8>) -> io::Result<()> {
        if let Some(cipher) = &mut self.cipher {
            cipher.apply_keystream(&mut bytes);
        }
        self.io.write_all(&bytes).await?;
        if self.needs_flush {
            self.io.flush().await?;
        }
        Ok(())
    }
}
