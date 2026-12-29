use std::fmt::Display;

use serde::ser::SerializeMap;
use serde::{Serialize, Serializer};
use serde_json::Value;

use super::audience::Audience;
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

struct AsText<T>(T);

impl<T: Display> Serialize for AsText<T> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&self.0)
    }
}

struct Fields<'a, M> {
    keys: &'a StatusKeys<'a>,
    audience: Audience,
    map: M,
}

impl<M: SerializeMap> Fields<'_, M> {
    fn put(&mut self, key: &'static str, value: Option<impl Serialize>) -> Result<(), M::Error> {
        match value {
            Some(value) if self.keys.wants(key) && self.audience.may_read(key) => {
                self.map.serialize_entry(key, &value)
            }
            _ => Ok(()),
        }
    }

    fn text(&mut self, key: &'static str, value: Option<impl Display>) -> Result<(), M::Error> {
        self.put(key, value.map(AsText))
    }
}

#[derive(Default, Serialize)]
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

// A task as aria2 clients read it, with every number written as text
pub struct StatusView<'a> {
    pub task: &'a DownloadTask,
    pub keys: &'a StatusKeys<'a>,
    pub audience: Audience,
}

impl Serialize for StatusView<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let Self {
            task,
            keys,
            audience,
        } = *self;
        let mut out = Fields {
            keys,
            audience,
            map: serializer.serialize_map(None)?,
        };
        out.put("gid", Some(&task.gid))?;
        out.put("status", Some(task.status))?;
        out.put("kind", Some(task.kind.as_str()))?;
        out.text("totalLength", Some(task.total_length))?;
        out.text("completedLength", Some(task.completed_length))?;
        out.text("downloadSpeed", Some(task.download_speed))?;
        out.text("uploadSpeed", Some(task.upload_speed))?;
        out.text("uploadLength", Some(task.upload_length))?;
        out.text("connections", Some(task.connections))?;
        out.put("dir", Some(&task.dir))?;
        out.put("tag", task.tag.as_ref())?;
        out.put("files", Some(audience.files(&task.files)))?;
        out.put("errorCode", task.error_code.as_ref())?;
        out.put("errorMessage", task.error_message.as_ref())?;
        out.put("missingParts", task.missing_parts.then_some(true))?;
        out.text("createdAt", Some(task.created_at))?;
        out.text("startAt", task.start_at)?;
        out.put("scheduleMissed", task.schedule_missed.then_some(true))?;
        out.put(
            "chunkProgress",
            Some(&task.chunk_progress).filter(|chunks| !chunks.is_empty()),
        )?;
        out.put(
            "mirrors",
            Some(audience.mirrors(&task.mirror_progress)).filter(|mirrors| !mirrors.is_empty()),
        )?;
        if matches!(task.kind, TaskKind::Torrent | TaskKind::Ed2k) {
            out.text("seeder", Some(task.seeder))?;
            out.text("seedingTime", Some(task.seeding_total_ms(now_ms())))?;
        }
        match task.kind {
            TaskKind::Torrent => task.torrent_fields(&mut out)?,
            TaskKind::Ed2k => {
                out.put("ed2kLink", task.uris.first())?;
                out.text("numPeers", Some(task.connections))?;
                out.put("ed2kKad", task.ed2k_kad.as_ref())?;
            }
            TaskKind::M3u8 => {
                let link = task.uris.first().map(|link| audience.link(link));
                out.put("m3u8Link", link)?;
            }
            TaskKind::Usenet => {
                out.put("usenet", task.usenet.as_ref())?;
                out.put("usenetStage", task.usenet_stage.as_ref())?;
                out.put("usenetWarning", task.usenet_warning.as_ref())?;
                out.put("usenetRepairFailure", task.usenet_repair_failure.as_ref())?;
            }
            _ => {}
        }
        out.map.end()
    }
}

impl DownloadTask {
    pub fn to_rpc_status(&self, keys: &[String]) -> Value {
        let keys = StatusKeys::new(keys);
        let view = StatusView {
            task: self,
            keys: &keys,
            audience: Audience::App,
        };
        serde_json::to_value(view).unwrap_or_default()
    }

    fn bittorrent(&self, audience: Audience) -> Bittorrent<'_> {
        let name = self.bt_name.as_deref();
        if audience == Audience::PeerBanHelper {
            return Bittorrent {
                info: name.map(|name| BittorrentInfo {
                    name,
                    dir_name: None,
                }),
                ..Bittorrent::default()
            };
        }
        Bittorrent {
            info_hash: self.info_hash.as_deref(),
            info_hash_v2: self.info_hash_v2.as_deref(),
            meta_version: self.meta_version.as_deref(),
            info: name.map(|name| BittorrentInfo {
                name,
                dir_name: Some(disk_component(name)).filter(|dir| dir != name),
            }),
            comment: self.bt_comment.as_deref(),
            creation_date: self.bt_creation_date,
            announce_list: &self.bt_announce_list,
        }
    }

    fn torrent_fields<M: SerializeMap>(&self, out: &mut Fields<'_, M>) -> Result<(), M::Error> {
        out.put("infoHash", self.info_hash.as_ref())?;
        out.put("infoHashV2", self.info_hash_v2.as_ref())?;
        out.put("metaVersion", self.meta_version.as_ref())?;
        out.put("bittorrent", Some(self.bittorrent(out.audience)))?;
        out.text("numSeeders", Some(self.num_seeders))?;
        out.text("pieceLength", Some(self.piece_length).filter(|n| *n > 0))?;
        out.text("numPieces", Some(self.num_pieces).filter(|n| *n > 0))?;
        if self.status == TaskStatus::Active {
            out.text("verifiedLength", self.checked_length())?;
            out.text("swarmSeeders", self.swarm_seeders)?;
            out.text("swarmLeechers", self.swarm_leechers)?;
        }
        Ok(())
    }
}
