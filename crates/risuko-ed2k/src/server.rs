use std::net::SocketAddrV4;

use risuko_http::ProxyConnector;
use tokio::time::Duration;

use crate::conn::Connection;
use crate::protocol::*;

const SERVER_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub(crate) const SERVER_LOGIN_TIMEOUT: Duration = Duration::from_secs(30);

pub(crate) struct ServerConnection(Connection);

impl ServerConnection {
    pub async fn login(
        addr: SocketAddrV4,
        client_hash: [u8; 16],
        client_port: u16,
        kad_udp_port: Option<u16>,
        proxy: &ProxyConnector,
    ) -> Result<Self, String> {
        let mut conn = Connection::open(proxy, addr, SERVER_CONNECT_TIMEOUT).await?;
        conn.send(&build_login(&client_hash, client_port, kad_udp_port))
            .await?;
        conn.send(&build_offer_files(&[])).await?;
        Ok(Self(conn))
    }

    pub async fn recv(&mut self) -> Result<ServerEvent, String> {
        loop {
            let packet = self.0.recv().await?;
            match parse_server_packet(&packet) {
                Some(event) => return Ok(event),
                None => tracing::trace!("[ed2k] ignored server packet {:#04x}", packet.opcode),
            }
        }
    }

    pub async fn send(&mut self, packet: &Ed2kPacket) -> Result<(), String> {
        self.0.send(packet).await
    }
}
