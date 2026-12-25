use std::fmt::Display;

use serde::Serialize;
use serde_json::{Map, Value};

use super::{DownloadTask, TaskKind, TaskStatus};
use crate::engine::torrent::disk_component;
use crate::engine::util::now_ms;

pub struct StatusKeys<'a>(Vec<&'a str>);

impl<'a> StatusKeys<'a> {
    pub fn new(keys: &'a [String]) -> Self {
        let mut keys: Vec<&str> = keys.iter().map(String::as_str).collect();
        keys.sort_unstable();
        Self(keys)
    }

    fn wants(&self, key: &str) -> bool {
        self.0.is_empty() || self.0.binary_search(&key).is_ok()
    }
}

struct Fields<'a> {
    keys: &'a StatusKeys<'a>,
    map: Map<String, Value>,
}

impl Fields<'_> {
    fn text(&mut self, key: &str, value: Option<impl Display>) {
        if let Some(value) = value.filter(|_| self.keys.wants(key)) {
            self.map.insert(key.into(), value.to_string().into());
        }
    }

    fn flag(&mut self, key: &str, is_set: bool) {
        if is_set && self.keys.wants(key) {
            self.map.insert(key.into(), true.into());
        }
    }

    fn json<T: Serialize>(&mut self, key: &str, value: Option<T>) {
        if let Some(value) = value.filter(|_| self.keys.wants(key)) {
            let value = serde_json::to_value(value).unwrap_or_default();
            self.map.insert(key.into(), value);
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Bittorrent<'a> {
    #[serde(skip_serializing_if = "Option::is_none")]
    info_hash: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    info_hash_v2: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    meta_version: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    info: Option<BittorrentInfo<'a>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    comment: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    creation_date: Option<i64>,
    #[serde(skip_serializing_if = "<[_]>::is_empty")]
    announce_list: &'a [Vec<String>],
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct BittorrentInfo<'a> {
    name: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    dir_name: Option<String>,
}

impl DownloadTask {
    pub fn to_rpc_status(&self, keys: &[String]) -> Value {
        self.status_fields(&StatusKeys::new(keys))
    }

    pub fn status_fields(&self, keys: &StatusKeys<'_>) -> Value {
        let mut out = Fields {
            keys,
            map: Map::new(),
        };
        out.text("gid", Some(&self.gid));
        out.text("status", Some(self.status));
        out.text("kind", Some(self.kind.as_str()));
        out.text("totalLength", Some(self.total_length));
        out.text("completedLength", Some(self.completed_length));
        out.text("downloadSpeed", Some(self.download_speed));
        out.text("uploadSpeed", Some(self.upload_speed));
        out.text("uploadLength", Some(self.upload_length));
        out.text("connections", Some(self.connections));
        out.text("dir", Some(&self.dir));
        out.text("tag", self.tag.as_ref());
        out.json("files", Some(&self.files));
        out.text("errorCode", self.error_code.as_ref());
        out.text("errorMessage", self.error_message.as_ref());
        out.flag("missingParts", self.missing_parts);
        out.text("createdAt", Some(self.created_at));
        out.text("startAt", self.start_at);
        out.flag("scheduleMissed", self.schedule_missed);
        out.json(
            "chunkProgress",
            Some(&self.chunk_progress).filter(|chunks| !chunks.is_empty()),
        );
        out.json(
            "mirrors",
            Some(&self.mirror_progress).filter(|mirrors| !mirrors.is_empty()),
        );
        if matches!(self.kind, TaskKind::Torrent | TaskKind::Ed2k) {
            out.text("seeder", Some(self.seeder));
            out.text("seedingTime", Some(self.seeding_total_ms(now_ms())));
        }
        match self.kind {
            TaskKind::Torrent => self.torrent_fields(&mut out),
            TaskKind::Ed2k => {
                out.text("ed2kLink", self.uris.first());
                out.text("numPeers", Some(self.connections));
                out.json("ed2kKad", self.ed2k_kad.as_ref());
            }
            TaskKind::M3u8 => out.text("m3u8Link", self.uris.first()),
            TaskKind::Usenet => {
                out.json("usenet", self.usenet.as_ref());
                out.text("usenetStage", self.usenet_stage.as_ref());
                out.text("usenetWarning", self.usenet_warning.as_ref());
                out.json("usenetRepairFailure", self.usenet_repair_failure.as_ref());
            }
            _ => {}
        }
        Value::Object(out.map)
    }

    fn torrent_fields(&self, out: &mut Fields<'_>) {
        out.text("infoHash", self.info_hash.as_ref());
        out.text("infoHashV2", self.info_hash_v2.as_ref());
        out.text("metaVersion", self.meta_version.as_ref());
        out.json(
            "bittorrent",
            Some(Bittorrent {
                info_hash: self.info_hash.as_deref(),
                info_hash_v2: self.info_hash_v2.as_deref(),
                meta_version: self.meta_version.as_deref(),
                info: self.bt_name.as_deref().map(|name| BittorrentInfo {
                    name,
                    dir_name: Some(disk_component(name)).filter(|dir| dir != name),
                }),
                comment: self.bt_comment.as_deref(),
                creation_date: self.bt_creation_date,
                announce_list: &self.bt_announce_list,
            }),
        );
        out.text("numSeeders", Some(self.num_seeders));
        out.text("pieceLength", Some(self.piece_length).filter(|n| *n > 0));
        out.text("numPieces", Some(self.num_pieces).filter(|n| *n > 0));
        if self.status == TaskStatus::Active {
            out.text("verifiedLength", self.checked_length());
            out.text("swarmSeeders", self.swarm_seeders);
            out.text("swarmLeechers", self.swarm_leechers);
        }
    }
}
