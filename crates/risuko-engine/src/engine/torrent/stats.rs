use std::sync::Arc;

use super::bt::{self, PeerSnapshot};
use super::content::{file_details, TorrentFileInfo};
use super::TorrentEngine;

#[derive(Default)]
pub struct TorrentStats {
    pub total_bytes: u64,
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub num_peers: u32,
    pub num_seeders: u32,
    pub swarm_seeders: Option<u32>,
    pub swarm_leechers: Option<u32>,
    pub is_finished: bool,
    pub name: Option<String>,
    pub file_progress: Arc<Vec<u64>>,
    pub owned_files: Vec<usize>,
    pub file_scan: bt::FileScan,
    pub file_details: Option<Arc<Vec<TorrentFileInfo>>>,
    pub resolved_root: Option<String>,
    pub single_file_mode: bool,
    pub peers: Arc<[PeerSnapshot]>,
    pub metadata: Option<TorrentMetadataInfo>,
    pub error: Option<String>,
    pub storage_error: bool,
    pub flush_failed: bool,
}

pub struct TorrentMetadataInfo {
    pub piece_length: u32,
    pub num_pieces: u32,
    pub comment: Option<String>,
    pub creation_date: Option<i64>,
    pub announce_list: Vec<Vec<String>>,
}

pub(super) type FileDetails = (Arc<bt::TorrentMeta>, Arc<Vec<TorrentFileInfo>>);

pub(super) fn announce_list(meta: &bt::TorrentMeta) -> Vec<Vec<String>> {
    if !meta.announce_list.is_empty() {
        return meta
            .announce_list
            .iter()
            .filter(|tier| !tier.is_empty())
            .map(|tier| tier.to_vec())
            .collect();
    }
    match &meta.announce {
        Some(url) if !url.is_empty() => vec![vec![url.clone()]],
        _ => Vec::new(),
    }
}

impl TorrentEngine {
    // The tick asks every second, so the file list is built once per torrent
    fn file_details_for(
        &self,
        torrent_id: usize,
        meta: &Arc<bt::TorrentMeta>,
    ) -> Arc<Vec<TorrentFileInfo>> {
        let mut cache = self.file_details_cache.lock();
        if let Some((cached_meta, details)) = cache.get(&torrent_id) {
            if Arc::ptr_eq(cached_meta, meta) {
                return details.clone();
            }
        }
        let details = Arc::new(file_details(&meta.info));
        cache.insert(torrent_id, (meta.clone(), details.clone()));
        details
    }

    pub fn get_torrent_stats(&self, torrent_id: usize) -> Option<TorrentStats> {
        let handle = self.handle(torrent_id).ok()?;
        let stats = handle.stats();
        #[cfg(test)]
        let stats = with_forced_error(stats, &handle.root_dir);
        let meta = handle.metadata.load_full();
        let mut polled = TorrentStats {
            total_bytes: stats.total_bytes,
            downloaded_bytes: stats.progress_bytes,
            uploaded_bytes: stats.uploaded_bytes,
            swarm_seeders: stats.swarm_seeders,
            swarm_leechers: stats.swarm_leechers,
            is_finished: stats.finished,
            name: handle.name(),
            file_progress: stats.file_progress,
            owned_files: stats.owned_files,
            file_scan: stats.file_scan,
            file_details: meta
                .as_ref()
                .map(|meta| self.file_details_for(torrent_id, meta)),
            resolved_root: Some(handle.root_dir.to_string_lossy().into_owned()),
            single_file_mode: meta.as_ref().is_some_and(|meta| meta.info.single_file_mode),
            metadata: meta.as_ref().map(|meta| TorrentMetadataInfo {
                piece_length: meta.info.piece_length,
                num_pieces: meta.info.piece_count(),
                comment: meta.comment.clone(),
                creation_date: meta.creation_date,
                announce_list: announce_list(meta),
            }),
            error: stats.error,
            storage_error: stats.storage_error,
            flush_failed: stats.flush_failed,
            ..Default::default()
        };
        if let Some(live) = &stats.live {
            polled.download_speed = (live.download_speed.mbps * 1_048_576.0) as u64;
            polled.upload_speed = (live.upload_speed.mbps * 1_048_576.0) as u64;
            polled.num_peers = live.snapshot.peer_stats.live;
            polled.num_seeders = stats.peers.iter().filter(|p| p.seeder).count() as u32;
            polled.peers = stats.peers;
        }
        Some(polled)
    }
}

#[cfg(test)]
pub(crate) static FORCED_ERRORS: risuko_util::sync::Mutex<Vec<(std::path::PathBuf, String, bool)>> =
    risuko_util::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn with_forced_error(mut stats: bt::TorrentStats, root: &std::path::Path) -> bt::TorrentStats {
    if let Some((_, error, storage)) = FORCED_ERRORS.lock().iter().find(|(dir, ..)| dir == root) {
        stats.error = Some(error.clone());
        stats.storage_error = *storage;
    }
    stats
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Map};

    use super::super::test_torrents::quiet_engine;
    use super::*;
    use crate::engine::torrent::{parse_torrent_file, OnDisk};

    #[tokio::test]
    async fn polled_stats_share_file_details_and_peers() {
        use bt::bencode::{encode_to_vec, Value};
        let dir = tempfile::tempdir().unwrap();
        let engine = quiet_engine(dir.path()).await;
        let info = Value::Dict(vec![
            (b"length".to_vec(), Value::Int(1024)),
            (b"name".to_vec(), Value::Bytes(b"polled.bin".to_vec())),
            (b"piece length".to_vec(), Value::Int(1024)),
            (b"pieces".to_vec(), Value::Bytes(vec![0u8; 20])),
        ]);
        let bytes = encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]));
        let mut options = Map::new();
        options.insert("dir".into(), json!(dir.path().to_string_lossy()));
        let meta = parse_torrent_file(&bytes).unwrap();
        let handle = engine
            .add(meta.into(), &options, OnDisk::default(), None)
            .await
            .unwrap();

        let first = engine.get_torrent_stats(handle.id).unwrap();
        let second = engine.get_torrent_stats(handle.id).unwrap();
        let (a, b) = (first.file_details.unwrap(), second.file_details.unwrap());
        assert_eq!(a.len(), 1);
        assert!(Arc::ptr_eq(&a, &b), "file list is rebuilt per poll");
        assert!(Arc::ptr_eq(&first.peers, &second.peers));

        engine.remove(handle.id, false).await.unwrap();
        assert!(engine.file_details_cache.lock().is_empty());
        engine.shutdown(|_| false).await;
    }
}
