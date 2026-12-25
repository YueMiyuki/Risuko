use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;

use serde_json::{Map, Value};

use super::bt;
use super::layout::in_subfolder;
use super::selection::initial_file_selection;
use super::tuning::{p2p_proxy_from_options, task_limit};
use super::TorrentEngine;
use crate::engine::options::{json_bool, TASK_P2P_PROXY_OVERRIDE_KEY};
use crate::engine::torrent_paths::NewTorrentPaths;

pub struct TorrentHandle {
    pub id: usize,
    pub info_hash: Option<String>,
    pub info_hash_v2: Option<String>,
    pub meta_version: Option<String>,
    pub select_file: Option<String>,
    pub already_managed: bool,
}

pub(crate) struct TorrentSource {
    pub meta: bt::TorrentMeta,
    pub initial_peers: Vec<SocketAddr>,
    pub tracker_peers: Vec<SocketAddr>,
    pub magnet_select: Option<Vec<usize>>,
}

impl From<bt::TorrentMeta> for TorrentSource {
    fn from(meta: bt::TorrentMeta) -> Self {
        Self {
            meta,
            initial_peers: Vec::new(),
            tracker_peers: Vec::new(),
            magnet_select: None,
        }
    }
}

pub(crate) struct OnDisk {
    pub known_files: bt::KnownFiles,
    pub owned_files: Vec<usize>,
}

impl Default for OnDisk {
    fn default() -> Self {
        Self {
            known_files: bt::KnownFiles::Unchecked,
            owned_files: Vec::new(),
        }
    }
}

fn is_private_task_proxy(options: &Map<String, Value>) -> bool {
    options
        .get(TASK_P2P_PROXY_OVERRIDE_KEY)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

impl TorrentEngine {
    pub(crate) async fn add(
        &self,
        source: TorrentSource,
        options: &Map<String, Value>,
        on_disk: OnDisk,
        paths: Option<&mut NewTorrentPaths>,
    ) -> Result<TorrentHandle, String> {
        let meta = source.meta;
        let dir = self.dir_of(options);
        let trackers = Self::extra_trackers(options, meta.info.private);
        let selectable = meta.info.selectable_file_indices();
        let (only_files, adopted_select_file) =
            initial_file_selection(options, source.magnet_select.as_deref(), &selectable);
        let is_on = |key: &str| options.get(key).and_then(json_bool) == Some(true);
        let keep_files = is_on("risuko-seed-in-place");
        let add_options = bt::AddTorrentOptions {
            output_folder: Some(dir.to_string_lossy().into_owned()),
            trackers: (!trackers.is_empty()).then_some(trackers),
            only_files,
            create_subfolder: in_subfolder(options),
            initial_peers: source.initial_peers,
            initial_tracker_peers: source.tracker_peers,
            p2p_proxy: p2p_proxy_from_options(options)?,
            p2p_proxy_is_task_override: is_private_task_proxy(options),
            download_limit: task_limit(options, "max-download-limit"),
            upload_limit: task_limit(options, "max-upload-limit"),
            known_files: on_disk.known_files,
            allow_existing_files: !is_on("risuko-rpc-untrusted") || keep_files,
            keep_files,
            initial_owned_files: on_disk.owned_files,
        };

        tracing::info!(
            "Adding torrent {} to dir={}",
            meta.info_hash.to_hex(),
            dir.display()
        );
        if let Some(paths) = paths {
            let root = bt::torrent_root(&meta.info, dir, add_options.create_subfolder);
            paths
                .check(self, &meta, &root, add_options.only_files.as_deref())
                .await?;
        }
        let response = self
            .session
            .add_from_meta(meta, add_options)
            .await
            .map_err(|e| format!("Failed to add torrent: {e}"))?;

        let (id, handle, already_managed) = match response {
            bt::AddTorrentResponse::Added(id, handle) => (id, handle, false),
            bt::AddTorrentResponse::AlreadyManaged(id, handle) => (id, handle, true),
        };
        let info_hash = handle.info_hash().to_hex();
        tracing::info!("Torrent added: id={id}, info_hash={info_hash}");
        Ok(TorrentHandle {
            id,
            info_hash: Some(info_hash),
            info_hash_v2: handle.info_hash_v2().map(|h| h.to_hex()),
            meta_version: handle.meta_version().map(|s| s.to_string()),
            select_file: adopted_select_file.filter(|_| !already_managed),
            already_managed,
        })
    }

    fn dir_of<'a>(&'a self, options: &'a Map<String, Value>) -> &'a Path {
        options
            .get("dir")
            .and_then(Value::as_str)
            .map_or(self.output_dir.as_path(), Path::new)
    }

    pub(super) fn extra_trackers(options: &Map<String, Value>, private: bool) -> Vec<String> {
        if private {
            return Vec::new();
        }
        Self::listed_trackers(options)
    }

    pub(super) fn listed_trackers(options: &Map<String, Value>) -> Vec<String> {
        let raw = options.get("bt-tracker").and_then(Value::as_str);
        bt::torrent::split_tracker_lists([raw.unwrap_or("")])
    }

    pub(crate) fn loaded_metadata(&self, info_hash: &str) -> Option<Arc<bt::TorrentMeta>> {
        let hash = info_hash.parse().ok()?;
        let handle = self.session.get(bt::TorrentIdOrHash::Hash(hash))?;
        handle.metadata.load_full()
    }

    pub(crate) async fn check_paths(
        &self,
        meta: &bt::TorrentMeta,
        options: &Map<String, Value>,
        paths: &mut NewTorrentPaths,
    ) -> Result<(), String> {
        let selectable = meta.info.selectable_file_indices();
        let (only_files, _) = initial_file_selection(options, None, &selectable);
        let root = bt::torrent_root(&meta.info, self.dir_of(options), in_subfolder(options));
        paths.check(self, meta, &root, only_files.as_deref()).await
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn private_torrents_skip_the_global_tracker_list() {
        let mut options = Map::new();
        options.insert(
            "bt-tracker".into(),
            json!("udp://a:1/announce\n\nudp://b:2/announce,http://c:3/announce\r\nudp://a:1/announce"),
        );
        assert_eq!(
            TorrentEngine::extra_trackers(&options, false),
            [
                "udp://a:1/announce",
                "udp://b:2/announce",
                "http://c:3/announce"
            ]
        );
        assert!(TorrentEngine::extra_trackers(&options, true).is_empty());
    }
}
