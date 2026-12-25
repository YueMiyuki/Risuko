use super::*;

pub(super) struct Config {
    pub(super) torrent_id: usize,
    pub(super) info_hash: Id20,
    pub(super) our_peer_id: Id20,
    pub(super) private: bool,
    pub(super) meta: Arc<TorrentMeta>,
    pub(super) storage: Arc<FilesystemStorage>,
    pub(super) stats: Arc<Mutex<TorrentStats>>,
    pub(super) verifier: PieceVerifier,
    pub(super) hash_tables: Option<Arc<Vec<MerkleProofTable>>>,
    pub(super) leaf_pool: LeafHashPool,
    pub(super) upload_limiter: Throttle,
    pub(super) recv_throttle: Throttle,
    pub(super) upload_tick: Arc<AtomicU64>,
    pub(super) upload_read_failures: Arc<AtomicU32>,
    pub(super) upload_only: Arc<AtomicBool>,
    pub(super) blocklist: Arc<RwLock<BlockList>>,
    pub(super) our_ext: OurExtHandshake,
    pub(super) pipeline_floor: usize,
    pub(super) pipeline_cap: usize,
    pub(super) max_peers: usize,
}

#[derive(Default)]
pub(super) struct RunState {
    pub(super) paused: bool,
    pub(super) recheck_on_resume: bool,
    pub(super) requested_files: Option<Vec<usize>>,
    pub(super) only_files: Option<Vec<usize>>,
    pub(super) selection_error: Option<String>,
}

pub(super) struct Actor {
    pub(super) cfg: Config,
    pub(super) run: RunState,
    pub(super) swarm: Swarm,
    pub(super) dial: Dialer,
    pub(super) pieces: Pieces,
    pub(super) disco: Discovery,
    pub(super) check: FileCheck,
    pub(super) choker: Choker,
    pub(super) clock: Clock,
    pub(super) events: mpsc::Receiver<(u32, PeerEvent)>,
}

pub(super) struct Shared {
    pub(super) stats: Arc<Mutex<TorrentStats>>,
    pub(super) owned_files: Arc<Mutex<Vec<bool>>>,
    pub(super) upload_read_failures: Arc<AtomicU32>,
    pub(super) advertise_v2: Arc<AtomicBool>,
    pub(super) upload_only: Arc<AtomicBool>,
    pub(super) our_ext: OurExtHandshake,
    pub(super) ext_handshake_builder: crate::peer::ExtHandshakeBuilder,
}

enum Input {
    Command(Option<TorrentCommand>),
    Found(PeerEnvelope),
    TierChange(oneshot::Sender<()>),
    Scanned(Option<Vec<u32>>),
    Peer(u32, PeerEvent),
    WebSeeded(Result<WebSeedBatchResult, tokio::task::JoinError>),
    Written(Result<VerifyResult, tokio::task::JoinError>),
    Dialed(Result<(), tokio::task::JoinError>),
    Tick,
}

type HashService = (bool, Option<Arc<Vec<MerkleProofTable>>>);

fn v2_hash_service(verifier: &PieceVerifier, meta: &TorrentMeta) -> HashService {
    let info_hash = meta.info_hash;
    if let Some(tables) = verifier.serving_tables() {
        return (true, Some(tables));
    }
    if matches!(verifier, PieceVerifier::Hybrid { .. }) {
        tracing::warn!("hybrid torrent {info_hash}: v2 hashes unusable for serving");
        return (false, None);
    }
    match build_v2_tables(meta) {
        Some(Ok(tables)) => (true, Some(Arc::new(tables))),
        Some(Err(e)) => {
            tracing::warn!(
                "hybrid torrent {info_hash}: could not build Merkle table for serving: {e}"
            );
            (false, None)
        }
        None => (false, None),
    }
}

impl Actor {
    pub(super) async fn new(
        torrent_id: usize,
        mut init: TorrentInit,
        our_peer_id: Id20,
        listen_port: u16,
        shared: Shared,
    ) -> Self {
        let info_hash = init.meta.info_hash;
        let private = init.meta.info.private;
        let (supports_v2, hash_tables) = v2_hash_service(&init.verifier, &init.meta);
        let serve_v2_layers = supports_v2 && hash_tables.is_some();
        shared
            .advertise_v2
            .store(serve_v2_layers, Ordering::Relaxed);
        let (pipeline_floor, pipeline_cap) = pipeline_bounds(init.max_outstanding_per_peer);
        let max_peers = init.max_peers.unwrap_or(DEFAULT_MAX_PEERS).max(1);
        tracing::info!(
            target: "diag",
            "torrent pipeline config: max_outstanding_per_peer={:?} -> floor={} cap={} request_budget={} max_peers={}",
            init.max_outstanding_per_peer,
            pipeline_floor,
            pipeline_cap,
            TORRENT_REQUEST_BUDGET,
            max_peers
        );
        let storage = Arc::new(
            FilesystemStorage::new(&init.meta.info, &init.root_dir)
                .with_allow_existing_files(init.allow_existing_files)
                .with_shared_owned_files(shared.owned_files)
                .with_keep_files(init.keep_files)
                .with_parts_dir(crate::storage::parts_dir_for(
                    &init.root_dir,
                    &info_hash.to_hex(),
                )),
        );
        let mut run = RunState {
            requested_files: init.only_files.clone(),
            ..Default::default()
        };
        let (only_files, applied, _) =
            apply_storage_selection(&storage, init.only_files.clone()).await;
        if let Err(e) = applied {
            tracing::warn!("file selection for {info_hash}: {e}");
            run.selection_error = Some(format!("Could not prepare the selected files: {e}"));
        }
        run.only_files = only_files;
        let mut pieces = Pieces::new(
            init.lengths,
            storage.layout(),
            run.only_files.as_deref(),
            init.hash_fail_ban_strikes,
        );
        shared.stats.lock().left_bytes = pieces.tracker.bytes_left();
        if let Some(error) = &run.selection_error {
            pieces.disk.halt(error.clone());
            shared.stats.lock().set_error(error.clone(), true);
        }

        let mut check = FileCheck::new(run.only_files.as_deref());
        check.start_first(
            ScanInput {
                verifier: init.verifier.clone(),
                storage: Arc::clone(&storage),
                lengths: init.lengths,
                stats: Arc::clone(&shared.stats),
            },
            Arc::clone(&init.meta),
            std::mem::take(&mut init.known_files),
        );

        let announce_hashes = if serve_v2_layers {
            init.meta.announce_infohashes()
        } else {
            vec![info_hash]
        };
        let previous_removal = init.previous_removal.take();
        let disco = Discovery::new(DiscoverySetup {
            init: &init,
            announce_hashes,
            our_peer_id,
            listen_port,
            storage: Arc::clone(&storage),
            stats: Arc::clone(&shared.stats),
            previous_removal,
        });

        let utp = init.utp.as_ref();
        let holepunch = HolepunchState::new(
            holepunch_supported(private, utp, listen_port),
            listen_port,
            utp.map(|socket| socket.local_addr().port()),
        )
        .with_v6_port(
            utp.and_then(|socket| socket.v6_local_addr())
                .map(|addr| addr.port()),
        );
        let (event_tx, events) = mpsc::channel(8192);
        let dial = Dialer::new(
            DialSetup {
                info_hash,
                our_peer_id,
                encryption: init.encryption,
                advertise_v2: init.advertise_v2 && serve_v2_layers,
                advertise_dht: !private,
                ext_handshake_builder: shared.ext_handshake_builder,
                utp: init.utp.clone(),
                recv_throttle: init.limits.down.clone(),
                events: event_tx,
            },
            init.conn_budget.clone(),
        );
        let upload_limiter = init.limits.up.clone();
        let cfg = Config {
            torrent_id,
            info_hash,
            our_peer_id,
            private,
            meta: init.meta,
            storage,
            stats: shared.stats,
            verifier: init.verifier,
            hash_tables,
            leaf_pool: LeafHashPool::new(MAX_LEAF_HASH_JOBS, upload_limiter.clone()),
            upload_limiter,
            recv_throttle: init.limits.down,
            upload_tick: Arc::new(AtomicU64::new(0)),
            upload_read_failures: shared.upload_read_failures,
            upload_only: shared.upload_only,
            blocklist: init.blocklist,
            our_ext: shared.our_ext,
            pipeline_floor,
            pipeline_cap,
            max_peers,
        };
        let clock = Clock::new(cfg.blocklist.read().ban_revision());
        Self {
            swarm: Swarm::new(holepunch),
            cfg,
            run,
            dial,
            pieces,
            disco,
            check,
            choker: Choker::default(),
            clock,
            events,
        }
    }

    pub(super) async fn run(mut self, mut commands: mpsc::Receiver<TorrentCommand>) {
        let ending = loop {
            self.dial
                .lease
                .sync(self.swarm.peers.len() + self.dial.pending.len());
            self.clock.leave_quiet_if_changed(self.quiet_period());
            let input = tokio::select! {
                command = commands.recv() => Input::Command(command),
                Some(found) = self.disco.peer_rx.recv() => Input::Found(found),
                Some(ack) = self.disco.tier_change_rx.recv(), if self.cfg.private => {
                    Input::TierChange(ack)
                }
                found = recv_scan_batch(&mut self.check.found) => Input::Scanned(found),
                Some((pid, event)) = self.events.recv() => Input::Peer(pid, event),
                Some(batch) = self.disco.webseed_tasks.join_next(),
                    if !self.disco.webseed_tasks.is_empty() => Input::WebSeeded(batch),
                Some(result) = self.pieces.disk.join_next(), if !self.pieces.disk.is_empty() => {
                    Input::Written(result)
                }
                Some(result) = self.dial.tasks.join_next(), if !self.dial.tasks.is_empty() => {
                    Input::Dialed(result)
                }
                _ = self.clock.tick.tick() => Input::Tick,
            };
            match input {
                Input::Command(None) => {
                    tracing::debug!(
                        "torrent {} command channel closed; shutting down",
                        self.cfg.torrent_id
                    );
                    self.disco.generation.bump();
                    break Ending::Dropped;
                }
                Input::Command(Some(command)) => {
                    if let Some(ending) = self.on_command(command).await {
                        break ending;
                    }
                }
                Input::Found(envelope) => self.on_found(envelope),
                Input::TierChange(ack) => self.on_tier_change(ack),
                Input::Scanned(Some(found)) => self.on_scanned(found).await,
                Input::Scanned(None) => self.on_scan_done().await,
                Input::Peer(pid, event) => self.on_peer_events(pid, event),
                Input::WebSeeded(batch) => self.on_web_seeded(batch).await,
                Input::Written(result) => self.on_written(result).await,
                Input::Dialed(result) => {
                    if let Err(e) = result {
                        if !e.is_cancelled() {
                            tracing::warn!("outbound peer task failed: {e}");
                        }
                    }
                    if !self.run.paused {
                        self.drain_backlog();
                    }
                }
                Input::Tick => self.on_tick(),
            }
        };
        self.shutdown(ending).await;
    }

    pub(super) fn drain_backlog(&mut self) {
        self.dial.drain(
            self.swarm.peers.len(),
            self.cfg.max_peers,
            &self.swarm.holepunch,
            self.disco.proxy.as_ref(),
            &self.cfg.blocklist,
        );
    }

    pub(super) fn scan_input(&self) -> ScanInput {
        ScanInput {
            verifier: self.cfg.verifier.clone(),
            storage: Arc::clone(&self.cfg.storage),
            lengths: self.pieces.lengths,
            stats: Arc::clone(&self.cfg.stats),
        }
    }

    pub(super) fn is_busy_with_files(&self) -> bool {
        self.run.paused || self.check.is_running()
    }

    // The slower tick a torrent can use while nothing needs doing
    pub(super) fn quiet_period(&self) -> Option<Duration> {
        if self.clock.was_finished != self.cfg.stats.lock().finished {
            None
        } else if self.run.paused {
            Some(PAUSED_TICK)
        } else if self.check.is_running() {
            None
        } else {
            (self.pieces.tracker.is_complete()
                && self.swarm.peers.is_empty()
                && self.dial.pending.is_empty()
                && self.dial.queues.len() == 0
                && self.pieces.disk.is_empty())
            .then_some(IDLE_SEED_TICK)
        }
    }

    async fn shutdown(mut self, mut ending: Ending) {
        self.disco.stop_dht();
        let storage = Arc::clone(&self.cfg.storage);
        self.check.abort(&storage).await;
        let pids: Vec<u32> = self.swarm.peers.keys().copied().collect();
        for pid in pids {
            if let Some(peer) = self.swarm.remove(pid, &mut self.pieces) {
                abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
            }
        }
        self.dial.stop_all().await;
        self.disco.webseed_tasks.shutdown().await;
        self.pieces.webseed_inflight.clear();

        let wants_record = matches!(ending, Ending::Stopped { record: true, .. });
        let previous_stop = self.disco.previous_stop.take();
        let mut pollers = std::mem::replace(&mut self.disco.pollers, TrackerPollers::idle());
        let stop_trackers = async move {
            let pending_stop = async {
                if let Some(stopping) = previous_stop {
                    let _ = stopping.await;
                }
            };
            tokio::join!(pollers.shutdown(true), pending_stop);
        };
        let finish_files = async {
            while let Some(result) = self.pieces.disk.join_next().await {
                match result {
                    Ok(result) => {
                        if let Some(error) = self.apply_verify(result).await {
                            tracing::warn!("torrent {} at shutdown: {error}", self.cfg.info_hash);
                        }
                    }
                    Err(e) if !e.is_cancelled() => {
                        tracing::warn!("piece write/verify task failed during shutdown: {e}");
                    }
                    Err(_) => {}
                }
            }
            if let Err(e) = storage.close_handles().await {
                tracing::warn!("failed to close storage handles on shutdown: {e}");
            }
            let settled = !self.run.recheck_on_resume
                && self.pieces.disk.halted.is_none()
                && !storage.flush_has_failed();
            if wants_record && settled {
                resume_record(
                    &storage,
                    &self.pieces.lengths,
                    self.pieces.tracker.bitfield(),
                )
                .await
            } else {
                None
            }
        };
        // A tracker that does not answer may use up the time there is for a quit
        let record = match &mut ending {
            Ending::Removed { done, .. } => {
                let done = done.take();
                tokio::spawn(async move {
                    let _done = done;
                    stop_trackers.await;
                });
                finish_files.await
            }
            _ => tokio::join!(finish_files, stop_trackers).0,
        };
        note_failed_flush(&storage, &self.cfg.stats);
        self.publish_no_peers();
        match ending {
            Ending::Dropped => {}
            Ending::Stopped { ack, .. } => {
                let _ = ack.send(record);
            }
            Ending::Removed { ack, .. } => {
                let _ = ack.send(());
            }
        }
    }
}
