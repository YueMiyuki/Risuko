use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use risuko_http::{Error as HttpError, ProxyAssociation};
use risuko_util::sync::Mutex;
use tokio::sync::{mpsc, oneshot, Notify};

use super::conn::{ConnState, LINGER_TIMEOUT};
use super::dontfrag::{is_message_too_big, UdpSender};
use super::inbound::HalfOpenTicket;
use super::registry::{ConnKey, ConnectionToken, Packet, Registry};
use super::slots::IpSlot;
use super::stream::UtpStream;

const ACK_BATCH: usize = 64;

pub(super) struct Shared {
    pub(super) state: Mutex<ConnState>,
    pub(super) nudge: Notify,
}

impl Shared {
    pub(super) fn new(state: ConnState) -> Arc<Self> {
        Arc::new(Self {
            state: Mutex::new(state),
            nudge: Notify::new(),
        })
    }
}

pub(super) struct Inbound {
    pub(super) accept_tx: mpsc::Sender<UtpStream>,
    pub(super) half_open: HalfOpenTicket,
    pub(super) live: IpSlot,
}

pub(super) enum Role {
    Initiator(oneshot::Sender<io::Result<()>>),
    Responder(Inbound),
}

#[derive(Clone)]
pub(super) enum DatagramTransport {
    Direct(Arc<UdpSender>),
    Proxy(Arc<ProxyAssociation>),
}

pub(super) struct Driver {
    pub(super) transport: DatagramTransport,
    pub(super) remote: SocketAddr,
    pub(super) registry: Registry,
    pub(super) key: ConnKey,
    pub(super) token: ConnectionToken,
}

impl Driver {
    pub(super) async fn run(
        self,
        shared: Arc<Shared>,
        mut incoming: mpsc::Receiver<Packet>,
        role: Role,
    ) {
        let (connected, mut handoff, _live) = match role {
            Role::Initiator(tx) => (Some(tx), None, None),
            Role::Responder(Inbound {
                accept_tx,
                half_open,
                live,
            }) => (None, Some((accept_tx, half_open)), Some(live)),
        };
        let can_probe =
            matches!(&self.transport, DatagramTransport::Direct(sender) if sender.can_probe());
        shared.state.lock().open(can_probe, connected);
        self.flush(&shared).await;

        let mut closed_since: Option<Instant> = None;
        let mut sleep = Box::pin(tokio::time::sleep(Duration::from_secs(3600)));
        let mut armed: Option<Instant> = None;
        loop {
            let (deadline, is_closed, is_drained) = {
                let state = shared.state.lock();
                (state.next_deadline(), state.is_closed(), state.is_drained())
            };
            if is_closed {
                let since = *closed_since.get_or_insert_with(Instant::now);
                if is_drained || since.elapsed() > LINGER_TIMEOUT {
                    self.flush(&shared).await;
                    break;
                }
            }

            let stale = match (armed, deadline) {
                (None, None) => false,
                (Some(a), Some(d)) => a.max(d) - a.min(d) > Duration::from_millis(1),
                _ => true,
            };
            if stale {
                if let Some(d) = deadline {
                    sleep.as_mut().reset(
                        tokio::time::Instant::now() + d.saturating_duration_since(Instant::now()),
                    );
                }
                armed = deadline;
            }

            tokio::select! {
                packet = incoming.recv() => match packet {
                    Some((header, payload)) => {
                        let mut state = shared.state.lock();
                        state.handle_packet(&header, &payload);
                        for _ in 0..ACK_BATCH {
                            let Ok((header, payload)) = incoming.try_recv() else {
                                break;
                            };
                            state.handle_packet(&header, &payload);
                        }
                    }
                    None => shared.state.lock().fail(io::ErrorKind::ConnectionAborted),
                },
                _ = shared.nudge.notified() => shared.state.lock().note_window_update(),
                _ = &mut sleep, if armed.is_some() => {
                    armed = None;
                    shared.state.lock().check_timers();
                }
            }

            let deliver = {
                let mut state = shared.state.lock();
                let deliver = handoff.is_some() && !state.is_closed() && state.confirm_inbound();
                if handoff.is_some() && state.is_closed() {
                    handoff = None;
                }
                state.service();
                deliver
            };
            if deliver {
                if let Some((accept_tx, _half_open)) = handoff.take() {
                    match accept_tx.try_reserve() {
                        Ok(permit) => permit.send(UtpStream::new(shared.clone())),
                        Err(_) => shared.state.lock().abort(),
                    }
                }
            }
            self.flush(&shared).await;
        }

        self.registry.remove(self.key, &self.token);
    }

    async fn flush(&self, shared: &Shared) {
        let probe = {
            let mut state = shared.state.lock();
            if state.is_waiting_to_resend() {
                return;
            }
            state.take_probe()
        };
        if let Some((seq, bytes)) = probe {
            let sent = match &self.transport {
                DatagramTransport::Direct(sender) => sender.send_probe(&bytes, self.remote).await,
                DatagramTransport::Proxy(_) => Err(io::Error::from(io::ErrorKind::Unsupported)),
            };
            if let Err(error) = sent {
                let too_big = is_message_too_big(&error);
                if !too_big {
                    tracing::debug!("µTP MTU probe to {} failed: {error}", self.remote);
                }
                shared.state.lock().mtu_probe_send_failed(seq, too_big);
            }
        }
        let mut datagrams = shared.state.lock().take_outbox().into_iter();
        let mut sent_any = false;
        while let Some(datagram) = datagrams.next() {
            let result = match &self.transport {
                DatagramTransport::Direct(sender) => sender.send_to(&datagram, self.remote).await,
                DatagramTransport::Proxy(proxy) => proxy
                    .send_to(&datagram, self.remote)
                    .await
                    .map(|_| ())
                    .map_err(proxy_error_to_io),
            };
            if let Err(error) = result {
                let mut state = shared.state.lock();
                if sent_any {
                    state.record_send_success();
                }
                if is_recoverable_send_error(&error) {
                    let pending = std::iter::once(datagram).chain(datagrams).collect();
                    if state.retry_datagrams(pending) {
                        return;
                    }
                }
                state.fail(error.kind());
                return;
            }
            sent_any = true;
        }
        if sent_any {
            shared.state.lock().record_send_success();
        }
    }
}

fn proxy_error_to_io(error: HttpError) -> io::Error {
    match error {
        HttpError::Io(error) => error,
        error => io::Error::other(error.to_string()),
    }
}

const NO_BUFFER_CODES: &[i32] = if cfg!(windows) {
    &[10055]
} else if cfg!(any(target_os = "linux", target_os = "android")) {
    &[105, 12]
} else {
    &[55, 12]
};

fn is_recoverable_send_error(error: &io::Error) -> bool {
    if error
        .raw_os_error()
        .is_some_and(|code| NO_BUFFER_CODES.contains(&code))
    {
        return true;
    }
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock
            | io::ErrorKind::Interrupted
            | io::ErrorKind::TimedOut
            | io::ErrorKind::ConnectionRefused
            | io::ErrorKind::NetworkUnreachable
            | io::ErrorKind::HostUnreachable
            | io::ErrorKind::NetworkDown
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transient_send_errors_remain_retriable() {
        for kind in [
            io::ErrorKind::ConnectionRefused,
            io::ErrorKind::NetworkUnreachable,
        ] {
            assert!(is_recoverable_send_error(&io::Error::from(kind)));
        }
        assert!(!is_recoverable_send_error(&io::Error::from(
            io::ErrorKind::InvalidData,
        )));
        let proxied = proxy_error_to_io(HttpError::Io(io::ErrorKind::WouldBlock.into()));
        assert!(is_recoverable_send_error(&proxied));
    }

    #[test]
    fn buffer_exhaustion_is_retriable() {
        for &code in NO_BUFFER_CODES {
            assert!(is_recoverable_send_error(&io::Error::from_raw_os_error(
                code
            )));
        }
    }
}
