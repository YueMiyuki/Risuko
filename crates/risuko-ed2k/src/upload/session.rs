use std::net::{Ipv4Addr, SocketAddrV4};
use std::sync::Arc;

use bytes::BytesMut;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::{interval, timeout, Duration, Instant, MissedTickBehavior};

use super::queue::SessionId;
use super::slot::{SessionCmd, Slot};
use super::{ConnectionGuard, Shared};
use crate::protocol::*;
use crate::share::SharedFile;
use crate::types::is_high_id;

mod slots;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(30);
const IDLE_TIMEOUT: Duration = Duration::from_secs(120);
const IDLE_CHECK: Duration = Duration::from_secs(10);
const WRITE_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy)]
pub(super) enum Mode {
    Inbound,
    Callback,
    Grant { user: [u8; 16], file: [u8; 16] },
}

struct Peer {
    user: [u8; 16],
    ext: bool,
    large_files: bool,
    port: u16,
    dial: Option<SocketAddrV4>,
}

struct Session {
    id: SessionId,
    ip: Ipv4Addr,
    shared: Arc<Shared>,
    out: mpsc::Sender<Ed2kPacket>,
    cmd_tx: mpsc::Sender<SessionCmd>,
    peer: Option<Peer>,
    slot: Option<Slot>,
    pending_grant: Option<([u8; 16], [u8; 16])>,
}

pub(super) async fn run<S>(
    stream: S,
    ip: Ipv4Addr,
    shared: Arc<Shared>,
    mode: Mode,
    guard: ConnectionGuard,
) where
    S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let id = shared.next_session_id();
    let (mut reader, mut writer) = tokio::io::split(stream);
    let (out, mut out_rx) = mpsc::channel::<Ed2kPacket>(8);
    let shutdown = shared.shutdown.clone();
    let writer_task = tokio::spawn(async move {
        let writes = async {
            while let Some(packet) = out_rx.recv().await {
                if !matches!(
                    timeout(WRITE_TIMEOUT, writer.write_all(&packet.encode())).await,
                    Ok(Ok(()))
                ) {
                    break;
                }
            }
        };
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = writes => {}
        }
        drop(out_rx);
        let _ = writer.shutdown().await;
    });
    let (cmd_tx, mut cmd_rx) = mpsc::channel(16);
    shared.sessions.lock().insert(id, cmd_tx.clone());

    let mut session = Session {
        id,
        ip,
        shared: shared.clone(),
        out,
        cmd_tx,
        peer: None,
        slot: None,
        pending_grant: match mode {
            Mode::Grant { user, file } => Some((user, file)),
            Mode::Inbound | Mode::Callback => None,
        },
    };

    let outbound = !matches!(mode, Mode::Inbound);
    if !outbound || session.send_hello(false).await {
        session.drive(&mut reader, &mut cmd_rx).await;
    }

    shared.sessions.lock().remove(&id);
    session.slot = None;
    let mut released = false;
    if let Some(peer) = &session.peer {
        released = shared.queue.lock().session_closed(&peer.user, id);
    }
    if let Some((user, _)) = session.pending_grant {
        released |= shared.queue.lock().abandon_grant(&user);
    }
    if released {
        shared.dispatch();
    }
    drop(session);
    let abort = writer_task.abort_handle();
    if timeout(WRITE_TIMEOUT, writer_task).await.is_err() {
        abort.abort();
    }
    drop(guard);
}

impl Session {
    async fn drive<R: AsyncRead + Unpin>(
        &mut self,
        reader: &mut R,
        cmd_rx: &mut mpsc::Receiver<SessionCmd>,
    ) {
        let started = Instant::now();
        let mut last_rx = started;
        let mut buf = BytesMut::new();
        let mut idle_check = interval(IDLE_CHECK);
        idle_check.set_missed_tick_behavior(MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = self.shared.shutdown.cancelled() => return,
                _ = self.out.closed() => return,
                packet = read_frame(reader, &mut buf) => {
                    let Ok(packet) = packet else { return };
                    last_rx = Instant::now();
                    if !self.handle(packet).await {
                        return;
                    }
                }
                cmd = cmd_rx.recv() => {
                    let Some(cmd) = cmd else { return };
                    if !self.command(cmd).await {
                        return;
                    }
                }
                _ = idle_check.tick() => {
                    let now = Instant::now();
                    if self.peer.is_none() && now - started >= HANDSHAKE_TIMEOUT {
                        return;
                    }
                    if !self.check_slot(now).await {
                        return;
                    }
                    let sending = self.slot.as_ref().is_some_and(Slot::is_sending);
                    if !sending && now - last_rx >= IDLE_TIMEOUT {
                        return;
                    }
                }
            }
        }
    }

    async fn send(&self, packet: Ed2kPacket) -> bool {
        self.out.send(packet).await.is_ok()
    }

    async fn send_hello(&self, answer: bool) -> bool {
        let identity = self.shared.identity();
        let hello = Hello {
            user_hash: &self.shared.user_hash,
            client_id: identity.client_id,
            port: self.shared.port,
            server: identity.server,
        };
        self.send(hello.build(answer)).await
    }

    fn file_hash(payload: &[u8]) -> Option<[u8; 16]> {
        payload.first_chunk::<16>().copied()
    }

    fn shareable(&self, hash: &[u8; 16]) -> Option<Arc<SharedFile>> {
        self.shared
            .registry
            .get(hash)
            .filter(|file| file.is_offerable())
    }

    async fn handle(&mut self, packet: Ed2kPacket) -> bool {
        match (packet.protocol, packet.opcode) {
            (PROTO_EDONKEY, OP_HELLO) => self.on_hello(&packet.payload, false).await,
            (PROTO_EDONKEY, OP_HELLO_ANSWER) => self.on_hello(&packet.payload, true).await,
            _ if self.peer.is_none() => false,
            (PROTO_EDONKEY, OP_FILE_REQUEST) => {
                let Some(hash) = Self::file_hash(&packet.payload) else {
                    return false;
                };
                match self.shareable(&hash) {
                    Some(file) => self.send(build_file_name_answer(&hash, file.name())).await,
                    None => self.send(build_no_file(&hash)).await,
                }
            }
            (PROTO_EDONKEY, OP_FILE_STATUS_REQUEST) => {
                let Some(hash) = Self::file_hash(&packet.payload) else {
                    return false;
                };
                match self.shareable(&hash) {
                    Some(file) => {
                        let status = Ed2kPacket::edonkey(OP_FILE_STATUS, file.status_payload());
                        self.send(status).await
                    }
                    None => self.send(build_no_file(&hash)).await,
                }
            }
            (PROTO_EDONKEY, OP_HASHSET_REQUEST) => {
                let Some(hash) = Self::file_hash(&packet.payload) else {
                    return false;
                };
                match self.shareable(&hash).and_then(|file| file.hashset()) {
                    Some(hashes) => self.send(build_hashset_answer(&hash, &hashes)).await,
                    None => true,
                }
            }
            (PROTO_EDONKEY, OP_SLOT_REQUEST) => {
                let Some(hash) = Self::file_hash(&packet.payload) else {
                    return false;
                };
                self.on_slot_request(hash).await
            }
            (PROTO_EDONKEY, OP_REQUEST_PARTS) => {
                self.on_request_parts(&packet.payload, false).await
            }
            (PROTO_EMULE, OP_REQUEST_PARTS_I64) => {
                self.on_request_parts(&packet.payload, true).await
            }
            (PROTO_EDONKEY, OP_CANCEL_TRANSFER) => {
                self.end_slot();
                true
            }
            (PROTO_EDONKEY, OP_END_OF_DOWNLOAD) => {
                let current = self.slot.as_ref().map(|slot| slot.file.hash());
                if current.is_some() && current == Self::file_hash(&packet.payload) {
                    self.end_slot();
                }
                true
            }
            (PROTO_EMULE, OP_PUBLIC_IP_REQ) => self.send(build_public_ip_answer(self.ip)).await,
            // the connection stays open: an uploader drops the slot if it closes
            (PROTO_EDONKEY, OP_SLOT_GIVEN) => {
                if let Some(peer) = &self.peer {
                    let from = SocketAddrV4::new(self.ip, peer.port);
                    self.shared.registry.offer_slot(from);
                }
                true
            }
            _ => true,
        }
    }

    async fn on_hello(&mut self, payload: &[u8], answer: bool) -> bool {
        let Some(hello) = parse_hello(payload, answer) else {
            return false;
        };
        if hello.user_hash == self.shared.user_hash {
            return false;
        }
        if let Some(peer) = &self.peer {
            if peer.user != hello.user_hash {
                return false;
            }
        }
        let ip_allowed = cfg!(test) || crate::kad::is_public_ipv4(self.ip);
        let dial = (is_high_id(hello.client_id) && hello.port != 0 && ip_allowed)
            .then(|| SocketAddrV4::new(self.ip, hello.port));
        self.peer = Some(Peer {
            user: hello.user_hash,
            ext: hello.caps.emule_version.is_some(),
            large_files: hello.caps.large_files(),
            port: hello.port,
            dial,
        });
        if !answer {
            return self.send_hello(true).await;
        }
        let Some((user, file)) = self.pending_grant.take() else {
            return true;
        };
        if user != hello.user_hash || !self.shared.queue.lock().attach(&user, self.id) {
            if self.shared.queue.lock().abandon_grant(&user) {
                self.shared.dispatch();
            }
            return false;
        }
        self.start_slot(file).await
    }
}
