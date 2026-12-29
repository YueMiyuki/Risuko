mod fetch;
mod layers;
mod share;
mod sources;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::mpsc;
use tokio::task::JoinSet;

use self::share::MetadataShare;
pub use self::sources::is_dialable_peer_addr;
use self::sources::{find_peers, metadata_announce_request, send_stopped, Search};
use crate::core::{Id20, Id32, Magnet, TorrentInfoHashes};

const META_PIECE_SIZE: usize = 16 * 1024;
const MAX_METADATA_SIZE: usize = 32 * 1024 * 1024;
const MAX_INFLIGHT_METADATA: usize = 2 * MAX_METADATA_SIZE;
const MAX_PIECE_LAYER_HASHES: u64 = 1 << 21;
const MAX_INFLIGHT_PIECE_LAYERS: usize = MAX_PIECE_LAYER_HASHES as usize * 32;
const PEER_TOTAL_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CONCURRENT_PEERS: usize = 128;
const MAX_DISCOVERED_PEERS: usize = 4096;
const BUDGET_POLL: Duration = Duration::from_millis(250);
pub const ERR_PIECE_LAYERS_UNAVAILABLE: &str = "piece layers unavailable";

pub struct Resolved {
    pub info_hash: Id20,
    pub info_hash_v2: Option<Id32>,
    pub info_bytes: Vec<u8>,
    pub trackers: Vec<String>,
    pub web_seeds: Vec<String>,
    pub piece_layers: BTreeMap<Id32, Vec<u8>>,
    pub peers: Vec<SocketAddr>,
    pub tracker_peers: Vec<SocketAddr>,
}

const DEFAULT_LISTEN_PORT: u16 = 6881;

pub struct Lookup<'a> {
    pub magnet: &'a str,
    pub extra_trackers: &'a [String],
    pub extra_peers: &'a [SocketAddr],
    pub listen_port: u16,
    pub budget: Duration,
    pub encryption: crate::peer::EncryptionPolicy,
    pub utp: Option<Arc<crate::utp::UtpSocket>>,
    pub proxy: Option<risuko_http::ProxyConnector>,
    pub conn_budget: Option<Arc<crate::conn_budget::ConnBudget>>,
}

impl<'a> Lookup<'a> {
    pub fn new(
        magnet: &'a str,
        budget: Duration,
        encryption: crate::peer::EncryptionPolicy,
    ) -> Self {
        Self {
            magnet,
            extra_trackers: &[],
            extra_peers: &[],
            listen_port: DEFAULT_LISTEN_PORT,
            budget,
            encryption,
            utp: None,
            proxy: None,
            conn_budget: None,
        }
    }
}

pub async fn resolve(lookup: Lookup<'_>) -> Result<Resolved, String> {
    let Lookup {
        extra_trackers,
        extra_peers,
        listen_port,
        budget,
        encryption,
        utp,
        proxy,
        conn_budget,
        ..
    } = lookup;
    let magnet = Magnet::parse(lookup.magnet).map_err(|e| e.to_string())?;
    let info_hash = magnet.info_hash();
    let want = TorrentInfoHashes {
        v1: magnet.info_hash_v1(),
        v2: magnet.info_hash_v2(),
    };

    let own_trackers = crate::torrent::split_tracker_lists(magnet.trackers.iter());
    let trackers =
        crate::torrent::split_tracker_lists(magnet.trackers.iter().chain(extra_trackers.iter()));

    let our_peer_id = crate::core::peer_id::session_peer_id_or_new(listen_port);
    let request = metadata_announce_request(info_hash, our_peer_id, listen_port);

    let deadline = Instant::now() + budget;
    let started = Instant::now();

    let mut sources = find_peers(Search {
        magnet: &magnet,
        trackers: &trackers,
        own_trackers: &own_trackers,
        extra_peers,
        request: &request,
        budget,
        proxy: proxy.as_ref(),
    })
    .await;

    let ctx = Arc::new(FetchCtx {
        info_hash,
        want,
        our_peer_id,
        encryption,
        utp,
        proxy: proxy.clone(),
        conn_budget,
        share: MetadataShare::default(),
    });
    let mut discovered = HashSet::new();
    let mut layers_failed = false;
    let overall = deadline.saturating_duration_since(Instant::now());
    // timeout polls the race first, so a finished fetch wins over the deadline
    let winner = tokio::time::timeout(
        overall,
        race(ctx, &mut sources.peers, &mut discovered, &mut layers_failed),
    )
    .await
    .ok()
    .flatten();

    sources.tasks.shutdown().await;
    let tracker_ids = std::mem::take(&mut *sources.tracker_ids.lock());
    send_stopped(&trackers, &request, tracker_ids, proxy);
    while let Ok(addr) = sources.peers.try_recv() {
        if is_dialable_peer_addr(addr) && discovered.len() < MAX_DISCOVERED_PEERS {
            discovered.insert(addr);
        }
    }
    let mut peers: Vec<SocketAddr> = discovered.into_iter().collect();

    let Some(winner) = winner else {
        return Err(if layers_failed {
            format!(
                "{ERR_PIECE_LAYERS_UNAVAILABLE}: no peer served the BEP 52 piece-layer hashes for this magnet"
            )
        } else {
            "failed to fetch metadata from any peer".into()
        });
    };
    if let Some(pos) = peers.iter().position(|a| *a == winner.addr) {
        peers.swap(0, pos);
    } else if is_dialable_peer_addr(winner.addr) {
        peers.insert(0, winner.addr);
    }
    tracing::info!(
        "Resolved magnet in {:?} ({} peers discovered, winner={})",
        started.elapsed(),
        peers.len(),
        winner.addr
    );
    let web_seeds = if info_is_private(&winner.info_bytes) {
        Vec::new()
    } else {
        magnet.web_seeds.clone()
    };
    let tracker_peers = sources.tracker_peers.lock().iter().copied().collect();
    Ok(Resolved {
        info_hash,
        info_hash_v2: want.v2,
        info_bytes: winner.info_bytes,
        trackers: own_trackers,
        web_seeds,
        piece_layers: winner.piece_layers,
        peers,
        tracker_peers,
    })
}

struct FetchCtx {
    info_hash: Id20,
    want: TorrentInfoHashes,
    our_peer_id: Id20,
    encryption: crate::peer::EncryptionPolicy,
    utp: Option<Arc<crate::utp::UtpSocket>>,
    proxy: Option<risuko_http::ProxyConnector>,
    conn_budget: Option<Arc<crate::conn_budget::ConnBudget>>,
    share: MetadataShare,
}

struct Winner {
    info_bytes: Vec<u8>,
    piece_layers: BTreeMap<Id32, Vec<u8>>,
    addr: SocketAddr,
}

enum Fetched {
    Usable(Winner),
    LayersMissing,
    Nothing,
}

async fn fetch_one(addr: SocketAddr, ctx: Arc<FetchCtx>) -> Fetched {
    let _slot = match &ctx.conn_budget {
        Some(budget) => match budget.acquire_waiting(BUDGET_POLL, || false).await {
            Some(slot) => Some(slot),
            None => return Fetched::Nothing,
        },
        None => None,
    };
    let fetched = tokio::time::timeout(PEER_TOTAL_TIMEOUT, fetch::try_fetch_from_peer(addr, &ctx));
    let Some((info_bytes, mut piece_layers, is_complete)) = fetched.await.ok().flatten() else {
        return Fetched::Nothing;
    };
    if !is_complete {
        if !can_use_v1_metadata_without_piece_layers(ctx.want.v1, &info_bytes) {
            tracing::debug!("peer {addr}: piece layers incomplete; will try other peers");
            return Fetched::LayersMissing;
        }
        piece_layers.clear();
    }
    Fetched::Usable(Winner {
        info_bytes,
        piece_layers,
        addr,
    })
}

async fn race(
    ctx: Arc<FetchCtx>,
    peers: &mut mpsc::UnboundedReceiver<SocketAddr>,
    discovered: &mut HashSet<SocketAddr>,
    layers_failed: &mut bool,
) -> Option<Winner> {
    let mut fetches = JoinSet::new();
    let mut has_more_peers = true;
    while has_more_peers || !fetches.is_empty() {
        tokio::select! {
            found = peers.recv(), if has_more_peers && fetches.len() < MAX_CONCURRENT_PEERS => {
                match found {
                    Some(addr) => {
                        if is_dialable_peer_addr(addr)
                            && discovered.len() < MAX_DISCOVERED_PEERS
                            && discovered.insert(addr)
                        {
                            fetches.spawn(fetch_one(addr, ctx.clone()));
                        }
                    }
                    None => has_more_peers = false,
                }
            }
            Some(done) = fetches.join_next(), if !fetches.is_empty() => match done {
                Ok(Fetched::Usable(winner)) => return Some(winner),
                Ok(Fetched::LayersMissing) => *layers_failed = true,
                Ok(Fetched::Nothing) | Err(_) => {}
            },
        }
    }
    None
}

fn can_use_v1_metadata_without_piece_layers(want_v1: Option<Id20>, info_bytes: &[u8]) -> bool {
    if want_v1.is_none() {
        return false;
    }

    let Ok(value) = crate::bencode::decode_all(info_bytes) else {
        return false;
    };
    let Some(dict) = value.as_dict() else {
        return false;
    };

    dict.iter().any(|(key, value)| {
        key == b"pieces"
            && value
                .as_bytes()
                .is_some_and(|pieces| !pieces.is_empty() && pieces.len() % Id20::LEN == 0)
    })
}

fn info_is_private(info_bytes: &[u8]) -> bool {
    crate::bencode::decode_all(info_bytes)
        .is_ok_and(|info| crate::core::metainfo::info_private(&info))
}

pub fn synth_torrent_bytes(
    info_bytes: &[u8],
    trackers: &[String],
    web_seeds: &[String],
    piece_layers: &BTreeMap<Id32, Vec<u8>>,
) -> Vec<u8> {
    let mut out = Vec::with_capacity(info_bytes.len() + 64);
    out.push(b'd');
    if !trackers.is_empty() {
        let primary = trackers[0].as_bytes();
        out.extend_from_slice(b"8:announce");
        out.extend_from_slice(format!("{}:", primary.len()).as_bytes());
        out.extend_from_slice(primary);
        out.extend_from_slice(b"13:announce-listl");
        for t in trackers {
            out.push(b'l');
            let b = t.as_bytes();
            out.extend_from_slice(format!("{}:", b.len()).as_bytes());
            out.extend_from_slice(b);
            out.push(b'e');
        }
        out.push(b'e');
    }
    out.extend_from_slice(b"4:info");
    out.extend_from_slice(info_bytes);
    if !piece_layers.is_empty() {
        out.extend_from_slice(b"12:piece layersd");
        for (root, layer) in piece_layers {
            out.extend_from_slice(b"32:");
            out.extend_from_slice(&root.0);
            out.extend_from_slice(format!("{}:", layer.len()).as_bytes());
            out.extend_from_slice(layer);
        }
        out.push(b'e');
    }
    if !web_seeds.is_empty() {
        out.extend_from_slice(b"8:url-listl");
        for url in web_seeds {
            out.extend_from_slice(format!("{}:", url.len()).as_bytes());
            out.extend_from_slice(url.as_bytes());
        }
        out.push(b'e');
    }
    out.push(b'e');
    out
}
