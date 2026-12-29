use super::*;

pub(super) enum DuplicateAction {
    Keep,
    RejectNew,
    ReplaceOld(Vec<u32>),
}

pub(super) fn resolve_duplicate(
    peers: &HashMap<u32, Peer>,
    ip: IpAddr,
    peer_id: Option<Id20>,
    our_peer_id: Id20,
    new_outbound: bool,
) -> DuplicateAction {
    let Some(id) = peer_id.filter(|id| *id != our_peer_id) else {
        return DuplicateAction::Keep;
    };
    let existing: Vec<u32> = peers
        .iter()
        .filter(|(_, p)| p.peer_id == Some(id) && p.addr.ip() == ip)
        .map(|(&pid, _)| pid)
        .collect();
    if existing.is_empty() {
        return DuplicateAction::Keep;
    }
    let prefer_outbound = our_peer_id.0 < id.0;
    if new_outbound == prefer_outbound
        && existing
            .iter()
            .all(|pid| peers[pid].outbound != new_outbound)
    {
        DuplicateAction::ReplaceOld(existing)
    } else {
        DuplicateAction::RejectNew
    }
}

pub(super) fn ban_peers(ban: &[IpAddr], blocklist: &RwLock<BlockList>, peers: &HashMap<u32, Peer>) {
    {
        let mut list = blocklist.write();
        for ip in ban {
            list.ban(*ip);
        }
    }
    for peer in peers.values() {
        if ban.contains(&peer.addr.ip()) {
            abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
        }
    }
}

pub(super) fn inbound_addr_taken(addr: SocketAddr, peers: &HashMap<u32, Peer>) -> bool {
    peers.values().any(|p| p.has_addr(addr))
}

#[derive(Clone, Copy)]
pub(super) struct RecycleScope<'a> {
    pub(super) complete: bool,
    pub(super) now: Instant,
    pub(super) total_pieces: usize,
    pub(super) ranker: &'a PeerRanker,
}

pub(super) fn redundant_peers(
    peers: &HashMap<u32, Peer>,
    scope: RecycleScope,
    limit: usize,
) -> Vec<u32> {
    let RecycleScope {
        complete,
        now,
        total_pieces,
        ranker,
    } = scope;
    let mut found: Vec<(Instant, u32, SocketAddr)> = peers
        .iter()
        .filter(|(_, p)| {
            if !p.outstanding.is_empty() || p.peer_interested {
                return false;
            }
            if complete {
                return p.upload_only || peer_bitfield_is_full(&p.bitfield, total_pieces);
            }
            now.duration_since(p.connected_at) >= PEER_USELESS_AFTER
                && p.downloaded_total == 0
                && (p.peer_choking || !p.am_interested)
        })
        .map(|(&pid, p)| (p.connected_at, pid, p.listen_addr.unwrap_or(p.addr)))
        .collect();
    found.sort_unstable_by_key(|&(connected_at, pid, _)| (connected_at, pid));
    let ranks: Option<Vec<u32>> = found
        .iter()
        .map(|&(_, _, addr)| ranker.priority(addr))
        .collect();
    let Some(ranks) = ranks else {
        return found
            .into_iter()
            .take(limit)
            .map(|(_, pid, _)| pid)
            .collect();
    };
    let mut keyed: Vec<_> = found
        .into_iter()
        .zip(ranks)
        .map(|((connected_at, pid, _), rank)| {
            let age = now.saturating_duration_since(connected_at);
            let window = age.as_secs() / EVICTION_TIE_WINDOW.as_secs();
            (Reverse(window), rank, connected_at, pid)
        })
        .collect();
    keyed.sort_unstable();
    keyed
        .into_iter()
        .take(limit)
        .map(|(_, _, _, pid)| pid)
        .collect()
}

pub(super) fn inbound_eviction_victim(
    peers: &HashMap<u32, Peer>,
    queued: &[u32],
    scope: RecycleScope,
) -> Option<u32> {
    if !scope.complete {
        return None;
    }
    redundant_peers(peers, scope, queued.len() + 1)
        .into_iter()
        .find(|pid| !queued.contains(pid))
}

pub(super) struct InboundRoom {
    pub(super) crowded: bool,
    pub(super) victim: Option<u32>,
}

pub(super) fn inbound_room(
    peers: &HashMap<u32, Peer>,
    evictions: &mut Vec<u32>,
    max_peers: usize,
    paused: bool,
    scope: RecycleScope,
) -> InboundRoom {
    evictions.retain(|pid| peers.contains_key(pid));
    let crowded = peers.len().saturating_sub(evictions.len()) >= max_peers;
    let victim = if crowded && !paused {
        inbound_eviction_victim(peers, evictions, scope)
    } else {
        None
    };
    InboundRoom { crowded, victim }
}

pub(super) fn abort_peer_io(io_abort: Option<&AbortHandle>, cmd_tx: &mpsc::Sender<PeerCommand>) {
    if let Some(handle) = io_abort {
        handle.abort();
    }
    let _ = cmd_tx.try_send(PeerCommand::Disconnect);
}

pub(super) struct Swarm {
    pub(super) peers: HashMap<u32, Peer>,
    pub(super) pex_source: HashMap<SocketAddr, u32>,
    pub(super) holepunch: HolepunchState,
    pub(super) ip_budgets: IpBudgets,
    pub(super) inbound_evictions: Vec<u32>,
}

impl Swarm {
    pub(super) fn new(holepunch: HolepunchState) -> Self {
        Self {
            peers: HashMap::new(),
            pex_source: HashMap::new(),
            holepunch,
            ip_budgets: IpBudgets::default(),
            inbound_evictions: Vec::new(),
        }
    }

    // Everything a gone peer held is given back here
    pub(super) fn remove(&mut self, pid: u32, pieces: &mut Pieces) -> Option<Peer> {
        let peer = self.peers.remove(&pid)?;
        self.pex_source.retain(|_, relay| *relay != pid);
        self.holepunch.drop_relay(pid);
        pieces.release_peer(pid, &peer.bitfield);
        Some(peer)
    }

    pub(super) fn active_addrs(&self, dialing: &HashMap<u32, SocketAddr>) -> HashSet<SocketAddr> {
        self.peers
            .values()
            .flat_map(|peer| [Some(peer.addr), peer.listen_addr])
            .flatten()
            .chain(dialing.values().copied())
            .collect()
    }
}

pub(super) fn refresh_peer_queue_state(swarm: &Swarm, dial: &mut Dialer) {
    let active = swarm.active_addrs(&dial.pending);
    normalize_peer_queues(&mut dial.queues, &active);
}

pub(super) fn apply_blocklist_to_torrent(
    blocklist: &RwLock<BlockList>,
    swarm: &mut Swarm,
    dial: &mut Dialer,
    pieces: &mut Pieces,
) -> (u32, u32) {
    let blocked = blocklist.read();
    if blocked.is_empty() {
        return (0, 0);
    }
    let is_blocked = |addr: SocketAddr| blocked.contains(addr.ip());

    let kicked: Vec<u32> = swarm
        .peers
        .iter()
        .filter(|(_, p)| is_blocked(p.addr))
        .map(|(&pid, _)| pid)
        .collect();
    let mut disconnected = 0u32;
    for pid in kicked {
        if let Some(peer) = swarm.remove(pid, pieces) {
            abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
            dial.cancel(pid);
            dial.queues.known.remove(&peer.addr);
            swarm.holepunch.forget(&peer.addr);
            disconnected += 1;
        }
    }

    let mut removed = dial.queues.purge(is_blocked) as u32;
    let pending: Vec<(u32, SocketAddr)> = dial
        .pending
        .iter()
        .filter(|(_, addr)| is_blocked(**addr))
        .map(|(&pid, &addr)| (pid, addr))
        .collect();
    for (pid, addr) in pending {
        dial.pending.remove(&pid);
        dial.queues.known.remove(&addr);
        dial.cancel(pid);
        removed += 1;
    }

    dial.useful.retain(|addr, _| !is_blocked(*addr));
    swarm.pex_source.retain(|addr, _| !is_blocked(*addr));
    swarm.holepunch.retain(|addr| !is_blocked(*addr));
    (disconnected, removed)
}

// Returns where the peers that were connected can be reached again
pub(super) fn pause_teardown_live_peers(
    swarm: &mut Swarm,
    dial: &mut Dialer,
    pieces: &mut Pieces,
    (pipeline_floor, pipeline_cap): (usize, usize),
) -> Vec<SocketAddr> {
    let pids: Vec<u32> = swarm.peers.keys().copied().collect();
    let mut candidates = Vec::with_capacity(pids.len());
    for pid in pids {
        let Some(peer) = swarm.remove(pid, pieces) else {
            continue;
        };
        if let Some(dial_addr) = peer.listen_addr {
            if peer.downloaded_total > 0 {
                remember_useful_peer(
                    &mut dial.useful,
                    dial_addr,
                    peer.max_outstanding.clamp(pipeline_floor, pipeline_cap),
                );
            }
            candidates.push(dial_addr);
        }
        abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
    }
    candidates
}

impl Actor {
    pub(super) fn abort_peers(&self, pids: &[u32]) -> usize {
        pids.iter()
            .filter_map(|pid| self.swarm.peers.get(pid))
            .map(|peer| abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx))
            .count()
    }

    pub(super) fn add_peer(&mut self, pid: u32, peer: Peer, reserved: [u8; 8]) {
        let dht_port = dht_port_for(self.disco.dht.as_ref(), self.cfg.private, peer.addr);
        self.swarm.peers.insert(pid, peer);
        greet_peer(
            &mut self.swarm.peers,
            pid,
            &self.pieces.tracker,
            &self.pieces.lengths,
            &self.cfg.info_hash,
            &reserved,
            dht_port,
        );
    }

    pub(super) fn on_inbound(&mut self, inbound: InboundPeer) {
        let InboundPeer {
            addr,
            cmd_tx,
            piece_tx,
            bind,
            reserved,
            peer_id,
            io_abort,
            encrypted,
            utp,
        } = inbound;
        let duplicate = resolve_duplicate(
            &self.swarm.peers,
            addr.ip(),
            Some(peer_id),
            self.cfg.our_peer_id,
            false,
        );
        let rejected = self.cfg.blocklist.read().contains(addr.ip())
            || matches!(duplicate, DuplicateAction::RejectNew);
        let admitted = (!rejected
            && !self.run.paused
            && !inbound_addr_taken(addr, &self.swarm.peers)
            && crate::magnet::is_dialable_peer_addr(addr))
        .then(|| self.room_for_inbound())
        .filter(|room| !room.crowded || room.victim.is_some())
        .filter(|_| self.dial.lease.try_reserve());
        let Some(InboundRoom { victim, .. }) = admitted else {
            // A uTP peer that was turned away can be dialed back later
            if !rejected
                && utp
                && (!self.cfg.private || self.dial.tracker_authorized.contains(&addr))
            {
                let useful = self.dial.useful.contains_key(&addr);
                enqueue_peer_candidate(addr, useful, &mut self.dial.queues, &self.cfg.blocklist);
            }
            io_abort.abort();
            let _ = cmd_tx.try_send(PeerCommand::Disconnect);
            return;
        };
        self.swarm.inbound_evictions.extend(victim);
        self.dial.queues.known.insert(addr);
        if let DuplicateAction::ReplaceOld(old) = duplicate {
            self.abort_peers(&old);
        }
        let pid = self.dial.next_pid();
        if bind
            .send(PeerEventSink::new(pid, self.dial.events()))
            .is_err()
        {
            io_abort.abort();
        } else {
            let mut peer = Peer::connected(
                addr,
                cmd_tx,
                piece_tx,
                self.pieces.lengths.piece_bitfield_bytes(),
                self.cfg.pipeline_floor,
                self.cfg.pipeline_cap,
                false,
                reserved_bits::has(&reserved, reserved_bits::FAST),
                Some(peer_id),
            );
            peer.io_abort = Some(io_abort);
            peer.link = PeerLink { encrypted, utp };
            peer.route = self.disco.route();
            self.add_peer(pid, peer, reserved);
        }
        self.dial.queues.remove(addr);
    }

    fn room_for_inbound(&mut self) -> InboundRoom {
        let ranker = self.disco.ranker();
        let scope = RecycleScope {
            complete: self.pieces.tracker.is_complete(),
            now: Instant::now(),
            total_pieces: self.pieces.lengths.total_pieces() as usize,
            ranker: &ranker,
        };
        inbound_room(
            &self.swarm.peers,
            &mut self.swarm.inbound_evictions,
            self.cfg.max_peers,
            self.run.paused,
            scope,
        )
    }
}
