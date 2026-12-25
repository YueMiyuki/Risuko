use std::net::SocketAddr;
use std::sync::Arc;

#[derive(Clone)]
pub struct PeerSnapshot {
    pub addr: SocketAddr,
    pub bitfield: Arc<[u8]>,
    pub am_choking: bool,
    pub am_interested: bool,
    pub peer_choking: bool,
    pub peer_interested: bool,
    pub seeder: bool,
    pub peer_id: Option<[u8; 20]>,
    pub client: Option<String>,
    pub downloaded: u64,
    pub uploaded: u64,
    pub dl_speed: u64,
    pub up_speed: u64,
    pub incoming: bool,
    pub snubbed: bool,
    pub progress: f64,
    pub optimistic_unchoke: bool,
}

#[derive(Clone, Default)]
pub struct SpeedSample {
    pub mbps: f32,
}

impl SpeedSample {
    pub fn update(&mut self, bytes: u64, dt: f32) {
        if dt <= 0.0 {
            return;
        }
        let instant = (bytes as f32 / dt) / 1_048_576.0;
        let alpha = 0.3;
        self.mbps = self.mbps * (1.0 - alpha) + instant * alpha;
    }
}

#[derive(Clone, Default)]
pub struct AggregatedLiveStats {
    pub live: u32,
}

#[derive(Clone, Default)]
pub struct Snapshot {
    pub peer_stats: AggregatedLiveStats,
}

#[derive(Clone, Default)]
pub struct LiveStats {
    pub snapshot: Snapshot,
    pub download_speed: SpeedSample,
    pub upload_speed: SpeedSample,
}

impl LiveStats {
    pub fn update(&mut self, dl: u64, ul: u64, dt: f32) {
        self.download_speed.update(dl, dt);
        self.upload_speed.update(ul, dt);
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FileScan {
    #[default]
    Pending,
    Reading(u64),
    Done,
}

#[derive(Clone)]
pub struct TorrentStats {
    pub total_bytes: u64,
    pub progress_bytes: u64,
    pub left_bytes: u64,
    pub uploaded_bytes: u64,
    pub(crate) session_downloaded: u64,
    pub finished: bool,
    pub file_progress: Arc<Vec<u64>>,
    pub owned_files: Vec<usize>,
    pub file_scan: FileScan,
    pub error: Option<String>,
    pub storage_error: bool,
    pub flush_failed: bool,
    pub live: Option<LiveStats>,
    pub peers: Arc<[PeerSnapshot]>,
    pub swarm_seeders: Option<u32>,
    pub swarm_leechers: Option<u32>,
    pub(crate) finished_signal: Option<Arc<tokio::sync::Notify>>,
}

impl TorrentStats {
    pub(crate) fn initial(total_bytes: u64, left_bytes: u64, file_lens: Vec<u64>) -> Self {
        let file_progress = Arc::new(vec![0u64; file_lens.len()]);
        Self {
            total_bytes,
            progress_bytes: 0,
            left_bytes,
            uploaded_bytes: 0,
            session_downloaded: 0,
            finished: false,
            file_progress,
            owned_files: Vec::new(),
            file_scan: FileScan::default(),
            error: None,
            storage_error: false,
            flush_failed: false,
            live: Some(LiveStats::default()),
            peers: Arc::from(Vec::new()),
            swarm_seeders: None,
            swarm_leechers: None,
            finished_signal: None,
        }
    }

    pub(crate) fn set_error(&mut self, error: String, storage: bool) {
        self.error = Some(error);
        self.storage_error = storage;
    }

    pub(crate) fn clear_error(&mut self) {
        self.error = None;
        self.storage_error = false;
    }

    pub(crate) fn set_peers(&mut self, peers: Vec<PeerSnapshot>) {
        self.peers = peers.into();
    }

    pub(crate) fn clear_peers(&mut self) {
        if !self.peers.is_empty() {
            self.set_peers(Vec::new());
        }
    }

    pub(crate) fn live_mut(&mut self) -> &mut LiveStats {
        self.live.get_or_insert_with(LiveStats::default)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clearing_the_error_also_clears_its_kind() {
        let mut stats = TorrentStats::initial(10, 10, vec![10]);
        assert_eq!((stats.error.as_deref(), stats.storage_error), (None, false));
        stats.set_error("Disk write failed: full".into(), true);
        assert_eq!(
            (stats.error.as_deref(), stats.storage_error),
            (Some("Disk write failed: full"), true)
        );
        stats.clear_error();
        assert_eq!((stats.error.as_deref(), stats.storage_error), (None, false));
    }

    #[test]
    fn cloned_stats_share_file_progress_until_written() {
        let stats = TorrentStats::initial(10, 10, vec![5, 5]);
        let polled = stats.clone();
        assert!(Arc::ptr_eq(&polled.file_progress, &stats.file_progress));
    }
}
