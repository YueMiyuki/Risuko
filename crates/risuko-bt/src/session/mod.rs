mod discovery;
mod listen;
mod private;
mod registry;
mod removal;
#[cfg(test)]
mod tests;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::AtomicBool;
use std::sync::Arc;

use bytes::Bytes;
use risuko_util::sync::{Mutex, RwLock as ParkingRwLock};
use tokio::net::TcpListener;
use tokio::sync::{Mutex as TokioMutex, RwLock};
use tokio::task::JoinSet;

use self::registry::SessionInner;
use crate::blocklist::{BlockList, BlocklistApplyResult};
use crate::core::{generate_peer_id, Id20};
use crate::torrent::{ManagedTorrent, TorrentCommand};

pub use discovery::{PortMapper, UpnpStatus};

#[derive(Clone, Debug, Default)]
pub struct ListenerOptions {
    pub listen_addr: Option<SocketAddr>,
    pub enable_upnp_port_forwarding: bool,
    pub upnp_lease: Option<std::time::Duration>,
    pub listen_ipv6: bool,
}

#[derive(Clone, Debug, Default)]
pub struct SessionOptions {
    pub disable_dht: bool,
    pub dht: crate::dht::DhtOptions,
    pub listen: Option<ListenerOptions>,
    pub max_outstanding_requests_per_peer: Option<usize>,
    pub max_peers_per_torrent: Option<usize>,
    pub max_connections: Option<usize>,
    pub hash_fail_ban_strikes: Option<u8>,
    pub download_limiter: Option<Arc<crate::limiter::RateLimiter>>,
    pub upload_limiter: Option<Arc<crate::limiter::RateLimiter>>,
    pub disable_local_service_discovery: bool,
    pub lazy_discovery: bool,
    pub encryption: crate::peer::EncryptionPolicy,
    pub p2p_proxy: Option<risuko_http::ProxyConnector>,
    pub finished_signal: Option<Arc<tokio::sync::Notify>>,
}

#[derive(Clone, Debug)]
pub struct AddTorrentOptions {
    pub output_folder: Option<String>,
    pub trackers: Option<Vec<String>>,
    pub only_files: Option<Vec<usize>>,
    pub create_subfolder: bool,
    pub initial_peers: Vec<std::net::SocketAddr>,
    pub initial_tracker_peers: Vec<std::net::SocketAddr>,
    pub p2p_proxy: Option<risuko_http::ProxyConnector>,
    pub p2p_proxy_is_task_override: bool,
    pub download_limit: u64,
    pub upload_limit: u64,
    pub known_files: crate::resume::KnownFiles,
    pub allow_existing_files: bool,
    pub initial_owned_files: Vec<usize>,
    pub keep_files: bool,
}

impl Default for AddTorrentOptions {
    fn default() -> Self {
        Self {
            output_folder: None,
            trackers: None,
            only_files: None,
            create_subfolder: true,
            initial_peers: Vec::new(),
            initial_tracker_peers: Vec::new(),
            p2p_proxy: None,
            p2p_proxy_is_task_override: false,
            download_limit: 0,
            upload_limit: 0,
            known_files: crate::resume::KnownFiles::Unchecked,
            allow_existing_files: true,
            initial_owned_files: Vec::new(),
            keep_files: false,
        }
    }
}

pub fn torrent_root(
    info: &crate::core::metainfo::ValidatedTorrentMetaV1Info,
    dir: &std::path::Path,
    create_subfolder: bool,
) -> PathBuf {
    if info.single_file_mode || !create_subfolder {
        dir.to_path_buf()
    } else {
        dir.join(&*crate::core::metainfo::fs_component(&info.name))
    }
}

pub fn split_initial_peer_sources(
    private_torrent: bool,
    peers: Vec<SocketAddr>,
    tracker_peers: Vec<SocketAddr>,
) -> (Vec<SocketAddr>, Vec<SocketAddr>) {
    if private_torrent {
        return (Vec::new(), tracker_peers);
    }
    let tracker_set: std::collections::HashSet<_> = tracker_peers.iter().copied().collect();
    (
        peers
            .into_iter()
            .filter(|peer| !tracker_set.contains(peer))
            .collect(),
        tracker_peers,
    )
}

pub enum AddTorrent {
    TorrentFileBytes(Bytes),
}

pub enum AddTorrentResponse {
    Added(usize, Arc<ManagedTorrent>),
    AlreadyManaged(usize, Arc<ManagedTorrent>),
}

pub struct Session {
    output_dir: PathBuf,
    opts: SessionOptions,
    p2p_proxy: RwLock<Option<risuko_http::ProxyConnector>>,
    peer_id: Id20,
    listen_port: u16,
    tracker_source_addr: Option<SocketAddr>,
    utp: Option<Arc<crate::utp::UtpSocket>>,
    download_limiter: Arc<crate::limiter::RateLimiter>,
    upload_limiter: Arc<crate::limiter::RateLimiter>,
    inner: Mutex<SessionInner>,
    // Accept loops and the LSD router, aborted with the session
    tasks: Mutex<JoinSet<()>>,
    v6_listening: AtomicBool,
    port_forwarding: Mutex<Option<PortMapper>>,
    lsd: Mutex<Option<Arc<crate::lsd::LocalServiceDiscovery>>>,
    dht: Mutex<Option<Arc<crate::dht::Dht>>>,
    discovery_init: TokioMutex<()>,
    discovery_started: AtomicBool,
    blocklist: Arc<ParkingRwLock<BlockList>>,
    blocklist_apply: TokioMutex<()>,
    conn_budget: Arc<crate::conn_budget::ConnBudget>,
}

impl Drop for Session {
    fn drop(&mut self) {
        self.tasks.get_mut().abort_all();
        if let Some(utp) = self.utp.take() {
            utp.shutdown();
        }
        crate::core::peer_id::clear_session_peer_id(self.listen_port, self.peer_id);
    }
}

impl Session {
    pub async fn new_with_opts(
        output_dir: PathBuf,
        opts: SessionOptions,
    ) -> std::io::Result<Arc<Self>> {
        std::fs::create_dir_all(&output_dir)?;
        raise_nofile_limit();
        let nofile_soft = crate::conn_budget::nofile_soft_limit();
        let handle_budget = crate::storage::handle_budget_for(nofile_soft);
        crate::storage::set_handle_budget(handle_budget);
        tracing::debug!(
            "open-file soft limit: {nofile_soft:?}, torrent file handle budget: {handle_budget}"
        );
        let peer_id = generate_peer_id();

        let listen_addr = opts
            .listen
            .as_ref()
            .and_then(|l| l.listen_addr)
            .unwrap_or_else(|| "0.0.0.0:0".parse().unwrap());
        let listener = TcpListener::bind(listen_addr).await?;
        let bound_listen_addr = listener.local_addr()?;
        let local_port = bound_listen_addr.port();
        let tracker_source_addr = direct_tracker_source_addr(listen_addr, bound_listen_addr);
        tracing::info!("session listening on port {local_port}");

        let listen_v6 = opts.listen.as_ref().is_some_and(|l| l.listen_ipv6);
        let utp = listen::bind_utp(local_port, listen_v6, opts.p2p_proxy.clone()).await;

        let download_limiter = opts
            .download_limiter
            .clone()
            .unwrap_or_else(|| Arc::new(crate::limiter::RateLimiter::unlimited()));
        let upload_limiter = opts
            .upload_limiter
            .clone()
            .unwrap_or_else(|| Arc::new(crate::limiter::RateLimiter::unlimited()));

        let conn_budget = crate::conn_budget::ConnBudget::new(crate::conn_budget::session_limit(
            opts.max_connections,
        ));
        tracing::debug!("peer connection budget: {}", conn_budget.limit());
        let blocklist = Arc::new(ParkingRwLock::new(BlockList::default()));
        let initial_p2p_proxy = opts.p2p_proxy.clone();
        crate::core::peer_id::set_session_peer_id(local_port, peer_id);
        let session = Arc::new(Self {
            output_dir,
            opts,
            p2p_proxy: RwLock::new(initial_p2p_proxy),
            peer_id,
            listen_port: local_port,
            tracker_source_addr,
            utp,
            download_limiter,
            upload_limiter,
            inner: Mutex::new(SessionInner {
                next_id: 1,
                ..Default::default()
            }),
            tasks: Mutex::new(JoinSet::new()),
            v6_listening: AtomicBool::new(false),
            port_forwarding: Mutex::new(None),
            lsd: Mutex::new(None),
            dht: Mutex::new(None),
            discovery_init: TokioMutex::new(()),
            discovery_started: AtomicBool::new(false),
            blocklist,
            blocklist_apply: TokioMutex::new(()),
            conn_budget,
        });
        if let Some(utp) = session.utp.as_ref() {
            let weak = Arc::downgrade(&session);
            utp.set_inbound_filter(move |ip| {
                weak.upgrade()
                    .is_some_and(|session| session.admits_inbound(ip))
            });
        }
        session.start_listeners(listener, listen_v6);
        if !session.opts.lazy_discovery {
            session.ensure_discovery().await;
        }

        Ok(session)
    }

    pub fn set_upload_limit(&self, bps: u64) {
        self.upload_limiter.set_limit(bps);
    }

    pub fn set_max_connections(&self, max: Option<usize>) {
        let limit = crate::conn_budget::session_limit(max);
        self.conn_budget.set_limit(limit);
        tracing::debug!("peer connection budget: {limit}");
    }

    pub fn max_connections(&self) -> usize {
        self.conn_budget.limit()
    }

    pub fn listen_port(&self) -> u16 {
        self.listen_port
    }

    pub fn encryption_policy(&self) -> crate::peer::EncryptionPolicy {
        self.opts.encryption
    }

    pub fn utp_socket(&self) -> Option<Arc<crate::utp::UtpSocket>> {
        self.utp.clone()
    }

    pub fn conn_budget(&self) -> Arc<crate::conn_budget::ConnBudget> {
        self.conn_budget.clone()
    }

    pub async fn set_peer_blocklist(&self, entries: Vec<String>) -> BlocklistApplyResult {
        let _apply_guard = self.blocklist_apply.lock().await;
        let rules = crate::blocklist::PreparedRules::parse(&entries);
        let mut meta = self.blocklist.write().replace_prepared(rules);
        let handles: Vec<Arc<ManagedTorrent>> =
            self.with_torrents(|iter| iter.map(|(_, handle)| handle.clone()).collect());
        for handle in handles {
            let (ack_tx, ack_rx) = tokio::sync::oneshot::channel();
            if handle
                .cmd_tx()
                .send(TorrentCommand::ApplyBlocklist { ack: ack_tx })
                .await
                .is_err()
            {
                continue;
            }
            if let Ok((disconnected, removed)) = ack_rx.await {
                meta.disconnected_peers = meta.disconnected_peers.saturating_add(disconnected);
                meta.removed_peers = meta.removed_peers.saturating_add(removed);
            }
        }
        meta
    }
}

fn direct_tracker_source_addr(configured: SocketAddr, bound: SocketAddr) -> Option<SocketAddr> {
    let ip = if configured.ip().is_unspecified() {
        return None;
    } else {
        bound.ip()
    };
    Some(SocketAddr::new(ip, 0))
}

fn raise_nofile_limit() {
    #[cfg(unix)]
    {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            const WANT: libc::rlim_t = 8192;
            let mut lim = libc::rlimit {
                rlim_cur: 0,
                rlim_max: 0,
            };
            // SAFETY: `lim` is a valid out pointer for the duration of the call
            if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut lim) } != 0 {
                return;
            }
            let target = lim.rlim_max.min(WANT);
            if target <= lim.rlim_cur {
                return;
            }
            lim.rlim_cur = target;
            // SAFETY: `lim` is a valid in pointer for the duration of the call
            if unsafe { libc::setrlimit(libc::RLIMIT_NOFILE, &lim) } != 0 {
                tracing::debug!("could not raise RLIMIT_NOFILE to {target}");
            }
        });
    }
}
