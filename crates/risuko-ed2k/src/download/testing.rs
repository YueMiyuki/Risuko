use std::net::SocketAddrV4;
use std::path::PathBuf;
use std::sync::atomic::AtomicU64;
use std::sync::Arc;

use risuko_util::limiter::Throttle;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use super::peer::{self, PeerContext};
pub(crate) use super::peer::{PeerError, PeerOutcome, PeerTimeouts};
use super::scheduler::Scheduler;
use super::sources::{Candidate, Origin};
use crate::share::PartMap;
use crate::storage::{ChunkManager, Store};

// one peer session of a fresh download, for the tests of the uploading side
pub(crate) async fn fetch(
    addr: SocketAddrV4,
    client_hash: [u8; 16],
    path: PathBuf,
    size: u64,
    file_hash: [u8; 16],
    timeouts: PeerTimeouts,
) -> (Result<PeerOutcome, PeerError>, Arc<Store>) {
    let mut chunks = ChunkManager::new(path.clone(), size, file_hash, PartMap::new(size));
    chunks.init_file().unwrap();
    let cancel = CancellationToken::new();
    let store = Arc::new(Store::new(
        chunks,
        path.with_extension("met"),
        Arc::new(AtomicU64::new(0)),
        cancel.clone(),
    ));
    let context = PeerContext {
        file_hash,
        client_hash,
        client_port: 0,
        store: store.clone(),
        scheduler: Scheduler::new(cancel.clone(), false),
        proxy: risuko_http::ProxyConnector::direct(),
        throttle: Throttle::unlimited(),
        cancel,
        timeouts,
    };
    let permit = Arc::new(Semaphore::new(1)).try_acquire_owned().unwrap();
    let candidate = Candidate::new(addr, Origin::Link);
    (peer::run(Arc::new(context), candidate, permit).await, store)
}
