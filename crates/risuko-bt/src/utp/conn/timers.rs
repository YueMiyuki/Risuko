use std::io;
use std::time::{Duration, Instant};

use super::super::packet::PacketType;
use super::{ConnState, State};

pub(super) const MAX_RETRANSMITS: u32 = 8;
const SEND_RETRY_DELAY: Duration = Duration::from_millis(100);
const MAX_SEND_RETRIES: u32 = 8;
pub(in crate::utp) const LINGER_TIMEOUT: Duration = Duration::from_secs(30);
const DROPPED_LIFETIME: Duration = Duration::from_secs(60);
pub(super) const PENDING_INBOUND_TIMEOUT: Duration = Duration::from_secs(10);
const MIN_ZERO_WINDOW_PROBE: Duration = Duration::from_secs(1);

#[derive(Default)]
pub(super) struct Timers {
    pub(super) rto_base: Option<Instant>,
    // Zero window probe: when to send one, and that one is owed
    pub(super) probe_at: Option<Instant>,
    pub(super) probe_due: bool,
    pub(super) pace_at: Option<Instant>,
    pub(super) fin_acked_at: Option<Instant>,
    pub(super) pending_deadline: Option<Instant>,
    pub(super) drop_deadline: Option<Instant>,
    pub(super) send_retry_at: Option<Instant>,
    pub(super) send_retry_count: u32,
}

impl Timers {
    pub(super) fn arm_rto(&mut self) {
        self.rto_base.get_or_insert_with(Instant::now);
    }

    pub(super) fn start_linger(&mut self) {
        self.fin_acked_at.get_or_insert_with(Instant::now);
    }

    pub(super) fn extend_linger(&mut self) {
        if self.fin_acked_at.is_some() {
            self.fin_acked_at = Some(Instant::now());
        }
    }

    pub(super) fn bound_lifetime(&mut self) {
        self.drop_deadline
            .get_or_insert_with(|| Instant::now() + DROPPED_LIFETIME);
    }

    pub(super) fn stop_sending(&mut self) {
        self.rto_base = None;
        self.probe_at = None;
        self.pace_at = None;
    }
}

impl ConnState {
    pub(super) fn arm_window_probe(&mut self) {
        let is_blocked = !self.send.queued.is_empty() || self.send.resend_count > 0;
        if is_blocked
            && self.send.in_flight == 0
            && self.timers.probe_at.is_none()
            && !self.timers.probe_due
        {
            self.timers.probe_at = Some(Instant::now() + self.cc.rto.max(MIN_ZERO_WINDOW_PROBE));
        }
    }

    fn teardown_at(&self) -> Option<Instant> {
        [self.timers.pending_deadline, self.timers.drop_deadline]
            .into_iter()
            .flatten()
            .min()
            .filter(|_| self.state != State::Closed)
    }

    pub(in crate::utp) fn check_timers(&mut self) {
        let now = Instant::now();
        if self.teardown_at().is_some_and(|at| now >= at) {
            self.abort();
            return;
        }
        if self.timers.probe_at.is_some_and(|at| now >= at) {
            self.timers.probe_at = None;
            self.timers.probe_due = true;
        }
        if self.state == State::FinSent
            && self
                .timers
                .fin_acked_at
                .is_some_and(|at| now >= at + LINGER_TIMEOUT)
        {
            self.recv.is_eof = true;
            self.state = State::Closed;
            self.notify_read();
            self.notify_write();
            return;
        }
        let Some(base) = self.timers.rto_base else {
            return;
        };
        let Some(oldest) = self.send.unacked.front() else {
            self.timers.rto_base = None;
            return;
        };
        if now < base + self.cc.rto {
            return;
        }
        if oldest.transmissions >= MAX_RETRANSMITS {
            self.fail(io::ErrorKind::TimedOut);
            return;
        }
        // A lost SYN or a repeated timeout says nothing about the path's capacity
        let measures_path = oldest.packet_type != PacketType::Syn;
        let seq = oldest.seq_nr;
        if self.send.unacked.len() == 1 && self.mtu.on_lost(seq) {
            self.timers.rto_base = None;
            self.retransmit(0);
            return;
        }
        self.mtu.probe = None;
        self.cc
            .on_timeout(self.mtu.packet_size, measures_path, self.send.last_sent());
        self.send.mark_all_for_resend();
        self.timers.rto_base = None;
        self.retransmit(0);
    }

    pub(in crate::utp) fn next_deadline(&self) -> Option<Instant> {
        let retransmit_at = self
            .timers
            .rto_base
            .filter(|_| !self.send.unacked.is_empty())
            .map(|base| base + self.cc.rto);
        let fin_wait = self
            .timers
            .fin_acked_at
            .filter(|_| self.state == State::FinSent)
            .map(|at| at + LINGER_TIMEOUT);
        let pace = self
            .timers
            .pace_at
            .filter(|_| matches!(self.state, State::Connected | State::FinSent));
        [
            retransmit_at,
            self.timers.probe_at,
            self.timers.send_retry_at,
            fin_wait,
            pace,
            self.teardown_at(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    pub(in crate::utp) fn is_waiting_to_resend(&self) -> bool {
        self.timers
            .send_retry_at
            .is_some_and(|retry_at| retry_at > Instant::now())
    }

    pub(in crate::utp) fn take_probe(&mut self) -> Option<(u16, Vec<u8>)> {
        self.timers.send_retry_at = None;
        self.probe_out.take()
    }

    pub(in crate::utp) fn take_outbox(&mut self) -> Vec<Vec<u8>> {
        std::mem::take(&mut self.outbox)
    }

    pub(in crate::utp) fn mtu_probe_send_failed(&mut self, seq: u16, too_big: bool) {
        self.mtu.on_send_failed(seq, too_big);
        if let Some(idx) = self.send.unacked.iter().position(|p| p.seq_nr == seq) {
            self.retransmit(idx);
        }
    }

    pub(in crate::utp) fn retry_datagrams(&mut self, mut datagrams: Vec<Vec<u8>>) -> bool {
        if self.timers.send_retry_count >= MAX_SEND_RETRIES {
            return false;
        }
        self.timers.send_retry_count += 1;
        self.timers.send_retry_at = Some(Instant::now() + SEND_RETRY_DELAY);
        datagrams.append(&mut self.outbox);
        self.outbox = datagrams;
        true
    }

    pub(in crate::utp) fn record_send_success(&mut self) {
        self.timers.send_retry_count = 0;
    }
}
