mod peer;
pub(crate) mod scheduler;
mod server_walk;
mod sources;
#[cfg(test)]
pub(crate) mod testing;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use risuko_util::limiter::Throttle;
use tokio_util::sync::CancellationToken;

use crate::kad::{KadLookupStatus, KadService};
use crate::partial;
use crate::protocol::new_user_hash;
use crate::share::{PartMap, ShareContext, SharedFile};
use crate::storage::{ChunkManager, Store};
use crate::types::*;

use peer::{PeerContext, PeerTimeouts};
use scheduler::Scheduler;
use server_walk::ServerWalk;
use sources::{Candidate, Origin};

#[derive(Debug)]
pub struct Ed2kCompleted {
    pub path: PathBuf,
    pub hashset: Vec<[u8; 16]>,
    pub claim: partial::PathClaim,
}

#[expect(
    clippy::too_many_arguments,
    reason = "the engine hands over its task state piece by piece"
)]
pub async fn run_ed2k_download_with_proxy(
    file_link: &Ed2kFileLink,
    target: partial::PathClaim,
    auto_rename: bool,
    ed2k_servers: Vec<String>,
    client_port: u16,
    kad_udp_port: Option<u16>,
    kad: Option<Arc<KadService>>,
    kad_status: Arc<risuko_util::sync::Mutex<Option<KadLookupStatus>>>,
    total: Arc<AtomicU64>,
    completed: Arc<AtomicU64>,
    speed: Arc<AtomicU64>,
    connections: Arc<AtomicU32>,
    cancel_token: CancellationToken,
    proxy: risuko_http::ProxyConnector,
    throttle: Throttle,
    share: Option<ShareContext>,
) -> Result<Ed2kCompleted, String> {
    let cancel = cancel_token.child_token();
    let _stop_on_drop = cancel.clone().drop_guard();
    total.store(file_link.file_size, Ordering::Relaxed);
    let parts = PartMap::new(file_link.file_size);
    let store = open_store(
        file_link,
        target.path(),
        parts.clone(),
        completed,
        cancel.clone(),
    )
    .await?;

    let client_hash = share
        .as_ref()
        .map_or_else(new_user_hash, |share| share.user_hash);
    let _partial_share = share.as_ref().map(|share| {
        share.share(SharedFile::partial(
            file_link.file_hash_bytes,
            file_link.file_name.clone(),
            file_link.file_size,
            partial::part_path(target.path()),
            parts.clone(),
        ))
    });
    let scheduler = Scheduler::new(cancel.clone(), all_loopback(&ed2k_servers));
    if let Some(share) = &share {
        share.registry.watch_offers(&scheduler);
    }
    for &addr in &file_link.sources {
        // a low ID in a link cannot be dialled
        if is_high_id(u32::from_le_bytes(addr.ip().octets())) {
            scheduler.submit(Candidate::new(addr, Origin::Link));
        }
    }
    let context = Arc::new(PeerContext {
        file_hash: file_link.file_hash_bytes,
        client_hash,
        client_port,
        store: store.clone(),
        scheduler: scheduler.clone(),
        proxy: proxy.clone(),
        throttle,
        cancel: cancel.clone(),
        timeouts: PeerTimeouts::default(),
    });
    let peers = tokio::spawn(
        scheduler
            .clone()
            .run(move |candidate, permit| peer::run(context.clone(), candidate, permit)),
    );

    let walk = ServerWalk {
        file_hash: file_link.file_hash_bytes,
        file_size: file_link.file_size,
        client_hash,
        // not the user hash, so this login does not collide with the upload announcer's
        login_hash: new_user_hash(),
        client_port,
        kad_udp_port,
        servers: ed2k_servers,
        proxy,
        store: store.clone(),
        scheduler,
        cancel: cancel_token,
        speed,
        connections,
    };
    let outcome = walk.run(kad, &kad_status, cancel.child_token()).await;
    cancel.cancel();
    // no peer may still be writing when the file is moved into place
    peers.await.map_err(|e| format!("Peer task failed: {e}"))?;
    outcome?;
    // the part file is closed before it is moved
    drop((walk, store));

    let hashset = parts.hashset().unwrap_or_default();
    let claim = tokio::task::spawn_blocking(move || partial::finalize(target, auto_rename))
        .await
        .map_err(|e| format!("Finalize task failed: {e}"))??;
    Ok(Ed2kCompleted {
        path: claim.path().to_path_buf(),
        hashset,
        claim,
    })
}

// opens the part file and takes over what an earlier run of this download verified
async fn open_store(
    file_link: &Ed2kFileLink,
    final_path: &Path,
    parts: PartMap,
    completed: Arc<AtomicU64>,
    cancel: CancellationToken,
) -> Result<Arc<Store>, String> {
    let link = file_link.clone();
    let final_path = final_path.to_path_buf();
    let met_path = partial::met_path(&final_path);
    let (chunks, met) = tokio::task::spawn_blocking(move || {
        let part_path = partial::part_path(&final_path);
        let met_path = partial::met_path(&final_path);
        let met = partial::load_met(&met_path, &link);
        if met.is_none() {
            // the record of the owner is written before the part file exists
            let owner = partial::Met::new(link.file_hash_bytes, link.file_size, None, Vec::new());
            let written = if part_path.exists() {
                Err(std::io::Error::new(
                    std::io::ErrorKind::AlreadyExists,
                    "partial file belongs to another download",
                ))
            } else {
                partial::save_met(&met_path, &owner)
            };
            written.map_err(|e| format!("Failed to write {}: {e}", met_path.display()))?;
        }
        let mut chunks = ChunkManager::new(part_path, link.file_size, link.file_hash_bytes, parts);
        chunks.init_file()?;
        Ok::<_, String>((chunks, met))
    })
    .await
    .map_err(|e| format!("Setup task failed: {e}"))??;
    let store = Arc::new(Store::new(chunks, met_path, completed, cancel));
    store.restore(met.as_ref()).await?;
    Ok(store)
}

fn all_loopback(servers: &[String]) -> bool {
    !servers.is_empty()
        && servers.iter().all(|server| {
            server
                .trim()
                .parse::<std::net::SocketAddr>()
                .is_ok_and(|addr| addr.ip().is_loopback())
        })
}

#[cfg(test)]
mod tests;
