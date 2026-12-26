use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use md5::{Digest, Md5};
use risuko_http::BoxedIo;
use tokio::io::{AsyncWriteExt, ReadHalf, WriteHalf};
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};

use crate::connect::CONNECT_TIMEOUT;
use crate::error::SlskError;
use crate::session::{Inner, SessionConfig};
use crate::waiters::lock;
use crate::wire::{read_frame, Reader, Writer};

const LOGIN_TIMEOUT: Duration = Duration::from_secs(20);
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);
const PING_EVERY: Duration = Duration::from_secs(120);
const MAJOR_VERSION: u32 = 177;
const MINOR_VERSION: u32 = 1;
const LOST: &str = "connection to the server was lost";

#[derive(Debug, Clone, Copy)]
pub(crate) enum PeerAddr {
    Online(SocketAddr),
    NoPort(IpAddr),
    Offline,
}

pub(crate) fn ipv4(value: u32) -> IpAddr {
    IpAddr::V4(Ipv4Addr::from(value))
}

pub(crate) fn peer_port(port: u32) -> Option<u16> {
    u16::try_from(port).ok().filter(|port| *port != 0)
}

fn parse_server_addr(server: &str) -> Result<(String, u16), SlskError> {
    let invalid = || SlskError::Invalid("the server must be host:port".into());
    let (host, port) = server.rsplit_once(':').ok_or_else(invalid)?;
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|port| *port != 0)
        .ok_or_else(invalid)?;
    let host = host
        .strip_prefix('[')
        .and_then(|host| host.strip_suffix(']'))
        .unwrap_or(host)
        .trim();
    if host.is_empty() || host.contains(['[', ']']) {
        return Err(invalid());
    }
    Ok((host.to_string(), port))
}

fn login_frame(user: &str, password: &str) -> Vec<u8> {
    let mut hasher = Md5::new();
    hasher.update(user.as_bytes());
    hasher.update(password.as_bytes());
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Writer::new()
        .str(user)
        .str(password)
        .u32(MAJOR_VERSION)
        .str(&digest)
        .u32(MINOR_VERSION)
        .frame32(1)
}

async fn log_in(cfg: &SessionConfig) -> Result<(BoxedIo, Option<IpAddr>), SlskError> {
    if cfg.username.trim().is_empty() || cfg.password.is_empty() {
        return Err(SlskError::LoginRejected(
            "missing username or password".into(),
        ));
    }
    let (host, port) = parse_server_addr(&cfg.server)?;
    let mut stream = timeout(CONNECT_TIMEOUT * 2, cfg.proxy.connect_tcp(&host, port))
        .await
        .map_err(|_| SlskError::Timeout("connecting to the Soulseek server"))?
        .map_err(|error| std::io::Error::other(error.to_string()))?;
    let request = login_frame(&cfg.username, &cfg.password);
    timeout(LOGIN_TIMEOUT, stream.write_all(&request))
        .await
        .map_err(|_| SlskError::Timeout("sending the login request"))??;
    let reply = timeout(LOGIN_TIMEOUT, read_frame(&mut stream))
        .await
        .map_err(|_| SlskError::Timeout("waiting for the login reply"))??;
    let mut reader = Reader::new(&reply);
    if reader.u32()? != 1 {
        return Err(SlskError::Malformed("unexpected login reply"));
    }
    if !reader.bool()? {
        return Err(SlskError::LoginRejected(reader.str().unwrap_or_default()));
    }
    let public_ip = reader
        .str()
        .and_then(|_| reader.u32())
        .ok()
        .filter(|ip| *ip != 0)
        .map(ipv4);
    Ok((stream, public_ip))
}

pub(crate) async fn sign_in(cfg: SessionConfig) -> Result<Arc<Inner>, SlskError> {
    let (stream, public_ip) = log_in(&cfg).await?;
    let (server_tx, server_rx) = mpsc::unbounded_channel();
    let inner = Inner::new(cfg, server_tx, public_ip);
    // A caller that stops waiting must not leave a signed in session behind
    let abandoned = inner.closed.clone().drop_guard();

    let (reader, writer) = tokio::io::split(stream);
    tokio::spawn(write_to_server(inner.clone(), writer, server_rx));
    inner.spawn(read_from_server(inner.clone(), reader));
    inner.spawn(ping(inner.clone()));

    inner.start_listener().await;
    let port = inner.listening_port.get().copied().unwrap_or(0);
    inner.send_server(Writer::new().u32(u32::from(port)).frame32(2));
    inner.send_server(Writer::new().u32(2).frame32(28));
    inner.advertise_shares();
    if inner.is_sharing() {
        inner.announce_root();
    } else {
        inner.send_server(Writer::new().bool(false).frame32(71));
    }
    inner.send_server(Writer::new().bool(false).frame32(100));
    inner.spawn(crate::upload::schedule(inner.clone()));
    abandoned.disarm();
    Ok(inner)
}

async fn write_to_server(
    inner: Arc<Inner>,
    mut writer: WriteHalf<BoxedIo>,
    mut frames: mpsc::UnboundedReceiver<Vec<u8>>,
) {
    let write = async {
        while let Some(frame) = frames.recv().await {
            let written = timeout(WRITE_TIMEOUT, writer.write_all(&frame)).await;
            if !matches!(written, Ok(Ok(()))) {
                inner.close_with(LOST);
                break;
            }
        }
    };
    inner.closed.run_until_cancelled(write).await;
    let _ = timeout(CONNECT_TIMEOUT, writer.shutdown()).await;
}

async fn read_from_server(inner: Arc<Inner>, mut reader: ReadHalf<BoxedIo>) {
    loop {
        let Ok(frame) = read_frame(&mut reader).await else {
            inner.close_with(LOST);
            return;
        };
        let Some((code, payload)) = frame.split_first_chunk::<4>() else {
            continue;
        };
        let code = u32::from_le_bytes(*code);
        if let Err(error) = inner.on_server_message(code, payload) {
            tracing::debug!("[slsk] bad server message {code}: {error}");
        }
    }
}

async fn ping(inner: Arc<Inner>) {
    loop {
        sleep(PING_EVERY).await;
        inner.send_server(Writer::new().frame32(32));
    }
}

impl Inner {
    fn on_server_message(self: &Arc<Self>, code: u32, payload: &[u8]) -> Result<(), SlskError> {
        let mut reader = Reader::new(payload);
        match code {
            3 => {
                let user = reader.str()?;
                let ip = reader.u32()?;
                let port = reader.u32()?;
                let address = match (ip, peer_port(port)) {
                    (0, _) => PeerAddr::Offline,
                    (_, Some(port)) => PeerAddr::Online(SocketAddr::new(ipv4(ip), port)),
                    (_, None) => PeerAddr::NoPort(ipv4(ip)),
                };
                if ip != 0 {
                    self.record_peer_ip(&user, ipv4(ip));
                }
                self.addresses
                    .answer_all(|(asked, _)| *asked == user, address);
            }
            18 => {
                let user = reader.str()?;
                let kind = reader.str()?;
                let ip = reader.u32()?;
                let port = reader.u32()?;
                let token = reader.u32()?;
                self.on_connect_request(user, kind, ip, port, token);
            }
            26 => {
                let user = reader.str()?;
                let token = reader.u32()?;
                let query = reader.str()?;
                self.on_search_request(user, token, query);
            }
            41 => self.close_as_replaced(),
            93 => self.on_embedded_message(&mut reader)?,
            102 => self.on_possible_parents(&mut reader)?,
            1001 => self.pierces.forget(&reader.u32()?),
            _ => {}
        }
        Ok(())
    }

    pub async fn peer_address(&self, user: &str) -> Option<PeerAddr> {
        let mut waiting = self.addresses.wait((user.to_string(), self.new_id()));
        self.send_server(Writer::new().str(user).frame32(3));
        timeout(CONNECT_TIMEOUT, &mut waiting.answer)
            .await
            .ok()?
            .ok()
    }

    fn record_peer_ip(&self, user: &str, ip: IpAddr) {
        let mut peers = lock(&self.peers);
        peers.record_ip(user, ip, |known| self.is_busy(known));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn server_address_parses_ipv4_hostnames_and_ipv6_literals() {
        assert_eq!(
            parse_server_addr("server.slsknet.org:2242").unwrap(),
            ("server.slsknet.org".into(), 2242)
        );
        assert_eq!(
            parse_server_addr("[::1]:2242").unwrap(),
            ("::1".into(), 2242)
        );
        assert!(parse_server_addr(":2242").is_err());
        assert!(parse_server_addr("host:0").is_err());
        assert!(parse_server_addr("host").is_err());
    }

    #[test]
    fn login_frame_carries_the_md5_of_user_and_password() {
        let frame = login_frame("username", "password");
        let digest = "d51c9a7e9353746a6020f9602d452929";
        assert!(frame.windows(digest.len()).any(|w| w == digest.as_bytes()));
        assert_eq!(&frame[4..8], &1u32.to_le_bytes());
    }

    #[test]
    fn ip_addresses_use_the_server_byte_order() {
        let wire = u32::from_le_bytes([1, 0, 0, 127]);
        assert_eq!(ipv4(wire), IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)));
    }
}
