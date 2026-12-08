use std::io;

use bytes::{Buf, BytesMut};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

const MAX_WS_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum WsMessage {
    Text(String),
    Binary(Vec<u8>),
    Ping(Vec<u8>),
    Pong(Vec<u8>),
    Close(Option<u16>),
}

pub(crate) struct ServerWebSocket<S> {
    io: S,
    read_buf: BytesMut,
    frag_opcode: Option<u8>,
    frag_buf: Vec<u8>,
    closed: bool,
}

impl<S: AsyncRead + AsyncWrite + Unpin> ServerWebSocket<S> {
    pub(crate) fn new(io: S) -> Self {
        Self {
            io,
            read_buf: BytesMut::with_capacity(4096),
            frag_opcode: None,
            frag_buf: Vec::new(),
            closed: false,
        }
    }

    pub(crate) async fn next_message(&mut self) -> Option<io::Result<WsMessage>> {
        if self.closed {
            return None;
        }
        loop {
            match self.try_decode_frame() {
                Ok(Some(msg)) => {
                    if let WsMessage::Close(code) = &msg {
                        self.closed = true;
                        let _ = self.send_close(*code).await;
                    }
                    return Some(Ok(msg));
                }
                Ok(None) => {}
                Err(err) => {
                    self.closed = true;
                    let _ = self.send_close(Some(1002)).await;
                    return Some(Err(err));
                }
            }
            match self.io.read_buf(&mut self.read_buf).await {
                Ok(0) => {
                    self.closed = true;
                    return None;
                }
                Ok(_) => {}
                Err(err) => {
                    self.closed = true;
                    return Some(Err(err));
                }
            }
        }
    }

    fn try_decode_frame(&mut self) -> io::Result<Option<WsMessage>> {
        loop {
            if self.read_buf.len() < 2 {
                return Ok(None);
            }
            let b0 = self.read_buf[0];
            let b1 = self.read_buf[1];
            let fin = (b0 & 0x80) != 0;
            let rsv = b0 & 0x70;
            let opcode = b0 & 0x0f;
            let masked = (b1 & 0x80) != 0;
            let len7 = b1 & 0x7f;

            if rsv != 0 {
                return Err(proto_err("non-zero RSV bits"));
            }
            if !masked {
                return Err(proto_err("unmasked client frame"));
            }

            let (payload_len, mask_offset) = match len7 {
                0..=125 => (usize::from(len7), 2usize),
                126 => {
                    if self.read_buf.len() < 4 {
                        return Ok(None);
                    }
                    let len = u16::from_be_bytes([self.read_buf[2], self.read_buf[3]]);
                    (usize::from(len), 4usize)
                }
                127 => {
                    if self.read_buf.len() < 10 {
                        return Ok(None);
                    }
                    let raw = u64::from_be_bytes([
                        self.read_buf[2],
                        self.read_buf[3],
                        self.read_buf[4],
                        self.read_buf[5],
                        self.read_buf[6],
                        self.read_buf[7],
                        self.read_buf[8],
                        self.read_buf[9],
                    ]);
                    if (raw >> 63) != 0 {
                        return Err(proto_err("invalid 64-bit frame length"));
                    }
                    let len = usize::try_from(raw)
                        .map_err(|_| proto_err("frame length exceeds addressable memory"))?;
                    (len, 10usize)
                }
                _ => unreachable!(),
            };

            let is_control = opcode >= 0x8;
            if is_control && (!fin || payload_len > 125) {
                return Err(proto_err("invalid control frame"));
            }
            if payload_len > MAX_WS_MESSAGE_BYTES {
                return Err(proto_err("frame exceeds maximum message size"));
            }

            let header_len = mask_offset + 4;
            let total_len = header_len
                .checked_add(payload_len)
                .ok_or_else(|| proto_err("frame size overflow"))?;
            if self.read_buf.len() < total_len {
                return Ok(None);
            }

            let mask = [
                self.read_buf[mask_offset],
                self.read_buf[mask_offset + 1],
                self.read_buf[mask_offset + 2],
                self.read_buf[mask_offset + 3],
            ];
            self.read_buf.advance(header_len);
            let mut payload = self.read_buf.split_to(payload_len).to_vec();
            for (i, byte) in payload.iter_mut().enumerate() {
                *byte ^= mask[i & 3];
            }

            match opcode {
                0x0 => {
                    let Some(active) = self.frag_opcode else {
                        return Err(proto_err("unexpected continuation frame"));
                    };
                    if self.frag_buf.len().saturating_add(payload.len()) > MAX_WS_MESSAGE_BYTES {
                        return Err(proto_err("fragmented message exceeds maximum size"));
                    }
                    self.frag_buf.extend_from_slice(&payload);
                    if fin {
                        self.frag_opcode = None;
                        let data = std::mem::take(&mut self.frag_buf);
                        return Ok(Some(finish_data_message(active, data)?));
                    }
                }
                0x1 | 0x2 => {
                    if self.frag_opcode.is_some() {
                        return Err(proto_err("new data frame during unfinished fragmentation"));
                    }
                    if fin {
                        return Ok(Some(finish_data_message(opcode, payload)?));
                    }
                    self.frag_opcode = Some(opcode);
                    self.frag_buf = payload;
                }
                0x8 => {
                    let code = match payload.len() {
                        0 => None,
                        1 => return Err(proto_err("close frame with 1-byte payload")),
                        _ => {
                            let code = u16::from_be_bytes([payload[0], payload[1]]);
                            if std::str::from_utf8(&payload[2..]).is_err() {
                                return Err(proto_err("close reason is not valid UTF-8"));
                            }
                            Some(code)
                        }
                    };
                    return Ok(Some(WsMessage::Close(code)));
                }
                0x9 => return Ok(Some(WsMessage::Ping(payload))),
                0xA => return Ok(Some(WsMessage::Pong(payload))),
                _ => return Err(proto_err("unsupported websocket opcode")),
            }
        }
    }

    pub(crate) async fn send_text(&mut self, text: &str) -> io::Result<()> {
        self.write_frame(0x1, text.as_bytes()).await
    }

    pub(crate) async fn send_pong(&mut self, payload: &[u8]) -> io::Result<()> {
        let len = payload.len().min(125);
        self.write_frame(0xA, &payload[..len]).await
    }

    pub(crate) async fn send_close(&mut self, code: Option<u16>) -> io::Result<()> {
        let payload;
        let slice: &[u8] = match code {
            Some(c) => {
                payload = c.to_be_bytes();
                &payload
            }
            None => &[],
        };
        self.write_frame(0x8, slice).await
    }

    async fn write_frame(&mut self, opcode: u8, payload: &[u8]) -> io::Result<()> {
        let mut header = [0u8; 10];
        header[0] = 0x80 | (opcode & 0x0f);
        let len = payload.len();
        let header_len = if len <= 125 {
            header[1] = len as u8;
            2
        } else if len <= usize::from(u16::MAX) {
            header[1] = 126;
            header[2..4].copy_from_slice(&(len as u16).to_be_bytes());
            4
        } else {
            header[1] = 127;
            header[2..10].copy_from_slice(&(len as u64).to_be_bytes());
            10
        };
        self.io.write_all(&header[..header_len]).await?;
        if !payload.is_empty() {
            self.io.write_all(payload).await?;
        }
        self.io.flush().await
    }
}

fn finish_data_message(opcode: u8, payload: Vec<u8>) -> io::Result<WsMessage> {
    if opcode == 0x1 {
        let text =
            String::from_utf8(payload).map_err(|_| proto_err("text message is not valid UTF-8"))?;
        Ok(WsMessage::Text(text))
    } else {
        Ok(WsMessage::Binary(payload))
    }
}

fn proto_err(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn client_frame(fin: bool, opcode: u8, payload: &[u8]) -> Vec<u8> {
        let mask = [0x37u8, 0xfa, 0x21, 0x3d];
        let mut out = Vec::new();
        out.push((if fin { 0x80 } else { 0 }) | (opcode & 0x0f));
        let len = payload.len();
        if len <= 125 {
            out.push(0x80 | (len as u8));
        } else if len <= usize::from(u16::MAX) {
            out.push(0x80 | 126);
            out.extend_from_slice(&(len as u16).to_be_bytes());
        } else {
            out.push(0x80 | 127);
            out.extend_from_slice(&(len as u64).to_be_bytes());
        }
        out.extend_from_slice(&mask);
        for (i, &b) in payload.iter().enumerate() {
            out.push(b ^ mask[i & 3]);
        }
        out
    }

    #[tokio::test]
    async fn decodes_fragmented_text_with_interleaved_ping_and_sends_unmasked() {
        let (mut client, server) = tokio::io::duplex(4096);
        let mut ws = ServerWebSocket::new(server);

        let mut wire = Vec::new();
        wire.extend(client_frame(false, 0x1, b"hello "));
        wire.extend(client_frame(true, 0x9, b"hb"));
        wire.extend(client_frame(true, 0x0, b"world"));
        wire.extend(client_frame(true, 0x8, &1000u16.to_be_bytes()));
        client.write_all(&wire).await.unwrap();

        assert_eq!(
            ws.next_message().await.unwrap().unwrap(),
            WsMessage::Ping(b"hb".to_vec())
        );
        ws.send_pong(b"hb").await.unwrap();
        assert_eq!(
            ws.next_message().await.unwrap().unwrap(),
            WsMessage::Text("hello world".into())
        );
        ws.send_text("ok").await.unwrap();
        assert_eq!(
            ws.next_message().await.unwrap().unwrap(),
            WsMessage::Close(Some(1000))
        );

        let mut reply = [0u8; 12];
        client.read_exact(&mut reply).await.unwrap();
        assert_eq!(&reply[0..4], &[0x8a, 0x02, b'h', b'b']);
        assert_eq!(&reply[4..8], &[0x81, 0x02, b'o', b'k']);
        assert_eq!(&reply[8..12], &[0x88, 0x02, 0x03, 0xe8]);
    }

    #[tokio::test]
    async fn rejects_unmasked_client_frame() {
        let (mut client, server) = tokio::io::duplex(256);
        let mut ws = ServerWebSocket::new(server);
        client.write_all(&[0x81, 0x02, b'h', b'i']).await.unwrap();
        assert!(ws.next_message().await.unwrap().is_err());
    }
}
