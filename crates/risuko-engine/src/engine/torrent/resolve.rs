use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::add::{OnDisk, TorrentHandle, TorrentSource};
use super::bt;
use super::content::TorrentContent;
use super::magnet_cache::{ResolvedMagnetMeta, MAGNET_ROUTE_CHANGED};
use super::metadata_file::{load_saved, save_if_asked};
use super::tuning::p2p_proxy_from_options;
use super::TorrentEngine;
use crate::engine::options::TASK_P2P_PROXY_OVERRIDE_KEY;
use crate::engine::torrent_paths::NewTorrentPaths;

pub(crate) struct FoundMagnet {
    meta: Arc<ResolvedMagnetMeta>,
    was_saved: bool,
    route: CancellationToken,
}

impl FoundMagnet {
    pub(crate) fn torrent_file(&self) -> Arc<[u8]> {
        self.meta.bytes.clone()
    }
}

fn from_saved(bytes: Vec<u8>) -> Arc<ResolvedMagnetMeta> {
    Arc::new(ResolvedMagnetMeta {
        bytes: bytes.into(),
        peers: Arc::default(),
        tracker_peers: Arc::default(),
    })
}

impl TorrentEngine {
    pub async fn magnet_route_generation(&self) -> u64 {
        self.magnet_cache.route_snapshot().await.0
    }

    // Ends when the P2P route in use now is replaced
    pub(crate) async fn current_magnet_route(&self) -> CancellationToken {
        self.magnet_cache.route_snapshot().await.1
    }

    pub(crate) async fn saved_magnet_metadata(
        &self,
        magnet_uri: &str,
        options: &Map<String, Value>,
    ) -> Option<bt::TorrentMeta> {
        let bytes = load_saved(magnet_uri, options, &self.output_dir).await?;
        bt::parse_torrent(&bytes).ok()
    }

    pub(crate) async fn find_magnet(
        &self,
        magnet_uri: &str,
        options: &Map<String, Value>,
        timeout_secs: u64,
        route: CancellationToken,
    ) -> Result<FoundMagnet, String> {
        let saved = load_saved(magnet_uri, options, &self.output_dir).await;
        let was_saved = saved.is_some();
        let meta = match saved {
            Some(bytes) => from_saved(bytes),
            None => {
                self.look_up(magnet_uri, options, timeout_secs, &route)
                    .await?
            }
        };
        Ok(FoundMagnet {
            meta,
            was_saved,
            route,
        })
    }

    pub(crate) async fn add_found_magnet(
        &self,
        magnet_uri: &str,
        options: &Map<String, Value>,
        found: FoundMagnet,
        on_disk: OnDisk,
        paths: Option<&mut NewTorrentPaths>,
    ) -> Result<TorrentHandle, String> {
        let FoundMagnet {
            meta: found,
            was_saved,
            route,
        } = found;
        let _route_guard = self.p2p_route_lock.lock().await;
        if route.is_cancelled() {
            return Err(MAGNET_ROUTE_CHANGED.to_string());
        }
        tracing::info!(
            "Magnet resolved with {} discovered peers; seeding download",
            found.peers.len()
        );
        let meta = bt::parse_torrent(&found.bytes)
            .map_err(|e| format!("Failed to parse resolved metadata: {e}"))?;
        let (initial_peers, tracker_peers) = bt::split_initial_peer_sources(
            meta.info.private,
            found.peers.to_vec(),
            found.tracker_peers.to_vec(),
        );
        let source = TorrentSource {
            meta,
            initial_peers,
            tracker_peers,
            magnet_select: bt::Magnet::parse(magnet_uri)
                .ok()
                .and_then(|magnet| magnet.select_only),
        };
        let handle = self.add(source, options, on_disk, paths).await?;

        if !was_saved {
            // Not waited for, since other torrents cannot be added until this one is
            drop(save_if_asked(&found.bytes, options, &self.output_dir));
        }
        Ok(handle)
    }

    pub async fn resolve_magnet_at_generation(
        &self,
        magnet_uri: &str,
        options: &Map<String, Value>,
        timeout_secs: u64,
        generation: u64,
    ) -> Result<TorrentContent, String> {
        let route = self.magnet_cache.route_snapshot_for(generation).await?;
        let managed = bt::Magnet::parse(magnet_uri).ok().and_then(|magnet| {
            self.session
                .get(bt::TorrentIdOrHash::Hash(magnet.info_hash()))
        });
        if let Some(content) = managed.and_then(|handle| {
            handle
                .with_metadata(|meta| TorrentContent::of(&meta.info))
                .ok()
        }) {
            return Ok(content);
        }

        tracing::info!(
            "Resolving magnet metadata: {}",
            crate::engine::util::redact_url(magnet_uri)
        );
        let started = Instant::now();
        let found = self
            .look_up(magnet_uri, options, timeout_secs, &route)
            .await?;
        let meta = bt::parse_torrent(&found.bytes)
            .map_err(|e| format!("Failed to parse resolved metadata: {e}"))?;
        let content = TorrentContent::of(&meta.info);
        tracing::info!(
            "Magnet metadata resolved in {:?} ({} files)",
            started.elapsed(),
            content.files.len()
        );
        Ok(content)
    }

    async fn look_up(
        &self,
        magnet_uri: &str,
        options: &Map<String, Value>,
        timeout_secs: u64,
        route: &CancellationToken,
    ) -> Result<Arc<ResolvedMagnetMeta>, String> {
        self.session.ensure_discovery().await;
        let has_own_proxy = options
            .get(TASK_P2P_PROXY_OVERRIDE_KEY)
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let proxy = p2p_proxy_from_options(options)?;
        let utp = if has_own_proxy {
            own_utp_socket(proxy.clone()).await
        } else {
            self.session.utp_socket()
        };
        let trackers = Self::listed_trackers(options);
        let listen_port = self.session.listen_port();
        let encryption = self.session.encryption_policy();
        let budget = self.session.conn_budget();
        let uri = magnet_uri.to_string();
        let resolve = move || async move {
            let timeout = Duration::from_secs(timeout_secs);
            let resolving = bt::magnet::resolve_with_conn_budget(
                &uri,
                &trackers,
                &[],
                listen_port,
                timeout,
                encryption,
                utp,
                proxy,
                Some(budget),
                None,
            );
            let resolved = tokio::time::timeout(timeout, resolving)
                .await
                .map_err(|_| "Timed out resolving magnet metadata".to_string())?
                .map_err(|e| format!("Failed to resolve magnet: {e}"))?;
            Ok(metadata_of(resolved))
        };

        // A lookup through the proxy of one task is not shared with others
        let shared_as = bt::Magnet::parse(magnet_uri)
            .ok()
            .filter(|_| !has_own_proxy)
            .map(|magnet| *magnet.info_hash().as_bytes());
        let found = match shared_as {
            Some(key) => self.magnet_cache.get_or_resolve(key, resolve).await?,
            None => tokio::select! {
                result = resolve() => Arc::new(result?),
                () = route.cancelled() => return Err(MAGNET_ROUTE_CHANGED.to_string()),
            },
        };
        if route.is_cancelled() {
            return Err(MAGNET_ROUTE_CHANGED.to_string());
        }
        Ok(found)
    }
}

fn metadata_of(resolved: bt::magnet::Resolved) -> ResolvedMagnetMeta {
    let bytes = bt::magnet::synth_torrent_bytes(
        &resolved.info_bytes,
        &resolved.trackers,
        &resolved.web_seeds,
        &resolved.piece_layers,
    );
    ResolvedMagnetMeta {
        bytes: bytes.into(),
        peers: resolved.peers.into(),
        tracker_peers: resolved.tracker_peers.into(),
    }
}

async fn own_utp_socket(
    proxy: Option<risuko_http::ProxyConnector>,
) -> Option<Arc<bt::utp::UtpSocket>> {
    let any = SocketAddr::from(([0, 0, 0, 0], 0));
    match bt::utp::UtpSocket::bind_with_proxy(any, proxy).await {
        Ok(socket) => {
            socket.refuse_inbound();
            Some(socket)
        }
        Err(error) => {
            tracing::warn!("task µTP route unavailable during magnet resolve: {error}");
            None
        }
    }
}

#[cfg(all(test, unix))]
mod tests {
    use serde_json::json;
    use std::path::Path;

    use super::super::test_torrents::{quiet_engine, v1_torrent};
    use super::*;

    fn found(bytes: &[u8], route: CancellationToken) -> FoundMagnet {
        FoundMagnet {
            meta: from_saved(bytes.to_vec()),
            was_saved: false,
            route,
        }
    }

    #[tokio::test]
    async fn a_found_magnet_does_not_wait_until_its_details_are_saved() {
        let bytes = v1_torrent("pack", &[(&["a.bin"], &[7u8; 100])]);
        let hash = bt::parse_torrent(&bytes).unwrap().info_hash.to_hex();
        let dir = tempfile::tempdir().unwrap();
        let options = saved_metadata_options(dir.path());
        let engine = quiet_engine(dir.path()).await;
        // Writing to it hangs until somebody reads it
        let slow = dir.path().join(format!("{hash}.torrent"));
        let made = std::process::Command::new("mkfifo").arg(&slow).status();
        assert!(made.unwrap().success());

        let found = found(&bytes, CancellationToken::new());
        let magnet = format!("magnet:?xt=urn:btih:{hash}");
        let added = engine.add_found_magnet(&magnet, &options, found, OnDisk::default(), None);
        let added = tokio::time::timeout(Duration::from_secs(10), added).await;

        assert_eq!(tokio::fs::read(&slow).await.unwrap(), bytes);
        added.expect("waited for the drive").unwrap();
        engine.shutdown(|_| false).await;
    }

    #[tokio::test]
    async fn a_failed_found_magnet_does_not_write_saved_metadata() {
        let bytes = v1_torrent("pack", &[(&["a.bin"], &[7u8; 100])]);
        let hash = bt::parse_torrent(&bytes).unwrap().info_hash.to_hex();
        let dir = tempfile::tempdir().unwrap();
        let options = saved_metadata_options(dir.path());
        let engine = quiet_engine(dir.path()).await;
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let found = found(&bytes, cancelled);
        let magnet = format!("magnet:?xt=urn:btih:{hash}");
        let res = engine
            .add_found_magnet(&magnet, &options, found, OnDisk::default(), None)
            .await;
        assert!(res.is_err());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!dir.path().join(format!("{hash}.torrent")).exists());
        engine.shutdown(|_| false).await;
    }

    fn saved_metadata_options(dir: &Path) -> Map<String, Value> {
        let mut options = Map::new();
        options.insert("bt-save-metadata".into(), json!(true));
        options.insert("bt-load-saved-metadata".into(), json!(true));
        options.insert("dir".into(), json!(dir.to_str().unwrap()));
        options
    }
}
