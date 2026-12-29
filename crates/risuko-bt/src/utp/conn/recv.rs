use std::cell::Cell;
use std::collections::{BTreeMap, VecDeque};

use super::super::packet::{PacketType, UtpHeader};
use super::mtu::MAX_SACK_BYTES;
use super::seq_after;

pub(super) const RECV_BUF_MAX: usize = 1024 * 1024;
pub(super) const MAX_REORDER_DISTANCE: u16 = 2048;

pub(super) struct RecvSide {
    pub(super) ack_nr: u16,
    pub(super) ready: VecDeque<u8>,
    pub(super) reorder: BTreeMap<u16, Vec<u8>>,
    pub(super) reorder_bytes: usize,
    pub(super) last_advertised: Cell<u32>,
    pub(super) reply_micros: u32,
    pub(super) peer_fin: Option<u16>,
    pub(super) is_eof: bool,
    pub(super) needs_ack: bool,
    pub(super) is_reader_gone: bool,
}

impl Default for RecvSide {
    fn default() -> Self {
        Self {
            ack_nr: 0,
            ready: VecDeque::new(),
            reorder: BTreeMap::new(),
            reorder_bytes: 0,
            last_advertised: Cell::new(RECV_BUF_MAX as u32),
            reply_micros: 0,
            peer_fin: None,
            is_eof: false,
            needs_ack: false,
            is_reader_gone: false,
        }
    }
}

impl RecvSide {
    fn window(&self) -> u32 {
        let used = self.ready.len().saturating_add(self.reorder_bytes);
        RECV_BUF_MAX.saturating_sub(used) as u32
    }

    pub(super) fn advertise_window(&self) -> u32 {
        let window = self.window();
        self.last_advertised.set(window);
        window
    }

    // Tells a sender that saw a closed window that there is room again
    pub(super) fn note_window_update(&mut self, packet_size: usize) {
        let threshold = packet_size as u32;
        if self.last_advertised.get() < threshold && self.window() >= threshold {
            self.needs_ack = true;
        }
    }

    pub(super) fn selective_ack(&self) -> Option<Vec<u8>> {
        if self.reorder.is_empty() {
            return None;
        }
        let base = self.ack_nr.wrapping_add(2);
        let max_bits = MAX_SACK_BYTES * 8;
        let mut mask = [0u8; MAX_SACK_BYTES];
        let mut highest: Option<usize> = None;
        for &seq in self.reorder.keys() {
            let bit = seq.wrapping_sub(base) as usize;
            if bit < max_bits {
                mask[bit / 8] |= 1 << (bit % 8);
                highest = highest.max(Some(bit));
            }
        }
        Some(mask[..(highest? / 32 + 1) * 4].to_vec())
    }

    pub(super) fn accept(
        &mut self,
        header: &UtpHeader,
        payload: &[u8],
        reorder_limit: usize,
    ) -> bool {
        self.needs_ack = true;
        let payload = if self.is_reader_gone { &[] } else { payload };
        let distance = header.seq_nr.wrapping_sub(self.ack_nr);
        if distance == 0 || distance >= 0x8000 || distance > MAX_REORDER_DISTANCE {
            return false;
        }
        if self.window() == 0 && !payload.is_empty() {
            return false;
        }
        if distance > 1 {
            // Record an out-of-order FIN even when the buffer is full, or EOF can stall
            if header.packet_type == PacketType::Fin {
                self.peer_fin = Some(header.seq_nr);
            }
            if self.reorder.len() < reorder_limit {
                if let Some(old) = self.reorder.insert(header.seq_nr, payload.to_vec()) {
                    self.reorder_bytes = self.reorder_bytes.saturating_sub(old.len());
                }
                self.reorder_bytes += payload.len();
            }
            return false;
        }
        let mut delivered = self.consume(header.packet_type, header.seq_nr, payload);
        loop {
            let next = self.ack_nr.wrapping_add(1);
            let Some(buf) = self.reorder.remove(&next) else {
                break;
            };
            self.reorder_bytes = self.reorder_bytes.saturating_sub(buf.len());
            let packet_type = if Some(next) == self.peer_fin {
                PacketType::Fin
            } else {
                PacketType::Data
            };
            delivered |= self.consume(packet_type, next, &buf);
        }
        delivered
    }

    fn consume(&mut self, packet_type: PacketType, seq: u16, payload: &[u8]) -> bool {
        self.ack_nr = seq;
        if packet_type == PacketType::Fin {
            self.peer_fin = Some(seq);
        } else if !payload.is_empty() && !self.is_reader_gone {
            self.ready.extend(payload);
            return true;
        }
        false
    }

    pub(super) fn note_eof(&mut self) -> bool {
        let reached = self
            .peer_fin
            .is_some_and(|fin| !seq_after(fin, self.ack_nr));
        self.is_eof |= reached;
        reached
    }

    pub(super) fn discard(&mut self) {
        self.is_reader_gone = true;
        self.ready = VecDeque::new();
        for payload in self.reorder.values_mut() {
            *payload = Vec::new();
        }
        self.reorder_bytes = 0;
    }
}

const SPARE_BYTES: usize = 256 * 1024;

// A queue that once backed up must not keep its peak size while the connection idles
pub(super) fn release_spare(queue: &mut VecDeque<u8>) {
    if queue.is_empty() && queue.capacity() > SPARE_BYTES {
        queue.shrink_to(SPARE_BYTES / 4);
    }
}
