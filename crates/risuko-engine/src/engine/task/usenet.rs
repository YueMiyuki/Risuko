use serde::{Deserialize, Serialize};

use super::DownloadTask;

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

impl DownloadTask {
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
