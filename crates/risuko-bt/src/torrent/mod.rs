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

pub use handle::{spawn, InboundPeer, ManagedTorrent, MetadataSlot, TorrentCommand, TorrentInit};
pub use stats::{
    AggregatedLiveStats, FileScan, LiveStats, PeerSnapshot, Snapshot, SpeedSample, TorrentStats,
};

mod actor;
mod check;
mod choke;
mod commands;
mod dht_poll;
mod dial;
mod discovery;
mod events;
mod files;
mod handle;
mod handshake;
mod holepunch;
mod leaf_hashes;
mod messages;
mod outstanding;
mod peer_state;
mod peers;
mod pex;
mod pieces;
mod pipeline;
mod progress;
mod queues;
mod requests;
mod scan;
mod tick;
mod tracker_poll;
mod tracker_state;
mod trackers;
mod upload;
mod verify;
mod web_seeds;

use actor::*;
use check::*;
use choke::*;
use dht_poll::*;
use dial::*;
use discovery::*;
use files::*;
use handshake::*;
use holepunch::*;
use leaf_hashes::*;
use outstanding::*;
use peer_state::*;
use peers::*;
use pex::*;
use pieces::*;
use pipeline::*;
use queues::*;
use requests::*;
use scan::*;
use tick::*;
use tracker_poll::*;
use tracker_state::*;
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
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(90);
const MAX_QUEUED_DISK_BYTES: u64 = 64 * 1024 * 1024;
const RESUME_RECORD_LIMIT: Duration = Duration::from_secs(2);
const REJECT_SNUB_THRESHOLD: u32 = 8;
const MAX_CHOKE_REJECTED: usize = 512;
const REJECT_RETRY_BACKOFF: Duration = Duration::from_secs(20);
const MAX_PENDING_UPLOAD_BYTES: u64 = 8 * 1024 * 1024;
const UPLOAD_REQQ: u32 = (MAX_PENDING_UPLOAD_BYTES / (16 * 1024)) as u32;
const MAX_PENDING_UPLOAD_REQUESTS: usize = UPLOAD_REQQ as usize;
const MAX_REQUEST_LEN: u32 = 128 * 1024;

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

enum Ending {
    Dropped,
    Stopped {
        record: bool,
        ack: oneshot::Sender<Option<ResumeRecord>>,
    },
    Removed {
        ack: oneshot::Sender<()>,
        done: Option<watch::Sender<()>>,
    },
}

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

#[cfg(test)]
mod tests;
