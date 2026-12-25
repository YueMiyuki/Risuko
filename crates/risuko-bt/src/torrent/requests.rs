use super::*;

pub(super) fn request_timeout_for(limit_bps: u64, queued_chunks: usize) -> Duration {
    if limit_bps == 0 {
        return REQUEST_TIMEOUT;
    }
    let drain = queued_chunks as f64 * f64::from(crate::core::CHUNK_SIZE) / limit_bps as f64;
    REQUEST_TIMEOUT + Duration::from_secs_f64(drain.min(120.0))
}

pub(super) fn send_interested_if_useful(peer: &mut Peer, useful: bool) {
    if tracing::enabled!(target: "diag", tracing::Level::DEBUG) {
        let set_bits: u32 = peer.bitfield.iter().map(|x| x.count_ones()).sum();
        tracing::debug!(
            target: "diag",
            "send_interested_if_useful {} am_interested={} useful={} peer_bitfield_set={}",
            peer.addr, peer.am_interested, useful, set_bits
        );
    }
    if !peer.am_interested
        && useful
        && peer
            .cmd_tx
            .try_send(PeerCommand::Send(Message::Interested))
            .is_ok()
    {
        peer.am_interested = true;
    }
}

pub(super) fn reinterest_holders(peers: &mut HashMap<u32, Peer>, piece_index: u32) {
    for peer in peers.values_mut() {
        if bitfield_has(&peer.bitfield, piece_index) {
            send_interested_if_useful(peer, true);
        }
    }
}

pub(super) fn refresh_peer_needs(peer: &mut Peer, piece_tracker: &PieceTracker, lengths: &Lengths) {
    refresh_interest(peer, piece_tracker);
    peer.remote_allowed_fast.retain(|&index| {
        lengths
            .validate_piece(index)
            .is_ok_and(|vpi| piece_tracker.is_useful(vpi))
    });
}

pub(super) fn refresh_interest(peer: &mut Peer, piece_tracker: &PieceTracker) {
    let useful = piece_tracker.any_useful(&peer.bitfield);
    if useful == peer.am_interested {
        return;
    }
    let message = if useful {
        Message::Interested
    } else {
        Message::NotInterested
    };
    if peer.cmd_tx.try_send(PeerCommand::Send(message)).is_ok() {
        peer.am_interested = useful;
    }
}

pub(super) fn broadcast_have(peers: &mut HashMap<u32, Peer>, piece_index: u32) {
    for p in peers.values_mut() {
        if bitfield_has(&p.bitfield, piece_index) {
            continue;
        }
        if !p.pending_haves.is_empty()
            || p.cmd_tx
                .try_send(PeerCommand::Send(Message::Have { piece_index }))
                .is_err()
        {
            p.pending_haves.push(piece_index);
        }
    }
}

pub(super) fn flush_pending_haves(peer: &mut Peer) {
    let mut done = 0;
    for &piece_index in &peer.pending_haves {
        if !bitfield_has(&peer.bitfield, piece_index)
            && peer
                .cmd_tx
                .try_send(PeerCommand::Send(Message::Have { piece_index }))
                .is_err()
        {
            break;
        }
        done += 1;
    }
    peer.pending_haves.drain(..done);
}

pub(super) fn request_peer_eligible(peer: &Peer) -> bool {
    (!peer.peer_choking || !peer.remote_allowed_fast.is_empty())
        && peer.am_interested
        && (!peer.snubbing || peer.outstanding.is_empty())
}

pub(super) fn effective_request_limit(adaptive_limit: usize, demand: usize) -> usize {
    if demand <= TORRENT_REQUEST_BUDGET {
        return adaptive_limit;
    }
    (adaptive_limit * TORRENT_REQUEST_BUDGET / demand).max(1)
}

pub(super) struct RequestLoad {
    pub(super) demand: usize,
    pub(super) outstanding: usize,
}

impl RequestLoad {
    pub(super) fn measure(peers: &HashMap<u32, Peer>) -> Self {
        let mut load = Self {
            demand: 0,
            outstanding: 0,
        };
        for peer in peers.values() {
            if request_peer_eligible(peer) {
                load.demand += if peer.snubbing {
                    1
                } else {
                    peer.max_outstanding
                };
            }
            load.outstanding += peer.outstanding.len();
        }
        load
    }
}

pub(super) fn drive_requests(
    peers: &mut HashMap<u32, Peer>,
    piece_tracker: &mut PieceTracker,
    chunk_tracker: &mut ChunkTracker,
    webseed_inflight: &HashSet<u32>,
) {
    let mut load = RequestLoad::measure(peers);
    let pids: Vec<u32> = peers.keys().copied().collect();
    for pid in pids {
        drive_peer_with(
            pid,
            peers,
            piece_tracker,
            chunk_tracker,
            webseed_inflight,
            &mut load,
        );
    }
}

pub(super) fn cancel_outstanding(
    peers: &mut HashMap<u32, Peer>,
    except_pid: u32,
    index: u32,
    begin: u32,
    length: u32,
) {
    for (&other_pid, other) in peers.iter_mut() {
        if other_pid == except_pid {
            continue;
        }
        if !other.outstanding.remove_exact(index, begin, length) {
            continue;
        }
        remember_canceled_request(other, (index, begin, length));
        let _ = other.cmd_tx.try_send(PeerCommand::Send(Message::Cancel {
            index,
            begin,
            length,
        }));
    }
}

pub(super) fn cancel_piece_outstanding(peers: &mut HashMap<u32, Peer>, piece_index: u32) {
    for other in peers.values_mut() {
        for (p, begin, length) in other.outstanding.take_piece(piece_index) {
            remember_canceled_request(other, (p, begin, length));
            let _ = other.cmd_tx.try_send(PeerCommand::Send(Message::Cancel {
                index: piece_index,
                begin,
                length,
            }));
        }
    }
}

pub(super) fn reclaim_overdue_requests(
    peers: &mut HashMap<u32, Peer>,
    piece_tracker: &mut PieceTracker,
    chunk_tracker: &mut ChunkTracker,
    now: Instant,
    timeout: Duration,
    pipeline: (usize, usize),
) -> usize {
    let mut unblocked: HashSet<u32> = HashSet::new();
    for chunk in chunk_tracker.reclaim_stale(now, timeout) {
        unblocked.insert(chunk.piece);
        if let Some(peer) = peers.get_mut(&chunk.peer) {
            if peer.delivers(now, timeout) {
                peer.slow = true;
                peer.slow_start = false;
            }
        }
    }
    for index in unblocked {
        if let Ok(piece) = piece_tracker.lengths().validate_piece(index) {
            piece_tracker.clear_in_flight(piece);
        }
    }
    // A skipped block goes to another source, and back to the same peer only without one
    let mut asked_again: HashSet<(u32, (u32, u32))> = HashSet::new();
    for (&pid, peer) in peers.iter() {
        for block in peer.outstanding.skipped(now, timeout) {
            let has_other_source = peers.iter().any(|(&other, source)| {
                other != pid
                    && !source.peer_choking
                    && !source.snubbing
                    && bitfield_has(&source.bitfield, block.0)
            });
            if !has_other_source {
                asked_again.insert((pid, block));
            }
        }
    }
    let mut canceled = 0;
    for (&pid, peer) in peers.iter_mut() {
        let delivers = peer.delivers(now, timeout);
        // Canceling what a slow peer is about to send wastes its bandwidth
        let overdue = peer.outstanding.take_overdue(now, |block| {
            if delivers && !asked_again.contains(&(pid, block)) {
                timeout * 4
            } else {
                timeout
            }
        });
        if overdue.is_empty() {
            continue;
        }
        if !delivers && !peer.snubbing {
            peer.mark_snubbed();
            peer.shrink_window(pipeline.0, pipeline.1);
        }
        canceled += overdue.len();
        for (index, begin, length) in overdue {
            remember_canceled_request(peer, (index, begin, length));
            let _ = peer.cmd_tx.try_send(PeerCommand::Send(Message::Cancel {
                index,
                begin,
                length,
            }));
        }
    }
    canceled
}

pub(super) fn remember_canceled_request(peer: &mut Peer, request: (u32, u32, u32)) {
    peer.canceled_requests.insert(request);
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PickStage {
    Preferred,
    Partial,
    Rarest,
    Endgame,
    Done,
}

pub(crate) fn bitfield_has(bitfield: &[u8], index: u32) -> bool {
    let i = index as usize;
    bitfield
        .get(i / 8)
        .is_some_and(|b| b & (1 << (7 - (i % 8))) != 0)
}

pub(super) fn drive_peer_with(
    pid: u32,
    peers: &mut HashMap<u32, Peer>,
    piece_tracker: &mut PieceTracker,
    chunk_tracker: &mut ChunkTracker,
    webseed_inflight: &HashSet<u32>,
    load: &mut RequestLoad,
) {
    let remaining_request_budget = TORRENT_REQUEST_BUDGET.saturating_sub(load.outstanding);
    let Some(peer) = peers.get_mut(&pid) else {
        return;
    };
    if !request_peer_eligible(peer) || remaining_request_budget == 0 {
        return;
    }
    let max_outstanding = if peer.snubbing {
        1
    } else {
        effective_request_limit(peer.max_outstanding, load.demand)
    };
    if peer.outstanding.len() >= max_outstanding {
        return;
    }
    let endgame = piece_tracker.requestable_remaining() == 0;
    chunk_tracker.set_endgame(endgame);
    let choked = peer.peer_choking;
    let mut request_slots = remaining_request_budget;

    let mut stage = PickStage::Preferred;
    let mut stage_list: Vec<u32> = if choked {
        peer.remote_allowed_fast.iter().copied().collect()
    } else {
        peer.last_piece
            .into_iter()
            .chain(peer.suggested_pieces.iter().copied())
            .collect()
    };
    let mut stage_idx = 0usize;
    let mut cursor = 0usize;
    let mut exhausted: HashSet<u32> = HashSet::new();
    let mut current: Option<crate::core::ValidPieceIndex> = None;
    let mut nothing_to_pick = false;
    let now = Instant::now();
    while peer.outstanding.len() < max_outstanding && request_slots > 0 {
        let piece = match current {
            Some(piece) => piece,
            None => {
                let next = loop {
                    let index = match stage {
                        PickStage::Preferred | PickStage::Partial | PickStage::Endgame => {
                            if let Some(&index) = stage_list.get(stage_idx) {
                                stage_idx += 1;
                                index
                            } else {
                                stage_idx = 0;
                                stage_list.clear();
                                stage = match stage {
                                    PickStage::Preferred if choked => PickStage::Done,
                                    PickStage::Preferred => {
                                        stage_list.extend(chunk_tracker.partial_pieces());
                                        PickStage::Partial
                                    }
                                    PickStage::Partial => PickStage::Rarest,
                                    _ => PickStage::Done,
                                };
                                continue;
                            }
                        }
                        PickStage::Rarest => {
                            match piece_tracker.next_requestable(&peer.bitfield, &mut cursor) {
                                Some(piece) => piece.get(),
                                None => {
                                    stage = if endgame {
                                        stage_list.extend(chunk_tracker.contested_pieces());
                                        stage_list.extend(webseed_inflight.iter().copied());
                                        if !stage_list.is_empty() {
                                            let len = stage_list.len();
                                            stage_list.rotate_left(pid as usize % len);
                                        }
                                        PickStage::Endgame
                                    } else {
                                        PickStage::Done
                                    };
                                    continue;
                                }
                            }
                        }
                        PickStage::Done => break None,
                    };
                    if exhausted.contains(&index)
                        || !bitfield_has(&peer.bitfield, index)
                        || peer.rests_from(index, now)
                    {
                        continue;
                    }
                    let Ok(piece) = piece_tracker.lengths().validate_piece(index) else {
                        continue;
                    };
                    if piece_tracker.is_requestable(piece)
                        || (endgame && piece_tracker.is_useful(piece))
                    {
                        break Some(piece);
                    }
                };
                let Some(piece) = next else {
                    nothing_to_pick = true;
                    break;
                };
                piece
            }
        };
        let outstanding = &peer.outstanding;
        let rejected = &peer.choke_rejected;
        let piece_id = piece.get();
        let asked = |chunk: u32| {
            let begin = chunk * crate::core::CHUNK_SIZE;
            (choked && rejected.contains(&(piece_id, begin)))
                || outstanding.contains_chunk(piece_id, begin)
        };
        match chunk_tracker.next_chunk_skipping(piece, pid, asked) {
            Some(chunk) => {
                let info = chunk.info;
                // try_send + rollback so one full writer queue cannot block the main loop
                let req = Message::Request {
                    index: info.piece_index.get(),
                    begin: info.offset,
                    length: info.size,
                };
                if peer.cmd_tx.try_send(PeerCommand::Send(req)).is_err() {
                    chunk_tracker.unrequest_chunk(
                        info.piece_index,
                        info.chunk_index,
                        chunk.prior_state,
                    );
                    if chunk_tracker.has_missing(piece) {
                        piece_tracker.clear_in_flight(piece);
                    }
                    break;
                }
                peer.outstanding
                    .insert(info.piece_index.get(), info.offset, info.size);
                peer.last_piece = Some(piece.get());
                request_slots -= 1;
                load.outstanding += 1;
                current = Some(piece);
                if !chunk_tracker.has_missing(piece) {
                    piece_tracker.mark_in_flight(piece);
                    if !endgame {
                        current = None;
                        exhausted.insert(piece.get());
                    }
                }
            }
            None => {
                current = None;
                if !chunk_tracker.has_missing(piece) {
                    piece_tracker.mark_in_flight(piece);
                }
                exhausted.insert(piece.get());
            }
        }
    }
    if nothing_to_pick
        && peer.outstanding.is_empty()
        && !piece_tracker.any_useful(&peer.bitfield)
        && peer
            .cmd_tx
            .try_send(PeerCommand::Send(Message::NotInterested))
            .is_ok()
    {
        peer.am_interested = false;
    }
}

pub(super) fn release_choked_requests(
    pid: u32,
    peer: &mut Peer,
    piece_tracker: &mut PieceTracker,
    chunk_tracker: &mut ChunkTracker,
    lengths: &Lengths,
) {
    for request in peer.outstanding.drain_all() {
        remember_canceled_request(peer, request);
        let (index, begin, _) = request;
        if let Ok(vpi) = lengths.validate_piece(index) {
            chunk_tracker.reject_chunk(vpi, begin / crate::core::CHUNK_SIZE, pid);
            if chunk_tracker.has_missing(vpi) {
                piece_tracker.clear_in_flight(vpi);
            }
        }
    }
}

pub(super) fn apply_request_reject(
    pid: u32,
    peer: &mut Peer,
    piece_tracker: &mut PieceTracker,
    chunk_tracker: &mut ChunkTracker,
    lengths: &Lengths,
    key: (u32, u32, u32),
    pipeline: (usize, usize),
) -> Option<bool> {
    let (index, begin, length) = key;
    // Peers answer in order, so this is the canceled request even if it was sent again since
    if peer.canceled_requests.remove(&key) {
        return Some(false);
    }
    if !peer.outstanding.remove_exact(index, begin, length) {
        return None;
    }
    if let Ok(vpi) = lengths.validate_piece(index) {
        chunk_tracker.reject_chunk(vpi, begin / crate::core::CHUNK_SIZE, pid);
        if chunk_tracker.has_missing(vpi) {
            piece_tracker.clear_in_flight(vpi);
        }
    }
    if peer.peer_choking {
        if peer.choke_rejected.len() < MAX_CHOKE_REJECTED {
            peer.choke_rejected.insert((index, begin));
        }
    } else {
        peer.consecutive_rejects = peer.consecutive_rejects.saturating_add(1);
        peer.shrink_window(pipeline.0, pipeline.1);
        peer.back_off_piece(index);
    }
    if peer.consecutive_rejects >= REJECT_SNUB_THRESHOLD && !peer.snubbing {
        peer.mark_snubbed();
        return Some(false);
    }
    Some(!peer.snubbing && !peer.peer_choking)
}

pub(super) fn drop_unwanted_partial_pieces(
    piece_tracker: &PieceTracker,
    chunk_tracker: &mut ChunkTracker,
    piece_assemblies: &mut HashMap<u32, PieceAssembly>,
    lengths: &Lengths,
) {
    let stale: Vec<u32> = chunk_tracker
        .partial_pieces()
        .filter(|&idx| !chunk_tracker.has_live_requests(idx))
        .filter(|&idx| {
            lengths
                .validate_piece(idx)
                .is_ok_and(|vpi| !piece_tracker.is_wanted(vpi))
        })
        .collect();
    for idx in stale {
        if let Ok(vpi) = lengths.validate_piece(idx) {
            chunk_tracker.forget_piece(vpi);
        }
        piece_assemblies.remove(&idx);
    }
}
