use super::*;

impl Actor {
    pub(super) async fn apply_verify(&mut self, result: VerifyResult) -> Option<String> {
        process_verify_result(
            result,
            &mut self.pieces,
            &mut self.swarm.peers,
            &self.cfg.storage,
            &self.cfg.stats,
            &self.cfg.blocklist,
        )
        .await
    }

    // Downloading stops until the files are checked again on resume
    pub(super) fn halt_for_recheck(&mut self, error: String) {
        tracing::error!(
            "torrent {}: downloading stopped: {error}",
            self.cfg.info_hash
        );
        self.pieces.disk.halt(error);
        self.run.recheck_on_resume = true;
    }

    async fn record_piece(&mut self, result: VerifyResult) {
        if let Some(halt) = self.pieces.disk.record_write(&result) {
            tracing::error!(
                "torrent {}: downloading stopped: {}",
                self.cfg.info_hash,
                halt.error
            );
            self.cfg.stats.lock().set_error(halt.error, halt.storage);
        }
        if let Some(error) = self.apply_verify(result).await {
            self.halt_for_recheck(error);
        }
    }

    pub(super) async fn on_written(&mut self, first: Result<VerifyResult, tokio::task::JoinError>) {
        let mut next = Some(first);
        let mut verified_any = false;
        while let Some(result) = next {
            match result {
                Ok(result) => {
                    self.record_piece(result).await;
                    verified_any = true;
                }
                Err(e) if !e.is_cancelled() => {
                    tracing::warn!("piece write/verify task failed: {e}");
                }
                Err(_) => {}
            }
            next = self.pieces.disk.try_join_next();
        }
        if verified_any && !self.is_busy_with_files() {
            self.pieces.drive_all(&mut self.swarm.peers);
        }
    }

    pub(super) async fn on_web_seeded(
        &mut self,
        batch: Result<WebSeedBatchResult, tokio::task::JoinError>,
    ) {
        let batch = match batch {
            Ok(batch) => batch,
            Err(e) => {
                if !e.is_cancelled() {
                    tracing::warn!("WebSeed worker failed: {e}");
                }
                return;
            }
        };
        if !self.disco.generation.is_current(batch.generation) {
            return;
        }
        for result in batch.pieces {
            self.pieces.webseed_inflight.remove(&result.piece_index);
            if result.verify_ok && result.write_error.is_none() {
                if let Ok(vpi) = self.pieces.lengths.validate_piece(result.piece_index) {
                    self.clock.downloaded += u64::from(self.pieces.lengths.piece_length_of(vpi));
                }
            }
            self.record_piece(result).await;
        }
        if !self.is_busy_with_files() {
            self.pieces.drive_all(&mut self.swarm.peers);
            self.schedule_web_seeds();
        }
    }

    pub(super) fn schedule_web_seeds(&mut self) {
        if let Some(ctx) = self.disco.webseed.as_ref() {
            schedule_webseed_workers(
                &mut self.disco.webseed_tasks,
                &mut self.pieces.webseed_inflight,
                &mut self.pieces.tracker,
                &self.pieces.chunks,
                ctx,
                self.pieces.disk.halted.is_some(),
            );
        }
    }

    pub(super) async fn finish_if_complete(&mut self) {
        let error = finish_if_complete(
            &self.cfg.storage,
            &self.cfg.stats,
            self.pieces.tracker.is_complete(),
            self.pieces.disk.halted.is_some(),
        )
        .await;
        if let Some(error) = error {
            self.halt_for_recheck(error);
        }
    }

    pub(super) async fn on_scanned(&mut self, found: Vec<u32>) {
        let mut newly_local = Vec::with_capacity(found.len());
        let mut completed_files = Vec::new();
        {
            let mut s = self.cfg.stats.lock();
            for index in found {
                let Ok(vpi) = self.pieces.lengths.validate_piece(index) else {
                    continue;
                };
                if mark_verified_piece_local(&mut self.pieces.tracker, vpi) {
                    completed_files.extend(add_piece_progress(
                        &mut s,
                        &self.pieces.lengths,
                        self.cfg.storage.layout(),
                        vpi,
                    ));
                    newly_local.push(index);
                }
            }
            s.left_bytes = self.pieces.tracker.bytes_left();
        }
        self.cfg.storage.files_completed(&completed_files).await;
        if !self.swarm.peers.is_empty() {
            for index in newly_local {
                broadcast_have(&mut self.swarm.peers, index);
            }
        }
    }

    pub(super) async fn on_scan_done(&mut self) {
        let only_empty = has_every_piece(&self.pieces.tracker, &self.pieces.lengths);
        let Some(prepared) = self
            .check
            .finish(
                &self.cfg.storage,
                self.run.only_files.as_deref(),
                only_empty,
            )
            .await
        else {
            return;
        };
        if let Some(Err(e)) = prepared {
            tracing::warn!("preallocate failed for {}: {e}", self.cfg.info_hash);
            if let StorageError::Io(ref io_err) = e {
                if matches!(
                    io_err.kind(),
                    std::io::ErrorKind::AlreadyExists | std::io::ErrorKind::InvalidInput
                ) {
                    let msg = format!("Could not prepare download files: {io_err}");
                    self.cfg.stats.lock().error = Some(msg.clone());
                    self.pieces.disk.halt(msg);
                }
            }
        }
        self.cfg.stats.lock().left_bytes = self.pieces.tracker.bytes_left();
        note_failed_flush(&self.cfg.storage, &self.cfg.stats);
        self.finish_if_complete().await;
        // After the finished flag, or a poll in between would miss it
        self.cfg.stats.lock().file_scan = FileScan::Done;
        self.pieces.tracker.refresh_order();
        self.refresh_needs();
        if !self.run.paused {
            self.disco.start_trackers();
            self.drain_backlog();
        }
    }

    pub(super) fn refresh_needs(&mut self) {
        for peer in self.swarm.peers.values_mut() {
            refresh_peer_needs(peer, &self.pieces.tracker, &self.pieces.lengths);
        }
    }

    pub(super) fn publish_no_peers(&self) {
        let mut stats = self.cfg.stats.lock();
        stats.live_mut().snapshot.peer_stats.live = 0;
        stats.clear_peers();
    }
}
