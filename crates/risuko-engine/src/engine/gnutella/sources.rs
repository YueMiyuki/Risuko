use std::net::IpAddr;
use std::time::Duration;

use tokio::time::Instant;

use super::link::SourceAddr;
use crate::engine::segmented::{retry_delay, Exit, RangeSet};

pub(super) const MAX_SOURCES: usize = 32;
const MAX_SEEN_SOURCES: usize = 128;
const MAX_BUSY_REPLIES: u32 = 20;
const MAX_RETRY_AFTER: u64 = 120;
const DEFAULT_RETRY_AFTER: u64 = 30;
pub(super) const CORRUPT: &str = "a source sent data that does not match the file's hash";

#[derive(Debug, Clone, Default)]
pub(super) struct Known {
    pub available: Option<RangeSet>,
    pub whole_only: bool,
    pub tree_asked: bool,
    pub rate: Option<u64>,
}

pub(super) struct Source {
    pub addr: SourceAddr,
    pub local: bool,
    pub failures: u32,
    pub busy_replies: u32,
    pub retry_at: Option<Instant>,
    pub dead: bool,
    pub active: bool,
    pub known: Known,
}

impl Source {
    pub(super) fn new(addr: SourceAddr) -> Self {
        Self {
            local: is_local_host(&addr.host),
            addr,
            failures: 0,
            busy_replies: 0,
            retry_at: None,
            dead: false,
            active: false,
            known: Known::default(),
        }
    }

    pub(super) fn ready(&self, now: Instant) -> bool {
        !self.dead && !self.active && self.retry_at.is_none_or(|at| at <= now)
    }

    pub(super) fn ended(
        &mut self,
        exit: Exit,
        served: bool,
        retry_base: Duration,
    ) -> Result<Option<String>, String> {
        self.active = false;
        if served {
            self.failures = 0;
            self.busy_replies = 0;
        }
        Ok(match exit {
            Exit::Idle | Exit::Cancelled => None,
            Exit::Busy(after) => {
                self.busy_replies += 1;
                if self.busy_replies > MAX_BUSY_REPLIES {
                    self.dead = true;
                    Some("the source stayed busy".into())
                } else {
                    let wait = match after.unwrap_or(DEFAULT_RETRY_AFTER).min(MAX_RETRY_AFTER) {
                        0 => retry_base,
                        seconds => Duration::from_secs(seconds),
                    };
                    self.retry_at = Some(Instant::now() + wait);
                    None
                }
            }
            Exit::Failed(message) => {
                self.failures += 1;
                match retry_delay(retry_base, self.failures) {
                    Some(wait) => self.retry_at = Some(Instant::now() + wait),
                    None => self.dead = true,
                }
                Some(message)
            }
            Exit::Gone(message) => {
                self.dead = true;
                Some(message)
            }
            Exit::Corrupt => {
                self.dead = true;
                Some(CORRUPT.into())
            }
            Exit::Fatal(message) => return Err(message),
        })
    }
}

fn is_local_host(host: &str) -> bool {
    match host.parse::<IpAddr>() {
        Ok(IpAddr::V4(ip)) => {
            ip.is_private()
                || ip.is_loopback()
                || ip.is_link_local()
                || ip.is_unspecified()
                || ip.is_broadcast()
                || ip.is_multicast()
                || (ip.octets()[0] == 100 && ip.octets()[1] & 0xc0 == 64)
        }
        Ok(IpAddr::V6(ip)) => {
            ip.is_loopback()
                || ip.is_unspecified()
                || ip.is_multicast()
                || ip.segments()[0] & 0xfe00 == 0xfc00
                || ip.segments()[0] & 0xffc0 == 0xfe80
        }
        Err(_) => false,
    }
}

// Addresses a peer names: only a local peer may point the download at the local network
pub(super) fn admit(sources: &mut Vec<Source>, from_local: bool, found: Vec<SourceAddr>) {
    let mut live = sources.iter().filter(|source| !source.dead).count();
    for addr in found {
        if live >= MAX_SOURCES || sources.len() >= MAX_SEEN_SOURCES {
            return;
        }
        if !addr.wire_safe() || (is_local_host(&addr.host) && !from_local) {
            continue;
        }
        let known = sources
            .iter()
            .any(|source| source.addr.host == addr.host && source.addr.port == addr.port);
        if !known {
            sources.push(Source::new(addr));
            live += 1;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_public_peer_cannot_point_the_download_at_private_addresses() {
        let urn = "urn:sha1:PLSTQHKO5F2F5OJG6DNCKEXNV6YLQ47A";
        let named = || {
            vec![
                SourceAddr::n2r("192.168.1.10".into(), 6346, urn),
                SourceAddr::n2r("127.0.0.1".into(), 80, urn),
                SourceAddr::n2r("100.64.0.1".into(), 6346, urn),
                SourceAddr::n2r("fe80::1".into(), 6346, urn),
                SourceAddr::n2r("8.8.8.8".into(), 6346, urn),
                SourceAddr::n2r("8.8.8.8".into(), 6346, urn),
            ]
        };
        let mut sources = Vec::new();
        admit(&mut sources, false, named());
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].addr.host, "8.8.8.8");
        let mut lan = Vec::new();
        admit(&mut lan, true, named());
        assert_eq!(lan.len(), 5);
        assert!(lan[0].local && !lan[4].local);
        let mut full = Vec::new();
        let many = (0..100)
            .map(|i| SourceAddr::n2r(format!("9.9.{}.{}", i / 250, i % 250 + 1), 6346, urn));
        admit(&mut full, false, many.collect());
        assert_eq!(full.len(), MAX_SOURCES);
    }

    #[test]
    fn dead_sources_make_room_for_new_ones_up_to_a_limit() {
        let urn = "urn:sha1:PLSTQHKO5F2F5OJG6DNCKEXNV6YLQ47A";
        let named = |from: usize, count: usize| {
            (from..from + count)
                .map(|i| SourceAddr::n2r(format!("9.9.{}.{}", i / 250, i % 250 + 1), 6346, urn))
                .collect::<Vec<_>>()
        };
        let mut sources = Vec::new();
        admit(&mut sources, false, named(0, MAX_SOURCES));
        sources.iter_mut().take(2).for_each(|s| s.dead = true);
        admit(&mut sources, false, named(0, MAX_SOURCES + 10));
        assert_eq!(sources.len(), MAX_SOURCES + 2);
        for round in 1..8 {
            sources.iter_mut().for_each(|s| s.dead = true);
            admit(&mut sources, false, named(round * 100, MAX_SOURCES));
        }
        assert_eq!(sources.len(), MAX_SEEN_SOURCES);
    }
}
