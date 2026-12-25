use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::Mutex;

use super::bt;
use super::magnet_cache::MagnetMetaCache;
use super::stats::FileDetails;
use super::BtTuning;

pub struct BtHealthSnapshot {
    pub listen_port: u16,
    pub lsd_active: bool,
    pub upnp_enabled: bool,
    pub upnp_mappings: usize,
    pub upnp_attempts: usize,
    pub natpmp_mappings: usize,
    pub natpmp_attempts: usize,
    pub torrents: usize,
    pub dht_active: bool,
    pub dht_port: Option<u16>,
    pub dht_nodes: usize,
    pub dht_node_id_compliant: Option<bool>,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct StoppedTorrents {
    pub flush_failed: Vec<usize>,
    pub resume: Vec<(usize, bt::ResumeRecord)>,
    pub owned_files: Vec<(usize, Vec<usize>)>,
}

#[derive(Clone)]
pub struct TorrentEngine {
    pub(super) session: Arc<bt::Session>,
    pub(super) output_dir: PathBuf,
    pub(super) magnet_cache: MagnetMetaCache,
    // Held while a resolved magnet is added, so a new proxy does not take over half way
    pub(super) p2p_route_lock: Arc<Mutex<()>>,
    pub(super) file_details_cache: Arc<risuko_util::sync::Mutex<HashMap<usize, FileDetails>>>,
}

impl TorrentEngine {
    pub async fn new_with_tuning(output_dir: &Path, tuning: BtTuning) -> Result<Self, String> {
        std::fs::create_dir_all(output_dir)
            .map_err(|e| format!("Failed to create torrent output dir: {e}"))?;
        let session = Self::open_session(output_dir, &tuning).await?;
        tracing::info!(
            "Torrent engine initialized, output_dir={}",
            output_dir.display()
        );
        Ok(Self {
            session,
            output_dir: output_dir.to_path_buf(),
            magnet_cache: MagnetMetaCache::default(),
            p2p_route_lock: Arc::default(),
            file_details_cache: Arc::default(),
        })
    }

    async fn open_session(
        output_dir: &Path,
        tuning: &BtTuning,
    ) -> Result<Arc<bt::Session>, String> {
        let mut last_error = String::new();
        for port in tuning.listen_ports.iter().copied().chain([0]) {
            let options = tuning.session_options(port);
            match bt::Session::new_with_opts(output_dir.to_path_buf(), options).await {
                Ok(session) => {
                    if port == 0 && !tuning.listen_ports.is_empty() {
                        tracing::warn!(
                            "no configured BT listen port is available; using a random port"
                        );
                    }
                    return Ok(session);
                }
                Err(e) => {
                    if port != 0 {
                        tracing::debug!("BT listen port {port} unavailable ({e})");
                    }
                    last_error = e.to_string();
                }
            }
        }
        Err(format!("Failed to create torrent session: {last_error}"))
    }

    pub(super) fn handle(&self, torrent_id: usize) -> Result<Arc<bt::ManagedTorrent>, String> {
        self.session
            .get(bt::TorrentIdOrHash::Id(torrent_id))
            .ok_or_else(|| format!("torrent {torrent_id} not found"))
    }

    pub fn set_max_connections(&self, max: Option<usize>) {
        self.session.set_max_connections(max);
    }

    pub fn max_connections(&self) -> Option<usize> {
        Some(self.session.max_connections())
    }

    pub fn list_managed_torrents(&self) -> Vec<(usize, String)> {
        self.session.with_torrents(|torrents| {
            torrents
                .map(|(id, handle)| (id, handle.info_hash().to_hex()))
                .collect()
        })
    }

    pub fn health_snapshot(&self) -> Option<BtHealthSnapshot> {
        let session = &self.session;
        let upnp = session.upnp_status();
        Some(BtHealthSnapshot {
            listen_port: session.listen_port(),
            lsd_active: session.lsd_active(),
            upnp_enabled: upnp.enabled,
            upnp_mappings: upnp.mapping_count,
            upnp_attempts: upnp.discovery_attempts,
            natpmp_mappings: upnp.natpmp_mapping_count,
            natpmp_attempts: upnp.natpmp_attempts,
            torrents: session.with_torrents(|torrents| torrents.count()),
            dht_active: session.dht_active(),
            dht_port: session.dht_local_port(),
            dht_nodes: session.dht_routing_table_len(),
            dht_node_id_compliant: session.dht_node_id_compliant(),
        })
    }

    pub async fn set_peer_blocklist(
        &self,
        entries: Vec<String>,
    ) -> Result<bt::BlocklistApplyResult, String> {
        Ok(self.session.set_peer_blocklist(entries).await)
    }

    pub async fn reconfigure_p2p_proxy(
        &self,
        proxy: Option<risuko_http::ProxyConnector>,
        dht: Option<Arc<bt::dht::Dht>>,
    ) -> Result<(), String> {
        let _route_guard = self.p2p_route_lock.lock().await;
        self.session.reconfigure_p2p_proxy(proxy, dht).await
    }

    pub async fn invalidate_magnet_resolutions(&self) {
        let _route_guard = self.p2p_route_lock.lock().await;
        self.magnet_cache.invalidate().await;
    }

    pub async fn release_ports(&self) {
        self.session.release_ports().await;
    }

    pub async fn shutdown(&self, wants_record: impl Fn(usize) -> bool) -> StoppedTorrents {
        let handles: Vec<(usize, Arc<bt::ManagedTorrent>)> =
            self.session.with_torrents(|torrents| torrents.collect());
        let resume = self.session.shutdown_with_records(wants_record).await;
        let mut stopped = StoppedTorrents {
            resume,
            ..Default::default()
        };
        for (id, handle) in handles {
            let stats = handle.stats();
            if stats.flush_failed {
                stopped.flush_failed.push(id);
            }
            if !stats.owned_files.is_empty() {
                stopped.owned_files.push((id, stats.owned_files));
            }
        }
        stopped
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Map};
    use std::time::{Duration, Instant};

    use super::super::test_torrents::quiet_engine;
    use super::*;
    use crate::engine::options::EngineOptions;
    use crate::engine::torrent::{parse_torrent_file, OnDisk};

    #[tokio::test]
    async fn listen_port_list_falls_through_to_the_next_free_port() {
        let held = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
        let busy = held.local_addr().unwrap().port();
        let free = std::net::TcpListener::bind("0.0.0.0:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let dir = tempfile::tempdir().unwrap();
        let tuning = BtTuning {
            enable_upnp: Some(false),
            enable_lsd: Some(false),
            listen_ports: vec![busy, free],
            ..Default::default()
        };
        let engine = TorrentEngine::new_with_tuning(dir.path(), tuning)
            .await
            .unwrap();
        assert_eq!(engine.session.listen_port(), free);
        engine.shutdown(|_| false).await;
        drop(held);
    }

    #[tokio::test]
    async fn forced_encryption_reaches_the_session_that_magnet_lookups_follow() {
        let mut system = Map::new();
        system.insert("bt-force-encryption".into(), json!(true));
        let options = EngineOptions::from_config(&system, &Map::new());
        let dir = tempfile::tempdir().unwrap();
        let tuning = BtTuning {
            enable_upnp: Some(false),
            enable_lsd: Some(false),
            ..BtTuning::from_options(
                &options,
                Arc::new(bt::limiter::RateLimiter::unlimited()),
                Arc::new(bt::limiter::RateLimiter::unlimited()),
                None,
            )
        };
        let engine = TorrentEngine::new_with_tuning(dir.path(), tuning)
            .await
            .unwrap();
        assert_eq!(
            engine.session.encryption_policy(),
            bt::EncryptionPolicy::RequireEncryption
        );
        engine.shutdown(|_| false).await;
    }

    #[tokio::test]
    async fn a_healthy_shutdown_reports_no_failed_flushes() {
        use bt::bencode::{encode_to_vec, Value};
        use sha1::Digest;
        let dir = tempfile::tempdir().unwrap();
        let payload = vec![7u8; 1024];
        std::fs::write(dir.path().join("healthy.bin"), &payload).unwrap();
        let engine = quiet_engine(dir.path()).await;
        let info = Value::Dict(vec![
            (b"length".to_vec(), Value::Int(1024)),
            (b"name".to_vec(), Value::Bytes(b"healthy.bin".to_vec())),
            (b"piece length".to_vec(), Value::Int(1024)),
            (
                b"pieces".to_vec(),
                Value::Bytes(sha1::Sha1::digest(&payload).to_vec()),
            ),
        ]);
        let bytes = encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]));
        let mut options = Map::new();
        options.insert("dir".into(), json!(dir.path().to_string_lossy()));
        let meta = parse_torrent_file(&bytes).unwrap();
        let handle = engine
            .add(meta.into(), &options, OnDisk::default(), None)
            .await
            .unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !engine
            .get_torrent_stats(handle.id)
            .is_some_and(|stats| stats.is_finished)
        {
            assert!(Instant::now() < deadline, "the torrent never verified");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!engine.get_torrent_stats(handle.id).unwrap().flush_failed);

        let stopped = engine.shutdown(|_| false).await;
        assert!(stopped.flush_failed.is_empty());
        assert!(stopped.resume.is_empty());
        assert_eq!(stopped.owned_files, vec![(handle.id, vec![0])]);
    }
}
