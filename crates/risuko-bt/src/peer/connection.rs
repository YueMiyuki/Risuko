use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, OnceLock};

use tokio::sync::{mpsc, oneshot};

use super::negotiate::{self, Negotiated};
use super::pump;
use crate::core::Id20;
use crate::limiter::Throttle;
use crate::wire::Message;

pub const PIECE_LANE_SLOTS: usize = 8;
const COMMAND_SLOTS: usize = 1024;
const EVENT_SLOTS: usize = 1024;

#[derive(Debug)]
pub enum PeerEvent {
    Handshook {
        peer_id: Id20,
        reserved: [u8; 8],
        info_hash: Id20,
        encrypted: bool,
        utp: bool,
    },
    Message(Message),
    Disconnected {
        reason: String,
    },
}

#[derive(Debug)]
pub enum PeerCommand {
    Send(Message),
    Disconnect,
}

#[derive(Debug, Clone)]
pub struct PeerEventSink {
    pid: u32,
    tx: mpsc::Sender<(u32, PeerEvent)>,
}

impl PeerEventSink {
    pub fn new(pid: u32, tx: mpsc::Sender<(u32, PeerEvent)>) -> Self {
        Self { pid, tx }
    }

    pub(crate) async fn send(&self, ev: PeerEvent) -> bool {
        self.tx.send((self.pid, ev)).await.is_ok()
    }
}

pub(super) enum EventOut {
    Own(mpsc::Sender<PeerEvent>),
    Sink(PeerEventSink),
}

impl EventOut {
    pub(super) async fn send(&self, ev: PeerEvent) -> bool {
        match self {
            EventOut::Own(tx) => tx.send(ev).await.is_ok(),
            EventOut::Sink(sink) => sink.send(ev).await,
        }
    }
}

pub(super) const LOCAL_DISCONNECT: &str = "local disconnect";

// Reports the disconnect even when the I/O task is aborted
struct DisconnectNotice(Option<EventOut>);

impl Drop for DisconnectNotice {
    fn drop(&mut self) {
        let event = PeerEvent::Disconnected {
            reason: LOCAL_DISCONNECT.to_string(),
        };
        match self.0.take() {
            Some(EventOut::Own(tx)) => {
                let _ = tx.try_send(event);
            }
            Some(EventOut::Sink(sink)) => {
                let _ = sink.tx.try_send((sink.pid, event));
            }
            None => {}
        }
    }
}

#[derive(Default)]
pub struct RecvGate(OnceLock<Throttle>);

impl RecvGate {
    pub fn set(&self, throttle: Throttle) {
        let _ = self.0.set(throttle);
    }

    pub(super) fn get(&self) -> Option<&Throttle> {
        self.0.get()
    }
}

pub struct PeerHandle {
    pub addr: SocketAddr,
    pub tx: mpsc::Sender<PeerCommand>,
    pub piece_tx: mpsc::Sender<Message>,
    pub io_abort: tokio::task::AbortHandle,
    pub gate: Arc<RecvGate>,
    pub bind: Option<oneshot::Sender<PeerEventSink>>,
}

#[derive(Clone, Copy)]
pub(super) enum Delivery {
    // Events follow `Handshook` into the returned receiver
    Own,
    // Nothing is read until the caller binds a sink
    Deferred,
}

enum Target {
    Ready(DisconnectNotice),
    Bind(oneshot::Receiver<PeerEventSink>),
}

pub(super) fn start(
    negotiated: Negotiated,
    addr: SocketAddr,
    our_peer_id: Id20,
    delivery: Delivery,
) -> io::Result<(PeerHandle, mpsc::Receiver<PeerEvent>)> {
    let Negotiated {
        link,
        remote,
        encrypted,
    } = negotiated;
    if remote.peer_id == our_peer_id {
        return Err(negotiate::terminal_dial_error(
            "self-connection (peer_id matches ours)",
        ));
    }
    let (event_tx, event_rx) = mpsc::channel(EVENT_SLOTS);
    let (cmd_tx, cmd_rx) = mpsc::channel(COMMAND_SLOTS);
    let (piece_tx, piece_rx) = mpsc::channel(PIECE_LANE_SLOTS);

    event_tx
        .try_send(PeerEvent::Handshook {
            peer_id: remote.peer_id,
            reserved: remote.reserved,
            info_hash: remote.info_hash,
            encrypted,
            utp: link.utp,
        })
        .map_err(|e| io::Error::other(e.to_string()))?;
    let mut bind = None;
    let target = match delivery {
        Delivery::Own => Target::Ready(DisconnectNotice(Some(EventOut::Own(event_tx)))),
        Delivery::Deferred => {
            let (bind_tx, bind_rx) = oneshot::channel();
            bind = Some(bind_tx);
            Target::Bind(bind_rx)
        }
    };

    let gate = Arc::new(RecvGate::default());
    let reader_gate = gate.clone();
    let io_task = tokio::spawn(async move {
        let mut notice = match target {
            Target::Ready(notice) => notice,
            Target::Bind(rx) => match rx.await {
                Ok(sink) => DisconnectNotice(Some(EventOut::Sink(sink))),
                Err(_) => return,
            },
        };
        let Some(out) = notice.0.as_ref() else {
            return;
        };
        let reason = tokio::select! {
            reason = pump::read_loop(link.recv, out, &reader_gate) => reason,
            reason = pump::write_loop(link.send, cmd_rx, piece_rx) => reason,
        };
        let _ = out.send(PeerEvent::Disconnected { reason }).await;
        notice.0 = None;
    });

    let handle = PeerHandle {
        addr,
        tx: cmd_tx,
        piece_tx,
        io_abort: io_task.abort_handle(),
        gate,
        bind,
    };
    Ok((handle, event_rx))
}
