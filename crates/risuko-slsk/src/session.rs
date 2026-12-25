use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use md5::{Digest, Md5};
use risuko_http::{BoxedIo, ProxyConnector};
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{mpsc, oneshot, Notify, Semaphore};
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

use crate::error::SlskError;
use crate::peers::{Browse, LinkOrigin, PeerLink, CODE_SHARE_LIST, CODE_SHARE_LIST_REQUEST};
use crate::shares::SharedIndex;
use crate::types::{
    parse_folder_contents, parse_search_response, RemoteDir, RemoteFile, SearchResponse,
};
use crate::wire::{read_frame, read_frame_max, Reader, Writer, MAX_INIT_FRAME};

pub(crate) const CONNECT_TIMEOUT: Duration = Duration::from_secs(8);
const INDIRECT_TIMEOUT: Duration = Duration::from_secs(25);
const LOGIN_TIMEOUT: Duration = Duration::from_secs(20);
const INIT_TIMEOUT: Duration = Duration::from_secs(10);
const SERVER_WRITE_TIMEOUT: Duration = Duration::from_secs(60);
const PING_EVERY: Duration = Duration::from_secs(120);
const SIGNED_IN_ELSEWHERE: &str = "signed in from another location";
const MAJOR_VERSION: u32 = 177;
const MINOR_VERSION: u32 = 1;
const MAX_QUERY: usize = 256;
const MAX_SEARCH_HITS: usize = 100;
pub(crate) const MAX_PEERS: usize = 256;
const SEARCH_CHANNEL_CAP: usize = 256;
const PARENT_HANDSHAKE: Duration = Duration::from_secs(30);
const PARENT_IDLE: Duration = Duration::from_secs(5 * 60);

pub(crate) const CODE_TRANSFER_REQUEST: u32 = 40;
pub(crate) const CODE_TRANSFER_RESPONSE: u32 = 41;
pub(crate) const CODE_QUEUE_UPLOAD: u32 = 43;
pub(crate) const CODE_PLACE_RESPONSE: u32 = 44;
pub(crate) const CODE_UPLOAD_FAILED: u32 = 46;
pub(crate) const CODE_UPLOAD_DENIED: u32 = 50;
pub(crate) const CODE_PLACE_REQUEST: u32 = 51;

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Clone)]
pub struct SessionConfig {
    pub username: String,
    pub password: String,
    pub server: String,
    pub listen_port: Option<u16>,
    pub proxy: ProxyConnector,
    pub shares: Arc<SharedIndex>,
    pub upload_slots: usize,
    pub max_queued_per_user: usize,
    pub upload_throttle: Option<Arc<risuko_util::limiter::Throttle>>,
    pub browse_timeout: Duration,
}

impl std::fmt::Debug for SessionConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionConfig")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("server", &self.server)
            .field("listen_port", &self.listen_port)
            .finish_non_exhaustive()
    }
}

struct Pending {
    tx: Option<oneshot::Sender<(BoxedIo, Option<IpAddr>)>>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) enum PeerAddr {
    Online(SocketAddr),
    NoPort(IpAddr),
    Offline,
}

pub(crate) enum DlEvent {
    Place(u32),
    Granted { token: u32, size: u64 },
    File { token: u32, stream: BoxedIo },
    Denied(String),
    Failed,
    LinkLost,
}

pub(crate) struct DlSlot {
    pub tx: mpsc::UnboundedSender<DlEvent>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum UploadState {
    Queued(u32),
    Active,
}

#[derive(Debug, Clone)]
pub struct UploadInfo {
    pub username: String,
    pub path: String,
    pub size: u64,
    pub sent: u64,
    pub speed: u64,
    pub state: UploadState,
}

pub(crate) struct QueuedUpload {
    pub user: String,
    pub vpath: String,
    pub size: u64,
    pub real: PathBuf,
    pub link: PeerLink,
}

pub(crate) struct ActiveUpload {
    pub user: String,
    pub vpath: String,
    pub size: u64,
    pub real: PathBuf,
    pub link: PeerLink,
    pub sent: Arc<AtomicU64>,
    pub speed: Arc<AtomicU64>,
    pub cancel: CancellationToken,
}

type FolderWaiter = oneshot::Sender<Result<Vec<RemoteDir>, String>>;

#[derive(Default)]
pub(crate) struct State {
    pub peers: HashMap<String, Vec<PeerLink>>,
    pub peer_ips: HashMap<String, IpAddr>,
    pending: HashMap<u32, Pending>,
    addr_waiters: HashMap<String, Vec<(u64, oneshot::Sender<PeerAddr>)>>,
    pub searches: HashMap<u32, mpsc::Sender<SearchResponse>>,
    pub browses: HashMap<String, Browse>,
    pub folders: HashMap<(String, u32), FolderWaiter>,
    pub downloads: HashMap<(String, String), DlSlot>,
    pub dl_tokens: HashMap<(String, u32), String>,
    pub queue: VecDeque<QueuedUpload>,
    pub active: HashMap<u64, ActiveUpload>,
    pub up_waiters: HashMap<u32, oneshot::Sender<Result<(), String>>>,
}

pub(crate) struct Inner {
    pub cfg: SessionConfig,
    server_tx: mpsc::UnboundedSender<Vec<u8>>,
    public_ip: Option<IpAddr>,
    pub state: Mutex<State>,
    pub closed: CancellationToken,
    close_reason: Mutex<Option<String>>,
    next_token: AtomicU32,
    next_id: AtomicU64,
    pub slots: AtomicUsize,
    pub queue_limit: AtomicUsize,
    pub wake_uploads: Notify,
    pub sharing: AtomicBool,
    pub avg_upload_speed: AtomicU32,
    has_parent: AtomicBool,
    trying_parent: AtomicBool,
    parent_cancel: Mutex<CancellationToken>,
    inbound: Semaphore,
    connect_backs: Arc<Semaphore>,
    listen_error: Mutex<Option<String>>,
    listening_on: Mutex<Option<u16>>,
    pub peer_locks: Mutex<HashMap<String, Weak<tokio::sync::Mutex<()>>>>,
    search_replies: Arc<Semaphore>,
    share_replies: Arc<Semaphore>,
    pub parse_permits: Arc<Semaphore>,
}

struct SessionOwner {
    inner: Arc<Inner>,
}

impl Drop for SessionOwner {
    fn drop(&mut self) {
        self.inner.close_with("shut down");
    }
}

#[derive(Clone)]
pub struct Session {
    owner: Arc<SessionOwner>,
}

impl Session {
    pub(crate) fn inner(&self) -> &Arc<Inner> {
        &self.owner.inner
    }
}

fn ipv4(value: u32) -> IpAddr {
    IpAddr::V4(Ipv4Addr::from(value))
}

fn parse_server_addr(server: &str) -> Result<(String, u16), SlskError> {
    let invalid = || SlskError::Invalid("the server must be host:port".into());
    let (host, port) = server.rsplit_once(':').ok_or_else(invalid)?;
    let port = port
        .parse::<u16>()
        .ok()
        .filter(|p| *p != 0)
        .ok_or_else(invalid)?;
    let host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
        .trim();
    if host.is_empty() || host.contains(['[', ']']) {
        return Err(invalid());
    }
    Ok((host.to_string(), port))
}

struct AddrWaiterGuard {
    inner: Arc<Inner>,
    user: String,
    id: u64,
}

impl Drop for AddrWaiterGuard {
    fn drop(&mut self) {
        let mut state = lock(&self.inner.state);
        if let Some(waiters) = state.addr_waiters.get_mut(&self.user) {
            waiters.retain(|(id, _)| *id != self.id);
            if waiters.is_empty() {
                state.addr_waiters.remove(&self.user);
            }
        }
    }
}

struct FolderWaiterGuard {
    inner: Arc<Inner>,
    key: (String, u32),
}

impl Drop for FolderWaiterGuard {
    fn drop(&mut self) {
        lock(&self.inner.state).folders.remove(&self.key);
    }
}

struct ResetFlag(Arc<AtomicBool>);

impl Drop for ResetFlag {
    fn drop(&mut self) {
        self.0.store(false, Ordering::Release);
    }
}

impl Inner {
    pub fn new_token(&self) -> u32 {
        let step = 1 + (rand::random::<u32>() & 0xff);
        self.next_token.fetch_add(step, Ordering::Relaxed).max(1)
    }

    pub fn new_id(&self) -> u64 {
        self.next_id.fetch_add(1, Ordering::Relaxed)
    }

    pub fn send_server(&self, frame: Vec<u8>) {
        let _ = self.server_tx.send(frame);
    }

    pub fn username(&self) -> &str {
        &self.cfg.username
    }

    pub fn listening_port(&self) -> Option<u16> {
        *lock(&self.listening_on)
    }

    async fn peer_address(self: &Arc<Self>, user: &str) -> Option<PeerAddr> {
        let id = self.new_id();
        let (tx, rx) = oneshot::channel();
        lock(&self.state)
            .addr_waiters
            .entry(user.to_string())
            .or_default()
            .push((id, tx));
        let _guard = AddrWaiterGuard {
            inner: self.clone(),
            user: user.to_string(),
            id,
        };
        self.send_server(Writer::new().str(user).frame32(3));
        timeout(CONNECT_TIMEOUT, rx).await.ok()?.ok()
    }

    fn unreachable(&self, user: &str, reported: Option<IpAddr>, offline: bool) -> SlskError {
        unreachable_error(user, offline, reported, self.public_ip)
    }

    async fn connect_direct(&self, addr: SocketAddr) -> Result<BoxedIo, SlskError> {
        timeout(
            CONNECT_TIMEOUT,
            self.cfg
                .proxy
                .connect_tcp(&addr.ip().to_string(), addr.port()),
        )
        .await
        .map_err(|_| SlskError::Timeout("connecting to peer"))?
        .map_err(|error| SlskError::Io(std::io::Error::other(error.to_string())))
    }

    pub async fn open_connection(
        self: &Arc<Self>,
        user: &str,
        kind: &'static str,
    ) -> Result<(BoxedIo, Option<IpAddr>), SlskError> {
        let can_indirect = self.listening_port().is_some();
        let (mut rx, _guard) = if can_indirect {
            let token = self.new_token();
            let (tx, rx) = oneshot::channel();
            lock(&self.state)
                .pending
                .insert(token, Pending { tx: Some(tx) });
            self.send_server(Writer::new().u32(token).str(user).str(kind).frame32(18));
            (
                Some(rx),
                Some(PendingGuard {
                    inner: self.clone(),
                    token,
                }),
            )
        } else {
            (None, None)
        };
        let reported = OnceLock::new();
        let direct = async {
            let addr = match self.peer_address(user).await {
                Some(PeerAddr::Online(addr)) => {
                    let _ = reported.set(addr.ip());
                    addr
                }
                Some(PeerAddr::NoPort(ip)) => {
                    let _ = reported.set(ip);
                    return Err(self.unreachable(user, Some(ip), false));
                }
                Some(PeerAddr::Offline) => return Err(SlskError::UserOffline(user.to_string())),
                None => return Err(self.unreachable(user, None, false)),
            };
            tracing::debug!("[slsk] the server reports {user} at {addr}");
            let mut stream = self.connect_direct(addr).await?;
            let init = Writer::new()
                .str(self.username())
                .str(kind)
                .u32(0)
                .frame8(1);
            timeout(CONNECT_TIMEOUT, stream.write_all(&init))
                .await
                .map_err(|_| SlskError::Timeout("sending peer greeting"))??;
            Ok::<_, SlskError>((stream, Some(addr.ip())))
        };
        tokio::pin!(direct);
        let deadline = sleep(INDIRECT_TIMEOUT);
        tokio::pin!(deadline);
        let mut direct_done = false;
        let mut indirect_done = rx.is_none();
        loop {
            tokio::select! {
                result = &mut direct, if !direct_done => {
                    direct_done = true;
                    match result {
                        Ok(stream) => return Ok(stream),
                        Err(error @ SlskError::UserOffline(_)) => return Err(error),
                        Err(error) => tracing::debug!("[slsk] dialling {user} failed: {error}"),
                    }
                    if indirect_done {
                        return Err(self.unreachable(user, reported.get().copied(), false));
                    }
                }
                result = async {
                    match &mut rx {
                        Some(rx) => rx.await,
                        None => std::future::pending().await,
                    }
                }, if !indirect_done => {
                    indirect_done = true;
                    if let Ok(stream) = result {
                        return Ok(stream);
                    }
                    tracing::debug!("[slsk] {user} could not connect back");
                    if direct_done {
                        return Err(self.unreachable(user, reported.get().copied(), false));
                    }
                }
                () = &mut deadline => return Err(self.unreachable(user, reported.get().copied(), false)),
                () = self.closed.cancelled() => return Err(SlskError::Disconnected),
            }
        }
    }

    pub fn on_peer_message(
        self: &Arc<Self>,
        user: &str,
        link: &PeerLink,
        code: u32,
        frame: Vec<u8>,
    ) {
        if matches!(code, CODE_SHARE_LIST_REQUEST | 15 | 36) {
            tracing::debug!("[slsk] {user} sent request {code}");
        }
        if code == CODE_SHARE_LIST {
            return self.on_shared_list(user, frame);
        }
        if code == 9 {
            return self.on_search_response(frame);
        }
        if code == 37 {
            return self.on_folder_response(user, frame);
        }
        let payload = &frame[8..];
        let result = match code {
            CODE_SHARE_LIST_REQUEST => {
                self.on_list_request(link);
                Ok(())
            }
            15 => {
                self.on_user_info_request(link);
                Ok(())
            }
            36 => self.on_folder_request(link, payload),
            CODE_TRANSFER_REQUEST => self.on_transfer_request(user, link, payload),
            CODE_TRANSFER_RESPONSE => self.on_transfer_response(payload),
            CODE_QUEUE_UPLOAD => self.on_queue_upload(user, link, payload),
            CODE_PLACE_RESPONSE => self.on_place_response(user, link, payload),
            CODE_UPLOAD_FAILED => self.on_upload_failed(user, link, payload),
            CODE_UPLOAD_DENIED => self.on_upload_denied(user, link, payload),
            CODE_PLACE_REQUEST => self.on_place_request(user, link, payload),
            _ => Ok(()),
        };
        if let Err(error) = result {
            tracing::debug!("[slsk] bad peer message {code} from {user}: {error}");
        }
    }

    fn on_list_request(self: &Arc<Self>, link: &PeerLink) {
        if link.list_in_flight.swap(true, Ordering::AcqRel) {
            return;
        }
        let Ok(permit) = self.share_replies.clone().try_acquire_owned() else {
            link.list_in_flight.store(false, Ordering::Release);
            return;
        };
        let shares = if self.sharing.load(Ordering::Relaxed) {
            self.cfg.shares.clone()
        } else {
            SharedIndex::new()
        };
        let link = link.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _reset = ResetFlag(link.list_in_flight.clone());
            link.send_shared(shares.listing_frame(CODE_SHARE_LIST));
        });
    }

    fn on_user_info_request(&self, link: &PeerLink) {
        let slots = self.slots.load(Ordering::Relaxed);
        let (queued, busy) = {
            let state = lock(&self.state);
            (state.queue.len() as u32, state.active.len())
        };
        let body = Writer::new()
            .str("")
            .bool(false)
            .u32(slots as u32)
            .u32(queued)
            .bool(busy < slots)
            .u32(0);
        link.send(body.frame32(16));
    }

    fn on_search_response(self: &Arc<Self>, frame: Vec<u8>) {
        if lock(&self.state).searches.is_empty() {
            return;
        }
        let Ok(permit) = self.parse_permits.clone().try_acquire_owned() else {
            return;
        };
        let inner = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let Ok(response) = parse_search_response(&frame[8..]) else {
                return;
            };
            if let Some(tx) = lock(&inner.state).searches.get(&response.token) {
                let _ = tx.try_send(response);
            }
        });
    }

    fn on_folder_request(
        self: &Arc<Self>,
        link: &PeerLink,
        payload: &[u8],
    ) -> Result<(), SlskError> {
        let mut reader = Reader::new(payload);
        let token = reader.u32()?;
        let folder = reader.str()?;
        if link.folder_in_flight.swap(true, Ordering::AcqRel) {
            return Ok(());
        }
        let Ok(permit) = self.share_replies.clone().try_acquire_owned() else {
            link.folder_in_flight.store(false, Ordering::Release);
            return Ok(());
        };
        let shares = if self.sharing.load(Ordering::Relaxed) {
            self.cfg.shares.clone()
        } else {
            SharedIndex::new()
        };
        let link = link.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let _reset = ResetFlag(link.folder_in_flight.clone());
            let body = shares.encode_folder(token, &folder);
            link.send(Writer::new().raw(&body).frame32(37));
        });
        Ok(())
    }

    fn on_folder_response(self: &Arc<Self>, user: &str, frame: Vec<u8>) {
        let expecting = lock(&self.state)
            .folders
            .keys()
            .any(|(owner, _)| owner == user);
        if !expecting {
            return;
        }
        let Ok(permit) = self.parse_permits.clone().try_acquire_owned() else {
            return;
        };
        let inner = self.clone();
        let user = user.to_string();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let Ok((token, _, dirs)) = parse_folder_contents(&frame[8..]) else {
                return;
            };
            if let Some(waiter) = lock(&inner.state).folders.remove(&(user, token)) {
                let _ = waiter.send(Ok(dirs));
            }
        });
    }

    fn on_upload_denied(
        &self,
        user: &str,
        link: &PeerLink,
        payload: &[u8],
    ) -> Result<(), SlskError> {
        if !lock(&self.state).peer_matches_verified(user, link.remote_ip) {
            return Ok(());
        }
        let mut reader = Reader::new(payload);
        let path = reader.str()?;
        let reason = reader.str()?;
        self.dl_event(user, &path, DlEvent::Denied(reason));
        Ok(())
    }

    fn on_upload_failed(
        &self,
        user: &str,
        link: &PeerLink,
        payload: &[u8],
    ) -> Result<(), SlskError> {
        if !lock(&self.state).peer_matches_verified(user, link.remote_ip) {
            return Ok(());
        }
        let path = Reader::new(payload).str()?;
        self.dl_event(user, &path, DlEvent::Failed);
        Ok(())
    }

    fn on_place_response(
        &self,
        user: &str,
        link: &PeerLink,
        payload: &[u8],
    ) -> Result<(), SlskError> {
        if !lock(&self.state).peer_matches_verified(user, link.remote_ip) {
            return Ok(());
        }
        let mut reader = Reader::new(payload);
        let path = reader.str()?;
        let place = reader.u32()?;
        self.dl_event(user, &path, DlEvent::Place(place));
        Ok(())
    }

    pub fn dl_event(&self, user: &str, path: &str, event: DlEvent) {
        let state = lock(&self.state);
        let slot = state
            .downloads
            .get(&(user.to_string(), path.to_string()))
            .or_else(|| {
                state
                    .downloads
                    .iter()
                    .find(|((owner, p), _)| owner == user && p.eq_ignore_ascii_case(path))
                    .map(|(_, slot)| slot)
            });
        if let Some(slot) = slot {
            let _ = slot.tx.send(event);
        }
    }

    fn handle_stream(
        self: &Arc<Self>,
        user: String,
        kind: &str,
        stream: BoxedIo,
        origin: LinkOrigin,
        remote_ip: Option<IpAddr>,
    ) {
        match kind {
            "P" => {
                let allowed = {
                    let state = lock(&self.state);
                    let ip_ok = origin != LinkOrigin::Accepted
                        || state.peer_matches_verified(&user, remote_ip);
                    let space = state.peers.len() < MAX_PEERS
                        || state.peers.contains_key(&user)
                        || state.peers.keys().any(|other| !state.in_use(other));
                    ip_ok && space
                };
                if allowed {
                    self.adopt_peer(user, stream, origin, remote_ip);
                }
            }
            "F" => {
                let inner = self.clone();
                tokio::spawn(async move { inner.on_file_stream(user, remote_ip, stream).await });
            }
            _ => {}
        }
    }

    async fn handle_inbound(self: Arc<Self>, mut stream: TcpStream) {
        let Ok(_permit) = self.inbound.try_acquire() else {
            return;
        };
        let remote_ip = stream.peer_addr().ok().map(|addr| addr.ip());
        let init = async {
            let frame = read_frame_max(&mut stream, MAX_INIT_FRAME).await?;
            let mut reader = Reader::new(&frame);
            match reader.u8()? {
                0 => Ok::<_, SlskError>((None, reader.u32()?)),
                1 => {
                    let user = reader.str()?;
                    let kind = reader.str()?;
                    reader.u32()?;
                    Ok((Some((user, kind)), 0))
                }
                _ => Err(SlskError::Malformed("unknown init code")),
            }
        };
        let Ok(Ok((identity, token))) = timeout(INIT_TIMEOUT, init).await else {
            tracing::debug!("[slsk] dropped an incoming connection with no valid greeting");
            return;
        };
        let stream = BoxedIo::new(stream);
        match identity {
            Some((user, kind)) => {
                tracing::debug!("[slsk] {user} connected to us ({kind})");
                self.handle_stream(user, &kind, stream, LinkOrigin::Accepted, remote_ip);
            }
            None => {
                let pending = lock(&self.state)
                    .pending
                    .get_mut(&token)
                    .and_then(|pending| pending.tx.take());
                tracing::debug!(
                    "[slsk] a peer connected back to us, expected: {}",
                    pending.is_some()
                );
                if let Some(tx) = pending {
                    let _ = tx.send((stream, remote_ip));
                }
            }
        }
    }

    async fn on_connect_to_peer(
        self: Arc<Self>,
        user: String,
        kind: String,
        addr: SocketAddr,
        token: u32,
        _permit: tokio::sync::OwnedSemaphorePermit,
    ) {
        if kind != "P" && kind != "F" {
            self.send_server(Writer::new().u32(token).str(&user).frame32(1001));
            return;
        }
        let connected = async {
            let mut stream = self.connect_direct(addr).await?;
            timeout(
                CONNECT_TIMEOUT,
                stream.write_all(&Writer::new().u32(token).frame8(0)),
            )
            .await
            .map_err(|_| SlskError::Timeout("sending firewall pierce"))??;
            Ok::<_, SlskError>(stream)
        };
        tracing::debug!("[slsk] {user} asks us to connect to {addr} ({kind})");
        match connected.await {
            Ok(stream) => self.handle_stream(
                user,
                &kind,
                stream,
                LinkOrigin::ConnectBack,
                Some(addr.ip()),
            ),
            Err(error) => {
                tracing::debug!("[slsk] connecting back to {user} failed: {error}");
                self.send_server(Writer::new().u32(token).str(&user).frame32(1001));
            }
        }
    }

    fn on_search_request(self: &Arc<Self>, user: String, token: u32, query: String) {
        if !self.sharing.load(Ordering::Relaxed)
            || user == self.cfg.username
            || query.len() > MAX_QUERY
        {
            return;
        }
        let Ok(permit) = self.search_replies.clone().try_acquire_owned() else {
            return;
        };
        let inner = self.clone();
        tokio::spawn(async move {
            let _permit = permit;
            let shares = inner.cfg.shares.clone();
            let hits = tokio::task::spawn_blocking(move || shares.search(&query, MAX_SEARCH_HITS))
                .await
                .unwrap_or_default();
            if hits.is_empty() {
                return;
            }
            let Ok(link) = inner.peer_link(&user).await else {
                return;
            };
            let (queued, busy) = {
                let state = lock(&inner.state);
                (state.queue.len() as u32, state.active.len())
            };
            let free = busy < inner.slots.load(Ordering::Relaxed);
            let mut body = Writer::new()
                .str(inner.username())
                .u32(token)
                .u32(hits.len() as u32);
            for hit in &hits {
                body = crate::types::write_file_entry(body, &hit.path, hit.size, &[]);
            }
            let speed = inner.avg_upload_speed.load(Ordering::Relaxed);
            let body = body
                .bool(free)
                .u32(speed)
                .u32(queued)
                .u32(0)
                .u32(0)
                .finish();
            link.send(Writer::new().raw(&crate::wire::compress(&body)).frame32(9));
        });
    }

    async fn serve_listener(self: Arc<Self>, listener: TcpListener) {
        loop {
            tokio::select! {
                accepted = listener.accept() => {
                    let Ok((stream, _)) = accepted else {
                        sleep(Duration::from_millis(200)).await;
                        continue;
                    };
                    let _ = stream.set_nodelay(true);
                    tokio::spawn(self.clone().handle_inbound(stream));
                }
                () = self.closed.cancelled() => return,
            }
        }
    }

    fn on_server_message(self: &Arc<Self>, code: u32, payload: &[u8]) -> Result<(), SlskError> {
        let mut reader = Reader::new(payload);
        match code {
            3 => {
                let user = reader.str()?;
                let ip = reader.u32()?;
                let port = reader.u32()?;
                let addr = if ip == 0 {
                    PeerAddr::Offline
                } else if port != 0 && port <= 65535 {
                    PeerAddr::Online(SocketAddr::new(ipv4(ip), port as u16))
                } else {
                    PeerAddr::NoPort(ipv4(ip))
                };
                let waiters = {
                    let mut state = lock(&self.state);
                    if ip != 0 {
                        state.record_peer_ip(user.clone(), ipv4(ip));
                    }
                    state.addr_waiters.remove(&user).unwrap_or_default()
                };
                for (_, waiter) in waiters {
                    let _ = waiter.send(addr);
                }
            }
            18 => {
                let user = reader.str()?;
                let kind = reader.str()?;
                let ip = reader.u32()?;
                let port = reader.u32()?;
                let token = reader.u32()?;
                if ip == 0 || port == 0 || port > 65535 {
                    self.send_server(Writer::new().u32(token).str(&user).frame32(1001));
                    return Ok(());
                }
                let Ok(permit) = self.connect_backs.clone().try_acquire_owned() else {
                    self.send_server(Writer::new().u32(token).str(&user).frame32(1001));
                    return Ok(());
                };
                let ip_addr = ipv4(ip);
                lock(&self.state).record_peer_ip(user.clone(), ip_addr);
                let addr = SocketAddr::new(ip_addr, port as u16);
                tokio::spawn(
                    self.clone()
                        .on_connect_to_peer(user, kind, addr, token, permit),
                );
            }
            26 => {
                let user = reader.str()?;
                let token = reader.u32()?;
                let query = reader.str()?;
                self.on_search_request(user, token, query);
            }
            41 => self.close_with(SIGNED_IN_ELSEWHERE),
            102 => self.on_possible_parents(payload)?,
            93 => {
                if reader.u8()? == 3 {
                    reader.u32()?;
                    let user = reader.str()?;
                    let token = reader.u32()?;
                    let query = reader.str()?;
                    self.on_search_request(user, token, query);
                }
            }
            1001 => {
                let token = reader.u32()?;
                lock(&self.state).pending.remove(&token);
            }
            _ => {}
        }
        Ok(())
    }

    fn on_possible_parents(self: &Arc<Self>, payload: &[u8]) -> Result<(), SlskError> {
        if !self.sharing.load(Ordering::Relaxed) || self.has_parent.load(Ordering::Relaxed) {
            return Ok(());
        }
        let mut reader = Reader::new(payload);
        let count = reader.count(12)?;
        let mut candidates = Vec::new();
        for _ in 0..count.min(10) {
            reader.str()?;
            let ip = reader.u32()?;
            let port = reader.u32()?;
            if ip != 0 && port != 0 && port <= 65535 {
                candidates.push(SocketAddr::new(ipv4(ip), port as u16));
            }
        }
        if !candidates.is_empty() && !self.trying_parent.swap(true, Ordering::AcqRel) {
            let cancel = lock(&self.parent_cancel).clone();
            tokio::spawn(self.clone().run_parent(candidates, cancel));
        }
        Ok(())
    }

    async fn run_parent(self: Arc<Self>, candidates: Vec<SocketAddr>, cancel: CancellationToken) {
        let mut lost_parent = false;
        for addr in candidates {
            if self.closed.is_cancelled()
                || cancel.is_cancelled()
                || !self.sharing.load(Ordering::Relaxed)
            {
                break;
            }
            let Ok(mut stream) = self.connect_direct(addr).await else {
                continue;
            };
            let init = Writer::new().str(self.username()).str("D").u32(0).frame8(1);
            if !matches!(
                timeout(CONNECT_TIMEOUT, stream.write_all(&init)).await,
                Ok(Ok(()))
            ) {
                continue;
            }
            self.parent_session(&mut stream, &cancel).await;
            if self.has_parent.swap(false, Ordering::AcqRel) {
                lost_parent = true;
                break;
            }
        }
        self.trying_parent.store(false, Ordering::Release);
        if lost_parent
            && !self.closed.is_cancelled()
            && !cancel.is_cancelled()
            && self.sharing.load(Ordering::Relaxed)
        {
            self.announce_root();
        }
    }

    fn announce_root(&self) {
        self.send_server(Writer::new().bool(true).frame32(71));
        self.send_server(Writer::new().u32(0).frame32(126));
        self.send_server(Writer::new().str(self.username()).frame32(127));
    }

    async fn parent_session(self: &Arc<Self>, stream: &mut BoxedIo, cancel: &CancellationToken) {
        loop {
            let wait = if self.has_parent.load(Ordering::Relaxed) {
                PARENT_IDLE
            } else {
                PARENT_HANDSHAKE
            };
            let frame = tokio::select! {
                frame = timeout(wait, read_frame(stream)) => frame,
                () = cancel.cancelled() => return,
                () = self.closed.cancelled() => return,
            };
            let Ok(Ok(frame)) = frame else { return };
            let Some((&code, payload)) = frame.split_first() else {
                continue;
            };
            let mut reader = Reader::new(payload);
            let handled = (|| -> Result<(), SlskError> {
                match code {
                    3 => {
                        reader.u32()?;
                        let user = reader.str()?;
                        let token = reader.u32()?;
                        let query = reader.str()?;
                        self.on_search_request(user, token, query);
                    }
                    4 => {
                        let level = reader.u32()?;
                        if !self.has_parent.swap(true, Ordering::AcqRel) {
                            self.send_server(Writer::new().bool(false).frame32(71));
                        }
                        self.send_server(Writer::new().u32(level.saturating_add(1)).frame32(126));
                    }
                    5 => {
                        let root = reader.str()?;
                        self.send_server(Writer::new().str(&root).frame32(127));
                    }
                    93 if reader.u8()? == 3 => {
                        reader.u32()?;
                        let user = reader.str()?;
                        let token = reader.u32()?;
                        let query = reader.str()?;
                        self.on_search_request(user, token, query);
                    }
                    _ => {}
                }
                Ok(())
            })();
            if handled.is_err() {
                return;
            }
        }
    }

    pub fn close_with(&self, reason: &str) {
        lock(&self.close_reason).get_or_insert_with(|| reason.to_string());
        self.closed.cancel();
        let mut state = lock(&self.state);
        state.searches.clear();
        state.folders.clear();
        state.pending.clear();
        state.addr_waiters.clear();
        state.up_waiters.clear();
        for (_, browse) in state.browses.drain() {
            browse.cancel.cancel();
        }
    }

    pub fn advertise_shares(&self) {
        let counts = self.cfg.shares.counts();
        let (folders, files) = if self.sharing.load(Ordering::Relaxed) {
            (counts.folders, counts.files)
        } else {
            (0, 0)
        };
        self.send_server(Writer::new().u32(folders).u32(files).frame32(35));
    }
}

struct PendingGuard {
    inner: Arc<Inner>,
    token: u32,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        lock(&self.inner.state).pending.remove(&self.token);
    }
}

fn unreachable_error(
    user: &str,
    offline: bool,
    reported: Option<IpAddr>,
    own: Option<IpAddr>,
) -> SlskError {
    let user = user.to_string();
    if offline {
        SlskError::UserOffline(user)
    } else if reported.is_some() && reported == own {
        SlskError::SameNetwork(user)
    } else {
        SlskError::PeerUnreachable(user)
    }
}

fn login_frame(user: &str, password: &str) -> Vec<u8> {
    let mut hasher = Md5::new();
    hasher.update(user.as_bytes());
    hasher.update(password.as_bytes());
    let digest: String = hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Writer::new()
        .str(user)
        .str(password)
        .u32(MAJOR_VERSION)
        .str(&digest)
        .u32(MINOR_VERSION)
        .frame32(1)
}

pub struct SearchStream {
    pub rx: mpsc::Receiver<SearchResponse>,
    token: u32,
    inner: Arc<Inner>,
}

impl SearchStream {
    pub fn token(&self) -> u32 {
        self.token
    }
}

impl Drop for SearchStream {
    fn drop(&mut self) {
        lock(&self.inner.state).searches.remove(&self.token);
    }
}

impl Session {
    pub async fn connect(cfg: SessionConfig) -> Result<Self, SlskError> {
        if cfg.username.trim().is_empty() || cfg.password.is_empty() {
            return Err(SlskError::LoginRejected(
                "missing username or password".into(),
            ));
        }
        let (host, port) = parse_server_addr(&cfg.server)?;
        let mut stream = timeout(CONNECT_TIMEOUT * 2, cfg.proxy.connect_tcp(&host, port))
            .await
            .map_err(|_| SlskError::Timeout("connecting to the Soulseek server"))?
            .map_err(|error| SlskError::Io(std::io::Error::other(error.to_string())))?;
        timeout(
            LOGIN_TIMEOUT,
            stream.write_all(&login_frame(&cfg.username, &cfg.password)),
        )
        .await
        .map_err(|_| SlskError::Timeout("sending the login request"))??;
        let reply = timeout(LOGIN_TIMEOUT, read_frame(&mut stream))
            .await
            .map_err(|_| SlskError::Timeout("waiting for the login reply"))??;
        let mut reader = Reader::new(&reply);
        if reader.u32()? != 1 {
            return Err(SlskError::Malformed("unexpected login reply"));
        }
        if !reader.bool()? {
            let reason = reader.str().unwrap_or_default();
            return Err(SlskError::LoginRejected(reason));
        }
        let public_ip = reader
            .str()
            .and_then(|_| reader.u32())
            .ok()
            .filter(|ip| *ip != 0)
            .map(ipv4);

        let (server_tx, mut server_rx) = mpsc::unbounded_channel::<Vec<u8>>();
        let inner = Arc::new(Inner {
            slots: AtomicUsize::new(cfg.upload_slots.clamp(1, 64)),
            queue_limit: AtomicUsize::new(cfg.max_queued_per_user),
            cfg,
            server_tx,
            public_ip,
            state: Mutex::new(State::default()),
            closed: CancellationToken::new(),
            close_reason: Mutex::new(None),
            next_token: AtomicU32::new(rand::random::<u32>() >> 2),
            next_id: AtomicU64::new(1),
            wake_uploads: Notify::new(),
            sharing: AtomicBool::new(false),
            avg_upload_speed: AtomicU32::new(0),
            has_parent: AtomicBool::new(false),
            trying_parent: AtomicBool::new(false),
            parent_cancel: Mutex::new(CancellationToken::new()),
            inbound: Semaphore::new(128),
            connect_backs: Arc::new(Semaphore::new(64)),
            listen_error: Mutex::new(None),
            listening_on: Mutex::new(None),
            peer_locks: Mutex::new(HashMap::new()),
            search_replies: Arc::new(Semaphore::new(16)),
            share_replies: Arc::new(Semaphore::new(8)),
            parse_permits: Arc::new(Semaphore::new(4)),
        });
        // A caller that stops waiting must not leave a signed in session behind
        let abandoned = inner.closed.clone().drop_guard();
        let sharing = !inner.cfg.shares.is_empty();
        inner.sharing.store(sharing, Ordering::Relaxed);

        let (mut server_reader, mut server_writer) = tokio::io::split(stream);
        let writer_inner = inner.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    frame = server_rx.recv() => {
                        let Some(frame) = frame else { break };
                        if !matches!(
                            timeout(SERVER_WRITE_TIMEOUT, server_writer.write_all(&frame)).await,
                            Ok(Ok(()))
                        ) {
                            writer_inner.close_with("connection to the server was lost");
                            break;
                        }
                    }
                    () = writer_inner.closed.cancelled() => break,
                }
            }
            let _ = server_writer.shutdown().await;
        });
        let reader_inner = inner.clone();
        tokio::spawn(async move {
            loop {
                let frame = tokio::select! {
                    frame = read_frame(&mut server_reader) => frame,
                    () = reader_inner.closed.cancelled() => return,
                };
                let Ok(frame) = frame else {
                    reader_inner.close_with("connection to the server was lost");
                    return;
                };
                if frame.len() < 4 {
                    continue;
                }
                let code = u32::from_le_bytes([frame[0], frame[1], frame[2], frame[3]]);
                if let Err(error) = reader_inner.on_server_message(code, &frame[4..]) {
                    tracing::debug!("[slsk] bad server message {code}: {error}");
                }
            }
        });
        let ping_inner = inner.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    () = sleep(PING_EVERY) => ping_inner.send_server(Writer::new().frame32(32)),
                    () = ping_inner.closed.cancelled() => return,
                }
            }
        });

        let session = Self {
            owner: Arc::new(SessionOwner { inner }),
        };
        session.start_listener().await;
        let inner = session.inner();
        let advertised = (*lock(&inner.listening_on)).unwrap_or(0);
        inner.send_server(Writer::new().u32(u32::from(advertised)).frame32(2));
        inner.send_server(Writer::new().u32(2).frame32(28));
        inner.advertise_shares();
        if sharing {
            inner.announce_root();
        } else {
            inner.send_server(Writer::new().bool(false).frame32(71));
        }
        inner.send_server(Writer::new().bool(false).frame32(100));
        crate::uploads::spawn_scheduler(inner.clone());
        abandoned.disarm();
        Ok(session)
    }

    async fn start_listener(&self) {
        let inner = self.inner();
        let Some(port) = inner.cfg.listen_port else {
            return;
        };
        if inner.cfg.proxy.has_proxy() {
            *lock(&inner.listen_error) =
                Some("not listening while a P2P proxy is configured".into());
            return;
        }
        match TcpListener::bind(("0.0.0.0", port)).await {
            Ok(listener) => {
                *lock(&inner.listening_on) = listener.local_addr().ok().map(|addr| addr.port());
                tokio::spawn(inner.clone().serve_listener(listener));
            }
            Err(error) => {
                *lock(&inner.listen_error) = Some(format!("cannot listen on port {port}: {error}"));
            }
        }
    }

    pub fn username(&self) -> &str {
        &self.inner().cfg.username
    }

    pub fn is_alive(&self) -> bool {
        !self.inner().closed.is_cancelled()
    }

    pub fn signed_in_elsewhere(&self) -> bool {
        self.close_reason().as_deref() == Some(SIGNED_IN_ELSEWHERE)
    }

    pub fn close_reason(&self) -> Option<String> {
        lock(&self.inner().close_reason).clone()
    }

    pub fn listening_port(&self) -> Option<u16> {
        self.inner().listening_port()
    }

    pub fn listen_error(&self) -> Option<String> {
        lock(&self.inner().listen_error).clone()
    }

    pub fn shutdown(&self) {
        self.inner().close_with("shut down");
    }

    pub fn search(&self, query: &str) -> Result<SearchStream, SlskError> {
        let query = query.trim();
        if query.is_empty() || query.len() > MAX_QUERY {
            return Err(SlskError::Invalid(
                "the search needs 1 to 256 characters".into(),
            ));
        }
        if !self.is_alive() {
            return Err(SlskError::Disconnected);
        }
        let inner = self.inner();
        let token = inner.new_token();
        let (tx, rx) = mpsc::channel(SEARCH_CHANNEL_CAP);
        lock(&inner.state).searches.insert(token, tx);
        inner.send_server(Writer::new().u32(token).str(query).frame32(26));
        Ok(SearchStream {
            rx,
            token,
            inner: inner.clone(),
        })
    }

    pub async fn folder_contents(
        &self,
        user: &str,
        folder: &str,
    ) -> Result<Vec<RemoteDir>, SlskError> {
        if !self.is_alive() {
            return Err(SlskError::Disconnected);
        }
        let inner = self.inner();
        let link = inner.peer_link(user).await?;
        let token = inner.new_token();
        let (tx, rx) = oneshot::channel();
        let key = (user.to_string(), token);
        lock(&inner.state).folders.insert(key.clone(), tx);
        let _guard = FolderWaiterGuard {
            inner: inner.clone(),
            key,
        };
        link.send(Writer::new().u32(token).str(folder).frame32(36));
        let reply = tokio::select! {
            biased;
            () = inner.closed.cancelled() => return Err(SlskError::Disconnected),
            () = link.closed.cancelled() => return Err(SlskError::Closed(user.to_string())),
            reply = timeout(Duration::from_secs(45), rx) => reply,
        };
        if reply.is_err() {
            inner.close_link(user, link.id);
        }
        match reply {
            Ok(Ok(result)) => result.map_err(SlskError::Denied),
            Ok(Err(_)) => Err(SlskError::Disconnected),
            Err(_) => Err(SlskError::Timeout("waiting for the folder contents")),
        }
    }

    pub fn set_sharing(&self, enabled: bool) {
        let inner = self.inner();
        let was_enabled = inner.sharing.swap(enabled, Ordering::AcqRel);
        if enabled {
            inner.drop_stale_uploads();
            if !was_enabled && !inner.has_parent.load(Ordering::Relaxed) {
                let fresh = CancellationToken::new();
                let previous = std::mem::replace(&mut *lock(&inner.parent_cancel), fresh);
                previous.cancel();
                inner.announce_root();
            }
        } else {
            inner.drop_all_uploads();
            let fresh = CancellationToken::new();
            let previous = std::mem::replace(&mut *lock(&inner.parent_cancel), fresh);
            previous.cancel();
            inner.has_parent.store(false, Ordering::Release);
            inner.send_server(Writer::new().bool(false).frame32(71));
        }
        inner.advertise_shares();
    }

    pub fn shares_changed(&self) {
        let inner = self.inner();
        inner.drop_stale_uploads();
        inner.advertise_shares();
    }

    pub fn set_max_queued_per_user(&self, limit: usize) {
        self.inner().queue_limit.store(limit, Ordering::Relaxed);
    }

    pub fn set_upload_slots(&self, slots: usize) {
        let inner = self.inner();
        inner.slots.store(slots.clamp(1, 64), Ordering::Relaxed);
        inner.wake_uploads.notify_one();
    }
}

pub fn flatten(dirs: &[RemoteDir]) -> Vec<RemoteFile> {
    dirs.iter()
        .flat_map(|dir| dir.files.iter().cloned())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_peer_on_our_own_public_address_is_explained() {
        let home = Some(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 7)));
        let away = Some(IpAddr::V4(Ipv4Addr::new(198, 51, 100, 9)));
        assert!(matches!(
            unreachable_error("a", false, home, home),
            SlskError::SameNetwork(_)
        ));
        assert!(matches!(
            unreachable_error("a", false, away, home),
            SlskError::PeerUnreachable(_)
        ));
        assert!(matches!(
            unreachable_error("a", false, None, None),
            SlskError::PeerUnreachable(_)
        ));
        assert!(matches!(
            unreachable_error("a", true, home, home),
            SlskError::UserOffline(_)
        ));
    }

    #[test]
    fn server_address_parses_ipv4_hostnames_and_ipv6_literals() {
        assert_eq!(
            parse_server_addr("server.slsknet.org:2242").unwrap(),
            ("server.slsknet.org".into(), 2242)
        );
        assert_eq!(
            parse_server_addr("[::1]:2242").unwrap(),
            ("::1".into(), 2242)
        );
        assert!(parse_server_addr(":2242").is_err());
        assert!(parse_server_addr("host:0").is_err());
        assert!(parse_server_addr("host").is_err());
    }

    #[test]
    fn login_frame_carries_the_md5_of_user_and_password() {
        let frame = login_frame("username", "password");
        let digest = "d51c9a7e9353746a6020f9602d452929";
        assert!(frame.windows(digest.len()).any(|w| w == digest.as_bytes()));
        assert_eq!(&frame[4..8], &1u32.to_le_bytes());
    }

    #[test]
    fn ip_addresses_use_the_server_byte_order() {
        let wire = u32::from_le_bytes([1, 0, 0, 127]);
        assert_eq!(ipv4(wire), IpAddr::V4(Ipv4Addr::new(127, 0, 0, 1)));
    }

    #[test]
    fn debug_output_never_contains_the_password() {
        let cfg = SessionConfig {
            username: "u".into(),
            password: "hunter2".into(),
            server: "s:1".into(),
            listen_port: None,
            proxy: ProxyConnector::direct(),
            shares: SharedIndex::new(),
            upload_slots: 1,
            max_queued_per_user: 1,
            upload_throttle: None,
            browse_timeout: Duration::from_secs(1),
        };
        assert!(!format!("{cfg:?}").contains("hunter2"));
    }
}
