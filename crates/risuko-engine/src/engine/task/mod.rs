use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

mod audience;
mod bt;
mod files;
mod naming;
mod new;
mod peer;
mod status;
mod usenet;

pub use super::part_file::without_part_suffix;
pub use audience::Audience;
pub use bt::{BeforeCheck, TaskFileStamp, TaskResumeRecord};
pub use files::{ChunkProgress, DownloadFile, FileUri, MirrorStat, MirrorState, UriStatus};
pub use new::generate_gid;
pub use peer::PeerInfo;
pub use status::{StatusKeys, StatusView};
pub use usenet::{
    UsenetRepairFailure, UsenetTaskData, UsenetTaskFile, UsenetTaskOptions, UsenetTaskSegment,
};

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
    // The networks where one file comes from many peers at once
    pub(crate) fn is_swarm(self) -> bool {
        matches!(self, Self::Adc | Self::Gnutella | Self::G2 | Self::Slsk)
    }

    pub(crate) fn is_p2p(self) -> bool {
        self.is_swarm() || matches!(self, Self::Torrent | Self::Ed2k)
    }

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
}

#[cfg(test)]
mod tests;
