use serde::de::DeserializeOwned;
use serde::Deserialize;
use serde_json::Value;

use crate::i18n::I18n;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Connection {
    #[default]
    Idle,
    Disabled,
    Connecting,
    Online,
    Error,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Connecting,
    Queued,
    Transferring,
    Unreachable,
    Offline,
    Retrying,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct Status {
    pub enabled: bool,
    pub username: String,
    pub state: Connection,
    pub error: String,
    pub sharing: bool,
    pub shared_files: u64,
    pub shared_folders: u64,
    pub unreadable_shares: u64,
    pub listen_port: Option<u16>,
    pub listen_error: Option<String>,
    pub uploads: Vec<Upload>,
    pub downloads: Vec<Download>,
}

impl Status {
    pub fn shared_line(&self, t: &I18n) -> String {
        if !self.sharing || self.shared_files == 0 {
            return t.t("app.soulseek-not-sharing");
        }
        let files = self.shared_files.to_string();
        let folders = self.shared_folders.to_string();
        let args = [("files", files.as_str()), ("folders", &folders)];
        t.t_args("app.soulseek-sharing", &args)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Upload {
    pub username: String,
    pub path: String,
    pub size: u64,
    pub sent: u64,
    pub speed: u64,
    pub queue_position: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Download {
    pub uri: String,
    pub phase: Phase,
    pub queue_position: Option<u64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum SearchState {
    Running,
    Finished,
    Stopped,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct SearchPoll {
    pub state: SearchState,
    pub responses: usize,
    pub next: usize,
    pub results: Vec<SearchHit>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SearchHit {
    pub username: String,
    pub slot_free: bool,
    pub upload_speed: u32,
    pub queue_length: u32,
    pub files: Vec<HitFile>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub struct HitFile {
    pub path: String,
    pub size: u64,
    pub bitrate: Option<u32>,
    pub duration: Option<u32>,
    pub sample_rate: Option<u32>,
    pub bit_depth: Option<u32>,
}

pub(crate) fn decode<T: DeserializeOwned>(value: Value) -> Result<T, String> {
    serde_json::from_value(value).map_err(|error| format!("Unexpected Soulseek data: {error}"))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn engine_json_decodes_into_typed_values() {
        let status: Status = decode(json!({
            "enabled": true,
            "state": "online",
            "listenPort": 2234,
            "listenError": null,
            "uploads": [{"username": "u", "path": "a\\b.mp3", "size": 5, "sent": 2, "speed": 7, "queuePosition": null}],
            "downloads": [{"uri": "slsk://bob/a.mp3", "phase": "offline", "queuePosition": null}],
        }))
        .unwrap();
        assert_eq!(status.state, Connection::Online);
        assert_eq!(status.listen_port, Some(2234));
        assert_eq!(status.uploads[0].speed, 7);
        assert_eq!(status.downloads[0].phase, Phase::Offline);
        assert!(decode::<Status>(json!({"state": "sideways"})).is_err());
    }
}
