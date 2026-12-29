use std::collections::HashMap;
use std::net::IpAddr;
use std::time::{Duration, Instant};

use super::krpc::krpc_error;
use crate::net::host_prefix;

pub(super) const QUERY_RATE_PER_SEC: f64 = 5.0;
pub(super) const QUERY_BURST: f64 = 10.0;
pub(super) const QUERY_BLOCK: Duration = Duration::from_secs(5 * 60);
pub(super) const MAX_TRACKED_QUERY_IPS: usize = 4096;
pub(super) const REPLY_BYTES_PER_SEC: f64 = 32.0 * 1024.0;

pub(super) fn is_query_packet(packet: &[u8]) -> bool {
    packet.windows(6).any(|w| w == b"1:y1:q")
}

pub(super) fn malformed_query_reply(
    packet: &[u8],
    ip: IpAddr,
    limiter: &mut InboundLimiter,
    now: Instant,
) -> Option<Vec<u8>> {
    if !is_query_packet(packet) || !limiter.allow(ip, now) {
        return None;
    }
    let tid = recover_transaction_id(packet)?;
    let reply = krpc_error(&tid, 203, b"invalid bencode", None);
    limiter.take_reply_budget(reply.len(), now).then_some(reply)
}

pub(super) struct InboundLimiter {
    pub(super) ips: HashMap<IpAddr, QueryBucket>,
    reply_tokens: f64,
    reply_refilled: Instant,
}

pub(super) struct QueryBucket {
    tokens: f64,
    refilled: Instant,
    blocked_until: Option<Instant>,
}

impl InboundLimiter {
    pub(super) fn new(now: Instant) -> Self {
        Self {
            ips: HashMap::new(),
            reply_tokens: REPLY_BYTES_PER_SEC,
            reply_refilled: now,
        }
    }

    pub(super) fn allow(&mut self, ip: IpAddr, now: Instant) -> bool {
        let ip = host_prefix(ip);
        if self.ips.len() >= MAX_TRACKED_QUERY_IPS && !self.ips.contains_key(&ip) {
            self.make_room(now);
        }
        let bucket = self.ips.entry(ip).or_insert(QueryBucket {
            tokens: QUERY_BURST,
            refilled: now,
            blocked_until: None,
        });
        if let Some(until) = bucket.blocked_until {
            if now < until {
                return false;
            }
            bucket.blocked_until = None;
            bucket.tokens = QUERY_BURST;
        }
        let elapsed = now.duration_since(bucket.refilled).as_secs_f64();
        bucket.refilled = now;
        bucket.tokens = (bucket.tokens + elapsed * QUERY_RATE_PER_SEC).min(QUERY_BURST);
        if bucket.tokens < 1.0 {
            bucket.blocked_until = Some(now + QUERY_BLOCK);
            return false;
        }
        bucket.tokens -= 1.0;
        true
    }

    fn make_room(&mut self, now: Instant) {
        self.ips.retain(|_, b| {
            b.blocked_until.is_some_and(|t| t > now)
                || now.duration_since(b.refilled) < Duration::from_secs(10)
        });
        if self.ips.len() < MAX_TRACKED_QUERY_IPS {
            return;
        }
        let mut by_age: Vec<((bool, Instant), IpAddr)> = self
            .ips
            .iter()
            .map(|(ip, bucket)| {
                let blocked = bucket.blocked_until.is_some_and(|t| t > now);
                ((blocked, bucket.refilled), *ip)
            })
            .collect();
        let evict = (MAX_TRACKED_QUERY_IPS / 8).max(1).min(by_age.len());
        by_age.select_nth_unstable_by_key(evict - 1, |(rank, _)| *rank);
        for (_, ip) in &by_age[..evict] {
            self.ips.remove(ip);
        }
    }

    pub(super) fn take_reply_budget(&mut self, bytes: usize, now: Instant) -> bool {
        let elapsed = now.duration_since(self.reply_refilled).as_secs_f64();
        self.reply_refilled = now;
        self.reply_tokens =
            (self.reply_tokens + elapsed * REPLY_BYTES_PER_SEC).min(REPLY_BYTES_PER_SEC);
        if self.reply_tokens < bytes as f64 {
            return false;
        }
        self.reply_tokens -= bytes as f64;
        true
    }
}

pub(super) fn recover_transaction_id(packet: &[u8]) -> Option<Vec<u8>> {
    let marker = b"1:t";
    let start = packet.windows(marker.len()).position(|w| w == marker)? + marker.len();
    let mut colon = start;
    while colon < packet.len() && packet[colon].is_ascii_digit() {
        colon += 1;
    }
    if colon == start || colon >= packet.len() || packet[colon] != b':' {
        return None;
    }
    let len = std::str::from_utf8(&packet[start..colon])
        .ok()?
        .parse::<usize>()
        .ok()?;
    if len == 0 || len > 32 || colon + 1 + len > packet.len() {
        return None;
    }
    Some(packet[colon + 1..colon + 1 + len].to_vec())
}
