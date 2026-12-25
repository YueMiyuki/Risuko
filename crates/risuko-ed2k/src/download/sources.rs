use std::collections::HashMap;
use std::net::SocketAddrV4;

use tokio::time::{Duration, Instant};

use crate::kad::is_public_ipv4;

const SLOT_ASK_INTERVAL: Duration = Duration::from_secs(630);
const MAX_EARLY_SLOT_ASKS: u32 = 2;
const SOURCE_RETRY_BASE: Duration = Duration::from_secs(2 * 60);
const SOURCE_RETRY_MAX: Duration = Duration::from_secs(30 * 60);
const MAX_SOURCE_ATTEMPTS: u32 = 5;
pub(super) const MAX_TRACKED_SOURCES: usize = 4096;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Origin {
    Link,
    // the server's address and the ID it gave us go into the hello
    Server { client_id: u32, addr: SocketAddrV4 },
    Kad,
}

#[derive(Debug, Clone, Copy)]
pub(super) struct Candidate {
    pub addr: SocketAddrV4,
    pub origin: Origin,
}

impl Candidate {
    pub fn new(addr: SocketAddrV4, origin: Origin) -> Self {
        Self { addr, origin }
    }

    // private addresses count only from our own tests and from links to a local setup
    pub fn is_usable(&self, allow_loopback_link: bool, allow_private: bool) -> bool {
        if self.addr.port() == 0 {
            return false;
        }
        is_public_ipv4(*self.addr.ip())
            || match self.origin {
                Origin::Link => {
                    allow_private || (allow_loopback_link && self.addr.ip().is_loopback())
                }
                Origin::Server { .. } => allow_private,
                Origin::Kad => false,
            }
    }
}

// eMule bans a client at the fourth request for a file that came too soon after the last
#[derive(Debug, Clone, Copy, Default)]
struct SlotAsks {
    last: Option<Instant>,
    early: u32,
}

impl SlotAsks {
    fn admit(&mut self, now: Instant) -> bool {
        let too_soon = self
            .last
            .is_some_and(|last| now.saturating_duration_since(last) < SLOT_ASK_INTERVAL);
        let early = match too_soon {
            true => self.early + 1,
            false => self.early.saturating_sub(1),
        };
        if early > MAX_EARLY_SLOT_ASKS {
            return false;
        }
        *self = Self {
            last: Some(now),
            early,
        };
        true
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Live { failures: u32 },
    Failed { failures: u32, retry_at: Instant },
    Done,
}

fn retry_delay(failures: u32) -> Duration {
    let doublings = failures.saturating_sub(1).min(5);
    (SOURCE_RETRY_BASE * (1 << doublings)).min(SOURCE_RETRY_MAX)
}

// every address heard of for one download and what became of it
pub(super) struct SourceBook {
    states: HashMap<SocketAddrV4, State>,
    asks: HashMap<SocketAddrV4, SlotAsks>,
    limit: usize,
}

impl SourceBook {
    pub fn new(limit: usize) -> Self {
        Self {
            states: HashMap::new(),
            asks: HashMap::new(),
            limit,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.states.is_empty()
    }

    // true when the address is new or its retry delay has passed
    pub fn admit(&mut self, addr: SocketAddrV4, now: Instant) -> bool {
        let failures = match self.states.get(&addr).copied() {
            None => {
                if self.states.len() >= self.limit && !self.evict_one() {
                    return false;
                }
                0
            }
            Some(State::Failed { failures, retry_at })
                if failures < MAX_SOURCE_ATTEMPTS && now >= retry_at =>
            {
                failures
            }
            Some(_) => return false,
        };
        self.states.insert(addr, State::Live { failures });
        true
    }

    fn failures(&self, addr: SocketAddrV4) -> u32 {
        match self.states.get(&addr) {
            Some(State::Live { failures } | State::Failed { failures, .. }) => *failures,
            Some(State::Done) | None => 0,
        }
    }

    fn set(&mut self, addr: SocketAddrV4, state: State) {
        if let Some(known) = self.states.get_mut(&addr) {
            *known = state;
        }
    }

    pub fn answered(&mut self, addr: SocketAddrV4) {
        self.set(addr, State::Live { failures: 0 });
    }

    pub fn done(&mut self, addr: SocketAddrV4) {
        self.set(addr, State::Done);
    }

    pub fn failed(&mut self, addr: SocketAddrV4, now: Instant) {
        let failures = self.failures(addr).saturating_add(1);
        let retry_at = now + retry_delay(failures);
        self.set(addr, State::Failed { failures, retry_at });
    }

    // not the source's fault: it may come back once `delay` has passed
    pub fn defer(&mut self, addr: SocketAddrV4, now: Instant, delay: Duration) {
        let state = State::Failed {
            failures: 0,
            retry_at: now + delay,
        };
        self.set(addr, state);
    }

    fn evict_one(&mut self) -> bool {
        let victim = self
            .states
            .iter()
            .filter_map(|(addr, state)| match *state {
                State::Live { .. } => None,
                State::Done => Some(((false, false, None), *addr)),
                State::Failed { failures, retry_at } => Some((
                    (true, failures >= MAX_SOURCE_ATTEMPTS, Some(retry_at)),
                    *addr,
                )),
            })
            .max_by_key(|(rank, _)| *rank)
            .map(|(_, addr)| addr);
        victim.is_some_and(|addr| {
            self.asks.remove(&addr);
            self.states.remove(&addr).is_some()
        })
    }

    pub fn may_ask(&mut self, addr: SocketAddrV4, now: Instant) -> bool {
        self.asks.entry(addr).or_default().admit(now)
    }

    pub fn last_asked(&self, addr: SocketAddrV4) -> Option<Instant> {
        self.asks.get(&addr).and_then(|asks| asks.last)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(n: u8) -> SocketAddrV4 {
        SocketAddrV4::new([8, 8, 8, n].into(), 4662)
    }

    #[test]
    fn a_failed_source_returns_after_a_doubling_delay_until_the_last_attempt() {
        let mut book = SourceBook::new(8);
        let mut now = Instant::now();
        assert!(book.admit(addr(1), now));
        assert!(!book.admit(addr(1), now));
        for attempt in 1..MAX_SOURCE_ATTEMPTS {
            book.failed(addr(1), now);
            assert!(!book.admit(addr(1), now + retry_delay(attempt) - Duration::from_secs(1)));
            now += retry_delay(attempt);
            assert!(book.admit(addr(1), now), "attempt {attempt}");
        }
        book.failed(addr(1), now);
        assert!(!book.admit(addr(1), now + SOURCE_RETRY_MAX * 2));
        assert_eq!(retry_delay(1), SOURCE_RETRY_BASE);
        assert_eq!(retry_delay(2), SOURCE_RETRY_BASE * 2);
        assert_eq!(retry_delay(40), SOURCE_RETRY_MAX);
    }

    #[test]
    fn an_answer_resets_the_failures_and_done_is_final() {
        let mut book = SourceBook::new(8);
        let now = Instant::now();
        assert!(book.admit(addr(1), now));
        book.failed(addr(1), now);
        assert!(book.admit(addr(1), now + SOURCE_RETRY_BASE));
        book.answered(addr(1));
        assert_eq!(book.failures(addr(1)), 0);
        book.done(addr(1));
        assert!(!book.admit(addr(1), now + SOURCE_RETRY_MAX * 2));
    }

    #[test]
    fn the_book_stays_within_its_cap_and_keeps_live_entries() {
        let mut book = SourceBook::new(2);
        let now = Instant::now();
        assert!(book.admit(addr(1), now));
        assert!(book.admit(addr(2), now));
        assert!(!book.admit(addr(3), now));
        book.done(addr(1));
        assert!(book.admit(addr(3), now));
        assert_eq!(book.states.len(), 2);
        assert!(book.states.contains_key(&addr(2)));
    }

    #[test]
    fn slot_requests_stay_below_the_count_that_gets_a_client_banned() {
        let mut asks = SlotAsks::default();
        let mut now = Instant::now();
        let early: usize = (0..10).filter(|_| asks.admit(now)).count();
        assert_eq!(early, 1 + MAX_EARLY_SLOT_ASKS as usize);
        now += SLOT_ASK_INTERVAL;
        assert!(asks.admit(now));
        assert!(asks.admit(now));
        assert!(!asks.admit(now));
    }

    #[test]
    fn private_addresses_are_accepted_from_local_links_only() {
        let local: SocketAddrV4 = "127.0.0.1:4662".parse().unwrap();
        let link = Candidate::new(local, Origin::Link);
        let kad = Candidate::new(local, Origin::Kad);
        assert!(link.is_usable(true, false));
        assert!(!link.is_usable(false, false));
        assert!(!kad.is_usable(true, true));
        assert!(Candidate::new(addr(1), Origin::Kad).is_usable(false, false));
    }
}
