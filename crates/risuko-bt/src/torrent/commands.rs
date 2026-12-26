use super::*;

impl Actor {
    pub(super) async fn on_command(&mut self, command: TorrentCommand) -> Option<Ending> {
        match command {
            TorrentCommand::AddPeer(candidate) => {
                if self.offer_candidate(candidate, false) {
                    self.drain_backlog();
                }
            }
            TorrentCommand::AddInboundPeer(inbound) => self.on_inbound(inbound),
            TorrentCommand::PauseIfHalted(ack)
                if !halt_pause_is_due(
                    self.run.paused,
                    self.pieces.disk.halted.is_some(),
                    self.cfg.upload_read_failures.load(Ordering::Relaxed),
                ) =>
            {
                let _ = ack.send(());
            }
            TorrentCommand::Pause(ack) | TorrentCommand::PauseIfHalted(ack) => {
                self.pause().await;
                let _ = ack.send(());
            }
            TorrentCommand::Unpause(ack) => {
                self.unpause().await;
                let _ = ack.send(());
            }
            TorrentCommand::ReconfigureP2p {
                proxy,
                replace_proxy,
                dht,
                ack,
            } => {
                self.disco.generation.bump();
                self.disco.webseed_tasks.shutdown().await;
                self.pieces.release_webseed_inflight();
                let scanning = self.check.is_running();
                self.disco
                    .reroute(
                        replace_proxy.then_some(proxy),
                        dht,
                        self.run.paused,
                        scanning,
                    )
                    .await;
                let _ = ack.send(());
            }
            TorrentCommand::SetOnlyFiles { files, ack } => {
                let applied = self.set_only_files(files).await;
                self.refresh_needs();
                let _ = ack.send(applied);
            }
            TorrentCommand::AddTrackers { urls, ack } => {
                let added = self.disco.add_trackers(urls);
                if added > 0 && !self.is_busy_with_files() {
                    self.disco.start_trackers();
                }
                let _ = ack.send(added);
            }
            TorrentCommand::ApplyBlocklist { ack } => {
                let dropped = apply_blocklist_to_torrent(
                    &self.cfg.blocklist,
                    &mut self.swarm,
                    &mut self.dial,
                    &mut self.pieces,
                );
                self.choker.dirty = true;
                let _ = ack.send(dropped);
            }
            TorrentCommand::Pieces(ack) => {
                let _ = ack.send(self.pieces.tracker.bitfield());
            }
            TorrentCommand::FileStamps(ack) => {
                let stamps = if self.check.is_running()
                    || self.pieces.disk.halted.is_some()
                    || !self.pieces.disk.is_empty()
                    || !has_every_piece(&self.pieces.tracker, &self.pieces.lengths)
                {
                    None
                } else {
                    stamp_complete_files(&self.cfg.storage, &self.cfg.meta.info).await
                };
                note_failed_flush(&self.cfg.storage, &self.cfg.stats);
                let _ = ack.send(stamps);
            }
            TorrentCommand::Stop { record, ack } => {
                self.cfg.storage.invalidate_read_cache();
                self.disco.generation.bump();
                return Some(Ending::Stopped { record, ack });
            }
            TorrentCommand::Remove(ack, done) => {
                self.cfg.storage.invalidate_read_cache();
                self.disco.generation.bump();
                return Some(Ending::Removed {
                    ack,
                    done: Some(done),
                });
            }
        }
        None
    }

    // True when the address was queued and dialing may start
    fn offer_candidate(&mut self, candidate: PeerCandidate, capped: bool) -> bool {
        let PeerCandidate { addr, source } = candidate;
        let private = self.cfg.private;
        let dial = &mut self.dial;
        if private && source == PeerSource::Tracker {
            authorize_tracker_peer(&mut dial.tracker_authorized, &dial.queues.known, addr);
        }
        if !peer_source_allowed(private, source, addr, &dial.tracker_authorized) {
            return false;
        }
        let useful = dial.useful.contains_key(&addr);
        let queued = if capped {
            queue_sourced_candidate(addr, source, useful, &mut dial.queues, &self.cfg.blocklist)
        } else {
            enqueue_peer_candidate(addr, useful, &mut dial.queues, &self.cfg.blocklist)
        };
        queued && !self.run.paused
    }

    pub(super) fn on_found(&mut self, envelope: PeerEnvelope) {
        if !self.disco.generation.is_current(envelope.generation) {
            return;
        }
        if envelope.mse_first {
            if self.dial.mse_first.len() >= MAX_MSE_FIRST_ADDRS {
                self.dial.mse_first.clear();
            }
            self.dial.mse_first.insert(envelope.candidate.addr);
        }
        if self.offer_candidate(envelope.candidate, true) {
            self.drain_backlog();
        }
    }

    // BEP 27: peers of the old tracker tier are dropped before the new ones arrive
    pub(super) fn on_tier_change(&mut self, ack: oneshot::Sender<()>) {
        self.disco.generation.bump();
        self.dial.tracker_authorized.clear();
        self.disco.forget_found_peers();
        self.dial.queues.forget_waiting();
        self.dial.abort_pending();
        for peer in self.swarm.peers.values() {
            abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
        }
        let _ = ack.send(());
    }

    async fn pause(&mut self) {
        self.disco.generation.bump();
        self.run.paused = true;
        self.check.set_held(true);
        self.disco.pause();

        let mut candidates = pause_teardown_live_peers(
            &mut self.swarm,
            &mut self.dial,
            &mut self.pieces,
            (self.cfg.pipeline_floor, self.cfg.pipeline_cap),
        );
        candidates.extend(self.dial.stop_all().await);
        self.disco.webseed_tasks.shutdown().await;
        self.pieces.release_webseed_inflight();

        for addr in candidates {
            if self.dial.useful.contains_key(&addr) {
                self.dial.queues.priority.push_back(addr);
            } else {
                self.dial.queues.backlog.push_back(addr);
            }
        }
        refresh_peer_queue_state(&self.swarm, &mut self.dial);
        self.swarm.pex_source.clear();
        self.swarm.holepunch.clear();
        self.publish_no_peers();
        while let Some(result) = self.pieces.disk.join_next().await {
            match result {
                Ok(result) => {
                    if self.apply_verify(result).await.is_some() {
                        self.run.recheck_on_resume = true;
                    }
                }
                Err(e) if !e.is_cancelled() => {
                    tracing::warn!("piece write/verify task failed during pause: {e}");
                }
                Err(_) => {}
            }
        }
        if let Err(e) = self.cfg.storage.close_handles().await {
            tracing::warn!("failed to close storage handles on pause: {e}");
            self.run.recheck_on_resume = true;
        }
        note_failed_flush(&self.cfg.storage, &self.cfg.stats);
    }

    async fn unpause(&mut self) {
        self.run.paused = false;
        self.check.set_held(false);
        self.pieces.disk.resume();
        self.cfg.stats.lock().clear_error();
        self.cfg.upload_read_failures.store(0, Ordering::Relaxed);
        self.disco.resume();
        if self.run.selection_error.take().is_some() {
            let files = self.run.requested_files.clone();
            if let Err(e) = self.set_only_files(files).await {
                tracing::warn!("file selection for {}: {e}", self.cfg.info_hash);
                let error = format!("Could not prepare the selected files: {e}");
                self.pieces.disk.halt(error.clone());
                {
                    let mut s = self.cfg.stats.lock();
                    s.set_error(error.clone(), true);
                    s.finished = false;
                }
                self.run.selection_error = Some(error);
            }
        }
        if std::mem::take(&mut self.run.recheck_on_resume) {
            tracing::info!("re-verifying the files of {}", self.cfg.info_hash);
            self.restart_check().await;
        }
        if !self.check.is_running() {
            self.finish_if_complete().await;
        }
        if !self.check.is_running() {
            self.disco.start_trackers();
        }
        self.disco.start_dht();
        self.drain_backlog();
    }

    async fn set_only_files(&mut self, files: Option<Vec<usize>>) -> Result<(), String> {
        self.run.requested_files = files.clone();
        let scanning = self.check.is_running();
        let selected = select_files(
            &self.cfg.storage,
            files,
            &mut self.pieces,
            &self.cfg.stats,
            scanning,
        )
        .await;
        self.run.only_files = selected.only_files;
        self.check.select(self.run.only_files.as_deref());
        if selected.applied.is_ok() {
            self.run.selection_error = None;
        }
        if let Some(error) = selected.flush_error {
            self.halt_for_recheck(error);
        }
        selected.applied
    }

    async fn restart_check(&mut self) {
        self.check.abort(&self.cfg.storage).await;
        self.pieces
            .reset(self.cfg.storage.layout(), self.run.only_files.as_deref());
        {
            let mut s = self.cfg.stats.lock();
            s.file_progress = Arc::new(vec![0; self.cfg.storage.layout().files().len()]);
            s.progress_bytes = 0;
            s.left_bytes = self.pieces.tracker.bytes_left();
            s.file_scan = FileScan::Pending;
            s.finished = false;
        }
        let input = self.scan_input();
        self.check.restart(input).await;
    }
}
