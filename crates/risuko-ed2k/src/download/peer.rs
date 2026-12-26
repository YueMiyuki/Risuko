use std::net::SocketAddrV4;
use std::sync::{Arc, LazyLock};

use risuko_util::limiter::Throttle;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio::time::{timeout, Duration};
use tokio_util::sync::CancellationToken;

use super::scheduler::Scheduler;
use super::sources::{Candidate, Origin};
use crate::conn::Connection;
use crate::protocol::*;
use crate::storage::{ChunkManager, Store};
use crate::types::is_large_file;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PARKED_PEERS: usize = 200;
const MAX_REJECTED_PACKETS: u32 = 256;
const MAX_SLOT_REVOCATIONS: u32 = 32;
const BLOCKS_PER_REQUEST: usize = 3;
const BAD_HASHSET: &str = "peer sent a hashset that does not match the file hash";
const UNREQUESTED_DATA: &str = "peer keeps sending data that was not requested";
const CORRUPT_DATA: &str = "peer served corrupt data";

// queued peers give up their dial permit for one of these, so they do not hold up new sources
static PARKED_PEERS: LazyLock<Arc<Semaphore>> =
    LazyLock::new(|| Arc::new(Semaphore::new(MAX_PARKED_PEERS)));

#[derive(Debug, Clone, Copy)]
pub(crate) struct PeerTimeouts {
    pub handshake: Duration,
    pub request: Duration,
    pub queue: Duration,
    pub transfer: Duration,
}

impl Default for PeerTimeouts {
    fn default() -> Self {
        Self {
            handshake: Duration::from_secs(20),
            request: Duration::from_secs(30),
            queue: Duration::from_secs(180),
            transfer: Duration::from_secs(60),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum PeerOutcome {
    Finished,
    NothingNeeded,
    Queued(u16),
    RateLimited,
    Recheck,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PeerError {
    // the source is not asked again for this download
    Misconduct(&'static str),
    Failed(String),
}

impl From<String> for PeerError {
    fn from(error: String) -> Self {
        Self::Failed(error)
    }
}

// what every peer of one download works with
pub(super) struct PeerContext {
    pub file_hash: [u8; 16],
    pub client_hash: [u8; 16],
    pub client_port: u16,
    pub store: Arc<Store>,
    pub scheduler: Arc<Scheduler>,
    pub proxy: risuko_http::ProxyConnector,
    pub throttle: Throttle,
    pub cancel: CancellationToken,
    pub timeouts: PeerTimeouts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Phase {
    // our hello is not answered yet
    Greeting,
    Asking,
    // asked for a slot, with the queue rank once the peer told it
    Waiting(Option<u16>),
    Transferring,
    // the slot was taken back; eMule queues us again by itself and says so
    Revoked,
}

type Step = Result<Option<PeerOutcome>, PeerError>;

struct Session {
    context: Arc<PeerContext>,
    conn: Connection,
    addr: SocketAddrV4,
    // strikes and requested blocks are kept per address, across reconnects
    id: u64,
    permit: OwnedSemaphorePermit,
    phase: Phase,
    large_file: bool,
    parts: Vec<bool>,
    rejected: u32,
    revocations: u32,
}

fn cancelled() -> PeerError {
    PeerError::Failed("cancelled".to_string())
}

pub(super) async fn run(
    context: Arc<PeerContext>,
    candidate: Candidate,
    permit: OwnedSemaphorePermit,
) -> Result<PeerOutcome, PeerError> {
    let addr = candidate.addr;
    let id = u64::from(u32::from(*addr.ip())) << 16 | u64::from(addr.port());
    let open = Connection::open(&context.proxy, addr, CONNECT_TIMEOUT);
    let conn = tokio::select! {
        _ = context.cancel.cancelled() => return Err(cancelled()),
        conn = open => conn?,
    };
    let mut session = Session {
        context: context.clone(),
        conn,
        addr,
        id,
        permit,
        phase: Phase::Greeting,
        large_file: false,
        parts: Vec::new(),
        rejected: 0,
        revocations: 0,
    };
    let result = session.drive(candidate.origin).await;
    context.store.lock().release_peer(id);
    result
}

// the next blocks for this peer, or why there is nothing more to get from it
fn refill(
    chunks: &mut ChunkManager,
    peer: u64,
    parts: &[bool],
) -> Result<Vec<(u64, u64)>, PeerOutcome> {
    if chunks.is_complete() {
        return Err(PeerOutcome::Finished);
    }
    let ranges = chunks.assign_blocks(peer, parts, BLOCKS_PER_REQUEST);
    if ranges.is_empty() && !chunks.awaits_data(peer) && !chunks.needs_any(parts) {
        return Err(if chunks.awaits_verification(parts) {
            PeerOutcome::Recheck
        } else {
            PeerOutcome::NothingNeeded
        });
    }
    Ok(ranges)
}

impl Session {
    async fn drive(&mut self, origin: Origin) -> Result<PeerOutcome, PeerError> {
        let (client_id, server) = match origin {
            Origin::Server { client_id, addr } => (client_id, Some(addr)),
            Origin::Link | Origin::Kad => (0, None),
        };
        let hello = Hello {
            user_hash: &self.context.client_hash,
            client_id,
            port: self.context.client_port,
            server,
        };
        self.send(hello.build(false)).await?;
        loop {
            let timeouts = self.context.timeouts;
            let idle = match self.phase {
                Phase::Greeting => timeouts.handshake,
                Phase::Asking | Phase::Revoked => timeouts.request,
                Phase::Waiting(_) => timeouts.queue,
                Phase::Transferring => timeouts.transfer,
            };
            let message = tokio::select! {
                _ = self.context.cancel.cancelled() => return Err(cancelled()),
                message = timeout(idle, next_message(&mut self.conn)) => message,
            };
            let step = match message {
                Ok(Ok(message)) => self.on_message(message).await?,
                Ok(Err(reason)) => return self.on_disconnect(reason),
                Err(_) => self.on_silence().await?,
            };
            if let Some(outcome) = step {
                return Ok(outcome);
            }
        }
    }

    // a peer that stops reading must not hold up a pause
    async fn send(&mut self, packet: Ed2kPacket) -> Result<(), PeerError> {
        tokio::select! {
            _ = self.context.cancel.cancelled() => Err(cancelled()),
            sent = self.conn.send(&packet) => Ok(sent?),
        }
    }

    async fn on_message(&mut self, message: PeerMessage) -> Step {
        let file_hash = self.context.file_hash;
        match message {
            PeerMessage::HelloAnswer(caps) => {
                self.large_file = is_large_file(self.context.store.lock().file_size());
                if self.large_file && !caps.large_files() {
                    return Ok(Some(PeerOutcome::Finished));
                }
                if self.phase == Phase::Greeting {
                    self.phase = Phase::Asking;
                }
                for packet in [
                    build_file_request(&file_hash),
                    build_file_status_request(&file_hash),
                    build_hashset_request(&file_hash),
                ] {
                    self.send(packet).await?;
                }
            }
            PeerMessage::FileStatus {
                file_hash: theirs,
                parts,
            } if theirs == file_hash => {
                let (needed, verifying) = {
                    let chunks = self.context.store.lock();
                    (chunks.needs_any(&parts), chunks.awaits_verification(&parts))
                };
                self.parts = parts;
                return Ok(if needed && self.phase != Phase::Greeting {
                    self.ask_for_slot().await?
                } else if verifying {
                    Some(PeerOutcome::Recheck)
                } else {
                    Some(PeerOutcome::NothingNeeded)
                });
            }
            PeerMessage::Hashset {
                file_hash: theirs,
                hashes,
            } if theirs == file_hash => {
                if !self.context.store.lock().set_hashset(&hashes) {
                    return Err(PeerError::Misconduct(BAD_HASHSET));
                }
                self.context.store.verify().await?;
                if self.phase == Phase::Transferring {
                    return self.request_more().await;
                }
            }
            PeerMessage::SlotGiven => {
                self.phase = Phase::Transferring;
                return self.request_more().await;
            }
            PeerMessage::SlotTaken => {
                self.context.store.lock().release_peer(self.id);
                self.revocations += 1;
                if self.revocations > MAX_SLOT_REVOCATIONS {
                    return Err(PeerError::Failed(
                        "peer keeps revoking the upload slot".into(),
                    ));
                }
                if self.phase != Phase::Greeting {
                    self.phase = Phase::Revoked;
                }
            }
            PeerMessage::QueueRank(rank) => {
                tracing::debug!("[ed2k] Peer {} queue rank: {rank}", self.addr);
                if self.phase != Phase::Transferring {
                    self.phase = Phase::Waiting(Some(rank));
                    if let Ok(parked) = PARKED_PEERS.clone().try_acquire_owned() {
                        self.permit = parked;
                    }
                }
            }
            PeerMessage::Data {
                file_hash: theirs,
                start,
                data,
            } => return self.on_data(theirs == file_hash, start, data).await,
            PeerMessage::NoFile => return Ok(Some(PeerOutcome::Finished)),
            PeerMessage::FileStatus { .. } | PeerMessage::Hashset { .. } => {}
        }
        Ok(None)
    }

    async fn on_data(&mut self, is_ours: bool, start: u64, data: bytes::Bytes) -> Step {
        let store = self.context.store.clone();
        let wanted = is_ours && store.lock().wants_block(self.id, start, data.len())?;
        let accepted = wanted && {
            tokio::select! {
                _ = self.context.cancel.cancelled() => return Err(cancelled()),
                _ = self.context.throttle.acquire(data.len()) => {}
            }
            store.write(self.id, start, data).await?
        };
        if accepted {
            self.rejected = 0;
            self.revocations = 0;
        } else {
            self.rejected += 1;
            if self.rejected > MAX_REJECTED_PACKETS {
                return Err(PeerError::Misconduct(UNREQUESTED_DATA));
            }
        }
        store.verify().await?;
        if store.lock().is_banned(self.id) {
            return Err(PeerError::Misconduct(CORRUPT_DATA));
        }
        if self.phase == Phase::Transferring {
            return self.request_more().await;
        }
        Ok(store.is_complete().then_some(PeerOutcome::Finished))
    }

    async fn ask_for_slot(&mut self) -> Step {
        if !self.context.scheduler.may_ask(self.addr) {
            return Ok(Some(PeerOutcome::RateLimited));
        }
        if !matches!(self.phase, Phase::Transferring | Phase::Waiting(_)) {
            self.phase = Phase::Waiting(None);
        }
        self.send(build_slot_request(&self.context.file_hash))
            .await?;
        Ok(None)
    }

    async fn request_more(&mut self) -> Step {
        let next = refill(&mut self.context.store.lock(), self.id, &self.parts);
        match next {
            Ok(ranges) if ranges.is_empty() => Ok(None),
            Ok(ranges) => {
                self.request(&ranges).await?;
                Ok(None)
            }
            Err(outcome) => Ok(Some(outcome)),
        }
    }

    async fn request(&mut self, ranges: &[(u64, u64)]) -> Result<(), PeerError> {
        let packet = build_request_parts(&self.context.file_hash, ranges, self.large_file)?;
        self.send(packet).await
    }

    async fn on_silence(&mut self) -> Step {
        let timed_out = || PeerError::Failed("timed out waiting for peer".to_string());
        match self.phase {
            Phase::Revoked => self.ask_for_slot().await,
            Phase::Waiting(Some(rank)) => Ok(Some(PeerOutcome::Queued(rank))),
            Phase::Transferring => {
                let next = {
                    let mut chunks = self.context.store.lock();
                    // a peer that still owes blocks has stalled
                    if chunks.awaits_data(self.id) {
                        return Err(timed_out());
                    }
                    refill(&mut chunks, self.id, &self.parts)
                };
                match next {
                    Ok(ranges) if ranges.is_empty() => Err(timed_out()),
                    Ok(ranges) => {
                        self.request(&ranges).await?;
                        Ok(None)
                    }
                    Err(outcome) => Ok(Some(outcome)),
                }
            }
            Phase::Greeting | Phase::Asking | Phase::Waiting(None) => Err(timed_out()),
        }
    }

    fn on_disconnect(&self, reason: String) -> Result<PeerOutcome, PeerError> {
        match self.phase {
            Phase::Waiting(Some(rank)) => Ok(PeerOutcome::Queued(rank)),
            Phase::Revoked => Ok(PeerOutcome::Queued(u16::MAX)),
            Phase::Greeting | Phase::Asking | Phase::Waiting(None) | Phase::Transferring => {
                Err(PeerError::Failed(format!("disconnected: {reason}")))
            }
        }
    }
}

// cancel safe, and packets of no interest do not count as a sign of life
async fn next_message(conn: &mut Connection) -> Result<PeerMessage, String> {
    loop {
        if let Some(message) = PeerMessage::parse(&conn.recv().await?) {
            return Ok(message);
        }
    }
}

#[cfg(test)]
mod tests;
