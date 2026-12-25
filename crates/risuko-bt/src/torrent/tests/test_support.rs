use super::*;

pub(super) fn tracker_ctx(
    tx: mpsc::Sender<PeerEnvelope>,
    stats: Arc<Mutex<TorrentStats>>,
    lifecycle: Arc<Mutex<TrackerLifecycle>>,
    tier_change_tx: Option<TierChangeTx>,
) -> TrackerCtx {
    TrackerCtx {
        tx,
        peer_id: Id20::new([0; 20]),
        key: 1,
        port: 6881,
        stats,
        proxy: None,
        lifecycle,
        tier_change_tx,
        source_addr: None,
        generation: GenerationToken::new(),
        obfuscated_tiers: 0,
        ranker_for: PeerRanker::observed,
    }
}

#[test]
fn request_timeout_grows_only_under_a_download_cap() {
    assert_eq!(request_timeout_for(0, 500), REQUEST_TIMEOUT);
    let t = request_timeout_for(100 * 1024, 64);
    assert!(t > REQUEST_TIMEOUT + Duration::from_secs(9), "{t:?}");
    assert!(t < REQUEST_TIMEOUT + Duration::from_secs(11), "{t:?}");
    assert!(request_timeout_for(1, 10_000) <= REQUEST_TIMEOUT + Duration::from_secs(120));
}

pub(super) fn test_peer(port: u16) -> SocketAddr {
    SocketAddr::from(([203, 0, 113, 1], port))
}

pub(super) struct HolepunchFixture {
    pub(super) peers: HashMap<u32, Peer>,
    pub(super) pending_dials: HashMap<u32, SocketAddr>,
    pub(super) queues: PeerQueues,
    pub(super) known_addrs: HashSet<SocketAddr>,
    pub(super) holepunch: HolepunchState,
    pub(super) blocklist: RwLock<BlockList>,
    pub(super) now: Instant,
}

impl HolepunchFixture {
    pub(super) fn new() -> Self {
        Self {
            peers: HashMap::new(),
            pending_dials: HashMap::new(),
            queues: PeerQueues::default(),
            known_addrs: HashSet::new(),
            holepunch: HolepunchState::new(true, 6881, Some(6881)),
            blocklist: RwLock::new(BlockList::default()),
            now: Instant::now(),
        }
    }

    pub(super) fn handle(
        &mut self,
        hp: HolepunchMsg,
        from: &HolepunchSender,
        budget: &mut TokenBucket,
    ) {
        handle_holepunch(
            hp,
            from,
            &self.peers,
            &self.pending_dials,
            &mut self.queues,
            &mut self.known_addrs,
            &mut self.holepunch,
            budget,
            self.now,
            &self.blocklist,
        );
    }

    pub(super) fn queued(&self) -> usize {
        self.queues.len()
    }
}

pub(super) fn connect_msg(addr: SocketAddr) -> HolepunchMsg {
    HolepunchMsg {
        msg_type: holepunch_type::CONNECT,
        addr,
        err_code: 0,
    }
}

pub(super) fn rendezvous_msg(addr: SocketAddr) -> HolepunchMsg {
    HolepunchMsg {
        msg_type: holepunch_type::RENDEZVOUS,
        addr,
        err_code: 0,
    }
}

pub(super) fn hp_sender(
    pid: u32,
    addr: SocketAddr,
    cmd: &mpsc::Sender<PeerCommand>,
) -> HolepunchSender<'_> {
    HolepunchSender {
        pid,
        addr,
        hp_id: Some(7),
        their_view_of_us: None,
        elected: ExternalAddresses::default(),
        cmd,
    }
}

pub(super) fn holepunch_budget(now: Instant) -> TokenBucket {
    TokenBucket::new(HOLEPUNCH_CONNECT_BURST, HOLEPUNCH_CONNECT_REFILL, now)
}

pub(super) fn sent_holepunch(cmd: PeerCommand) -> (u8, HolepunchMsg) {
    match cmd {
        PeerCommand::Send(Message::Extended { ext_id, payload }) => (
            ext_id,
            parse_holepunch(&payload).expect("holepunch payload"),
        ),
        other => panic!("expected holepunch message, got {other:?}"),
    }
}

pub(super) fn two_file_layout() -> (Lengths, FileSet) {
    let info = ValidatedTorrentMetaV1Info {
        name: "root".into(),
        piece_length: 10,
        pieces: vec![0; 20 * 3],
        private: false,
        files: vec![
            TorrentMetaInfo {
                path: vec!["a".into()],
                length: 15,
                padding: false,
                executable: false,
            },
            TorrentMetaInfo {
                path: vec!["b".into()],
                length: 15,
                padding: false,
                executable: false,
            },
        ],
        single_file_mode: false,
    };
    let lengths = Lengths::new(30, 10).unwrap();
    let layout = FileSet::from_meta(&info, Path::new("/tmp"));
    (lengths, layout)
}

pub(super) fn driven_peer(
    pieces: u32,
) -> (
    HashMap<u32, Peer>,
    PieceTracker,
    ChunkTracker,
    mpsc::Receiver<PeerCommand>,
) {
    let lengths = Lengths::new(u64::from(pieces) * 16 * 1024, 16 * 1024).unwrap();
    let mut piece_tracker = PieceTracker::new(lengths);
    let chunk_tracker = ChunkTracker::new(lengths);
    let (tx, rx) = mpsc::channel(64);
    let mut peer = Peer::connected(test_peer(52_100), tx, 1, 4, 8, true, true, None);
    peer.am_interested = true;
    peer.peer_choking = false;
    peer.bitfield = vec![0xff];
    piece_tracker.add_peer_bitfield(&[0xff]);
    let mut peers = HashMap::new();
    peers.insert(1, peer);
    (peers, piece_tracker, chunk_tracker, rx)
}

pub(super) fn sent_requests(rx: &mut mpsc::Receiver<PeerCommand>) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let PeerCommand::Send(Message::Request { index, begin, .. }) = cmd {
            out.push((index, begin));
        }
    }
    out
}

pub(super) fn choke_peer(interested: bool, choking: bool) -> (Peer, mpsc::Receiver<PeerCommand>) {
    let (tx, rx) = mpsc::channel(64);
    let mut peer = Peer::connected(test_peer(52_200), tx, 1, 4, 8, true, true, None);
    peer.peer_interested = interested;
    peer.am_choking = choking;
    (peer, rx)
}

pub(super) fn elected_ranker() -> PeerRanker {
    PeerRanker::new(
        ExternalAddresses {
            v4: Some(std::net::Ipv4Addr::new(123, 213, 32, 10)),
            v6: None,
        },
        6881,
    )
}

pub(super) fn priority_pool(count: u8) -> Vec<SocketAddr> {
    let ranker = elected_ranker();
    let mut pool: Vec<SocketAddr> = (0..count)
        .map(|n| SocketAddr::from(([98, 40 + n, 54, 32], 6881)))
        .collect();
    pool.sort_by_key(|addr| Reverse(ranker.priority(*addr).unwrap()));
    let distinct: HashSet<u32> = pool
        .iter()
        .map(|addr| ranker.priority(*addr).unwrap())
        .collect();
    assert_eq!(distinct.len(), pool.len());
    pool
}

pub(super) fn failure() -> TrackerError {
    TrackerError::Http("down".into())
}

pub(super) async fn ticks_in(handle: &ManagedTorrent, time: Duration) -> u32 {
    handle.stats.lock().live_mut().download_speed.mbps = 1.0;
    tokio::time::sleep(time).await;
    let left = handle.stats.lock().live_mut().download_speed.mbps;
    (left.ln() / 0.7f32.ln()).round() as u32
}

pub(super) async fn settle() {
    for _ in 0..20 {
        tokio::task::yield_now().await;
    }
}

pub(super) async fn quiet_session(dir: &std::path::Path) -> Arc<crate::session::Session> {
    crate::session::Session::new_with_opts(
        dir.to_path_buf(),
        crate::session::SessionOptions {
            disable_dht: true,
            disable_local_service_discovery: true,
            ..Default::default()
        },
    )
    .await
    .unwrap()
}

pub(super) fn files_torrent(contents: &[&[u8]], piece_length: usize) -> TorrentMeta {
    use crate::bencode::{encode_to_vec, Value};
    let files = contents
        .iter()
        .enumerate()
        .map(|(i, data)| {
            let name = Value::Bytes(format!("f{i}").into_bytes());
            Value::Dict(vec![
                (b"length".to_vec(), Value::Int(data.len() as i64)),
                (b"path".to_vec(), Value::List(vec![name])),
            ])
        })
        .collect();
    let pieces: Vec<u8> = contents
        .concat()
        .chunks(piece_length)
        .flat_map(|piece| *crate::core::hash::sha1(piece).as_bytes())
        .collect();
    let info = Value::Dict(vec![
        (b"files".to_vec(), Value::List(files)),
        (b"name".to_vec(), Value::Bytes(b"t".to_vec())),
        (b"piece length".to_vec(), Value::Int(piece_length as i64)),
        (b"pieces".to_vec(), Value::Bytes(pieces)),
    ]);
    let top = Value::Dict(vec![(b"info".to_vec(), info)]);
    crate::parse_torrent(&encode_to_vec(&top)).unwrap()
}

pub(super) async fn add_flat(
    session: &Arc<crate::session::Session>,
    meta: TorrentMeta,
    opts: crate::session::AddTorrentOptions,
) -> (usize, Arc<ManagedTorrent>) {
    let opts = crate::session::AddTorrentOptions {
        create_subfolder: false,
        ..opts
    };
    match session.add_from_meta(meta, opts).await.unwrap() {
        crate::session::AddTorrentResponse::Added(id, handle) => (id, handle),
        crate::session::AddTorrentResponse::AlreadyManaged(..) => panic!("expected Added"),
    }
}
