use std::sync::Arc;

use risuko_util::sync::Mutex;
use tokio::sync::watch;

use super::registry::{InfoHashReleaseGuard, NOT_FOUND};
use super::Session;
use crate::api::TorrentIdOrHash;
use crate::torrent::{ManagedTorrent, TorrentCommand};

const SHUTDOWN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

impl Session {
    pub async fn delete(&self, which: TorrentIdOrHash) -> Result<(), String> {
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
        self.list_in_lan(&handle, false);
        let (tx, rx) = tokio::sync::oneshot::channel();
        handle
            .cmd_tx()
            .send(TorrentCommand::Remove(tx, removed_tx))
            .await
            .map_err(|error| error.to_string())?;
        let _ = rx.await;
        drop(hash_release);
        drop(claim);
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
