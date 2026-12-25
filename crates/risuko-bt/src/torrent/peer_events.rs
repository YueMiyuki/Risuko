use super::*;

pub(super) struct SwarmRefs<'a> {
    pub(super) peers: &'a mut HashMap<u32, Peer>,
    pub(super) piece_tracker: &'a mut PieceTracker,
    pub(super) chunk_tracker: &'a mut ChunkTracker,
    pub(super) piece_assemblies: &'a mut HashMap<u32, PieceAssembly>,
    pub(super) bytes_this_tick: &'a mut (u64, u64),
    pub(super) write_tasks: &'a mut DiskQueue,
    pub(super) pending_dials: &'a mut HashMap<u32, SocketAddr>,
    pub(super) outbound_aborts: &'a mut HashMap<u32, AbortHandle>,
    pub(super) known_addrs: &'a mut HashSet<SocketAddr>,
    pub(super) queues: &'a mut PeerQueues,
    pub(super) useful_peers: &'a mut HashMap<SocketAddr, usize>,
    pub(super) dial_failures: &'a mut HashMap<SocketAddr, u8>,
    pub(super) pex_source: &'a mut HashMap<SocketAddr, u32>,
    pub(super) holepunch: &'a mut HolepunchState,
    pub(super) ip_budgets: &'a mut IpBudgets,
    pub(super) choke_dirty: &'a mut bool,
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn process_peer_event(
    ctx: &TorrentCtx<'_>,
    pid: u32,
    ev: PeerEvent,
    paused: bool,
    swarm: SwarmRefs<'_>,
    dht: Option<&Arc<crate::dht::Dht>>,
    tracker_authorized: &HashSet<SocketAddr>,
    address_route: Route,
) -> bool {
    let SwarmRefs {
        peers,
        piece_tracker,
        chunk_tracker,
        piece_assemblies,
        bytes_this_tick,
        write_tasks,
        pending_dials,
        outbound_aborts,
        known_addrs,
        queues,
        useful_peers,
        dial_failures,
        pex_source,
        holepunch,
        ip_budgets,
        choke_dirty,
    } = swarm;
    let TorrentCtx {
        torrent_id,
        info_hash,
        private_torrent,
        our_peer_id,
        registry_scope,
        lengths,
        storage,
        stats,
        upload_tick,
        upload_read_failures,
        peer_src_tx,
        generation,
        verifier,
        failed_copies,
        info_bytes,
        hash_tables,
        leaf_pool,
        pipeline_floor,
        pipeline_cap,
        max_peers,
        upload_limiter,
        blocklist,
        listen_port,
    } = *ctx;
    if paused {
        match ev {
            PeerEvent::Handshook { .. } => {
                pending_dials.remove(&pid);
                cancel_peer_io(pid, None, outbound_aborts, torrent_id, registry_scope);
            }
            PeerEvent::Disconnected { .. } => {
                pending_dials.remove(&pid);
                outbound_aborts.remove(&pid);
                peer_registry::remove(torrent_id, pid, registry_scope);
            }
            PeerEvent::Message(_) => {}
        }
        return false;
    }

    let mut kick = false;
    match ev {
        PeerEvent::Handshook {
            encrypted,
            reserved,
            peer_id,
            utp,
            ..
        } => {
            if !peers.contains_key(&pid) {
                if let Some(peer_registry::PeerLane {
                    tx: cmd_tx,
                    piece_tx,
                    addr: registry_addr,
                    io_abort,
                    route,
                }) = peer_registry::take_with_lane(torrent_id, pid, registry_scope)
                {
                    let addr = pending_dials.remove(&pid).unwrap_or(registry_addr);

                    if blocklist.read().contains(addr.ip())
                        || (private_torrent && !tracker_authorized.contains(&addr))
                    {
                        reject_handshook_peer(
                            pid,
                            &cmd_tx,
                            io_abort,
                            outbound_aborts,
                            torrent_id,
                            registry_scope,
                        );
                        known_addrs.remove(&addr);
                        return false;
                    }

                    let mut replaced = 0usize;
                    match resolve_duplicate(peers, addr.ip(), Some(peer_id), our_peer_id, true) {
                        DuplicateAction::Keep => {}
                        DuplicateAction::RejectNew => {
                            reject_handshook_peer(
                                pid,
                                &cmd_tx,
                                io_abort,
                                outbound_aborts,
                                torrent_id,
                                registry_scope,
                            );
                            if !peers.values().any(|p| p.has_addr(addr)) {
                                known_addrs.remove(&addr);
                            }
                            return false;
                        }
                        DuplicateAction::ReplaceOld(old) => {
                            for old_pid in old {
                                if let Some(old_peer) = peers.get(&old_pid) {
                                    abort_peer_io(old_peer.io_abort.as_ref(), &old_peer.cmd_tx);
                                    replaced += 1;
                                }
                            }
                        }
                    }

                    if peers.len().saturating_sub(replaced) >= max_peers {
                        let known_useful = useful_peers.contains_key(&addr);
                        schedule_peer_retry(addr, known_useful, 0, queues);
                        reject_handshook_peer(
                            pid,
                            &cmd_tx,
                            io_abort,
                            outbound_aborts,
                            torrent_id,
                            registry_scope,
                        );
                        refresh_peer_queue_state(queues, peers, pending_dials, known_addrs);
                        tracing::debug!(
                            "peer {addr} handshook after cap {max_peers} filled; scheduled retry"
                        );
                        return false;
                    }
                    let initial_window = useful_peers
                        .get(&addr)
                        .copied()
                        .unwrap_or(pipeline_floor)
                        .clamp(pipeline_floor, pipeline_cap);
                    if initial_window > pipeline_floor {
                        tracing::debug!(
                            target: "diag",
                            "pipeline RESUME pid={pid} addr={addr} {pipeline_floor}->{initial_window}"
                        );
                    }
                    tracing::debug!(
                        "peer connected: {addr} (encrypted={encrypted}, peers={}/{max_peers})",
                        peers.len() + 1
                    );
                    let supports_fast = fast_bit(&reserved);
                    let mut peer = Peer::connected(
                        addr,
                        cmd_tx.clone(),
                        lengths.piece_bitfield_bytes(),
                        initial_window,
                        pipeline_cap,
                        true,
                        supports_fast,
                        Some(peer_id),
                    );
                    peer.io_abort = io_abort;
                    peer.piece_tx = piece_tx;
                    peer.link = PeerLink { encrypted, utp };
                    peer.route = route;
                    peers.insert(pid, peer);
                    greet_peer(
                        peers,
                        pid,
                        piece_tracker,
                        lengths,
                        &info_hash,
                        &reserved,
                        dht_port_for(dht, private_torrent, addr),
                    );
                }
            }
        }
        PeerEvent::Message(msg) => {
            let Some(peer) = peers.get_mut(&pid) else {
                return false;
            };
            peer.last_recv = Instant::now();
            match &msg {
                Message::Piece { index, begin, data } => tracing::trace!(
                    target: "diag",
                    "RX {} Piece(i={index} b={begin} len={}) am_interested={} peer_choking={} am_choking={}",
                    peer.addr,
                    data.len(),
                    peer.am_interested,
                    peer.peer_choking,
                    peer.am_choking
                ),
                _ if tracing::enabled!(target: "diag", tracing::Level::DEBUG) => {
                    let kind = match &msg {
                        Message::Have { piece_index } => format!("Have({piece_index})"),
                        Message::Bitfield(b) => {
                            let set: u32 = b.iter().map(|x| x.count_ones()).sum();
                            format!("Bitfield(len={} set_bits={})", b.len(), set)
                        }
                        Message::Unknown { id, payload } => {
                            format!("Unknown(id={id} len={})", payload.len())
                        }
                        other => format!("{other:?}"),
                    };
                    tracing::debug!(
                        target: "diag",
                        "RX {} {kind} am_interested={} peer_choking={} am_choking={}",
                        peer.addr, peer.am_interested, peer.peer_choking, peer.am_choking
                    );
                }
                _ => {}
            }
            match msg {
                Message::Choke => {
                    peer.peer_choking = true;
                    peer.delivered_since_growth = 0;
                    if !peer.supports_fast {
                        release_choked_requests(pid, peer, piece_tracker, chunk_tracker, lengths);
                    }
                }
                Message::Unchoke => {
                    peer.unchoked();
                    kick = true;
                }
                Message::Interested => {
                    peer.peer_interested = true;
                    *choke_dirty = true;
                }
                Message::NotInterested => {
                    if peer.peer_interested && !peer.am_choking {
                        *choke_dirty = true;
                    }
                    peer.peer_interested = false;
                }
                Message::Have { piece_index } => {
                    if let Ok(vpi) = lengths.validate_piece(piece_index) {
                        piece_tracker.update_peer_have(&mut peer.bitfield, vpi);
                        send_interested_if_useful(peer, piece_tracker.is_useful(vpi));
                    }
                    kick = true;
                }
                Message::Bitfield(bytes) => {
                    if !accept_bitfield(peer, bytes.len()) {
                        abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
                        return false;
                    }
                    piece_tracker.replace_peer_bitfield(&mut peer.bitfield, &bytes);
                    send_interested_if_useful(peer, piece_tracker.any_useful(&peer.bitfield));
                    kick = true;
                }
                Message::HaveAll => {
                    if !peer.supports_fast {
                        abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
                        return false;
                    }
                    if !accept_initial_availability(peer, InitialAvailability::HaveAll) {
                        abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
                        return false;
                    }
                    let all = vec![0xff; peer.bitfield.len()];
                    piece_tracker.replace_peer_bitfield(&mut peer.bitfield, &all);
                    send_interested_if_useful(peer, piece_tracker.any_useful(&peer.bitfield));
                    kick = true;
                }
                Message::HaveNone => {
                    if !peer.supports_fast {
                        abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
                        return false;
                    }
                    if !accept_initial_availability(peer, InitialAvailability::HaveNone) {
                        abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
                        return false;
                    }
                    piece_tracker.replace_peer_bitfield(&mut peer.bitfield, &[]);
                }
                Message::RejectRequest {
                    index,
                    begin,
                    length,
                } => {
                    if !peer.supports_fast {
                        abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
                        return false;
                    }
                    let outcome = apply_request_reject(
                        pid,
                        peer,
                        piece_tracker,
                        chunk_tracker,
                        lengths,
                        (index, begin, length),
                        (pipeline_floor, pipeline_cap),
                    );
                    match outcome {
                        Some(redrive) => kick |= redrive,
                        None => {
                            abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
                            return false;
                        }
                    }
                }
                Message::SuggestPiece(index) => {
                    if !peer.supports_fast {
                        abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
                        return false;
                    }
                    if lengths.validate_piece(index).is_ok()
                        && !piece_tracker.has_local(lengths.validate_piece(index).unwrap())
                        && peer.suggested_pieces.len() < MAX_SUGGESTED_PIECES
                    {
                        peer.suggested_pieces.insert(index);
                        kick = true;
                    }
                }
                Message::AllowedFast(index) => {
                    if !peer.supports_fast {
                        abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
                        return false;
                    }
                    if lengths
                        .validate_piece(index)
                        .is_ok_and(|vpi| piece_tracker.is_useful(vpi))
                        && peer.remote_allowed_fast.len() < MAX_SUGGESTED_PIECES
                    {
                        peer.remote_allowed_fast.insert(index);
                        kick = true;
                    }
                }
                Message::Request {
                    index,
                    begin,
                    length,
                } => {
                    let request_key = (index, begin, length);
                    let Some((piece_off, piece_len, live)) =
                        admit_upload_request(peer, piece_tracker, lengths, request_key)
                    else {
                        return false;
                    };
                    let offset = piece_off + begin as u64;
                    let extent = crate::read_cache::extent_for(
                        piece_off,
                        piece_len,
                        begin as u64,
                        length as u64,
                    );
                    let wanted = lengths
                        .validate_piece(index)
                        .is_ok_and(|vpi| piece_tracker.is_wanted(vpi));
                    let pending = Arc::clone(&peer.pending_uploads);
                    let storage = storage.clone();
                    let lane = UploadLane::new(&peer.cmd_tx, peer.piece_tx.as_ref());
                    let stats = stats.clone();
                    let upload_tick = Arc::clone(upload_tick);
                    let read_failures = Arc::clone(upload_read_failures);
                    let peer_uploaded = Arc::clone(&peer.uploaded_window);
                    let peer_uploaded_total = Arc::clone(&peer.uploaded_total);
                    let limiter = upload_limiter.clone();
                    let supports_fast = peer.supports_fast;
                    tokio::spawn(serve_upload(UploadJob {
                        pending,
                        storage,
                        lane,
                        stats,
                        upload_tick,
                        read_failures,
                        peer_uploaded,
                        peer_uploaded_total,
                        limiter,
                        supports_fast,
                        key: request_key,
                        offset,
                        extent,
                        wanted,
                        live,
                    }));
                }
                Message::Piece { index, begin, data } => {
                    let Ok(vpi) = lengths.validate_piece(index) else {
                        abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
                        return false;
                    };
                    let Ok(data_len_u32) = u32::try_from(data.len()) else {
                        abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
                        return false;
                    };
                    let late = !peer.outstanding.answer(index, begin, data_len_u32);
                    if late && !peer.canceled_requests.remove(&(index, begin, data_len_u32)) {
                        abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
                        return false;
                    }
                    let piece_len = lengths.piece_length_of(vpi);
                    if (begin as u64).saturating_add(data.len() as u64) > piece_len as u64 {
                        abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
                        return false;
                    }
                    peer.snubbing = false;
                    peer.snub_since = None;
                    peer.last_block = Some(Instant::now());
                    peer.consecutive_rejects = 0;
                    peer.choke_rejected.clear();
                    peer.downloaded_window += data.len() as u64;
                    peer.downloaded_total += data.len() as u64;
                    peer.delivered_window += 1;
                    peer.delivered_since_growth = peer.delivered_since_growth.saturating_add(1);
                    let peer_cap = peer.reqq_cap.unwrap_or(pipeline_cap).min(pipeline_cap);
                    let peer_floor = if peer.slow { 1 } else { pipeline_floor };
                    let peer_floor = peer_floor.min(peer_cap);
                    let window = peer.window_start.elapsed();
                    match pipeline_adjustment(
                        peer.slow_start,
                        peer.delivered_since_growth,
                        peer.delivered_window,
                        window,
                        peer_floor,
                        peer_cap,
                        peer.max_outstanding,
                    ) {
                        Some(PipelineAdjustment::SlowStart { target, finished }) => {
                            let rate = slow_start_rate(peer.delivered_since_growth, window);
                            let plateau = slow_start_plateaued(peer.slow_start_rate, rate);
                            tracing::debug!(
                                target: "diag",
                                "pipeline SLOW_START pid={pid} addr={} {}->{target} plateau={plateau}",
                                peer.addr, peer.max_outstanding
                            );
                            peer.slow_start_rate = rate;
                            peer.delivered_since_growth = 0;
                            peer.delivered_window = 0;
                            peer.window_start = Instant::now();
                            if plateau {
                                peer.slow_start = false;
                            } else {
                                peer.max_outstanding = target;
                                if finished {
                                    peer.slow_start = false;
                                }
                            }
                        }
                        Some(PipelineAdjustment::Rate { target }) => {
                            let current = peer.max_outstanding;
                            if target != current {
                                tracing::debug!(
                                    target: "diag",
                                    "pipeline TARGET pid={pid} addr={} {current}->{target}",
                                    peer.addr
                                );
                            }
                            peer.max_outstanding = target;
                            peer.slow &= target < pipeline_floor;
                            peer.delivered_since_growth = 0;
                            peer.delivered_window = 0;
                            peer.window_start = Instant::now();
                        }
                        None => {}
                    }
                    let chunk_index = begin / crate::core::CHUNK_SIZE;
                    if piece_tracker.has_local(vpi) {
                        kick = true;
                        return kick;
                    }
                    if !piece_tracker.is_useful(vpi) {
                        chunk_tracker.reject_chunk(vpi, chunk_index, pid);
                        if !chunk_tracker.has_live_requests(index) {
                            piece_assemblies.remove(&index);
                            chunk_tracker.forget_piece(vpi);
                        }
                        if chunk_tracker.has_missing(vpi) {
                            piece_tracker.clear_in_flight(vpi);
                        }
                        kick = true;
                        return kick;
                    }
                    if late && peer.rests_from(index, Instant::now()) {
                        kick = true;
                        return kick;
                    }

                    let source_ip = peer.addr.ip();
                    let assembly = piece_assemblies
                        .entry(index)
                        .or_insert_with(|| PieceAssembly {
                            buf: vec![0u8; piece_len as usize],
                            sources: chunk_tracker
                                .padding_chunks(vpi)
                                .into_iter()
                                .map(|pad| pad.then_some(ChunkSource::Padding))
                                .collect(),
                            completed: false,
                        });
                    let begin_usz = begin as usize;
                    let end_usz = begin_usz + data.len();
                    let chunk_len = data.len();
                    let accepted = !assembly.completed
                        && end_usz <= assembly.buf.len()
                        && matches!(assembly.sources.get(chunk_index as usize), Some(None));
                    if accepted {
                        assembly.sources[chunk_index as usize] = Some(ChunkSource::Peer(source_ip));
                        assembly.buf[begin_usz..end_usz].copy_from_slice(&data);
                        bytes_this_tick.0 += chunk_len as u64;
                    }
                    let overdue = chunk_tracker.take_overdue(vpi, chunk_index);
                    if accepted && (late || overdue || chunk_tracker.endgame()) {
                        cancel_outstanding(peers, pid, index, begin, chunk_len as u32);
                    }
                    let cinfo = crate::core::ChunkInfo {
                        piece_index: vpi,
                        chunk_index,
                        size: data.len() as u32,
                        offset: begin,
                    };
                    let piece_done = chunk_tracker.mark_received(cinfo);
                    if !chunk_tracker.has_missing(vpi) {
                        piece_tracker.mark_in_flight(vpi);
                    }
                    kick = true;
                    if piece_done {
                        let Some(assembly) = piece_assemblies.get_mut(&index) else {
                            return kick;
                        };
                        if assembly.completed {
                            return kick;
                        }
                        if assembly.sources.iter().any(Option::is_none) {
                            piece_assemblies.remove(&index);
                            chunk_tracker.reset_piece(vpi);
                            piece_tracker.clear_in_flight(vpi);
                            return kick;
                        }
                        assembly.completed = true;
                        let mut contributors: Vec<IpAddr> = assembly
                            .sources
                            .iter()
                            .flatten()
                            .filter_map(|source| source.peer())
                            .collect();
                        contributors.sort_unstable();
                        contributors.dedup();
                        let sources = if failed_copies.is_some() {
                            assembly.sources.clone()
                        } else {
                            Vec::new()
                        };
                        let failed_copies = failed_copies.cloned();
                        let buf = std::mem::take(&mut assembly.buf);
                        let poff = lengths.piece_offset(vpi);
                        let storage = storage.clone();
                        let verifier = verifier.clone();
                        write_tasks.spawn(u64::from(piece_len), async move {
                            let buf: bytes::Bytes = buf.into();
                            let to_check = buf.clone();
                            let prior = failed_copies
                                .as_ref()
                                .and_then(|copies| copies.lock().get(index));
                            let multi_source = contributors.len() > 1;
                            let (verify_ok, hash_conflict, digests) =
                                tokio::task::spawn_blocking(move || {
                                    let verdict = verifier.verify(index, &to_check);
                                    let ok = verdict.is_ok();
                                    let conflict =
                                        matches!(verdict, Err(VerifyError::InconsistentHashes));
                                    let wanted = if ok {
                                        prior.is_some()
                                    } else {
                                        multi_source && !conflict
                                    };
                                    let digests = (wanted && !sources.is_empty())
                                        .then(|| chunk_digests(&to_check, &sources));
                                    (ok, conflict, digests.map(|d| (d, prior)))
                                })
                                .await
                                .unwrap_or((false, false, None));
                            let mut failed_copy = None;
                            let mut culprits = Vec::new();
                            if let Some((digests, prior)) = digests {
                                match (verify_ok, prior) {
                                    (true, Some(prior)) => {
                                        culprits = differing_sources(&prior, &digests);
                                    }
                                    (false, _) => failed_copy = Some(Arc::new(digests)),
                                    _ => {}
                                }
                            }
                            let write_error = if verify_ok {
                                storage
                                    .write_at_owned(poff, buf)
                                    .await
                                    .err()
                                    .map(|e| e.to_string())
                            } else {
                                None
                            };
                            VerifyResult {
                                piece_index: index,
                                write_error,
                                verify_ok,
                                from_webseed: false,
                                hash_conflict,
                                contributors,
                                failed_copy,
                                culprits,
                            }
                        });
                    }
                }
                Message::HashRequest {
                    pieces_root,
                    base_layer,
                    index,
                    length,
                    proof_layers,
                } => {
                    if base_layer == 0 {
                        let request = LeafHashRequest {
                            pieces_root,
                            index,
                            length,
                            proof_layers,
                        };
                        serve_leaf_hash_request(
                            request,
                            hash_tables,
                            leaf_pool,
                            &peer.leaf_slots,
                            storage,
                            piece_tracker,
                            peer.cmd_tx.clone(),
                        );
                    } else {
                        let response = if reply_queue_backed_up(&peer.cmd_tx) {
                            Message::HashReject {
                                pieces_root,
                                base_layer,
                                index,
                                length,
                                proof_layers,
                            }
                        } else {
                            build_hash_response(
                                hash_tables.map(|tables| tables.as_slice()),
                                pieces_root,
                                base_layer,
                                index,
                                length,
                                proof_layers,
                            )
                        };
                        if let Message::Hashes { hashes, .. } = &response {
                            let cost = hashes.len();
                            send_bulk_reply(
                                &peer.leaf_slots,
                                upload_limiter,
                                &peer.cmd_tx,
                                response,
                                cost,
                                Message::HashReject {
                                    pieces_root,
                                    base_layer,
                                    index,
                                    length,
                                    proof_layers,
                                },
                            );
                        } else {
                            let _ = peer.cmd_tx.try_send(PeerCommand::Send(response));
                        }
                    }
                }
                Message::Hashes { .. } | Message::HashReject { .. } => {}
                Message::Extended { ext_id, payload } => {
                    if ext_id == EXT_HANDSHAKE_ID {
                        if let Some(peer_ext) = ExtHandshake::decode(&payload) {
                            merge_ext_handshake(peer, &peer_ext);
                            vote_yourip(
                                ExternalIp::shared(),
                                peer.addr.ip(),
                                &peer_ext,
                                peer.route,
                            );
                            peer.ext_seen = true;
                            if let (false, Some(port)) = (peer.outbound, peer_ext.port) {
                                if let Some(listen) = advertised_listen_addr(
                                    private_torrent,
                                    peer.addr.ip(),
                                    port,
                                    tracker_authorized,
                                ) {
                                    peer.listen_addr = Some(listen);
                                }
                            }
                            if peer.client.is_none() {
                                peer.client = peer_ext.client;
                            }

                            if let Some(reqq) = peer_ext.reqq {
                                let reqq_cap = (reqq as usize).max(1).min(pipeline_cap);
                                if reqq_cap < peer.max_outstanding {
                                    tracing::debug!(
                                        target: "diag",
                                        "pipeline REQQ pid={pid} addr={} {}->{reqq_cap} (peer reqq={reqq})",
                                        peer.addr, peer.max_outstanding
                                    );
                                    peer.max_outstanding = reqq_cap;
                                    peer.delivered_since_growth = 0;
                                }
                                peer.reqq_cap = Some(reqq_cap);
                                peer.slow_start = peer.max_outstanding < reqq_cap;
                            }
                        }
                    } else if ext_id == OUR_UT_METADATA_ID {
                        serve_ut_metadata(peer, &payload, info_bytes, upload_limiter);
                    } else if ext_id == OUR_UT_PEX_ID && !private_torrent {
                        let candidates = ingest_pex(
                            pid,
                            peer.addr.ip(),
                            &payload,
                            piece_tracker.is_complete(),
                            known_addrs,
                            ip_budgets,
                            pex_source,
                            Instant::now(),
                            &PeerRanker::observed(address_route, listen_port),
                        );
                        for addr in candidates {
                            let _ = peer_src_tx.try_send(PeerEnvelope {
                                generation: generation.current(),
                                candidate: PeerCandidate {
                                    addr,
                                    source: PeerSource::Pex,
                                },
                                mse_first: false,
                            });
                        }
                    } else if ext_id == OUR_UT_HOLEPUNCH_ID {
                        dispatch_holepunch(
                            pid,
                            &payload,
                            peers,
                            pending_dials,
                            queues,
                            known_addrs,
                            holepunch,
                            ip_budgets,
                            Instant::now(),
                            blocklist,
                        );
                    }
                }
                Message::Cancel {
                    index,
                    begin,
                    length,
                } => {
                    cancel_upload_request(peer, (index, begin, length));
                }
                Message::Port(port) if !private_torrent => {
                    if let Some(dht) = dht {
                        if accept_dht_port(&mut peer.dht_port_seen, port) {
                            dht.add_node(SocketAddr::new(peer.addr.ip(), port));
                        }
                    }
                }
                _ => {}
            }
        }
        PeerEvent::Disconnected { reason } => {
            let pending_addr = pending_dials.remove(&pid);
            let was_pending_dial = pending_addr.is_some();
            let fd_backpressure =
                was_pending_dial && reason == crate::conn_budget::FD_EXHAUSTED_REASON;
            let dead = peers.remove(&pid);
            let addr = pending_addr.or_else(|| dead.as_ref().map(|peer| peer.addr));
            let useful_bytes = dead.as_ref().map_or(0, |peer| peer.downloaded_total);
            let useful_window = dead
                .as_ref()
                .map_or(pipeline_floor, |peer| peer.max_outstanding);

            let live_elsewhere =
                pending_addr.is_some_and(|a| peers.values().any(|p| p.has_addr(a)));
            if let Some(a) = addr {
                tracing::debug!("peer {a} disconnected: {reason}");
                if dead.is_some() {
                    pex_source.retain(|_, relay| *relay != pid);
                    holepunch.drop_relay(pid);
                }
                if was_pending_dial && !fd_backpressure && !live_elsewhere {
                    try_initiate_holepunch(a, pex_source, holepunch, peers, Instant::now());
                }
            }
            let dial_addr = if live_elsewhere {
                None
            } else {
                pending_addr.or_else(|| dead.as_ref().and_then(|peer| peer.listen_addr))
            };
            if let Some(a) = dial_addr {
                let unproductive = dead.as_ref().is_some_and(|peer| {
                    peer.downloaded_total == 0
                        && peer.uploaded_total.load(Ordering::Relaxed) == 0
                        && peer.connected_at.elapsed() < UNPRODUCTIVE_PEER_LIFETIME
                });
                let failures = settle_dial_failures(
                    dial_failures,
                    a,
                    fd_backpressure,
                    was_pending_dial || unproductive,
                );
                let allowed = !private_torrent || tracker_authorized.contains(&a);
                if useful_bytes > 0 && allowed {
                    remember_useful_peer(
                        useful_peers,
                        a,
                        useful_window.clamp(pipeline_floor, pipeline_cap),
                    );
                }
                let known_useful = useful_bytes > 0 || useful_peers.contains_key(&a);
                if allowed && (known_useful || failures < MAX_DIAL_FAILURES) {
                    let starved = peers.is_empty() && !stats.lock().finished;
                    let delay_failures = retry_failures(known_useful, starved, failures);
                    schedule_peer_retry(a, known_useful, delay_failures, queues);
                    if known_useful {
                        tracing::debug!(
                            "scheduled useful peer {a} redial (delivered {useful_bytes} bytes, {failures} failed dials)"
                        );
                    }
                } else {
                    if failures >= MAX_DIAL_FAILURES {
                        dial_failures.remove(&a);
                        useful_peers.remove(&a);
                    }
                    known_addrs.remove(&a);
                }
            }

            peer_registry::remove(torrent_id, pid, registry_scope);
            outbound_aborts.remove(&pid);
            if let Some(dead) = dead {
                *choke_dirty = true;
                release_peer_scheduler_state(
                    pid,
                    &dead.bitfield,
                    piece_tracker,
                    chunk_tracker,
                    piece_assemblies,
                    lengths,
                );
                refresh_peer_queue_state(queues, peers, pending_dials, known_addrs);
            }
        }
    }
    kick
}
