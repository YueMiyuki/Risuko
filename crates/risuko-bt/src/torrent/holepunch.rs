use super::*;

#[derive(Debug, Clone, Copy)]
pub(super) struct HolepunchAttempt {
    at: Instant,
    relay: u32,
    answered: bool,
}

#[derive(Debug)]
pub(super) struct HolepunchState {
    pub(super) enabled: bool,
    v6: bool,
    own_ports: [u16; 3],
    pub(super) initiated: HashMap<SocketAddr, HolepunchAttempt>,
    pub(super) targets: HashMap<SocketAddr, Instant>,
    unsolicited: TokenBucket,
}

impl Default for HolepunchState {
    fn default() -> Self {
        Self::new(false, 0, None)
    }
}

impl HolepunchState {
    pub(super) fn new(enabled: bool, listen_port: u16, utp_port: Option<u16>) -> Self {
        Self {
            enabled,
            v6: false,
            own_ports: [listen_port, utp_port.unwrap_or(0), 0],
            initiated: HashMap::new(),
            targets: HashMap::new(),
            unsolicited: TokenBucket::new(
                HOLEPUNCH_UNSOLICITED_BURST,
                HOLEPUNCH_UNSOLICITED_REFILL,
                Instant::now(),
            ),
        }
    }

    pub(super) fn with_v6_port(mut self, port: Option<u16>) -> Self {
        self.v6 = port == Some(self.own_ports[0]);
        self.own_ports[2] = port.unwrap_or(0);
        self
    }

    pub(super) fn can_initiate(&self, target: &SocketAddr, now: Instant) -> bool {
        (self.v6 || !target.ip().to_canonical().is_ipv6())
            && self.initiated.get(target).is_none_or(|attempt| {
                let ttl = if attempt.answered {
                    HOLEPUNCH_TTL
                } else {
                    HOLEPUNCH_UNANSWERED_TTL
                };
                now.saturating_duration_since(attempt.at) >= ttl
            })
    }

    fn admit_unsolicited(&mut self, now: Instant) -> bool {
        self.unsolicited.take(1, now) == 1
    }

    pub(super) fn note_initiated(&mut self, target: SocketAddr, relay: u32, now: Instant) {
        if self.initiated.len() >= MAX_HOLEPUNCH_ENTRIES && !self.initiated.contains_key(&target) {
            self.prune(now);
            evict_oldest(&mut self.initiated, MAX_HOLEPUNCH_ENTRIES, |attempt| {
                attempt.at
            });
        }
        self.initiated.insert(
            target,
            HolepunchAttempt {
                at: now,
                relay,
                answered: false,
            },
        );
    }

    pub(super) fn take_answer(&mut self, target: &SocketAddr, relay: u32, now: Instant) -> bool {
        let open = |attempt: &HolepunchAttempt| {
            attempt.relay == relay
                && !attempt.answered
                && now.saturating_duration_since(attempt.at) < HOLEPUNCH_TTL
        };
        let key = match self.initiated.get(target) {
            Some(attempt) if open(attempt) => *target,
            _ => {
                let ip = target.ip().to_canonical();
                let matched = self
                    .initiated
                    .iter()
                    .filter(|(addr, attempt)| addr.ip().to_canonical() == ip && open(attempt))
                    .min_by_key(|(_, attempt)| attempt.at)
                    .map(|(addr, _)| *addr);
                match matched {
                    Some(addr) => addr,
                    None => return false,
                }
            }
        };
        self.initiated
            .get_mut(&key)
            .map(|attempt| attempt.answered = true)
            .is_some()
    }

    pub(super) fn note_target(&mut self, target: SocketAddr, now: Instant) {
        if self.targets.len() >= MAX_HOLEPUNCH_ENTRIES && !self.targets.contains_key(&target) {
            self.prune(now);
            evict_oldest(&mut self.targets, MAX_HOLEPUNCH_ENTRIES, |at| *at);
        }
        self.targets.insert(target, now);
    }

    pub(super) fn is_target(&self, target: &SocketAddr, now: Instant) -> bool {
        self.targets
            .get(target)
            .is_some_and(|at| now.saturating_duration_since(*at) < HOLEPUNCH_TTL)
    }

    pub(super) fn is_own_endpoint(
        &self,
        addr: SocketAddr,
        their_view_of_us: Option<IpAddr>,
        elected: &ExternalAddresses,
    ) -> bool {
        addr.port() != 0
            && self.own_ports.contains(&addr.port())
            && (their_view_of_us.is_some_and(|ip| ip.to_canonical() == addr.ip().to_canonical())
                || elected.contains(addr.ip()))
    }

    pub(super) fn drop_relay(&mut self, relay: u32) {
        self.initiated
            .retain(|_, attempt| attempt.relay != relay || attempt.answered);
    }

    pub(super) fn forget(&mut self, addr: &SocketAddr) {
        self.initiated.remove(addr);
        self.targets.remove(addr);
    }

    pub(super) fn retain(&mut self, mut keep: impl FnMut(&SocketAddr) -> bool) {
        self.initiated.retain(|addr, _| keep(addr));
        self.targets.retain(|addr, _| keep(addr));
    }

    pub(super) fn clear(&mut self) {
        self.initiated.clear();
        self.targets.clear();
    }

    pub(super) fn prune(&mut self, now: Instant) {
        self.initiated
            .retain(|_, attempt| now.saturating_duration_since(attempt.at) < HOLEPUNCH_TTL);
        self.targets
            .retain(|_, at| now.saturating_duration_since(*at) < HOLEPUNCH_TTL);
    }
}

pub(super) fn holepunch_supported(
    private: bool,
    utp: Option<&Arc<UtpSocket>>,
    listen_port: u16,
) -> bool {
    !private && utp.is_some_and(|socket| socket.local_addr().port() == listen_port)
}

pub(super) struct HolepunchSender<'a> {
    pub(super) pid: u32,
    pub(super) addr: SocketAddr,
    pub(super) hp_id: Option<u8>,
    pub(super) their_view_of_us: Option<IpAddr>,
    pub(super) elected: ExternalAddresses,
    pub(super) cmd: &'a mpsc::Sender<PeerCommand>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn handle_holepunch(
    hp: HolepunchMsg,
    from: &HolepunchSender,
    peers: &HashMap<u32, Peer>,
    pending_dials: &HashMap<u32, SocketAddr>,
    queues: &mut PeerQueues,
    known_addrs: &mut HashSet<SocketAddr>,
    holepunch: &mut HolepunchState,
    budget: &mut TokenBucket,
    now: Instant,
    blocklist: &RwLock<BlockList>,
) {
    let Some(from_hp_id) = from.hp_id else {
        return;
    };
    match hp.msg_type {
        holepunch_type::CONNECT => {
            let target = canonical_addr(hp.addr);
            let solicited = holepunch.take_answer(&target, from.pid, now);
            if !solicited && budget.take(1, now) == 0 {
                return;
            }
            if !peer_supplied_dialable(from.addr.ip(), target)
                || blocklist.read().contains(target.ip())
            {
                return;
            }
            if !solicited && !holepunch.admit_unsolicited(now) {
                return;
            }
            let active_addrs = peers
                .values()
                .flat_map(|peer| [Some(peer.addr), peer.listen_addr])
                .flatten()
                .chain(pending_dials.values().copied())
                .collect::<HashSet<_>>();
            if promote_holepunch_candidate(target, &active_addrs, queues, known_addrs) {
                holepunch.note_target(target, now);
            }
        }
        holepunch_type::RENDEZVOUS => {
            enum Relay {
                Connect(mpsc::Sender<PeerCommand>, u8, SocketAddr),
                Err(u32),
            }
            let action = if hp.addr == from.addr
                || holepunch.is_own_endpoint(hp.addr, from.their_view_of_us, &from.elected)
            {
                Relay::Err(holepunch_err::NO_SELF)
            } else if !crate::magnet::is_dialable_peer_addr(hp.addr) {
                Relay::Err(holepunch_err::NO_SUCH_PEER)
            } else {
                match peers.iter().find(|(_, p)| p.has_addr(hp.addr)) {
                    Some((&target_pid, _)) if target_pid == from.pid => {
                        Relay::Err(holepunch_err::NO_SELF)
                    }
                    Some((_, t)) => match t.their_ut_holepunch_id {
                        Some(thp) => Relay::Connect(t.cmd_tx.clone(), thp, holepunch_endpoint(t)),
                        None => Relay::Err(holepunch_err::NO_SUPPORT),
                    },
                    None => Relay::Err(holepunch_err::NOT_CONNECTED),
                }
            };
            match action {
                Relay::Connect(target_cmd, target_hp, target_endpoint) => {
                    let _ = target_cmd.try_send(PeerCommand::Send(Message::Extended {
                        ext_id: target_hp,
                        payload: build_holepunch(holepunch_type::CONNECT, from.addr, 0),
                    }));
                    let _ = from.cmd.try_send(PeerCommand::Send(Message::Extended {
                        ext_id: from_hp_id,
                        payload: build_holepunch(holepunch_type::CONNECT, target_endpoint, 0),
                    }));
                }
                Relay::Err(code) => {
                    let _ = from.cmd.try_send(PeerCommand::Send(Message::Extended {
                        ext_id: from_hp_id,
                        payload: build_holepunch(holepunch_type::ERROR, hp.addr, code),
                    }));
                }
            }
        }
        holepunch_type::ERROR => {
            tracing::debug!(
                target: "diag",
                "holepunch ERROR from {} target={} code={}",
                from.addr, hp.addr, hp.err_code
            );
        }
        _ => {}
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn dispatch_holepunch(
    pid: u32,
    payload: &[u8],
    peers: &HashMap<u32, Peer>,
    pending_dials: &HashMap<u32, SocketAddr>,
    queues: &mut PeerQueues,
    known_addrs: &mut HashSet<SocketAddr>,
    holepunch: &mut HolepunchState,
    ip_budgets: &mut IpBudgets,
    now: Instant,
    blocklist: &RwLock<BlockList>,
) {
    if !holepunch.enabled {
        return;
    }
    let Some(peer) = peers.get(&pid) else {
        return;
    };
    let Some(hp) = parse_holepunch(payload) else {
        return;
    };
    let sender = HolepunchSender {
        pid,
        addr: holepunch_endpoint(peer),
        hp_id: peer.their_ut_holepunch_id,
        their_view_of_us: peer.their_yourip,
        elected: ExternalIp::shared().addresses(),
        cmd: &peer.cmd_tx,
    };
    let budget = &mut ip_budgets.entry(peer.addr.ip(), now).connect;
    handle_holepunch(
        hp,
        &sender,
        peers,
        pending_dials,
        queues,
        known_addrs,
        holepunch,
        budget,
        now,
        blocklist,
    );
}

pub(super) fn holepunch_endpoint(peer: &Peer) -> SocketAddr {
    if peer.link.utp {
        peer.addr
    } else {
        peer.listen_addr.unwrap_or(peer.addr)
    }
}

pub(super) fn promote_holepunch_candidate(
    addr: SocketAddr,
    active_addrs: &HashSet<SocketAddr>,
    queues: &mut PeerQueues,
    known_addrs: &mut HashSet<SocketAddr>,
) -> bool {
    normalize_peer_queues(queues, active_addrs, known_addrs);
    if !crate::magnet::is_dialable_peer_addr(addr) || active_addrs.contains(&addr) {
        return false;
    }

    queues.remove(addr);

    let queued = queues.len();
    if queued >= MAX_PEER_BACKLOG && queues.evict_last().is_none() {
        return false;
    }

    queues.priority.push_front(addr);
    normalize_peer_queues(queues, active_addrs, known_addrs);
    true
}

pub(super) fn try_initiate_holepunch(
    target: SocketAddr,
    pex_source: &HashMap<SocketAddr, u32>,
    holepunch: &mut HolepunchState,
    peers: &HashMap<u32, Peer>,
    now: Instant,
) {
    if !holepunch.enabled || !holepunch.can_initiate(&target, now) {
        return;
    }
    let Some(&relay_pid) = pex_source.get(&target) else {
        return;
    };
    let Some(relay) = peers.get(&relay_pid) else {
        return;
    };
    let Some(relay_hp) = relay.their_ut_holepunch_id else {
        return;
    };
    if relay
        .cmd_tx
        .try_send(PeerCommand::Send(Message::Extended {
            ext_id: relay_hp,
            payload: build_holepunch(holepunch_type::RENDEZVOUS, target, 0),
        }))
        .is_ok()
    {
        holepunch.note_initiated(target, relay_pid, now);
        tracing::debug!(
            target: "diag",
            "holepunch RENDEZVOUS initiate target={target} via relay pid={relay_pid}"
        );
    }
}
