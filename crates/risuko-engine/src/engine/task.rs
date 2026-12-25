use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Active,
    #[default]
    Waiting,
    Paused,
    Scheduled,
    Complete,
    Error,
    Removed,
}

impl TaskStatus {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Active => "active",
            Self::Waiting => "waiting",
            Self::Paused => "paused",
            Self::Scheduled => "scheduled",
            Self::Complete => "complete",
            Self::Error => "error",
            Self::Removed => "removed",
        }
    }

    pub fn is_stopped(&self) -> bool {
        matches!(self, Self::Complete | Self::Error | Self::Removed)
    }
}

impl std::fmt::Display for TaskStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskKind {
    #[default]
    Http,
    #[serde(alias = "youtube")]
    Media,
    Torrent,
    Ed2k,
    M3u8,
    Ftp,
    Metalink,
    Usenet,
    Adc,
    Gnutella,
    G2,
    Slsk,
}

impl TaskKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Http => "http",
            Self::Media => "media",
            Self::Torrent => "torrent",
            Self::Ed2k => "ed2k",
            Self::M3u8 => "m3u8",
            Self::Ftp => "ftp",
            Self::Metalink => "metalink",
            Self::Usenet => "usenet",
            Self::Adc => "adc",
            Self::Gnutella => "gnutella",
            Self::G2 => "g2",
            Self::Slsk => "slsk",
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct RpcKeyMask(u64);

impl RpcKeyMask {
    const GID: u64 = 1 << 0;
    const STATUS: u64 = 1 << 1;
    const KIND: u64 = 1 << 2;
    const TOTAL_LENGTH: u64 = 1 << 3;
    const COMPLETED_LENGTH: u64 = 1 << 4;
    const DOWNLOAD_SPEED: u64 = 1 << 5;
    const UPLOAD_SPEED: u64 = 1 << 6;
    const UPLOAD_LENGTH: u64 = 1 << 7;
    const CONNECTIONS: u64 = 1 << 8;
    const DIR: u64 = 1 << 9;
    const TAG: u64 = 1 << 10;
    const FILES: u64 = 1 << 11;
    const ERROR_CODE: u64 = 1 << 12;
    const ERROR_MESSAGE: u64 = 1 << 13;
    const CREATED_AT: u64 = 1 << 14;
    const START_AT: u64 = 1 << 15;
    const SCHEDULE_MISSED: u64 = 1 << 16;
    const SEEDER: u64 = 1 << 17;
    const SEEDING_TIME: u64 = 1 << 18;
    const INFO_HASH: u64 = 1 << 19;
    const INFO_HASH_V2: u64 = 1 << 20;
    const META_VERSION: u64 = 1 << 21;
    const BITTORRENT: u64 = 1 << 22;
    const NUM_SEEDERS: u64 = 1 << 23;
    const SWARM_SEEDERS: u64 = 1 << 24;
    const SWARM_LEECHERS: u64 = 1 << 25;
    const PIECE_LENGTH: u64 = 1 << 26;
    const NUM_PIECES: u64 = 1 << 27;
    const ED2K_LINK: u64 = 1 << 28;
    const NUM_PEERS: u64 = 1 << 29;
    const ED2K_KAD: u64 = 1 << 30;
    const M3U8_LINK: u64 = 1 << 31;
    const USENET: u64 = 1 << 32;
    const USENET_STAGE: u64 = 1 << 33;
    const USENET_WARNING: u64 = 1 << 34;
    const USENET_REPAIR_FAILURE: u64 = 1 << 35;
    const CHUNK_PROGRESS: u64 = 1 << 36;
    const MIRRORS: u64 = 1 << 37;
    const MISSING_PARTS: u64 = 1 << 38;
    const VERIFIED_LENGTH: u64 = 1 << 39;

    pub fn from_keys(keys: &[String]) -> Self {
        if keys.is_empty() {
            return Self(u64::MAX);
        }
        let mut bits = 0u64;
        for key in keys {
            bits |= match key.as_str() {
                "gid" => Self::GID,
                "status" => Self::STATUS,
                "kind" => Self::KIND,
                "totalLength" => Self::TOTAL_LENGTH,
                "completedLength" => Self::COMPLETED_LENGTH,
                "downloadSpeed" => Self::DOWNLOAD_SPEED,
                "uploadSpeed" => Self::UPLOAD_SPEED,
                "uploadLength" => Self::UPLOAD_LENGTH,
                "connections" => Self::CONNECTIONS,
                "dir" => Self::DIR,
                "tag" => Self::TAG,
                "files" => Self::FILES,
                "errorCode" => Self::ERROR_CODE,
                "errorMessage" => Self::ERROR_MESSAGE,
                "createdAt" => Self::CREATED_AT,
                "startAt" => Self::START_AT,
                "scheduleMissed" => Self::SCHEDULE_MISSED,
                "seeder" => Self::SEEDER,
                "seedingTime" => Self::SEEDING_TIME,
                "infoHash" => Self::INFO_HASH,
                "infoHashV2" => Self::INFO_HASH_V2,
                "metaVersion" => Self::META_VERSION,
                "bittorrent" => Self::BITTORRENT,
                "numSeeders" => Self::NUM_SEEDERS,
                "swarmSeeders" => Self::SWARM_SEEDERS,
                "swarmLeechers" => Self::SWARM_LEECHERS,
                "pieceLength" => Self::PIECE_LENGTH,
                "numPieces" => Self::NUM_PIECES,
                "ed2kLink" => Self::ED2K_LINK,
                "numPeers" => Self::NUM_PEERS,
                "ed2kKad" => Self::ED2K_KAD,
                "m3u8Link" => Self::M3U8_LINK,
                "usenet" => Self::USENET,
                "usenetStage" => Self::USENET_STAGE,
                "usenetWarning" => Self::USENET_WARNING,
                "usenetRepairFailure" => Self::USENET_REPAIR_FAILURE,
                "chunkProgress" => Self::CHUNK_PROGRESS,
                "mirrors" => Self::MIRRORS,
                "missingParts" => Self::MISSING_PARTS,
                "verifiedLength" => Self::VERIFIED_LENGTH,
                _ => 0,
            };
        }
        Self(bits)
    }

    pub(crate) fn without_usenet_articles() -> Self {
        Self(!Self::USENET)
    }

    #[inline]
    fn has(self, bit: u64) -> bool {
        (self.0 & bit) != 0
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsenetTaskOptions {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub profile_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cleanup_mode: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub archive_limits: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsenetTaskFile {
    pub name: String,
    pub subject: String,
    #[serde(default)]
    pub groups: Vec<String>,
    #[serde(default)]
    pub segments: Vec<UsenetTaskSegment>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsenetTaskSegment {
    pub number: u32,
    pub bytes: u64,
    pub message_id: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsenetTaskData {
    pub options: UsenetTaskOptions,
    #[serde(default)]
    pub files: Vec<UsenetTaskFile>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UsenetRepairFailure {
    pub needed_blocks: u32,
    pub available_blocks: u32,
    pub partials_retained: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskFileStamp {
    pub path: Vec<String>,
    pub length: u64,
    pub modified_secs: u64,
    pub modified_nanos: u32,
}

impl TaskFileStamp {
    pub fn from_stamps(stamps: &[risuko_bt::create::FileStamp]) -> Vec<Self> {
        stamps
            .iter()
            .map(Self::from_stamp)
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default()
    }

    fn from_stamp(stamp: &risuko_bt::create::FileStamp) -> Option<Self> {
        let since = stamp.modified.duration_since(std::time::UNIX_EPOCH).ok()?;
        Some(Self {
            path: stamp.path.clone(),
            length: stamp.length,
            modified_secs: since.as_secs(),
            modified_nanos: since.subsec_nanos(),
        })
    }

    fn to_stamp(&self) -> Option<risuko_bt::create::FileStamp> {
        if self.modified_nanos >= 1_000_000_000 {
            return None;
        }
        let modified = std::time::UNIX_EPOCH.checked_add(std::time::Duration::new(
            self.modified_secs,
            self.modified_nanos,
        ))?;
        Some(risuko_bt::create::FileStamp {
            path: self.path.clone(),
            length: self.length,
            modified,
        })
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskResumeRecord {
    pub pieces: String,
    pub disk_state: String,
}

impl TaskResumeRecord {
    pub fn from_record(record: &risuko_bt::ResumeRecord) -> Self {
        Self {
            pieces: BASE64.encode(&record.pieces),
            disk_state: hex::encode(record.disk_state),
        }
    }

    fn to_record(&self) -> Option<risuko_bt::ResumeRecord> {
        let mut disk_state = [0; 32];
        hex::decode_to_slice(&self.disk_state, &mut disk_state).ok()?;
        Some(risuko_bt::ResumeRecord {
            pieces: BASE64.decode(&self.pieces).ok()?,
            disk_state,
        })
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ed2kKadTaskStatus {
    pub state: String,
    pub queried_nodes: u32,
    pub discovered_sources: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadFile {
    pub index: String,
    pub path: String,
    pub length: String,
    pub completed_length: String,
    pub selected: String,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub uris: Vec<FileUri>,
}

impl DownloadFile {
    pub(crate) fn has_all_bytes(&self) -> bool {
        let bytes = |count: &str| count.parse::<u64>().unwrap_or(0);
        let length = bytes(&self.length);
        length > 0 && bytes(&self.completed_length) >= length
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct FileUri {
    pub uri: String,
    pub status: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerInfo {
    pub ip: String,
    pub port: String,
    #[serde(default)]
    pub percent: u8,
    pub am_choking: String,
    pub peer_choking: String,
    pub seeder: String,
    #[serde(default)]
    pub peer_id: String,
    #[serde(default)]
    pub peer_client_name: String,
    #[serde(default)]
    pub am_interested: String,
    #[serde(default)]
    pub peer_interested: String,
    #[serde(default)]
    pub download_speed: u64,
    #[serde(default)]
    pub upload_speed: u64,
    #[serde(default)]
    pub downloaded: u64,
    #[serde(default)]
    pub uploaded: u64,
    #[serde(default)]
    pub progress: f64,
    #[serde(default)]
    pub incoming: bool,
    #[serde(default)]
    pub snubbed: bool,
    #[serde(default)]
    pub handshaking: bool,
    #[serde(default)]
    pub optimistic_unchoke: bool,
    #[serde(default)]
    pub bitfield: String,
    #[serde(skip)]
    pub raw_bitfield: std::sync::Arc<[u8]>,
}

#[derive(Clone, Default)]
pub struct ChunkProgress {
    pub completed: u64,
    pub total: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MirrorState {
    Active,
    #[default]
    Idle,
    Failing,
}

impl MirrorState {
    pub fn as_str(self) -> &'static str {
        match self {
            MirrorState::Active => "active",
            MirrorState::Idle => "idle",
            MirrorState::Failing => "failing",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MirrorStat {
    pub uri: String,
    pub completed: u64,
    pub speed: u64,
    pub connections: u32,
    pub state: MirrorState,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct M3u8StagingMigration {
    pub source_gid: String,
    #[serde(default)]
    pub shared_with_owner: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub migrated_dirs: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_dirs: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct BeforeCheck {
    pub status: TaskStatus,
    #[serde(default, skip_serializing_if = "is_false")]
    pub seeding: bool,
}

impl BeforeCheck {
    pub(crate) fn was_finished(self) -> bool {
        self.seeding || self.status == TaskStatus::Complete
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct DownloadTask {
    pub gid: String,
    pub status: TaskStatus,
    pub kind: TaskKind,
    pub uris: Vec<String>,
    pub dir: String,
    pub out: String,
    pub total_length: u64,
    pub completed_length: u64,
    #[serde(serialize_with = "zero_u64")]
    pub download_speed: u64,
    #[serde(serialize_with = "zero_u64")]
    pub upload_speed: u64,
    #[serde(default)]
    pub upload_length: u64,
    #[serde(serialize_with = "zero_u32")]
    pub connections: u32,
    pub files: Vec<DownloadFile>,
    pub error_code: Option<String>,
    pub error_message: Option<String>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub missing_parts: bool,
    pub options: Map<String, Value>,
    #[serde(default)]
    pub tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usenet: Option<UsenetTaskData>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usenet_stage: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usenet_warning: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usenet_repair_failure: Option<UsenetRepairFailure>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ed2k_kad: Option<Ed2kKadTaskStatus>,
    pub info_hash: Option<String>,
    #[serde(default)]
    pub info_hash_v2: Option<String>,
    #[serde(default)]
    pub meta_version: Option<String>,
    pub bt_name: Option<String>,
    pub seeder: bool,
    pub num_seeders: u32,
    #[serde(skip)]
    pub swarm_seeders: Option<u32>,
    #[serde(skip)]
    pub swarm_leechers: Option<u32>,
    #[serde(skip)]
    pub peers: Vec<PeerInfo>,
    #[serde(default)]
    pub piece_length: u32,
    #[serde(default)]
    pub num_pieces: u32,
    #[serde(default)]
    pub bt_comment: Option<String>,
    #[serde(default)]
    pub bt_creation_date: Option<i64>,
    #[serde(default)]
    pub bt_announce_list: Vec<Vec<String>>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bt_file_stamps: Vec<TaskFileStamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bt_resume: Option<TaskResumeRecord>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub bt_files_initialized: bool,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bt_initialized_files: Vec<usize>,
    #[serde(default, skip_serializing_if = "is_false")]
    pub bt_paths_unchecked: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub completed_before_remove: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bt_flush_failed_boot: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bt_recheck: Option<BeforeCheck>,
    #[serde(skip)]
    pub verified_length: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub m3u8_staging_migration: Option<M3u8StagingMigration>,
    pub created_at: u64,
    #[serde(default)]
    pub seeding_since: u64,
    #[serde(default)]
    pub seeded_ms: u64,
    #[serde(default)]
    pub start_at: Option<u64>,
    #[serde(default)]
    pub schedule_missed: bool,
    #[serde(skip, default)]
    pub chunk_progress: Vec<ChunkProgress>,
    #[serde(skip, default)]
    pub mirror_progress: Vec<MirrorStat>,
    #[serde(skip, default)]
    pub bt_files_cache: Option<(u64, bool)>,
    #[serde(skip, default)]
    pub bt_peers_key: Option<(u64, u32)>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

// Loading discards these live values, so saving them would only rewrite an unchanged session
fn zero_u64<S: serde::Serializer>(_: &u64, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_u64(0)
}

fn zero_u32<S: serde::Serializer>(_: &u32, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_u32(0)
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uris: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dir: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trackers: Option<Vec<String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub options: Option<Map<String, Value>>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct UpdateTaskOutcome {
    pub restarted: bool,
    pub trackers_added: usize,
    pub progress_preserved: bool,
}

impl DownloadTask {
    pub(crate) fn holds_download_slot(&self) -> bool {
        self.kind != TaskKind::Torrent && !self.seeder
    }

    pub(crate) fn seeding_total_ms(&self, now: u64) -> u64 {
        let running = if self.seeding_since > 0 {
            now.saturating_sub(self.seeding_since)
        } else {
            0
        };
        self.seeded_ms.saturating_add(running)
    }

    pub(crate) fn can_be_started(&self) -> bool {
        match self.kind {
            TaskKind::Http
            | TaskKind::Media
            | TaskKind::M3u8
            | TaskKind::Ed2k
            | TaskKind::Ftp
            | TaskKind::Adc
            | TaskKind::Gnutella
            | TaskKind::G2
            | TaskKind::Slsk => !self.uris.is_empty(),
            TaskKind::Metalink => !self.files.is_empty(),
            TaskKind::Usenet => self.usenet.is_some(),
            TaskKind::Torrent => true,
        }
    }

    pub(crate) fn verified_files(&self) -> Vec<risuko_bt::create::FileStamp> {
        self.bt_file_stamps
            .iter()
            .map(TaskFileStamp::to_stamp)
            .collect::<Option<Vec<_>>>()
            .unwrap_or_default()
    }

    pub fn known_files(&self) -> risuko_bt::KnownFiles {
        let stamps = self.verified_files();
        if !stamps.is_empty() {
            return risuko_bt::KnownFiles::Complete(stamps);
        }
        self.bt_resume
            .as_ref()
            .and_then(TaskResumeRecord::to_record)
            .map_or_else(Default::default, risuko_bt::KnownFiles::Resumed)
    }

    pub(crate) fn forget_known_files(&mut self) {
        self.bt_file_stamps.clear();
        self.bt_resume = None;
    }

    pub(crate) fn has_initialized_bt_files(&self) -> bool {
        self.bt_files_initialized
            || !self.bt_initialized_files.is_empty()
            || self.completed_length > 0
            || !self.bt_file_stamps.is_empty()
    }

    pub(crate) fn has_new_initialized_bt_files(&self, owned: &[usize]) -> bool {
        !owned.is_empty()
            && (!self.bt_files_initialized
                || owned
                    .iter()
                    .any(|idx| !self.bt_initialized_files.contains(idx)))
    }

    pub(crate) fn record_initialized_bt_files(&mut self, owned: &[usize]) -> bool {
        if owned.is_empty() {
            return false;
        }
        let mut changed = !self.bt_files_initialized;
        if self.bt_initialized_files != owned {
            let prev_len = self.bt_initialized_files.len();
            self.bt_initialized_files.extend_from_slice(owned);
            self.bt_initialized_files.sort_unstable();
            self.bt_initialized_files.dedup();
            changed |= self.bt_initialized_files.len() != prev_len;
        }
        self.bt_files_initialized = true;
        changed
    }

    pub(crate) fn needs_path_check(&self) -> bool {
        self.bt_paths_unchecked || !self.has_initialized_bt_files()
    }

    pub(crate) fn rechecks_finished_files(&self) -> bool {
        self.bt_recheck.is_some_and(BeforeCheck::was_finished)
    }

    // A check that is resumed by hand no longer ends in a pause
    pub(crate) fn resume_check(&mut self) {
        if let Some(before) = self.bt_recheck.as_mut() {
            if before.status != TaskStatus::Complete {
                before.status = TaskStatus::Active;
            }
        }
    }

    pub fn new_http(
        gid: String,
        uris: Vec<String>,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        let out = options
            .get("out")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let initial_files = if !uris.is_empty() {
            let file_uris: Vec<FileUri> = uris
                .iter()
                .map(|u| FileUri {
                    uri: u.clone(),
                    status: "waiting".to_string(),
                })
                .collect();
            let display_out = out.strip_suffix(".part").unwrap_or(&out);
            let initial_path = if !display_out.is_empty() {
                format!("{}/{}", dir, display_out)
            } else {
                uris.first().cloned().unwrap_or_default()
            };
            vec![DownloadFile {
                index: "1".to_string(),
                path: initial_path,
                length: "0".to_string(),
                completed_length: "0".to_string(),
                selected: "true".to_string(),
                uris: file_uris,
            }]
        } else {
            Vec::new()
        };

        Self {
            gid,
            uris,
            dir,
            out,
            files: initial_files,
            options,
            tag,
            created_at: now_ms(),
            ..Default::default()
        }
    }

    pub fn new_media(
        gid: String,
        uri: String,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        let out = options
            .get("out")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let initial_path = if !out.is_empty() {
            format!("{}/{}", dir, out)
        } else {
            uri.clone()
        };

        let initial_files = vec![DownloadFile {
            index: "1".to_string(),
            path: initial_path,
            length: "0".to_string(),
            completed_length: "0".to_string(),
            selected: "true".to_string(),
            uris: vec![FileUri {
                uri: uri.clone(),
                status: "waiting".to_string(),
            }],
        }];

        Self {
            gid,
            kind: TaskKind::Media,
            uris: vec![uri],
            dir,
            out,
            files: initial_files,
            options,
            tag,
            created_at: now_ms(),
            ..Default::default()
        }
    }

    pub fn new_torrent(
        gid: String,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        let out = options
            .get("out")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        Self {
            gid,
            kind: TaskKind::Torrent,
            dir,
            out,
            options,
            tag,
            created_at: now_ms(),
            ..Default::default()
        }
    }

    pub fn new_metalink(
        gid: String,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
        files: Vec<DownloadFile>,
    ) -> Self {
        Self {
            gid,
            kind: TaskKind::Metalink,
            dir,
            files,
            options,
            tag,
            created_at: now_ms(),
            ..Default::default()
        }
    }

    pub fn new_usenet(
        gid: String,
        dir: String,
        tag: Option<String>,
        title: Option<String>,
        options: Map<String, Value>,
        files: Vec<DownloadFile>,
    ) -> Self {
        let out = title.unwrap_or_default();
        Self {
            gid,
            kind: TaskKind::Usenet,
            dir,
            out,
            files,
            options,
            tag,
            created_at: now_ms(),
            ..Default::default()
        }
    }

    pub fn with_usenet_data(mut self, usenet: UsenetTaskData) -> Self {
        self.usenet = Some(usenet);
        self
    }

    pub fn drop_usenet_articles(&mut self) {
        if let Some(usenet) = self.usenet.as_mut() {
            for file in &mut usenet.files {
                file.segments = Vec::new();
            }
        }
    }

    pub fn usenet_articles_dropped(&self) -> bool {
        self.usenet.as_ref().is_some_and(|usenet| {
            !usenet.files.is_empty() && usenet.files.iter().all(|file| file.segments.is_empty())
        })
    }

    pub fn new_ftp(
        gid: String,
        uri: String,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        let out = options
            .get("out")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();

        let display_out = out.strip_suffix(".part").unwrap_or(&out);
        let initial_path = if !display_out.is_empty() {
            format!("{}/{}", dir, display_out)
        } else {
            uri.clone()
        };

        let initial_files = vec![DownloadFile {
            index: "1".to_string(),
            path: initial_path,
            length: "0".to_string(),
            completed_length: "0".to_string(),
            selected: "true".to_string(),
            uris: vec![FileUri {
                uri: uri.clone(),
                status: "waiting".to_string(),
            }],
        }];

        Self {
            gid,
            kind: TaskKind::Ftp,
            uris: vec![uri],
            dir,
            out,
            files: initial_files,
            options,
            tag,
            created_at: now_ms(),
            ..Default::default()
        }
    }

    pub fn new_simple_protocol(
        gid: String,
        kind: TaskKind,
        uri: String,
        out_hint: String,
        size_hint: u64,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        let out = if !out_hint.is_empty() {
            out_hint
        } else {
            options
                .get("out")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string()
        };
        let file_path = if !out.is_empty() {
            format!("{}/{}", dir, out)
        } else {
            String::new()
        };
        let initial_files = vec![DownloadFile {
            index: "1".to_string(),
            path: file_path,
            length: size_hint.to_string(),
            completed_length: "0".to_string(),
            selected: "true".to_string(),
            uris: vec![FileUri {
                uri: uri.clone(),
                status: "waiting".to_string(),
            }],
        }];

        Self {
            gid,
            kind,
            uris: vec![uri],
            dir,
            out,
            total_length: size_hint,
            files: initial_files,
            options,
            tag,
            created_at: now_ms(),
            ..Default::default()
        }
    }

    pub fn to_rpc_status(&self, keys: &[String]) -> Value {
        self.to_rpc_status_masked(RpcKeyMask::from_keys(keys))
    }

    pub fn to_rpc_status_masked(&self, mask: RpcKeyMask) -> Value {
        let mut m = Map::new();
        if mask.has(RpcKeyMask::GID) {
            m.insert("gid".into(), Value::String(self.gid.clone()));
        }
        if mask.has(RpcKeyMask::STATUS) {
            m.insert(
                "status".into(),
                Value::String(self.status.as_str().to_string()),
            );
        }
        if mask.has(RpcKeyMask::KIND) {
            m.insert("kind".into(), Value::String(self.kind.as_str().to_string()));
        }
        if mask.has(RpcKeyMask::TOTAL_LENGTH) {
            m.insert(
                "totalLength".into(),
                Value::String(self.total_length.to_string()),
            );
        }
        if mask.has(RpcKeyMask::COMPLETED_LENGTH) {
            m.insert(
                "completedLength".into(),
                Value::String(self.completed_length.to_string()),
            );
        }
        if mask.has(RpcKeyMask::DOWNLOAD_SPEED) {
            m.insert(
                "downloadSpeed".into(),
                Value::String(self.download_speed.to_string()),
            );
        }
        if mask.has(RpcKeyMask::UPLOAD_SPEED) {
            m.insert(
                "uploadSpeed".into(),
                Value::String(self.upload_speed.to_string()),
            );
        }
        if mask.has(RpcKeyMask::UPLOAD_LENGTH) {
            m.insert(
                "uploadLength".into(),
                Value::String(self.upload_length.to_string()),
            );
        }
        if mask.has(RpcKeyMask::CONNECTIONS) {
            m.insert(
                "connections".into(),
                Value::String(self.connections.to_string()),
            );
        }
        if mask.has(RpcKeyMask::DIR) {
            m.insert("dir".into(), Value::String(self.dir.clone()));
        }
        if mask.has(RpcKeyMask::TAG) {
            if let Some(ref tag) = self.tag {
                m.insert("tag".into(), Value::String(tag.clone()));
            }
        }

        if mask.has(RpcKeyMask::FILES) {
            m.insert(
                "files".into(),
                serde_json::to_value(&self.files).unwrap_or_default(),
            );
        }

        if mask.has(RpcKeyMask::ERROR_CODE) {
            if let Some(ref code) = self.error_code {
                m.insert("errorCode".into(), Value::String(code.clone()));
            }
        }
        if mask.has(RpcKeyMask::ERROR_MESSAGE) {
            if let Some(ref msg) = self.error_message {
                m.insert("errorMessage".into(), Value::String(msg.clone()));
            }
        }
        if mask.has(RpcKeyMask::MISSING_PARTS) && self.missing_parts {
            m.insert("missingParts".into(), Value::Bool(true));
        }

        if mask.has(RpcKeyMask::CREATED_AT) {
            m.insert(
                "createdAt".into(),
                Value::String(self.created_at.to_string()),
            );
        }

        if mask.has(RpcKeyMask::START_AT) {
            if let Some(ts) = self.start_at {
                m.insert("startAt".into(), Value::String(ts.to_string()));
            }
        }
        if mask.has(RpcKeyMask::SCHEDULE_MISSED) && self.schedule_missed {
            m.insert("scheduleMissed".into(), Value::Bool(true));
        }

        if matches!(self.kind, TaskKind::Torrent | TaskKind::Ed2k) {
            if mask.has(RpcKeyMask::SEEDER) {
                m.insert(
                    "seeder".into(),
                    Value::String(if self.seeder { "true" } else { "false" }.into()),
                );
            }
            if mask.has(RpcKeyMask::SEEDING_TIME) {
                m.insert(
                    "seedingTime".into(),
                    Value::String(self.seeding_total_ms(now_ms()).to_string()),
                );
            }
        }
        if self.kind == TaskKind::Torrent {
            if mask.has(RpcKeyMask::INFO_HASH) {
                if let Some(ref hash) = self.info_hash {
                    m.insert("infoHash".into(), Value::String(hash.clone()));
                }
            }
            if mask.has(RpcKeyMask::INFO_HASH_V2) {
                if let Some(ref hash) = self.info_hash_v2 {
                    m.insert("infoHashV2".into(), Value::String(hash.clone()));
                }
            }
            if mask.has(RpcKeyMask::META_VERSION) {
                if let Some(ref v) = self.meta_version {
                    m.insert("metaVersion".into(), Value::String(v.clone()));
                }
            }
            if mask.has(RpcKeyMask::BITTORRENT) {
                let mut bt = Map::new();
                if let Some(ref hash) = self.info_hash {
                    bt.insert("infoHash".into(), Value::String(hash.clone()));
                }
                if let Some(ref hash) = self.info_hash_v2 {
                    bt.insert("infoHashV2".into(), Value::String(hash.clone()));
                }
                if let Some(ref v) = self.meta_version {
                    bt.insert("metaVersion".into(), Value::String(v.clone()));
                }
                if let Some(ref name) = self.bt_name {
                    let mut info = Map::new();
                    info.insert("name".into(), Value::String(name.clone()));
                    let dir_name = super::torrent::disk_component(name);
                    if dir_name != *name {
                        info.insert("dirName".into(), Value::String(dir_name));
                    }
                    bt.insert("info".into(), Value::Object(info));
                }
                if let Some(ref c) = self.bt_comment {
                    bt.insert("comment".into(), Value::String(c.clone()));
                }
                if let Some(ts) = self.bt_creation_date {
                    bt.insert("creationDate".into(), Value::from(ts));
                }
                if !self.bt_announce_list.is_empty() {
                    let tiers: Vec<Value> = self
                        .bt_announce_list
                        .iter()
                        .map(|tier| {
                            Value::Array(tier.iter().map(|u| Value::String(u.clone())).collect())
                        })
                        .collect();
                    bt.insert("announceList".into(), Value::Array(tiers));
                }
                m.insert("bittorrent".into(), Value::Object(bt));
            }
            if mask.has(RpcKeyMask::NUM_SEEDERS) {
                m.insert(
                    "numSeeders".into(),
                    Value::String(self.num_seeders.to_string()),
                );
            }
            if self.status == TaskStatus::Active {
                if mask.has(RpcKeyMask::VERIFIED_LENGTH) {
                    if let Some(n) = self.verified_length.or(self.bt_recheck.map(|_| 0)) {
                        m.insert("verifiedLength".into(), Value::String(n.to_string()));
                    }
                }
                if mask.has(RpcKeyMask::SWARM_SEEDERS) {
                    if let Some(n) = self.swarm_seeders {
                        m.insert("swarmSeeders".into(), Value::String(n.to_string()));
                    }
                }
                if mask.has(RpcKeyMask::SWARM_LEECHERS) {
                    if let Some(n) = self.swarm_leechers {
                        m.insert("swarmLeechers".into(), Value::String(n.to_string()));
                    }
                }
            }
            if mask.has(RpcKeyMask::PIECE_LENGTH) && self.piece_length > 0 {
                m.insert(
                    "pieceLength".into(),
                    Value::String(self.piece_length.to_string()),
                );
            }
            if mask.has(RpcKeyMask::NUM_PIECES) && self.num_pieces > 0 {
                m.insert(
                    "numPieces".into(),
                    Value::String(self.num_pieces.to_string()),
                );
            }
        }

        if self.kind == TaskKind::Ed2k {
            if mask.has(RpcKeyMask::ED2K_LINK) {
                if let Some(uri) = self.uris.first() {
                    m.insert("ed2kLink".into(), Value::String(uri.clone()));
                }
            }
            if mask.has(RpcKeyMask::NUM_PEERS) {
                m.insert(
                    "numPeers".into(),
                    Value::String(self.connections.to_string()),
                );
            }
            if mask.has(RpcKeyMask::ED2K_KAD) {
                if let Some(status) = &self.ed2k_kad {
                    m.insert(
                        "ed2kKad".into(),
                        serde_json::to_value(status).unwrap_or_default(),
                    );
                }
            }
        }

        if self.kind == TaskKind::M3u8 && mask.has(RpcKeyMask::M3U8_LINK) {
            if let Some(uri) = self.uris.first() {
                m.insert("m3u8Link".into(), Value::String(uri.clone()));
            }
        }

        if self.kind == TaskKind::Usenet {
            if mask.has(RpcKeyMask::USENET) {
                if let Some(ref usenet) = self.usenet {
                    m.insert(
                        "usenet".into(),
                        serde_json::to_value(usenet).unwrap_or_default(),
                    );
                }
            }
            if mask.has(RpcKeyMask::USENET_STAGE) {
                if let Some(ref stage) = self.usenet_stage {
                    m.insert("usenetStage".into(), Value::String(stage.clone()));
                }
            }
            if mask.has(RpcKeyMask::USENET_WARNING) {
                if let Some(ref warning) = self.usenet_warning {
                    m.insert("usenetWarning".into(), Value::String(warning.clone()));
                }
            }
            if mask.has(RpcKeyMask::USENET_REPAIR_FAILURE) {
                if let Some(ref repair_failure) = self.usenet_repair_failure {
                    m.insert(
                        "usenetRepairFailure".into(),
                        serde_json::to_value(repair_failure).unwrap_or_default(),
                    );
                }
            }
        }

        if mask.has(RpcKeyMask::CHUNK_PROGRESS) && !self.chunk_progress.is_empty() {
            let chunks: Vec<Value> = self
                .chunk_progress
                .iter()
                .map(|cp| {
                    let mut cm = Map::new();
                    cm.insert(
                        "completedLength".into(),
                        Value::String(cp.completed.to_string()),
                    );
                    cm.insert("totalLength".into(), Value::String(cp.total.to_string()));
                    Value::Object(cm)
                })
                .collect();
            m.insert("chunkProgress".into(), Value::Array(chunks));
        }

        if mask.has(RpcKeyMask::MIRRORS) && !self.mirror_progress.is_empty() {
            let mirrors: Vec<Value> = self
                .mirror_progress
                .iter()
                .map(|mirror| {
                    let mut mm = Map::new();
                    mm.insert("uri".into(), Value::String(mirror.uri.clone()));
                    mm.insert(
                        "completedLength".into(),
                        Value::String(mirror.completed.to_string()),
                    );
                    mm.insert(
                        "downloadSpeed".into(),
                        Value::String(mirror.speed.to_string()),
                    );
                    mm.insert(
                        "connections".into(),
                        Value::String(mirror.connections.to_string()),
                    );
                    mm.insert(
                        "status".into(),
                        Value::String(mirror.state.as_str().to_string()),
                    );
                    Value::Object(mm)
                })
                .collect();
            m.insert("mirrors".into(), Value::Array(mirrors));
        }

        Value::Object(m)
    }
}

pub fn generate_gid() -> String {
    use rand::RngExt;
    format!("{:016x}", rand::rng().random::<u64>())
}

use crate::engine::util::now_ms;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Map};

    #[test]
    fn a_task_can_be_started_only_once_it_has_what_its_kind_downloads_from() {
        for kind in [
            TaskKind::Http,
            TaskKind::Media,
            TaskKind::M3u8,
            TaskKind::Ed2k,
            TaskKind::Ftp,
            TaskKind::Adc,
            TaskKind::Gnutella,
            TaskKind::G2,
        ] {
            let mut task = DownloadTask {
                kind,
                ..Default::default()
            };
            assert!(!task.can_be_started(), "{kind:?} without uris");
            task.uris = vec!["http://example.com/f".into()];
            assert!(task.can_be_started(), "{kind:?} with uris");
        }

        let mut metalink = DownloadTask {
            kind: TaskKind::Metalink,
            uris: vec!["http://example.com/f".into()],
            ..Default::default()
        };
        assert!(!metalink.can_be_started());
        metalink.files = vec![DownloadFile {
            index: "1".into(),
            path: "/dl/f".into(),
            length: "0".into(),
            completed_length: "0".into(),
            selected: "true".into(),
            uris: Vec::new(),
        }];
        assert!(metalink.can_be_started());

        let mut usenet = DownloadTask {
            kind: TaskKind::Usenet,
            files: metalink.files.clone(),
            ..Default::default()
        };
        assert!(!usenet.can_be_started());
        usenet.usenet = Some(UsenetTaskData::default());
        assert!(usenet.can_be_started());

        let torrent = DownloadTask {
            kind: TaskKind::Torrent,
            ..Default::default()
        };
        assert!(torrent.can_be_started());
    }

    #[test]
    fn rpc_status_lists_mirrors_only_when_known() {
        let mut task = DownloadTask {
            gid: "g".into(),
            ..Default::default()
        };
        assert!(task.to_rpc_status(&[]).get("mirrors").is_none());
        task.mirror_progress = vec![MirrorStat {
            uri: "https://a.test/f".into(),
            completed: 1024,
            speed: 512,
            connections: 3,
            state: MirrorState::Active,
        }];
        let status = task.to_rpc_status(&["mirrors".to_string()]);
        assert_eq!(
            status["mirrors"],
            json!([{
                "uri": "https://a.test/f",
                "completedLength": "1024",
                "downloadSpeed": "512",
                "connections": "3",
                "status": "active"
            }])
        );
    }

    #[test]
    fn missing_parts_are_saved_and_listed_only_when_there_are_some() {
        let mut task = DownloadTask::default();
        assert!(task.to_rpc_status(&[]).get("missingParts").is_none());
        assert!(!serde_json::to_string(&task)
            .unwrap()
            .contains("missing_parts"));

        task.missing_parts = true;
        let saved = serde_json::to_string(&task).unwrap();
        let restored: DownloadTask = serde_json::from_str(&saved).unwrap();
        let status = restored.to_rpc_status(&["missingParts".to_string()]);
        assert_eq!(status, json!({ "missingParts": true }));
    }

    #[test]
    fn gid_is_16_hex_chars() {
        let gid = generate_gid();
        assert_eq!(gid.len(), 16);
        assert!(gid.chars().all(|c| c.is_ascii_hexdigit()));
    }

    #[test]
    fn gid_is_unique() {
        let a = generate_gid();
        let b = generate_gid();
        assert_ne!(a, b);
    }

    #[test]
    fn peer_info_serializes_aria2next_fields() {
        let peer = PeerInfo {
            ip: "1.2.3.4".into(),
            port: "6881".into(),
            percent: 50,
            am_choking: "true".into(),
            peer_choking: "false".into(),
            seeder: "false".into(),
            peer_id: "%2DRS0001%2D0123456789ab".into(),
            peer_client_name: "risuko-bt".into(),
            am_interested: "true".into(),
            peer_interested: "false".into(),
            download_speed: 1024,
            upload_speed: 512,
            downloaded: 4096,
            uploaded: 2048,
            progress: 0.5,
            incoming: true,
            snubbed: false,
            handshaking: false,
            optimistic_unchoke: true,
            bitfield: "ff00".into(),
            raw_bitfield: std::sync::Arc::from([].as_slice()),
        };
        let value = serde_json::to_value(&peer).unwrap();
        assert_eq!(value["peerId"], "%2DRS0001%2D0123456789ab");
        assert_eq!(value["peerClientName"], "risuko-bt");
        assert_eq!(value["amInterested"], "true");
        assert_eq!(value["peerInterested"], "false");
        assert_eq!(value["downloadSpeed"], 1024);
        assert_eq!(value["uploadSpeed"], 512);
        assert_eq!(value["downloaded"], 4096);
        assert_eq!(value["uploaded"], 2048);
        assert_eq!(value["progress"], 0.5);
        assert_eq!(value["incoming"], true);
        assert_eq!(value["snubbed"], false);
        assert_eq!(value["handshaking"], false);
        assert_eq!(value["optimisticUnchoke"], true);
        assert_eq!(value["bitfield"], "ff00");
        assert_eq!(value["amChoking"], "true");
    }

    #[test]
    fn status_as_str() {
        assert_eq!(TaskStatus::Active.as_str(), "active");
        assert_eq!(TaskStatus::Waiting.as_str(), "waiting");
        assert_eq!(TaskStatus::Paused.as_str(), "paused");
        assert_eq!(TaskStatus::Scheduled.as_str(), "scheduled");
        assert_eq!(TaskStatus::Complete.as_str(), "complete");
        assert_eq!(TaskStatus::Error.as_str(), "error");
        assert_eq!(TaskStatus::Removed.as_str(), "removed");
    }

    #[test]
    fn status_is_stopped() {
        assert!(TaskStatus::Complete.is_stopped());
        assert!(TaskStatus::Error.is_stopped());
        assert!(TaskStatus::Removed.is_stopped());
        assert!(!TaskStatus::Active.is_stopped());
        assert!(!TaskStatus::Waiting.is_stopped());
        assert!(!TaskStatus::Paused.is_stopped());
    }

    #[test]
    fn status_display() {
        assert_eq!(format!("{}", TaskStatus::Active), "active");
        assert_eq!(format!("{}", TaskStatus::Complete), "complete");
    }

    #[test]
    fn new_http_basic() {
        let opts = Map::new();
        let uris = vec!["http://example.com/file.zip".to_string()];
        let task = DownloadTask::new_http("gid1".into(), uris.clone(), "/tmp".into(), None, opts);

        assert_eq!(task.gid, "gid1");
        assert_eq!(task.status, TaskStatus::Waiting);
        assert_eq!(task.kind, TaskKind::Http);
        assert_eq!(task.uris, uris);
        assert_eq!(task.dir, "/tmp");
        assert_eq!(task.total_length, 0);
        assert_eq!(task.files.len(), 1);
        assert_eq!(task.files[0].uris.len(), 1);
    }

    #[test]
    fn new_http_strips_part_from_display_path() {
        let mut opts = Map::new();
        opts.insert("out".into(), json!("file.zip.part"));
        let uris = vec!["http://example.com/file.zip".to_string()];
        let task = DownloadTask::new_http("gid1".into(), uris, "/dl".into(), None, opts);

        assert_eq!(task.out, "file.zip.part");
        assert_eq!(task.files[0].path, "/dl/file.zip");
    }

    #[test]
    fn new_torrent_basic() {
        let opts = Map::new();
        let task = DownloadTask::new_torrent("gid2".into(), "/dl".into(), None, opts);

        assert_eq!(task.kind, TaskKind::Torrent);
        assert_eq!(task.status, TaskStatus::Waiting);
        assert!(task.files.is_empty());
        assert!(task.info_hash.is_none());
    }

    #[test]
    fn new_ed2k_sets_file_size() {
        let opts = Map::new();
        let task = DownloadTask::new_simple_protocol(
            "gid3".into(),
            TaskKind::Ed2k,
            "ed2k://|file|test.bin|1024|hash|/".into(),
            "test.bin".into(),
            1024,
            "/dl".into(),
            None,
            opts,
        );

        assert_eq!(task.kind, TaskKind::Ed2k);
        assert_eq!(task.total_length, 1024);
        assert_eq!(task.out, "test.bin");
        assert_eq!(task.files[0].length, "1024");
        assert_eq!(task.files[0].path, "/dl/test.bin");
    }

    #[test]
    fn new_m3u8_basic() {
        let opts = Map::new();
        let task = DownloadTask::new_simple_protocol(
            "gid4".into(),
            TaskKind::M3u8,
            "http://example.com/stream.m3u8".into(),
            "stream.ts".into(),
            0,
            "/dl".into(),
            None,
            opts,
        );

        assert_eq!(task.kind, TaskKind::M3u8);
        assert_eq!(task.out, "stream.ts");
        assert_eq!(task.files[0].path, "/dl/stream.ts");
    }

    #[test]
    fn new_ftp_basic() {
        let opts = Map::new();
        let task = DownloadTask::new_ftp(
            "gid5".into(),
            "ftp://files.example.com/data.csv".into(),
            "/dl".into(),
            None,
            opts,
        );

        assert_eq!(task.kind, TaskKind::Ftp);
        assert_eq!(task.status, TaskStatus::Waiting);
        assert_eq!(task.uris[0], "ftp://files.example.com/data.csv");
    }

    #[test]
    fn new_usenet_sets_kind_and_file_metadata() {
        let files = vec![DownloadFile {
            index: "1".into(),
            path: "/dl/archive.part01.rar".into(),
            length: "42".into(),
            completed_length: "0".into(),
            selected: "true".into(),
            uris: Vec::new(),
        }];
        let metadata = UsenetTaskData {
            options: UsenetTaskOptions {
                profile_id: Some("provider-main".into()),
                ..Default::default()
            },
            files: vec![UsenetTaskFile {
                name: "archive.part01.rar".into(),
                subject: "archive.part01.rar yEnc".into(),
                groups: vec!["alt.binaries.example".into()],
                segments: vec![UsenetTaskSegment {
                    number: 1,
                    bytes: 42,
                    message_id: "<part-1@example>".into(),
                }],
            }],
        };

        let task = DownloadTask::new_usenet(
            "ugid".into(),
            "/dl".into(),
            None,
            Some("Release".into()),
            Map::new(),
            files,
        )
        .with_usenet_data(metadata.clone());

        assert_eq!(task.kind, TaskKind::Usenet);
        assert_eq!(task.out, "Release");
        assert_eq!(task.files.len(), 1);
        assert_eq!(task.usenet, Some(metadata));
    }

    #[test]
    fn usenet_metadata_round_trips_without_credentials() {
        let task = DownloadTask::new_usenet(
            "ugid".into(),
            "/dl".into(),
            None,
            None,
            Map::new(),
            Vec::new(),
        )
        .with_usenet_data(UsenetTaskData {
            options: UsenetTaskOptions {
                profile_id: Some("provider-main".into()),
                ..Default::default()
            },
            files: vec![UsenetTaskFile {
                name: "file.bin".into(),
                subject: "file.bin yEnc".into(),
                groups: vec!["alt.binaries.example".into()],
                segments: vec![UsenetTaskSegment {
                    number: 1,
                    bytes: 7,
                    message_id: "<one@example>".into(),
                }],
            }],
        });

        let encoded = serde_json::to_string(&task).unwrap();
        assert!(encoded.contains("profileId"));
        assert!(encoded.contains("messageId"));
        assert!(!encoded.contains("password"));

        let restored: DownloadTask = serde_json::from_str(&encoded).unwrap();
        assert_eq!(restored.kind, TaskKind::Usenet);
        assert_eq!(restored.usenet, task.usenet);
    }

    #[test]
    fn usenet_repair_failure_round_trips_as_non_secret_task_metadata() {
        let mut task = DownloadTask::new_usenet(
            "ugid".into(),
            "/dl".into(),
            None,
            None,
            Map::new(),
            Vec::new(),
        );
        task.usenet_repair_failure = Some(UsenetRepairFailure {
            needed_blocks: 184,
            available_blocks: 62,
            partials_retained: true,
        });

        let encoded = serde_json::to_string(&task).unwrap();
        let restored: DownloadTask = serde_json::from_str(&encoded).unwrap();

        assert_eq!(restored.usenet_repair_failure, task.usenet_repair_failure);
    }

    #[test]
    fn usenet_repair_failure_defaults_when_absent_from_legacy_task_data() {
        let mut task = DownloadTask::new_usenet(
            "ugid".into(),
            "/dl".into(),
            None,
            None,
            Map::new(),
            Vec::new(),
        );
        task.usenet_repair_failure = Some(UsenetRepairFailure {
            needed_blocks: 184,
            available_blocks: 62,
            partials_retained: true,
        });
        let mut encoded = serde_json::to_value(task).unwrap();
        let removed = encoded
            .as_object_mut()
            .unwrap()
            .remove("usenet_repair_failure");

        assert!(
            removed.is_some(),
            "repair failure must be serialized with task data"
        );

        let restored: DownloadTask = serde_json::from_value(encoded).unwrap();

        assert_eq!(restored.usenet_repair_failure, None);
    }

    fn bt_stamp(path: &[&str], modified: std::time::SystemTime) -> risuko_bt::create::FileStamp {
        risuko_bt::create::FileStamp {
            path: path.iter().map(|part| part.to_string()).collect(),
            length: 4096,
            modified,
        }
    }

    #[test]
    fn file_stamps_round_trip_to_the_nanosecond() {
        // SystemTime on Windows counts in 100 ns steps
        let nanos = if cfg!(windows) {
            123_456_700
        } else {
            123_456_789
        };
        let modified = std::time::UNIX_EPOCH + std::time::Duration::new(1_794_000_000, nanos);
        let stamps = vec![bt_stamp(&["pack", "a.bin"], modified)];
        let stored = TaskFileStamp::from_stamps(&stamps);
        assert_eq!(
            stored,
            [TaskFileStamp {
                path: vec!["pack".into(), "a.bin".into()],
                length: 4096,
                modified_secs: 1_794_000_000,
                modified_nanos: nanos,
            }]
        );
        let task = DownloadTask {
            bt_file_stamps: stored,
            ..Default::default()
        };
        assert_eq!(task.verified_files(), stamps);
    }

    #[test]
    fn a_stamp_before_the_epoch_stores_no_stamps_at_all() {
        let stamps = vec![
            bt_stamp(
                &["a"],
                std::time::UNIX_EPOCH + std::time::Duration::from_secs(5),
            ),
            bt_stamp(
                &["b"],
                std::time::UNIX_EPOCH - std::time::Duration::from_secs(5),
            ),
        ];
        assert!(TaskFileStamp::from_stamps(&stamps).is_empty());
    }

    #[test]
    fn stamps_with_an_impossible_time_convert_to_none_without_panicking() {
        let valid = TaskFileStamp {
            path: vec!["a".into()],
            length: 1,
            modified_secs: 1,
            modified_nanos: 0,
        };
        for broken in [
            TaskFileStamp {
                modified_nanos: 1_000_000_000,
                ..valid.clone()
            },
            TaskFileStamp {
                modified_secs: u64::MAX,
                modified_nanos: 999_999_999,
                ..valid.clone()
            },
        ] {
            let task = DownloadTask {
                bt_file_stamps: vec![valid.clone(), broken],
                ..Default::default()
            };
            assert!(task.verified_files().is_empty());
        }
    }

    #[test]
    fn file_stamps_survive_the_session_file_and_old_entries_load_without_them() {
        let mut task = DownloadTask::new_torrent("tgid".into(), "/dl".into(), None, Map::new());
        let plain = serde_json::to_value(&task).unwrap();
        assert!(plain.get("bt_file_stamps").is_none());

        task.bt_file_stamps = vec![TaskFileStamp {
            path: vec!["a".into()],
            length: 7,
            modified_secs: 3,
            modified_nanos: 4,
        }];
        let encoded = serde_json::to_value(&task).unwrap();
        assert_eq!(
            encoded["bt_file_stamps"],
            json!([{"path": ["a"], "length": 7, "modifiedSecs": 3, "modifiedNanos": 4}])
        );
        let restored: DownloadTask = serde_json::from_value(encoded.clone()).unwrap();
        assert_eq!(restored.bt_file_stamps, task.bt_file_stamps);

        let mut legacy = encoded;
        assert!(legacy
            .as_object_mut()
            .unwrap()
            .remove("bt_file_stamps")
            .is_some());
        let restored: DownloadTask = serde_json::from_value(legacy).unwrap();
        assert!(restored.bt_file_stamps.is_empty());
    }

    #[test]
    fn a_resume_record_survives_the_session_file_and_a_broken_one_counts_as_none() {
        use risuko_bt::{KnownFiles, ResumeRecord};
        let mut task = DownloadTask::new_torrent("tgid".into(), "/dl".into(), None, Map::new());
        assert!(serde_json::to_value(&task)
            .unwrap()
            .get("bt_resume")
            .is_none());

        let record = ResumeRecord {
            pieces: vec![0xff, 0x81, 0],
            disk_state: std::array::from_fn(|i| i as u8),
        };
        task.bt_resume = Some(TaskResumeRecord::from_record(&record));
        let encoded = serde_json::to_string(&task).unwrap();
        let mut restored: DownloadTask = serde_json::from_str(&encoded).unwrap();
        assert_eq!(restored.known_files(), KnownFiles::Resumed(record));

        for (pieces, disk_state) in [("/4EA", "00".repeat(31)), ("*", "00".repeat(32))] {
            restored.bt_resume = Some(TaskResumeRecord {
                pieces: pieces.into(),
                disk_state,
            });
            assert_eq!(restored.known_files(), KnownFiles::Unchecked);
        }
    }

    #[test]
    fn what_is_known_about_the_files_is_not_sent_to_clients() {
        let mut task = DownloadTask::new_torrent("tgid".into(), "/dl".into(), None, Map::new());
        task.bt_file_stamps = vec![TaskFileStamp::default()];
        task.bt_resume = Some(TaskResumeRecord {
            pieces: "marked-pieces".into(),
            disk_state: "marked-state".into(),
        });
        let status = serde_json::to_string(&task.to_rpc_status(&[])).unwrap();
        for hidden in ["modifiedSecs", "bt_file_stamps", "bt_resume", "marked"] {
            assert!(!status.contains(hidden), "{hidden}");
        }
    }

    #[test]
    fn rpc_status_all_keys() {
        let task = DownloadTask::new_http(
            "test_gid".into(),
            vec!["http://example.com/f.bin".into()],
            "/tmp".into(),
            None,
            Map::new(),
        );
        let status = task.to_rpc_status(&[]);
        let obj = status.as_object().unwrap();

        assert_eq!(obj.get("gid").unwrap(), "test_gid");
        assert_eq!(obj.get("status").unwrap(), "waiting");
        assert!(obj.contains_key("totalLength"));
        assert!(obj.contains_key("files"));
        assert!(obj.contains_key("dir"));
    }

    #[test]
    fn rpc_status_filtered_keys() {
        let task = DownloadTask::new_http(
            "test_gid".into(),
            vec!["http://example.com/f.bin".into()],
            "/tmp".into(),
            None,
            Map::new(),
        );
        let keys = vec!["gid".to_string(), "status".to_string()];
        let status = task.to_rpc_status(&keys);
        let obj = status.as_object().unwrap();

        assert_eq!(obj.len(), 2);
        assert!(obj.contains_key("gid"));
        assert!(obj.contains_key("status"));
    }

    fn usenet_task_with_segments() -> DownloadTask {
        let file = |name: &str, count: u32| UsenetTaskFile {
            name: name.into(),
            subject: format!("{name} yEnc"),
            groups: vec!["alt.binaries.example".into()],
            segments: (1..=count)
                .map(|number| UsenetTaskSegment {
                    number,
                    bytes: 10,
                    message_id: format!("<{name}-{number}@example>"),
                })
                .collect(),
        };
        DownloadTask::new_usenet(
            "ugid".into(),
            "/dl".into(),
            None,
            None,
            Map::new(),
            Vec::new(),
        )
        .with_usenet_data(UsenetTaskData {
            options: UsenetTaskOptions::default(),
            files: vec![file("one.bin", 3), file("two.bin", 2)],
        })
    }

    #[test]
    fn dropping_usenet_articles_keeps_file_names() {
        let mut task = usenet_task_with_segments();
        let before = task.usenet.clone().unwrap();

        task.drop_usenet_articles();

        let after = task.usenet.as_ref().unwrap();
        assert_eq!(after.options, before.options);
        assert_eq!(after.files.len(), 2);
        for (kept, original) in after.files.iter().zip(&before.files) {
            assert_eq!(kept.name, original.name);
            assert_eq!(kept.subject, original.subject);
            assert_eq!(kept.groups, original.groups);
            assert!(kept.segments.is_empty());
            assert_eq!(kept.segments.capacity(), 0);
        }

        let mut plain = DownloadTask::default();
        plain.drop_usenet_articles();
        assert!(plain.usenet.is_none());
    }

    #[test]
    fn usenet_articles_dropped_only_when_files_exist_without_segments() {
        let mut task = usenet_task_with_segments();
        assert!(!task.usenet_articles_dropped());

        task.drop_usenet_articles();
        assert!(task.usenet_articles_dropped());

        assert!(!DownloadTask::default().usenet_articles_dropped());

        task.usenet.as_mut().unwrap().files.clear();
        assert!(!task.usenet_articles_dropped());
    }

    #[test]
    fn rpc_status_stage_request_skips_usenet_manifest() {
        let mut task = DownloadTask::new_usenet(
            "ugid".into(),
            "/dl".into(),
            None,
            None,
            Map::new(),
            Vec::new(),
        )
        .with_usenet_data(UsenetTaskData {
            options: UsenetTaskOptions::default(),
            files: vec![UsenetTaskFile {
                name: "large.nzb.file".into(),
                subject: "large.nzb.file".into(),
                groups: vec!["alt.binaries.example".into()],
                segments: vec![UsenetTaskSegment {
                    number: 1,
                    bytes: 1,
                    message_id: "example".into(),
                }],
            }],
        });
        task.usenet_stage = Some("assembling".into());

        let status = task.to_rpc_status(&["usenetStage".to_string()]);
        let object = status.as_object().unwrap();
        assert_eq!(
            object.get("usenetStage"),
            Some(&Value::String("assembling".into()))
        );
        assert!(!object.contains_key("usenet"));
    }

    #[test]
    fn rpc_status_torrent_has_bittorrent_field() {
        let mut task = DownloadTask::new_torrent("tgid".into(), "/dl".into(), None, Map::new());
        task.info_hash = Some("abc123".into());
        task.bt_name = Some("My Torrent".into());

        let status = task.to_rpc_status(&[]);
        let obj = status.as_object().unwrap();

        assert!(obj.contains_key("bittorrent"));
        assert!(obj.contains_key("seeder"));
        let bt = obj.get("bittorrent").unwrap().as_object().unwrap();
        assert_eq!(bt.get("infoHash").unwrap(), "abc123");
    }

    #[test]
    fn rpc_status_reports_tracker_swarm_counts_once_known() {
        let mut task = DownloadTask::new_torrent("tgid".into(), "/dl".into(), None, Map::new());
        task.status = TaskStatus::Active;
        let status = task.to_rpc_status(&[]);
        assert!(status.get("swarmSeeders").is_none());
        assert!(status.get("swarmLeechers").is_none());

        task.swarm_seeders = Some(7);
        task.swarm_leechers = Some(3);
        let status = task.to_rpc_status(&[]);
        assert_eq!(status.get("swarmSeeders"), Some(&json!("7")));
        assert_eq!(status.get("swarmLeechers"), Some(&json!("3")));

        task.status = TaskStatus::Paused;
        let status = task.to_rpc_status(&[]);
        assert!(status.get("swarmSeeders").is_none());
        assert!(status.get("swarmLeechers").is_none());
    }

    #[test]
    fn rpc_status_reports_verified_length_only_while_a_torrent_is_checked() {
        let mut task = DownloadTask::new_torrent("tgid".into(), "/dl".into(), None, Map::new());
        task.status = TaskStatus::Active;
        let verified = |task: &DownloadTask| {
            let keys = ["verifiedLength".to_string()];
            let asked = task.to_rpc_status(&keys).get("verifiedLength").cloned();
            assert_eq!(
                task.to_rpc_status(&[]).get("verifiedLength"),
                asked.as_ref()
            );
            asked
        };
        assert_eq!(verified(&task), None);
        task.verified_length = Some(42);
        assert_eq!(verified(&task), Some(json!("42")));

        let mut saved = serde_json::to_value(&task).unwrap();
        assert!(saved.get("verified_length").is_none());
        saved["bt_recheck"] = json!({ "status": "paused", "seeding": true });
        let mut task: DownloadTask = serde_json::from_value(saved).unwrap();
        assert!(task.rechecks_finished_files());
        assert_eq!(verified(&task), Some(json!("0")));
        task.status = TaskStatus::Paused;
        assert_eq!(verified(&task), None);
    }

    #[test]
    fn rpc_status_emits_usenet_repair_failure_for_usenet_tasks() {
        let mut task = DownloadTask::new_usenet(
            "ugid".into(),
            "/dl".into(),
            None,
            None,
            Map::new(),
            Vec::new(),
        );
        task.usenet_repair_failure = Some(UsenetRepairFailure {
            needed_blocks: 184,
            available_blocks: 62,
            partials_retained: true,
        });

        let status = task.to_rpc_status(&[]);

        assert_eq!(
            status.get("usenetRepairFailure"),
            Some(&json!({
                "neededBlocks": 184,
                "availableBlocks": 62,
                "partialsRetained": true,
            }))
        );
    }

    #[test]
    fn test_info_hash_v2_and_meta_version_emitted_both_places() {
        let mut task = DownloadTask::new_torrent("tgid".into(), "/dl".into(), None, Map::new());
        task.info_hash = Some("aabbccdd".into());
        task.info_hash_v2 = Some("deadbeef".into());
        task.meta_version = Some("hybrid".into());

        let status = task.to_rpc_status(&[]);
        let obj = status.as_object().unwrap();

        assert_eq!(
            obj.get("infoHashV2").unwrap(),
            "deadbeef",
            "infoHashV2 must be present at RPC root"
        );
        assert_eq!(
            obj.get("metaVersion").unwrap(),
            "hybrid",
            "metaVersion must be present at RPC root"
        );

        let bt = obj.get("bittorrent").unwrap().as_object().unwrap();
        assert_eq!(
            bt.get("infoHashV2").unwrap(),
            "deadbeef",
            "infoHashV2 must be present inside bittorrent"
        );
        assert_eq!(
            bt.get("metaVersion").unwrap(),
            "hybrid",
            "metaVersion must be present inside bittorrent"
        );
    }

    #[test]
    fn rpc_status_ed2k_has_ed2k_link() {
        let task = DownloadTask::new_simple_protocol(
            "egid".into(),
            TaskKind::Ed2k,
            "ed2k://|file|test|100|hash|/".into(),
            "test".into(),
            100,
            "/dl".into(),
            None,
            Map::new(),
        );
        let status = task.to_rpc_status(&[]);
        let obj = status.as_object().unwrap();
        assert!(obj.contains_key("ed2kLink"));
        assert_eq!(obj["seeder"], "false");
        assert!(!obj.contains_key("bittorrent"));
    }

    #[test]
    fn a_seeding_task_reports_how_long_it_has_seeded() {
        let ed2k = DownloadTask::new_simple_protocol(
            "egid".into(),
            TaskKind::Ed2k,
            "ed2k://|file|test|100|hash|/".into(),
            "test".into(),
            100,
            "/dl".into(),
            None,
            Map::new(),
        );
        assert_eq!(ed2k.to_rpc_status(&[])["seedingTime"], "0");

        let mut torrent = DownloadTask::new_torrent("tgid".into(), "/dl".into(), None, Map::new());
        torrent.seeder = true;
        torrent.seeded_ms = 5000;
        assert_eq!(torrent.to_rpc_status(&[])["seedingTime"], "5000");

        torrent.seeding_since = now_ms() - 60_000;
        let reported: u64 = torrent.to_rpc_status(&[])["seedingTime"]
            .as_str()
            .unwrap()
            .parse()
            .unwrap();
        assert!((65_000..70_000).contains(&reported), "{reported}");

        let http = DownloadTask::new_http(
            "hgid".into(),
            vec!["http://example.com/f.bin".into()],
            "/dl".into(),
            None,
            Map::new(),
        );
        assert!(http.to_rpc_status(&[]).get("seedingTime").is_none());
    }

    #[test]
    fn rpc_status_ed2k_includes_kad_status_and_filtered_status() {
        let mut task = DownloadTask::new_simple_protocol(
            "egid".into(),
            TaskKind::Ed2k,
            "ed2k://|file|test|100|hash|/".into(),
            "test".into(),
            100,
            "/dl".into(),
            None,
            Map::new(),
        );
        task.ed2k_kad = Some(Ed2kKadTaskStatus {
            state: "searching".into(),
            queried_nodes: 3,
            discovered_sources: 7,
            error: None,
        });

        let full = task.to_rpc_status(&[]);
        assert_eq!(
            full.get("ed2kKad"),
            Some(&json!({
                "state": "searching",
                "queriedNodes": 3,
                "discoveredSources": 7,
            }))
        );

        let filtered = task.to_rpc_status(&["ed2kKad".into()]);
        assert_eq!(filtered.get("ed2kKad"), full.get("ed2kKad"));
    }

    #[test]
    fn new_media_with_out() {
        let mut opts = Map::new();
        opts.insert("out".into(), json!("video.mp4"));
        let uri = "https://www.youtube.com/watch?v=test123".to_string();
        let task = DownloadTask::new_media("ygid1".into(), uri.clone(), "/dl".into(), None, opts);

        assert_eq!(task.kind, TaskKind::Media);
        assert_eq!(task.status, TaskStatus::Waiting);
        assert_eq!(task.uris, vec![uri.clone()]);
        assert_eq!(task.files[0].path, "/dl/video.mp4");
        assert_eq!(task.files[0].uris[0].uri, uri);
        assert_eq!(task.files[0].uris[0].status, "waiting");
    }

    #[test]
    fn new_media_without_out() {
        let opts = Map::new();
        let uri = "https://www.youtube.com/watch?v=abc".to_string();
        let task = DownloadTask::new_media("ygid2".into(), uri.clone(), "/dl".into(), None, opts);

        assert_eq!(task.kind, TaskKind::Media);
        assert_eq!(task.status, TaskStatus::Waiting);
        assert_eq!(task.uris, vec![uri.clone()]);
        assert_eq!(task.files[0].path, uri);
        assert_eq!(task.files[0].uris[0].status, "waiting");
    }
}
