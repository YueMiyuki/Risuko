use super::*;

#[allow(clippy::too_many_arguments)]
pub(super) async fn torrent_loop(
    torrent_id: usize,
    init: TorrentInit,
    our_peer_id: Id20,
    listen_port: u16,
    mut cmd_rx: mpsc::Receiver<TorrentCommand>,
    stats: Arc<Mutex<TorrentStats>>,
    owned_files: Arc<Mutex<Vec<bool>>>,
    upload_read_failures: Arc<AtomicU32>,
    advertise_v2_flag: Arc<AtomicBool>,
    upload_only_flag: Arc<AtomicBool>,
    ext_handshake_builder: crate::peer::ExtHandshakeBuilder,
) {
    let info = &init.meta.info;
    let info_hash = init.meta.info_hash;
    let lengths = init.lengths;
    let encryption = init.encryption;
    let utp = init.utp.clone();
    let outbound_utp = utp.clone();
    let upload_limiter = init.limits.up.clone();
    let recv_throttle = init.limits.down.clone();
    let private_torrent = init.meta.info.private;
    let mut dht = if private_torrent {
        None
    } else {
        init.dht.clone()
    };
    let mut p2p_proxy = init.p2p_proxy.clone();
    let blocklist = init.blocklist.clone();
    let verifier = init.verifier;
    let (supports_v2, hash_tables): (bool, Option<Arc<Vec<MerkleProofTable>>>) =
        if let Some(tables) = verifier.serving_tables() {
            (true, Some(tables))
        } else if matches!(verifier, PieceVerifier::Hybrid { .. }) {
            tracing::warn!("hybrid torrent {info_hash}: v2 hashes unusable for serving");
            (false, None)
        } else {
            match build_v2_tables(&init.meta) {
                Some(Ok(tables)) => (true, Some(Arc::new(tables))),
                Some(Err(e)) => {
                    tracing::warn!(
                        "hybrid torrent {info_hash}: could not build Merkle table for serving: {e}"
                    );
                    (false, None)
                }
                None => (false, None),
            }
        };
    let serve_v2_layers = supports_v2 && hash_tables.is_some();
    let leaf_pool = LeafHashPool::new(MAX_LEAF_HASH_JOBS, upload_limiter.clone());
    let advertise_v2 = init.advertise_v2 && serve_v2_layers;
    advertise_v2_flag.store(serve_v2_layers, Ordering::Relaxed);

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
        FilesystemStorage::new(info, &init.root_dir)
            .with_allow_existing_files(init.allow_existing_files)
            .with_shared_owned_files(owned_files)
            .with_keep_files(init.keep_files)
            .with_parts_dir(crate::storage::parts_dir_for(
                &init.root_dir,
                &info_hash.to_hex(),
            )),
    );
    let mut piece_tracker = PieceTracker::new(lengths).with_order_salt(rand::rng().random::<u64>());
    let mut requested_files = init.only_files.clone();
    let mut selection_error: Option<String> = None;
    let (mut only_files, applied, _) =
        apply_storage_selection(&storage, init.only_files.clone()).await;
    if let Err(e) = applied {
        tracing::warn!("file selection for {info_hash}: {e}");
        selection_error = Some(format!("Could not prepare the selected files: {e}"));
    }
    piece_tracker.set_wanted(wanted_pieces(
        storage.layout(),
        &lengths,
        only_files.as_deref(),
    ));
    let mut chunk_tracker =
        ChunkTracker::new(lengths).with_padding(storage.layout().padding_ranges());
    let mut piece_assemblies: HashMap<u32, PieceAssembly> = HashMap::new();
    let (scan_tx, scan_rx) = mpsc::channel::<Vec<u32>>(16);
    let mut scan_rx = Some(scan_rx);
    let mut scanning = true;
    let mut recheck_on_resume = false;
    let (scan_hold, _) = watch::channel(false);
    let selection = Arc::new(Mutex::new(selected_file_set(only_files.as_deref())));
    let mut scan_task = Some({
        let verifier = verifier.clone();
        let storage = Arc::clone(&storage);
        let meta = Arc::clone(&init.meta);
        let known_files = init.known_files;
        let selection = Arc::clone(&selection);
        let stats = Arc::clone(&stats);
        let hold = scan_hold.subscribe();
        tokio::spawn(async move {
            // The torrent stays scanning until this closes, after the files are prepared
            let open = scan_tx.clone();
            let mut complete = false;
            if storage.allows_existing_files() || storage.has_any_owned_files() {
                let known = known_pieces(&storage, &meta.info, &lengths, known_files).await;
                complete = known.len() == lengths.total_pieces() as usize;
                mark_pieces_found(&known, &scan_tx).await;
                if !complete && storage.has_existing_payload_files().await {
                    scan_existing_pieces(
                        &SCAN_BUDGET,
                        &verifier,
                        &storage,
                        &lengths,
                        &known,
                        hold.clone(),
                        &stats,
                        scan_tx,
                    )
                    .await;
                }
            }
            let prepared = prepare_files(&storage, &selection, complete, hold).await;
            drop(open);
            prepared
        })
    });
    {
        let mut s = stats.lock();
        s.file_progress = Arc::new(vec![0; storage.layout().files().len()]);
        s.owned_files = storage.owned_file_indices();
        s.progress_bytes = 0;
        s.left_bytes = piece_tracker.bytes_left();
        s.finished = false;
    }

    let announce_hashes = if serve_v2_layers {
        init.meta.announce_infohashes()
    } else {
        vec![info_hash]
    };
    let generation = GenerationToken::new();
    let (peer_src_tx, mut peer_addr_rx) = mpsc::channel::<PeerEnvelope>(256);
    let (mut tracker_tiers, obfuscated_tiers) = collect_announce_tiers(&init.meta);
    let mut tracker_urls = flatten_tracker_tiers(&tracker_tiers);
    let tracker_info_hashes = announce_hashes.clone();
    let tracker_key = rand::rng().random::<u32>();
    let tracker_state = Arc::new(Mutex::new(TrackerLifecycle::default()));
    let (tracker_tier_tx, mut tracker_tier_rx) = mpsc::channel::<oneshot::Sender<()>>(4);
    let tracker_ctx = TrackerCtx {
        tx: peer_src_tx.clone(),
        peer_id: our_peer_id,
        key: tracker_key,
        port: listen_port,
        stats: Arc::clone(&stats),
        proxy: None,
        lifecycle: Arc::clone(&tracker_state),
        tier_change_tx: private_torrent.then_some(tracker_tier_tx.clone()),
        source_addr: init.tracker_source_addr,
        generation: generation.clone(),
        obfuscated_tiers,
        ranker_for: PeerRanker::observed,
    };
    let mut tracker_tasks = TrackerPollers::idle();

    let (peer_event_tx, mut peer_event_rx) = mpsc::channel::<(u32, PeerEvent)>(8192);
    let mut conn_lease = crate::conn_budget::BudgetLease::new(init.conn_budget.clone());

    let mut peers: HashMap<u32, Peer> = HashMap::new();
    let mut next_pid: u32 = 1;
    let mut known_addrs: HashSet<SocketAddr> = HashSet::new();
    let mut tracker_authorized: HashSet<SocketAddr> = HashSet::new();
    let mut pex_source: HashMap<SocketAddr, u32> = HashMap::new();
    let mut holepunch = HolepunchState::new(
        holepunch_supported(private_torrent, utp.as_ref(), listen_port),
        listen_port,
        utp.as_ref().map(|socket| socket.local_addr().port()),
    )
    .with_v6_port(
        utp.as_ref()
            .and_then(|socket| socket.v6_local_addr())
            .map(|addr| addr.port()),
    );
    let mut ip_budgets = IpBudgets::default();
    let mut mse_first_addrs: HashSet<SocketAddr> = HashSet::new();
    let mut pending_dials: HashMap<u32, SocketAddr> = HashMap::new();
    let mut queues = PeerQueues::default();
    let mut useful_peers: HashMap<SocketAddr, usize> = HashMap::new();
    let registry_scope = Arc::new(());
    let mut paused = false;
    let mut tick = interval(TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut slow_tick: Option<Duration> = None;
    let mut last_tick = Instant::now();
    let mut sleep_watch = SleepWatch::new(SystemTime::now());
    let mut last_keepalive = Instant::now();
    let mut last_peer_snapshot = Instant::now()
        .checked_sub(PEER_SNAPSHOT_INTERVAL)
        .unwrap_or_else(Instant::now);
    let mut last_choke_eval = Instant::now();
    let mut last_quality_pass = Instant::now();
    let mut inbound_evictions: Vec<u32> = Vec::new();
    let mut last_optimistic_rotate = Instant::now();
    let mut optimistic_pid: Option<u32> = None;
    let mut choke_dirty = false;
    let mut last_finished = false;
    let our_ext = OurExtHandshake {
        listen_port,
        metadata_size: init.meta.info_bytes.len() as u64,
        private: private_torrent,
        holepunch: holepunch.enabled,
        prefers_encryption: encryption != crate::peer::EncryptionPolicy::PlaintextOnly,
    };
    let mut last_pex = Instant::now();
    let mut bytes_this_tick = (0u64, 0u64);
    let upload_tick: Arc<AtomicU64> = Arc::new(AtomicU64::new(0));
    let mut corruption = CorruptionTracker::new(init.hash_fail_ban_strikes);
    let failed_copies = corruption.copies_handle();
    let mut seen_ban_revision = blocklist.read().ban_revision();
    let mut dial_failures: HashMap<SocketAddr, u8> = HashMap::new();
    let mut write_tasks = DiskQueue::new(disk_queue_limit(lengths.piece_length()));
    if let Some(error) = &selection_error {
        write_tasks.halt(error.clone());
        stats.lock().set_error(error.clone(), true);
    }
    let mut webseed_tasks: tokio::task::JoinSet<WebSeedBatchResult> = tokio::task::JoinSet::new();
    let mut webseed_inflight: HashSet<u32> = HashSet::new();
    let mut webseed_ctx = if !private_torrent && !init.meta.url_list.is_empty() {
        match build_webseed_client(p2p_proxy.as_ref()) {
            Ok(client) => Some(WebSeedContext::new(
                client,
                init.meta.url_list.clone(),
                Arc::clone(&init.meta),
                Arc::clone(&storage),
                verifier.clone(),
                lengths,
                generation.clone(),
                recv_throttle.clone(),
            )),
            Err(e) => {
                tracing::warn!("torrent {info_hash}: unable to initialize WebSeed client: {e}");
                None
            }
        }
    } else {
        None
    };
    let mut outbound_tasks: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();
    let mut outbound_aborts: HashMap<u32, AbortHandle> = HashMap::new();
    let dht_pace = watch::channel(DhtPace::default()).0;
    let mut removal: Option<watch::Sender<()>> = None;
    let mut tracker_stop: Option<tokio::task::JoinHandle<()>> =
        init.previous_removal.map(|mut removed| {
            tracker_state.lock().stopping = Some(removed.clone());
            tokio::spawn(async move {
                let _ = removed.changed().await;
            })
        });
    let mut dht_poll_handle: Option<tokio::task::JoinHandle<()>> = dht.clone().map(|initial_dht| {
        initial_dht.set_private(info_hash, private_torrent);
        initial_dht.add_bootstrap_nodes(init.meta.bootstrap_nodes.clone());
        initial_dht.add_bootstrap_hosts(init.meta.bootstrap_hosts.clone());
        spawn_dht_poller(
            initial_dht,
            announce_hashes.clone(),
            listen_port,
            Route::of(p2p_proxy.as_ref()),
            peer_src_tx.clone(),
            generation.clone(),
            dht_pace.subscribe(),
        )
    });
    let torrent_ctx = TorrentCtx {
        torrent_id,
        info_hash,
        private_torrent: init.meta.info.private,
        our_peer_id,
        registry_scope: &registry_scope,
        lengths: &lengths,
        storage: &storage,
        stats: &stats,
        upload_tick: &upload_tick,
        upload_read_failures: &upload_read_failures,
        peer_src_tx: &peer_src_tx,
        generation: &generation,
        verifier: &verifier,
        failed_copies: failed_copies.as_ref(),
        info_bytes: &init.meta.info_bytes,
        hash_tables: hash_tables.as_ref(),
        leaf_pool: &leaf_pool,
        pipeline_floor,
        pipeline_cap,
        max_peers,
        upload_limiter: &upload_limiter,
        blocklist: &blocklist,
        listen_port,
    };

    macro_rules! drain_backlog {
        () => {
            drain_peer_backlog(
                &mut queues,
                &mut pending_dials,
                &mut known_addrs,
                &useful_peers,
                &holepunch,
                &mse_first_addrs,
                &mut next_pid,
                peers.len(),
                &torrent_ctx,
                &peer_event_tx,
                encryption,
                advertise_v2,
                !private_torrent,
                &ext_handshake_builder,
                &outbound_utp,
                &p2p_proxy,
                &recv_throttle,
                &mut outbound_tasks,
                &mut outbound_aborts,
                &mut conn_lease,
            )
        };
    }

    macro_rules! quiet_tick {
        () => {
            if last_finished != stats.lock().finished {
                None
            } else if paused {
                Some(PAUSED_TICK)
            } else if scanning {
                None
            } else {
                (piece_tracker.is_complete()
                    && peers.is_empty()
                    && pending_dials.is_empty()
                    && queues.len() == 0
                    && write_tasks.is_empty())
                .then_some(IDLE_SEED_TICK)
            }
        };
    }

    let ending = 'torrent: loop {
        conn_lease.sync(peers.len() + pending_dials.len());
        if slow_tick.is_some() && quiet_tick!() != slow_tick {
            slow_tick = None;
            tick = interval(TICK);
            tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        }
        tokio::select! {
            cmd = cmd_rx.recv() => {
                let Some(cmd) = cmd else {
                    tracing::debug!("torrent {torrent_id} command channel closed; shutting down");
                    generation.bump();
                    break 'torrent Ending::Dropped;
                };
                match cmd {
                TorrentCommand::AddPeer(PeerCandidate { addr, source }) => {
                    if private_torrent && source == PeerSource::Tracker {
                        authorize_tracker_peer(&mut tracker_authorized, &known_addrs, addr);
                    }
                    if !peer_source_allowed(private_torrent, source, addr, &tracker_authorized) {
                        continue;
                    }
                    if enqueue_peer_candidate(
                        addr,
                        useful_peers.contains_key(&addr),
                        &mut queues,
                        &mut known_addrs,
                        &blocklist,
                    ) && !paused {
                        drain_backlog!();
                    }
                }
                TorrentCommand::AddInboundPeer { addr, cmd_tx, piece_tx, bind, reserved, peer_id, io_abort, encrypted, utp } => {
                    let duplicate = resolve_duplicate(&peers, addr.ip(), Some(peer_id), our_peer_id, false);
                    let rejected = blocklist.read().contains(addr.ip())
                        || matches!(duplicate, DuplicateAction::RejectNew);
                    let admitted = (!rejected
                        && !paused
                        && !inbound_addr_taken(addr, &peers)
                        && crate::magnet::is_dialable_peer_addr(addr))
                    .then(|| {
                        inbound_room(
                            &peers,
                            &mut inbound_evictions,
                            max_peers,
                            paused,
                            RecycleScope {
                                complete: piece_tracker.is_complete(),
                                now: Instant::now(),
                                total_pieces: lengths.total_pieces() as usize,
                                ranker: &PeerRanker::observed(Route::of(p2p_proxy.as_ref()), listen_port),
                            },
                        )
                    })
                    .filter(|room| !room.crowded || room.victim.is_some())
                    .filter(|_| conn_lease.try_reserve());
                    if rejected {
                        io_abort.abort();
                        let _ = cmd_tx.try_send(PeerCommand::Disconnect);
                    } else if let Some(InboundRoom { victim, .. }) = admitted {
                        inbound_evictions.extend(victim);
                        known_addrs.insert(addr);
                        if let DuplicateAction::ReplaceOld(old) = duplicate {
                            for old_pid in old {
                                if let Some(old_peer) = peers.get(&old_pid) {
                                    abort_peer_io(old_peer.io_abort.as_ref(), &old_peer.cmd_tx);
                                }
                            }
                        }
                        let pid = next_pid; next_pid += 1;
                        adopt_inbound_peer(
                            pid,
                            addr,
                            cmd_tx,
                            Some(piece_tx),
                            bind,
                            peer_event_tx.clone(),
                            &mut peers,
                            &lengths,
                            &mut piece_tracker,
                            pipeline_floor,
                            pipeline_cap,
                            reserved,
                            Some(peer_id),
                            io_abort,
                            info_hash,
                            PeerLink { encrypted, utp },
                            dht_port_for(dht.as_ref(), private_torrent, addr),
                            Route::of(p2p_proxy.as_ref()),
                        )
                        .await;
                        queues.remove(addr);
                    } else {
                        if utp && (!private_torrent || tracker_authorized.contains(&addr)) {
                            enqueue_peer_candidate(
                                addr,
                                useful_peers.contains_key(&addr),
                                &mut queues,
                                &mut known_addrs,
                                &blocklist,
                            );
                        }
                        io_abort.abort();
                        let _ = cmd_tx.try_send(PeerCommand::Disconnect);
                    }
                }
                TorrentCommand::PauseIfHalted(ack)
                    if !halt_pause_is_due(
                        paused,
                        write_tasks.halted.is_some(),
                        upload_read_failures.load(Ordering::Relaxed),
                    ) =>
                {
                    let _ = ack.send(());
                }
                TorrentCommand::Pause(ack) | TorrentCommand::PauseIfHalted(ack) => {
                    generation.bump();
                    paused = true;
                    scan_hold.send_replace(true);
                    let mut stopping = std::mem::replace(&mut tracker_tasks, TrackerPollers::idle());
                    stopping.signal_shutdown(true);
                    let previous = tracker_stop.take();
                    let done = tracker_state.lock().begin_stop();
                    tracker_stop = Some(tokio::spawn(async move {
                        let _done = done;
                        if let Some(previous) = previous {
                            let _ = previous.await;
                        }
                        stopping.join().await;
                    }));
                    if let Some(handle) = dht_poll_handle.take() {
                        handle.abort();
                    }
                    while peer_addr_rx.try_recv().is_ok() {}
                    let mut paused_candidates = pause_teardown_live_peers(
                        &mut peers,
                        &mut useful_peers,
                        &mut piece_tracker,
                        &mut chunk_tracker,
                        &mut piece_assemblies,
                        &lengths,
                        pipeline_floor,
                        pipeline_cap,
                    );
                    paused_candidates.extend(pending_dials.drain().map(|(_, addr)| addr));
                    outbound_tasks.shutdown().await;
                    outbound_aborts.clear();
                    webseed_tasks.shutdown().await;
                    release_webseed_inflight(&mut webseed_inflight, &mut piece_tracker, &lengths);
                    for (_, cmd_tx, registry_addr, io_abort) in
                        peer_registry::drain_scope(torrent_id, &registry_scope)
                    {
                        paused_candidates.push(registry_addr);
                        abort_peer_io(io_abort.as_ref(), &cmd_tx);
                    }

                    for addr in paused_candidates {
                        if useful_peers.contains_key(&addr) {
                            queues.priority.push_back(addr);
                        } else {
                            queues.backlog.push_back(addr);
                        }
                    }
                    refresh_peer_queue_state(
                        &mut queues,
                        &peers,
                        &pending_dials,
                        &mut known_addrs,
                    );
                    pex_source.clear();
                    holepunch.clear();
                    {
                        let mut s = stats.lock();
                        s.live_mut().snapshot.peer_stats.live = 0;
                        s.clear_peers();
                    }
                    while let Some(result) = write_tasks.join_next().await {
                        match result {
                            Ok(vr) => {
                                if process_verify_result(
                                    vr,
                                    &lengths,
                                    &mut piece_tracker,
                                    &mut chunk_tracker,
                                    &mut peers,
                                    &storage,
                                    &stats,
                                    &mut piece_assemblies,
                                 &mut corruption, &blocklist,
                                    write_tasks.halted.is_some(),
                                )
                                .await
                                .is_some()
                                {
                                    recheck_on_resume = true;
                                }
                            }
                            Err(e) if !e.is_cancelled() => {
                                tracing::warn!("piece write/verify task failed during pause: {e}");
                            }
                            Err(_) => {}
                        }
                    }
                    if let Err(e) = storage.close_handles().await {
                        tracing::warn!("failed to close storage handles on pause: {e}");
                        recheck_on_resume = true;
                    }
                    sync_owned_files(&storage, &stats);
                    note_failed_flush(&storage, &stats);
                    let _ = ack.send(());
                }
                TorrentCommand::Unpause(ack) => {
                    paused = false;
                    scan_hold.send_replace(false);
                    write_tasks.resume();
                    stats.lock().clear_error();
                    upload_read_failures.store(0, Ordering::Relaxed);
                    {
                        let mut lifecycle = tracker_state.lock();
                        lifecycle.retry_failed_now();
                        lifecycle.announce_now(false);
                    }
                    if selection_error.take().is_some() {
                        let applied;
                        let flushed;
                        (only_files, applied, flushed) = select_files(
                            &storage,
                            requested_files.clone(),
                            &lengths,
                            &mut piece_tracker,
                            &mut chunk_tracker,
                            &mut piece_assemblies,
                            &stats,
                            scanning,
                            write_tasks.halted.is_some(),
                        )
                        .await;
                        *selection.lock() = selected_file_set(only_files.as_deref());
                        if let Err(e) = applied {
                            tracing::warn!("file selection for {info_hash}: {e}");
                            let error = format!("Could not prepare the selected files: {e}");
                            write_tasks.halt(error.clone());
                            {
                                let mut s = stats.lock();
                                s.set_error(error.clone(), true);
                                s.finished = false;
                            }
                            selection_error = Some(error);
                        }
                        if let Some(error) = flushed {
                            tracing::error!("torrent {info_hash}: downloading stopped: {error}");
                            write_tasks.halt(error);
                            recheck_on_resume = true;
                        }
                    }
                    if std::mem::take(&mut recheck_on_resume) {
                        tracing::info!("re-verifying the files of {info_hash}");
                        restart_verification(
                            &verifier,
                            &storage,
                            lengths,
                            only_files.as_deref(),
                            &stats,
                            &mut piece_tracker,
                            &mut chunk_tracker,
                            &mut piece_assemblies,
                            &mut scan_task,
                            &mut scan_rx,
                            scan_hold.subscribe(),
                            &selection,
                        )
                        .await;
                        scanning = true;
                    }
                    if !scanning {
                        if let Some(error) = finish_if_complete(
                            &storage,
                            &stats,
                            piece_tracker.is_complete(),
                            write_tasks.halted.is_some(),
                        )
                        .await
                        {
                            tracing::error!("torrent {info_hash}: downloading stopped: {error}");
                            write_tasks.halt(error);
                            recheck_on_resume = true;
                        }
                    }
                    if !scanning && tracker_tasks.is_empty() {
                        tracker_tasks = spawn_tracker_tier_pollers(
                            TrackerCtx {
                                proxy: p2p_proxy.clone(),
                                ..tracker_ctx.clone()
                            },
                            tracker_tiers.clone(),
                            &tracker_info_hashes,
                        );
                    }
                    if dht_poll_handle.is_none() {
                        if let Some(dht) = dht.clone() {
                            dht_poll_handle = Some(spawn_dht_poller(
                                dht,
                                announce_hashes.clone(),
                                listen_port,
                                Route::of(p2p_proxy.as_ref()),
                                peer_src_tx.clone(),
                                generation.clone(),
                                dht_pace.subscribe(),
                            ));
                        }
                    }
                    drain_backlog!();
                    let _ = ack.send(());
                }
                TorrentCommand::ReconfigureP2p { proxy, replace_proxy, dht: next_dht, ack } => {
                    generation.bump();
                    if replace_proxy {
                        p2p_proxy = proxy;
                    }
                    webseed_tasks.shutdown().await;
                    release_webseed_inflight(&mut webseed_inflight, &mut piece_tracker, &lengths);
                    if replace_proxy {
                        webseed_ctx = if !private_torrent && !init.meta.url_list.is_empty() {
                            build_webseed_client(p2p_proxy.as_ref()).ok().map(|client| {
                                WebSeedContext::new(
                                    client,
                                    init.meta.url_list.clone(),
                                    Arc::clone(&init.meta),
                                    Arc::clone(&storage),
                                    verifier.clone(),
                                    lengths,
                                    generation.clone(),
                                    recv_throttle.clone(),
                                )
                            })
                        } else {
                            None
                        };
                    }
                    if let Some(handle) = dht_poll_handle.take() {
                        handle.abort();
                    }
                    while peer_addr_rx.try_recv().is_ok() {}
                    if private_torrent {
                        if let Some(next_dht) = next_dht.as_ref() {
                            next_dht.set_private(info_hash, true);
                        }
                    }
                    dht = if private_torrent { None } else { next_dht };
                    if let Some(next_dht) = dht.clone() {
                        next_dht.set_private(info_hash, private_torrent);
                        if !paused {
                            dht_poll_handle = Some(spawn_dht_poller(
                                next_dht,
                                announce_hashes.clone(),
                                listen_port,
                                Route::of(p2p_proxy.as_ref()),
                                peer_src_tx.clone(),
                                generation.clone(),
                                dht_pace.subscribe(),
                            ));
                        }
                    }
                    if replace_proxy {
                        tracker_tasks.shutdown(false).await;
                        tracker_state.lock().retry_failed_now();
                        if !paused && !scanning {
                            tracker_tasks = spawn_tracker_tier_pollers(
                                TrackerCtx {
                                    proxy: p2p_proxy.clone(),
                                    ..tracker_ctx.clone()
                                },
                                tracker_tiers.clone(),
                                &tracker_info_hashes,
                            );
                        }
                    }
                    let _ = ack.send(());
                }
                TorrentCommand::SetOnlyFiles { files, ack } => {
                    requested_files = files.clone();
                    let applied;
                    let flushed;
                    (only_files, applied, flushed) = select_files(
                        &storage,
                        files,
                        &lengths,
                        &mut piece_tracker,
                        &mut chunk_tracker,
                        &mut piece_assemblies,
                        &stats,
                        scanning,
                        write_tasks.halted.is_some(),
                    )
                    .await;
                    *selection.lock() = selected_file_set(only_files.as_deref());
                    if applied.is_ok() {
                        selection_error = None;
                    }
                    if let Some(error) = flushed {
                        tracing::error!("torrent {info_hash}: downloading stopped: {error}");
                        write_tasks.halt(error);
                        recheck_on_resume = true;
                    }
                    for peer in peers.values_mut() {
                        refresh_peer_needs(peer, &piece_tracker, &lengths);
                    }
                    let _ = ack.send(applied);
                }
                TorrentCommand::AddTrackers { urls, ack } => {
                    let new_urls = if private_torrent {
                        Vec::new()
                    } else {
                        normalize_tracker_urls(urls, &tracker_urls)
                    };
                    let added = new_urls.len();
                    for url in &new_urls {
                        tracker_urls.push(url.clone());
                    }
                    if !new_urls.is_empty() {
                        tracker_tiers.push(new_urls.clone());
                        tracker_state.lock().append_tier(&new_urls);
                        if tracker_tasks.is_empty() && !(paused || scanning) {
                            tracker_tasks = spawn_tracker_tier_pollers(
                                TrackerCtx {
                                    proxy: p2p_proxy.clone(),
                                    ..tracker_ctx.clone()
                                },
                                tracker_tiers.clone(),
                                &tracker_info_hashes,
                            );
                        }
                    }
                    let _ = ack.send(added);
                }
                TorrentCommand::ApplyBlocklist { ack } => {
                    let (disconnected, removed) = apply_blocklist_to_torrent(
                        &blocklist,
                        &mut peers,
                        &mut pending_dials,
                        &mut outbound_aborts,
                        &mut known_addrs,
                        &mut queues,
                        &mut useful_peers,
                        &mut pex_source,
                        &mut holepunch,
                        &mut piece_tracker,
                        &mut chunk_tracker,
                        &mut piece_assemblies,
                        &lengths,
                        torrent_id,
                        &registry_scope,
                    );
                    choke_dirty = true;
                    let _ = ack.send((disconnected, removed));
                }
                TorrentCommand::Pieces(ack) => {
                    let _ = ack.send(piece_tracker.bitfield());
                }
                TorrentCommand::FileStamps(ack) => {
                    let stamps = if scanning
                        || write_tasks.halted.is_some()
                        || !write_tasks.is_empty()
                        || !has_every_piece(&piece_tracker, &lengths)
                    {
                        None
                    } else {
                        stamp_complete_files(&storage, info).await
                    };
                    sync_owned_files(&storage, &stats);
                    note_failed_flush(&storage, &stats);
                    let _ = ack.send(stamps);
                }
                TorrentCommand::Stop { record, ack } => {
                    storage.invalidate_read_cache();
                    generation.bump();
                    break 'torrent Ending::Stopped { record, ack }
                },
                TorrentCommand::Remove(ack, done) => {
                    removal = Some(done);
                    storage.invalidate_read_cache();
                    generation.bump();
                    break 'torrent Ending::Removed(ack)
                },
                }
            },
            Some(envelope) = peer_addr_rx.recv() => {
                if !generation.is_current(envelope.generation) {
                    continue;
                }
                let PeerCandidate { addr, source } = envelope.candidate;
                if envelope.mse_first {
                    if mse_first_addrs.len() >= MAX_MSE_FIRST_ADDRS {
                        mse_first_addrs.clear();
                    }
                    mse_first_addrs.insert(addr);
                }
                if private_torrent && source == PeerSource::Tracker {
                    authorize_tracker_peer(&mut tracker_authorized, &known_addrs, addr);
                }
                if !peer_source_allowed(private_torrent, source, addr, &tracker_authorized) {
                    continue;
                }
                let known_useful = useful_peers.contains_key(&addr);
                if queue_sourced_candidate(
                    addr,
                    source,
                    known_useful,
                    &mut queues,
                    &mut known_addrs,
                    &blocklist,
                ) && !paused {
                    drain_backlog!();
                }
            }
            Some(tier_ack) = tracker_tier_rx.recv(), if private_torrent => {
                generation.bump();
                tracker_authorized.clear();
                while peer_addr_rx.try_recv().is_ok() {}
                queues.priority.clear();
                queues.backlog.clear();
                queues.dial_retries.clear();
                queues.useful_redials.clear();
                for (pid, addr) in pending_dials.drain() {
                    if let Some(abort) = outbound_aborts.remove(&pid) {
                        abort.abort();
                    }
                    known_addrs.remove(&addr);
                }
                for peer in peers.values() {
                    abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
                }
                let _ = tier_ack.send(());
            }
            found = recv_scan_batch(&mut scan_rx) => {
                match found {
                    Some(found) => {
                        let mut newly_local = Vec::with_capacity(found.len());
                        let mut completed_files = Vec::new();
                        {
                            let mut s = stats.lock();
                            for index in found {
                                let Ok(vpi) = lengths.validate_piece(index) else {
                                    continue;
                                };
                                if mark_verified_piece_local(&mut piece_tracker, vpi) {
                                    completed_files.extend(add_piece_progress(
                                        &mut s,
                                        &lengths,
                                        storage.layout(),
                                        vpi,
                                    ));
                                    newly_local.push(index);
                                }
                            }
                            s.left_bytes = piece_tracker.bytes_left();
                        }
                        storage.files_completed(&completed_files).await;
                        if !peers.is_empty() {
                            for index in newly_local {
                                broadcast_have(&mut peers, index);
                            }
                        }
                    }
                    None => {
                        scan_rx = None;
                        let prepared = match scan_task.take() {
                            Some(task) => task.await.map_err(|e| {
                                tracing::warn!("file check for {info_hash} failed: {e}");
                            }).ok(),
                            None => None,
                        };
                        if let Some((used, result)) = prepared {
                            if used != selected_file_set(only_files.as_deref()) {
                                let (tx, rx) = mpsc::channel(1);
                                scan_rx = Some(rx);
                                let storage = Arc::clone(&storage);
                                let selection = Arc::clone(&selection);
                                let hold = scan_hold.subscribe();
                                let only_empty = has_every_piece(&piece_tracker, &lengths);
                                scan_task = Some(tokio::spawn(async move {
                                    let prepared =
                                        prepare_files(&storage, &selection, only_empty, hold).await;
                                    drop(tx);
                                    prepared
                                }));
                                continue;
                            }
                            if let Err(e) = result {
                                tracing::warn!("preallocate failed for {info_hash}: {e}");
                                if let StorageError::Io(ref io_err) = e {
                                    if matches!(
                                        io_err.kind(),
                                        std::io::ErrorKind::AlreadyExists
                                            | std::io::ErrorKind::InvalidInput
                                    ) {
                                        let msg =
                                            format!("Could not prepare download files: {io_err}");
                                        stats.lock().error = Some(msg.clone());
                                        write_tasks.halt(msg);
                                    }
                                }
                            }
                        }
                        scanning = false;
                        stats.lock().left_bytes = piece_tracker.bytes_left();
                        sync_owned_files(&storage, &stats);
                        note_failed_flush(&storage, &stats);
                        if let Some(error) = finish_if_complete(
                            &storage,
                            &stats,
                            piece_tracker.is_complete(),
                            write_tasks.halted.is_some(),
                        )
                        .await
                        {
                            tracing::error!("torrent {info_hash}: downloading stopped: {error}");
                            write_tasks.halt(error);
                            recheck_on_resume = true;
                        }
                        // After the finished flag, or a poll in between would miss it
                        stats.lock().file_scan = FileScan::Done;
                        piece_tracker.refresh_order();
                        for peer in peers.values_mut() {
                            refresh_peer_needs(peer, &piece_tracker, &lengths);
                        }
                        if !paused {
                            if tracker_tasks.is_empty() {
                                tracker_tasks = spawn_tracker_tier_pollers(
                                    TrackerCtx {
                                        proxy: p2p_proxy.clone(),
                                        ..tracker_ctx.clone()
                                    },
                                    tracker_tiers.clone(),
                                    &tracker_info_hashes,
                                );
                            }
                            drain_backlog!();
                        }
                    }
                }
            }
            Some((first_pid, first_ev)) = peer_event_rx.recv() => {
                let mut kicked: Vec<u32> = Vec::new();
                let mut slots_dirty = false;
                let mut current = Some((first_pid, first_ev));
                let mut batch_count = 0usize;
                while let Some((pid, ev)) = current {
                    let kick = process_peer_event(
                        &torrent_ctx,
                        pid,
                        ev,
                        paused,
                        SwarmRefs {
                            peers: &mut peers,
                            piece_tracker: &mut piece_tracker,
                            chunk_tracker: &mut chunk_tracker,
                            piece_assemblies: &mut piece_assemblies,
                            bytes_this_tick: &mut bytes_this_tick,
                            write_tasks: &mut write_tasks,
                            pending_dials: &mut pending_dials,
                            outbound_aborts: &mut outbound_aborts,
                            known_addrs: &mut known_addrs,
                            queues: &mut queues,
                            useful_peers: &mut useful_peers,
                            dial_failures: &mut dial_failures,
                            pex_source: &mut pex_source,
                            holepunch: &mut holepunch,
                            ip_budgets: &mut ip_budgets,
                            choke_dirty: &mut slots_dirty,
                        },
                        dht.as_ref(),
                        &tracker_authorized,
                        Route::of(p2p_proxy.as_ref()),
                    ).await;
                    if kick && !kicked.contains(&pid) {
                        kicked.push(pid);
                    }
                    batch_count += 1;
                    if batch_count >= 64 {
                        break;
                    }
                    current = peer_event_rx.try_recv().ok();
                }
                if slots_dirty && !paused {
                    choke_dirty = true;
                    fill_choke_slots(&mut peers, piece_tracker.is_complete(), optimistic_pid);
                }
                if !kicked.is_empty() && !(paused || scanning) && !write_tasks.is_full() {
                    let mut load = RequestLoad::measure(&peers);
                    for pid in kicked {
                        drive_peer_with(
                            pid,
                            &mut peers,
                            &mut piece_tracker,
                            &mut chunk_tracker,
                            &webseed_inflight,
                            &mut load,
                        );
                    }
                }
            }
            result = webseed_tasks.join_next(), if !webseed_tasks.is_empty() => {
                match result {
                    Some(Ok(batch)) => {
                        if !generation.is_current(batch.generation) {
                            continue;
                        }
                        for vr in batch.pieces {
                            webseed_inflight.remove(&vr.piece_index);
                            if vr.verify_ok && vr.write_error.is_none() {
                                if let Ok(vpi) = lengths.validate_piece(vr.piece_index) {
                                    bytes_this_tick.0 += u64::from(lengths.piece_length_of(vpi));
                                }
                            }
                            if let Some(halt) = write_tasks.record_write(&vr) {
                                tracing::error!("torrent {info_hash}: downloading stopped: {}", halt.error);
                                stats.lock().set_error(halt.error, halt.storage);
                            }
                            if let Some(error) = process_verify_result(
                                vr, &lengths, &mut piece_tracker,
                                &mut chunk_tracker, &mut peers, &storage, &stats,
                                &mut piece_assemblies,
                             &mut corruption, &blocklist,
                                write_tasks.halted.is_some(),
                            ).await {
                                tracing::error!("torrent {info_hash}: downloading stopped: {error}");
                                write_tasks.halt(error);
                                recheck_on_resume = true;
                            }
                        }
                        if !(paused || scanning) {
                            if !write_tasks.is_full() {
                                drive_requests(&mut peers, &mut piece_tracker, &mut chunk_tracker, &webseed_inflight);
                            }
                            if let Some(ctx) = webseed_ctx.as_ref() {
                                schedule_webseed_workers(
                                    &mut webseed_tasks,
                                    &mut webseed_inflight,
                                    &mut piece_tracker,
                                    &chunk_tracker,
                                    ctx,
                                    write_tasks.halted.is_some(),
                                );
                            }
                        }
                    }
                    Some(Err(e)) if !e.is_cancelled() => {
                        tracing::warn!("WebSeed worker failed: {e}");
                    }
                    Some(Err(_)) | None => {}
                }
            }
            result = write_tasks.join_next(), if !write_tasks.is_empty() => {
                let mut next = result;
                let mut verified_any = false;
                while let Some(result) = next {
                    match result {
                        Ok(vr) => {
                            if let Some(halt) = write_tasks.record_write(&vr) {
                                tracing::error!("torrent {info_hash}: downloading stopped: {}", halt.error);
                                stats.lock().set_error(halt.error, halt.storage);
                            }
                            if let Some(error) = process_verify_result(
                                vr, &lengths, &mut piece_tracker,
                                &mut chunk_tracker, &mut peers, &storage, &stats,
                                &mut piece_assemblies,
                             &mut corruption, &blocklist,
                                write_tasks.halted.is_some(),
                            ).await {
                                tracing::error!("torrent {info_hash}: downloading stopped: {error}");
                                write_tasks.halt(error);
                                recheck_on_resume = true;
                            }
                            verified_any = true;
                        }
                        Err(e) if !e.is_cancelled() => {
                            tracing::warn!("piece write/verify task failed: {e}");
                        }
                        Err(_) => {}
                    }
                    next = write_tasks.try_join_next();
                }
                if verified_any && !(paused || scanning) && !write_tasks.is_full() {
                    drive_requests(&mut peers, &mut piece_tracker, &mut chunk_tracker, &webseed_inflight);
                }
            }
            result = outbound_tasks.join_next(), if !outbound_tasks.is_empty() => {
                if let Some(Err(e)) = result {
                    if !e.is_cancelled() {
                        tracing::warn!("outbound peer task failed: {e}");
                    }
                }
                if !paused {
                    drain_backlog!();
                }
            }
            _ = tick.tick() => {
                let now = Instant::now();
                storage.trim_read_cache();
                let ban_revision = blocklist.read().ban_revision();
                if ban_revision != seen_ban_revision {
                    seen_ban_revision = ban_revision;
                    let list = blocklist.read();
                    for peer in peers.values() {
                        if list.contains(peer.addr.ip()) {
                            abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
                        }
                    }
                }
                let awake = now.duration_since(last_tick);
                let dt = awake.as_secs_f32().max(0.001);
                last_tick = now;
                if let Some(slept) = sleep_watch.observe(SystemTime::now(), awake) {
                    let delay = Duration::from_secs(rand::rng().random_range(10..=40));
                    tracker_state.lock().advance(slept, delay);
                    let resume_at = tokio::time::Instant::now() + delay;
                    dht_pace.send_modify(|pace| pace.resume_at = Some(resume_at));
                }
                if now.duration_since(last_keepalive) >= Duration::from_secs(90) {
                    last_keepalive = now;
                    for p in peers.values() {
                        let _ = p.cmd_tx.try_send(PeerCommand::Send(Message::KeepAlive));
                    }
                }
                let queued_chunks: usize = peers.values().map(|p| p.outstanding.len()).sum();
                let request_timeout = request_timeout_for(
                    tightest(
                        recv_throttle.global().limit_bps(),
                        recv_throttle.task().limit_bps(),
                    ),
                    queued_chunks,
                );
                let reclaimed_requests = reclaim_overdue_requests(
                    &mut peers,
                    &mut piece_tracker,
                    &mut chunk_tracker,
                    now,
                    request_timeout,
                    (pipeline_floor, pipeline_cap),
                );
                {
                    let mut to_evict: Vec<u32> = Vec::new();
                    let mut recycled: HashSet<u32> = HashSet::new();
                    for (&pid, p) in peers.iter() {
                        if now.duration_since(p.last_recv) > PEER_IDLE_TIMEOUT {
                            to_evict.push(pid);
                            continue;
                        }
                        if let Some(snub_at) = p.snub_since {
                            if now.duration_since(snub_at) > SNUB_EVICTION_TIMEOUT {
                                to_evict.push(pid);
                            }
                        }
                    }
                    for pid in inbound_evictions.drain(..) {
                        if peers.contains_key(&pid) && !to_evict.contains(&pid) {
                            recycled.insert(pid);
                            to_evict.push(pid);
                        }
                    }
                    if now.duration_since(last_quality_pass) >= PEER_QUALITY_INTERVAL {
                        last_quality_pass = now;
                        let candidates_waiting =
                            !queues.priority.is_empty() || !queues.backlog.is_empty();
                        if candidates_waiting && peers.len() * 10 >= max_peers * 9 {
                            let scope = RecycleScope {
                                complete: piece_tracker.is_complete(),
                                now,
                                total_pieces: lengths.total_pieces() as usize,
                                ranker: &PeerRanker::observed(Route::of(p2p_proxy.as_ref()), listen_port),
                            };
                            for pid in redundant_peers(&peers, scope, MAX_QUALITY_EVICTIONS) {
                                if !to_evict.contains(&pid) {
                                    recycled.insert(pid);
                                    to_evict.push(pid);
                                }
                            }
                        }
                    }
                    let mut evicted_any = false;
                    for pid in to_evict {
                        if let Some(p) = peers.remove(&pid) {
                            evicted_any = true;
                            if let Some(dial_addr) = p.listen_addr {
                                if p.downloaded_total > 0 {
                                    remember_useful_peer(
                                        &mut useful_peers,
                                        dial_addr,
                                        p.max_outstanding.clamp(pipeline_floor, pipeline_cap),
                                    );
                                }
                                let known_useful = useful_peers.contains_key(&dial_addr);
                                let idle = p.downloaded_total == 0
                                    && p.uploaded_total.load(Ordering::Relaxed) == 0;
                                let mut failures = if idle {
                                    bump_dial_failures(&mut dial_failures, dial_addr)
                                } else {
                                    0
                                };
                                if recycled.contains(&pid) {
                                    failures = failures.max(2);
                                }
                                if known_useful || failures < MAX_DIAL_FAILURES {
                                    let starved = peers.is_empty() && !stats.lock().finished;
                                    schedule_peer_retry(
                                        dial_addr,
                                        known_useful,
                                        retry_failures(known_useful, starved, failures),
                                        &mut queues,
                                    );
                                }
                            }
                            pex_source.retain(|_, relay| *relay != pid);
                            holepunch.drop_relay(pid);
                            holepunch.forget(&p.addr);
                            abort_peer_io(p.io_abort.as_ref(), &p.cmd_tx);
                            release_peer_scheduler_state(
                                pid,
                                &p.bitfield,
                                &mut piece_tracker,
                                &mut chunk_tracker,
                                &mut piece_assemblies,
                                &lengths,
                            );
                            choke_dirty = true;
                        }
                    }
                    if evicted_any {
                        refresh_peer_queue_state(
                            &mut queues,
                            &peers,
                            &pending_dials,
                            &mut known_addrs,
                        );
                    }
                }
                let finished_now = stats.lock().finished;
                if finished_now != last_finished {
                    last_finished = finished_now;
                    upload_only_flag.store(finished_now, Ordering::Relaxed);
                    if finished_now {
                        tracker_state.lock().announce_now(true);
                    }
                    for p in peers.values().filter(|p| p.ext_seen) {
                        let _ = p.cmd_tx.try_send(PeerCommand::Send(Message::Extended {
                            ext_id: EXT_HANDSHAKE_ID,
                            payload: our_ext.build(p.addr.ip(), Some(finished_now)).encode(),
                        }));
                    }
                }
                let relaxed = finished_now || peers.len() * 2 >= max_peers;
                dht_pace.send_if_modified(|pace| {
                    std::mem::replace(&mut pace.relaxed, relaxed) != relaxed
                });
                for p in peers.values_mut() {
                    if !p.pending_haves.is_empty() {
                        flush_pending_haves(p);
                    }
                    flush_owed_rejects(p);
                }
                let full_choke_eval = now.duration_since(last_choke_eval) >= CHOKE_EVAL_INTERVAL;
                if choke_dirty || full_choke_eval {
                    choke_dirty = false;
                    let optimistic_lost = optimistic_pid
                        .is_some_and(|pid| !peers.get(&pid).is_some_and(|p| p.peer_interested));
                    if optimistic_lost
                        || (full_choke_eval
                            && now.duration_since(last_optimistic_rotate)
                                >= OPTIMISTIC_ROTATE_INTERVAL)
                    {
                        last_optimistic_rotate = now;
                        optimistic_pid = choose_optimistic(&mut peers, optimistic_pid);
                    }
                    if full_choke_eval {
                        last_choke_eval = now;
                        run_choke_eval(
                            &mut peers,
                            piece_tracker.is_complete(),
                            optimistic_pid,
                            true,
                        );
                    } else {
                        fill_choke_slots(&mut peers, piece_tracker.is_complete(), optimistic_pid);
                    }
                }
                if !private_torrent && now.duration_since(last_pex) >= PEX_INTERVAL {
                    last_pex = now;
                    holepunch.prune(now);
                    ip_budgets.prune(now);
                    send_pex_updates(&mut peers, lengths.total_pieces() as usize);
                }
                let peer_snaps = if now.duration_since(last_peer_snapshot) >= PEER_SNAPSHOT_INTERVAL {
                    let dt = now.duration_since(last_peer_snapshot).as_secs_f64().max(0.001);
                    last_peer_snapshot = now;
                    let total_pieces = lengths.total_pieces() as usize;
                    for p in peers.values_mut() {
                        let uploaded = p.uploaded_total.load(Ordering::Relaxed);
                        p.dl_speed = ((p.downloaded_total.saturating_sub(p.last_snap_downloaded))
                            as f64
                            / dt) as u64;
                        p.up_speed =
                            ((uploaded.saturating_sub(p.last_snap_uploaded)) as f64 / dt) as u64;
                        p.last_snap_downloaded = p.downloaded_total;
                        p.last_snap_uploaded = uploaded;
                    }
                    Some(
                        peers
                            .values()
                            .map(|p| {
                                let seeder = peer_bitfield_is_full(&p.bitfield, total_pieces);
                                stats::PeerSnapshot {
                                    addr: p.addr,
                                    bitfield: Arc::<[u8]>::from(p.bitfield.as_slice()),
                                    am_choking: p.am_choking,
                                    am_interested: p.am_interested,
                                    peer_choking: p.peer_choking,
                                    peer_interested: p.peer_interested,
                                    seeder,
                                    peer_id: p.peer_id.map(|id| id.0),
                                    client: p.client.clone().or_else(|| {
                                        p.peer_id.and_then(|id| {
                                            crate::core::peer_id::client_name_from_peer_id(&id.0)
                                        })
                                    }),
                                    downloaded: p.downloaded_total,
                                    uploaded: p.uploaded_total.load(Ordering::Relaxed),
                                    dl_speed: p.dl_speed,
                                    up_speed: p.up_speed,
                                    incoming: !p.outbound,
                                    snubbed: p.snubbing,
                                    progress: peer_bitfield_progress(&p.bitfield, total_pieces),
                                    optimistic_unchoke: p.optimistic_unchoke,
                                }
                            })
                            .collect(),
                    )
                } else {
                    None
                };
                sync_owned_files(&storage, &stats);
                note_failed_flush(&storage, &stats);
                {
                    let mut s = stats.lock();
                    let upload_dt = upload_tick.swap(0, Ordering::Relaxed);
                    bytes_this_tick.1 = upload_dt;
                    s.session_downloaded = s.session_downloaded.saturating_add(bytes_this_tick.0);
                    s.live_mut().update(bytes_this_tick.0, bytes_this_tick.1, dt);
                    s.live_mut().snapshot.peer_stats.live = peers.len() as u32;
                    if let Some(peer_snaps) = peer_snaps {
                        s.set_peers(peer_snaps);
                    }
                }
                if tracing::enabled!(target: "diag", tracing::Level::DEBUG) {
                    let active_request_peers = peers
                        .values()
                        .filter(|peer| request_peer_eligible(peer))
                        .count();
                    let RequestLoad {
                        demand,
                        outstanding: outstanding_requests,
                    } = RequestLoad::measure(&peers);
                    let snubbed_peers = peers.values().filter(|peer| peer.snubbing).count();
                    let max_pipeline = peers
                        .values()
                        .map(|peer| peer.max_outstanding)
                        .max()
                        .unwrap_or(0);
                    let max_effective_pipeline = peers
                        .values()
                        .filter(|peer| request_peer_eligible(peer))
                        .map(|peer| effective_request_limit(peer.max_outstanding, demand))
                        .max()
                        .unwrap_or(0);
                    tracing::debug!(
                        target: "diag",
                        "TICK summary peers={} pending_dials={} known={} backlog={} endgame={} dl_bytes_tick={} ul_bytes_tick={} pending_chunks={} outstanding_requests={} active_request_peers={} snubbed_peers={} max_pipeline={} max_effective_pipeline={} reclaimed_requests={} request_budget={} dt_ms={:.0}",
                        peers.len(),
                        pending_dials.len(),
                        known_addrs.len(),
                        queues.backlog.len(),
                        chunk_tracker.endgame(),
                        bytes_this_tick.0,
                        bytes_this_tick.1,
                        chunk_tracker.pending_chunks(),
                        outstanding_requests,
                        active_request_peers,
                        snubbed_peers,
                        max_pipeline,
                        max_effective_pipeline,
                        reclaimed_requests,
                        TORRENT_REQUEST_BUDGET,
                        f64::from(dt) * 1000.0
                    );
                }
                bytes_this_tick = (0, 0);
                if !paused {
                    drain_backlog!();
                }
                if !(paused || scanning) {
                    piece_tracker.refresh_order();
                    if !write_tasks.is_full() {
                        drive_requests(&mut peers, &mut piece_tracker, &mut chunk_tracker, &webseed_inflight);
                    }
                    if let Some(ctx) = webseed_ctx.as_ref() {
                        schedule_webseed_workers(
                            &mut webseed_tasks,
                            &mut webseed_inflight,
                            &mut piece_tracker,
                            &chunk_tracker,
                            ctx,
                            write_tasks.halted.is_some(),
                        );
                    }
                }
                if slow_tick.is_none() {
                    slow_tick = quiet_tick!();
                    if let Some(period) = slow_tick {
                        tick = interval_at(tokio::time::Instant::now() + period, period);
                        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
                        let mut s = stats.lock();
                        s.live = Some(LiveStats::default());
                        s.clear_peers();
                        drop(s);
                        if paused {
                            storage.invalidate_read_cache();
                        }
                    }
                }
            }
        }
    };

    if let Some(handle) = dht_poll_handle.take() {
        handle.abort();
    }
    if let Some(task) = scan_task.take() {
        task.abort();
        let _ = task.await;
        storage.stop_preparing().await;
    }

    for (pid, peer) in peers.drain() {
        abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
        release_peer_scheduler_state(
            pid,
            &peer.bitfield,
            &mut piece_tracker,
            &mut chunk_tracker,
            &mut piece_assemblies,
            &lengths,
        );
    }

    outbound_tasks.shutdown().await;
    webseed_tasks.shutdown().await;
    webseed_inflight.clear();
    for (_, cmd_tx, _, io_abort) in peer_registry::drain_scope(torrent_id, &registry_scope) {
        abort_peer_io(io_abort.as_ref(), &cmd_tx);
    }
    pending_dials.clear();

    queues.priority.clear();
    queues.backlog.clear();
    queues.dial_retries.clear();
    queues.useful_redials.clear();
    useful_peers.clear();
    known_addrs.clear();
    pex_source.clear();
    holepunch.clear();

    let wants_record = matches!(ending, Ending::Stopped { record: true, .. });
    let finish_files = async {
        while let Some(result) = write_tasks.join_next().await {
            match result {
                Ok(vr) => {
                    if let Some(error) = process_verify_result(
                        vr,
                        &lengths,
                        &mut piece_tracker,
                        &mut chunk_tracker,
                        &mut peers,
                        &storage,
                        &stats,
                        &mut piece_assemblies,
                        &mut corruption,
                        &blocklist,
                        write_tasks.halted.is_some(),
                    )
                    .await
                    {
                        tracing::warn!("torrent {info_hash} at shutdown: {error}");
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
        let settled =
            !recheck_on_resume && write_tasks.halted.is_none() && !storage.flush_has_failed();
        if wants_record && settled {
            resume_record(&storage, &lengths, piece_tracker.bitfield()).await
        } else {
            None
        }
    };
    let previous_stop = tracker_stop.take();
    let stop_trackers = async move {
        let pending_stop = async {
            if let Some(stopping) = previous_stop {
                let _ = stopping.await;
            }
        };
        tokio::join!(tracker_tasks.shutdown(true), pending_stop);
    };
    // A tracker that does not answer may use up the time there is for a quit
    let record = if let Some(done) = removal {
        tokio::spawn(async move {
            let _done = done;
            stop_trackers.await;
        });
        finish_files.await
    } else {
        tokio::join!(finish_files, stop_trackers).0
    };
    sync_owned_files(&storage, &stats);
    note_failed_flush(&storage, &stats);
    {
        let mut stats = stats.lock();
        stats.live_mut().snapshot.peer_stats.live = 0;
        stats.clear_peers();
    }
    match ending {
        Ending::Dropped => {}
        Ending::Stopped { ack, .. } => {
            let _ = ack.send(record);
        }
        Ending::Removed(ack) => {
            let _ = ack.send(());
        }
    }
}
