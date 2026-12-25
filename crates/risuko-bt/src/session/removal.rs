use std::path::PathBuf;
use std::sync::Arc;

use risuko_util::sync::Mutex;
use tokio::sync::watch;

use super::registry::{InfoHashReleaseGuard, NOT_FOUND};
use super::Session;
use crate::api::TorrentIdOrHash;
use crate::torrent::{ManagedTorrent, TorrentCommand};

const SHUTDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

impl Session {
    pub async fn delete(&self, which: TorrentIdOrHash, with_files: bool) -> Result<(), String> {
        let (removed_tx, removed_rx) = watch::channel(());
        // The claim is released only once the actor has stopped
        let (handle, claim) = {
            let mut inner = self.inner.lock();
            let id = match which {
                TorrentIdOrHash::Id(id) => id,
                TorrentIdOrHash::Hash(hash) => *inner
                    .by_hash
                    .get(&hash)
                    .ok_or_else(|| NOT_FOUND.to_string())?,
            };
            let handle = inner
                .torrents
                .remove(&id)
                .ok_or_else(|| NOT_FOUND.to_string())?;
            inner.removals.retain(|_, done| done.has_changed().is_ok());
            inner.removals.insert(handle.info_hash, removed_rx);
            (handle, inner.claims.remove(&id))
        };
        let hash_release = InfoHashReleaseGuard::new(&self.inner, handle.info_hash, handle.id);
        let is_private = handle
            .metadata
            .load()
            .as_ref()
            .is_some_and(|meta| meta.info.private);
        if !is_private {
            if let Some(lsd) = self.lsd.lock().as_ref() {
                let hashes = handle
                    .metadata
                    .load()
                    .as_ref()
                    .map_or_else(|| vec![handle.info_hash], |meta| meta.announce_infohashes());
                for hash in hashes {
                    lsd.remove_infohash(hash);
                }
            }
        }
        let data = with_files.then(|| data_paths(&handle)).flatten();
        let (tx, rx) = tokio::sync::oneshot::channel();
        if let Err(error) = handle
            .cmd_tx()
            .send(TorrentCommand::Remove(tx, removed_tx))
            .await
        {
            return Err(error.to_string());
        }
        let _ = rx.await;
        drop(hash_release);
        drop(claim);
        if let Some(paths) = data {
            for (p, is_dir) in paths {
                let res = if is_dir {
                    tokio::fs::remove_dir_all(&p).await
                } else {
                    tokio::fs::remove_file(&p).await
                };
                match res {
                    Ok(()) => tracing::info!("deleted torrent data: {}", p.display()),
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => tracing::warn!("failed to delete {}: {}", p.display(), e),
                }
                if p.parent()
                    .and_then(|parent| parent.file_name())
                    .is_some_and(|name| name == crate::storage::PARTS_DIR)
                {
                    if let Some(parent) = p.parent() {
                        let _ = tokio::fs::remove_dir(parent).await;
                    }
                }
            }
        }
        Ok(())
    }

    pub async fn shutdown(&self) {
        tokio::join!(self.shutdown_with_records(|_| false), self.release_ports());
    }

    pub async fn release_ports(&self) {
        let forwarding = self.port_forwarding.lock().take();
        if let Some(forwarding) = forwarding {
            forwarding.close().await;
        }
    }

    pub async fn shutdown_with_records(
        &self,
        wants_record: impl Fn(usize) -> bool,
    ) -> Vec<(usize, crate::resume::ResumeRecord)> {
        let (handles, removals): (Vec<Arc<ManagedTorrent>>, Vec<watch::Receiver<()>>) = {
            let inner = self.inner.lock();
            (
                inner.torrents.values().cloned().collect(),
                inner.removals.values().cloned().collect(),
            )
        };
        let removals = removals.into_iter().map(|mut done| async move {
            let _ = done.changed().await;
        });
        let records = Mutex::new(Vec::new());
        let stops = handles.iter().map(|handle| {
            let (records, record) = (&records, wants_record(handle.id));
            async move {
                let (ack, stopped) = tokio::sync::oneshot::channel();
                let stop = TorrentCommand::Stop { record, ack };
                if handle.cmd_tx().send(stop).await.is_ok() {
                    if let Ok(Some(record)) = stopped.await {
                        records.lock().push((handle.id, record));
                    }
                }
            }
        });
        let all = futures_util::future::join(
            futures_util::future::join_all(stops),
            futures_util::future::join_all(removals),
        );
        if tokio::time::timeout(SHUTDOWN_TIMEOUT, all).await.is_err() {
            tracing::warn!("torrent shutdown exceeded {SHUTDOWN_TIMEOUT:?}");
        }
        {
            let mut inner = self.inner.lock();
            inner.torrents.clear();
            inner.by_hash.clear();
            inner.claims.clear();
        }
        let dht = self.dht.lock().clone();
        if let Some(dht) = dht {
            dht.persist_routing_state().await;
        }
        records.into_inner()
    }
}

fn data_paths(handle: &ManagedTorrent) -> Option<Vec<(PathBuf, bool)>> {
    let create_subfolder = handle.create_subfolder;
    let root = handle.root_dir.clone();
    handle
        .with_metadata(|meta| {
            let name_empty = meta.info.name.is_empty();
            let parts_dir = (
                crate::storage::parts_dir_for(&root, &handle.info_hash.to_hex()),
                true,
            );
            if meta.info.single_file_mode && !name_empty {
                vec![
                    (
                        root.join(&*crate::core::metainfo::fs_component(&meta.info.name)),
                        false,
                    ),
                    parts_dir,
                ]
            } else if !meta.info.single_file_mode && create_subfolder && !name_empty {
                vec![(root, true)]
            } else {
                meta.info
                    .iter_file_details()
                    .filter(|f| !f.padding)
                    .filter_map(|f| {
                        let mut p = root.clone();
                        for c in f.filename.split('/') {
                            if !crate::core::metainfo::is_safe_component(c) {
                                return None;
                            }
                            p.push(&*crate::core::metainfo::fs_component(c));
                        }
                        Some((p, false))
                    })
                    .chain(std::iter::once(parts_dir))
                    .collect()
            }
        })
        .ok()
}
