use super::*;

// A peer that broke the protocol; its connection is cut
pub(super) struct Violation;

pub(super) type Kick = Result<bool, Violation>;

impl Actor {
    pub(super) fn on_message(
        &mut self,
        pid: u32,
        message: Message,
        slots_dirty: &mut bool,
    ) -> Kick {
        let lengths = self.pieces.lengths;
        let private = self.cfg.private;
        let pipeline = (self.cfg.pipeline_floor, self.cfg.pipeline_cap);
        let Some(peer) = self.swarm.peers.get_mut(&pid) else {
            return Ok(false);
        };
        peer.last_recv = Instant::now();
        log_received(peer, &message);
        let needs_fast = matches!(
            message,
            Message::HaveAll
                | Message::HaveNone
                | Message::RejectRequest { .. }
                | Message::SuggestPiece(_)
                | Message::AllowedFast(_)
        );
        if needs_fast && !peer.supports_fast {
            return Err(Violation);
        }
        let tracker = &mut self.pieces.tracker;
        let mut kick = false;
        match message {
            Message::Choke => {
                peer.peer_choking = true;
                peer.delivered_since_growth = 0;
                if !peer.supports_fast {
                    release_choked_requests(pid, peer, tracker, &mut self.pieces.chunks, &lengths);
                }
            }
            Message::Unchoke => {
                peer.unchoked();
                kick = true;
            }
            Message::Interested => {
                peer.peer_interested = true;
                *slots_dirty = true;
            }
            Message::NotInterested => {
                if peer.peer_interested && !peer.am_choking {
                    *slots_dirty = true;
                }
                peer.peer_interested = false;
            }
            Message::Have { piece_index } => {
                if let Ok(vpi) = lengths.validate_piece(piece_index) {
                    tracker.update_peer_have(&mut peer.bitfield, vpi);
                    send_interested_if_useful(peer, tracker.is_useful(vpi));
                }
                kick = true;
            }
            Message::Bitfield(bytes) => {
                if !accept_bitfield(peer, bytes.len()) {
                    return Err(Violation);
                }
                tracker.replace_peer_bitfield(&mut peer.bitfield, &bytes);
                send_interested_if_useful(peer, tracker.any_useful(&peer.bitfield));
                kick = true;
            }
            Message::HaveAll => {
                if !accept_initial_availability(peer, InitialAvailability::HaveAll) {
                    return Err(Violation);
                }
                let all = vec![0xff; peer.bitfield.len()];
                tracker.replace_peer_bitfield(&mut peer.bitfield, &all);
                send_interested_if_useful(peer, tracker.any_useful(&peer.bitfield));
                kick = true;
            }
            Message::HaveNone => {
                if !accept_initial_availability(peer, InitialAvailability::HaveNone) {
                    return Err(Violation);
                }
                tracker.replace_peer_bitfield(&mut peer.bitfield, &[]);
            }
            Message::RejectRequest {
                index,
                begin,
                length,
            } => {
                kick = apply_request_reject(
                    pid,
                    peer,
                    tracker,
                    &mut self.pieces.chunks,
                    &lengths,
                    (index, begin, length),
                    pipeline,
                )
                .ok_or(Violation)?;
            }
            Message::SuggestPiece(index) => {
                if lengths
                    .validate_piece(index)
                    .is_ok_and(|vpi| !tracker.has_local(vpi))
                    && peer.suggested_pieces.len() < MAX_SUGGESTED_PIECES
                {
                    peer.suggested_pieces.insert(index);
                    kick = true;
                }
            }
            Message::AllowedFast(index) => {
                if lengths
                    .validate_piece(index)
                    .is_ok_and(|vpi| tracker.is_useful(vpi))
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
            } => self.on_request(pid, (index, begin, length))?,
            Message::Piece { index, begin, data } => {
                return self.on_block(pid, index, begin, &data)
            }
            Message::Cancel {
                index,
                begin,
                length,
            } => {
                cancel_upload_request(peer, (index, begin, length));
            }
            Message::HashRequest {
                pieces_root,
                base_layer,
                index,
                length,
                proof_layers,
            } => self.on_hash_request(
                pid,
                LeafHashRequest {
                    pieces_root,
                    index,
                    length,
                    proof_layers,
                },
                base_layer,
            ),
            Message::Extended { ext_id, payload } => self.on_extended(pid, ext_id, payload),
            Message::Port(port) if !private => {
                if let Some(dht) = &self.disco.dht {
                    if accept_dht_port(&mut peer.dht_port_seen, port) {
                        dht.add_node(SocketAddr::new(peer.addr.ip(), port));
                    }
                }
            }
            _ => {}
        }
        Ok(kick)
    }

    fn on_request(&mut self, pid: u32, key: (u32, u32, u32)) -> Result<(), Violation> {
        let lengths = self.pieces.lengths;
        let (index, begin, length) = key;
        let Some(peer) = self.swarm.peers.get_mut(&pid) else {
            return Ok(());
        };
        // Admission cuts the connection or answers with a reject itself
        let Some((piece_offset, piece_len, live)) =
            admit_upload_request(peer, &self.pieces.tracker, &lengths, key)
        else {
            return Ok(());
        };
        let extent = crate::read_cache::extent_for(
            piece_offset,
            piece_len,
            u64::from(begin),
            u64::from(length),
        );
        let wanted = lengths
            .validate_piece(index)
            .is_ok_and(|vpi| self.pieces.tracker.is_wanted(vpi));
        tokio::spawn(serve_upload(UploadJob {
            pending: Arc::clone(&peer.pending_uploads),
            storage: Arc::clone(&self.cfg.storage),
            lane: peer.piece_tx.clone(),
            stats: Arc::clone(&self.cfg.stats),
            upload_tick: Arc::clone(&self.cfg.upload_tick),
            read_failures: Arc::clone(&self.cfg.upload_read_failures),
            peer_uploaded: Arc::clone(&peer.uploaded_window),
            peer_uploaded_total: Arc::clone(&peer.uploaded_total),
            limiter: self.cfg.upload_limiter.clone(),
            supports_fast: peer.supports_fast,
            key,
            offset: piece_offset + u64::from(begin),
            extent,
            wanted,
            live,
        }));
        Ok(())
    }

    fn on_block(&mut self, pid: u32, index: u32, begin: u32, data: &[u8]) -> Kick {
        let lengths = self.pieces.lengths;
        let Some(peer) = self.swarm.peers.get_mut(&pid) else {
            return Ok(false);
        };
        let vpi = lengths.validate_piece(index).map_err(|_| Violation)?;
        let size = u32::try_from(data.len()).map_err(|_| Violation)?;
        let late = !peer.outstanding.answer(index, begin, size);
        if late && !peer.canceled_requests.remove(&(index, begin, size)) {
            return Err(Violation);
        }
        if u64::from(begin) + u64::from(size) > u64::from(lengths.piece_length_of(vpi)) {
            return Err(Violation);
        }
        peer.block_received(pid, size, (self.cfg.pipeline_floor, self.cfg.pipeline_cap));
        let source = peer.addr.ip();
        let rests = late && peer.rests_from(index, Instant::now());

        let pieces = &mut self.pieces;
        let chunk_index = begin / crate::core::CHUNK_SIZE;
        if pieces.tracker.has_local(vpi) {
            return Ok(true);
        }
        if !pieces.tracker.is_useful(vpi) {
            pieces.chunks.reject_chunk(vpi, chunk_index, pid);
            if !pieces.chunks.has_live_requests(index) {
                pieces.assemblies.remove(&index);
                pieces.chunks.forget_piece(vpi);
            }
            if pieces.chunks.has_missing(vpi) {
                pieces.tracker.clear_in_flight(vpi);
            }
            return Ok(true);
        }
        if rests {
            return Ok(true);
        }
        let accepted = pieces.accept_block(vpi, begin, data, source);
        if accepted {
            self.clock.downloaded += u64::from(size);
        }
        let overdue = pieces.chunks.take_overdue(vpi, chunk_index);
        if accepted && (late || overdue || pieces.chunks.endgame()) {
            cancel_outstanding(&mut self.swarm.peers, pid, index, begin, size);
        }
        let piece_done = pieces.chunks.mark_received(crate::core::ChunkInfo {
            piece_index: vpi,
            chunk_index,
            size,
            offset: begin,
        });
        if !pieces.chunks.has_missing(vpi) {
            pieces.tracker.mark_in_flight(vpi);
        }
        if piece_done {
            pieces.check_piece(vpi, &self.cfg.storage, &self.cfg.verifier);
        }
        Ok(true)
    }

    fn on_hash_request(&mut self, pid: u32, request: LeafHashRequest, base_layer: u32) {
        let Some(peer) = self.swarm.peers.get(&pid) else {
            return;
        };
        if base_layer == 0 {
            serve_leaf_hash_request(
                request,
                self.cfg.hash_tables.as_ref(),
                &self.cfg.leaf_pool,
                &peer.leaf_slots,
                &self.cfg.storage,
                &self.pieces.tracker,
                peer.cmd_tx.clone(),
            );
            return;
        }
        let LeafHashRequest {
            pieces_root,
            index,
            length,
            proof_layers,
        } = request;
        let reject = || Message::HashReject {
            pieces_root,
            base_layer,
            index,
            length,
            proof_layers,
        };
        let response = if reply_queue_backed_up(&peer.cmd_tx) {
            reject()
        } else {
            build_hash_response(
                self.cfg
                    .hash_tables
                    .as_ref()
                    .map(|tables| tables.as_slice()),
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
                &self.cfg.upload_limiter,
                &peer.cmd_tx,
                response,
                cost,
                reject(),
            );
        } else {
            let _ = peer.cmd_tx.try_send(PeerCommand::Send(response));
        }
    }

    fn on_extended(&mut self, pid: u32, ext_id: u8, payload: Bytes) {
        let private = self.cfg.private;
        match ext_id {
            EXT_HANDSHAKE_ID => self.on_ext_handshake(pid, &payload),
            OUR_UT_METADATA_ID => {
                if let Some(peer) = self.swarm.peers.get_mut(&pid) {
                    serve_ut_metadata(
                        peer,
                        &payload,
                        &self.cfg.meta.info_bytes,
                        &self.cfg.upload_limiter,
                    );
                }
            }
            OUR_UT_PEX_ID if !private => self.on_pex(pid, &payload),
            OUR_UT_HOLEPUNCH_ID => dispatch_holepunch(
                pid,
                &payload,
                &mut self.swarm,
                &self.dial.pending,
                &mut self.dial.queues,
                &self.cfg.blocklist,
            ),
            _ => {}
        }
    }

    fn on_ext_handshake(&mut self, pid: u32, payload: &Bytes) {
        let Some(peer) = self.swarm.peers.get_mut(&pid) else {
            return;
        };
        let Some(ext) = ExtHandshake::decode(payload) else {
            return;
        };
        merge_ext_handshake(peer, &ext);
        vote_yourip(ExternalIp::shared(), peer.addr.ip(), &ext, peer.route);
        peer.ext_seen = true;
        if let (false, Some(port)) = (peer.outbound, ext.port) {
            if let Some(listen) = advertised_listen_addr(
                self.cfg.private,
                peer.addr.ip(),
                port,
                &self.dial.tracker_authorized,
            ) {
                peer.listen_addr = Some(listen);
            }
        }
        if peer.client.is_none() {
            peer.client = ext.client;
        }
        if let Some(reqq) = ext.reqq {
            let reqq_cap = (reqq as usize).max(1).min(self.cfg.pipeline_cap);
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

    fn on_pex(&mut self, pid: u32, payload: &[u8]) {
        let Some(peer) = self.swarm.peers.get(&pid) else {
            return;
        };
        let candidates = ingest_pex(
            pid,
            peer.addr.ip(),
            payload,
            self.pieces.tracker.is_complete(),
            &self.dial.queues.known,
            &mut self.swarm.ip_budgets,
            &mut self.swarm.pex_source,
            Instant::now(),
            &self.disco.ranker(),
        );
        for addr in candidates {
            let _ = self.disco.peer_tx.try_send(PeerEnvelope {
                generation: self.disco.generation.current(),
                candidate: PeerCandidate {
                    addr,
                    source: PeerSource::Pex,
                },
                mse_first: false,
            });
        }
    }
}

fn log_received(peer: &Peer, message: &Message) {
    if let Message::Piece { index, begin, data } = message {
        tracing::trace!(
            target: "diag",
            "RX {} Piece(i={index} b={begin} len={}) am_interested={} peer_choking={} am_choking={}",
            peer.addr,
            data.len(),
            peer.am_interested,
            peer.peer_choking,
            peer.am_choking
        );
        return;
    }
    if !tracing::enabled!(target: "diag", tracing::Level::DEBUG) {
        return;
    }
    let kind = match message {
        Message::Have { piece_index } => format!("Have({piece_index})"),
        Message::Bitfield(b) => {
            let set: u32 = b.iter().map(|x| x.count_ones()).sum();
            format!("Bitfield(len={} set_bits={})", b.len(), set)
        }
        Message::Unknown { id, payload } => format!("Unknown(id={id} len={})", payload.len()),
        other => format!("{other:?}"),
    };
    tracing::debug!(
        target: "diag",
        "RX {} {kind} am_interested={} peer_choking={} am_choking={}",
        peer.addr, peer.am_interested, peer.peer_choking, peer.am_choking
    );
}
