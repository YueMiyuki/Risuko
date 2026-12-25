use super::*;

pub(super) struct Discovery {
    info_hash: Id20,
    private: bool,
    listen_port: u16,
    meta: Arc<TorrentMeta>,
    lengths: Lengths,
    storage: Arc<FilesystemStorage>,
    verifier: PieceVerifier,
    recv_throttle: Throttle,
    pub(super) generation: GenerationToken,
    pub(super) peer_tx: mpsc::Sender<PeerEnvelope>,
    pub(super) peer_rx: mpsc::Receiver<PeerEnvelope>,
    pub(super) tier_change_rx: mpsc::Receiver<oneshot::Sender<()>>,
    pub(super) proxy: Option<risuko_http::ProxyConnector>,
    pub(super) dht: Option<Arc<crate::dht::Dht>>,
    dht_task: Option<tokio::task::JoinHandle<()>>,
    pub(super) dht_pace: watch::Sender<DhtPace>,
    announce_hashes: Vec<Id20>,
    pub(super) tracker_state: Arc<Mutex<TrackerLifecycle>>,
    tracker_ctx: TrackerCtx,
    tiers: Vec<Vec<String>>,
    urls: Vec<String>,
    pub(super) pollers: TrackerPollers,
    // The STOPPED announces of a pause or of the torrent this one replaces
    pub(super) previous_stop: Option<tokio::task::JoinHandle<()>>,
    pub(super) webseed: Option<WebSeedContext>,
    pub(super) webseed_tasks: tokio::task::JoinSet<WebSeedBatchResult>,
}

pub(super) struct DiscoverySetup<'a> {
    pub(super) init: &'a TorrentInit,
    pub(super) announce_hashes: Vec<Id20>,
    pub(super) our_peer_id: Id20,
    pub(super) listen_port: u16,
    pub(super) storage: Arc<FilesystemStorage>,
    pub(super) stats: Arc<Mutex<TorrentStats>>,
    pub(super) previous_removal: Option<watch::Receiver<()>>,
}

impl Discovery {
    pub(super) fn new(setup: DiscoverySetup<'_>) -> Self {
        let DiscoverySetup {
            init,
            announce_hashes,
            our_peer_id,
            listen_port,
            storage,
            stats,
            previous_removal,
        } = setup;
        let info_hash = init.meta.info_hash;
        let private = init.meta.info.private;
        let generation = GenerationToken::new();
        let (peer_tx, peer_rx) = mpsc::channel(256);
        let (tier_change_tx, tier_change_rx) = mpsc::channel(4);
        let (tiers, obfuscated_tiers) = collect_announce_tiers(&init.meta);
        let tracker_state = Arc::new(Mutex::new(TrackerLifecycle::default()));
        let tracker_ctx = TrackerCtx {
            tx: peer_tx.clone(),
            peer_id: our_peer_id,
            key: rand::rng().random::<u32>(),
            port: listen_port,
            stats,
            proxy: None,
            lifecycle: Arc::clone(&tracker_state),
            tier_change_tx: private.then_some(tier_change_tx),
            source_addr: init.tracker_source_addr,
            generation: generation.clone(),
            obfuscated_tiers,
            ranker_for: PeerRanker::observed,
        };
        let previous_stop = previous_removal.map(|mut removed| {
            tracker_state.lock().stopping = Some(removed.clone());
            tokio::spawn(async move {
                let _ = removed.changed().await;
            })
        });
        let dht = init.dht.clone().filter(|_| !private);
        let mut discovery = Self {
            info_hash,
            private,
            listen_port,
            meta: Arc::clone(&init.meta),
            lengths: init.lengths,
            storage,
            verifier: init.verifier.clone(),
            recv_throttle: init.limits.down.clone(),
            generation,
            peer_tx,
            peer_rx,
            tier_change_rx,
            proxy: init.p2p_proxy.clone(),
            dht,
            dht_task: None,
            dht_pace: watch::channel(DhtPace::default()).0,
            announce_hashes,
            tracker_state,
            tracker_ctx,
            urls: flatten_tracker_tiers(&tiers),
            tiers,
            pollers: TrackerPollers::idle(),
            previous_stop,
            webseed: None,
            webseed_tasks: tokio::task::JoinSet::new(),
        };
        discovery.build_webseed();
        if let Some(dht) = &discovery.dht {
            dht.set_private(info_hash, private);
            dht.add_bootstrap_nodes(init.meta.bootstrap_nodes.clone());
            dht.add_bootstrap_hosts(init.meta.bootstrap_hosts.clone());
        }
        discovery.start_dht();
        discovery
    }

    pub(super) fn route(&self) -> Route {
        Route::of(self.proxy.as_ref())
    }

    pub(super) fn ranker(&self) -> PeerRanker {
        PeerRanker::observed(self.route(), self.listen_port)
    }

    fn build_webseed(&mut self) {
        self.webseed = None;
        if self.private || self.meta.url_list.is_empty() {
            return;
        }
        match build_webseed_client(self.proxy.as_ref()) {
            Ok(client) => {
                self.webseed = Some(WebSeedContext::new(
                    client,
                    self.meta.url_list.clone(),
                    Arc::clone(&self.meta),
                    Arc::clone(&self.storage),
                    self.verifier.clone(),
                    self.lengths,
                    self.generation.clone(),
                    self.recv_throttle.clone(),
                ))
            }
            Err(e) => tracing::warn!(
                "torrent {}: unable to initialize WebSeed client: {e}",
                self.info_hash
            ),
        }
    }

    pub(super) fn start_trackers(&mut self) {
        if !self.pollers.is_empty() {
            return;
        }
        self.pollers = spawn_tracker_tier_pollers(
            TrackerCtx {
                proxy: self.proxy.clone(),
                ..self.tracker_ctx.clone()
            },
            self.tiers.clone(),
            &self.announce_hashes,
        );
    }

    pub(super) fn add_trackers(&mut self, urls: Vec<String>) -> usize {
        if self.private {
            return 0;
        }
        let new_urls = normalize_tracker_urls(urls, &self.urls);
        let added = new_urls.len();
        if added > 0 {
            self.urls.extend(new_urls.iter().cloned());
            self.tracker_state.lock().append_tier(&new_urls);
            self.tiers.push(new_urls);
        }
        added
    }

    pub(super) fn start_dht(&mut self) {
        if self.dht_task.is_some() {
            return;
        }
        let Some(dht) = self.dht.clone() else {
            return;
        };
        self.dht_task = Some(spawn_dht_poller(
            dht,
            self.announce_hashes.clone(),
            self.listen_port,
            self.route(),
            self.peer_tx.clone(),
            self.generation.clone(),
            self.dht_pace.subscribe(),
        ));
    }

    pub(super) fn stop_dht(&mut self) {
        if let Some(task) = self.dht_task.take() {
            task.abort();
        }
    }

    pub(super) fn forget_found_peers(&mut self) {
        while self.peer_rx.try_recv().is_ok() {}
    }

    // Stops looking for peers; the STOPPED announces run on in the background
    pub(super) fn pause(&mut self) {
        let mut stopping = std::mem::replace(&mut self.pollers, TrackerPollers::idle());
        stopping.signal_shutdown(true);
        let previous = self.previous_stop.take();
        let done = self.tracker_state.lock().begin_stop();
        self.previous_stop = Some(tokio::spawn(async move {
            let _done = done;
            if let Some(previous) = previous {
                let _ = previous.await;
            }
            stopping.join().await;
        }));
        self.stop_dht();
        self.forget_found_peers();
    }

    pub(super) fn resume(&mut self) {
        let mut lifecycle = self.tracker_state.lock();
        lifecycle.retry_failed_now();
        lifecycle.announce_now(false);
    }

    pub(super) async fn reroute(
        &mut self,
        proxy: Option<Option<risuko_http::ProxyConnector>>,
        dht: Option<Arc<crate::dht::Dht>>,
        paused: bool,
        scanning: bool,
    ) {
        let replace_proxy = proxy.is_some();
        if let Some(proxy) = proxy {
            self.proxy = proxy;
            self.build_webseed();
        }
        self.stop_dht();
        self.forget_found_peers();
        if let Some(dht) = &dht {
            dht.set_private(self.info_hash, self.private);
        }
        self.dht = dht.filter(|_| !self.private);
        if !paused {
            self.start_dht();
        }
        if replace_proxy {
            self.pollers.shutdown(false).await;
            self.tracker_state.lock().retry_failed_now();
            if !paused && !scanning {
                self.start_trackers();
            }
        }
    }
}
