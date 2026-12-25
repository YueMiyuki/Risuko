use super::*;

pub(super) const MAX_MSE_FIRST_ADDRS: usize = 4096;
pub(super) const MAX_TRACKER_AUTHORIZED: usize = 4096;

pub(super) fn dial_policy(
    policy: crate::peer::EncryptionPolicy,
    mse_capable: bool,
) -> crate::peer::EncryptionPolicy {
    use crate::peer::EncryptionPolicy;
    if mse_capable && policy == EncryptionPolicy::Prefer {
        EncryptionPolicy::PreferEncrypted
    } else {
        policy
    }
}

pub(super) fn authorize_tracker_peer(
    authorized: &mut HashSet<SocketAddr>,
    known_addrs: &HashSet<SocketAddr>,
    addr: SocketAddr,
) {
    if authorized.len() >= MAX_TRACKER_AUTHORIZED && !authorized.contains(&addr) {
        authorized.retain(|kept| known_addrs.contains(kept));
        if authorized.len() >= MAX_TRACKER_AUTHORIZED {
            authorized.clear();
        }
    }
    authorized.insert(addr);
}

pub(super) fn peer_source_allowed(
    private_torrent: bool,
    source: PeerSource,
    addr: SocketAddr,
    tracker_authorized: &HashSet<SocketAddr>,
) -> bool {
    !private_torrent || source == PeerSource::Tracker || tracker_authorized.contains(&addr)
}

pub(super) fn advertised_listen_addr(
    private_torrent: bool,
    ip: std::net::IpAddr,
    port: u16,
    tracker_authorized: &HashSet<SocketAddr>,
) -> Option<SocketAddr> {
    let addr = SocketAddr::new(ip, port);
    (port != 0 && (!private_torrent || tracker_authorized.contains(&addr))).then_some(addr)
}

#[derive(Default)]
pub(super) struct PeerQueues {
    pub(super) priority: VecDeque<SocketAddr>,
    pub(super) backlog: VecDeque<SocketAddr>,
    pub(super) dial_retries: VecDeque<(SocketAddr, Instant)>,
    pub(super) useful_redials: VecDeque<(SocketAddr, Instant)>,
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
}

#[allow(clippy::too_many_arguments)]
async fn run_outbound_peer(
    torrent_id: usize,
    pid: u32,
    addr: SocketAddr,
    registry_scope: Arc<()>,
    info_hash: Id20,
    our_peer_id: Id20,
    event_tx: mpsc::Sender<(u32, PeerEvent)>,
    encryption: crate::peer::EncryptionPolicy,
    advertise_v2: bool,
    advertise_dht: bool,
    ext_handshake_builder: Option<crate::peer::ExtHandshakeBuilder>,
    utp: Option<Arc<UtpSocket>>,
    prefer_utp: bool,
    known_useful: bool,
    proxy: Option<risuko_http::ProxyConnector>,
    recv_throttle: Throttle,
) {
    let route = Route::of(proxy.as_ref());
    let spawn = SpawnPeer {
        addr,
        info_hash,
        our_peer_id,
        connect_timeout: if known_useful {
            USEFUL_PEER_CONNECT_TIMEOUT
        } else {
            OUTBOUND_CONNECT_TIMEOUT
        },
        read_timeout: Duration::from_secs(120),
        encryption,
        advertise_v2,
        advertise_dht,
        ext_handshake_builder,
        proxy,
        deferred: true,
    };
    if known_useful {
        tracing::debug!("redialing useful peer {addr} TCP-first with µTP fallback");
    }
    let connect_result = if prefer_utp {
        connect_prefer_utp(spawn, utp).await
    } else {
        connect_with_utp_fallback(spawn, utp).await
    };
    match connect_result {
        Ok((mut handle, mut rx)) => {
            handle.gate.set(recv_throttle);
            peer_registry::put_with_lane(
                torrent_id,
                pid,
                &registry_scope,
                peer_registry::PeerLane {
                    tx: handle.tx.clone(),
                    piece_tx: Some(handle.piece_tx.clone()),
                    addr: handle.addr,
                    io_abort: Some(handle.io_abort.clone()),
                    route,
                },
            );
            let handshook = rx.recv().await;
            let Some(bind) = handle.bind.take() else {
                return;
            };
            let delivered = match handshook {
                Some(ev) => event_tx.send((pid, ev)).await.is_ok(),
                None => false,
            };
            if !delivered || bind.send(PeerEventSink::new(pid, event_tx)).is_err() {
                peer_registry::remove(torrent_id, pid, &registry_scope);
            }
        }
        Err(e) => {
            let reason = if crate::conn_budget::is_fd_exhaustion(&e) {
                crate::conn_budget::FD_EXHAUSTED_REASON.to_string()
            } else {
                format!("connect: {e}")
            };
            let _ = event_tx
                .send((pid, PeerEvent::Disconnected { reason }))
                .await;
        }
    }
}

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

#[allow(clippy::too_many_arguments)]
pub(super) async fn adopt_inbound_peer(
    pid: u32,
    addr: SocketAddr,
    cmd_tx: mpsc::Sender<PeerCommand>,
    piece_tx: Option<mpsc::Sender<Message>>,
    bind: oneshot::Sender<PeerEventSink>,
    event_tx: mpsc::Sender<(u32, PeerEvent)>,
    peers: &mut HashMap<u32, Peer>,
    lengths: &Lengths,
    piece_tracker: &mut PieceTracker,
    pipeline_floor: usize,
    pipeline_cap: usize,
    reserved: [u8; 8],
    peer_id: Option<Id20>,
    io_abort: AbortHandle,
    info_hash: Id20,
    link: PeerLink,
    dht_port: Option<u16>,
    route: Route,
) {
    if bind.send(PeerEventSink::new(pid, event_tx)).is_err() {
        io_abort.abort();
        return;
    }
    let supports_fast = fast_bit(&reserved);
    let mut peer = Peer::connected(
        addr,
        cmd_tx.clone(),
        lengths.piece_bitfield_bytes(),
        pipeline_floor,
        pipeline_cap,
        false,
        supports_fast,
        peer_id,
    );
    peer.io_abort = Some(io_abort);
    peer.piece_tx = piece_tx;
    peer.link = link;
    peer.route = route;
    peers.insert(pid, peer);
    greet_peer(
        peers,
        pid,
        piece_tracker,
        lengths,
        &info_hash,
        &reserved,
        dht_port,
    );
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

pub(super) fn normalize_peer_queues(
    queues: &mut PeerQueues,
    active_addrs: &HashSet<SocketAddr>,
    known_addrs: &mut HashSet<SocketAddr>,
) {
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

    known_addrs.clear();
    known_addrs.extend(seen);
}

pub(super) fn refresh_peer_queue_state(
    queues: &mut PeerQueues,
    peers: &HashMap<u32, Peer>,
    pending_dials: &HashMap<u32, SocketAddr>,
    known_addrs: &mut HashSet<SocketAddr>,
) {
    let active_addrs = peers
        .values()
        .flat_map(|peer| [Some(peer.addr), peer.listen_addr])
        .flatten()
        .chain(pending_dials.values().copied())
        .collect::<HashSet<_>>();
    normalize_peer_queues(queues, &active_addrs, known_addrs);
}

pub(super) fn enqueue_peer_candidate(
    addr: SocketAddr,
    priority: bool,
    queues: &mut PeerQueues,
    known_addrs: &mut HashSet<SocketAddr>,
    blocklist: &RwLock<BlockList>,
) -> bool {
    if blocklist.read().contains(addr.ip()) {
        return false;
    }
    if !crate::magnet::is_dialable_peer_addr(addr) || known_addrs.contains(&addr) {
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
        known_addrs.remove(&evicted);
    }

    if priority {
        queues.priority.push_back(addr);
    } else {
        queues.backlog.push_back(addr);
    }
    known_addrs.insert(addr);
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
    let insert = |queue: &mut VecDeque<(SocketAddr, Instant)>, delay: Duration| {
        if queue.len() < MAX_DIAL_RETRIES {
            let due = Instant::now() + delay;
            let at = queue.partition_point(|(_, queued)| *queued <= due);
            queue.insert(at, (addr, due));
        }
    };
    if useful {
        insert(
            &mut queues.useful_redials,
            USEFUL_PEER_REDIAL_DELAY * backoff,
        );
    } else {
        insert(&mut queues.dial_retries, DIAL_RETRY_DELAY * backoff);
    }
}

pub(super) fn dial_slot_available(
    live_peers: usize,
    pending_dials: usize,
    max_peers: usize,
    pending_limit: usize,
    session_has_room: bool,
) -> bool {
    session_has_room
        && live_peers.saturating_add(pending_dials) < max_peers
        && pending_dials < pending_limit
}

pub(super) fn cold_dial_cap(live_peers: usize, has_useful: bool, holepunch: bool) -> usize {
    let reserve = if live_peers >= 8 {
        0
    } else if has_useful {
        PRIORITY_DIAL_RESERVE
    } else if holepunch && live_peers > 0 {
        HOLEPUNCH_DIAL_RESERVE
    } else {
        0
    };
    MAX_PENDING_DIALS.saturating_sub(reserve)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn drain_peer_backlog(
    queues: &mut PeerQueues,
    pending_dials: &mut HashMap<u32, SocketAddr>,
    known_addrs: &mut HashSet<SocketAddr>,
    useful_peers: &HashMap<SocketAddr, usize>,
    holepunch: &HolepunchState,
    mse_first: &HashSet<SocketAddr>,
    next_pid: &mut u32,
    live_peers: usize,
    ctx: &TorrentCtx<'_>,
    peer_event_tx: &mpsc::Sender<(u32, PeerEvent)>,
    encryption: crate::peer::EncryptionPolicy,
    advertise_v2: bool,
    advertise_dht: bool,
    ext_handshake_builder: &crate::peer::ExtHandshakeBuilder,
    utp: &Option<Arc<UtpSocket>>,
    proxy: &Option<risuko_http::ProxyConnector>,
    recv_throttle: &Throttle,
    outbound_tasks: &mut tokio::task::JoinSet<()>,
    outbound_aborts: &mut HashMap<u32, AbortHandle>,
    conn_lease: &mut crate::conn_budget::BudgetLease,
) {
    let TorrentCtx {
        torrent_id,
        info_hash,
        our_peer_id,
        registry_scope,
        max_peers,
        blocklist,
        ..
    } = *ctx;
    let now = Instant::now();
    while queues
        .useful_redials
        .front()
        .is_some_and(|(_, due)| *due <= now)
    {
        let Some((addr, _)) = queues.useful_redials.pop_front() else {
            break;
        };
        if known_addrs.contains(&addr) {
            queues.priority.push_front(addr);
        }
    }

    while queues
        .dial_retries
        .front()
        .is_some_and(|(_, due)| *due <= now)
    {
        let Some((addr, _)) = queues.dial_retries.pop_front() else {
            break;
        };
        if known_addrs.contains(&addr) {
            queues.backlog.push_back(addr);
        }
    }

    let spawn_one = |addr: SocketAddr,
                     pending_dials: &mut HashMap<u32, SocketAddr>,
                     next_pid: &mut u32,
                     outbound_tasks: &mut tokio::task::JoinSet<()>,
                     outbound_aborts: &mut HashMap<u32, AbortHandle>| {
        let pid = *next_pid;
        *next_pid += 1;
        pending_dials.insert(pid, addr);
        let known_useful = useful_peers.contains_key(&addr);
        let prefer_utp = holepunch.is_target(&addr, now);
        let abort = outbound_tasks.spawn(run_outbound_peer(
            torrent_id,
            pid,
            addr,
            registry_scope.clone(),
            info_hash,
            our_peer_id,
            peer_event_tx.clone(),
            dial_policy(encryption, mse_first.contains(&addr)),
            advertise_v2,
            advertise_dht,
            Some(ext_handshake_builder.clone()),
            utp.clone(),
            prefer_utp,
            known_useful,
            proxy.clone(),
            recv_throttle.clone(),
        ));
        outbound_aborts.insert(pid, abort);
    };

    while dial_slot_available(
        live_peers,
        pending_dials.len(),
        max_peers,
        MAX_PENDING_DIALS,
        !conn_lease.is_full(),
    ) {
        let Some(addr) = queues.priority.pop_front() else {
            break;
        };
        if !known_addrs.contains(&addr) {
            continue;
        }
        if blocklist.read().contains(addr.ip()) {
            known_addrs.remove(&addr);
            continue;
        }
        if !conn_lease.try_reserve() {
            queues.priority.push_front(addr);
            break;
        }
        spawn_one(
            addr,
            pending_dials,
            next_pid,
            outbound_tasks,
            outbound_aborts,
        );
    }

    let cold_cap = cold_dial_cap(live_peers, !useful_peers.is_empty(), holepunch.enabled);
    while dial_slot_available(
        live_peers,
        pending_dials.len(),
        max_peers,
        cold_cap,
        !conn_lease.is_full(),
    ) {
        let Some(addr) = queues.backlog.pop_front() else {
            break;
        };
        if !known_addrs.contains(&addr) {
            continue;
        }
        if blocklist.read().contains(addr.ip()) {
            known_addrs.remove(&addr);
            continue;
        }
        if !conn_lease.try_reserve() {
            queues.backlog.push_front(addr);
            break;
        }
        spawn_one(
            addr,
            pending_dials,
            next_pid,
            outbound_tasks,
            outbound_aborts,
        );
    }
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

pub(super) fn reject_handshook_peer(
    pid: u32,
    cmd_tx: &mpsc::Sender<PeerCommand>,
    io_abort: Option<AbortHandle>,
    outbound_aborts: &mut HashMap<u32, AbortHandle>,
    torrent_id: usize,
    registry_scope: &Arc<()>,
) {
    abort_peer_io(io_abort.as_ref(), cmd_tx);
    cancel_peer_io(pid, None, outbound_aborts, torrent_id, registry_scope);
}

#[allow(clippy::too_many_arguments)]
pub(super) fn pause_teardown_live_peers(
    peers: &mut HashMap<u32, Peer>,
    useful_peers: &mut HashMap<SocketAddr, usize>,
    piece_tracker: &mut PieceTracker,
    chunk_tracker: &mut ChunkTracker,
    piece_assemblies: &mut HashMap<u32, PieceAssembly>,
    lengths: &Lengths,
    pipeline_floor: usize,
    pipeline_cap: usize,
) -> Vec<SocketAddr> {
    let mut paused_candidates = Vec::with_capacity(peers.len());
    for (pid, p) in peers.drain() {
        if let Some(dial_addr) = p.listen_addr {
            if p.downloaded_total > 0 {
                useful_peers.insert(
                    dial_addr,
                    p.max_outstanding.clamp(pipeline_floor, pipeline_cap),
                );
            }
            paused_candidates.push(dial_addr);
        }
        abort_peer_io(p.io_abort.as_ref(), &p.cmd_tx);
        release_peer_scheduler_state(
            pid,
            &p.bitfield,
            piece_tracker,
            chunk_tracker,
            piece_assemblies,
            lengths,
        );
    }
    paused_candidates
}

pub(super) fn cancel_peer_io(
    pid: u32,
    cmd_tx: Option<&mpsc::Sender<PeerCommand>>,
    outbound_aborts: &mut HashMap<u32, AbortHandle>,
    torrent_id: usize,
    registry_scope: &Arc<()>,
) {
    if let Some(handle) = outbound_aborts.remove(&pid) {
        handle.abort();
    }
    if let Some((registry_tx, _, io_abort)) = peer_registry::take(torrent_id, pid, registry_scope) {
        if let Some(handle) = io_abort {
            handle.abort();
        }
        let _ = registry_tx.try_send(PeerCommand::Disconnect);
    }
    if let Some(tx) = cmd_tx {
        let _ = tx.try_send(PeerCommand::Disconnect);
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_blocklist_to_torrent(
    blocklist: &RwLock<BlockList>,
    peers: &mut HashMap<u32, Peer>,
    pending_dials: &mut HashMap<u32, SocketAddr>,
    outbound_aborts: &mut HashMap<u32, AbortHandle>,
    known_addrs: &mut HashSet<SocketAddr>,
    queues: &mut PeerQueues,
    useful_peers: &mut HashMap<SocketAddr, usize>,
    pex_source: &mut HashMap<SocketAddr, u32>,
    holepunch: &mut HolepunchState,
    piece_tracker: &mut PieceTracker,
    chunk_tracker: &mut ChunkTracker,
    piece_assemblies: &mut HashMap<u32, PieceAssembly>,
    lengths: &Lengths,
    torrent_id: usize,
    registry_scope: &Arc<()>,
) -> (u32, u32) {
    let blocked = blocklist.read();
    if blocked.is_empty() {
        return (0, 0);
    }
    let is_blocked = |addr: SocketAddr| blocked.contains(addr.ip());

    let mut disconnected = 0u32;
    let to_kick: Vec<u32> = peers
        .iter()
        .filter(|(_, p)| is_blocked(p.addr))
        .map(|(&pid, _)| pid)
        .collect();
    for pid in to_kick {
        if let Some(p) = peers.remove(&pid) {
            if let Some(handle) = &p.io_abort {
                handle.abort();
            }
            cancel_peer_io(
                pid,
                Some(&p.cmd_tx),
                outbound_aborts,
                torrent_id,
                registry_scope,
            );
            known_addrs.remove(&p.addr);
            useful_peers.remove(&p.addr);
            pex_source.retain(|addr, relay| *relay != pid && !is_blocked(*addr));
            holepunch.drop_relay(pid);
            holepunch.forget(&p.addr);
            release_peer_scheduler_state(
                pid,
                &p.bitfield,
                piece_tracker,
                chunk_tracker,
                piece_assemblies,
                lengths,
            );
            disconnected += 1;
        }
    }

    let mut removed = 0u32;
    let mut purge_queue = |queue: &mut VecDeque<SocketAddr>| {
        let before = queue.len();
        queue.retain(|addr| {
            if is_blocked(*addr) {
                known_addrs.remove(addr);
                false
            } else {
                true
            }
        });
        removed += (before - queue.len()) as u32;
    };
    purge_queue(&mut queues.priority);
    purge_queue(&mut queues.backlog);

    let mut purge_timed = |queue: &mut VecDeque<(SocketAddr, Instant)>| {
        let before = queue.len();
        queue.retain(|(addr, _)| {
            if is_blocked(*addr) {
                known_addrs.remove(addr);
                false
            } else {
                true
            }
        });
        removed += (before - queue.len()) as u32;
    };
    purge_timed(&mut queues.dial_retries);
    purge_timed(&mut queues.useful_redials);

    pending_dials.retain(|pid, addr| {
        if is_blocked(*addr) {
            known_addrs.remove(addr);
            cancel_peer_io(*pid, None, outbound_aborts, torrent_id, registry_scope);
            removed += 1;
            false
        } else {
            true
        }
    });

    useful_peers.retain(|addr, _| !is_blocked(*addr));
    pex_source.retain(|addr, _| !is_blocked(*addr));
    holepunch.retain(|addr| !is_blocked(*addr));
    known_addrs.retain(|addr| !is_blocked(*addr));
    drop(blocked);
    (disconnected, removed)
}

pub(super) fn release_peer_scheduler_state(
    pid: u32,
    bitfield: &[u8],
    piece_tracker: &mut PieceTracker,
    chunk_tracker: &mut ChunkTracker,
    piece_assemblies: &mut HashMap<u32, PieceAssembly>,
    lengths: &Lengths,
) {
    piece_tracker.remove_peer_bitfield(bitfield);
    let freed = chunk_tracker.release_peer(pid);
    for piece_idx in freed {
        if let Ok(vpi) = lengths.validate_piece(piece_idx) {
            piece_tracker.clear_in_flight(vpi);
        }
        let should_drop = piece_assemblies.get(&piece_idx).is_none_or(|a| {
            a.sources
                .iter()
                .flatten()
                .all(|source| *source == ChunkSource::Padding)
        });
        if should_drop {
            piece_assemblies.remove(&piece_idx);
        }
    }
}
