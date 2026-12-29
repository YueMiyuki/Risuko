use std::net::SocketAddrV4;

use bytes::BytesMut;
use risuko_http::{BoxedIo, ProxyConnector};
use tokio::io::AsyncWriteExt;
use tokio::time::{timeout, Duration};

use crate::protocol::{read_frame, Ed2kPacket};

const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct Connection {
    stream: BoxedIo,
    buf: BytesMut,
}

impl Connection {
    pub async fn open(
        proxy: &ProxyConnector,
        addr: SocketAddrV4,
        connect_timeout: Duration,
    ) -> Result<Self, String> {
        let stream = timeout(
            connect_timeout,
            proxy.connect_tcp(&addr.ip().to_string(), addr.port()),
        )
        .await
        .map_err(|_| format!("Timed out connecting to {addr}"))?
        .map_err(|e| format!("Failed to connect to {addr}: {e}"))?;
        Ok(Self {
            stream,
            buf: BytesMut::new(),
        })
    }

    pub async fn send(&mut self, packet: &Ed2kPacket) -> Result<(), String> {
        timeout(WRITE_TIMEOUT, self.stream.write_all(&packet.encode()))
            .await
            .map_err(|_| "send timed out".to_string())?
            .map_err(|e| format!("send failed: {e}"))
    }

    pub async fn recv(&mut self) -> Result<Ed2kPacket, String> {
        read_frame(&mut self.stream, &mut self.buf)
            .await
            .map_err(|e| e.to_string())
    }
}
