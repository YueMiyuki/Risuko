use super::*;

pub(super) struct Clock {
    pub(super) tick: tokio::time::Interval,
    quiet: Option<Duration>,
    last_tick: Instant,
    sleep: SleepWatch,
    last_keepalive: Instant,
    last_snapshot: Option<Instant>,
    last_quality_pass: Instant,
    last_pex: Instant,
    pub(super) was_finished: bool,
    seen_ban_revision: u32,
    pub(super) downloaded: u64,
}

fn busy_interval() -> tokio::time::Interval {
    let mut tick = interval(TICK);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    tick
}

impl Clock {
    pub(super) fn new(ban_revision: u32) -> Self {
        let now = Instant::now();
        Self {
            tick: busy_interval(),
            quiet: None,
            last_tick: now,
            sleep: SleepWatch::new(SystemTime::now()),
            last_keepalive: now,
            last_snapshot: None,
            last_quality_pass: now,
            last_pex: now,
            was_finished: false,
            seen_ban_revision: ban_revision,
            downloaded: 0,
        }
    }

    pub(super) fn leave_quiet_if_changed(&mut self, period: Option<Duration>) {
        if self.quiet.is_some() && period != self.quiet {
            self.quiet = None;
            self.tick = busy_interval();
        }
    }
}

impl Actor {
    pub(super) fn on_tick(&mut self) {
        let now = Instant::now();
        self.cfg.storage.trim_read_cache();
        self.drop_banned_peers();
        let awake = now.duration_since(self.clock.last_tick);
        let dt = awake.as_secs_f32().max(0.001);
        self.clock.last_tick = now;
        if let Some(slept) = self.clock.sleep.observe(SystemTime::now(), awake) {
            let delay = Duration::from_secs(rand::rng().random_range(10..=40));
            self.disco.tracker_state.lock().advance(slept, delay);
            let resume_at = tokio::time::Instant::now() + delay;
            self.disco
                .dht_pace
                .send_modify(|pace| pace.resume_at = Some(resume_at));
        }
        if now.duration_since(self.clock.last_keepalive) >= KEEPALIVE_INTERVAL {
            self.clock.last_keepalive = now;
            for p in self.swarm.peers.values() {
                let _ = p.cmd_tx.try_send(PeerCommand::Send(Message::KeepAlive));
            }
        }
        let reclaimed = self.reclaim_requests(now);
        self.evict_peers(now);
        self.publish_finished_change();
        for p in self.swarm.peers.values_mut() {
            if !p.pending_haves.is_empty() {
                flush_pending_haves(p);
            }
            flush_owed_rejects(p);
        }
        self.choker.tick(
            &mut self.swarm.peers,
            self.pieces.tracker.is_complete(),
            now,
        );
        if !self.cfg.private && now.duration_since(self.clock.last_pex) >= PEX_INTERVAL {
            self.clock.last_pex = now;
            self.swarm.holepunch.prune(now);
            self.swarm.ip_budgets.prune(now);
            send_pex_updates(
                &mut self.swarm.peers,
                self.pieces.lengths.total_pieces() as usize,
            );
        }
        self.publish_stats(now, dt);
        self.log_tick(reclaimed, dt);
        self.clock.downloaded = 0;
        if !self.run.paused {
            self.drain_backlog();
        }
        if !self.is_busy_with_files() {
            self.pieces.tracker.refresh_order();
            self.pieces.drive_all(&mut self.swarm.peers);
            self.schedule_web_seeds();
        }
        self.enter_quiet();
    }

    fn drop_banned_peers(&mut self) {
        let list = self.cfg.blocklist.read();
        if list.ban_revision() == self.clock.seen_ban_revision {
            return;
        }
        self.clock.seen_ban_revision = list.ban_revision();
        for peer in self.swarm.peers.values() {
            if list.contains(peer.addr.ip()) {
                abort_peer_io(peer.io_abort.as_ref(), &peer.cmd_tx);
            }
        }
    }

    fn reclaim_requests(&mut self, now: Instant) -> usize {
        let queued_chunks = self.swarm.peers.values().map(|p| p.outstanding.len()).sum();
        let throttle = &self.cfg.recv_throttle;
        let timeout = request_timeout_for(
            tightest(throttle.global().limit_bps(), throttle.task().limit_bps()),
            queued_chunks,
        );
        reclaim_overdue_requests(
            &mut self.swarm.peers,
            &mut self.pieces.tracker,
            &mut self.pieces.chunks,
            now,
            timeout,
            (self.cfg.pipeline_floor, self.cfg.pipeline_cap),
        )
    }

    fn evict_peers(&mut self, now: Instant) {
        let mut to_evict: Vec<u32> = self
            .swarm
            .peers
            .iter()
            .filter(|(_, p)| {
                now.duration_since(p.last_recv) > PEER_IDLE_TIMEOUT
                    || p.snub_since
                        .is_some_and(|at| now.duration_since(at) > SNUB_EVICTION_TIMEOUT)
            })
            .map(|(&pid, _)| pid)
            .collect();
        let mut recycled: HashSet<u32> = HashSet::new();
        let mut redundant: Vec<u32> = std::mem::take(&mut self.swarm.inbound_evictions);
        if now.duration_since(self.clock.last_quality_pass) >= PEER_QUALITY_INTERVAL {
            self.clock.last_quality_pass = now;
            let queues = &self.dial.queues;
            let candidates_waiting = !queues.priority.is_empty() || !queues.backlog.is_empty();
            if candidates_waiting && self.swarm.peers.len() * 10 >= self.cfg.max_peers * 9 {
                let ranker = self.disco.ranker();
                let scope = RecycleScope {
                    complete: self.pieces.tracker.is_complete(),
                    now,
                    total_pieces: self.pieces.lengths.total_pieces() as usize,
                    ranker: &ranker,
                };
                redundant.extend(redundant_peers(
                    &self.swarm.peers,
                    scope,
                    MAX_QUALITY_EVICTIONS,
                ));
            }
        }
        for pid in redundant {
            if self.swarm.peers.contains_key(&pid) && !to_evict.contains(&pid) {
                recycled.insert(pid);
                to_evict.push(pid);
            }
        }

        let mut evicted_any = false;
        for pid in to_evict {
            let Some(p) = self.swarm.remove(pid, &mut self.pieces) else {
                continue;
            };
            evicted_any = true;
            if let Some(dial_addr) = p.listen_addr {
                self.retry_evicted(dial_addr, &p, recycled.contains(&pid));
            }
            self.swarm.holepunch.forget(&p.addr);
            abort_peer_io(p.io_abort.as_ref(), &p.cmd_tx);
            self.choker.dirty = true;
        }
        if evicted_any {
            refresh_peer_queue_state(&self.swarm, &mut self.dial);
        }
    }

    fn retry_evicted(&mut self, addr: SocketAddr, peer: &Peer, recycled: bool) {
        let dial = &mut self.dial;
        if peer.downloaded_total > 0 {
            remember_useful_peer(
                &mut dial.useful,
                addr,
                peer.max_outstanding
                    .clamp(self.cfg.pipeline_floor, self.cfg.pipeline_cap),
            );
        }
        let known_useful = dial.useful.contains_key(&addr);
        let idle = peer.downloaded_total == 0 && peer.uploaded_total.load(Ordering::Relaxed) == 0;
        let mut failures = if idle {
            bump_dial_failures(&mut dial.failures, addr)
        } else {
            0
        };
        if recycled {
            failures = failures.max(2);
        }
        if known_useful || failures < MAX_DIAL_FAILURES {
            let starved = self.swarm.peers.is_empty() && !self.cfg.stats.lock().finished;
            schedule_peer_retry(
                addr,
                known_useful,
                retry_failures(known_useful, starved, failures),
                &mut dial.queues,
            );
        }
    }

    // Upload-only peers, trackers and the DHT all care whether the download is done
    fn publish_finished_change(&mut self) {
        let finished = self.cfg.stats.lock().finished;
        if finished != self.clock.was_finished {
            self.clock.was_finished = finished;
            self.cfg.upload_only.store(finished, Ordering::Relaxed);
            if finished {
                self.disco.tracker_state.lock().announce_now(true);
            }
            for p in self.swarm.peers.values().filter(|p| p.ext_seen) {
                let _ = p.cmd_tx.try_send(PeerCommand::Send(Message::Extended {
                    ext_id: EXT_HANDSHAKE_ID,
                    payload: self.cfg.our_ext.build(p.addr.ip(), Some(finished)).encode(),
                }));
            }
        }
        let relaxed = finished || self.swarm.peers.len() * 2 >= self.cfg.max_peers;
        self.disco
            .dht_pace
            .send_if_modified(|pace| std::mem::replace(&mut pace.relaxed, relaxed) != relaxed);
    }

    fn publish_stats(&mut self, now: Instant, dt: f32) {
        let snapshots = self.peer_snapshots(now);
        note_failed_flush(&self.cfg.storage, &self.cfg.stats);
        let mut s = self.cfg.stats.lock();
        let uploaded = self.cfg.upload_tick.swap(0, Ordering::Relaxed);
        let downloaded = self.clock.downloaded;
        s.session_downloaded = s.session_downloaded.saturating_add(downloaded);
        s.live_mut().update(downloaded, uploaded, dt);
        s.live_mut().snapshot.peer_stats.live = self.swarm.peers.len() as u32;
        if let Some(snapshots) = snapshots {
            s.set_peers(snapshots);
        }
    }

    fn peer_snapshots(&mut self, now: Instant) -> Option<Vec<PeerSnapshot>> {
        let dt = match self.clock.last_snapshot {
            Some(last) if now.duration_since(last) < PEER_SNAPSHOT_INTERVAL => return None,
            Some(last) => now.duration_since(last).as_secs_f64().max(0.001),
            None => PEER_SNAPSHOT_INTERVAL.as_secs_f64(),
        };
        self.clock.last_snapshot = Some(now);
        let total_pieces = self.pieces.lengths.total_pieces() as usize;
        Some(
            self.swarm
                .peers
                .values_mut()
                .map(|p| p.snapshot(dt, total_pieces))
                .collect(),
        )
    }

    fn log_tick(&self, reclaimed: usize, dt: f32) {
        if !tracing::enabled!(target: "diag", tracing::Level::DEBUG) {
            return;
        }
        let peers = &self.swarm.peers;
        let RequestLoad {
            demand,
            outstanding,
        } = RequestLoad::measure(peers);
        let eligible = || peers.values().filter(|peer| request_peer_eligible(peer));
        tracing::debug!(
            target: "diag",
            "TICK summary peers={} pending_dials={} known={} backlog={} endgame={} dl_bytes_tick={} pending_chunks={} outstanding_requests={outstanding} active_request_peers={} snubbed_peers={} max_pipeline={} max_effective_pipeline={} reclaimed_requests={reclaimed} request_budget={TORRENT_REQUEST_BUDGET} dt_ms={:.0}",
            peers.len(),
            self.dial.pending.len(),
            self.dial.queues.known.len(),
            self.dial.queues.backlog.len(),
            self.pieces.chunks.endgame(),
            self.clock.downloaded,
            self.pieces.chunks.pending_chunks(),
            eligible().count(),
            peers.values().filter(|peer| peer.snubbing).count(),
            peers.values().map(|peer| peer.max_outstanding).max().unwrap_or(0),
            eligible()
                .map(|peer| effective_request_limit(peer.max_outstanding, demand))
                .max()
                .unwrap_or(0),
            f64::from(dt) * 1000.0
        );
    }

    // A torrent with nothing to do ticks slowly and drops what it only kept to be watched
    fn enter_quiet(&mut self) {
        if self.clock.quiet.is_some() {
            return;
        }
        let Some(period) = self.quiet_period() else {
            return;
        };
        self.clock.quiet = Some(period);
        self.clock.tick = interval_at(tokio::time::Instant::now() + period, period);
        self.clock
            .tick
            .set_missed_tick_behavior(MissedTickBehavior::Skip);
        let mut s = self.cfg.stats.lock();
        s.live = Some(LiveStats::default());
        s.clear_peers();
        drop(s);
        if self.run.paused {
            self.cfg.storage.invalidate_read_cache();
        }
    }
}
