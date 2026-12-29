use std::net::SocketAddr;
use std::time::{Duration, Instant};

use super::super::packet::HEADER_LEN;

pub(super) const MSS: usize = 1200;
pub(super) const MAX_SACK_BYTES: usize = 32;
pub(super) const UTP_OVERHEAD: usize = HEADER_LEN + 2 + MAX_SACK_BYTES;
const MIN_DATAGRAM_V6: usize = 1232;
pub(super) const MIN_DATAGRAM_V4: usize = 548;
pub(super) const MAX_DATAGRAM_V4: usize = 1472;
const MAX_DATAGRAM_V6: usize = 1452;
pub(super) const SEARCH_GRANULARITY: usize = 16;
pub(super) const REPROBE_INTERVAL: Duration = Duration::from_secs(600);

pub(super) struct PathMtu {
    pub(super) enabled: bool,
    pub(super) packet_size: usize,
    pub(super) floor: usize,
    pub(super) ceiling: usize,
    smallest: usize,
    largest: usize,
    pub(super) probe: Option<(u16, usize)>,
    pub(super) reprobe_at: Instant,
}

impl PathMtu {
    pub(super) fn new(remote: SocketAddr) -> Self {
        let (initial, smallest, largest) = if remote.is_ipv6() {
            (MIN_DATAGRAM_V6, MIN_DATAGRAM_V6, MAX_DATAGRAM_V6)
        } else {
            (MSS + UTP_OVERHEAD, MIN_DATAGRAM_V4, MAX_DATAGRAM_V4)
        };
        Self {
            enabled: false,
            packet_size: initial - UTP_OVERHEAD,
            floor: initial,
            ceiling: largest,
            smallest,
            largest,
            probe: None,
            reprobe_at: Instant::now() + REPROBE_INTERVAL,
        }
    }

    pub(super) fn set_floor(&mut self, floor: usize) {
        self.floor = floor;
        self.packet_size = floor - UTP_OVERHEAD;
    }

    pub(super) fn update_limits(&mut self) {
        if self.floor > self.ceiling {
            self.ceiling = self.floor;
            self.set_floor((self.smallest + self.ceiling) / 2);
        }
        self.probe = None;
    }

    pub(super) fn maybe_reopen_search(&mut self) {
        if !self.enabled {
            return;
        }
        let now = Instant::now();
        if now >= self.reprobe_at {
            self.reprobe_at = now + REPROBE_INTERVAL;
            self.ceiling = self.ceiling.max(self.largest);
        }
    }

    pub(super) fn wants_probe(&self, window: usize) -> bool {
        self.enabled
            && self.probe.is_none()
            && self.ceiling >= self.floor + SEARCH_GRANULARITY
            && window > 3 * self.floor
    }

    pub(super) fn probe_payload(&self, sack_bytes: usize) -> usize {
        (self.floor + self.ceiling) / 2 - HEADER_LEN - sack_bytes
    }

    pub(super) fn on_acked(&mut self, seq: u16) {
        if let Some((probe, size)) = self.probe {
            if probe == seq {
                self.set_floor(self.floor.max(size));
                self.update_limits();
            }
        }
    }

    pub(super) fn on_lost(&mut self, seq: u16) -> bool {
        match self.probe {
            Some((probe, size)) if probe == seq && size <= self.floor => {
                self.probe = None;
                false
            }
            Some((probe, size)) if probe == seq => {
                self.ceiling = size - 1;
                self.update_limits();
                true
            }
            _ => false,
        }
    }

    pub(super) fn on_send_failed(&mut self, seq: u16, too_big: bool) {
        if too_big {
            self.on_lost(seq);
        } else if self.probe.is_some_and(|(probe, _)| probe == seq) {
            self.probe = None;
        }
    }
}
