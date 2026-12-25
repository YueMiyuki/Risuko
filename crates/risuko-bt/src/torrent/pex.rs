use super::*;

pub(super) mod pex_flag {
    pub const ENCRYPTION: u8 = 0x01;
    pub const SEED: u8 = 0x02;
    pub const UTP: u8 = 0x04;
    pub const HOLEPUNCH: u8 = 0x08;
    pub const REACHABLE: u8 = 0x10;
}

#[derive(Debug, Clone)]
pub(super) struct TokenBucket {
    tokens: f32,
    refilled: Instant,
    cap: f32,
    per_token: Duration,
}

impl TokenBucket {
    pub(super) fn new(cap: u32, per_token: Duration, now: Instant) -> Self {
        Self {
            tokens: cap as f32,
            refilled: now,
            cap: cap as f32,
            per_token,
        }
    }

    pub(super) fn take(&mut self, want: u32, now: Instant) -> u32 {
        let elapsed = now.saturating_duration_since(self.refilled);
        self.refilled = self.refilled.max(now);
        self.tokens =
            (self.tokens + elapsed.as_secs_f32() / self.per_token.as_secs_f32()).min(self.cap);
        let granted = (self.tokens as u32).min(want);
        self.tokens -= granted as f32;
        granted
    }

    pub(super) fn is_full(&self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.refilled);
        self.tokens + elapsed.as_secs_f32() / self.per_token.as_secs_f32() >= self.cap
    }
}

pub(super) struct IpBudget {
    pub(super) pex: TokenBucket,
    pub(super) connect: TokenBucket,
    last_pex_in: Option<Instant>,
    touched: Instant,
}

impl IpBudget {
    fn new(now: Instant) -> Self {
        Self {
            pex: TokenBucket::new(PEX_ACCEPT_BURST, PEX_ACCEPT_REFILL, now),
            connect: TokenBucket::new(HOLEPUNCH_CONNECT_BURST, HOLEPUNCH_CONNECT_REFILL, now),
            last_pex_in: None,
            touched: now,
        }
    }

    pub(super) fn open_pex_gap(&mut self, now: Instant) -> bool {
        if self
            .last_pex_in
            .is_some_and(|last| now.saturating_duration_since(last) < PEX_MIN_INBOUND_GAP)
        {
            return false;
        }
        self.last_pex_in = Some(now);
        true
    }

    fn is_settled(&self, now: Instant) -> bool {
        self.pex.is_full(now)
            && self.connect.is_full(now)
            && self
                .last_pex_in
                .is_none_or(|last| now.saturating_duration_since(last) >= PEX_MIN_INBOUND_GAP)
    }
}

pub(super) fn evict_oldest<K: Copy + Eq + std::hash::Hash, V>(
    map: &mut HashMap<K, V>,
    cap: usize,
    age: impl Fn(&V) -> Instant,
) {
    if map.len() < cap {
        return;
    }
    if let Some(oldest) = map.iter().min_by_key(|(_, v)| age(v)).map(|(k, _)| *k) {
        map.remove(&oldest);
    }
}

#[derive(Default)]
pub(super) struct IpBudgets {
    pub(super) entries: HashMap<IpAddr, IpBudget>,
}

impl IpBudgets {
    pub(super) fn entry(&mut self, ip: IpAddr, now: Instant) -> &mut IpBudget {
        let ip = ip.to_canonical();
        if self.entries.len() >= MAX_IP_BUDGETS && !self.entries.contains_key(&ip) {
            self.prune(now);
            evict_oldest(&mut self.entries, MAX_IP_BUDGETS, |budget| budget.touched);
        }
        let budget = self.entries.entry(ip).or_insert_with(|| IpBudget::new(now));
        budget.touched = now;
        budget
    }

    pub(super) fn prune(&mut self, now: Instant) {
        self.entries.retain(|_, budget| !budget.is_settled(now));
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn ingest_pex(
    pid: u32,
    source_ip: IpAddr,
    payload: &[u8],
    complete: bool,
    known_addrs: &HashSet<SocketAddr>,
    ip_budgets: &mut IpBudgets,
    pex_source: &mut HashMap<SocketAddr, u32>,
    now: Instant,
    ranker: &PeerRanker,
) -> Vec<SocketAddr> {
    let ip_budget = ip_budgets.entry(source_ip, now);
    if !ip_budget.open_pex_gap(now) {
        return Vec::new();
    }
    let Some(update) = crate::wire::extended::parse_ut_pex_full(payload) else {
        return Vec::new();
    };
    for addr in update.dropped {
        let addr = canonical_addr(addr);
        if pex_source.get(&addr) == Some(&pid) {
            pex_source.remove(&addr);
        }
    }
    let mut admitted: Vec<SocketAddr> = admit_pex_contacts(
        source_ip,
        update.added,
        complete,
        known_addrs,
        &mut ip_budget.pex,
        now,
    )
    .into_iter()
    .map(|(addr, _)| {
        if pex_source.len() < MAX_PEX_SOURCE_ENTRIES || pex_source.contains_key(&addr) {
            pex_source.insert(addr, pid);
        }
        addr
    })
    .collect();
    ranker.order_batch(&mut admitted);
    admitted
}

pub(super) fn queue_sourced_candidate(
    addr: SocketAddr,
    source: PeerSource,
    known_useful: bool,
    queues: &mut PeerQueues,
    known_addrs: &mut HashSet<SocketAddr>,
    blocklist: &RwLock<BlockList>,
) -> bool {
    let queued = queues.len();
    candidate_fits_source_cap(source, known_useful, queued)
        && enqueue_peer_candidate(addr, known_useful, queues, known_addrs, blocklist)
}

pub(super) fn admit_pex_contacts(
    source: IpAddr,
    added: Vec<(SocketAddr, u8)>,
    complete: bool,
    known_addrs: &HashSet<SocketAddr>,
    budget: &mut TokenBucket,
    now: Instant,
) -> Vec<(SocketAddr, u8)> {
    let mut seen_ips = HashSet::new();
    added
        .into_iter()
        .map(|(addr, flags)| (canonical_addr(addr), flags))
        .filter(|(addr, flags)| {
            !(complete && flags & pex_flag::SEED != 0)
                && peer_supplied_dialable(source, *addr)
                && (addr.ip().is_loopback() || seen_ips.insert(addr.ip()))
                && (known_addrs.contains(addr) || budget.take(1, now) == 1)
        })
        .collect()
}

pub(super) fn send_pex_updates(peers: &mut HashMap<u32, Peer>, total_pieces: usize) {
    let current: HashMap<SocketAddr, u8> = peers
        .values()
        .filter_map(|p| {
            p.listen_addr
                .map(|a| (canonical_addr(a), p.pex_flags(total_pieces)))
        })
        .collect();
    for p in peers.values_mut() {
        let Some(pex_id) = p.their_ut_pex_id else {
            continue;
        };
        let recipient_ip = p.addr.ip();
        let recipient_addrs = [
            Some(canonical_addr(p.addr)),
            p.listen_addr.map(canonical_addr),
        ];
        let added: Vec<(SocketAddr, u8)> = current
            .iter()
            .filter(|(a, _)| {
                !recipient_addrs.contains(&Some(**a))
                    && !p.pex_sent.contains(a)
                    && peer_supplied_dialable(recipient_ip, **a)
            })
            .take(MAX_PEX_ADDED_PER_MSG)
            .map(|(a, flags)| (*a, *flags))
            .collect();
        let dropped: Vec<SocketAddr> = p
            .pex_sent
            .iter()
            .filter(|a| !current.contains_key(a))
            .take(MAX_PEX_ADDED_PER_MSG)
            .copied()
            .collect();
        if added.is_empty() && dropped.is_empty() {
            continue;
        }
        let payload = crate::wire::extended::build_ut_pex(&added, &dropped);
        if p.cmd_tx
            .try_send(PeerCommand::Send(Message::Extended {
                ext_id: pex_id,
                payload,
            }))
            .is_ok()
        {
            for a in &dropped {
                p.pex_sent.remove(a);
            }
            p.pex_sent.extend(added.iter().map(|(a, _)| *a));
        }
    }
}

pub(super) fn peer_supplied_dialable(source: IpAddr, addr: SocketAddr) -> bool {
    let addr = canonical_addr(addr);
    crate::magnet::is_dialable_peer_addr(addr)
        && crate::net::reach(addr.ip()) <= crate::net::reach(source)
}
