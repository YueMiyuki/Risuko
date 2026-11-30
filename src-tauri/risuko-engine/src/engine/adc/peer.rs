use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader, ReadHalf, WriteHalf};
use tokio::time::timeout;

use super::net::{self, Security, Stream};
use super::proto::Message;

const MAX_LINE: usize = 16 * 1024;
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PeerError {
    SlotsFull,
    NotAvailable,
    Refused(String),
    Failed(String),
}

pub(super) struct Peer {
    reader: BufReader<ReadHalf<Stream>>,
    writer: WriteHalf<Stream>,
}

impl Peer {
    pub async fn open(
        proxy: &risuko_http::ProxyConnector,
        host: &str,
        port: u16,
        security: &Security,
        my_cid: &str,
        token: &str,
    ) -> Result<Self, PeerError> {
        let stream = net::open(proxy, host, port, security)
            .await
            .map_err(PeerError::Failed)?;
        let (reader, writer) = tokio::io::split(stream);
        let mut peer = Self {
            reader: BufReader::with_capacity(64 * 1024, reader),
            writer,
        };
        peer.send("CSUP ADBASE ADTIGR\n").await?;
        peer.expect("SUP").await?;
        peer.send(&format!("CINF ID{my_cid} TO{token}\n")).await?;
        peer.expect("INF").await?;
        Ok(peer)
    }

    async fn send(&mut self, line: &str) -> Result<(), PeerError> {
        self.writer
            .write_all(line.as_bytes())
            .await
            .map_err(|error| PeerError::Failed(error.to_string()))
    }

    async fn read_message(&mut self) -> Result<Message, PeerError> {
        let mut buf = Vec::new();
        let read = async {
            loop {
                let room = (MAX_LINE + 1).saturating_sub(buf.len()) as u64;
                let n = (&mut self.reader)
                    .take(room)
                    .read_until(b'\n', &mut buf)
                    .await
                    .map_err(|error| error.to_string())?;
                if buf.len() > MAX_LINE {
                    return Err("the peer sent an overlong line".to_string());
                }
                if buf.last() != Some(&b'\n') {
                    if n == 0 {
                        return Err("the peer closed the connection".to_string());
                    }
                    continue;
                }
                if let Some(message) = Message::parse(&String::from_utf8_lossy(&buf)) {
                    return Ok(message);
                }
                buf.clear();
            }
        };
        timeout(REPLY_TIMEOUT, read)
            .await
            .map_err(|_| PeerError::Failed("the peer did not answer in time".into()))?
            .map_err(PeerError::Failed)
    }

    fn status_error(message: &Message) -> PeerError {
        let code: u32 = message
            .params
            .first()
            .and_then(|code| code.parse().ok())
            .unwrap_or(0);
        let text = message.params.get(1).cloned().unwrap_or_default();
        match code % 100 {
            53 => PeerError::SlotsFull,
            51 | 52 => PeerError::NotAvailable,
            _ => PeerError::Refused(format!("{text} (code {code})")),
        }
    }

    async fn expect(&mut self, command: &str) -> Result<Message, PeerError> {
        loop {
            let message = self.read_message().await?;
            if message.kind != 'C' {
                continue;
            }
            if message.is(command) {
                return Ok(message);
            }
            if message.is("STA") {
                let severity = message
                    .params
                    .first()
                    .and_then(|code| code.parse::<u32>().ok())
                    .unwrap_or(0)
                    / 100;
                if severity > 0 {
                    return Err(Self::status_error(&message));
                }
            }
        }
    }

    pub async fn request(&mut self, tth: &str, start: u64, len: u64) -> Result<u64, PeerError> {
        self.send(&format!("CGET file TTH/{tth} {start} {len}\n"))
            .await?;
        let reply = self.expect("SND").await?;
        let granted = match reply.params.as_slice() {
            [kind, _, from, bytes, flags @ ..]
                if kind == "file" && !flags.iter().any(|flag| flag == "ZL1") =>
            {
                match (from.parse::<u64>(), bytes.parse::<u64>()) {
                    (Ok(from), Ok(bytes)) if from == start => Some(bytes),
                    _ => None,
                }
            }
            _ => None,
        };
        match granted {
            Some(bytes) if bytes > 0 && bytes <= len => Ok(bytes),
            _ => Err(PeerError::Failed(format!(
                "unexpected reply to a request for {len} bytes at {start}"
            ))),
        }
    }

    pub async fn leaves(&mut self, tth: &str, limit: u64) -> Result<Vec<u8>, PeerError> {
        self.send(&format!(
            "CGET tthl TTH/{tth} 0 -1
"
        ))
        .await?;
        let reply = self.expect("SND").await?;
        let bytes = match reply.params.as_slice() {
            [kind, _, from, bytes, ..] if kind == "tthl" && from == "0" => {
                bytes.parse::<u64>().ok()
            }
            _ => None,
        };
        let Some(bytes) = bytes.filter(|bytes| *bytes > 0 && *bytes <= limit) else {
            return Err(PeerError::Failed(
                "unexpected reply to a request for the hash tree".into(),
            ));
        };
        let mut leaves = vec![0u8; bytes as usize];
        timeout(REPLY_TIMEOUT, self.reader.read_exact(&mut leaves))
            .await
            .map_err(|_| PeerError::Failed("the peer stopped sending the hash tree".into()))?
            .map_err(|error| PeerError::Failed(error.to_string()))?;
        Ok(leaves)
    }

    pub fn body(&mut self) -> &mut BufReader<ReadHalf<Stream>> {
        &mut self.reader
    }
}
