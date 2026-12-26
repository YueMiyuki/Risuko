use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use risuko_http::BoxedIo;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::time::{sleep, timeout};

use crate::error::SlskError;
use crate::links::LinkOrigin;
use crate::server::{ipv4, peer_port, PeerAddr};
use crate::session::Inner;
use crate::waiters::lock;
use crate::wire::{read_frame_max, Reader, Writer, MAX_INIT_FRAME};

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const INDIRECT_TIMEOUT: Duration = Duration::from_secs(25);
const INIT_TIMEOUT: Duration = Duration::from_secs(10);

enum Greeting {
    PierceFirewall(u32),
    Peer { user: String, kind: String },
}

fn parse_greeting(frame: &[u8]) -> Result<Greeting, SlskError> {
    let mut reader = Reader::new(frame);
    match reader.u8()? {
        0 => Ok(Greeting::PierceFirewall(reader.u32()?)),
        1 => {
            let user = reader.str()?;
            let kind = reader.str()?;
            reader.u32()?;
            Ok(Greeting::Peer { user, kind })
        }
        _ => Err(SlskError::Malformed("unknown init code")),
    }
}

fn unreachable_error(user: &str, reported: Option<IpAddr>, own: Option<IpAddr>) -> SlskError {
    let user = user.to_string();
    if reported.is_some() && reported == own {
        SlskError::SameNetwork(user)
    } else {
        SlskError::PeerUnreachable(user)
    }
}

impl Inner {
    pub async fn connect_direct(&self, address: SocketAddr) -> Result<BoxedIo, SlskError> {
        let host = address.ip().to_string();
        let connecting = self.cfg.proxy.connect_tcp(&host, address.port());
        let stream = timeout(CONNECT_TIMEOUT, connecting)
            .await
            .map_err(|_| SlskError::Timeout("connecting to peer"))?
            .map_err(|error| std::io::Error::other(error.to_string()))?;
        Ok(stream)
    }

    async fn dial(
        &self,
        user: &str,
        kind: &str,
        reported: &mut Option<IpAddr>,
    ) -> Result<(BoxedIo, Option<IpAddr>), SlskError> {
        let address = match self.peer_address(user).await {
            Some(PeerAddr::Online(address)) => address,
            Some(PeerAddr::NoPort(ip)) => {
                *reported = Some(ip);
                return Err(SlskError::PeerUnreachable(user.to_string()));
            }
            Some(PeerAddr::Offline) => return Err(SlskError::UserOffline(user.to_string())),
            None => return Err(SlskError::PeerUnreachable(user.to_string())),
        };
        *reported = Some(address.ip());
        tracing::debug!("[slsk] the server reports {user} at {address}");
        let mut stream = self.connect_direct(address).await?;
        let greeting = Writer::new()
            .str(self.username())
            .str(kind)
            .u32(0)
            .frame8(1);
        timeout(CONNECT_TIMEOUT, stream.write_all(&greeting))
            .await
            .map_err(|_| SlskError::Timeout("sending peer greeting"))??;
        Ok((stream, Some(address.ip())))
    }

    // Dials the peer and, when we listen, asks the server to have the peer dial us: first one wins
    pub async fn open_connection(
        &self,
        user: &str,
        kind: &str,
    ) -> Result<(BoxedIo, Option<IpAddr>), SlskError> {
        let mut pierce = self.listening_port.get().map(|_| {
            let token = self.new_token();
            let waiting = self.pierces.wait(token);
            self.send_server(Writer::new().u32(token).str(user).str(kind).frame32(18));
            waiting
        });
        let mut reported = None;
        let outcome = {
            let dial = self.dial(user, kind, &mut reported);
            let connect_back = async {
                match &mut pierce {
                    Some(waiting) => (&mut waiting.answer).await.ok(),
                    None => None,
                }
            };
            let race = async {
                tokio::pin!(dial, connect_back);
                tokio::select! {
                    dialled = &mut dial => match dialled {
                        Ok(stream) => Some(Ok(stream)),
                        Err(error @ SlskError::UserOffline(_)) => Some(Err(error)),
                        Err(error) => {
                            tracing::debug!("[slsk] dialling {user} failed: {error}");
                            connect_back.await.map(Ok)
                        }
                    },
                    accepted = &mut connect_back => match accepted {
                        Some(stream) => Some(Ok(stream)),
                        None => match dial.await {
                            Err(error @ SlskError::UserOffline(_)) => Some(Err(error)),
                            dialled => dialled.ok().map(Ok),
                        },
                    },
                }
            };
            tokio::select! {
                outcome = timeout(INDIRECT_TIMEOUT, race) => outcome.ok().flatten(),
                () = self.closed.cancelled() => Some(Err(SlskError::Disconnected)),
            }
        };
        outcome.unwrap_or_else(|| Err(unreachable_error(user, reported, self.public_ip)))
    }

    pub async fn start_listener(self: &Arc<Self>) {
        let Some(port) = self.cfg.listen_port else {
            return;
        };
        if self.cfg.proxy.has_proxy() {
            let reason = "not listening while a P2P proxy is configured";
            let _ = self.listen_error.set(reason.into());
            return;
        }
        match TcpListener::bind(("0.0.0.0", port)).await {
            Ok(listener) => {
                if let Ok(address) = listener.local_addr() {
                    let _ = self.listening_port.set(address.port());
                }
                self.spawn(self.clone().serve_listener(listener));
            }
            Err(error) => {
                let reason = format!("cannot listen on port {port}: {error}");
                let _ = self.listen_error.set(reason);
            }
        }
    }

    async fn serve_listener(self: Arc<Self>, listener: TcpListener) {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                sleep(Duration::from_millis(200)).await;
                continue;
            };
            let _ = stream.set_nodelay(true);
            self.spawn(self.clone().handle_inbound(stream));
        }
    }

    async fn handle_inbound(self: Arc<Self>, mut stream: TcpStream) {
        let Ok(permit) = self.inbound.try_acquire() else {
            return;
        };
        let remote_ip = stream.peer_addr().ok().map(|address| address.ip());
        let greeting = async {
            let frame = read_frame_max(&mut stream, MAX_INIT_FRAME).await?;
            parse_greeting(&frame)
        };
        let Ok(Ok(greeting)) = timeout(INIT_TIMEOUT, greeting).await else {
            tracing::debug!("[slsk] dropped an incoming connection with no valid greeting");
            return;
        };
        drop(permit);
        let stream = BoxedIo::new(stream);
        match greeting {
            Greeting::Peer { user, kind } => {
                tracing::debug!("[slsk] {user} connected to us ({kind})");
                self.handle_stream(user, &kind, stream, LinkOrigin::Accepted, remote_ip);
            }
            Greeting::PierceFirewall(token) => {
                let expected = self.pierces.answer(&token, (stream, remote_ip));
                tracing::debug!("[slsk] a peer connected back to us, expected: {expected}");
            }
        }
    }

    pub fn on_connect_request(
        self: &Arc<Self>,
        user: String,
        kind: String,
        ip: u32,
        port: u32,
        token: u32,
    ) {
        let permit = self.connect_backs.clone().try_acquire_owned();
        let target = peer_port(port).filter(|_| ip != 0 && (kind == "P" || kind == "F"));
        let (Some(port), Ok(permit)) = (target, permit) else {
            self.refuse_connect_back(&user, token);
            return;
        };
        let address = SocketAddr::new(ipv4(ip), port);
        lock(&self.peers).record_ip(&user, address.ip(), |known| self.is_busy(known));
        let inner = self.clone();
        self.spawn(async move {
            let _permit = permit;
            inner.connect_back(user, kind, address, token).await;
        });
    }

    fn refuse_connect_back(&self, user: &str, token: u32) {
        self.send_server(Writer::new().u32(token).str(user).frame32(1001));
    }

    async fn connect_back(
        self: Arc<Self>,
        user: String,
        kind: String,
        address: SocketAddr,
        token: u32,
    ) {
        tracing::debug!("[slsk] {user} asks us to connect to {address} ({kind})");
        let connected = async {
            let mut stream = self.connect_direct(address).await?;
            let pierce = Writer::new().u32(token).frame8(0);
            timeout(CONNECT_TIMEOUT, stream.write_all(&pierce))
                .await
                .map_err(|_| SlskError::Timeout("sending firewall pierce"))??;
            Ok::<_, SlskError>(stream)
        };
        match connected.await {
            Ok(stream) => {
                let origin = LinkOrigin::ConnectBack;
                self.handle_stream(user, &kind, stream, origin, Some(address.ip()));
            }
            Err(error) => {
                tracing::debug!("[slsk] connecting back to {user} failed: {error}");
                self.refuse_connect_back(&user, token);
            }
        }
    }

    fn handle_stream(
        self: &Arc<Self>,
        user: String,
        kind: &str,
        stream: BoxedIo,
        origin: LinkOrigin,
        remote_ip: Option<IpAddr>,
    ) {
        match kind {
            "P" => self.accept_peer(user, stream, origin, remote_ip),
            "F" => self.spawn(self.clone().on_file_stream(user, remote_ip, stream)),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    #[test]
    fn a_peer_on_our_own_public_address_is_explained() {
        let home = Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7)));
        let away = Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9)));
        assert!(matches!(
            unreachable_error("a", home, home),
            SlskError::SameNetwork(_)
        ));
        assert!(matches!(
            unreachable_error("a", away, home),
            SlskError::PeerUnreachable(_)
        ));
        assert!(matches!(
            unreachable_error("a", None, None),
            SlskError::PeerUnreachable(_)
        ));
    }
}
