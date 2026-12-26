use super::*;

#[derive(Debug, Clone, Copy, Default)]
pub(super) struct PeerLink {
    pub(super) encrypted: bool,
    pub(super) utp: bool,
}

pub(super) struct Peer {
    pub(super) addr: SocketAddr,
    pub(super) cmd_tx: mpsc::Sender<PeerCommand>,
    pub(super) piece_tx: mpsc::Sender<Message>,
    pub(super) bitfield: Vec<u8>,
    pub(super) am_choking: bool,
    pub(super) am_interested: bool,
    pub(super) peer_choking: bool,
    pub(super) peer_interested: bool,
    pub(super) outstanding: OutstandingRequests,
    pub(super) max_outstanding: usize,
    pub(super) delivered_window: u32,
    pub(super) window_start: Instant,
    pub(super) delivered_since_growth: usize,
    pub(super) slow_start: bool,
    pub(super) slow_start_rate: f32,
    pub(super) connected_at: Instant,
    pub(super) optimistic_tried: bool,

    pub(super) snubbing: bool,
    pub(super) last_recv: Instant,
    pub(super) last_block: Option<Instant>,
    pub(super) slow: bool,
    pub(super) snub_since: Option<Instant>,
    pub(super) consecutive_rejects: u32,
    pub(super) reqq_cap: Option<usize>,
    pub(super) their_ut_metadata_id: Option<u8>,
    pub(super) their_ut_holepunch_id: Option<u8>,
    pub(super) downloaded_window: u64,
    pub(super) down_ewma: u64,
    pub(super) up_ewma: u64,
    pub(super) downloaded_total: u64,
    pub(super) uploaded_total: Arc<AtomicU64>,
    pub(super) uploaded_before: u64,
    pub(super) last_snap_downloaded: u64,
    pub(super) last_snap_uploaded: u64,
    pub(super) dl_speed: u64,
    pub(super) up_speed: u64,
    pub(super) peer_id: Option<Id20>,
    pub(super) client: Option<String>,
    pub(super) optimistic_unchoke: bool,
    pub(super) their_ut_pex_id: Option<u8>,
    pub(super) pex_sent: HashSet<SocketAddr>,
    pub(super) their_yourip: Option<IpAddr>,
    pub(super) route: Route,
    pub(super) listen_addr: Option<SocketAddr>,
    pub(super) link: PeerLink,
    pub(super) prefers_encryption: bool,
    pub(super) upload_only: bool,
    pub(super) ext_seen: bool,
    pub(super) pending_haves: Vec<u32>,
    pub(super) outbound: bool,
    pub(super) supports_fast: bool,
    pub(super) initial_availability: Option<InitialAvailability>,
    pub(super) bitfield_messages: u8,
    pub(super) suggested_pieces: HashSet<u32>,
    pub(super) remote_allowed_fast: HashSet<u32>,
    pub(super) choke_rejected: HashSet<(u32, u32)>,
    pub(super) reject_backoff: HashMap<u32, Instant>,
    pub(super) failed_rest: HashMap<u32, Instant>,
    pub(super) sent_allowed_fast: HashSet<u32>,
    pub(super) fast_served: HashMap<u32, u64>,
    pub(super) leaf_slots: Arc<Semaphore>,
    pub(super) uploads: Arc<Uploads>,
    pub(super) canceled_requests: CanceledRequests,
    pub(super) last_piece: Option<u32>,
    pub(super) io_abort: Option<AbortHandle>,
    pub(super) dht_port_seen: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum InitialAvailability {
    Bitfield,
    HaveAll,
    HaveNone,
}

impl Peer {
    pub(super) fn has_addr(&self, addr: SocketAddr) -> bool {
        self.addr == addr || self.listen_addr == Some(addr)
    }

    pub(super) fn pex_flags(&self, total_pieces: usize) -> u8 {
        let mut flags = 0;
        if self.link.encrypted || self.prefers_encryption {
            flags |= pex_flag::ENCRYPTION;
        }
        if self.upload_only || peer_bitfield_is_full(&self.bitfield, total_pieces) {
            flags |= pex_flag::SEED;
        }
        if self.link.utp {
            flags |= pex_flag::UTP;
        }
        if self.their_ut_holepunch_id.is_some() {
            flags |= pex_flag::HOLEPUNCH;
        }
        if self.outbound {
            flags |= pex_flag::REACHABLE;
        }
        flags
    }

    #[expect(clippy::too_many_arguments, reason = "each argument is separate state")]
    pub(super) fn connected(
        addr: SocketAddr,
        cmd_tx: mpsc::Sender<PeerCommand>,
        piece_tx: mpsc::Sender<Message>,
        bitfield_bytes: usize,
        max_outstanding: usize,
        pipeline_cap: usize,
        outbound: bool,
        supports_fast: bool,
        peer_id: Option<Id20>,
    ) -> Self {
        let connected_at = Instant::now();
        Self {
            addr,
            cmd_tx,
            piece_tx,
            bitfield: vec![0u8; bitfield_bytes],
            am_choking: true,
            am_interested: false,
            peer_choking: true,
            peer_interested: false,
            outstanding: OutstandingRequests::default(),
            max_outstanding,
            delivered_window: 0,
            window_start: Instant::now(),
            delivered_since_growth: 0,
            slow_start: max_outstanding < pipeline_cap,
            slow_start_rate: 0.0,
            connected_at,
            optimistic_tried: false,
            snubbing: false,
            last_recv: Instant::now(),
            last_block: None,
            slow: false,
            snub_since: None,
            consecutive_rejects: 0,
            reqq_cap: None,
            their_ut_metadata_id: None,
            their_ut_holepunch_id: None,
            downloaded_window: 0,
            down_ewma: 0,
            up_ewma: 0,
            downloaded_total: 0,
            uploaded_total: Arc::new(AtomicU64::new(0)),
            uploaded_before: 0,
            last_snap_downloaded: 0,
            last_snap_uploaded: 0,
            dl_speed: 0,
            up_speed: 0,
            peer_id,
            client: None,
            optimistic_unchoke: false,
            their_ut_pex_id: None,
            pex_sent: HashSet::new(),
            their_yourip: None,
            route: Route::Direct,
            listen_addr: outbound.then_some(addr),
            link: PeerLink::default(),
            prefers_encryption: false,
            upload_only: false,
            ext_seen: false,
            pending_haves: Vec::new(),
            outbound,
            supports_fast,
            initial_availability: None,
            bitfield_messages: 0,
            suggested_pieces: HashSet::new(),
            remote_allowed_fast: HashSet::new(),
            choke_rejected: HashSet::new(),
            reject_backoff: HashMap::new(),
            failed_rest: HashMap::new(),
            sent_allowed_fast: HashSet::new(),
            fast_served: HashMap::new(),
            leaf_slots: Arc::new(Semaphore::new(MAX_PEER_QUEUED_LEAF_JOBS)),
            uploads: Arc::new(Uploads::new(supports_fast)),
            canceled_requests: CanceledRequests::default(),
            last_piece: None,
            io_abort: None,
            dht_port_seen: false,
        }
    }
}

impl Peer {
    // Since the last look at who gets an upload slot
    pub(super) fn uploaded_window(&self) -> u64 {
        let total = self.uploaded_total.load(Ordering::Relaxed);
        total - self.uploaded_before
    }

    pub(super) fn snapshot(&mut self, dt: f64, total_pieces: usize) -> PeerSnapshot {
        let uploaded = self.uploaded_total.load(Ordering::Relaxed);
        self.dl_speed = (self
            .downloaded_total
            .saturating_sub(self.last_snap_downloaded) as f64
            / dt) as u64;
        self.up_speed = (uploaded.saturating_sub(self.last_snap_uploaded) as f64 / dt) as u64;
        self.last_snap_downloaded = self.downloaded_total;
        self.last_snap_uploaded = uploaded;
        PeerSnapshot {
            addr: self.addr,
            bitfield: Arc::<[u8]>::from(self.bitfield.as_slice()),
            am_choking: self.am_choking,
            am_interested: self.am_interested,
            peer_choking: self.peer_choking,
            peer_interested: self.peer_interested,
            seeder: peer_bitfield_is_full(&self.bitfield, total_pieces),
            peer_id: self.peer_id.map(|id| id.0),
            client: self.client.clone().or_else(|| {
                self.peer_id
                    .and_then(|id| crate::core::peer_id::client_name_from_peer_id(&id.0))
            }),
            downloaded: self.downloaded_total,
            uploaded,
            dl_speed: self.dl_speed,
            up_speed: self.up_speed,
            incoming: !self.outbound,
            snubbed: self.snubbing,
            progress: peer_bitfield_progress(&self.bitfield, total_pieces),
            optimistic_unchoke: self.optimistic_unchoke,
        }
    }

    pub(super) fn block_received(&mut self, pid: u32, size: u32, (floor, cap): (usize, usize)) {
        self.snubbing = false;
        self.snub_since = None;
        self.last_block = Some(Instant::now());
        self.consecutive_rejects = 0;
        self.choke_rejected.clear();
        self.downloaded_window += u64::from(size);
        self.downloaded_total += u64::from(size);
        self.delivered_window += 1;
        self.delivered_since_growth = self.delivered_since_growth.saturating_add(1);
        let peer_cap = self.reqq_cap.unwrap_or(cap).min(cap);
        let peer_floor = if self.slow { 1 } else { floor }.min(peer_cap);
        let window = self.window_start.elapsed();
        match pipeline_adjustment(
            self.slow_start,
            self.delivered_since_growth,
            self.delivered_window,
            window,
            peer_floor,
            peer_cap,
            self.max_outstanding,
        ) {
            Some(PipelineAdjustment::SlowStart { target, finished }) => {
                let rate = slow_start_rate(self.delivered_since_growth, window);
                let plateau = slow_start_plateaued(self.slow_start_rate, rate);
                tracing::debug!(
                    target: "diag",
                    "pipeline SLOW_START pid={pid} addr={} {}->{target} plateau={plateau}",
                    self.addr, self.max_outstanding
                );
                self.slow_start_rate = rate;
                if plateau {
                    self.slow_start = false;
                } else {
                    self.max_outstanding = target;
                    if finished {
                        self.slow_start = false;
                    }
                }
            }
            Some(PipelineAdjustment::Rate { target }) => {
                if target != self.max_outstanding {
                    tracing::debug!(
                        target: "diag",
                        "pipeline TARGET pid={pid} addr={} {}->{target}",
                        self.addr, self.max_outstanding
                    );
                }
                self.max_outstanding = target;
                self.slow &= target < floor;
            }
            None => return,
        }
        self.delivered_since_growth = 0;
        self.delivered_window = 0;
        self.window_start = Instant::now();
    }

    pub(super) fn shrink_window(&mut self, floor: usize, cap: usize) {
        let peer_cap = self.reqq_cap.unwrap_or(cap).min(cap);
        self.max_outstanding = shrink_pipeline(self.max_outstanding, floor.min(peer_cap));
        self.delivered_since_growth = 0;
        self.slow_start = false;
    }

    pub(super) fn back_off_piece(&mut self, index: u32) {
        rest_piece(&mut self.reject_backoff, index, REJECT_RETRY_BACKOFF);
    }

    // Apart from the rejects, which an unchoke forgets
    pub(super) fn rest_failed_piece(&mut self, index: u32, rest: Duration) {
        rest_piece(&mut self.failed_rest, index, rest);
    }

    pub(super) fn rests_from(&self, index: u32, now: Instant) -> bool {
        [&self.reject_backoff, &self.failed_rest]
            .iter()
            .any(|rests| rests.get(&index).is_some_and(|&until| now < until))
    }

    pub(super) fn delivers(&self, now: Instant, timeout: Duration) -> bool {
        self.last_block
            .is_some_and(|at| now.saturating_duration_since(at) < timeout)
    }

    pub(super) fn mark_snubbed(&mut self) {
        let now = Instant::now();
        self.snubbing = true;
        self.snub_since = Some(now);
        self.delivered_window = 0;
        self.window_start = now;
    }

    pub(super) fn unchoked(&mut self) {
        if self.peer_choking {
            self.window_start = Instant::now();
            self.delivered_window = 0;
            self.delivered_since_growth = 0;
            if self.slow_start {
                self.slow_start_rate = 0.0;
            }
        }
        self.peer_choking = false;
        self.choke_rejected.clear();
        self.reject_backoff.clear();
    }
}
