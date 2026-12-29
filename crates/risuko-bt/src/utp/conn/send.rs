use std::collections::VecDeque;
use std::time::Instant;

use super::super::packet::{PacketType, UtpHeader};
use super::recv::release_spare;
use super::{seq_after, ConnState, State, DUP_ACK_THRESHOLD};

pub(super) const SEND_BUF_MAX: usize = 512 * 1024;

pub(super) struct OutPacket {
    pub(super) packet_type: PacketType,
    pub(super) seq_nr: u16,
    pub(super) payload: Vec<u8>,
    pub(super) sent_at: Instant,
    pub(super) transmissions: u32,
    pub(super) need_resend: bool,
    pub(super) fast_resent: bool,
}

impl OutPacket {
    pub(super) fn new(packet_type: PacketType, seq_nr: u16, payload: Vec<u8>) -> Self {
        Self {
            packet_type,
            seq_nr,
            payload,
            sent_at: Instant::now(),
            transmissions: 1,
            need_resend: false,
            fast_resent: false,
        }
    }
}

pub(super) struct SendSide {
    pub(super) seq_nr: u16,
    pub(super) queued: VecDeque<u8>,
    pub(super) unacked: VecDeque<OutPacket>,
    pub(super) in_flight: usize,
    pub(super) resend_count: usize,
    pub(super) peer_wnd: u32,
    last_ack: Option<u16>,
    dup_acks: usize,
    pub(super) wants_fin: bool,
}

impl SendSide {
    pub(super) fn new(seq_nr: u16, peer_wnd: u32) -> Self {
        Self {
            seq_nr,
            queued: VecDeque::new(),
            unacked: VecDeque::new(),
            in_flight: 0,
            resend_count: 0,
            peer_wnd,
            last_ack: None,
            dup_acks: 0,
            wants_fin: false,
        }
    }

    pub(super) fn last_sent(&self) -> u16 {
        self.seq_nr.wrapping_sub(1)
    }

    fn take(&mut self, len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len);
        let (head, tail) = self.queued.as_slices();
        let first = head.len().min(len);
        out.extend_from_slice(&head[..first]);
        out.extend_from_slice(&tail[..len - first]);
        self.queued.drain(..len);
        release_spare(&mut self.queued);
        out
    }

    fn account_removed(&mut self, p: &OutPacket) {
        if p.need_resend {
            self.resend_count = self.resend_count.saturating_sub(1);
        } else {
            self.in_flight = self.in_flight.saturating_sub(p.payload.len());
        }
    }

    pub(super) fn drop_unacked(&mut self) {
        self.unacked.clear();
        self.in_flight = 0;
        self.resend_count = 0;
    }

    pub(super) fn mark_all_for_resend(&mut self) {
        for p in self.unacked.iter_mut() {
            p.need_resend = true;
            p.fast_resent = false;
        }
        self.in_flight = 0;
        self.resend_count = self.unacked.len();
        self.dup_acks = 0;
    }
}

impl ConnState {
    fn may_send(&self, len: usize) -> bool {
        let in_flight = self.send.in_flight;
        let fits_peer = in_flight + len <= self.send.peer_wnd as usize;
        if in_flight == 0 {
            return fits_peer || self.timers.probe_due;
        }
        fits_peer && in_flight + len <= self.cc.max_window
    }

    fn may_fast_resend(&self, p: &OutPacket) -> bool {
        !p.fast_resent || p.sent_at.elapsed() >= self.cc.rto
    }

    fn note_cwnd_block(&mut self, len: usize) {
        self.cc
            .note_block(len, self.send.in_flight, self.send.peer_wnd as usize);
    }

    pub(super) fn fill_send_window(&mut self) {
        if self.state == State::SynSent || self.state == State::Closed {
            return;
        }
        if self.timers.pace_at.is_some_and(|at| Instant::now() < at) {
            return;
        }
        self.timers.pace_at = None;
        let burst = self.cc.burst_limit(self.mtu.packet_size);
        let mut sent = 0usize;
        let mut paced = false;
        while self.send.resend_count > 0 {
            let Some(idx) = self.send.unacked.iter().position(|p| p.need_resend) else {
                break;
            };
            let len = self.send.unacked[idx].payload.len();
            if !self.may_send(len) {
                self.note_cwnd_block(len);
                break;
            }
            if sent >= burst {
                paced = true;
                break;
            }
            self.retransmit(idx);
            sent += 1;
        }
        if self.state == State::Connected && !paced {
            if !self.send.queued.is_empty() {
                self.mtu.maybe_reopen_search();
            }
            while !self.send.queued.is_empty() {
                if self.mtu.wants_probe(self.cc.max_window) && self.probe_out.is_none() {
                    let sack = self.recv.selective_ack().map_or(0, |mask| 2 + mask.len());
                    let payload = self.mtu.probe_payload(sack);
                    if self.send.queued.len() >= payload && self.may_send(payload) {
                        let payload = self.send.take(payload);
                        self.transmit_probe(payload);
                        sent += 1;
                        continue;
                    }
                }
                let take = self.send.queued.len().min(self.mtu.packet_size);
                if take < self.mtu.packet_size && self.send.in_flight > 0 && !self.send.wants_fin {
                    break;
                }
                if !self.may_send(take) {
                    self.note_cwnd_block(take);
                    break;
                }
                if sent >= burst {
                    paced = true;
                    break;
                }
                let payload = self.send.take(take);
                self.transmit_new(PacketType::Data, payload);
                sent += 1;
            }
        }
        if paced {
            let now = Instant::now();
            self.timers.pace_at = Some(now + self.cc.pace_interval(burst, self.mtu.packet_size));
            self.cc.last_maxed_out = Some(now);
        }
        self.arm_window_probe();
    }

    fn take_seq(&mut self) -> u16 {
        let seq = self.send.seq_nr;
        self.send.seq_nr = seq.wrapping_add(1);
        seq
    }

    fn note_sent(&mut self) {
        self.timers.probe_due = false;
        self.timers.arm_rto();
        self.recv.needs_ack = false;
    }

    fn transmit_probe(&mut self, payload: Vec<u8>) {
        let p = OutPacket::new(PacketType::Data, self.take_seq(), payload);
        self.send.in_flight += p.payload.len();
        let bytes = self.encode(&p);
        self.mtu.probe = Some((p.seq_nr, bytes.len()));
        self.probe_out = Some((p.seq_nr, bytes));
        self.send.unacked.push_back(p);
        self.note_sent();
    }

    pub(super) fn transmit_new(&mut self, packet_type: PacketType, payload: Vec<u8>) {
        let p = OutPacket::new(packet_type, self.take_seq(), payload);
        self.send.in_flight += p.payload.len();
        self.outbox.push(self.encode(&p));
        self.send.unacked.push_back(p);
        self.note_sent();
    }

    pub(super) fn retransmit(&mut self, idx: usize) {
        let Some(p) = self.send.unacked.get_mut(idx) else {
            return;
        };
        p.sent_at = Instant::now();
        p.transmissions += 1;
        if p.need_resend {
            p.need_resend = false;
            self.send.resend_count = self.send.resend_count.saturating_sub(1);
            self.send.in_flight += p.payload.len();
        }
        let bytes = self.encode(&self.send.unacked[idx]);
        self.outbox.push(bytes);
        self.note_sent();
    }

    pub(super) fn process_acks(&mut self, header: &UtpHeader) -> usize {
        let mut acked = self.process_ack(header);
        if let Some(mask) = &header.selective_ack {
            acked += self.process_selective_ack(header.ack_nr, mask);
        }
        acked
    }

    fn process_ack(&mut self, header: &UtpHeader) -> usize {
        let ack_nr = header.ack_nr;
        let mut acked_bytes = 0usize;
        let mut acked_any = false;
        while let Some(front) = self.send.unacked.front() {
            if seq_after(front.seq_nr, ack_nr) {
                break;
            }
            let Some(p) = self.send.unacked.pop_front() else {
                break;
            };
            self.send.account_removed(&p);
            acked_any = true;
            acked_bytes += p.payload.len();
            if p.transmissions == 1 {
                self.cc.update_rtt(p.sent_at.elapsed());
                self.mtu.on_acked(p.seq_nr);
            }
        }
        if acked_any {
            self.send.dup_acks = 0;
            if self
                .cc
                .recovery_seq
                .is_some_and(|seq| !seq_after(seq, ack_nr))
            {
                self.cc.recovery_seq = None;
            }
            self.timers.rto_base = (!self.send.unacked.is_empty()).then(Instant::now);
        } else if header.packet_type == PacketType::State
            && self.send.last_ack == Some(ack_nr)
            && !self.send.unacked.is_empty()
        {
            self.send.dup_acks += 1;
            if self.send.dup_acks == DUP_ACK_THRESHOLD {
                self.fast_retransmit_front(ack_nr);
            }
        }
        self.send.last_ack = Some(ack_nr);
        acked_bytes
    }

    fn fast_retransmit_front(&mut self, ack_nr: u16) {
        let lost = ack_nr.wrapping_add(1);
        if self
            .send
            .unacked
            .front()
            .is_some_and(|p| p.seq_nr == lost && self.may_fast_resend(p))
        {
            self.send.unacked[0].fast_resent = true;
            if !self.mtu.on_lost(lost) {
                self.cc.on_loss(self.send.last_sent());
            }
            self.retransmit(0);
        }
    }

    fn process_selective_ack(&mut self, ack_nr: u16, mask: &[u8]) -> usize {
        let total: usize = mask.iter().map(|b| b.count_ones() as usize).sum();
        if total == 0 {
            return 0;
        }
        let base = ack_nr.wrapping_add(2);
        let nbits = mask.len() * 8;
        let bit_of = |seq: u16| seq.wrapping_sub(base) as usize;
        let is_set = |bit: usize| bit < nbits && mask[bit / 8] & (1 << (bit % 8)) != 0;
        let mut acked_bytes = 0usize;
        let mut samples = Vec::new();
        let (mut gone_in_flight, mut gone_resend) = (0usize, 0usize);
        self.send.unacked.retain(|p| {
            if !is_set(bit_of(p.seq_nr)) {
                return true;
            }
            acked_bytes += p.payload.len();
            if p.need_resend {
                gone_resend += 1;
            } else {
                gone_in_flight += p.payload.len();
            }
            if p.transmissions == 1 {
                samples.push((p.seq_nr, p.sent_at.elapsed()));
            }
            false
        });
        self.send.in_flight = self.send.in_flight.saturating_sub(gone_in_flight);
        self.send.resend_count = self.send.resend_count.saturating_sub(gone_resend);
        for (seq, sample) in samples {
            self.cc.update_rtt(sample);
            self.mtu.on_acked(seq);
        }
        let mut lost: Vec<usize> = Vec::new();
        let (mut cursor, mut set_below) = (0usize, 0usize);
        for (idx, p) in self.send.unacked.iter().enumerate() {
            if !self.may_fast_resend(p) {
                continue;
            }
            let bit = bit_of(p.seq_nr);
            let sacked_after = if bit >= 0x8000 {
                total
            } else if bit >= nbits {
                0
            } else {
                while cursor <= bit {
                    set_below += usize::from(is_set(cursor));
                    cursor += 1;
                }
                total - set_below
            };
            if sacked_after >= DUP_ACK_THRESHOLD {
                lost.push(idx);
            }
        }
        if !lost.is_empty() {
            let mut congestion = false;
            for &idx in &lost {
                let seq = self.send.unacked[idx].seq_nr;
                congestion |= !self.mtu.on_lost(seq);
            }
            if congestion {
                self.cc.on_loss(self.send.last_sent());
            }
            for idx in lost {
                self.send.unacked[idx].fast_resent = true;
                self.retransmit(idx);
            }
        }
        acked_bytes
    }
}
