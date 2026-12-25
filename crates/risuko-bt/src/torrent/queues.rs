use super::*;

#[derive(Default)]
pub(super) struct PeerQueues {
    pub(super) priority: VecDeque<SocketAddr>,
    pub(super) backlog: VecDeque<SocketAddr>,
    pub(super) dial_retries: VecDeque<(SocketAddr, Instant)>,
    pub(super) useful_redials: VecDeque<(SocketAddr, Instant)>,
    // Every address that is queued, being dialed or connected
    pub(super) known: HashSet<SocketAddr>,
}

impl PeerQueues {
    pub(super) fn remove(&mut self, addr: SocketAddr) {
        self.priority.retain(|queued| *queued != addr);
        self.backlog.retain(|queued| *queued != addr);
        self.dial_retries.retain(|(queued, _)| *queued != addr);
        self.useful_redials.retain(|(queued, _)| *queued != addr);
    }

    pub(super) fn evict_last(&mut self) -> Option<SocketAddr> {
        self.backlog
            .pop_back()
            .or_else(|| self.dial_retries.pop_back().map(|(addr, _)| addr))
            .or_else(|| self.useful_redials.pop_back().map(|(addr, _)| addr))
            .or_else(|| self.priority.pop_back())
    }

    pub(super) fn len(&self) -> usize {
        self.priority.len()
            + self.backlog.len()
            + self.dial_retries.len()
            + self.useful_redials.len()
    }

    // A forgotten address must leave `known` too, or it can never be queued again
    pub(super) fn forget_waiting(&mut self) {
        let waiting = self
            .priority
            .drain(..)
            .chain(self.backlog.drain(..))
            .chain(self.dial_retries.drain(..).map(|(addr, _)| addr))
            .chain(self.useful_redials.drain(..).map(|(addr, _)| addr));
        for addr in waiting {
            self.known.remove(&addr);
        }
    }

    pub(super) fn purge(&mut self, is_blocked: impl Fn(SocketAddr) -> bool) -> usize {
        let before = self.len();
        self.priority.retain(|addr| !is_blocked(*addr));
        self.backlog.retain(|addr| !is_blocked(*addr));
        self.dial_retries.retain(|(addr, _)| !is_blocked(*addr));
        self.useful_redials.retain(|(addr, _)| !is_blocked(*addr));
        self.known.retain(|addr| !is_blocked(*addr));
        before - self.len()
    }

    pub(super) fn promote_due(&mut self, now: Instant) {
        while let Some((addr, _)) = self.useful_redials.pop_front_if(|(_, due)| *due <= now) {
            if self.known.contains(&addr) {
                self.priority.push_front(addr);
            }
        }
        while let Some((addr, _)) = self.dial_retries.pop_front_if(|(_, due)| *due <= now) {
            if self.known.contains(&addr) {
                self.backlog.push_back(addr);
            }
        }
    }
}

pub(super) fn normalize_peer_queues(queues: &mut PeerQueues, active_addrs: &HashSet<SocketAddr>) {
    let old_priority = std::mem::take(&mut queues.priority);
    let old_useful_redials = std::mem::take(&mut queues.useful_redials);
    let old_dial_retries = std::mem::take(&mut queues.dial_retries);
    let old_backlog = std::mem::take(&mut queues.backlog);

    let mut seen = active_addrs.clone();
    let mut queued = 0usize;
    let mut accept = |addr: SocketAddr| {
        if queued >= MAX_PEER_BACKLOG
            || !crate::magnet::is_dialable_peer_addr(addr)
            || !seen.insert(addr)
        {
            false
        } else {
            queued += 1;
            true
        }
    };

    for addr in old_priority {
        if accept(addr) {
            queues.priority.push_back(addr);
        }
    }
    for (addr, due) in old_useful_redials {
        if accept(addr) {
            queues.useful_redials.push_back((addr, due));
        }
    }
    for (addr, due) in old_dial_retries {
        if accept(addr) {
            queues.dial_retries.push_back((addr, due));
        }
    }
    for addr in old_backlog {
        if accept(addr) {
            queues.backlog.push_back(addr);
        }
    }

    queues.known = seen;
}

pub(super) fn enqueue_peer_candidate(
    addr: SocketAddr,
    priority: bool,
    queues: &mut PeerQueues,
    blocklist: &RwLock<BlockList>,
) -> bool {
    if blocklist.read().contains(addr.ip()) {
        return false;
    }
    if !crate::magnet::is_dialable_peer_addr(addr) || queues.known.contains(&addr) {
        return false;
    }

    let queued = queues.len();
    if queued >= MAX_PEER_BACKLOG {
        if !priority {
            return false;
        }
        let evicted = queues.evict_last();
        let Some(evicted) = evicted else {
            return false;
        };
        queues.known.remove(&evicted);
    }

    if priority {
        queues.priority.push_back(addr);
    } else {
        queues.backlog.push_back(addr);
    }
    queues.known.insert(addr);
    true
}

pub(super) fn candidate_fits_source_cap(
    source: PeerSource,
    known_useful: bool,
    queued: usize,
) -> bool {
    source != PeerSource::Pex || known_useful || queued < MAX_PEX_BACKLOG
}

pub(super) fn bump_dial_failures(
    dial_failures: &mut HashMap<SocketAddr, u8>,
    addr: SocketAddr,
) -> u8 {
    if dial_failures.len() >= MAX_PEER_BACKLOG && !dial_failures.contains_key(&addr) {
        dial_failures.clear();
    }
    let failures = dial_failures.entry(addr).or_insert(0);
    *failures = failures.saturating_add(1);
    *failures
}

pub(super) fn settle_dial_failures(
    dial_failures: &mut HashMap<SocketAddr, u8>,
    addr: SocketAddr,
    fd_backpressure: bool,
    failed: bool,
) -> u8 {
    if fd_backpressure {
        0
    } else if failed {
        bump_dial_failures(dial_failures, addr)
    } else {
        dial_failures.remove(&addr);
        0
    }
}

pub(super) fn remember_useful_peer(
    useful_peers: &mut HashMap<SocketAddr, usize>,
    addr: SocketAddr,
    window: usize,
) {
    if useful_peers.len() >= MAX_USEFUL_PEERS && !useful_peers.contains_key(&addr) {
        if let Some(victim) = useful_peers.keys().next().copied() {
            useful_peers.remove(&victim);
        }
    }
    useful_peers.insert(addr, window);
}

pub(super) fn retry_failures(useful: bool, starved: bool, failures: u8) -> u8 {
    if useful && starved && failures < STARVED_FAILURE_LIMIT {
        failures.min(1)
    } else {
        failures
    }
}

pub(super) fn schedule_peer_retry(
    addr: SocketAddr,
    useful: bool,
    failures: u8,
    queues: &mut PeerQueues,
) {
    let backoff = 3u32.pow(u32::from(failures.min(MAX_DIAL_FAILURES)));
    let (queue, delay) = if useful {
        (&mut queues.useful_redials, USEFUL_PEER_REDIAL_DELAY)
    } else {
        (&mut queues.dial_retries, DIAL_RETRY_DELAY)
    };
    // With no room the address is forgotten, so a later source can offer it again
    if queue.len() >= MAX_DIAL_RETRIES {
        queues.known.remove(&addr);
        return;
    }
    let due = Instant::now() + delay * backoff;
    let at = queue.partition_point(|(_, queued)| *queued <= due);
    queue.insert(at, (addr, due));
}
