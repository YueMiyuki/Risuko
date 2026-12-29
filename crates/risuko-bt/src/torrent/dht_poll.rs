use super::*;

pub(super) fn dht_announce_due(last_announce: Option<Instant>, now: Instant) -> bool {
    last_announce.is_none_or(|at| now.saturating_duration_since(at) >= DHT_ANNOUNCE_INTERVAL)
}

pub(super) fn dht_announce_targets(
    info_hashes: &[Id20],
    last_announce: &[Option<Instant>],
    listen_port: u16,
    now: Instant,
) -> Vec<(Id20, Option<u16>)> {
    info_hashes
        .iter()
        .zip(last_announce)
        .map(|(&info_hash, &at)| (info_hash, dht_announce_due(at, now).then_some(listen_port)))
        .collect()
}

pub(super) fn record_dht_announces(
    last_announce: &mut [Option<Instant>],
    targets: &[(Id20, Option<u16>)],
    announced: &[bool],
    now: Instant,
) {
    for ((last, (_, port)), &sent) in last_announce.iter_mut().zip(targets).zip(announced) {
        if sent && port.is_some() {
            *last = Some(now);
        }
    }
}

pub(super) async fn dht_poll_round(
    targets: &[(Id20, Option<u16>)],
    peer_tx: &mpsc::Sender<PeerEnvelope>,
    generation: &GenerationToken,
    order: impl Fn(&mut [SocketAddr]),
    lookup: impl Fn(Id20, Option<u16>) -> (mpsc::UnboundedReceiver<SocketAddr>, oneshot::Receiver<bool>),
) -> Option<Vec<bool>> {
    let mut announced = Vec::with_capacity(targets.len());
    let mut burst = Vec::new();
    for &(info_hash, announce_port) in targets {
        let (mut peers, sent) = lookup(info_hash, announce_port);
        while let Some(addr) = peers.recv().await {
            burst.push(addr);
            while burst.len() < MAX_DHT_BURST {
                let Ok(next) = peers.try_recv() else { break };
                burst.push(next);
            }
            order(&mut burst);
            for addr in burst.drain(..) {
                let candidate_generation = generation.current();
                if peer_tx
                    .send(PeerEnvelope {
                        generation: candidate_generation,
                        candidate: PeerCandidate {
                            addr,
                            source: PeerSource::Dht,
                        },
                        mse_first: false,
                    })
                    .await
                    .is_err()
                {
                    return None;
                }
            }
        }
        announced.push(sent.await.unwrap_or(false));
    }
    Some(announced)
}

#[derive(Clone, Copy, Default)]
pub(super) struct DhtPace {
    pub(super) relaxed: bool,
    pub(super) resume_at: Option<tokio::time::Instant>,
}

pub(super) async fn wait_for_dht_round(
    pace: &mut watch::Receiver<DhtPace>,
    resumed_at: &mut Option<tokio::time::Instant>,
    early_retry: Option<Duration>,
) -> Option<bool> {
    let ended = tokio::time::Instant::now();
    let jittered = |base: Duration, spread: u64| {
        base + Duration::from_secs(rand::rng().random_range(0..=spread))
    };
    let normal = jittered(DHT_POLL_INTERVAL, 30);
    let mut due = ended
        + if pace.borrow().relaxed {
            jittered(DHT_RELAXED_INTERVAL, 60)
        } else {
            early_retry.unwrap_or(normal)
        };
    let mut resumed = false;
    loop {
        let current = *pace.borrow_and_update();
        if !current.relaxed && !resumed {
            due = due.min(ended + normal);
        }
        if current.resume_at != *resumed_at {
            *resumed_at = current.resume_at;
            if let Some(at) = current.resume_at {
                // A device dozing in short slices signals again before the delay is over
                due = if resumed { due.min(at) } else { at };
                resumed = true;
            }
        }
        tokio::select! {
            _ = tokio::time::sleep_until(due) => return Some(resumed),
            changed = pace.changed() => changed.ok()?,
        }
    }
}

pub(super) struct SleepWatch {
    wall: SystemTime,
    slept: Duration,
}

impl SleepWatch {
    pub(super) fn new(wall: SystemTime) -> Self {
        Self {
            wall,
            slept: Duration::ZERO,
        }
    }

    // Instant stops during suspend on Unix, and Android suspends in many short slices
    pub(super) fn observe(&mut self, wall: SystemTime, awake: Duration) -> Option<Duration> {
        let passed = wall.duration_since(self.wall).unwrap_or_default();
        self.wall = wall;
        let gap = passed.saturating_sub(awake);
        if gap >= SLEEP_GAP_FLOOR {
            self.slept = self.slept.saturating_add(gap);
        }
        (self.slept >= SLEEP_CATCH_UP).then(|| std::mem::take(&mut self.slept))
    }
}

pub(super) fn spawn_dht_poller(
    dht: Arc<crate::dht::Dht>,
    info_hashes: Vec<Id20>,
    listen_port: u16,
    route: Route,
    peer_tx: mpsc::Sender<PeerEnvelope>,
    generation: GenerationToken,
    mut pace: watch::Receiver<DhtPace>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last_announce: Vec<Option<Instant>> = vec![None; info_hashes.len()];
        let mut resumed_at = pace.borrow().resume_at;
        let mut empty_rounds = 0;
        loop {
            let targets =
                dht_announce_targets(&info_hashes, &last_announce, listen_port, Instant::now());
            let found = AtomicBool::new(false);
            let Some(announced) = dht_poll_round(
                &targets,
                &peer_tx,
                &generation,
                |burst| {
                    found.store(true, Ordering::Relaxed);
                    PeerRanker::observed(route, listen_port).order_batch(burst)
                },
                |info_hash, port| dht.get_peers_announced(info_hash, DHT_LOOKUP_BUDGET, port),
            )
            .await
            else {
                return;
            };
            record_dht_announces(&mut last_announce, &targets, &announced, Instant::now());
            let early_retry = if found.into_inner() {
                empty_rounds = 0;
                None
            } else {
                let retry = DHT_EMPTY_RETRIES.get(empty_rounds).copied();
                empty_rounds += 1;
                retry
            };
            let Some(resumed) = wait_for_dht_round(&mut pace, &mut resumed_at, early_retry).await
            else {
                return;
            };
            if resumed {
                last_announce.fill(None);
                empty_rounds = 0;
            }
        }
    })
}
