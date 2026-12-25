pub mod stats;

use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

use bytes::{Bytes, BytesMut};
use rand::RngExt;
use risuko_util::sync::{Mutex, RwLock};
use sha1::{Digest, Sha1};

use super::blocklist::BlockList;
use tokio::sync::{mpsc, oneshot, watch, Semaphore};
use tokio::task::AbortHandle;
use tokio::time::{interval, interval_at, MissedTickBehavior};

use super::core::{
    build_v2_tables, Id20, Lengths, MerkleProofTable, PieceVerifier, TorrentMeta, VerifyError,
};
use super::external_ip::{ExternalAddresses, ExternalIp, Route, Source};
use super::limiter::{tightest, RateLimiter, Throttle, TorrentLimits};
use super::net::canonical_addr;
use super::peer::{
    connect_prefer_utp, connect_with_utp_fallback, PeerCommand, PeerEvent, PeerEventSink, SpawnPeer,
};
use super::peer_priority::PeerRanker;
use super::piece::{ChunkTracker, PieceTracker};
use super::resume::{KnownFiles, ResumeRecord};
use super::storage::{
    FileInfo, FileSet, FilesystemStorage, PlainDirs, StorageError, KEPT_FILES_CHANGED,
};
use super::tracker::{AnnounceEvent, AnnounceRequest, AnnounceResponse, RetryIn, TrackerError};
use super::utp::UtpSocket;
use super::wire::extended::{
    build_holepunch, holepunch_err, holepunch_type, parse_holepunch, ut_metadata_data,
    ut_metadata_type, ExtHandshake, HolepunchMsg, EXT_HANDSHAKE_ID, EXT_NAME_UT_HOLEPUNCH,
    EXT_NAME_UT_METADATA, EXT_NAME_UT_PEX,
};
use super::wire::{Message, MessageEncoder};

pub use stats::{
    AggregatedLiveStats, FileScan, LiveStats, PeerSnapshot, Snapshot, SpeedSample, TorrentStats,
};

mod actor;
mod choke;
mod dht_poll;
mod files;
mod handshake;
mod holepunch;
mod leaf_hashes;
mod peer_events;
mod peer_registry;
mod peers;
mod pex;
mod requests;
mod scan;
mod trackers;
mod upload;
mod verify;
mod web_seeds;

use actor::*;
use choke::*;
use dht_poll::*;
use files::*;
use handshake::*;
use holepunch::*;
use leaf_hashes::*;
use peer_events::*;
use peers::*;
use pex::*;
use requests::*;
use scan::*;
use trackers::*;
use upload::*;
use verify::*;
use web_seeds::*;

pub(crate) use handshake::vote_yourip;
pub(crate) use requests::bitfield_has;
pub(crate) use trackers::{declared_tracker_tiers, normalize_tracker_urls};
pub use trackers::{split_tracker_list, split_tracker_lists};

const DEFAULT_MAX_OUTSTANDING_PER_PEER: usize = 6;
const DEFAULT_ADAPTIVE_MAX_OUTSTANDING_PER_PEER: usize = 500;
const ABSOLUTE_MAX_OUTSTANDING_PER_PEER: usize = 500;
const TORRENT_REQUEST_BUDGET: usize = 2048;
const DEFAULT_MAX_PEERS: usize = 100;
const MAX_PENDING_DIALS: usize = 48;
const PRIORITY_DIAL_RESERVE: usize = 12;
const HOLEPUNCH_DIAL_RESERVE: usize = 4;
const MAX_BITFIELD_MESSAGES: u8 = 4;
const MAX_PEER_BACKLOG: usize = 1024;
const MAX_PEX_BACKLOG: usize = MAX_PEER_BACKLOG * 3 / 4;
const DIAL_RETRY_DELAY: Duration = Duration::from_secs(20);
const MAX_DIAL_FAILURES: u8 = 3;
const USEFUL_PEER_REDIAL_DELAY: Duration = Duration::from_secs(8);
const MAX_DIAL_RETRIES: usize = 512;
const MAX_USEFUL_PEERS: usize = 1024;
const UNPRODUCTIVE_PEER_LIFETIME: Duration = Duration::from_secs(30);
const OUTBOUND_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const USEFUL_PEER_CONNECT_TIMEOUT: Duration = Duration::from_secs(12);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(8);
const ANSWER_ORDER_SLACK: Duration = Duration::from_secs(1);
const TRACKER_ANNOUNCE_TIMEOUT: Duration = Duration::from_secs(30);
const TRACKER_SHUTDOWN_GRACE: Duration =
    super::tracker::STOPPED_ANNOUNCE_TIMEOUT.saturating_add(Duration::from_secs(1));
const TRACKER_MAX_CONCURRENT_ANNOUNCES: usize = 8;
const TRACKER_MIN_INTERVAL: Duration = Duration::from_secs(60);
const TRACKER_MAX_INTERVAL: Duration = Duration::from_secs(2 * 60 * 60);
const TRACKER_TRANSPORT_RETRY_MAX: Duration = Duration::from_secs(10 * 60);
const STARVED_TRACKER_RETRY_MAX: Duration = Duration::from_secs(2 * 60);
const STARVED_FAILURE_LIMIT: u8 = 10;
const SLEEP_GAP_FLOOR: Duration = Duration::from_secs(2);
const SLEEP_CATCH_UP: Duration = Duration::from_secs(60);

const PEER_IDLE_TIMEOUT: Duration = Duration::from_secs(180);

const SNUB_EVICTION_TIMEOUT: Duration = Duration::from_secs(60);
const PEER_SNAPSHOT_INTERVAL: Duration = Duration::from_secs(5);

const PEER_QUALITY_INTERVAL: Duration = Duration::from_secs(15);
const PEER_USELESS_AFTER: Duration = Duration::from_secs(120);
const MAX_QUALITY_EVICTIONS: usize = 2;
const EVICTION_TIE_WINDOW: Duration = PEER_QUALITY_INTERVAL;
const MAX_DHT_BURST: usize = 128;

const MIN_UPLOAD_SLOTS: usize = 4;
const MAX_UPLOAD_SLOTS: usize = 12;
const SLOT_RATE_STEP_BPS: u64 = 1024;
const TICK: Duration = Duration::from_millis(500);
const IDLE_SEED_TICK: Duration = Duration::from_secs(2);
const PAUSED_TICK: Duration = Duration::from_secs(30);
const CHOKE_EVAL_INTERVAL: Duration = Duration::from_secs(10);
const OPTIMISTIC_ROTATE_INTERVAL: Duration = Duration::from_secs(30);
const PIPELINE_TARGET_SECS: f32 = 4.0;
const PIPELINE_RATE_WINDOW: Duration = Duration::from_secs(1);
const PIPELINE_SLOW_START_MIN_GAIN: f32 = 1.25;
const PIPELINE_ADDITIVE_GROWTH: usize = 8;

const MAX_SCAN_BYTES: usize = 64 * 1024 * 1024;

const DHT_POLL_INTERVAL: Duration = Duration::from_secs(120);
const DHT_LOOKUP_BUDGET: Duration = Duration::from_secs(60);
const DHT_RELAXED_INTERVAL: Duration = Duration::from_secs(15 * 60);
const DHT_ANNOUNCE_INTERVAL: Duration = Duration::from_secs(15 * 60);
const DHT_EMPTY_RETRIES: [Duration; 2] = [Duration::from_secs(10), Duration::from_secs(30)];
const PEX_INTERVAL: Duration = Duration::from_secs(60);
const PEX_MIN_INBOUND_GAP: Duration = Duration::from_secs(20);
const MAX_PEX_ADDED_PER_MSG: usize = 50;
const PEX_ACCEPT_BURST: u32 = 200;
const PEX_ACCEPT_REFILL: Duration = Duration::from_secs(6);

const OUR_UT_METADATA_ID: u8 = 3;
const OUR_UT_PEX_ID: u8 = 4;
const OUR_UT_HOLEPUNCH_ID: u8 = 5;
const MAX_PEX_SOURCE_ENTRIES: usize = 4096;
const MAX_HOLEPUNCH_ENTRIES: usize = 4096;
const HOLEPUNCH_TTL: Duration = Duration::from_secs(300);
const HOLEPUNCH_UNANSWERED_TTL: Duration = Duration::from_secs(20);
const HOLEPUNCH_CONNECT_BURST: u32 = 6;
const HOLEPUNCH_CONNECT_REFILL: Duration = Duration::from_secs(10);
const HOLEPUNCH_UNSOLICITED_BURST: u32 = 8;
const HOLEPUNCH_UNSOLICITED_REFILL: Duration = Duration::from_secs(5);
const MAX_IP_BUDGETS: usize = 1024;
const META_PIECE_SIZE: usize = 16 * 1024;
const MAX_FAST_PIECES: usize = 10;
const PIECE_FRAME_OVERHEAD: usize = 13;
const MIN_PIECE_FRAME_COST: usize = 64;
const MAX_LEAF_HASH_JOBS: usize = 4;
const MAX_PEER_QUEUED_LEAF_JOBS: usize = 32;
const LEAF_HASH_CACHE_BYTES: usize = 4 * 1024 * 1024;
const LEAF_HASH_READ_BPS: u64 = 64 * 1024 * 1024;
const MAX_SUGGESTED_PIECES: usize = 64;
const WEBSEED_MAX_WORKERS: usize = 4;
const WEBSEED_MAX_PIECES_PER_JOB: usize = 8;
const WEBSEED_MAX_RANGE_BYTES: u64 = super::webseed::DEFAULT_MAX_RANGE_BYTES;
const WEBSEED_TIMEOUT: Duration = Duration::from_secs(30);
const WEBSEED_RETRY_BASE: Duration = Duration::from_secs(5);
const WEBSEED_RETRY_MAX: Duration = Duration::from_secs(600);
const MAX_QUEUED_DISK_BYTES: u64 = 64 * 1024 * 1024;
const RESUME_RECORD_LIMIT: Duration = Duration::from_secs(2);

pub struct TorrentInit {
    pub meta: Arc<TorrentMeta>,
    pub lengths: Lengths,
    pub root_dir: PathBuf,
    pub only_files: Option<Vec<usize>>,
    pub known_files: KnownFiles,
    pub allow_existing_files: bool,
    pub initial_owned_files: Vec<usize>,
    pub keep_files: bool,
    pub max_outstanding_per_peer: Option<usize>,
    pub max_peers: Option<usize>,
    pub hash_fail_ban_strikes: Option<u8>,
    pub encryption: super::peer::EncryptionPolicy,
    pub advertise_v2: bool,
    pub verifier: PieceVerifier,
    pub create_subfolder: bool,
    pub utp: Option<Arc<UtpSocket>>,
    pub limits: TorrentLimits,
    pub dht: Option<Arc<super::dht::Dht>>,
    pub p2p_proxy: Option<risuko_http::ProxyConnector>,
    pub p2p_proxy_is_task_override: bool,
    pub tracker_source_addr: Option<SocketAddr>,
    pub blocklist: Arc<RwLock<BlockList>>,
    pub conn_budget: Arc<super::conn_budget::ConnBudget>,
    pub finished_signal: Option<Arc<tokio::sync::Notify>>,
    pub previous_removal: Option<watch::Receiver<()>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum PeerSource {
    Manual,
    Tracker,
    Dht,
    Lsd,
    Pex,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PeerCandidate {
    pub addr: SocketAddr,
    pub source: PeerSource,
}

#[derive(Clone, Default)]
struct GenerationToken {
    current: Arc<AtomicU64>,
}

impl GenerationToken {
    fn new() -> Self {
        Self {
            current: Arc::new(AtomicU64::new(0)),
        }
    }

    fn current(&self) -> u64 {
        self.current.load(Ordering::Acquire)
    }

    fn bump(&self) -> u64 {
        self.current
            .fetch_add(1, Ordering::AcqRel)
            .saturating_add(1)
    }

    fn is_current(&self, generation: u64) -> bool {
        self.current() == generation
    }
}

#[derive(Debug, Clone, Copy)]
struct PeerEnvelope {
    generation: u64,
    candidate: PeerCandidate,
    mse_first: bool,
}

#[derive(Debug)]
pub enum TorrentCommand {
    AddPeer(PeerCandidate),
    AddInboundPeer {
        addr: SocketAddr,
        cmd_tx: mpsc::Sender<PeerCommand>,
        piece_tx: mpsc::Sender<Message>,
        bind: oneshot::Sender<PeerEventSink>,
        reserved: [u8; 8],
        peer_id: Id20,
        io_abort: AbortHandle,
        encrypted: bool,
        utp: bool,
    },
    AddTrackers {
        urls: Vec<String>,
        ack: oneshot::Sender<usize>,
    },
    SetOnlyFiles {
        files: Option<Vec<usize>>,
        ack: oneshot::Sender<Result<(), String>>,
    },
    Pause(oneshot::Sender<()>),
    PauseIfHalted(oneshot::Sender<()>),
    Unpause(oneshot::Sender<()>),
    ReconfigureP2p {
        proxy: Option<risuko_http::ProxyConnector>,
        replace_proxy: bool,
        dht: Option<Arc<super::dht::Dht>>,
        ack: oneshot::Sender<()>,
    },
    ApplyBlocklist {
        ack: oneshot::Sender<(u32, u32)>,
    },
    FileStamps(oneshot::Sender<Option<Vec<super::create::FileStamp>>>),
    Pieces(oneshot::Sender<Vec<u8>>),
    Stop {
        record: bool,
        ack: oneshot::Sender<Option<ResumeRecord>>,
    },
    Remove(oneshot::Sender<()>, watch::Sender<()>),
}

enum Ending {
    Dropped,
    Stopped {
        record: bool,
        ack: oneshot::Sender<Option<ResumeRecord>>,
    },
    Removed(oneshot::Sender<()>),
}

pub struct MetadataSlot(Option<Arc<TorrentMeta>>);

impl MetadataSlot {
    pub fn new(meta: Option<Arc<TorrentMeta>>) -> Self {
        Self(meta)
    }

    pub fn load(&self) -> &Option<Arc<TorrentMeta>> {
        &self.0
    }

    pub fn load_full(&self) -> Option<Arc<TorrentMeta>> {
        self.0.clone()
    }
}

pub struct ManagedTorrent {
    pub id: usize,
    pub info_hash: Id20,
    pub name: Option<String>,
    pub metadata: MetadataSlot,
    pub create_subfolder: bool,
    pub root_dir: PathBuf,
    pub advertise_v2: Arc<AtomicBool>,
    pub ext_handshake_builder: crate::peer::ExtHandshakeBuilder,
    pub p2p_proxy_is_task_override: bool,
    pub(crate) cmd_tx: mpsc::Sender<TorrentCommand>,
    pub(crate) stats: Arc<Mutex<TorrentStats>>,
    pub(crate) owned_files: Arc<Mutex<Vec<bool>>>,
    #[cfg(test)]
    pub(crate) upload_read_failures: Arc<AtomicU32>,
    pub(crate) limits: TorrentLimits,
}

impl ManagedTorrent {
    pub fn info_hash(&self) -> Id20 {
        self.info_hash
    }
    pub fn set_download_limit(&self, bps: u64) {
        self.limits.down.task().set_limit(bps);
    }
    pub fn set_upload_limit(&self, bps: u64) {
        self.limits.up.task().set_limit(bps);
    }
    pub fn info_hash_v2(&self) -> Option<crate::core::hash::Id32> {
        self.metadata.load().as_ref().and_then(|m| m.info_hash_v2)
    }
    pub fn meta_version(&self) -> Option<&'static str> {
        self.metadata
            .load()
            .as_ref()
            .map(|m| m.meta_version.as_str())
    }
    pub fn name(&self) -> Option<String> {
        self.name.clone()
    }
    pub fn stats(&self) -> TorrentStats {
        let mut stats = self.stats.lock().clone();
        stats.owned_files = owned_file_indices_from(&self.owned_files);
        stats
    }
    pub fn with_metadata<T>(&self, f: impl FnOnce(&TorrentMeta) -> T) -> Result<T, &'static str> {
        match self.metadata.load().as_ref() {
            Some(m) => Ok(f(m.as_ref())),
            None => Err("metadata not yet available"),
        }
    }
    pub(crate) fn cmd_tx(&self) -> mpsc::Sender<TorrentCommand> {
        self.cmd_tx.clone()
    }

    pub async fn set_only_files(&self, files: Option<Vec<usize>>) -> Result<(), String> {
        let (ack, done) = oneshot::channel();
        self.cmd_tx
            .send(TorrentCommand::SetOnlyFiles { files, ack })
            .await
            .map_err(|e| e.to_string())?;
        done.await.map_err(|e| e.to_string())?
    }

    pub async fn complete_file_stamps(&self) -> Option<Vec<super::create::FileStamp>> {
        let (ack, reply) = oneshot::channel();
        self.cmd_tx
            .send(TorrentCommand::FileStamps(ack))
            .await
            .ok()?;
        reply.await.ok().flatten()
    }

    pub async fn pieces(&self) -> Option<Vec<u8>> {
        let (ack, reply) = oneshot::channel();
        self.cmd_tx.send(TorrentCommand::Pieces(ack)).await.ok()?;
        reply.await.ok()
    }
}

pub async fn spawn(
    id: usize,
    init: TorrentInit,
    our_peer_id: Id20,
    listen_port: u16,
) -> std::io::Result<Arc<ManagedTorrent>> {
    let info_hash = init.meta.info_hash;
    let name = Some(init.meta.info.name.clone());
    let (cmd_tx, cmd_rx) = mpsc::channel::<TorrentCommand>(64);
    let file_lens: Vec<u64> = init.meta.info.iter_file_details().map(|f| f.len).collect();
    let owned_files = Arc::new(Mutex::new(initial_owned_flags(
        &init.initial_owned_files,
        file_lens.len(),
    )));
    let wanted = wanted_pieces(
        &FileSet::from_meta(&init.meta.info, &init.root_dir),
        &init.lengths,
        init.only_files.as_deref(),
    );
    let left_bytes = PieceTracker::bytes_of(&init.lengths, |i| wanted[i]);
    let mut initial = TorrentStats::initial(init.lengths.total_length(), left_bytes, file_lens);
    initial.owned_files = owned_file_indices_from(&owned_files);
    initial.finished_signal = init.finished_signal.clone();
    let stats = Arc::new(Mutex::new(initial));
    let metadata_swap = MetadataSlot::new(Some(Arc::clone(&init.meta)));
    let upload_only_flag = Arc::new(AtomicBool::new(false));
    let ext_handshake_builder: crate::peer::ExtHandshakeBuilder = {
        let ext = OurExtHandshake {
            listen_port,
            metadata_size: init.meta.info_bytes.len() as u64,
            private: init.meta.info.private,
            holepunch: holepunch_supported(init.meta.info.private, init.utp.as_ref(), listen_port),
            prefers_encryption: init.encryption != super::peer::EncryptionPolicy::PlaintextOnly,
        };
        let upload_only_flag = Arc::clone(&upload_only_flag);
        std::sync::Arc::new(move |peer_ip: std::net::IpAddr| {
            let hs = ext.build(
                peer_ip,
                upload_only_flag.load(Ordering::Relaxed).then_some(true),
            );
            MessageEncoder::encode(&Message::Extended {
                ext_id: EXT_HANDSHAKE_ID,
                payload: hs.encode(),
            })
        })
    };
    let advertise_v2_flag = Arc::new(AtomicBool::new(init.advertise_v2));
    let upload_read_failures = Arc::new(AtomicU32::new(0));
    let handle = Arc::new(ManagedTorrent {
        id,
        info_hash,
        name,
        metadata: metadata_swap,
        create_subfolder: init.create_subfolder,
        root_dir: init.root_dir.clone(),
        advertise_v2: Arc::clone(&advertise_v2_flag),
        ext_handshake_builder,
        p2p_proxy_is_task_override: init.p2p_proxy_is_task_override,
        cmd_tx,
        stats: stats.clone(),
        owned_files: Arc::clone(&owned_files),
        #[cfg(test)]
        upload_read_failures: Arc::clone(&upload_read_failures),
        limits: init.limits.clone(),
    });
    tokio::spawn(torrent_loop(
        id,
        init,
        our_peer_id,
        listen_port,
        cmd_rx,
        stats,
        owned_files,
        upload_read_failures,
        advertise_v2_flag,
        upload_only_flag,
        handle.ext_handshake_builder.clone(),
    ));
    Ok(handle)
}

#[derive(Debug, Clone, Copy, Default)]
struct PeerLink {
    encrypted: bool,
    utp: bool,
}

struct Peer {
    addr: SocketAddr,
    cmd_tx: mpsc::Sender<PeerCommand>,
    piece_tx: Option<mpsc::Sender<Message>>,
    bitfield: Vec<u8>,
    am_choking: bool,
    am_interested: bool,
    peer_choking: bool,
    peer_interested: bool,
    outstanding: OutstandingRequests,
    max_outstanding: usize,
    delivered_window: u32,
    window_start: Instant,
    delivered_since_growth: usize,
    slow_start: bool,
    slow_start_rate: f32,
    connected_at: Instant,
    optimistic_tried: bool,

    snubbing: bool,
    last_recv: Instant,
    last_block: Option<Instant>,
    slow: bool,
    snub_since: Option<Instant>,
    consecutive_rejects: u32,
    reqq_cap: Option<usize>,
    their_ut_metadata_id: Option<u8>,
    their_ut_holepunch_id: Option<u8>,
    downloaded_window: u64,
    uploaded_window: Arc<AtomicU64>,
    down_ewma: u64,
    up_ewma: u64,
    downloaded_total: u64,
    uploaded_total: Arc<AtomicU64>,
    last_snap_downloaded: u64,
    last_snap_uploaded: u64,
    dl_speed: u64,
    up_speed: u64,
    peer_id: Option<Id20>,
    client: Option<String>,
    optimistic_unchoke: bool,
    their_ut_pex_id: Option<u8>,
    pex_sent: HashSet<SocketAddr>,
    their_yourip: Option<IpAddr>,
    route: Route,
    listen_addr: Option<SocketAddr>,
    link: PeerLink,
    prefers_encryption: bool,
    upload_only: bool,
    ext_seen: bool,
    pending_haves: Vec<u32>,
    outbound: bool,
    supports_fast: bool,
    initial_availability: Option<InitialAvailability>,
    bitfield_messages: u8,
    suggested_pieces: HashSet<u32>,
    remote_allowed_fast: HashSet<u32>,
    choke_rejected: HashSet<(u32, u32)>,
    reject_backoff: HashMap<u32, Instant>,
    failed_rest: HashMap<u32, Instant>,
    sent_allowed_fast: HashSet<u32>,
    fast_served: HashMap<u32, u64>,
    leaf_slots: Arc<Semaphore>,
    pending_uploads: Arc<Mutex<PendingUploads>>,
    canceled_requests: CanceledRequests,
    last_piece: Option<u32>,
    io_abort: Option<AbortHandle>,
    dht_port_seen: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum InitialAvailability {
    Bitfield,
    HaveAll,
    HaveNone,
}

impl Peer {
    fn has_addr(&self, addr: SocketAddr) -> bool {
        self.addr == addr || self.listen_addr == Some(addr)
    }

    fn pex_flags(&self, total_pieces: usize) -> u8 {
        let mut flags = 0;
        if self.link.encrypted || self.prefers_encryption {
            flags |= pex_flag::ENCRYPTION;
        }
        if self.upload_only || peer_bitfield_is_full(&self.bitfield, total_pieces) {
            flags |= pex_flag::SEED;
        }
        if self.link.utp {
            flags |= pex_flag::UTP;
        }
        if self.their_ut_holepunch_id.is_some() {
            flags |= pex_flag::HOLEPUNCH;
        }
        if self.outbound {
            flags |= pex_flag::REACHABLE;
        }
        flags
    }

    #[allow(clippy::too_many_arguments)]
    fn connected(
        addr: SocketAddr,
        cmd_tx: mpsc::Sender<PeerCommand>,
        bitfield_bytes: usize,
        max_outstanding: usize,
        pipeline_cap: usize,
        outbound: bool,
        supports_fast: bool,
        peer_id: Option<Id20>,
    ) -> Self {
        let connected_at = Instant::now();
        Self {
            addr,
            cmd_tx,
            piece_tx: None,
            bitfield: vec![0u8; bitfield_bytes],
            am_choking: true,
            am_interested: false,
            peer_choking: true,
            peer_interested: false,
            outstanding: OutstandingRequests::default(),
            max_outstanding,
            delivered_window: 0,
            window_start: Instant::now(),
            delivered_since_growth: 0,
            slow_start: max_outstanding < pipeline_cap,
            slow_start_rate: 0.0,
            connected_at,
            optimistic_tried: false,
            snubbing: false,
            last_recv: Instant::now(),
            last_block: None,
            slow: false,
            snub_since: None,
            consecutive_rejects: 0,
            reqq_cap: None,
            their_ut_metadata_id: None,
            their_ut_holepunch_id: None,
            downloaded_window: 0,
            uploaded_window: Arc::new(AtomicU64::new(0)),
            down_ewma: 0,
            up_ewma: 0,
            downloaded_total: 0,
            uploaded_total: Arc::new(AtomicU64::new(0)),
            last_snap_downloaded: 0,
            last_snap_uploaded: 0,
            dl_speed: 0,
            up_speed: 0,
            peer_id,
            client: None,
            optimistic_unchoke: false,
            their_ut_pex_id: None,
            pex_sent: HashSet::new(),
            their_yourip: None,
            route: Route::Direct,
            listen_addr: outbound.then_some(addr),
            link: PeerLink::default(),
            prefers_encryption: false,
            upload_only: false,
            ext_seen: false,
            pending_haves: Vec::new(),
            outbound,
            supports_fast,
            initial_availability: None,
            bitfield_messages: 0,
            suggested_pieces: HashSet::new(),
            remote_allowed_fast: HashSet::new(),
            choke_rejected: HashSet::new(),
            reject_backoff: HashMap::new(),
            failed_rest: HashMap::new(),
            sent_allowed_fast: HashSet::new(),
            fast_served: HashMap::new(),
            leaf_slots: Arc::new(Semaphore::new(MAX_PEER_QUEUED_LEAF_JOBS)),
            pending_uploads: Arc::new(Mutex::new(PendingUploads::default())),
            canceled_requests: CanceledRequests::default(),
            last_piece: None,
            io_abort: None,
            dht_port_seen: false,
        }
    }
}

impl Peer {
    fn shrink_window(&mut self, floor: usize, cap: usize) {
        let peer_cap = self.reqq_cap.unwrap_or(cap).min(cap);
        self.max_outstanding = shrink_pipeline(self.max_outstanding, floor.min(peer_cap));
        self.delivered_since_growth = 0;
        self.slow_start = false;
    }

    fn back_off_piece(&mut self, index: u32) {
        rest_piece(&mut self.reject_backoff, index, REJECT_RETRY_BACKOFF);
    }

    // Apart from the rejects, which an unchoke forgets
    fn rest_failed_piece(&mut self, index: u32, rest: Duration) {
        rest_piece(&mut self.failed_rest, index, rest);
    }

    fn rests_from(&self, index: u32, now: Instant) -> bool {
        [&self.reject_backoff, &self.failed_rest]
            .iter()
            .any(|rests| rests.get(&index).is_some_and(|&until| now < until))
    }

    fn delivers(&self, now: Instant, timeout: Duration) -> bool {
        self.last_block
            .is_some_and(|at| now.saturating_duration_since(at) < timeout)
    }

    fn mark_snubbed(&mut self) {
        let now = Instant::now();
        self.snubbing = true;
        self.snub_since = Some(now);
        self.delivered_window = 0;
        self.window_start = now;
    }

    fn unchoked(&mut self) {
        if self.peer_choking {
            self.window_start = Instant::now();
            self.delivered_window = 0;
            self.delivered_since_growth = 0;
            if self.slow_start {
                self.slow_start_rate = 0.0;
            }
        }
        self.peer_choking = false;
        self.choke_rejected.clear();
        self.reject_backoff.clear();
    }
}

const REJECT_SNUB_THRESHOLD: u32 = 8;
const MAX_CHOKE_REJECTED: usize = 512;
const REJECT_RETRY_BACKOFF: Duration = Duration::from_secs(20);
const MAX_PENDING_UPLOAD_BYTES: u64 = 8 * 1024 * 1024;
const UPLOAD_REQQ: u32 = (MAX_PENDING_UPLOAD_BYTES / (16 * 1024)) as u32;
const MAX_PENDING_UPLOAD_REQUESTS: usize = UPLOAD_REQQ as usize;
const MAX_REQUEST_LEN: u32 = 128 * 1024;

#[derive(Default)]
struct VerifyResult {
    piece_index: u32,
    write_error: Option<String>,
    verify_ok: bool,
    from_webseed: bool,
    hash_conflict: bool,
    contributors: Vec<IpAddr>,
    failed_copy: Option<Arc<Vec<ChunkDigest>>>,
    culprits: Vec<IpAddr>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChunkSource {
    Padding,
    Peer(IpAddr),
}

impl ChunkSource {
    fn peer(self) -> Option<IpAddr> {
        match self {
            Self::Peer(ip) => Some(ip),
            Self::Padding => None,
        }
    }
}

struct PieceAssembly {
    buf: Vec<u8>,
    sources: Vec<Option<ChunkSource>>,
    completed: bool,
}

struct TorrentCtx<'a> {
    torrent_id: usize,
    info_hash: Id20,
    private_torrent: bool,
    our_peer_id: Id20,
    registry_scope: &'a Arc<()>,
    lengths: &'a Lengths,
    storage: &'a Arc<FilesystemStorage>,
    stats: &'a Arc<Mutex<TorrentStats>>,
    upload_tick: &'a Arc<AtomicU64>,
    upload_read_failures: &'a Arc<AtomicU32>,
    peer_src_tx: &'a mpsc::Sender<PeerEnvelope>,
    generation: &'a GenerationToken,
    verifier: &'a PieceVerifier,
    failed_copies: Option<&'a SharedFailedCopies>,
    info_bytes: &'a [u8],
    hash_tables: Option<&'a Arc<Vec<MerkleProofTable>>>,
    leaf_pool: &'a LeafHashPool,
    pipeline_floor: usize,
    pipeline_cap: usize,
    max_peers: usize,
    upload_limiter: &'a Throttle,
    blocklist: &'a RwLock<BlockList>,
    listen_port: u16,
}

#[cfg(test)]
mod tests;
