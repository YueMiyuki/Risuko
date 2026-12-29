mod app;
mod congestion;
mod mtu;
mod recv;
mod send;
#[cfg(test)]
mod tests;
mod timers;

use std::io;
use std::net::SocketAddr;
use std::task::Waker;

use tokio::sync::oneshot;

use super::now_micros;
use super::packet::{PacketType, UtpHeader};
use congestion::Congestion;
use mtu::{PathMtu, MSS};
use recv::{RecvSide, RECV_BUF_MAX};
use send::{OutPacket, SendSide};
use timers::{Timers, PENDING_INBOUND_TIMEOUT};

pub(super) use timers::LINGER_TIMEOUT;

const INITIAL_CWND: usize = 3 * MSS;
const DUP_ACK_THRESHOLD: usize = 3;
const PENDING_REORDER_PACKETS: usize = 16;

fn seq_after(a: u16, b: u16) -> bool {
    let d = a.wrapping_sub(b);
    d != 0 && d < 0x8000
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    SynSent,
    Connected,
    FinSent,
    Closed,
}

pub(super) struct ConnState {
    state: State,
    remote: SocketAddr,
    conn_id_send: u16,
    is_initiator: bool,
    send: SendSide,
    recv: RecvSide,
    cc: Congestion,
    mtu: PathMtu,
    timers: Timers,
    outbox: Vec<Vec<u8>>,
    // The MTU probe goes out on its own, unfragmentable
    probe_out: Option<(u16, Vec<u8>)>,
    error: Option<io::ErrorKind>,
    aborts_on_drop: bool,
    read_waker: Option<Waker>,
    write_waker: Option<Waker>,
    connect_notify: Option<oneshot::Sender<io::Result<()>>>,
}

impl ConnState {
    fn new(
        state: State,
        remote: SocketAddr,
        conn_id_send: u16,
        is_initiator: bool,
        seq_nr: u16,
    ) -> Self {
        Self {
            state,
            remote,
            conn_id_send,
            is_initiator,
            send: SendSide::new(seq_nr, RECV_BUF_MAX as u32),
            recv: RecvSide::default(),
            cc: Congestion::new(INITIAL_CWND),
            mtu: PathMtu::new(remote),
            timers: Timers::default(),
            outbox: Vec::new(),
            probe_out: None,
            error: None,
            aborts_on_drop: false,
            read_waker: None,
            write_waker: None,
            connect_notify: None,
        }
    }

    pub(super) fn initiator(remote: SocketAddr, conn_id_send: u16) -> Self {
        Self::new(State::SynSent, remote, conn_id_send, true, 2)
    }

    pub(super) fn responder(remote: SocketAddr, syn: &UtpHeader) -> Self {
        let seq_nr = rand::random::<u16>() | 1;
        let conn_id_send = syn.connection_id;
        let mut state = Self::new(State::Connected, remote, conn_id_send, false, seq_nr);
        state.recv.ack_nr = syn.seq_nr;
        state.send.peer_wnd = syn.wnd_size;
        state.recv.reply_micros = now_micros().wrapping_sub(syn.timestamp_micros);
        state
    }

    pub(super) fn remote(&self) -> SocketAddr {
        self.remote
    }

    pub(super) fn is_closed(&self) -> bool {
        self.state == State::Closed
    }

    pub(super) fn is_drained(&self) -> bool {
        self.send.unacked.is_empty() && self.send.queued.is_empty()
    }

    pub(super) fn open(
        &mut self,
        can_probe: bool,
        connected: Option<oneshot::Sender<io::Result<()>>>,
    ) {
        self.mtu.enabled = can_probe;
        let Some(connected) = connected else {
            self.timers.pending_deadline =
                Some(std::time::Instant::now() + PENDING_INBOUND_TIMEOUT);
            self.queue_state_packet();
            return;
        };
        self.connect_notify = Some(connected);
        let isn: u16 = rand::random();
        self.send.seq_nr = isn.wrapping_add(1);
        let syn = OutPacket::new(PacketType::Syn, isn, Vec::new());
        let bytes = self.encode(&syn);
        self.outbox.push(bytes);
        self.send.unacked.push_back(syn);
        self.timers.arm_rto();
    }

    fn header(&self, packet_type: PacketType, connection_id: u16, seq_nr: u16) -> UtpHeader {
        UtpHeader {
            packet_type,
            connection_id,
            timestamp_micros: now_micros(),
            timestamp_diff_micros: self.recv.reply_micros,
            wnd_size: self.recv.advertise_window(),
            seq_nr,
            ack_nr: self.recv.ack_nr,
            selective_ack: self.recv.selective_ack(),
        }
    }

    fn encode(&self, p: &OutPacket) -> Vec<u8> {
        let conn_id = if p.packet_type == PacketType::Syn {
            self.recv_id()
        } else {
            self.conn_id_send
        };
        self.header(p.packet_type, conn_id, p.seq_nr)
            .encode(&p.payload)
    }

    fn queue_state_packet(&mut self) {
        let bytes = self
            .header(PacketType::State, self.conn_id_send, self.send.seq_nr)
            .encode(&[]);
        self.outbox.push(bytes);
    }

    fn recv_id(&self) -> u16 {
        if self.is_initiator {
            self.conn_id_send.wrapping_sub(1)
        } else {
            self.conn_id_send.wrapping_add(1)
        }
    }

    fn accepts_reset(&self, header: &UtpHeader) -> bool {
        if header.connection_id != self.recv_id() && header.connection_id != self.conn_id_send {
            return false;
        }
        let oldest = self
            .send
            .unacked
            .front()
            .map_or(self.send.seq_nr, |p| p.seq_nr);
        let floor = oldest.wrapping_sub(1);
        header.ack_nr.wrapping_sub(floor) <= self.send.seq_nr.wrapping_sub(floor)
    }

    pub(super) fn handle_packet(&mut self, header: &UtpHeader, payload: &[u8]) {
        if self.state == State::Closed {
            return;
        }
        if header.packet_type == PacketType::Reset {
            if self.accepts_reset(header) {
                self.fail(io::ErrorKind::ConnectionReset);
            }
            return;
        }
        if header.packet_type == PacketType::Syn {
            if !self.is_initiator {
                self.recv.needs_ack = true;
            }
            return;
        }
        if self.state == State::SynSent && header.packet_type != PacketType::State {
            return;
        }
        // Until the SYN-ACK is acknowledged the source address may be forged
        if self.timers.pending_deadline.is_some() && header.ack_nr != self.send.last_sent() {
            return;
        }
        if seq_after(header.ack_nr, self.send.last_sent()) {
            return;
        }
        if header.wnd_size > self.send.peer_wnd {
            self.timers.probe_at = None;
        }
        self.send.peer_wnd = header.wnd_size;
        self.recv.reply_micros = now_micros().wrapping_sub(header.timestamp_micros);

        if self.state == State::SynSent {
            self.state = State::Connected;
            self.recv.ack_nr = header.seq_nr.wrapping_sub(1);
            if let Some(tx) = self.connect_notify.take() {
                let _ = tx.send(Ok(()));
            }
            self.notify_write();
        }

        let unacked_before = self.send.unacked.len();
        let acked = self.process_acks(header);
        self.cc.on_ack(header.timestamp_diff_micros, acked);
        if self.send.unacked.len() < unacked_before {
            self.notify_write();
        }

        if matches!(header.packet_type, PacketType::Data | PacketType::Fin) {
            let reorder_limit = if self.timers.pending_deadline.is_some() {
                PENDING_REORDER_PACKETS
            } else {
                RECV_BUF_MAX / self.mtu.packet_size
            };
            if self.recv.accept(header, payload, reorder_limit) {
                self.notify_read();
                self.timers.extend_linger();
            }
        }
        if self.recv.note_eof() {
            self.notify_read();
        }
        self.maybe_finish();
    }

    pub(super) fn service(&mut self) {
        self.fill_send_window();
        self.maybe_send_fin();
        self.fill_send_window();
        if self.recv.needs_ack && self.state != State::SynSent {
            self.queue_state_packet();
            self.recv.needs_ack = false;
        }
        self.maybe_finish();
    }

    pub(super) fn confirm_inbound(&mut self) -> bool {
        if !self.recv.ready.is_empty() {
            self.timers.pending_deadline = None;
            return true;
        }
        if self.recv.is_eof {
            self.abort();
        }
        false
    }

    fn maybe_send_fin(&mut self) {
        if self.send.wants_fin && self.state == State::Connected && self.send.queued.is_empty() {
            self.transmit_new(PacketType::Fin, Vec::new());
            self.state = State::FinSent;
        }
    }

    fn maybe_finish(&mut self) {
        if self.state == State::FinSent && self.send.unacked.is_empty() {
            if self.recv.is_eof {
                self.state = State::Closed;
            } else {
                self.timers.start_linger();
            }
        }
    }

    fn close(&mut self) {
        self.state = State::Closed;
        self.send.drop_unacked();
        self.send.queued.clear();
        self.timers.stop_sending();
    }

    pub(super) fn fail(&mut self, kind: io::ErrorKind) {
        self.error.get_or_insert(kind);
        self.recv.is_eof = true;
        self.close();
        if let Some(tx) = self.connect_notify.take() {
            let _ = tx.send(Err(io::Error::from(kind)));
        }
        self.notify_read();
        self.notify_write();
    }

    pub(super) fn abort(&mut self) {
        if self.state == State::Closed {
            return;
        }
        let reset = self
            .header(PacketType::Reset, self.conn_id_send, self.send.seq_nr)
            .encode(&[]);
        self.fail(io::ErrorKind::ConnectionAborted);
        self.outbox.push(reset);
        self.recv.needs_ack = false;
        self.timers.pending_deadline = None;
        self.timers.drop_deadline = None;
    }

    pub(super) fn force_close(&mut self) {
        self.error.get_or_insert(io::ErrorKind::TimedOut);
        self.close();
    }

    fn notify_read(&mut self) {
        if let Some(w) = self.read_waker.take() {
            w.wake();
        }
    }

    fn notify_write(&mut self) {
        if let Some(w) = self.write_waker.take() {
            w.wake();
        }
    }
}
