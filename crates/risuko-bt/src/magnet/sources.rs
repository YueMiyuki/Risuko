use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use rand::RngExt;
use risuko_util::sync::Mutex;
use tokio::sync::mpsc;
use tokio::task::JoinSet;

use crate::core::{Id20, Magnet};
use crate::dht::Dht;
use crate::tracker::{AnnounceEvent, AnnounceRequest};

const TRACKER_TIMEOUT: Duration = Duration::from_secs(10);

pub(super) struct Sources {
    pub(super) peers: mpsc::UnboundedReceiver<SocketAddr>,
    // Aborted with this value, so a dropped resolve leaves nothing running
    pub(super) tasks: JoinSet<()>,
    pub(super) tracker_peers: Arc<Mutex<HashSet<SocketAddr>>>,
    pub(super) tracker_ids: Arc<Mutex<HashMap<String, Vec<u8>>>>,
}

pub(super) struct Search<'a> {
    pub(super) magnet: &'a Magnet,
    pub(super) trackers: &'a [String],
    pub(super) own_trackers: &'a [String],
    pub(super) extra_peers: &'a [SocketAddr],
    pub(super) request: &'a AnnounceRequest,
    pub(super) budget: Duration,
    pub(super) proxy: Option<&'a risuko_http::ProxyConnector>,
    pub(super) tracker_source: Option<SocketAddr>,
}

pub(super) async fn find_peers(search: Search<'_>) -> Sources {
    let (peer_tx, peers) = mpsc::unbounded_channel::<SocketAddr>();
    let mut tasks: JoinSet<()> = JoinSet::new();
    let tracker_peers: Arc<Mutex<HashSet<SocketAddr>>> = Arc::default();
    let tracker_ids: Arc<Mutex<HashMap<String, Vec<u8>>>> = Arc::default();

    for url in search.trackers {
        let url = url.clone();
        let req = search.request.clone();
        let tx = peer_tx.clone();
        let tracker_peers = search
            .own_trackers
            .contains(&url)
            .then(|| tracker_peers.clone());
        let tracker_ids = tracker_ids.clone();
        let per_tracker = search.budget.min(TRACKER_TIMEOUT);
        let proxy = search.proxy.cloned();
        let tracker_source = search.tracker_source;
        tasks.spawn(async move {
            match crate::tracker::announce_with_proxy_and_source(
                &url,
                &req,
                per_tracker,
                proxy.as_ref(),
                tracker_source,
            )
            .await
            {
                Ok(r) => {
                    tracing::debug!(
                        "tracker {} returned {} peers",
                        crate::tracker::redacted_tracker_url(&url),
                        r.peers.len()
                    );
                    if let Some(id) = r.tracker_id {
                        tracker_ids.lock().insert(url.clone(), id);
                    }
                    for p in r.peers {
                        if !crate::tracker::tracker_may_supply(&url, p) {
                            continue;
                        }
                        if let Some(tracker_peers) = &tracker_peers {
                            if is_dialable_peer_addr(p) {
                                tracker_peers.lock().insert(p);
                            }
                        }
                        let _ = tx.send(p);
                    }
                }
                Err(e) => tracing::debug!(
                    "tracker {} failed: {e}",
                    crate::tracker::redacted_tracker_url(&url)
                ),
            }
        });
    }

    match Dht::current_shared().await {
        Some(dht) => {
            let tx = peer_tx.clone();
            let dht_budget = search.budget.min(Duration::from_secs(60));
            let mut dht_rx = dht.get_peers_stream(search.magnet.info_hash(), dht_budget, None);
            tasks.spawn(async move {
                while let Some(p) = dht_rx.recv().await {
                    if tx.send(p).is_err() {
                        break;
                    }
                }
            });
        }
        None => tracing::debug!("dht unavailable for magnet resolution"),
    }
    for p in search.extra_peers {
        let _ = peer_tx.send(*p);
    }
    if !search.magnet.peers.is_empty() {
        let mut magnet_peers = search.magnet.clone();
        if search.proxy.is_some_and(|p| p.has_proxy()) {
            magnet_peers
                .peers
                .retain(|peer| matches!(peer, crate::core::magnet::MagnetPeer::Addr(_)));
        }
        tasks.spawn(async move {
            use futures_util::StreamExt;
            let mut addrs = std::pin::pin!(magnet_peers.resolve_peers());
            while let Some(addr) = addrs.next().await {
                if addr.ip().to_canonical().is_loopback() {
                    continue;
                }
                if peer_tx.send(addr).is_err() {
                    break;
                }
            }
        });
    }

    Sources {
        peers,
        tasks,
        tracker_peers,
        tracker_ids,
    }
}

pub(super) fn send_stopped(
    trackers: &[String],
    started: &AnnounceRequest,
    tracker_ids: HashMap<String, Vec<u8>>,
    proxy: Option<risuko_http::ProxyConnector>,
    tracker_source: Option<SocketAddr>,
) {
    if trackers.is_empty() {
        return;
    }
    let mut stopped = started.clone();
    stopped.event = AnnounceEvent::Stopped;
    stopped.num_want = 0;
    let trackers = trackers.to_vec();
    tokio::spawn(async move {
        let mut set: JoinSet<()> = JoinSet::new();
        for url in trackers {
            let mut stopped = stopped.clone();
            stopped.tracker_id = tracker_ids.get(&url).cloned();
            let proxy = proxy.clone();
            set.spawn(async move {
                if let Err(e) = crate::tracker::announce_with_proxy_and_source(
                    &url,
                    &stopped,
                    crate::tracker::STOPPED_ANNOUNCE_TIMEOUT,
                    proxy.as_ref(),
                    tracker_source,
                )
                .await
                {
                    tracing::debug!(
                        "tracker {} stopped announce failed: {e}",
                        crate::tracker::redacted_tracker_url(&url)
                    );
                }
            });
        }
        while set.join_next().await.is_some() {}
    });
}

pub(super) fn metadata_announce_request(
    info_hash: Id20,
    peer_id: Id20,
    listen_port: u16,
) -> AnnounceRequest {
    AnnounceRequest {
        info_hash,
        peer_id,
        key: rand::rng().random(),
        port: listen_port,
        uploaded: 0,
        downloaded: 0,
        left: u64::MAX / 2,
        event: AnnounceEvent::Started,
        num_want: 200,
        obfuscate: false,
        tracker_id: None,
    }
}

pub fn is_dialable_peer_addr(addr: SocketAddr) -> bool {
    if addr.port() == 0 {
        return false;
    }
    match addr.ip().to_canonical() {
        std::net::IpAddr::V4(ip) => {
            if ip.is_unspecified() || ip.is_broadcast() || ip.is_multicast() || ip.is_link_local() {
                return false;
            }
            // Cloudflare anycast peers always time out and burn dial slots
            !is_cloudflare_v4(ip)
        }
        std::net::IpAddr::V6(ip) => {
            !(ip.is_unspecified() || ip.is_multicast() || ip.is_unicast_link_local())
        }
    }
}

const CLOUDFLARE_V4: [([u8; 4], u32); 15] = [
    ([173, 245, 48, 0], 20),
    ([103, 21, 244, 0], 22),
    ([103, 22, 200, 0], 22),
    ([103, 31, 4, 0], 22),
    ([141, 101, 64, 0], 18),
    ([108, 162, 192, 0], 18),
    ([190, 93, 240, 0], 20),
    ([188, 114, 96, 0], 20),
    ([197, 234, 240, 0], 22),
    ([198, 41, 128, 0], 17),
    ([162, 158, 0, 0], 15),
    ([104, 16, 0, 0], 13),
    ([104, 24, 0, 0], 14),
    ([172, 64, 0, 0], 13),
    ([131, 0, 72, 0], 22),
];

fn is_cloudflare_v4(ip: std::net::Ipv4Addr) -> bool {
    let ip = u32::from(ip);
    CLOUDFLARE_V4
        .iter()
        .any(|&(net, len)| ip >> (32 - len) == u32::from_be_bytes(net) >> (32 - len))
}
