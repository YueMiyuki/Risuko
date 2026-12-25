use std::collections::HashMap;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;

use risuko_util::sync::Mutex;
use tokio::sync::watch;

use super::private::PrivateClaim;
use super::{torrent_root, AddTorrent, AddTorrentOptions, AddTorrentResponse, Session};
use crate::api::TorrentIdOrHash;
use crate::core::metainfo::parse_torrent;
use crate::core::{Id20, Lengths};
use crate::torrent::{spawn as spawn_torrent, ManagedTorrent, TorrentCommand, TorrentInit};

#[derive(Default)]
pub(super) struct SessionInner {
    pub(super) torrents: HashMap<usize, Arc<ManagedTorrent>>,
    pub(super) by_hash: HashMap<Id20, usize>,
    pub(super) claims: HashMap<usize, PrivateClaim>,
    pub(super) next_id: usize,
    pub(super) removals: HashMap<Id20, watch::Receiver<()>>,
}

pub(super) struct InfoHashReleaseGuard<'a> {
    inner: &'a Mutex<SessionInner>,
    info_hash: Id20,
    id: usize,
}

impl<'a> InfoHashReleaseGuard<'a> {
    pub(super) fn new(inner: &'a Mutex<SessionInner>, info_hash: Id20, id: usize) -> Self {
        Self {
            inner,
            info_hash,
            id,
        }
    }

    fn keep(self) {
        std::mem::forget(self);
    }
}

impl Drop for InfoHashReleaseGuard<'_> {
    fn drop(&mut self) {
        let mut inner = self.inner.lock();
        if inner.by_hash.get(&self.info_hash) == Some(&self.id) {
            inner.by_hash.remove(&self.info_hash);
        }
    }
}

pub(super) const NOT_FOUND: &str = "not found";

impl Session {
    pub async fn add_torrent(
        self: &Arc<Self>,
        which: AddTorrent,
        opts: Option<AddTorrentOptions>,
    ) -> Result<AddTorrentResponse, String> {
        let opts = opts.unwrap_or_default();
        let AddTorrent::TorrentFileBytes(bytes) = which;
        let meta = parse_torrent(&bytes).map_err(|e| format!("parse torrent: {e}"))?;
        self.add_from_meta(meta, opts).await
    }

    async fn existing_live_torrent(
        &self,
        info_hash: Id20,
    ) -> Result<Option<(usize, Arc<ManagedTorrent>)>, String> {
        let existing = {
            let inner = self.inner.lock();
            inner
                .by_hash
                .get(&info_hash)
                .copied()
                .and_then(|id| inner.torrents.get(&id).cloned().map(|t| (id, t)))
        };
        let Some((id, handle)) = existing else {
            return Ok(None);
        };
        if !managed_needs_rescan(&handle).await {
            return Ok(Some((id, handle)));
        }
        tracing::info!(
            "dropping stale torrent id={id} ({}) to re-verify local files",
            info_hash.to_hex()
        );
        match self.delete(TorrentIdOrHash::Id(id), false).await {
            Ok(()) => {}
            Err(e) if e == NOT_FOUND => {}
            Err(e) => return Err(e),
        }
        Ok(None)
    }

    pub async fn add_from_meta(
        self: &Arc<Self>,
        meta: crate::core::TorrentMeta,
        opts: AddTorrentOptions,
    ) -> Result<AddTorrentResponse, String> {
        let info = meta.info.clone();
        if let Some((id, t)) = self.existing_live_torrent(meta.info_hash).await? {
            return Ok(AddTorrentResponse::AlreadyManaged(id, t));
        }
        self.ensure_discovery().await;

        let root_dir = opts
            .output_folder
            .map(PathBuf::from)
            .unwrap_or_else(|| self.output_dir.clone());
        let create_subfolder = opts.create_subfolder;
        let root_dir = torrent_root(&info, &root_dir, create_subfolder);

        let lengths = Lengths::new(info.total_length(), info.piece_length)
            .map_err(|e| format!("bad lengths: {e}"))?;
        let mut meta = meta;
        append_extra_tracker_tier(&mut meta, extra_tracker_tier(opts.trackers, info.private));
        let meta = Arc::new(meta);
        let id = {
            let mut inner = self.inner.lock();
            if let Some(&existing) = inner.by_hash.get(&meta.info_hash) {
                if let Some(t) = inner.torrents.get(&existing).cloned() {
                    return Ok(AddTorrentResponse::AlreadyManaged(existing, t));
                }
                return Err("torrent for this info-hash is already being added".to_string());
            }
            let id = inner.next_id;
            inner.next_id += 1;
            inner.by_hash.insert(meta.info_hash, id);
            id
        };
        // A dropped or failed add must not leave the hash taken
        let reservation = InfoHashReleaseGuard::new(&self.inner, meta.info_hash, id);
        let verifier = crate::core::PieceVerifier::from_meta(&meta)
            .map_err(|e| format!("build verifier: {e}"))?;
        // v2 reserved bit only for pure-v2; Xunlei peers drop it asserted on a v1 info_hash
        let advertise_v2 = matches!(meta.meta_version, crate::core::metainfo::MetaVersion::V2);
        let profile_proxy = self.p2p_proxy.read().await.clone();
        let route_proxy = if opts.p2p_proxy_is_task_override {
            opts.p2p_proxy.clone()
        } else {
            opts.p2p_proxy.clone().or(profile_proxy)
        };
        let previous_removal = self.inner.lock().removals.get(&meta.info_hash).cloned();
        let init = TorrentInit {
            previous_removal,
            meta: Arc::clone(&meta),
            lengths,
            root_dir,
            only_files: opts.only_files,
            known_files: opts.known_files,
            allow_existing_files: opts.allow_existing_files,
            initial_owned_files: opts.initial_owned_files,
            keep_files: opts.keep_files,
            max_outstanding_per_peer: self.opts.max_outstanding_requests_per_peer,
            max_peers: self.opts.max_peers_per_torrent,
            hash_fail_ban_strikes: self.opts.hash_fail_ban_strikes,
            encryption: self.opts.encryption,
            advertise_v2,
            verifier,
            create_subfolder,
            utp: self
                .utp_for_route(route_proxy.clone(), opts.p2p_proxy_is_task_override)
                .await,
            limits: crate::limiter::TorrentLimits {
                down: crate::limiter::Throttle::new(
                    self.download_limiter.clone(),
                    Arc::new(crate::limiter::RateLimiter::new(opts.download_limit)),
                ),
                up: crate::limiter::Throttle::new(
                    self.upload_limiter.clone(),
                    Arc::new(crate::limiter::RateLimiter::new(opts.upload_limit)),
                ),
            },
            dht: if info.private {
                None
            } else {
                self.dht.lock().clone()
            },
            p2p_proxy: route_proxy,
            p2p_proxy_is_task_override: opts.p2p_proxy_is_task_override,
            tracker_source_addr: self.tracker_source_addr,
            blocklist: self.blocklist.clone(),
            conn_budget: self.conn_budget.clone(),
            finished_signal: self.opts.finished_signal.clone(),
        };
        let claim = info
            .private
            .then(|| PrivateClaim::new(self.dht.lock().as_ref(), meta.announce_infohashes()));
        let handle = spawn_torrent(id, init, self.peer_id, self.listen_port)
            .await
            .map_err(|e| format!("spawn torrent: {e}"))?;
        {
            let mut inner = self.inner.lock();
            inner.torrents.insert(id, handle.clone());
            inner.claims.extend(claim.map(|claim| (id, claim)));
        }
        reservation.keep();
        if !opts.initial_peers.is_empty() || !opts.initial_tracker_peers.is_empty() {
            let cmd_tx = handle.cmd_tx();
            let peers = opts.initial_peers;
            let tracker_peers = opts.initial_tracker_peers;
            tracing::info!(
                "Seeding torrent id={id} with {} tracker and {} manual peers",
                tracker_peers.len(),
                peers.len(),
            );
            tokio::spawn(async move {
                for addr in tracker_peers {
                    if cmd_tx
                        .send(crate::torrent::TorrentCommand::AddPeer(
                            crate::torrent::PeerCandidate {
                                addr,
                                source: crate::torrent::PeerSource::Tracker,
                            },
                        ))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
                for addr in peers {
                    if cmd_tx
                        .send(crate::torrent::TorrentCommand::AddPeer(
                            crate::torrent::PeerCandidate {
                                addr,
                                source: crate::torrent::PeerSource::Manual,
                            },
                        ))
                        .await
                        .is_err()
                    {
                        break;
                    }
                }
            });
        }
        if !info.private {
            if let Some(lsd) = self.lsd.lock().as_ref() {
                for hash in meta.announce_infohashes() {
                    lsd.add_infohash(hash);
                }
            }
        }
        Ok(AddTorrentResponse::Added(id, handle))
    }

    pub fn with_torrents<F, T>(&self, f: F) -> T
    where
        F: FnOnce(&mut dyn Iterator<Item = (usize, Arc<ManagedTorrent>)>) -> T,
    {
        let snapshot: Vec<(usize, Arc<ManagedTorrent>)> = self
            .inner
            .lock()
            .torrents
            .iter()
            .map(|(id, h)| (*id, h.clone()))
            .collect();
        let mut iter = snapshot.into_iter();
        f(&mut iter)
    }

    pub fn get(&self, which: TorrentIdOrHash) -> Option<Arc<ManagedTorrent>> {
        let inner = self.inner.lock();
        match which {
            TorrentIdOrHash::Id(id) => inner.torrents.get(&id).cloned(),
            TorrentIdOrHash::Hash(h) => inner
                .by_hash
                .get(&h)
                .and_then(|id| inner.torrents.get(id))
                .cloned()
                .or_else(|| {
                    inner
                        .torrents
                        .values()
                        .find(|handle| {
                            handle
                                .metadata
                                .load()
                                .as_ref()
                                .is_some_and(|meta| meta.announce_infohashes().contains(&h))
                        })
                        .cloned()
                }),
        }
    }

    pub async fn pause(&self, handle: &Arc<ManagedTorrent>) -> Result<(), String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle
            .cmd_tx()
            .send(TorrentCommand::Pause(tx))
            .await
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())
    }

    pub async fn pause_if_halted(&self, handle: &Arc<ManagedTorrent>) -> Result<(), String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle
            .cmd_tx()
            .send(TorrentCommand::PauseIfHalted(tx))
            .await
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())
    }

    pub async fn unpause(&self, handle: &Arc<ManagedTorrent>) -> Result<(), String> {
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle
            .cmd_tx()
            .send(TorrentCommand::Unpause(tx))
            .await
            .map_err(|e| e.to_string())?;
        rx.await.map_err(|e| e.to_string())
    }

    pub async fn add_peer(&self, info_hash: Id20, addr: SocketAddr) -> Result<(), String> {
        let handle = self
            .get(TorrentIdOrHash::Hash(info_hash))
            .ok_or_else(|| "torrent not found".to_string())?;
        handle
            .cmd_tx()
            .send(TorrentCommand::AddPeer(crate::torrent::PeerCandidate {
                addr,
                source: crate::torrent::PeerSource::Manual,
            }))
            .await
            .map_err(|e| e.to_string())
    }

    pub async fn add_trackers(&self, info_hash: Id20, urls: Vec<String>) -> Result<usize, String> {
        let handle = self
            .get(TorrentIdOrHash::Hash(info_hash))
            .ok_or_else(|| "torrent not found".to_string())?;
        let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
        handle
            .cmd_tx()
            .send(TorrentCommand::AddTrackers { urls, ack: ack_tx })
            .await
            .map_err(|e| e.to_string())?;
        ack_rx.await.map_err(|e| e.to_string())
    }
}

async fn managed_needs_rescan(handle: &ManagedTorrent) -> bool {
    let stats = handle.stats();
    if stats.finished {
        return true;
    }
    if stats.progress_bytes == 0 {
        return false;
    }
    match handle
        .with_metadata(|meta| crate::storage::FilesystemStorage::new(&meta.info, &handle.root_dir))
    {
        Ok(storage) => !storage.has_existing_payload_files().await,
        Err(_) => false,
    }
}

pub(super) fn append_extra_tracker_tier(
    meta: &mut crate::core::TorrentMeta,
    mut extra: Vec<String>,
) {
    let mut tiers = crate::torrent::declared_tracker_tiers(meta);
    extra.retain(|url| !tiers.iter().flatten().any(|known| known == url));
    if extra.is_empty() {
        return;
    }
    tiers.push(extra);
    meta.announce_list = tiers;
}

pub(super) fn extra_tracker_tier(extra: Option<Vec<String>>, private: bool) -> Vec<String> {
    match extra {
        Some(extra) if !private => crate::torrent::split_tracker_lists(extra),
        _ => Vec::new(),
    }
}
