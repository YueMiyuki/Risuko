use serde::{Deserialize, Serialize};

use super::as_text;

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
    // A task's links as they are listed, the first one in use
    pub fn list(uris: &[String]) -> Vec<Self> {
        let mut links: Vec<_> = uris.iter().cloned().map(Self::waiting).collect();
        if let Some(first) = links.first_mut() {
            first.status = UriStatus::Used;
        }
        links
    }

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
