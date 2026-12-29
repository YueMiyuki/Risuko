use super::*;

use super::messages::Violation;

const MAX_EVENT_BATCH: usize = 64;

impl Actor {
    pub(super) fn on_peer_events(&mut self, pid: u32, event: PeerEvent) {
        let mut kicked: Vec<u32> = Vec::new();
        let mut slots_dirty = false;
        let mut current = Some((pid, event));
        let mut batch = 0usize;
        while let Some((pid, event)) = current {
            if self.on_peer_event(pid, event, &mut slots_dirty) && !kicked.contains(&pid) {
                kicked.push(pid);
            }
            batch += 1;
            if batch >= MAX_EVENT_BATCH {
                break;
            }
            current = self.events.try_recv().ok();
        }
        if slots_dirty && !self.run.paused {
            self.choker.dirty = true;
            fill_choke_slots(
                &mut self.swarm.peers,
                self.pieces.tracker.is_complete(),
                self.choker.optimistic,
            );
        }
        if !kicked.is_empty() && !self.is_busy_with_files() && self.pieces.can_request() {
            let mut load = RequestLoad::measure(&self.swarm.peers);
            for pid in kicked {
                drive_peer_with(
                    pid,
                    &mut self.swarm.peers,
                    &mut self.pieces.tracker,
                    &mut self.pieces.chunks,
                    &self.pieces.webseed_inflight,
                    &mut load,
                );
            }
        }
    }

    // True when the peer may now be asked for more
    pub(super) fn on_peer_event(
        &mut self,
        pid: u32,
        event: PeerEvent,
        slots_dirty: &mut bool,
    ) -> bool {
        if self.run.paused {
            match event {
                PeerEvent::Handshook { .. } => {
                    self.dial.pending.remove(&pid);
                    self.dial.cancel(pid);
                }
                PeerEvent::Disconnected { .. } => {
                    self.dial.pending.remove(&pid);
                    self.dial.finished(pid);
                }
                PeerEvent::Message(_) => {}
            }
            return false;
        }
        match event {
            PeerEvent::Handshook {
                encrypted,
                reserved,
                peer_id,
                utp,
                ..
            } => {
                self.on_handshook(pid, reserved, peer_id, PeerLink { encrypted, utp });
                false
            }
            PeerEvent::Message(message) => match self.on_message(pid, message, slots_dirty) {
                Ok(kick) => kick,
                Err(Violation) => {
                    if let Some(peer) = self.swarm.peers.get(&pid) {
                        abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
                    }
                    false
                }
            },
            PeerEvent::Disconnected { reason } => {
                self.on_disconnected(pid, &reason, slots_dirty);
                false
            }
        }
    }

    fn on_handshook(&mut self, pid: u32, reserved: [u8; 8], peer_id: Id20, link: PeerLink) {
        if self.swarm.peers.contains_key(&pid) {
            return;
        }
        let Some(mut lane) = self.dial.take_lane(pid) else {
            return;
        };
        let addr = self.dial.pending.remove(&pid).unwrap_or(lane.addr);
        let max_peers = self.cfg.max_peers;

        if self.cfg.blocklist.read().contains(addr.ip())
            || (self.cfg.private && !self.dial.tracker_authorized.contains(&addr))
        {
            self.dial.cancel(pid);
            self.dial.queues.known.remove(&addr);
            return;
        }

        let mut replaced = 0usize;
        match resolve_duplicate(
            &self.swarm.peers,
            addr.ip(),
            Some(peer_id),
            self.cfg.our_peer_id,
            true,
        ) {
            DuplicateAction::Keep => {}
            DuplicateAction::RejectNew => {
                self.dial.cancel(pid);
                if !self.swarm.peers.values().any(|p| p.has_addr(addr)) {
                    self.dial.queues.known.remove(&addr);
                }
                return;
            }
            DuplicateAction::ReplaceOld(old) => replaced = self.abort_peers(&old),
        }

        if self.swarm.peers.len().saturating_sub(replaced) >= max_peers {
            let known_useful = self.dial.useful.contains_key(&addr);
            schedule_peer_retry(addr, known_useful, 0, &mut self.dial.queues);
            self.dial.cancel(pid);
            refresh_peer_queue_state(&self.swarm, &mut self.dial);
            tracing::debug!("peer {addr} handshook after cap {max_peers} filled; scheduled retry");
            return;
        }
        let floor = self.cfg.pipeline_floor;
        let initial_window = self
            .dial
            .useful
            .get(&addr)
            .copied()
            .unwrap_or(floor)
            .clamp(floor, self.cfg.pipeline_cap);
        if initial_window > floor {
            tracing::debug!(
                target: "diag",
                "pipeline RESUME pid={pid} addr={addr} {floor}->{initial_window}"
            );
        }
        tracing::debug!(
            "peer connected: {addr} (encrypted={}, peers={}/{max_peers})",
            link.encrypted,
            self.swarm.peers.len() + 1
        );
        let mut peer = Peer::connected(
            addr,
            lane.tx.clone(),
            lane.piece_tx.clone(),
            self.pieces.lengths.piece_bitfield_bytes(),
            initial_window,
            self.cfg.pipeline_cap,
            true,
            reserved_bits::has(&reserved, reserved_bits::FAST),
            Some(peer_id),
        );
        peer.io_abort = lane.io_abort.take();
        peer.link = link;
        peer.route = lane.route;
        self.add_peer(pid, peer, reserved);
    }

    fn on_disconnected(&mut self, pid: u32, reason: &str, slots_dirty: &mut bool) {
        let pending_addr = self.dial.pending.remove(&pid);
        let was_pending_dial = pending_addr.is_some();
        let fd_backpressure = was_pending_dial && reason == crate::conn_budget::FD_EXHAUSTED_REASON;
        let dead = self.swarm.peers.get(&pid);
        let addr = pending_addr.or_else(|| dead.map(|peer| peer.addr));
        self.dial.finished(pid);
        let dead = self.swarm.remove(pid, &mut self.pieces);
        let peers = &self.swarm.peers;
        let live_elsewhere = pending_addr.is_some_and(|a| peers.values().any(|p| p.has_addr(a)));
        if let Some(a) = addr {
            tracing::debug!("peer {a} disconnected: {reason}");
            if was_pending_dial && !fd_backpressure && !live_elsewhere {
                try_initiate_holepunch(
                    a,
                    &self.swarm.pex_source,
                    &mut self.swarm.holepunch,
                    &self.swarm.peers,
                    Instant::now(),
                );
            }
        }
        let dial_addr = if live_elsewhere {
            None
        } else {
            pending_addr.or_else(|| dead.as_ref().and_then(|peer| peer.listen_addr))
        };
        if let Some(a) = dial_addr {
            self.settle_lost_address(a, dead.as_ref(), was_pending_dial, fd_backpressure);
        }
        if dead.is_some() {
            *slots_dirty = true;
            refresh_peer_queue_state(&self.swarm, &mut self.dial);
        }
    }

    // Decides whether the address of a lost connection is dialed again
    fn settle_lost_address(
        &mut self,
        addr: SocketAddr,
        dead: Option<&Peer>,
        was_pending_dial: bool,
        fd_backpressure: bool,
    ) {
        let useful_bytes = dead.map_or(0, |peer| peer.downloaded_total);
        let unproductive = dead.is_some_and(|peer| {
            peer.downloaded_total == 0
                && peer.uploaded_total.load(Ordering::Relaxed) == 0
                && peer.connected_at.elapsed() < UNPRODUCTIVE_PEER_LIFETIME
        });
        let dial = &mut self.dial;
        let failures = settle_dial_failures(
            &mut dial.failures,
            addr,
            fd_backpressure,
            was_pending_dial || unproductive,
        );
        let allowed = !self.cfg.private || dial.tracker_authorized.contains(&addr);
        if useful_bytes > 0 && allowed {
            let floor = self.cfg.pipeline_floor;
            let window = dead.map_or(floor, |peer| peer.max_outstanding);
            remember_useful_peer(
                &mut dial.useful,
                addr,
                window.clamp(floor, self.cfg.pipeline_cap),
            );
        }
        let known_useful = useful_bytes > 0 || dial.useful.contains_key(&addr);
        if allowed && (known_useful || failures < MAX_DIAL_FAILURES) {
            let starved = self.swarm.peers.is_empty() && !self.cfg.stats.lock().finished;
            let delay_failures = retry_failures(known_useful, starved, failures);
            schedule_peer_retry(addr, known_useful, delay_failures, &mut dial.queues);
            if known_useful {
                tracing::debug!(
                    "scheduled useful peer {addr} redial (delivered {useful_bytes} bytes, {failures} failed dials)"
                );
            }
        } else {
            if failures >= MAX_DIAL_FAILURES {
                dial.failures.remove(&addr);
                dial.useful.remove(&addr);
            }
            dial.queues.known.remove(&addr);
        }
    }
}
