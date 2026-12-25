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

pub(super) struct PeerLane {
    pub(super) tx: mpsc::Sender<PeerCommand>,
    pub(super) piece_tx: mpsc::Sender<Message>,
    pub(super) addr: SocketAddr,
    pub(super) io_abort: Option<AbortHandle>,
    pub(super) route: Route,
}

// A connection that nobody adopted ends with its lane
impl Drop for PeerLane {
    fn drop(&mut self) {
        if self.io_abort.is_some() {
            abort_peer_io(self.io_abort.as_ref(), &self.tx);
        }
    }
}

#[derive(Clone)]
pub(super) struct DialSetup {
    pub(super) info_hash: Id20,
    pub(super) our_peer_id: Id20,
    pub(super) encryption: crate::peer::EncryptionPolicy,
    pub(super) advertise_v2: bool,
    pub(super) advertise_dht: bool,
    pub(super) ext_handshake_builder: crate::peer::ExtHandshakeBuilder,
    pub(super) utp: Option<Arc<UtpSocket>>,
    pub(super) recv_throttle: Throttle,
    pub(super) events: mpsc::Sender<(u32, PeerEvent)>,
}

pub(super) struct Dialer {
    setup: DialSetup,
    pub(super) queues: PeerQueues,
    pub(super) useful: HashMap<SocketAddr, usize>,
    pub(super) failures: HashMap<SocketAddr, u8>,
    pub(super) pending: HashMap<u32, SocketAddr>,
    pub(super) tasks: tokio::task::JoinSet<()>,
    aborts: HashMap<u32, AbortHandle>,
    pub(super) lease: crate::conn_budget::BudgetLease,
    pub(super) tracker_authorized: HashSet<SocketAddr>,
    pub(super) mse_first: HashSet<SocketAddr>,
    next_pid: u32,
    lanes_tx: mpsc::UnboundedSender<(u32, PeerLane)>,
    lanes_rx: mpsc::UnboundedReceiver<(u32, PeerLane)>,
    lanes: HashMap<u32, PeerLane>,
}

impl Dialer {
    pub(super) fn new(setup: DialSetup, budget: Arc<crate::conn_budget::ConnBudget>) -> Self {
        let (lanes_tx, lanes_rx) = mpsc::unbounded_channel();
        Self {
            setup,
            queues: PeerQueues::default(),
            useful: HashMap::new(),
            failures: HashMap::new(),
            pending: HashMap::new(),
            tasks: tokio::task::JoinSet::new(),
            aborts: HashMap::new(),
            lease: crate::conn_budget::BudgetLease::new(budget),
            tracker_authorized: HashSet::new(),
            mse_first: HashSet::new(),
            next_pid: 1,
            lanes_tx,
            lanes_rx,
            lanes: HashMap::new(),
        }
    }

    pub(super) fn events(&self) -> mpsc::Sender<(u32, PeerEvent)> {
        self.setup.events.clone()
    }

    pub(super) fn next_pid(&mut self) -> u32 {
        let pid = self.next_pid;
        self.next_pid += 1;
        pid
    }

    fn receive_lanes(&mut self) {
        while let Ok((pid, lane)) = self.lanes_rx.try_recv() {
            // A dial cancelled while it was connecting may still hand one over
            if self.pending.contains_key(&pid) {
                self.lanes.insert(pid, lane);
            }
        }
    }

    pub(super) fn take_lane(&mut self, pid: u32) -> Option<PeerLane> {
        self.receive_lanes();
        self.lanes.remove(&pid)
    }

    // The dial task sends the lane ahead of the handshake event
    #[cfg(test)]
    pub(super) fn offer_lane(&self, pid: u32, lane: PeerLane) {
        let _ = self.lanes_tx.send((pid, lane));
    }

    pub(super) fn cancel(&mut self, pid: u32) {
        if let Some(handle) = self.aborts.remove(&pid) {
            handle.abort();
        }
        drop(self.take_lane(pid));
    }

    pub(super) fn finished(&mut self, pid: u32) {
        self.aborts.remove(&pid);
        drop(self.take_lane(pid));
    }

    // Aborts every dial that has no peer yet and returns the addresses to try again
    pub(super) async fn stop_all(&mut self) -> Vec<SocketAddr> {
        let addrs = self.pending.drain().map(|(_, addr)| addr).collect();
        self.tasks.shutdown().await;
        self.aborts.clear();
        self.receive_lanes();
        self.lanes.clear();
        addrs
    }

    pub(super) fn abort_pending(&mut self) {
        for (pid, addr) in std::mem::take(&mut self.pending) {
            self.cancel(pid);
            self.queues.known.remove(&addr);
        }
    }

    pub(super) fn drain(
        &mut self,
        live_peers: usize,
        max_peers: usize,
        holepunch: &HolepunchState,
        proxy: Option<&risuko_http::ProxyConnector>,
        blocklist: &RwLock<BlockList>,
    ) {
        let now = Instant::now();
        self.queues.promote_due(now);
        for priority in [true, false] {
            let cap = if priority {
                MAX_PENDING_DIALS
            } else {
                cold_dial_cap(live_peers, !self.useful.is_empty(), holepunch.enabled)
            };
            while dial_slot_available(
                live_peers,
                self.pending.len(),
                max_peers,
                cap,
                !self.lease.is_full(),
            ) {
                let queue = if priority {
                    &mut self.queues.priority
                } else {
                    &mut self.queues.backlog
                };
                let Some(addr) = queue.pop_front() else {
                    break;
                };
                if !self.queues.known.contains(&addr) {
                    continue;
                }
                if blocklist.read().contains(addr.ip()) {
                    self.queues.known.remove(&addr);
                    continue;
                }
                if !self.lease.try_reserve() {
                    let queue = if priority {
                        &mut self.queues.priority
                    } else {
                        &mut self.queues.backlog
                    };
                    queue.push_front(addr);
                    break;
                }
                self.dial(addr, holepunch.is_target(&addr, now), proxy.cloned());
            }
        }
    }

    fn dial(
        &mut self,
        addr: SocketAddr,
        prefer_utp: bool,
        proxy: Option<risuko_http::ProxyConnector>,
    ) {
        let pid = self.next_pid();
        self.pending.insert(pid, addr);
        let dial = OutboundDial {
            pid,
            addr,
            prefer_utp,
            known_useful: self.useful.contains_key(&addr),
            mse_capable: self.mse_first.contains(&addr),
            proxy,
        };
        let abort = self.tasks.spawn(run_outbound_peer(
            self.setup.clone(),
            dial,
            self.lanes_tx.clone(),
        ));
        self.aborts.insert(pid, abort);
    }
}

struct OutboundDial {
    pid: u32,
    addr: SocketAddr,
    prefer_utp: bool,
    known_useful: bool,
    mse_capable: bool,
    proxy: Option<risuko_http::ProxyConnector>,
}

async fn run_outbound_peer(
    setup: DialSetup,
    dial: OutboundDial,
    lanes: mpsc::UnboundedSender<(u32, PeerLane)>,
) {
    let OutboundDial {
        pid,
        addr,
        prefer_utp,
        known_useful,
        mse_capable,
        proxy,
    } = dial;
    let route = Route::of(proxy.as_ref());
    let spawn = SpawnPeer {
        addr,
        info_hash: setup.info_hash,
        our_peer_id: setup.our_peer_id,
        connect_timeout: if known_useful {
            USEFUL_PEER_CONNECT_TIMEOUT
        } else {
            OUTBOUND_CONNECT_TIMEOUT
        },
        read_timeout: Duration::from_secs(120),
        encryption: dial_policy(setup.encryption, mse_capable),
        advertise_v2: setup.advertise_v2,
        advertise_dht: setup.advertise_dht,
        ext_handshake_builder: Some(setup.ext_handshake_builder),
        proxy,
        deferred: true,
    };
    if known_useful {
        tracing::debug!("redialing useful peer {addr} TCP-first with µTP fallback");
    }
    let connected = if prefer_utp {
        connect_prefer_utp(spawn, setup.utp).await
    } else {
        connect_with_utp_fallback(spawn, setup.utp).await
    };
    let events = setup.events;
    let reason = match connected {
        Ok((mut handle, mut rx)) => {
            handle.gate.set(setup.recv_throttle);
            let lane = PeerLane {
                tx: handle.tx.clone(),
                piece_tx: handle.piece_tx.clone(),
                addr: handle.addr,
                io_abort: Some(handle.io_abort.clone()),
                route,
            };
            if lanes.send((pid, lane)).is_err() {
                return;
            }
            let handshook = rx.recv().await;
            let Some(bind) = handle.bind.take() else {
                return;
            };
            match handshook {
                Some(event) => {
                    if events.send((pid, event)).await.is_ok() {
                        let _ = bind.send(PeerEventSink::new(pid, events));
                    }
                    return;
                }
                None => "closed before the handshake".to_string(),
            }
        }
        Err(e) if crate::conn_budget::is_fd_exhaustion(&e) => {
            crate::conn_budget::FD_EXHAUSTED_REASON.to_string()
        }
        Err(e) => format!("connect: {e}"),
    };
    let _ = events.send((pid, PeerEvent::Disconnected { reason })).await;
}
