use super::*;
use std::sync::LazyLock;
use std::sync::Mutex as StdMutex;

pub struct PeerLane {
    pub tx: mpsc::Sender<PeerCommand>,
    pub piece_tx: Option<mpsc::Sender<Message>>,
    pub addr: SocketAddr,
    pub io_abort: Option<AbortHandle>,
    pub route: Route,
}

struct RegistryEntry {
    scope: Arc<()>,
    lane: PeerLane,
}

type RegistryKey = (usize, usize, u32);
type PeerCmdRegistry = StdMutex<HashMap<RegistryKey, RegistryEntry>>;
static REG: LazyLock<PeerCmdRegistry> = LazyLock::new(|| StdMutex::new(HashMap::new()));

fn key(scope: &Arc<()>, torrent_id: usize, pid: u32) -> RegistryKey {
    (Arc::as_ptr(scope) as usize, torrent_id, pid)
}

#[cfg(test)]
pub fn put(
    torrent_id: usize,
    pid: u32,
    scope: &Arc<()>,
    tx: mpsc::Sender<PeerCommand>,
    addr: SocketAddr,
    io_abort: Option<AbortHandle>,
) {
    put_with_lane(
        torrent_id,
        pid,
        scope,
        PeerLane {
            tx,
            piece_tx: None,
            addr,
            io_abort,
            route: Route::Direct,
        },
    );
}

pub fn put_with_lane(torrent_id: usize, pid: u32, scope: &Arc<()>, lane: PeerLane) {
    REG.lock().unwrap().insert(
        key(scope, torrent_id, pid),
        RegistryEntry {
            scope: scope.clone(),
            lane,
        },
    );
}

pub fn take(
    torrent_id: usize,
    pid: u32,
    scope: &Arc<()>,
) -> Option<(mpsc::Sender<PeerCommand>, SocketAddr, Option<AbortHandle>)> {
    take_with_lane(torrent_id, pid, scope).map(|lane| (lane.tx, lane.addr, lane.io_abort))
}

pub fn take_with_lane(torrent_id: usize, pid: u32, scope: &Arc<()>) -> Option<PeerLane> {
    REG.lock()
        .unwrap()
        .remove(&key(scope, torrent_id, pid))
        .map(|entry| entry.lane)
}

pub fn remove(torrent_id: usize, pid: u32, scope: &Arc<()>) {
    REG.lock().unwrap().remove(&key(scope, torrent_id, pid));
}

pub fn drain_scope(
    torrent_id: usize,
    scope: &Arc<()>,
) -> Vec<(
    u32,
    mpsc::Sender<PeerCommand>,
    SocketAddr,
    Option<AbortHandle>,
)> {
    let mut reg = REG.lock().unwrap();
    let scope_key = Arc::as_ptr(scope) as usize;
    let keys = reg
        .iter()
        .filter(|(&(entry_scope, entry_torrent_id, _), entry)| {
            entry_scope == scope_key
                && entry_torrent_id == torrent_id
                && Arc::ptr_eq(&entry.scope, scope)
        })
        .map(|(key, _)| *key)
        .collect::<Vec<_>>();
    keys.into_iter()
        .filter_map(|key| {
            reg.remove(&key)
                .map(|entry| (key.2, entry.lane.tx, entry.lane.addr, entry.lane.io_abort))
        })
        .collect()
}
