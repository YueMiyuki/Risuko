use base64::{engine::general_purpose::STANDARD, Engine as _};
use futures_util::FutureExt;
use risuko_bt as bt;
use serde_json::{Map, Value};
use std::collections::HashMap;
use std::future::Future;
use std::net::{Ipv4Addr, SocketAddr};
use std::panic::AssertUnwindSafe;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::{watch, Mutex};
use tokio_util::sync::CancellationToken;

use super::options::TASK_P2P_PROXY_OVERRIDE_KEY;
use super::torrent_paths::NewTorrentPaths;

pub const DHT_ROUTING_STATE_FILENAME: &str = "dht-routing.state";

#[derive(Clone, Debug, Default)]
pub struct BtTuning {
    pub max_outstanding_per_peer: Option<usize>,
    pub max_peers_per_torrent: Option<usize>,
    pub hash_fail_ban_strikes: Option<u8>,
    pub max_connections: Option<usize>,
    pub download_limiter: Option<Arc<bt::limiter::RateLimiter>>,
    pub upload_limiter: Option<Arc<bt::limiter::RateLimiter>>,
    pub enable_upnp: Option<bool>,
    pub upnp_lease: Option<Duration>,
    pub encryption_policy: Option<String>,
    pub listen_ipv6: Option<bool>,
    pub enable_lsd: Option<bool>,
    pub listen_ports: Vec<u16>,
    pub dht_port: Option<u16>,
    pub dht_routing_state_path: Option<PathBuf>,
    pub p2p_proxy: Option<risuko_http::ProxyConnector>,
    pub finished_signal: Option<Arc<tokio::sync::Notify>>,
}

impl BtTuning {
    pub fn from_options(
        options: &super::options::EngineOptions,
        download_limiter: Arc<bt::limiter::RateLimiter>,
        upload_limiter: Arc<bt::limiter::RateLimiter>,
        p2p_proxy: Option<risuko_http::ProxyConnector>,
    ) -> Self {
        Self {
            max_outstanding_per_peer: options.bt_max_outstanding_per_peer(),
            max_peers_per_torrent: options.bt_max_peers_per_torrent(),
            hash_fail_ban_strikes: options.bt_hash_fail_ban_strikes(),
            max_connections: Some(options.bt_max_connections()),
            download_limiter: Some(download_limiter),
            upload_limiter: Some(upload_limiter),
            enable_upnp: Some(options.bt_enable_upnp()),
            upnp_lease: options.bt_upnp_lease(),
            encryption_policy: Some(options.bt_encryption_policy().to_string()),
            listen_ipv6: Some(options.bt_listen_v6()),
            enable_lsd: Some(options.bt_enable_lsd()),
            listen_ports: options.bt_listen_ports(),
            dht_port: options.dht_listen_port(),
            dht_routing_state_path: None,
            p2p_proxy,
            finished_signal: None,
        }
    }

    pub fn with_config_dir(mut self, config_dir: &Path) -> Self {
        self.dht_routing_state_path = Some(config_dir.join(DHT_ROUTING_STATE_FILENAME));
        self
    }

    pub fn dht_options(&self) -> bt::dht::DhtOptions {
        bt::dht::DhtOptions {
            port: self.dht_port,
            routing_state_path: self.dht_routing_state_path.clone(),
        }
    }

    pub fn session_options(&self, listen_port: u16) -> bt::SessionOptions {
        bt::SessionOptions {
            listen: Some(bt::ListenerOptions {
                listen_addr: Some((Ipv4Addr::UNSPECIFIED, listen_port).into()),
                enable_upnp_port_forwarding: self.enable_upnp.unwrap_or(true),
                upnp_lease: self.upnp_lease,
                listen_ipv6: self.listen_ipv6.unwrap_or(false),
            }),
            max_outstanding_requests_per_peer: self.max_outstanding_per_peer,
            max_peers_per_torrent: self.max_peers_per_torrent,
            max_connections: self.max_connections,
            hash_fail_ban_strikes: self.hash_fail_ban_strikes,
            download_limiter: self.download_limiter.clone(),
            upload_limiter: self.upload_limiter.clone(),
            disable_local_service_discovery: !self.enable_lsd.unwrap_or(true),
            lazy_discovery: true,
            encryption: encryption_policy_from_str(self.encryption_policy.as_deref()),
            p2p_proxy: self.p2p_proxy.clone(),
            dht: self.dht_options(),
            finished_signal: self.finished_signal.clone(),
            ..Default::default()
        }
    }
}

pub fn task_limit(options: &Map<String, Value>, key: &str) -> u64 {
    options
        .get(key)
        .map(super::speed_limiter::parse_speed_limit)
        .unwrap_or(0)
}

pub struct BtHealthSnapshot {
    pub listen_port: u16,
    pub lsd_active: bool,
    pub upnp_enabled: bool,
    pub upnp_mappings: usize,
    pub upnp_attempts: usize,
    pub natpmp_mappings: usize,
    pub natpmp_attempts: usize,
    pub torrents: usize,
    pub dht_active: bool,
    pub dht_port: Option<u16>,
    pub dht_nodes: usize,
    pub dht_node_id_compliant: Option<bool>,
}

#[derive(Debug)]
struct ResolvedMagnetMeta {
    bytes: Arc<[u8]>,
    peers: Arc<[SocketAddr]>,
    tracker_peers: Arc<[SocketAddr]>,
}

struct CachedMagnetMeta {
    meta: Arc<ResolvedMagnetMeta>,
    expires_at: Instant,
}

type SharedMagnetResult = Result<Arc<ResolvedMagnetMeta>, Arc<str>>;

const MAGNET_ROUTE_CHANGED: &str = "P2P proxy profile changed; magnet resolution cancelled";

struct InFlightMagnet {
    generation: u64,
    sender: watch::Sender<Option<SharedMagnetResult>>,
}

struct MagnetMetaCacheState {
    completed: HashMap<[u8; 20], CachedMagnetMeta>,
    in_flight: HashMap<[u8; 20], InFlightMagnet>,
    generation: u64,
    cancellation: CancellationToken,
}

impl Default for MagnetMetaCacheState {
    fn default() -> Self {
        Self {
            completed: HashMap::new(),
            in_flight: HashMap::new(),
            generation: 0,
            cancellation: CancellationToken::new(),
        }
    }
}

#[derive(Clone, Default)]
struct MagnetMetaCache {
    state: Arc<Mutex<MagnetMetaCacheState>>,
}

// The dialog that shows the files of a magnet closes right before its download starts
const UNWATCHED_LOOKUP_LIMIT: Duration = Duration::from_secs(10);
const MAGNET_META_CACHE_TTL: Duration = Duration::from_secs(15 * 60);
const MAGNET_META_CACHE_MAX: usize = 16;

impl MagnetMetaCache {
    async fn get_or_resolve<F, Fut>(
        &self,
        key: [u8; 20],
        resolver: F,
    ) -> Result<Arc<ResolvedMagnetMeta>, String>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: Future<Output = Result<ResolvedMagnetMeta, String>> + Send + 'static,
    {
        let receiver = {
            let mut state = self.state.lock().await;
            let now = Instant::now();
            state.completed.retain(|_, entry| entry.expires_at > now);

            if let Some(entry) = state.completed.get(&key) {
                tracing::info!(
                    "Magnet metadata cache hit ({} peers)",
                    entry.meta.peers.len()
                );
                return Ok(entry.meta.clone());
            }

            if let Some(in_flight) = state.in_flight.get(&key) {
                tracing::info!("Joining in-flight magnet metadata resolution");
                in_flight.sender.subscribe()
            } else {
                let (sender, receiver) = watch::channel(None);
                let generation = state.generation;
                let cancellation = state.cancellation.clone();
                state.in_flight.insert(
                    key,
                    InFlightMagnet {
                        generation,
                        sender: sender.clone(),
                    },
                );

                let cache = self.clone();
                tokio::spawn(async move {
                    let result = tokio::select! {
                        result = AssertUnwindSafe(async move { resolver().await }).catch_unwind() => {
                            match result {
                                Ok(result) => result.map(Arc::new).map_err(Arc::<str>::from),
                                Err(_) => {
                                    tracing::warn!("Magnet metadata resolver panicked");
                                    Err(Arc::<str>::from("Magnet metadata resolver panicked"))
                                }
                            }
                        }
                        _ = cancellation.cancelled() => {
                            Err(Arc::<str>::from(MAGNET_ROUTE_CHANGED))
                        }
                        () = cache.given_up(key, generation, &sender) => return,
                    };

                    let result = {
                        let mut state = cache.state.lock().await;
                        let current_generation = state.generation == generation;
                        if !current_generation {
                            Err(Arc::<str>::from(MAGNET_ROUTE_CHANGED))
                        } else {
                            if let Ok(meta) = &result {
                                state.completed.insert(
                                    key,
                                    CachedMagnetMeta {
                                        meta: meta.clone(),
                                        expires_at: Instant::now() + MAGNET_META_CACHE_TTL,
                                    },
                                );
                                while state.completed.len() > MAGNET_META_CACHE_MAX {
                                    let oldest = state
                                        .completed
                                        .iter()
                                        .min_by_key(|(_, e)| e.expires_at)
                                        .map(|(k, _)| *k);
                                    match oldest {
                                        Some(k) => state.completed.remove(&k),
                                        None => break,
                                    };
                                }
                            }
                            if state
                                .in_flight
                                .get(&key)
                                .is_some_and(|entry| entry.generation == generation)
                            {
                                state.in_flight.remove(&key);
                            }
                            result
                        }
                    };

                    let _ = sender.send(Some(result));
                });

                receiver
            }
        };

        Self::await_result(receiver).await
    }

    async fn given_up(
        &self,
        key: [u8; 20],
        generation: u64,
        lookup: &watch::Sender<Option<SharedMagnetResult>>,
    ) {
        loop {
            lookup.closed().await;
            tokio::time::sleep(UNWATCHED_LOOKUP_LIMIT).await;
            // New callers join under this lock
            let mut state = self.state.lock().await;
            if lookup.receiver_count() > 0 {
                continue;
            }
            let entry = state.in_flight.get(&key);
            if entry.is_some_and(|entry| entry.generation == generation) {
                state.in_flight.remove(&key);
            }
            return;
        }
    }

    async fn route_snapshot(&self) -> (u64, CancellationToken) {
        let state = self.state.lock().await;
        (state.generation, state.cancellation.clone())
    }

    async fn route_snapshot_for(
        &self,
        expected_generation: u64,
    ) -> Result<CancellationToken, String> {
        let state = self.state.lock().await;
        if state.generation != expected_generation {
            return Err(MAGNET_ROUTE_CHANGED.to_string());
        }
        Ok(state.cancellation.clone())
    }

    async fn invalidate(&self) {
        let senders = {
            let mut state = self.state.lock().await;
            state.generation = state.generation.wrapping_add(1);
            state.completed.clear();
            state.cancellation.cancel();
            state.cancellation = CancellationToken::new();
            state
                .in_flight
                .drain()
                .map(|(_, entry)| entry.sender)
                .collect::<Vec<_>>()
        };

        for sender in senders {
            let _ = sender.send(Some(Err(Arc::<str>::from(MAGNET_ROUTE_CHANGED))));
        }
    }

    async fn await_result(
        mut receiver: watch::Receiver<Option<SharedMagnetResult>>,
    ) -> Result<Arc<ResolvedMagnetMeta>, String> {
        loop {
            if let Some(result) = receiver.borrow().clone() {
                return result.map_err(|error| error.to_string());
            }
            receiver
                .changed()
                .await
                .map_err(|_| "Magnet metadata resolver stopped unexpectedly".to_string())?;
        }
    }
}

type FileDetailsEntry = (Arc<bt::TorrentMeta>, Arc<Vec<TorrentFileInfo>>);

#[derive(Default)]
struct KnownPeers {
    initial: Vec<SocketAddr>,
    from_trackers: Vec<SocketAddr>,
}

pub(crate) struct FoundMagnet {
    bytes: Vec<u8>,
    peers: Vec<SocketAddr>,
    tracker_peers: Vec<SocketAddr>,
    was_saved: bool,
    route: CancellationToken,
}

impl FoundMagnet {
    pub(crate) fn bytes(&self) -> &[u8] {
        &self.bytes
    }
}

#[derive(Clone)]
pub struct TorrentEngine {
    session: Option<Arc<bt::Session>>,
    output_dir: PathBuf,
    magnet_cache: MagnetMetaCache,
    p2p_route_lock: Arc<Mutex<()>>,
    file_details_cache: Arc<risuko_util::sync::Mutex<HashMap<usize, FileDetailsEntry>>>,
}

impl TorrentEngine {
    pub async fn new_with_tuning(output_dir: &Path, tuning: BtTuning) -> Result<Self, String> {
        std::fs::create_dir_all(output_dir)
            .map_err(|e| format!("Failed to create torrent output dir: {}", e))?;

        let mut session = None;
        let mut last_error = String::new();
        for port in tuning.listen_ports.iter().copied().chain([0]) {
            match bt::Session::new_with_opts(output_dir.to_path_buf(), tuning.session_options(port))
                .await
            {
                Ok(created) => {
                    if port == 0 && !tuning.listen_ports.is_empty() {
                        tracing::warn!(
                            "no configured BT listen port is available; using a random port"
                        );
                    }
                    session = Some(created);
                    break;
                }
                Err(e) => {
                    if port != 0 {
                        tracing::debug!("BT listen port {port} unavailable ({e})");
                    }
                    last_error = e.to_string();
                }
            }
        }
        let Some(session) = session else {
            return Err(format!("Failed to create torrent session: {last_error}"));
        };

        tracing::info!(
            "Torrent engine initialized, output_dir={}",
            output_dir.display()
        );

        Ok(Self {
            session: Some(session),
            output_dir: output_dir.to_path_buf(),
            magnet_cache: MagnetMetaCache::default(),
            p2p_route_lock: Arc::new(Mutex::new(())),
            file_details_cache: Arc::new(risuko_util::sync::Mutex::new(HashMap::new())),
        })
    }

    fn get_session(&self) -> Result<&Arc<bt::Session>, String> {
        self.session
            .as_ref()
            .ok_or_else(|| "Torrent engine not initialized".to_string())
    }

    pub fn set_max_connections(&self, max: Option<usize>) {
        if let Some(session) = self.session.as_ref() {
            session.set_max_connections(max);
        }
    }

    pub fn max_connections(&self) -> Option<usize> {
        self.session.as_ref().map(|s| s.max_connections())
    }

    pub fn set_torrent_limits(&self, torrent_id: usize, download: u64, upload: u64) {
        let Some(session) = self.session.as_ref() else {
            return;
        };
        if let Some(t) = session.get(bt::TorrentIdOrHash::Id(torrent_id)) {
            t.set_download_limit(download);
            t.set_upload_limit(upload);
        }
    }

    pub fn list_managed_torrents(&self) -> Vec<(usize, String)> {
        let Some(session) = self.session.as_ref() else {
            return Vec::new();
        };
        session.with_torrents(|iter| {
            iter.map(|(id, handle)| (id, handle.info_hash().to_hex()))
                .collect()
        })
    }

    pub fn health_snapshot(&self) -> Option<BtHealthSnapshot> {
        let session = self.session.as_ref()?;
        let upnp = session.upnp_status();
        Some(BtHealthSnapshot {
            listen_port: session.listen_port(),
            lsd_active: session.lsd_active(),
            upnp_enabled: upnp.enabled,
            upnp_mappings: upnp.mapping_count,
            upnp_attempts: upnp.discovery_attempts,
            natpmp_mappings: upnp.natpmp_mapping_count,
            natpmp_attempts: upnp.natpmp_attempts,
            torrents: session.with_torrents(|i| i.count()),
            dht_active: session.dht_active(),
            dht_port: session.dht_local_port(),
            dht_nodes: session.dht_routing_table_len(),
            dht_node_id_compliant: session.dht_node_id_compliant(),
        })
    }

    pub async fn set_peer_blocklist(
        &self,
        entries: Vec<String>,
    ) -> Result<bt::BlocklistApplyResult, String> {
        Ok(self.get_session()?.set_peer_blocklist(entries).await)
    }

    fn parse_select_files(options: &Map<String, Value>) -> Option<Vec<usize>> {
        parse_select_file(options.get("select-file").and_then(|v| v.as_str())?)
    }

    pub async fn set_select_file(
        &self,
        torrent_id: usize,
        raw: Option<&str>,
    ) -> Result<(), String> {
        let session = self.get_session()?;
        let handle = session
            .get(bt::TorrentIdOrHash::Id(torrent_id))
            .ok_or_else(|| format!("torrent {torrent_id} not found"))?;
        let only_files = match raw.and_then(parse_select_file) {
            None => None,
            Some(display) => {
                let indices = handle
                    .with_metadata(|meta| {
                        display_to_torrent_indices(&display, &meta.info.selectable_file_indices())
                    })
                    .map_err(str::to_string)?;
                if indices.is_empty() {
                    tracing::warn!(
                        "select-file matches none of the torrent's files; selecting everything"
                    );
                    None
                } else {
                    Some(indices)
                }
            }
        };
        handle.set_only_files(only_files).await
    }

    pub async fn add_torrent_bytes(
        &self,
        data: &[u8],
        options: &Map<String, Value>,
    ) -> Result<TorrentHandle, String> {
        self.add_verified_torrent_bytes(data, options, bt::KnownFiles::Unchecked, Vec::new(), None)
            .await
    }

    pub(crate) async fn add_verified_torrent_bytes(
        &self,
        data: &[u8],
        options: &Map<String, Value>,
        known_files: bt::KnownFiles,
        initial_owned_files: Vec<usize>,
        paths: Option<&mut NewTorrentPaths>,
    ) -> Result<TorrentHandle, String> {
        let meta = parse_torrent_file(data)?;
        self.add_known_torrent(meta, options, known_files, initial_owned_files, paths)
            .await
    }

    pub(crate) async fn add_known_torrent(
        &self,
        meta: bt::TorrentMeta,
        options: &Map<String, Value>,
        known_files: bt::KnownFiles,
        initial_owned_files: Vec<usize>,
        paths: Option<&mut NewTorrentPaths>,
    ) -> Result<TorrentHandle, String> {
        self.add_torrent_with_peer_sources(
            meta,
            options,
            KnownPeers::default(),
            None,
            known_files,
            initial_owned_files,
            paths,
        )
        .await
    }

    pub(crate) fn loaded_metadata(&self, info_hash: &str) -> Option<Arc<bt::TorrentMeta>> {
        let hash = info_hash.parse().ok()?;
        let handle = self
            .session
            .as_ref()?
            .get(bt::TorrentIdOrHash::Hash(hash))?;
        handle.metadata.load_full()
    }

    pub(crate) async fn check_paths(
        &self,
        meta: &bt::TorrentMeta,
        options: &Map<String, Value>,
        paths: &mut NewTorrentPaths,
    ) -> Result<(), String> {
        let selectable = meta.info.selectable_file_indices();
        let (only_files, _) = initial_file_selection(options, None, Some(&selectable));
        let dir = options
            .get("dir")
            .and_then(Value::as_str)
            .map_or(self.output_dir.as_path(), Path::new);
        let root = bt::torrent_root(&meta.info, dir, in_subfolder(options));
        paths.check(self, meta, &root, only_files.as_deref()).await
    }

    pub(crate) async fn saved_magnet_metadata(
        &self,
        magnet_uri: &str,
        options: &Map<String, Value>,
    ) -> Option<bt::TorrentMeta> {
        let bytes = load_saved_torrent_metadata(magnet_uri, options, &self.output_dir).await?;
        bt::parse_torrent(&bytes).ok()
    }

    async fn add_torrent_with_peer_sources(
        &self,
        meta: bt::TorrentMeta,
        options: &Map<String, Value>,
        peers: KnownPeers,
        magnet_select: Option<&[usize]>,
        known_files: bt::KnownFiles,
        initial_owned_files: Vec<usize>,
        paths: Option<&mut NewTorrentPaths>,
    ) -> Result<TorrentHandle, String> {
        let session = self.get_session()?;

        let dir = options
            .get("dir")
            .and_then(|v| v.as_str())
            .unwrap_or(self.output_dir.to_str().unwrap_or("."));

        let trackers = Self::extra_trackers(options, meta.info.private);
        let task_p2p_proxy = p2p_proxy_from_options(options)?;
        let task_p2p_proxy_is_override = options
            .get(TASK_P2P_PROXY_OVERRIDE_KEY)
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let selectable = meta.info.selectable_file_indices();
        let (only_files, adopted_select_file) =
            initial_file_selection(options, magnet_select, Some(&selectable));
        let create_subfolder = in_subfolder(options);

        let is_on = |key: &str| options.get(key).and_then(super::options::json_bool) == Some(true);
        let keep_files = is_on("risuko-seed-in-place");
        let allow_existing_files = !is_on("risuko-rpc-untrusted") || keep_files;

        let add_opts = bt::AddTorrentOptions {
            output_folder: Some(dir.to_string()),
            trackers: if trackers.is_empty() {
                None
            } else {
                Some(trackers)
            },
            only_files,
            create_subfolder,
            initial_peers: peers.initial,
            initial_tracker_peers: peers.from_trackers,
            p2p_proxy: task_p2p_proxy,
            p2p_proxy_is_task_override: task_p2p_proxy_is_override,
            download_limit: task_limit(options, "max-download-limit"),
            upload_limit: task_limit(options, "max-upload-limit"),
            known_files,
            allow_existing_files,
            keep_files,
            initial_owned_files,
        };

        tracing::info!("Adding torrent {} to dir={dir}", meta.info_hash.to_hex());

        if let Some(paths) = paths {
            let root = bt::torrent_root(&meta.info, Path::new(dir), create_subfolder);
            paths
                .check(self, &meta, &root, add_opts.only_files.as_deref())
                .await?;
        }
        let response = session
            .add_from_meta(meta, add_opts)
            .await
            .map_err(|e| format!("Failed to add torrent: {}", e))?;

        let added = matches!(response, bt::AddTorrentResponse::Added(..));
        let mut handle = extract_handle(response)?;
        if added {
            handle.select_file = adopted_select_file;
        }
        tracing::info!(
            "Torrent added: id={}, info_hash={:?}",
            handle.id,
            handle.info_hash
        );
        Ok(handle)
    }

    pub async fn magnet_route_generation(&self) -> u64 {
        self.magnet_cache.route_snapshot().await.0
    }

    pub(crate) async fn find_magnet(
        &self,
        magnet_uri: &str,
        options: &Map<String, Value>,
        timeout_secs: u64,
        expected_generation: u64,
    ) -> Result<FoundMagnet, String> {
        let route = self
            .magnet_cache
            .route_snapshot_for(expected_generation)
            .await?;
        let saved = load_saved_torrent_metadata(magnet_uri, options, &self.output_dir).await;
        let was_saved = saved.is_some();
        let (bytes, peers, tracker_peers) = match saved {
            Some(bytes) => (bytes, Vec::new(), Vec::new()),
            None => {
                self.resolve_magnet_bytes_with_cancellation(
                    magnet_uri,
                    options,
                    timeout_secs,
                    route.clone(),
                )
                .await?
            }
        };
        Ok(FoundMagnet {
            bytes,
            peers,
            tracker_peers,
            was_saved,
            route,
        })
    }

    pub(crate) async fn add_found_magnet(
        &self,
        magnet_uri: &str,
        options: &Map<String, Value>,
        found: FoundMagnet,
        known_files: bt::KnownFiles,
        initial_owned_files: Vec<usize>,
        paths: Option<&mut NewTorrentPaths>,
    ) -> Result<TorrentHandle, String> {
        let FoundMagnet {
            bytes,
            peers,
            tracker_peers,
            was_saved,
            route,
        } = found;
        if route.is_cancelled() {
            return Err(MAGNET_ROUTE_CHANGED.to_string());
        }

        tracing::info!(
            "Magnet resolved with {} discovered peers; seeding download",
            peers.len()
        );
        let _route_guard = self.p2p_route_lock.lock().await;
        if route.is_cancelled() {
            return Err(MAGNET_ROUTE_CHANGED.to_string());
        }
        let meta = bt::parse_torrent(&bytes)
            .map_err(|e| format!("Failed to parse resolved metadata: {e}"))?;
        let (initial, from_trackers) =
            bt::split_initial_peer_sources(meta.info.private, peers, tracker_peers);
        let magnet_select = bt::Magnet::parse(magnet_uri)
            .ok()
            .and_then(|magnet| magnet.select_only);
        let handle = self
            .add_torrent_with_peer_sources(
                meta,
                options,
                KnownPeers {
                    initial,
                    from_trackers,
                },
                magnet_select.as_deref(),
                known_files,
                initial_owned_files,
                paths,
            )
            .await?;

        if !was_saved {
            // Not waited for, since other torrents cannot be added until this one is
            drop(save_torrent_metadata_if_enabled(
                &bytes,
                options,
                &self.output_dir,
            ));
        }

        Ok(handle)
    }

    pub async fn resolve_magnet_at_generation(
        &self,
        magnet_uri: &str,
        options: &Map<String, Value>,
        timeout_secs: u64,
        expected_generation: u64,
    ) -> Result<TorrentContent, String> {
        let cancellation = self
            .magnet_cache
            .route_snapshot_for(expected_generation)
            .await?;
        self.resolve_magnet_with_cancellation(magnet_uri, options, timeout_secs, cancellation)
            .await
    }

    async fn resolve_magnet_with_cancellation(
        &self,
        magnet_uri: &str,
        options: &Map<String, Value>,
        timeout_secs: u64,
        cancellation: CancellationToken,
    ) -> Result<TorrentContent, String> {
        let session = self.get_session()?;

        if let Ok(magnet) = bt::Magnet::parse(magnet_uri) {
            if let Some(handle) = session.get(bt::TorrentIdOrHash::Hash(magnet.info_hash())) {
                if let Ok(content) = handle.with_metadata(|meta| TorrentContent::of(&meta.info)) {
                    tracing::info!(
                        "Magnet already managed, resolved from session ({} files)",
                        content.files.len()
                    );
                    return Ok(content);
                }
            }
        }

        tracing::info!(
            "Resolving magnet metadata: {}",
            super::util::redact_url(magnet_uri)
        );
        let start = std::time::Instant::now();
        let (torrent_bytes, _, _) = self
            .resolve_magnet_bytes_with_cancellation(
                magnet_uri,
                options,
                timeout_secs,
                cancellation.clone(),
            )
            .await?;
        if cancellation.is_cancelled() {
            return Err(MAGNET_ROUTE_CHANGED.to_string());
        }
        let meta = bt::parse_torrent(&torrent_bytes)
            .map_err(|e| format!("Failed to parse resolved metadata: {}", e))?;
        let content = TorrentContent::of(&meta.info);
        tracing::info!(
            "Magnet metadata resolved in {:?} ({} files)",
            start.elapsed(),
            content.files.len()
        );
        Ok(content)
    }

    async fn resolve_magnet_bytes_with_cancellation(
        &self,
        magnet_uri: &str,
        options: &Map<String, Value>,
        timeout_secs: u64,
        cancellation: CancellationToken,
    ) -> Result<(Vec<u8>, Vec<SocketAddr>, Vec<SocketAddr>), String> {
        let info_hash_key = bt::Magnet::parse(magnet_uri)
            .ok()
            .map(|m| *m.info_hash().as_bytes());
        let trackers = Self::parse_trackers(options);
        let session = self.get_session()?;
        session.ensure_discovery().await;
        let enc = session.encryption_policy();
        let listen_port = session.listen_port();
        let conn_budget = session.conn_budget();
        let task_proxy_override = options
            .get(TASK_P2P_PROXY_OVERRIDE_KEY)
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let p2p_proxy = p2p_proxy_from_options(options)?;
        let utp = if task_proxy_override {
            match bt::utp::UtpSocket::bind_with_proxy(
                SocketAddr::from(([0, 0, 0, 0], 0)),
                p2p_proxy.clone(),
            )
            .await
            {
                Ok(socket) => {
                    socket.refuse_inbound();
                    Some(socket)
                }
                Err(error) => {
                    tracing::warn!("task µTP route unavailable during magnet resolve: {error}");
                    None
                }
            }
        } else {
            session.utp_socket()
        };
        let magnet_uri = magnet_uri.to_string();

        let resolve = move || async move {
            Self::resolve_magnet_uncached(
                magnet_uri,
                trackers,
                listen_port,
                timeout_secs,
                enc,
                utp,
                p2p_proxy,
                conn_budget,
            )
            .await
        };

        let resolved = match info_hash_key {
            Some(key) if !task_proxy_override => {
                self.magnet_cache.get_or_resolve(key, resolve).await?
            }
            _ => {
                tokio::select! {
                    result = resolve() => Arc::new(result?),
                    _ = cancellation.cancelled() => return Err(MAGNET_ROUTE_CHANGED.to_string()),
                }
            }
        };

        if cancellation.is_cancelled() {
            return Err(MAGNET_ROUTE_CHANGED.to_string());
        }

        Ok((
            resolved.bytes.to_vec(),
            resolved.peers.to_vec(),
            resolved.tracker_peers.to_vec(),
        ))
    }

    async fn resolve_magnet_uncached(
        magnet_uri: String,
        trackers: Vec<String>,
        listen_port: u16,
        timeout_secs: u64,
        enc: bt::EncryptionPolicy,
        utp: Option<Arc<bt::utp::UtpSocket>>,
        p2p_proxy: Option<risuko_http::ProxyConnector>,
        conn_budget: Arc<bt::conn_budget::ConnBudget>,
    ) -> Result<ResolvedMagnetMeta, String> {
        let resolved = tokio::time::timeout(
            Duration::from_secs(timeout_secs),
            bt::magnet::resolve_with_conn_budget(
                &magnet_uri,
                &trackers,
                &[],
                listen_port,
                Duration::from_secs(timeout_secs),
                enc,
                utp,
                p2p_proxy,
                Some(conn_budget),
                None,
            ),
        )
        .await
        .map_err(|_| "Timed out resolving magnet metadata".to_string())?
        .map_err(|e| format!("Failed to resolve magnet: {}", e))?;

        Ok(ResolvedMagnetMeta {
            bytes: Arc::from(
                bt::magnet::synth_torrent_bytes(
                    &resolved.info_bytes,
                    &resolved.trackers,
                    &resolved.web_seeds,
                    &resolved.piece_layers,
                )
                .into_boxed_slice(),
            ),
            peers: Arc::from(resolved.peers.into_boxed_slice()),
            tracker_peers: Arc::from(resolved.tracker_peers.into_boxed_slice()),
        })
    }

    fn parse_trackers(options: &Map<String, Value>) -> Vec<String> {
        let raw = options
            .get("bt-tracker")
            .and_then(|v| v.as_str())
            .unwrap_or("");
        bt::torrent::split_tracker_lists([raw])
    }

    fn extra_trackers(options: &Map<String, Value>, private: bool) -> Vec<String> {
        if private {
            Vec::new()
        } else {
            Self::parse_trackers(options)
        }
    }

    fn file_details_for(
        &self,
        torrent_id: usize,
        meta: &Arc<bt::TorrentMeta>,
    ) -> Arc<Vec<TorrentFileInfo>> {
        let mut cache = self.file_details_cache.lock();
        if let Some((cached_meta, details)) = cache.get(&torrent_id) {
            if Arc::ptr_eq(cached_meta, meta) {
                return details.clone();
            }
        }
        let details = Arc::new(extract_file_details(&meta.info));
        cache.insert(torrent_id, (meta.clone(), details.clone()));
        details
    }

    pub fn get_torrent_stats(&self, torrent_id: usize) -> Option<TorrentStats> {
        let session = self.session.as_ref()?;
        let handle = session.get(bt::TorrentIdOrHash::Id(torrent_id))?;
        let stats = handle.stats();
        #[cfg(test)]
        let stats = with_forced_error(stats, &handle.root_dir);

        let (download_speed, upload_speed, num_peers, num_seeders) = match &stats.live {
            Some(live) => {
                let count = live.snapshot.peer_stats.live;
                let dl = (live.download_speed.mbps * 1_048_576.0) as u64;
                let ul = (live.upload_speed.mbps * 1_048_576.0) as u64;
                let seeders = stats.peers.iter().filter(|p| p.seeder).count() as u32;
                (dl, ul, count, seeders)
            }
            None => (0, 0, 0, 0),
        };
        let peers = if stats.live.is_some() {
            stats.peers
        } else {
            Arc::from(Vec::new())
        };

        let name = handle.name();

        let metadata_payload = handle.metadata.load();
        let metadata = metadata_payload.as_ref().map(|meta| {
            let total_pieces = meta.info.piece_count();
            TorrentMetadataInfo {
                piece_length: meta.info.piece_length,
                num_pieces: total_pieces,
                comment: meta.comment.clone(),
                creation_date: meta.creation_date,
                announce_list: build_announce_list(meta),
            }
        });
        let file_details = metadata_payload
            .as_ref()
            .map(|meta| self.file_details_for(torrent_id, meta));
        let single_file_mode = metadata_payload
            .as_ref()
            .map(|meta| meta.info.single_file_mode)
            .unwrap_or(false);

        Some(TorrentStats {
            total_bytes: stats.total_bytes,
            downloaded_bytes: stats.progress_bytes,
            uploaded_bytes: stats.uploaded_bytes,
            download_speed,
            upload_speed,
            num_peers,
            num_seeders,
            swarm_seeders: stats.swarm_seeders,
            swarm_leechers: stats.swarm_leechers,
            is_finished: stats.finished,
            name,
            file_progress: stats.file_progress,
            owned_files: stats.owned_files,
            file_scan: stats.file_scan,
            file_details,
            resolved_root: Some(handle.root_dir.to_string_lossy().into_owned()),
            single_file_mode,
            peers,
            metadata,
            error: stats.error,
            storage_error: stats.storage_error,
            flush_failed: stats.flush_failed,
        })
    }

    pub async fn complete_file_stamps(
        &self,
        torrent_id: usize,
    ) -> Option<Vec<bt::create::FileStamp>> {
        let handle = self
            .session
            .as_ref()?
            .get(bt::TorrentIdOrHash::Id(torrent_id))?;
        handle.complete_file_stamps().await
    }

    pub async fn pieces(&self, torrent_id: usize) -> Option<Vec<u8>> {
        let session = self.session.as_ref()?;
        let handle = session.get(bt::TorrentIdOrHash::Id(torrent_id))?;
        handle.pieces().await
    }

    pub fn peers(&self, torrent_id: usize) -> Option<Arc<[PeerSnapshot]>> {
        let session = self.session.as_ref()?;
        let handle = session.get(bt::TorrentIdOrHash::Id(torrent_id))?;
        Some(handle.stats().peers)
    }

    pub async fn pause(&self, torrent_id: usize) -> Result<(), String> {
        let session = self.get_session()?;
        let handle = session
            .get(bt::TorrentIdOrHash::Id(torrent_id))
            .ok_or("Torrent not found")?;
        session
            .pause(&handle)
            .await
            .map_err(|e| format!("Failed to pause: {}", e))
    }

    pub async fn pause_if_halted(&self, torrent_id: usize) -> Result<(), String> {
        let session = self.get_session()?;
        let handle = session
            .get(bt::TorrentIdOrHash::Id(torrent_id))
            .ok_or("Torrent not found")?;
        session
            .pause_if_halted(&handle)
            .await
            .map_err(|e| format!("Failed to pause: {}", e))
    }

    pub async fn unpause(&self, torrent_id: usize) -> Result<(), String> {
        let session = self.get_session()?;
        let handle = session
            .get(bt::TorrentIdOrHash::Id(torrent_id))
            .ok_or("Torrent not found")?;
        session
            .unpause(&handle)
            .await
            .map_err(|e| format!("Failed to unpause: {}", e))
    }

    pub async fn add_trackers(
        &self,
        torrent_id: usize,
        urls: Vec<String>,
    ) -> Result<usize, String> {
        let session = self.get_session()?;
        let handle = session
            .get(bt::TorrentIdOrHash::Id(torrent_id))
            .ok_or("Torrent not found")?;
        session
            .add_trackers(handle.info_hash(), urls)
            .await
            .map_err(|e| format!("Failed to add trackers: {}", e))
    }

    pub fn private_tracker_tiers(&self, torrent_id: usize) -> Option<Vec<Vec<String>>> {
        let handle = self
            .session
            .as_ref()?
            .get(bt::TorrentIdOrHash::Id(torrent_id))?;
        handle
            .with_metadata(|meta| meta.info.private.then(|| build_announce_list(meta)))
            .ok()
            .flatten()
    }

    pub async fn reconfigure_p2p_proxy(
        &self,
        proxy: Option<risuko_http::ProxyConnector>,
        dht: Option<Arc<bt::dht::Dht>>,
    ) -> Result<(), String> {
        let _route_guard = self.p2p_route_lock.lock().await;
        let session = self.get_session()?;
        session.reconfigure_p2p_proxy(proxy, dht).await
    }

    pub async fn invalidate_magnet_resolutions(&self) {
        let _route_guard = self.p2p_route_lock.lock().await;
        self.magnet_cache.invalidate().await;
    }

    pub async fn remove(&self, torrent_id: usize, with_files: bool) -> Result<(), String> {
        let session = self.get_session()?;
        self.file_details_cache.lock().remove(&torrent_id);
        session
            .delete(bt::TorrentIdOrHash::Id(torrent_id), with_files)
            .await
            .map_err(|e| format!("Failed to remove torrent: {}", e))
    }

    pub async fn shutdown(&mut self, wants_record: impl Fn(usize) -> bool) -> StoppedTorrents {
        let Some(session) = self.session.take() else {
            return StoppedTorrents::default();
        };
        let handles: Vec<(usize, Arc<bt::ManagedTorrent>)> =
            session.with_torrents(|iter| iter.collect());
        let resume = session.shutdown_with_records(wants_record).await;
        drop(session);
        let mut flush_failed = Vec::new();
        let mut owned_files = Vec::new();
        for (id, handle) in handles {
            let stats = handle.stats();
            if stats.flush_failed {
                flush_failed.push(id);
            }
            if !stats.owned_files.is_empty() {
                owned_files.push((id, stats.owned_files));
            }
        }
        StoppedTorrents {
            flush_failed,
            resume,
            owned_files,
        }
    }
}

pub(crate) fn parse_torrent_file(data: &[u8]) -> Result<bt::TorrentMeta, String> {
    bt::parse_torrent(data).map_err(|e| format!("Failed to add torrent: parse torrent: {e}"))
}

pub fn read_torrent(data: &[u8]) -> Result<TorrentContent, String> {
    parse_torrent_file(data).map(|meta| TorrentContent::of(&meta.info))
}

fn extract_handle(response: bt::AddTorrentResponse) -> Result<TorrentHandle, String> {
    let already_managed = matches!(response, bt::AddTorrentResponse::AlreadyManaged(..));
    match response {
        bt::AddTorrentResponse::Added(id, handle)
        | bt::AddTorrentResponse::AlreadyManaged(id, handle) => Ok(TorrentHandle {
            id,
            info_hash: Some(handle.info_hash().to_hex()),
            info_hash_v2: handle.info_hash_v2().map(|h| h.to_hex()),
            meta_version: handle.meta_version().map(|s| s.to_string()),
            select_file: None,
            already_managed,
        }),
    }
}

pub fn adopt_stripped_v2_layout(meta: &bt::TorrentMeta, options: &Map<String, Value>) -> usize {
    use bt::storage::file_info::FileSet;
    if options
        .get("risuko-seed-in-place")
        .and_then(super::options::json_bool)
        == Some(true)
    {
        return 0;
    }
    let info = &meta.info;
    if meta.meta_version != bt::core::MetaVersion::V2 || info.single_file_mode {
        return 0;
    }
    let Some(dir) = options.get("dir").and_then(Value::as_str) else {
        return 0;
    };
    let root = bt::torrent_root(info, Path::new(dir), in_subfolder(options));
    let mut stripped = info.clone();
    for file in &mut stripped.files {
        if file.path.len() > 1 && file.path[0] == info.name {
            file.path.remove(0);
        }
    }
    let current = FileSet::from_meta(info, &root);
    let legacy = FileSet::from_meta(&stripped, &root);
    let taken: std::collections::HashSet<&Path> =
        current.files().iter().map(|f| f.path.as_path()).collect();
    let mut moved = 0;
    for (new, old) in current.files().iter().zip(legacy.files()) {
        if new.padding
            || new.length == 0
            || new.path == old.path
            || taken.contains(old.path.as_path())
            || std::fs::symlink_metadata(&new.path).is_ok()
            || !std::fs::symlink_metadata(&old.path)
                .is_ok_and(|m| m.is_file() && m.len() == new.length)
        {
            continue;
        }
        let renamed = new
            .path
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::rename(&old.path, &new.path));
        if let Err(e) = renamed {
            tracing::warn!(
                "could not move {} to {}: {e}",
                old.path.display(),
                new.path.display()
            );
            continue;
        }
        moved += 1;
        for parent in old.path.ancestors().skip(1) {
            if parent == root || std::fs::remove_dir(parent).is_err() {
                break;
            }
        }
    }
    moved
}

pub fn adopt_legacy_disk_names(meta: &bt::TorrentMeta, options: &Map<String, Value>) -> usize {
    use bt::core::metainfo::{fs_component, legacy_fs_component};
    let info = &meta.info;
    let Some(dir) = options.get("dir").and_then(Value::as_str).map(Path::new) else {
        return 0;
    };
    let in_subfolder = !info.single_file_mode && in_subfolder(options);
    let (root, legacy_root) = if in_subfolder {
        (
            dir.join(&*fs_component(&info.name)),
            dir.join(&*legacy_fs_component(&info.name)),
        )
    } else {
        (dir.to_path_buf(), dir.to_path_buf())
    };
    let exists = |path: &Path| std::fs::symlink_metadata(path).is_ok();
    let mut moved = 0;
    let mut old_root = legacy_root.clone();
    if root != legacy_root && !exists(&root) && legacy_root.is_dir() {
        match std::fs::rename(&legacy_root, &root) {
            Ok(()) => {
                moved += 1;
                old_root = root.clone();
            }
            Err(e) => tracing::warn!(
                "could not move {} to {}: {e}",
                legacy_root.display(),
                root.display()
            ),
        }
    }
    for file in &info.files {
        if file.padding || file.length == 0 || file.path.is_empty() {
            continue;
        }
        let (mut new, mut old) = (root.clone(), old_root.clone());
        for component in &file.path {
            new.push(&*fs_component(component));
            old.push(&*legacy_fs_component(component));
        }
        if new == old
            || exists(&new)
            || !std::fs::symlink_metadata(&old).is_ok_and(|m| m.is_file() && m.len() <= file.length)
        {
            continue;
        }
        let renamed = new
            .parent()
            .map_or(Ok(()), std::fs::create_dir_all)
            .and_then(|()| std::fs::rename(&old, &new));
        if let Err(e) = renamed {
            tracing::warn!("could not move {} to {}: {e}", old.display(), new.display());
            continue;
        }
        moved += 1;
        for parent in old.ancestors().skip(1) {
            if parent == dir || parent == root || std::fs::remove_dir(parent).is_err() {
                break;
            }
        }
    }
    moved
}

pub fn disk_component(name: &str) -> String {
    bt::core::metainfo::fs_component(name).into_owned()
}

pub fn disk_path(rel: &str) -> String {
    map_path_components(rel, disk_component)
}

fn map_path_components(rel: &str, map: impl Fn(&str) -> String) -> String {
    rel.split('/').map(map).collect::<Vec<_>>().join("/")
}

fn extract_file_details(info: &bt::ValidatedTorrentMetaV1Info) -> Vec<TorrentFileInfo> {
    info.iter_file_details()
        .enumerate()
        .filter(|(_, d)| !d.padding)
        .enumerate()
        .map(|(idx, (torrent_index, d))| TorrentFileInfo {
            index: idx,
            torrent_index,
            path: d.filename.to_string(),
            length: d.len,
        })
        .collect()
}

fn in_subfolder(options: &Map<String, Value>) -> bool {
    options
        .get("bt-create-subfolder")
        .and_then(super::options::json_bool)
        .unwrap_or(true)
}

fn initial_file_selection(
    options: &Map<String, Value>,
    magnet_select: Option<&[usize]>,
    selectable: Option<&[usize]>,
) -> (Option<Vec<usize>>, Option<String>) {
    if let Some(display) = TorrentEngine::parse_select_files(options) {
        let only_files = match selectable {
            Some(selectable) => display_to_torrent_indices(&display, selectable),
            None => display,
        };
        if only_files.is_empty() && selectable.is_some() {
            tracing::warn!("select-file matches none of the torrent's files; selecting everything");
            return (None, None);
        }
        return (Some(only_files), None);
    }
    if options.contains_key("select-file") {
        return (None, None);
    }
    let (Some(so), Some(selectable)) = (magnet_select, selectable) else {
        return (None, None);
    };
    let display = torrent_to_display_indices(so, selectable);
    if display.is_empty() {
        tracing::warn!("magnet so= matches none of the torrent's files; selecting everything");
        return (None, None);
    }
    let only_files = display_to_torrent_indices(&display, selectable);
    (Some(only_files), Some(format_select_file(&display)))
}

const MAX_SELECT_FILE_INDICES: usize = 1_000_000;

pub(crate) fn parse_select_file(raw: &str) -> Option<Vec<usize>> {
    let mut out = std::collections::BTreeSet::new();
    for part in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (start, end) = match part.split_once('-') {
            Some((a, b)) => (
                a.trim().parse::<usize>().ok(),
                b.trim().parse::<usize>().ok(),
            ),
            None => {
                let i = part.parse::<usize>().ok();
                (i, i)
            }
        };
        let (Some(start), Some(end)) = (start, end) else {
            continue;
        };
        if start == 0 || end < start {
            continue;
        }
        for i in start..=end {
            if out.len() >= MAX_SELECT_FILE_INDICES {
                break;
            }
            out.insert(i - 1);
        }
    }
    (!out.is_empty()).then(|| out.into_iter().collect())
}

pub(crate) fn format_select_file(indices: &[usize]) -> String {
    let mut sorted = indices.to_vec();
    sorted.sort_unstable();
    sorted.dedup();
    let mut parts = Vec::new();
    let mut iter = sorted.into_iter().peekable();
    while let Some(start) = iter.next() {
        let mut end = start;
        while iter.peek() == Some(&(end + 1)) {
            end = iter.next().unwrap();
        }
        parts.push(if start == end {
            format!("{}", start + 1)
        } else {
            format!("{}-{}", start + 1, end + 1)
        });
    }
    parts.join(",")
}

pub(crate) fn display_to_torrent_indices(display: &[usize], selectable: &[usize]) -> Vec<usize> {
    display
        .iter()
        .filter_map(|&i| selectable.get(i).copied())
        .collect()
}

pub(crate) fn selection_within(
    indices: Vec<usize>,
    file_count: usize,
) -> Option<std::collections::HashSet<usize>> {
    let kept: std::collections::HashSet<usize> =
        indices.into_iter().filter(|&i| i < file_count).collect();
    (!kept.is_empty()).then_some(kept)
}

pub(crate) fn torrent_to_display_indices(torrent: &[usize], selectable: &[usize]) -> Vec<usize> {
    torrent
        .iter()
        .filter_map(|t| selectable.binary_search(t).ok())
        .collect()
}

fn build_announce_list(meta: &bt::TorrentMeta) -> Vec<Vec<String>> {
    if !meta.announce_list.is_empty() {
        return meta
            .announce_list
            .iter()
            .map(|tier| tier.to_vec())
            .filter(|tier: &Vec<String>| !tier.is_empty())
            .collect();
    }
    match &meta.announce {
        Some(url) if !url.is_empty() => vec![vec![url.clone()]],
        _ => Vec::new(),
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct StoppedTorrents {
    pub flush_failed: Vec<usize>,
    pub resume: Vec<(usize, bt::ResumeRecord)>,
    pub owned_files: Vec<(usize, Vec<usize>)>,
}

pub struct TorrentHandle {
    pub id: usize,
    pub info_hash: Option<String>,
    pub info_hash_v2: Option<String>,
    pub meta_version: Option<String>,
    pub select_file: Option<String>,
    pub already_managed: bool,
}

pub struct TorrentFileInfo {
    pub index: usize,
    pub torrent_index: usize,
    pub path: String,
    pub length: u64,
}

pub struct TorrentContent {
    pub name: String,
    pub is_single_file: bool,
    pub files: Vec<TorrentFileInfo>,
}

impl TorrentContent {
    fn of(info: &bt::ValidatedTorrentMetaV1Info) -> Self {
        Self {
            name: info.name.clone(),
            is_single_file: info.single_file_mode,
            files: extract_file_details(info),
        }
    }
}

#[derive(Default)]
pub struct TorrentStats {
    pub total_bytes: u64,
    pub downloaded_bytes: u64,
    pub uploaded_bytes: u64,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub num_peers: u32,
    pub num_seeders: u32,
    pub swarm_seeders: Option<u32>,
    pub swarm_leechers: Option<u32>,
    pub is_finished: bool,
    pub name: Option<String>,
    pub file_progress: Arc<Vec<u64>>,
    pub owned_files: Vec<usize>,
    pub file_scan: bt::FileScan,
    pub file_details: Option<Arc<Vec<TorrentFileInfo>>>,
    pub resolved_root: Option<String>,
    pub single_file_mode: bool,
    pub peers: Arc<[PeerSnapshot]>,
    pub metadata: Option<TorrentMetadataInfo>,
    pub error: Option<String>,
    pub storage_error: bool,
    pub flush_failed: bool,
}

pub use bt::PeerSnapshot;

pub struct MagnetInfo {
    pub info_hash: String,
    pub info_hash_v2: Option<String>,
    pub display_name: Option<String>,
}

pub struct TorrentMetadataInfo {
    pub piece_length: u32,
    pub num_pieces: u32,
    pub comment: Option<String>,
    pub creation_date: Option<i64>,
    pub announce_list: Vec<Vec<String>>,
}

pub fn is_magnet_uri(uri: &str) -> bool {
    uri.trim().to_lowercase().starts_with("magnet:")
}

pub fn is_thunder_uri(uri: &str) -> bool {
    let trimmed = uri.trim();
    let Some(scheme_end) = trimmed.find("://") else {
        return false;
    };
    trimmed[..scheme_end].eq_ignore_ascii_case("thunder")
}

fn is_zero_prefixed_suffix(value: &str, suffix: &str) -> bool {
    value
        .strip_suffix(suffix)
        .is_some_and(|prefix| prefix.bytes().all(|byte| byte == b'0'))
}

fn thunder_ampersand_entity_len(value: &str) -> Option<usize> {
    if value
        .get(..5)
        .is_some_and(|entity| entity.eq_ignore_ascii_case("&amp;"))
    {
        return Some(5);
    }

    let end = value.find(';')?;
    let code = value.get(..=end)?.strip_prefix("&#")?.strip_suffix(';')?;
    let is_ampersand = if let Some(hex) = code.strip_prefix(['x', 'X']) {
        is_zero_prefixed_suffix(hex, "26")
    } else {
        is_zero_prefixed_suffix(code, "38")
    };
    is_ampersand.then_some(end + 1)
}

fn thunder_unknown_entity_len(value: &str) -> Option<usize> {
    let end = value.find(';')?;
    let nested_ampersand = value.get(1..end)?.find('&')?;
    let name_end = nested_ampersand + 1;
    let name = value.get(1..name_end)?;
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'#')
    {
        return None;
    }

    Some(end + 1)
}

fn decode_thunder_ampersands(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let mut rest = value;

    while let Some(start) = rest.find('&') {
        result.push_str(&rest[..start]);
        let entity = &rest[start..];
        if let Some(entity_len) = thunder_ampersand_entity_len(entity) {
            result.push('&');
            rest = &entity[entity_len..];
        } else if let Some(entity_len) = thunder_unknown_entity_len(entity) {
            result.push_str(&entity[..entity_len]);
            rest = &entity[entity_len..];
        } else {
            result.push('&');
            rest = &entity[1..];
        }
    }

    result.push_str(rest);
    result
}

fn is_valid_thunder_base64(value: &str) -> bool {
    let mut padding = 0;
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' if padding == 0 => {}
            b'=' if padding < 2 => padding += 1,
            _ => return false,
        }
    }
    !value.is_empty()
}

pub fn decode_thunder_uri(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    let scheme_end = trimmed.find("://")?;
    if !is_thunder_uri(trimmed) {
        return None;
    }

    let mut encoded: String = trimmed[scheme_end + 3..]
        .trim_end_matches([')', '.'])
        .chars()
        .map(|ch| match ch {
            '-' => '+',
            '_' => '/',
            _ => ch,
        })
        .collect();
    if !is_valid_thunder_base64(&encoded) {
        return None;
    }

    let padding = (4 - (encoded.len() % 4)) % 4;
    encoded.extend(std::iter::repeat_n('=', padding));
    let bytes = STANDARD.decode(encoded.as_bytes()).ok()?;
    let decoded = String::from_utf8(bytes).ok()?;
    let wrapped = decoded.strip_prefix("AA")?.strip_suffix("ZZ")?.trim();
    if wrapped.is_empty() {
        return None;
    }

    let normalized = decode_thunder_ampersands(wrapped);
    Some(normalized)
}

pub fn inspect_magnet(uri: &str) -> Result<MagnetInfo, String> {
    let magnet = bt::Magnet::parse(uri).map_err(|e| e.to_string())?;
    Ok(MagnetInfo {
        info_hash: magnet.info_hash().to_hex(),
        info_hash_v2: magnet.info_hash_v2().map(|h| h.to_hex()),
        display_name: magnet.display_name.clone(),
    })
}
const MAX_SAVED_METADATA_BYTES: u64 = 16 * 1024 * 1024;

async fn load_saved_torrent_metadata(
    magnet_uri: &str,
    options: &Map<String, Value>,
    output_dir: &Path,
) -> Option<Vec<u8>> {
    use tokio::io::AsyncReadExt;

    if !options
        .get("bt-load-saved-metadata")
        .and_then(super::options::json_bool)
        .unwrap_or(false)
    {
        return None;
    }
    let magnet = bt::Magnet::parse(magnet_uri).ok()?;
    let want = magnet.info_hash();
    let want_v2 = magnet.info_hash_v2();
    let name = format!("{}.torrent", want.to_hex());
    let mut dirs: Vec<PathBuf> = Vec::new();
    if let Some(dir) = options.get("dir").and_then(Value::as_str) {
        dirs.push(PathBuf::from(dir));
    }
    dirs.push(output_dir.to_path_buf());
    for dir in dirs {
        let file = match tokio::fs::File::open(dir.join(&name)).await {
            Ok(file) => file,
            Err(_) => continue,
        };
        let mut bytes = Vec::new();
        if file
            .take(MAX_SAVED_METADATA_BYTES + 1)
            .read_to_end(&mut bytes)
            .await
            .is_err()
            || bytes.len() as u64 > MAX_SAVED_METADATA_BYTES
        {
            continue;
        }
        let Ok(meta) = bt::parse_torrent(&bytes) else {
            continue;
        };
        if meta.info_hash == want && want_v2.is_none_or(|v2| meta.info_hash_v2 == Some(v2)) {
            tracing::info!("Using saved torrent metadata from {}", dir.display());
            return Some(bytes);
        }
    }
    None
}

fn save_torrent_metadata_if_enabled(
    bytes: &[u8],
    options: &Map<String, Value>,
    output_dir: &Path,
) -> Option<tokio::task::JoinHandle<()>> {
    let save_metadata = options
        .get("bt-save-metadata")
        .and_then(super::options::json_bool)
        .unwrap_or(false);
    if !save_metadata {
        return None;
    }
    let dir = options
        .get("dir")
        .and_then(|v| v.as_str())
        .unwrap_or_else(|| output_dir.to_str().unwrap_or("."));
    let meta = bt::parse_torrent(bytes).ok()?;
    let path = Path::new(dir).join(format!("{}.torrent", meta.info_hash.to_hex()));
    let bytes = bytes.to_vec();
    Some(tokio::spawn(async move {
        if let Some(parent) = path.parent() {
            if let Err(e) = tokio::fs::create_dir_all(parent).await {
                tracing::warn!("Failed to create metadata dir {}: {}", parent.display(), e);
            }
        }
        match tokio::fs::write(&path, bytes).await {
            Ok(()) => tracing::info!("Saved torrent metadata to {}", path.display()),
            Err(e) => tracing::warn!(
                "Failed to save torrent metadata to {}: {}",
                path.display(),
                e
            ),
        }
    }))
}

fn encryption_policy_from_str(s: Option<&str>) -> bt::EncryptionPolicy {
    match s {
        Some("plaintext") => bt::EncryptionPolicy::PlaintextOnly,
        Some("require") => bt::EncryptionPolicy::RequireEncryption,
        _ => bt::EncryptionPolicy::Prefer,
    }
}

pub(crate) fn p2p_proxy_from_options(
    options: &Map<String, Value>,
) -> Result<Option<risuko_http::ProxyConnector>, String> {
    let tcp_server = options
        .get("p2p-proxy")
        .and_then(Value::as_str)
        .unwrap_or("");
    let tcp_bypass = options
        .get("p2p-no-proxy")
        .and_then(Value::as_str)
        .unwrap_or("");
    let udp_server = options
        .get("p2p-udp-proxy")
        .and_then(Value::as_str)
        .unwrap_or("");
    let udp_bypass = options
        .get("p2p-udp-no-proxy")
        .and_then(Value::as_str)
        .unwrap_or("");
    if tcp_server.trim().is_empty() && udp_server.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(super::options::build_p2p_proxy_connector(
        tcp_server, tcp_bypass, udp_server, udp_bypass,
    )?))
}

#[cfg(test)]
pub(crate) static FORCED_ERRORS: risuko_util::sync::Mutex<Vec<(PathBuf, String, bool)>> =
    risuko_util::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn with_forced_error(mut stats: bt::TorrentStats, root: &Path) -> bt::TorrentStats {
    if let Some((_, error, storage)) = FORCED_ERRORS.lock().iter().find(|(dir, ..)| dir == root) {
        stats.error = Some(error.clone());
        stats.storage_error = *storage;
    }
    stats
}

#[cfg(test)]
mod tests {
    fn v2_torrent(source: &Path) -> Vec<u8> {
        bt::create::create_torrent(
            source,
            &bt::create::CreateOptions {
                version: bt::core::MetaVersion::V2,
                ..Default::default()
            },
            |_, _| {},
            &std::sync::atomic::AtomicBool::new(false),
        )
        .unwrap()
        .bytes
    }

    fn write(path: &Path, body: &[u8]) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, body).unwrap();
    }

    fn dir_options(dir: &Path) -> Map<String, Value> {
        let mut options = Map::new();
        options.insert("dir".into(), Value::String(dir.to_string_lossy().into()));
        options
    }

    #[test]
    fn restore_moves_files_out_of_the_stripped_v2_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source/Pack");
        write(&source.join("Pack/a.bin"), b"aaaa");
        write(&source.join("Pack/sub/b.bin"), b"bbbbbb");
        write(&source.join("c.bin"), b"cc");
        let torrent = v2_torrent(&source);

        let downloads = tmp.path().join("downloads");
        let root = downloads.join("Pack");
        write(&root.join("a.bin"), b"aaaa");
        write(&root.join("sub/b.bin"), b"bbbbbb");
        write(&root.join("c.bin"), b"cc");
        let options = dir_options(&downloads);

        assert_eq!(adopt_stripped_v2_layout(&parsed(&torrent), &options), 2);
        assert_eq!(std::fs::read(root.join("Pack/a.bin")).unwrap(), b"aaaa");
        assert_eq!(
            std::fs::read(root.join("Pack/sub/b.bin")).unwrap(),
            b"bbbbbb"
        );
        assert_eq!(std::fs::read(root.join("c.bin")).unwrap(), b"cc");
        assert!(!root.join("a.bin").exists());
        assert!(!root.join("sub").exists());
        assert_eq!(adopt_stripped_v2_layout(&parsed(&torrent), &options), 0);
    }

    #[test]
    fn restore_leaves_files_that_do_not_fit_the_stripped_layout() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source/Pack");
        write(&source.join("Pack/a.bin"), b"aaaa");
        write(&source.join("Pack/b.bin"), b"bbbb");
        write(&source.join("b.bin"), b"top!");
        let torrent = v2_torrent(&source);

        let downloads = tmp.path().join("downloads");
        let root = downloads.join("Pack");
        write(&root.join("a.bin"), b"short");
        write(&root.join("b.bin"), b"top!");
        assert_eq!(
            adopt_stripped_v2_layout(&parsed(&torrent), &dir_options(&downloads)),
            0
        );
        assert!(root.join("a.bin").exists());
        assert!(root.join("b.bin").exists());

        std::fs::write(root.join("a.bin"), b"aaaa").unwrap();
        write(&root.join("Pack/a.bin"), b"new!");
        assert_eq!(
            adopt_stripped_v2_layout(&parsed(&torrent), &dir_options(&downloads)),
            0
        );
        assert_eq!(std::fs::read(root.join("Pack/a.bin")).unwrap(), b"new!");
    }

    #[test]
    fn seed_in_place_skips_stripped_v2_layout_adoption() {
        let tmp = tempfile::tempdir().unwrap();
        let source = tmp.path().join("source/Pack");
        write(&source.join("Pack/a.bin"), b"aaaa");
        write(&source.join("c.bin"), b"cc");
        let torrent = v2_torrent(&source);

        let downloads = tmp.path().join("downloads");
        let root = downloads.join("Pack");
        write(&root.join("a.bin"), b"aaaa");
        write(&root.join("c.bin"), b"cc");
        let mut options = dir_options(&downloads);
        options.insert("risuko-seed-in-place".into(), Value::Bool(true));

        assert_eq!(adopt_stripped_v2_layout(&parsed(&torrent), &options), 0);
        assert!(root.join("a.bin").exists());
        assert!(!root.join("Pack/a.bin").exists());
    }

    fn parsed(data: &[u8]) -> bt::TorrentMeta {
        bt::parse_torrent(data).unwrap()
    }

    #[cfg(unix)]
    fn v1_torrent(name: &str, files: &[(&[&str], &[u8])]) -> Vec<u8> {
        use bt::bencode::{encode_to_vec, Value as B};
        let entries = files
            .iter()
            .map(|(path, body)| {
                B::Dict(vec![
                    (b"length".to_vec(), B::Int(body.len() as i64)),
                    (
                        b"path".to_vec(),
                        B::List(
                            path.iter()
                                .map(|c| B::Bytes(c.as_bytes().to_vec()))
                                .collect(),
                        ),
                    ),
                ])
            })
            .collect();
        let total: usize = files.iter().map(|(_, body)| body.len()).sum();
        let info = B::Dict(vec![
            (b"files".to_vec(), B::List(entries)),
            (b"name".to_vec(), B::Bytes(name.as_bytes().to_vec())),
            (b"piece length".to_vec(), B::Int(16384)),
            (
                b"pieces".to_vec(),
                B::Bytes(vec![0; 20 * total.div_ceil(16384).max(1)]),
            ),
        ]);
        encode_to_vec(&B::Dict(vec![(b"info".to_vec(), info)]))
    }

    #[cfg(not(windows))]
    #[test]
    fn restore_moves_files_saved_under_names_with_invisible_characters() {
        let tmp = tempfile::tempdir().unwrap();
        let downloads = tmp.path().join("downloads");
        let torrent = v1_torrent(
            "Pack\u{200B}",
            &[
                (&["a\u{202E}.bin"], b"aaaa"),
                (&["sub\u{FEFF}", "b.bin"], b"bbbbbb"),
                (&["plain.bin"], b"cc"),
            ],
        );
        let old = downloads.join("Pack\u{200B}");
        write(&old.join("a\u{202E}.bin"), b"aa");
        write(&old.join("sub\u{FEFF}/b.bin"), b"bbbbbb");
        write(&old.join("plain.bin"), b"cc");
        write(&old.join(".parts/kept"), b"p");

        assert_eq!(
            adopt_legacy_disk_names(&parsed(&torrent), &dir_options(&downloads)),
            3
        );
        let root = downloads.join("Pack_");
        assert!(!old.exists());
        assert_eq!(std::fs::read(root.join("a_.bin")).unwrap(), b"aa");
        assert_eq!(std::fs::read(root.join("sub_/b.bin")).unwrap(), b"bbbbbb");
        assert_eq!(std::fs::read(root.join("plain.bin")).unwrap(), b"cc");
        assert_eq!(std::fs::read(root.join(".parts/kept")).unwrap(), b"p");
        assert!(!root.join("sub\u{FEFF}").exists());
        assert_eq!(
            adopt_legacy_disk_names(&parsed(&torrent), &dir_options(&downloads)),
            0
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn restore_leaves_earlier_names_alone_when_the_current_ones_are_taken() {
        let tmp = tempfile::tempdir().unwrap();
        let downloads = tmp.path().join("downloads");
        let torrent = v1_torrent(
            "Pack",
            &[(&["a\u{200B}.bin"], b"aaaa"), (&["b\u{200B}.bin"], b"bbbb")],
        );
        let root = downloads.join("Pack");
        write(&root.join("a\u{200B}.bin"), b"old!");
        write(&root.join("a_.bin"), b"new!");
        write(&root.join("b\u{200B}.bin"), b"longer than the torrent says");
        assert_eq!(
            adopt_legacy_disk_names(&parsed(&torrent), &dir_options(&downloads)),
            0
        );
        assert_eq!(std::fs::read(root.join("a_.bin")).unwrap(), b"new!");
        assert!(root.join("a\u{200B}.bin").exists());
        assert!(root.join("b\u{200B}.bin").exists());

        let plain = v1_torrent("Plain", &[(&["a.bin"], b"aaaa")]);
        write(&downloads.join("Plain/a.bin"), b"aaaa");
        assert_eq!(
            adopt_legacy_disk_names(&parsed(&plain), &dir_options(&downloads)),
            0
        );
    }

    #[test]
    fn disk_path_maps_each_component() {
        let win = |c: &str| bt::core::metainfo::sanitize_windows_component(c);
        assert_eq!(
            map_path_components("CON/a:b/ok.txt", win),
            "_CON/a_b/ok.txt"
        );
        if !cfg!(windows) {
            assert_eq!(disk_path("a:b/c"), "a:b/c");
        }
        assert_eq!(disk_component("plain"), "plain");
    }

    use super::*;
    use serde_json::json;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn pure_v2_torrent_bytes(name: &str) -> Vec<u8> {
        use bt::bencode::{encode_to_vec, Value};
        let leaf = Value::Dict(vec![(
            Vec::new(),
            Value::Dict(vec![
                (b"length".to_vec(), Value::Int(100)),
                (b"pieces root".to_vec(), Value::Bytes(vec![3u8; 32])),
            ]),
        )]);
        let info = Value::Dict(vec![
            (
                b"file tree".to_vec(),
                Value::Dict(vec![(name.as_bytes().to_vec(), leaf)]),
            ),
            (b"meta version".to_vec(), Value::Int(2)),
            (b"name".to_vec(), Value::Bytes(name.as_bytes().to_vec())),
            (b"piece length".to_vec(), Value::Int(16384)),
        ]);
        encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]))
    }

    fn saved_metadata_options(dir: &Path) -> Map<String, Value> {
        let mut options = Map::new();
        options.insert("bt-save-metadata".into(), json!(true));
        options.insert("bt-load-saved-metadata".into(), json!(true));
        options.insert("dir".into(), json!(dir.to_str().unwrap()));
        options
    }

    #[tokio::test]
    async fn saved_metadata_is_reused_for_a_v2_only_magnet() {
        let bytes = pure_v2_torrent_bytes("saved-v2");
        let meta = bt::parse_torrent(&bytes).unwrap();
        assert!(meta.info_hash_v2.is_some());
        let dir = tempfile::tempdir().unwrap();
        let options = saved_metadata_options(dir.path());
        save_torrent_metadata_if_enabled(&bytes, &options, dir.path())
            .unwrap()
            .await
            .unwrap();

        let magnet = format!(
            "magnet:?xt=urn:btmh:1220{}",
            meta.info_hash_v2.unwrap().to_hex()
        );
        let loaded = load_saved_torrent_metadata(&magnet, &options, dir.path()).await;
        assert_eq!(loaded.as_deref(), Some(bytes.as_slice()));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_found_magnet_does_not_wait_until_its_details_are_saved() {
        let bytes = v1_torrent("pack", &[(&["a.bin"], &[7u8; 100])]);
        let hash = bt::parse_torrent(&bytes).unwrap().info_hash.to_hex();
        let dir = tempfile::tempdir().unwrap();
        let options = saved_metadata_options(dir.path());
        let tuning = BtTuning {
            enable_upnp: Some(false),
            enable_lsd: Some(false),
            ..Default::default()
        };
        let mut engine = TorrentEngine::new_with_tuning(dir.path(), tuning)
            .await
            .unwrap();
        // Writing to it hangs until somebody reads it
        let slow = dir.path().join(format!("{hash}.torrent"));
        let made = std::process::Command::new("mkfifo").arg(&slow).status();
        assert!(made.unwrap().success());

        let found = FoundMagnet {
            bytes: bytes.clone(),
            peers: Vec::new(),
            tracker_peers: Vec::new(),
            was_saved: false,
            route: CancellationToken::new(),
        };
        let magnet = format!("magnet:?xt=urn:btih:{hash}");
        let unchecked = bt::KnownFiles::Unchecked;
        let added = engine.add_found_magnet(&magnet, &options, found, unchecked, Vec::new(), None);
        let added = tokio::time::timeout(Duration::from_secs(10), added).await;

        assert_eq!(tokio::fs::read(&slow).await.unwrap(), bytes);
        added.expect("waited for the drive").unwrap();
        engine.shutdown(|_| false).await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_failed_found_magnet_does_not_write_saved_metadata() {
        let bytes = v1_torrent("pack", &[(&["a.bin"], &[7u8; 100])]);
        let hash = bt::parse_torrent(&bytes).unwrap().info_hash.to_hex();
        let dir = tempfile::tempdir().unwrap();
        let options = saved_metadata_options(dir.path());
        let tuning = BtTuning {
            enable_upnp: Some(false),
            enable_lsd: Some(false),
            ..Default::default()
        };
        let mut engine = TorrentEngine::new_with_tuning(dir.path(), tuning)
            .await
            .unwrap();
        let cancelled = CancellationToken::new();
        cancelled.cancel();
        let found = FoundMagnet {
            bytes,
            peers: Vec::new(),
            tracker_peers: Vec::new(),
            was_saved: false,
            route: cancelled,
        };
        let magnet = format!("magnet:?xt=urn:btih:{hash}");
        let res = engine
            .add_found_magnet(
                &magnet,
                &options,
                found,
                bt::KnownFiles::Unchecked,
                Vec::new(),
                None,
            )
            .await;
        assert!(res.is_err());
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert!(!dir.path().join(format!("{hash}.torrent")).exists());
        engine.shutdown(|_| false).await;
    }

    #[tokio::test]
    async fn saved_v2_metadata_under_the_wrong_name_is_not_trusted() {
        let bytes = pure_v2_torrent_bytes("saved-v2");
        let other = pure_v2_torrent_bytes("some-other-v2");
        let meta = bt::parse_torrent(&bytes).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let options = saved_metadata_options(dir.path());
        std::fs::write(
            dir.path()
                .join(format!("{}.torrent", meta.info_hash.to_hex())),
            &other,
        )
        .unwrap();

        let magnet = format!(
            "magnet:?xt=urn:btmh:1220{}",
            meta.info_hash_v2.unwrap().to_hex()
        );
        assert!(load_saved_torrent_metadata(&magnet, &options, dir.path())
            .await
            .is_none());
    }

    #[test]
    fn tuning_carries_dht_port_and_routing_state_path() {
        let mut system = Map::new();
        system.insert("dht-listen-port".into(), json!(26701));
        let options = super::super::options::EngineOptions::from_config(&system, &Map::new());
        let tuning = BtTuning::from_options(
            &options,
            Arc::new(bt::limiter::RateLimiter::unlimited()),
            Arc::new(bt::limiter::RateLimiter::unlimited()),
            None,
        );
        assert_eq!(tuning.dht_port, Some(26701));
        assert_eq!(tuning.dht_routing_state_path, None);

        let tuning = tuning.with_config_dir(Path::new("cfg"));
        assert_eq!(
            tuning.dht_routing_state_path,
            Some(Path::new("cfg").join(DHT_ROUTING_STATE_FILENAME))
        );
    }

    #[test]
    fn tuning_dht_options_use_the_first_configured_port_and_the_config_dir() {
        let mut system = Map::new();
        system.insert("dht-listen-port".into(), json!("26701-26710"));
        let options = super::super::options::EngineOptions::from_config(&system, &Map::new());
        let tuning = BtTuning::from_options(
            &options,
            Arc::new(bt::limiter::RateLimiter::unlimited()),
            Arc::new(bt::limiter::RateLimiter::unlimited()),
            None,
        );
        assert_eq!(
            tuning.dht_options(),
            bt::dht::DhtOptions {
                port: Some(26701),
                routing_state_path: None,
            }
        );
        assert_eq!(
            tuning.with_config_dir(Path::new("cfg")).dht_options(),
            bt::dht::DhtOptions {
                port: Some(26701),
                routing_state_path: Some(Path::new("cfg").join(DHT_ROUTING_STATE_FILENAME)),
            }
        );
    }

    #[test]
    fn session_options_install_the_dht_options_of_the_tuning() {
        let mut system = Map::new();
        system.insert("dht-listen-port".into(), json!("26701-26710"));
        let options = super::super::options::EngineOptions::from_config(&system, &Map::new());
        let tuning = BtTuning::from_options(
            &options,
            Arc::new(bt::limiter::RateLimiter::unlimited()),
            Arc::new(bt::limiter::RateLimiter::unlimited()),
            None,
        )
        .with_config_dir(Path::new("cfg"));
        let session = tuning.session_options(0);
        assert_eq!(session.dht, tuning.dht_options());
        assert_eq!(session.dht.port, Some(26701));
        assert_eq!(
            session.dht.routing_state_path,
            Some(Path::new("cfg").join(DHT_ROUTING_STATE_FILENAME))
        );
    }

    #[test]
    fn select_file_accepts_aria2_ranges() {
        assert_eq!(parse_select_file("1-3,5"), Some(vec![0, 1, 2, 4]));
        assert_eq!(parse_select_file(" 2 , 2-3 ,"), Some(vec![1, 2]));
        assert_eq!(parse_select_file("0,4-2,x"), None);
        assert_eq!(parse_select_file(""), None);
        assert_eq!(
            parse_select_file("1-4294967295").map(|v| v.len()),
            Some(MAX_SELECT_FILE_INDICES)
        );
        assert_eq!(format_select_file(&[4, 0, 1, 2, 2]), "1-3,5");
        assert_eq!(format_select_file(&[7]), "8");
    }

    #[test]
    fn padding_files_are_hidden_and_indices_mapped() {
        let file = |name: &str, padding: bool| bt::TorrentMetaInfo {
            path: vec![name.to_string()],
            length: 10,
            padding,
            executable: false,
        };
        let info = bt::ValidatedTorrentMetaV1Info {
            name: "t".into(),
            piece_length: 16,
            pieces: vec![0u8; 20 * 3],
            private: false,
            files: vec![file("a", false), file(".pad", true), file("b", false)],
            single_file_mode: false,
        };
        let listed = extract_file_details(&info);
        let shown: Vec<(usize, usize, &str)> = listed
            .iter()
            .map(|f| (f.index, f.torrent_index, f.path.as_str()))
            .collect();
        assert_eq!(shown, vec![(0, 0, "a"), (1, 2, "b")]);

        let selectable = info.selectable_file_indices();
        assert_eq!(display_to_torrent_indices(&[1], &selectable), vec![2]);
        assert_eq!(
            display_to_torrent_indices(&[5], &selectable),
            Vec::<usize>::new()
        );
        assert_eq!(
            torrent_to_display_indices(&[0, 1, 2], &selectable),
            vec![0, 1]
        );
        assert_eq!(
            torrent_to_display_indices(&[2, 9, 0], &selectable),
            vec![1, 0]
        );
    }

    #[test]
    fn task_select_file_overrides_magnet_so() {
        let selectable = [0, 2, 3];
        let so: &[usize] = &[2, 3];
        let mut opts = Map::new();
        assert_eq!(
            initial_file_selection(&opts, Some(so), Some(&selectable)),
            (Some(vec![2, 3]), Some("2-3".to_string()))
        );
        assert_eq!(
            initial_file_selection(&opts, Some(&[1, 7]), Some(&selectable)),
            (None, None)
        );
        opts.insert("select-file".into(), json!(""));
        assert_eq!(
            initial_file_selection(&opts, Some(so), Some(&selectable)),
            (None, None)
        );
        opts.insert("select-file".into(), json!("1"));
        assert_eq!(
            initial_file_selection(&opts, Some(so), Some(&selectable)),
            (Some(vec![0]), None)
        );
    }

    #[test]
    fn select_file_matching_no_file_selects_everything() {
        let selectable = [0, 1, 2];
        let mut opts = Map::new();
        opts.insert("select-file".into(), json!("99"));
        assert_eq!(
            initial_file_selection(&opts, None, Some(&selectable)),
            (None, None)
        );
        opts.insert("select-file".into(), json!("2,99"));
        assert_eq!(
            initial_file_selection(&opts, None, Some(&selectable)),
            (Some(vec![1]), None)
        );
    }

    #[test]
    fn a_selection_matching_no_file_selects_everything() {
        use std::collections::HashSet;
        assert_eq!(selection_within(vec![99], 3), None);
        assert_eq!(selection_within(vec![], 3), None);
        assert_eq!(selection_within(vec![1, 99], 3), Some(HashSet::from([1])));
        assert_eq!(
            selection_within(vec![0, 1, 2], 3),
            Some(HashSet::from([0, 1, 2]))
        );
    }

    fn resolved_meta(byte: u8) -> ResolvedMagnetMeta {
        ResolvedMagnetMeta {
            bytes: Arc::from(vec![byte].into_boxed_slice()),
            peers: Arc::from(Vec::<SocketAddr>::new().into_boxed_slice()),
            tracker_peers: Arc::from(Vec::<SocketAddr>::new().into_boxed_slice()),
        }
    }

    #[tokio::test]
    async fn magnet_cache_singleflights_concurrent_callers() {
        let cache = MagnetMetaCache::default();
        let key = [7; 20];
        let calls = Arc::new(AtomicUsize::new(0));

        let first_calls = calls.clone();
        let first = cache.get_or_resolve(key, move || async move {
            first_calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(25)).await;
            Ok(resolved_meta(42))
        });

        let second_calls = calls.clone();
        let second = cache.get_or_resolve(key, move || async move {
            second_calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(25)).await;
            Ok(resolved_meta(42))
        });

        let (first, second) = tokio::join!(first, second);
        assert_eq!(first.unwrap().bytes.as_ref(), &[42]);
        assert_eq!(second.unwrap().bytes.as_ref(), &[42]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);

        let cached_calls = calls.clone();
        let cached = cache
            .get_or_resolve(key, move || async move {
                cached_calls.fetch_add(1, Ordering::SeqCst);
                Ok(resolved_meta(99))
            })
            .await
            .unwrap();
        assert_eq!(cached.bytes.as_ref(), &[42]);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn a_magnet_lookup_ends_once_nobody_waits_for_it() {
        let cache = MagnetMetaCache::default();
        let key = [5; 20];
        for joined in [false, true] {
            let ended = CancellationToken::new();
            let running = ended.clone().drop_guard();
            let lookup = cache.get_or_resolve(key, move || async move {
                let _running = running;
                tokio::time::sleep(Duration::from_secs(50)).await;
                Ok(resolved_meta(1))
            });
            let given_up = tokio::time::timeout(Duration::from_secs(1), lookup).await;
            assert!(given_up.is_err());
            if joined {
                tokio::time::sleep(UNWATCHED_LOOKUP_LIMIT / 2).await;
                let again = cache.get_or_resolve(key, || async { Ok(resolved_meta(2)) });
                assert_eq!(again.await.unwrap().bytes.as_ref(), &[1]);
            } else {
                assert!(!ended.is_cancelled());
                tokio::time::sleep(UNWATCHED_LOOKUP_LIMIT * 2).await;
                assert!(ended.is_cancelled());
                assert!(cache.state.lock().await.in_flight.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn magnet_cache_failure_does_not_poison_retry() {
        let cache = MagnetMetaCache::default();
        let key = [9; 20];

        let error = cache
            .get_or_resolve(key, || async { Err("first attempt failed".to_string()) })
            .await
            .unwrap_err();
        assert_eq!(error, "first attempt failed");

        let retried = cache
            .get_or_resolve(key, || async { Ok(resolved_meta(11)) })
            .await
            .unwrap();
        assert_eq!(retried.bytes.as_ref(), &[11]);
    }

    #[tokio::test]
    async fn magnet_cache_is_bounded() {
        let cache = MagnetMetaCache::default();
        for i in 0..(MAGNET_META_CACHE_MAX as u8 + 4) {
            cache
                .get_or_resolve([i; 20], move || async move { Ok(resolved_meta(i)) })
                .await
                .unwrap();
        }
        assert_eq!(
            cache.state.lock().await.completed.len(),
            MAGNET_META_CACHE_MAX
        );
    }

    #[tokio::test]
    async fn magnet_cache_panic_does_not_leave_in_flight_entry() {
        let cache = MagnetMetaCache::default();
        let key = [4; 20];

        let error = tokio::time::timeout(Duration::from_secs(1), async {
            cache
                .get_or_resolve(key, || async {
                    panic!("resolver boom");
                    #[allow(unreachable_code)]
                    Ok(resolved_meta(0))
                })
                .await
        })
        .await
        .expect("panicked resolver should not hang")
        .unwrap_err();
        assert_eq!(error, "Magnet metadata resolver panicked");

        let retried = tokio::time::timeout(Duration::from_secs(1), async {
            cache
                .get_or_resolve(key, || async { Ok(resolved_meta(12)) })
                .await
        })
        .await
        .expect("retry after resolver panic should not hang")
        .unwrap();
        assert_eq!(retried.bytes.as_ref(), &[12]);
    }

    #[tokio::test]
    async fn magnet_cache_invalidation_cancels_old_route_and_clears_entries() {
        let cache = MagnetMetaCache::default();
        let key = [3; 20];
        let started = Arc::new(tokio::sync::Notify::new());
        let started_resolver = started.clone();
        let pending = tokio::spawn({
            let cache = cache.clone();
            async move {
                cache
                    .get_or_resolve(key, move || async move {
                        started_resolver.notify_one();
                        tokio::time::sleep(Duration::from_secs(60)).await;
                        Ok(resolved_meta(1))
                    })
                    .await
            }
        });

        tokio::time::timeout(Duration::from_secs(1), started.notified())
            .await
            .expect("metadata resolver did not start");
        cache.invalidate().await;
        let error = tokio::time::timeout(Duration::from_secs(1), pending)
            .await
            .expect("in-flight lookup was not cancelled")
            .expect("lookup task panicked")
            .expect_err("cancelled lookup unexpectedly succeeded");
        assert!(error.contains("P2P proxy profile changed"));

        let refreshed = cache
            .get_or_resolve(key, || async { Ok(resolved_meta(2)) })
            .await
            .unwrap();
        assert_eq!(refreshed.bytes.as_ref(), &[2]);
    }

    #[tokio::test]
    async fn delayed_resolver_cannot_adopt_the_new_route_generation() {
        let cache = MagnetMetaCache::default();
        let (old_generation, old_cancellation) = cache.route_snapshot().await;

        cache.invalidate().await;
        assert!(old_cancellation.is_cancelled());

        let error = cache
            .route_snapshot_for(old_generation)
            .await
            .expect_err("old resolver must not adopt the new route token");
        assert_eq!(error, MAGNET_ROUTE_CHANGED);

        let (new_generation, new_cancellation) = cache.route_snapshot().await;
        assert_ne!(new_generation, old_generation);
        assert!(!new_cancellation.is_cancelled());
    }

    #[test]
    fn parse_trackers_splits_newlines_and_commas() {
        let mut opts = Map::new();
        opts.insert(
            "bt-tracker".into(),
            json!("udp://a:1/announce\n\nudp://b:2/announce,http://c:3/announce\r\nudp://a:1/announce"),
        );
        assert_eq!(
            TorrentEngine::parse_trackers(&opts),
            vec![
                "udp://a:1/announce".to_string(),
                "udp://b:2/announce".to_string(),
                "http://c:3/announce".to_string(),
            ]
        );
    }

    #[tokio::test]
    async fn listen_port_list_falls_through_to_the_next_free_port() {
        let held = std::net::TcpListener::bind("0.0.0.0:0").unwrap();
        let busy = held.local_addr().unwrap().port();
        let free = std::net::TcpListener::bind("0.0.0.0:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let dir = tempfile::tempdir().unwrap();
        let tuning = BtTuning {
            enable_upnp: Some(false),
            enable_lsd: Some(false),
            listen_ports: vec![busy, free],
            ..Default::default()
        };
        let mut engine = TorrentEngine::new_with_tuning(dir.path(), tuning)
            .await
            .unwrap();
        assert_eq!(engine.get_session().unwrap().listen_port(), free);
        engine.shutdown(|_| false).await;
        drop(held);
    }

    #[tokio::test]
    async fn forced_encryption_reaches_the_session_that_magnet_lookups_follow() {
        let mut system = Map::new();
        system.insert("bt-force-encryption".into(), json!(true));
        let options = super::super::options::EngineOptions::from_config(&system, &Map::new());
        let dir = tempfile::tempdir().unwrap();
        let tuning = BtTuning {
            enable_upnp: Some(false),
            enable_lsd: Some(false),
            ..BtTuning::from_options(
                &options,
                Arc::new(bt::limiter::RateLimiter::unlimited()),
                Arc::new(bt::limiter::RateLimiter::unlimited()),
                None,
            )
        };
        let mut engine = TorrentEngine::new_with_tuning(dir.path(), tuning)
            .await
            .unwrap();
        assert_eq!(
            engine.get_session().unwrap().encryption_policy(),
            bt::EncryptionPolicy::RequireEncryption
        );
        engine.shutdown(|_| false).await;
    }

    #[tokio::test]
    async fn polled_stats_share_file_details_and_peers() {
        use bt::bencode::{encode_to_vec, Value};
        let dir = tempfile::tempdir().unwrap();
        let tuning = BtTuning {
            enable_upnp: Some(false),
            enable_lsd: Some(false),
            ..Default::default()
        };
        let mut engine = TorrentEngine::new_with_tuning(dir.path(), tuning)
            .await
            .unwrap();
        let info = Value::Dict(vec![
            (b"length".to_vec(), Value::Int(1024)),
            (b"name".to_vec(), Value::Bytes(b"polled.bin".to_vec())),
            (b"piece length".to_vec(), Value::Int(1024)),
            (b"pieces".to_vec(), Value::Bytes(vec![0u8; 20])),
        ]);
        let bytes = encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]));
        let mut options = Map::new();
        options.insert("dir".into(), json!(dir.path().to_string_lossy()));
        let handle = engine.add_torrent_bytes(&bytes, &options).await.unwrap();

        let first = engine.get_torrent_stats(handle.id).unwrap();
        let second = engine.get_torrent_stats(handle.id).unwrap();
        let (a, b) = (first.file_details.unwrap(), second.file_details.unwrap());
        assert_eq!(a.len(), 1);
        assert!(Arc::ptr_eq(&a, &b), "file list is rebuilt per poll");
        assert!(Arc::ptr_eq(&first.peers, &second.peers));

        engine.remove(handle.id, false).await.unwrap();
        assert!(engine.file_details_cache.lock().is_empty());
        engine.shutdown(|_| false).await;
    }

    #[tokio::test]
    async fn bytes_that_are_not_a_torrent_are_refused_with_the_parse_error() {
        let dir = tempfile::tempdir().unwrap();
        let tuning = BtTuning {
            enable_upnp: Some(false),
            enable_lsd: Some(false),
            ..Default::default()
        };
        let mut engine = TorrentEngine::new_with_tuning(dir.path(), tuning)
            .await
            .unwrap();
        let error = engine
            .add_torrent_bytes(b"not a torrent", &Map::new())
            .await
            .err()
            .unwrap();
        assert!(
            error.starts_with("Failed to add torrent: parse torrent: "),
            "{error}"
        );
        engine.shutdown(|_| false).await;
    }

    #[tokio::test]
    async fn a_healthy_shutdown_reports_no_failed_flushes() {
        use bt::bencode::{encode_to_vec, Value};
        use sha1::Digest;
        let dir = tempfile::tempdir().unwrap();
        let payload = vec![7u8; 1024];
        std::fs::write(dir.path().join("healthy.bin"), &payload).unwrap();
        let tuning = BtTuning {
            enable_upnp: Some(false),
            enable_lsd: Some(false),
            ..Default::default()
        };
        let mut engine = TorrentEngine::new_with_tuning(dir.path(), tuning)
            .await
            .unwrap();
        let info = Value::Dict(vec![
            (b"length".to_vec(), Value::Int(1024)),
            (b"name".to_vec(), Value::Bytes(b"healthy.bin".to_vec())),
            (b"piece length".to_vec(), Value::Int(1024)),
            (
                b"pieces".to_vec(),
                Value::Bytes(sha1::Sha1::digest(&payload).to_vec()),
            ),
        ]);
        let bytes = encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]));
        let mut options = Map::new();
        options.insert("dir".into(), json!(dir.path().to_string_lossy()));
        let handle = engine.add_torrent_bytes(&bytes, &options).await.unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        while !engine
            .get_torrent_stats(handle.id)
            .is_some_and(|stats| stats.is_finished)
        {
            assert!(Instant::now() < deadline, "the torrent never verified");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(!engine.get_torrent_stats(handle.id).unwrap().flush_failed);

        let stopped = engine.shutdown(|_| false).await;
        assert!(stopped.flush_failed.is_empty());
        assert!(stopped.resume.is_empty());
        assert_eq!(stopped.owned_files, vec![(handle.id, vec![0])]);
        assert_eq!(engine.shutdown(|_| true).await, StoppedTorrents::default());
    }

    #[test]
    fn private_torrents_skip_the_global_tracker_list() {
        let mut opts = Map::new();
        opts.insert("bt-tracker".into(), json!("udp://a:1/announce"));
        assert_eq!(
            TorrentEngine::extra_trackers(&opts, false),
            vec!["udp://a:1/announce".to_string()]
        );
        assert!(TorrentEngine::extra_trackers(&opts, true).is_empty());
    }

    #[test]
    fn encryption_policy_known_values() {
        assert!(matches!(
            encryption_policy_from_str(Some("plaintext")),
            bt::EncryptionPolicy::PlaintextOnly
        ));
        assert!(matches!(
            encryption_policy_from_str(Some("prefer")),
            bt::EncryptionPolicy::Prefer
        ));
        assert!(matches!(
            encryption_policy_from_str(Some("require")),
            bt::EncryptionPolicy::RequireEncryption
        ));
    }

    #[test]
    fn encryption_policy_unknown_falls_back_to_prefer() {
        assert!(matches!(
            encryption_policy_from_str(None),
            bt::EncryptionPolicy::Prefer
        ));
        assert!(matches!(
            encryption_policy_from_str(Some("garbage")),
            bt::EncryptionPolicy::Prefer
        ));
        assert!(matches!(
            encryption_policy_from_str(Some("REQUIRE")),
            bt::EncryptionPolicy::Prefer
        ));
    }

    #[test]
    fn decodes_thunder_magnet_and_html_query_separator() {
        let encoded = base64::engine::general_purpose::STANDARD.encode(
            "AAmagnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&amp;dn=ExampleZZ",
        );
        let uri = decode_thunder_uri(&format!("THUNDER://{encoded}"));
        assert_eq!(
            uri.as_deref(),
            Some("magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&dn=Example")
        );
    }

    #[test]
    fn decodes_thunder_numeric_ampersand_entities_and_trailing_punctuation() {
        let encoded = base64::engine::general_purpose::STANDARD.encode(
            "AAmagnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&#x000026;dn=ExampleZZ",
        );
        assert_eq!(
            decode_thunder_uri(&format!("thunder://{encoded}).")),
            Some(
                "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&dn=Example"
                    .to_string()
            )
        );
    }

    #[test]
    fn decodes_thunder_ampersands_after_existing_query_parameters() {
        let encoded = base64::engine::general_purpose::STANDARD.encode(
            "AAmagnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&tr=udp%3A%2F%2Ftracker.example%3A80%2Fannounce&amp;dn=ExampleZZ",
        );
        assert_eq!(
            decode_thunder_uri(&format!("thunder://{encoded}")),
            Some(
                "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&tr=udp%3A%2F%2Ftracker.example%3A80%2Fannounce&dn=Example"
                    .to_string()
            )
        );
    }

    #[test]
    fn preserves_unknown_thunder_entity_with_nested_ampersand() {
        let encoded = base64::engine::general_purpose::STANDARD
            .encode("AAmagnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&foo&amp;barZZ");
        assert_eq!(
            decode_thunder_uri(&format!("thunder://{encoded}")),
            Some(
                "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&foo&amp;bar"
                    .to_string()
            )
        );
    }

    #[test]
    fn decodes_thunder_payload_with_partial_padding() {
        let uri = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&dn=Examplex";
        let encoded = base64::engine::general_purpose::STANDARD.encode(format!("AA{uri}ZZ"));
        assert!(encoded.ends_with("=="));
        let partial = encoded.strip_suffix('=').unwrap();
        let unpadded = encoded.trim_end_matches('=');

        assert_eq!(
            decode_thunder_uri(&format!("thunder://{partial}")),
            Some(uri.to_string())
        );
        assert_eq!(
            decode_thunder_uri(&format!("thunder://{unpadded}")),
            Some(uri.to_string())
        );
    }

    #[test]
    fn decodes_thunder_payload_with_mixed_base64_alphabets() {
        let uri = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&dn=\u{0BFF}";
        let encoded = base64::engine::general_purpose::STANDARD.encode(format!("AA{uri}ZZ"));
        assert!(encoded.contains('+'));
        assert!(encoded.contains('/'));
        let mixed = encoded.replacen('+', "-", 1);

        assert_eq!(
            decode_thunder_uri(&format!("thunder://{mixed}")),
            Some(uri.to_string())
        );

        let url_safe = encoded.replacen('/', "_", 1);
        assert_eq!(
            decode_thunder_uri(&format!("thunder://{url_safe}")),
            Some(uri.to_string())
        );
    }

    #[test]
    fn rejects_thunder_payload_with_undocumented_trailing_characters() {
        let encoded = base64::engine::general_purpose::STANDARD
            .encode("AAmagnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862ZZ");

        assert_eq!(decode_thunder_uri(&format!("thunder://{encoded}!")), None);
    }

    #[test]
    fn rejects_thunder_payload_without_envelope() {
        let encoded = base64::engine::general_purpose::STANDARD.encode("ABC");
        assert_eq!(decode_thunder_uri(&format!("thunder://{encoded}")), None);
    }
}
