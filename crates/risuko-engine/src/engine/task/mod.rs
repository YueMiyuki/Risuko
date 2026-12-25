use base64::{engine::general_purpose::STANDARD as BASE64, Engine as _};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

mod naming;
mod peer;
mod status;

pub use naming::without_part_suffix;
pub use peer::PeerInfo;
pub use status::StatusKeys;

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

// aria2 clients and saved sessions carry these values as text
mod as_text {
    use serde::{Deserialize, Deserializer, Serializer};

    pub fn serialize<T: std::fmt::Display, S: Serializer>(
        value: &T,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(value)
    }

    pub fn deserialize<'de, T: std::str::FromStr + Default, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<T, D::Error> {
        let text = std::borrow::Cow::<str>::deserialize(deserializer)?;
        Ok(text.parse().unwrap_or_default())
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DownloadFile {
    #[serde(with = "as_text")]
    pub index: usize,
    pub path: String,
    #[serde(with = "as_text")]
    pub length: u64,
    #[serde(with = "as_text")]
    pub completed_length: u64,
    #[serde(with = "as_text")]
    pub selected: bool,
    #[serde(skip_serializing_if = "Vec::is_empty", default)]
    pub uris: Vec<FileUri>,
}

impl DownloadFile {
    pub fn only(path: String, length: u64, uris: &[String]) -> Self {
        Self {
            index: 1,
            path,
            length,
            completed_length: 0,
            selected: true,
            uris: uris.iter().cloned().map(FileUri::waiting).collect(),
        }
    }

    pub fn has_all_bytes(&self) -> bool {
        self.length > 0 && self.completed_length >= self.length
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UriStatus {
    Used,
    #[default]
    Waiting,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileUri {
    pub uri: String,
    pub status: UriStatus,
}

impl FileUri {
    pub fn waiting(uri: String) -> Self {
        Self {
            uri,
            status: UriStatus::Waiting,
        }
    }

    pub fn used(uri: String) -> Self {
        Self {
            uri,
            status: UriStatus::Used,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct ChunkProgress {
    #[serde(rename = "completedLength", with = "as_text")]
    pub completed: u64,
    #[serde(rename = "totalLength", with = "as_text")]
    pub total: u64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum MirrorState {
    Active,
    #[default]
    Idle,
    Failing,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
pub struct MirrorStat {
    pub uri: String,
    #[serde(rename = "completedLength", with = "as_text")]
    pub completed: u64,
    #[serde(rename = "downloadSpeed", with = "as_text")]
    pub speed: u64,
    #[serde(with = "as_text")]
    pub connections: u32,
    #[serde(rename = "status")]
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

    pub fn checked_length(&self) -> Option<u64> {
        let checking = self.kind == TaskKind::Torrent && self.status == TaskStatus::Active;
        let read = self.verified_length.or(self.bt_recheck.map(|_| 0));
        read.filter(|_| checking)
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

    fn blank(
        gid: String,
        kind: TaskKind,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        Self {
            gid,
            kind,
            dir,
            tag,
            options,
            created_at: now_ms(),
            ..Default::default()
        }
    }

    fn named_by_options(mut self) -> Self {
        let out = self.options.get("out").and_then(Value::as_str);
        self.out = out.unwrap_or_default().to_string();
        self
    }

    fn listing(mut self, path: String) -> Self {
        if !self.uris.is_empty() {
            self.files = vec![DownloadFile::only(path, self.total_length, &self.uris)];
        }
        self
    }

    fn path_or_link(&self, name: &str) -> String {
        if name.is_empty() {
            self.uris.first().cloned().unwrap_or_default()
        } else {
            format!("{}/{name}", self.dir)
        }
    }

    pub(crate) fn final_path_or_link(&self) -> String {
        self.path_or_link(self.out.strip_suffix(".part").unwrap_or(&self.out))
    }

    pub fn new_http(
        gid: String,
        uris: Vec<String>,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        Self::new_file_download(gid, TaskKind::Http, uris, dir, tag, options)
    }

    pub fn new_ftp(
        gid: String,
        uri: String,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        Self::new_file_download(gid, TaskKind::Ftp, vec![uri], dir, tag, options)
    }

    fn new_file_download(
        gid: String,
        kind: TaskKind,
        uris: Vec<String>,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        let mut task = Self::blank(gid, kind, dir, tag, options).named_by_options();
        task.uris = uris;
        let path = task.final_path_or_link();
        task.listing(path)
    }

    pub fn new_media(
        gid: String,
        uri: String,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        let mut task = Self::blank(gid, TaskKind::Media, dir, tag, options).named_by_options();
        task.uris = vec![uri];
        let path = task.path_or_link(&task.out);
        task.listing(path)
    }

    pub fn new_torrent(
        gid: String,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
    ) -> Self {
        Self::blank(gid, TaskKind::Torrent, dir, tag, options).named_by_options()
    }

    pub fn new_metalink(
        gid: String,
        dir: String,
        tag: Option<String>,
        options: Map<String, Value>,
        files: Vec<DownloadFile>,
    ) -> Self {
        Self {
            files,
            ..Self::blank(gid, TaskKind::Metalink, dir, tag, options)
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
        Self {
            out: title.unwrap_or_default(),
            files,
            ..Self::blank(gid, TaskKind::Usenet, dir, tag, options)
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
        let mut task = Self::blank(gid, kind, dir, tag, options);
        if out_hint.is_empty() {
            task = task.named_by_options();
        } else {
            task.out = out_hint;
        }
        let path = task.path_or_link(&task.out);
        task.uris = vec![uri];
        task.total_length = size_hint;
        task.listing(path)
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
}

pub fn generate_gid() -> String {
    use rand::RngExt;
    format!("{:016x}", rand::rng().random::<u64>())
}

use crate::engine::util::now_ms;

#[cfg(test)]
mod tests;
