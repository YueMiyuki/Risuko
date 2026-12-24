use std::{
    collections::{HashMap, HashSet},
    ffi::{OsStr, OsString},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, LazyLock, Mutex,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result};
use iroh::{
    address_lookup::MemoryLookup,
    endpoint::{presets, QuicTransportConfig, TransportAddrUsage, VarInt},
    protocol::Router,
    Endpoint, EndpointId, RelayMode,
};
use iroh_blobs::{
    api::{
        blobs::{AddPathOptions, Blobs, ExportMode, ExportOptions, ImportMode},
        downloader::{DownloadProgressItem, Shuffled},
        Store,
    },
    format::collection::Collection,
    provider::events::{
        ConnectMode, EventMask, EventSender, ProviderMessage, RequestMode, RequestUpdate,
    },
    store::fs::FsStore,
    ticket::BlobTicket,
    BlobFormat, BlobsProtocol, Hash, HashAndFormat,
};
use n0_future::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc::UnboundedSender;

struct SendProgressTracker {
    total: u64,
    finished: u64,
    current_end: u64,
    last_emit: Instant,
}

impl SendProgressTracker {
    fn transferred(&self) -> u64 {
        (self.finished + self.current_end).min(self.total)
    }
}

fn watch_send_request(
    mut rx: irpc::channel::mpsc::Receiver<RequestUpdate>,
    metadata_blobs: u64,
    id: String,
    events: UnboundedSender<ShareEnvelope>,
    stop: Arc<AtomicBool>,
    tracker: Arc<Mutex<SendProgressTracker>>,
) {
    let (mut metadata_bytes, mut sent, mut blob_size) = (0, 0, 0);
    tokio::spawn(async move {
        while let Ok(Some(update)) = rx.recv().await {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let emit = {
                let mut state = tracker.lock().unwrap();
                let mut force = false;
                match update {
                    RequestUpdate::Started(blob) => {
                        sent += std::mem::take(&mut blob_size);
                        if blob.index < metadata_blobs {
                            metadata_bytes += blob.size;
                        } else {
                            blob_size = blob.size;
                        }
                        state.current_end = sent;
                    }
                    RequestUpdate::Progress(progress) => {
                        state.current_end = sent + progress.end_offset.min(blob_size);
                    }
                    RequestUpdate::Completed(done) => {
                        state.finished +=
                            done.stats.payload_bytes_sent.saturating_sub(metadata_bytes);
                        state.current_end = 0;
                        force = true;
                    }
                    RequestUpdate::Aborted(_) => break,
                }
                let now = Instant::now();
                if force || now.duration_since(state.last_emit) >= PROGRESS_EMIT_INTERVAL {
                    state.last_emit = now;
                    Some((state.transferred(), state.total))
                } else {
                    None
                }
            };
            if let Some((transferred, total)) = emit {
                let _ = events.send(ShareEnvelope {
                    id: id.clone(),
                    event: ShareEvent::Progress { transferred, total },
                });
            }
        }
    });
}

fn begin_send_transfer(
    events: &UnboundedSender<ShareEnvelope>,
    id: &str,
    peer: Option<EndpointId>,
    endpoint: Endpoint,
    transferring: &mut bool,
    path_task: &mut Option<tokio::task::JoinHandle<()>>,
    stop: Arc<AtomicBool>,
) {
    if *transferring {
        return;
    }
    *transferring = true;
    let _ = events.send(ShareEnvelope {
        id: id.to_string(),
        event: ShareEvent::Connected,
    });
    if let Some(remote) = peer {
        *path_task = Some(spawn_path_poll(
            endpoint,
            remote,
            id.to_string(),
            events.clone(),
            stop,
        ));
    }
}

const PATH_POLL_INTERVAL: Duration = Duration::from_millis(700);
const ONLINE_TIMEOUT: Duration = Duration::from_secs(6);
const WARMUP_TIMEOUT: Duration = Duration::from_secs(30);
const PROGRESS_EMIT_INTERVAL: Duration = Duration::from_millis(100);
const RECEIVE_WINDOW: u32 = 4 << 20;
const FLUSH_JOBS: usize = 32;

#[cfg(not(test))]
fn endpoint_builder() -> iroh::endpoint::Builder {
    Endpoint::builder(presets::Minimal).relay_mode(RelayMode::Default)
}

#[cfg(test)]
fn endpoint_builder() -> iroh::endpoint::Builder {
    Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
        .clear_ip_transports()
        .bind_addr("127.0.0.1:0")
        .expect("loopback bind address")
}

async fn bind_endpoint() -> Result<Endpoint> {
    endpoint_builder()
        .bind()
        .await
        .context("failed to bind endpoint")
}

fn receive_endpoint_builder() -> iroh::endpoint::Builder {
    let transport = QuicTransportConfig::builder()
        .stream_receive_window(VarInt::from_u32(RECEIVE_WINDOW))
        .receive_window(VarInt::from_u32(RECEIVE_WINDOW * 2))
        .max_concurrent_bidi_streams(VarInt::from_u32(0))
        .max_concurrent_uni_streams(VarInt::from_u32(0))
        .build();
    endpoint_builder().transport_config(transport)
}

fn spawn_online_warmup(endpoint: Endpoint) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let _ = tokio::time::timeout(WARMUP_TIMEOUT, endpoint.online()).await;
    })
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileMeta {
    pub name: String,
    pub size: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PathKind {
    Direct,
    Relay,
    Mixed,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "lowercase")]
pub enum ShareEvent {
    Connected,
    Path { path: PathKind },
    Progress { transferred: u64, total: u64 },
    Completed,
    Terminated,
    Error { message: String },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShareEnvelope {
    pub id: String,
    #[serde(flatten)]
    pub event: ShareEvent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SendInfo {
    pub ticket: String,
    pub files: Vec<FileMeta>,
}

const SEND_CANCELLED: &str = "Share cancelled";

static SEND_STORE_COUNTER: AtomicU64 = AtomicU64::new(0);

fn unique_send_blobs_dir(data_dir: &Path, id: &str) -> (u64, PathBuf) {
    let generation = SEND_STORE_COUNTER.fetch_add(1, Ordering::Relaxed);
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    let pid = std::process::id();
    (
        generation,
        data_dir.join(format!("send-{id}-{pid}-{nonce:x}-{generation}")),
    )
}

struct ActiveTransfer {
    generation: u64,
    _router: Router,
    store: Store,
    blobs_dir: PathBuf,
    stop: Arc<AtomicBool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

async fn shutdown_store(store: Store) {
    let _ = store.wait_idle().await;
    let _ = store.shutdown().await;
}

async fn remove_dir_all_retrying(path: &Path) {
    for attempt in 0..40 {
        match tokio::fs::remove_dir_all(path).await {
            Ok(()) => return,
            Err(err) if err.kind() == io::ErrorKind::NotFound => return,
            Err(_) if attempt + 1 < 40 => {
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            Err(_) => return,
        }
    }
}

impl ActiveTransfer {
    async fn shutdown(self) {
        self.stop.store(true, Ordering::Relaxed);
        for task in self.tasks {
            task.abort();
        }
        self._router.shutdown().await.ok();
        shutdown_store(self.store).await;
        remove_dir_all_retrying(&self.blobs_dir).await;
    }
}

struct CancelSignal {
    stopped: Arc<AtomicBool>,
    notify: tokio::sync::Notify,
}

impl CancelSignal {
    fn new() -> Self {
        Self {
            stopped: Arc::new(AtomicBool::new(false)),
            notify: tokio::sync::Notify::new(),
        }
    }

    fn cancel(&self) {
        self.stopped.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    fn is_cancelled(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    fn flag(&self) -> Arc<AtomicBool> {
        self.stopped.clone()
    }

    async fn cancelled(&self) {
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_cancelled() {
            return;
        }
        notified.await;
    }
}

struct ReceiveHandle {
    cancel: Arc<CancelSignal>,
    done: tokio::sync::watch::Receiver<bool>,
}

struct ReceiveFinishGuard {
    receives: Arc<Mutex<HashMap<String, ReceiveHandle>>>,
    id: String,
    done: tokio::sync::watch::Sender<bool>,
}

impl Drop for ReceiveFinishGuard {
    fn drop(&mut self) {
        self.receives.lock().unwrap().remove(&self.id);
        let _ = self.done.send(true);
    }
}

type PreparingMap = Arc<Mutex<HashMap<String, (u64, Arc<CancelSignal>)>>>;

struct PrepareGuard {
    preparing: PreparingMap,
    id: String,
    generation: u64,
    cancel: Arc<CancelSignal>,
}

impl Drop for PrepareGuard {
    fn drop(&mut self) {
        self.cancel.cancel();
        let mut guard = self.preparing.lock().unwrap();
        if guard
            .get(&self.id)
            .is_some_and(|(gen, _)| *gen == self.generation)
        {
            guard.remove(&self.id);
        }
    }
}

async fn close_endpoint_task(
    cancel: &CancelSignal,
    endpoint_task: tokio::task::JoinHandle<Result<Endpoint>>,
) {
    cancel.cancel();
    if let Ok(Ok(endpoint)) = endpoint_task.await {
        endpoint.close().await;
    }
}

fn stale_dirs(data_dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(data_dir) else {
        return Vec::new();
    };
    read.flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            (name.starts_with("send-") || name.starts_with("recv-"))
                && entry.file_type().is_ok_and(|t| t.is_dir())
        })
        .map(|entry| entry.path())
        .collect()
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl AbortOnDrop {
    fn abort(&self) {
        self.0.abort();
    }
}

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

async fn import_selection(
    store: &Store,
    paths: Vec<PathBuf>,
) -> Result<(Vec<FileMeta>, Hash, BlobFormat)> {
    let (entries, has_dir) = tokio::task::spawn_blocking(move || {
        let mut entries: Vec<(String, PathBuf, u64)> = Vec::new();
        let mut has_dir = false;
        for path in &paths {
            let abs = std::path::absolute(path)?;
            let meta = std::fs::metadata(&abs).context("failed to stat selection")?;
            if meta.is_dir() {
                has_dir = true;
                collect_dir(&abs, &file_name(&abs), &mut entries)?;
            } else {
                entries.push((file_name(&abs), abs, meta.len()));
            }
        }
        anyhow::Ok((entries, has_dir))
    })
    .await??;
    anyhow::ensure!(!entries.is_empty(), "no files to send");

    let files: Vec<FileMeta> = entries
        .iter()
        .map(|(name, _, size)| FileMeta {
            name: name.clone(),
            size: *size,
        })
        .collect();

    let import_opts = |path: PathBuf| AddPathOptions {
        path,
        mode: ImportMode::TryReference,
        format: BlobFormat::Raw,
    };

    let (ticket_hash, ticket_format) = if entries.len() == 1 && !has_dir {
        let tag = store
            .blobs()
            .add_path_with_opts(import_opts(entries[0].1.clone()))
            .await?;
        (tag.hash, tag.format)
    } else {
        let limit = std::thread::available_parallelism().map_or(4, |n| n.get());
        let semaphore = Arc::new(tokio::sync::Semaphore::new(limit));
        let mut imports = tokio::task::JoinSet::new();
        for (idx, (_, abs, _)) in entries.iter().enumerate() {
            let store = store.clone();
            let semaphore = semaphore.clone();
            let opts = import_opts(abs.clone());
            imports.spawn(async move {
                let _permit = semaphore.acquire_owned().await?;
                let tag = store.blobs().add_path_with_opts(opts).await?;
                anyhow::Ok((idx, tag.hash))
            });
        }
        let mut hashes: Vec<Option<Hash>> = vec![None; entries.len()];
        while let Some(joined) = imports.join_next().await {
            let (idx, hash) = joined??;
            hashes[idx] = Some(hash);
        }
        let mut items: Vec<(String, Hash)> = Vec::with_capacity(entries.len());
        for ((name, _, _), hash) in entries.iter().zip(hashes) {
            items.push((name.clone(), hash.context("file import did not finish")?));
        }
        let collection = Collection::from_iter(items);
        let tt = collection.store(store).await?;
        store.tags().create(tt.hash_and_format()).await?;
        (tt.hash(), BlobFormat::HashSeq)
    };

    Ok((files, ticket_hash, ticket_format))
}

pub struct ShareManager {
    data_dir: PathBuf,
    events: UnboundedSender<ShareEnvelope>,
    active: Arc<Mutex<HashMap<String, ActiveTransfer>>>,
    receives: Arc<Mutex<HashMap<String, ReceiveHandle>>>,
    preparing: PreparingMap,
}

impl ShareManager {
    pub fn new(data_dir: PathBuf, events: UnboundedSender<ShareEnvelope>) -> Self {
        let stale = stale_dirs(&data_dir);
        let stale_records = staging_record_files(&data_dir);
        if !stale.is_empty() || !stale_records.is_empty() {
            std::thread::spawn(move || {
                for dir in stale {
                    let _ = std::fs::remove_dir_all(dir);
                }
                for record in stale_records {
                    reclaim_abandoned_staging_record(&record);
                }
            });
        }
        Self {
            data_dir,
            events,
            active: Arc::new(Mutex::new(HashMap::new())),
            receives: Arc::new(Mutex::new(HashMap::new())),
            preparing: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn start_send(&self, id: String, paths: Vec<PathBuf>) -> Result<SendInfo> {
        self.start_send_with(id, paths, bind_endpoint).await
    }

    async fn start_send_with<F, Fut>(
        &self,
        id: String,
        paths: Vec<PathBuf>,
        bind: F,
    ) -> Result<SendInfo>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<Endpoint>> + Send + 'static,
    {
        anyhow::ensure!(is_valid_transfer_id(&id), "invalid transfer id");
        anyhow::ensure!(!paths.is_empty(), "no files selected");
        let (generation, blobs_dir) = unique_send_blobs_dir(&self.data_dir, &id);
        let cancel = Arc::new(CancelSignal::new());
        if let Some((_, prev)) = self
            .preparing
            .lock()
            .unwrap()
            .insert(id.clone(), (generation, cancel.clone()))
        {
            prev.cancel();
        }
        let prepare_guard = PrepareGuard {
            preparing: self.preparing.clone(),
            id: id.clone(),
            generation,
            cancel: cancel.clone(),
        };
        let result = self
            .start_send_inner(id, paths, generation, blobs_dir.clone(), cancel, bind)
            .await;
        drop(prepare_guard);
        if result.is_err() {
            remove_dir_all_retrying(&blobs_dir).await;
        }
        result
    }

    async fn start_send_inner<F, Fut>(
        &self,
        id: String,
        paths: Vec<PathBuf>,
        generation: u64,
        blobs_dir: PathBuf,
        cancel: Arc<CancelSignal>,
        bind: F,
    ) -> Result<SendInfo>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<Endpoint>> + Send + 'static,
    {
        let endpoint_cancel = cancel.clone();
        let endpoint_task = tokio::spawn(async move {
            let endpoint = bind().await?;
            tokio::select! {
                _ = endpoint_cancel.cancelled() => {}
                _ = tokio::time::timeout(ONLINE_TIMEOUT, endpoint.online()) => {}
            }
            anyhow::Ok(endpoint)
        });

        tokio::fs::create_dir_all(&blobs_dir).await.ok();

        let mask = EventMask {
            connected: ConnectMode::Notify,
            get: RequestMode::NotifyLog,
            get_many: RequestMode::NotifyLog,
            ..EventMask::DEFAULT
        };
        let (event_tx, mut event_rx) = EventSender::channel(64, mask);

        let store: Store = match FsStore::load(&blobs_dir).await {
            Ok(store) => store.into(),
            Err(err) => {
                close_endpoint_task(&cancel, endpoint_task).await;
                return Err(err).context("failed to open blob store");
            }
        };

        let imported = tokio::select! {
            biased;
            _ = cancel.cancelled() => Err(anyhow::anyhow!(SEND_CANCELLED)),
            res = import_selection(&store, paths) => res,
        };
        let (files, ticket_hash, ticket_format) = match imported {
            Ok(imported) => imported,
            Err(err) => {
                close_endpoint_task(&cancel, endpoint_task).await;
                shutdown_store(store).await;
                return Err(err);
            }
        };

        let endpoint = match endpoint_task.await {
            Ok(Ok(endpoint)) => endpoint,
            Ok(Err(err)) => {
                shutdown_store(store).await;
                return Err(err);
            }
            Err(err) => {
                shutdown_store(store).await;
                return Err(err.into());
            }
        };
        let addr = endpoint.addr();

        let blobs = BlobsProtocol::new(&store, Some(event_tx));
        let router = Router::builder(endpoint)
            .accept(iroh_blobs::ALPN, blobs)
            .spawn();

        let ticket = BlobTicket::new(addr, ticket_hash, ticket_format).to_string();

        let stop = Arc::new(AtomicBool::new(false));

        let events = self.events.clone();
        let active = self.active.clone();
        let endpoint_for_events = router.endpoint().clone();
        let id_for_events = id.clone();
        let stop_for_events = stop.clone();
        let total_bytes: u64 = files.iter().map(|f| f.size).sum();
        let progress_tracker = Arc::new(Mutex::new(SendProgressTracker {
            total: total_bytes,
            finished: 0,
            current_end: 0,
            last_emit: Instant::now(),
        }));
        // a collection is sent as its hash list and name list, then the files
        let metadata_blobs = match ticket_format {
            BlobFormat::HashSeq => 2,
            BlobFormat::Raw => 0,
        };
        let event_task = tokio::spawn(async move {
            let mut peer: Option<EndpointId> = None;
            let mut transferring = false;
            let mut completed = false;
            let mut finished = false;
            let mut path_task: Option<tokio::task::JoinHandle<()>> = None;

            while let Some(msg) = event_rx.recv().await {
                if stop_for_events.load(Ordering::Relaxed) {
                    break;
                }
                match msg {
                    ProviderMessage::ClientConnected(m) => {
                        peer = m.endpoint_id;
                    }
                    ProviderMessage::ClientConnectedNotify(m) => {
                        peer = m.endpoint_id;
                    }
                    ProviderMessage::GetRequestReceivedNotify(m) => {
                        begin_send_transfer(
                            &events,
                            &id_for_events,
                            peer,
                            endpoint_for_events.clone(),
                            &mut transferring,
                            &mut path_task,
                            stop_for_events.clone(),
                        );
                        watch_send_request(
                            m.rx,
                            metadata_blobs,
                            id_for_events.clone(),
                            events.clone(),
                            stop_for_events.clone(),
                            progress_tracker.clone(),
                        );
                    }
                    ProviderMessage::GetManyRequestReceivedNotify(m) => {
                        begin_send_transfer(
                            &events,
                            &id_for_events,
                            peer,
                            endpoint_for_events.clone(),
                            &mut transferring,
                            &mut path_task,
                            stop_for_events.clone(),
                        );
                        watch_send_request(
                            m.rx,
                            0,
                            id_for_events.clone(),
                            events.clone(),
                            stop_for_events.clone(),
                            progress_tracker.clone(),
                        );
                    }
                    ProviderMessage::ConnectionClosed(_) if transferring && !completed => {
                        completed = true;
                        if stop_for_events.load(Ordering::Relaxed) {
                        } else {
                            let transferred = progress_tracker.lock().unwrap().transferred();
                            if total_bytes == 0 || transferred >= total_bytes {
                                let _ = events.send(ShareEnvelope {
                                    id: id_for_events.clone(),
                                    event: ShareEvent::Progress {
                                        transferred: total_bytes,
                                        total: total_bytes,
                                    },
                                });
                                let _ = events.send(ShareEnvelope {
                                    id: id_for_events.clone(),
                                    event: ShareEvent::Completed,
                                });
                                finished = true;
                            } else {
                                let _ = events.send(ShareEnvelope {
                                    id: id_for_events.clone(),
                                    event: ShareEvent::Terminated,
                                });
                                finished = true;
                            }
                        }
                    }
                    _ => {}
                }
                if finished {
                    break;
                }
            }

            if let Some(t) = path_task {
                t.abort();
            }
            if finished {
                let transfer = {
                    let mut guard = active.lock().unwrap();
                    if guard
                        .get(&id_for_events)
                        .is_some_and(|t| t.generation == generation)
                    {
                        guard.remove(&id_for_events)
                    } else {
                        None
                    }
                };
                if let Some(transfer) = transfer {
                    tokio::spawn(transfer.shutdown());
                }
            }
        });

        let transfer = ActiveTransfer {
            generation,
            _router: router,
            store,
            blobs_dir,
            stop,
            tasks: vec![event_task],
        };
        let prev = {
            let mut active = self.active.lock().unwrap();
            // cancel() signals before it takes this lock, so one of the two sees the transfer
            if cancel.is_cancelled() {
                Err(transfer)
            } else {
                Ok(active.insert(id, transfer))
            }
        };
        let prev = match prev {
            Ok(prev) => prev,
            Err(transfer) => {
                transfer.shutdown().await;
                anyhow::bail!(SEND_CANCELLED);
            }
        };
        if let Some(prev) = prev {
            tokio::spawn(prev.shutdown());
        }

        Ok(SendInfo { ticket, files })
    }

    pub fn start_receive(
        &self,
        id: String,
        ticket: String,
        dest_dir: PathBuf,
        files: Vec<FileMeta>,
    ) -> Result<()> {
        anyhow::ensure!(is_valid_transfer_id(&id), "invalid transfer id");
        let blobs_dir = self.data_dir.join(format!("recv-{id}"));
        let cancel = Arc::new(CancelSignal::new());
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        let events = self.events.clone();
        let receives = self.receives.clone();

        {
            let mut guard = self.receives.lock().unwrap();
            if guard.contains_key(&id) {
                anyhow::bail!("transfer id already active");
            }
            guard.insert(
                id.clone(),
                ReceiveHandle {
                    cancel: cancel.clone(),
                    done: done_rx,
                },
            );
        }

        let cancel_for_task = cancel.clone();
        let cancel_for_check = cancel;
        let id_for_task = id;
        let dir_for_task = blobs_dir;
        let data_dir_for_task = self.data_dir.clone();

        tokio::spawn(async move {
            let _finish = ReceiveFinishGuard {
                receives,
                id: id_for_task.clone(),
                done: done_tx,
            };
            let result = run_receive(
                &data_dir_for_task,
                &dir_for_task,
                &ticket,
                &dest_dir,
                &files,
                &id_for_task,
                &events,
                cancel_for_task,
            )
            .await;

            remove_dir_all_retrying(&dir_for_task).await;

            match result {
                Ok(()) => {
                    let _ = events.send(ShareEnvelope {
                        id: id_for_task.clone(),
                        event: ShareEvent::Completed,
                    });
                }
                Err(err) => {
                    let message = err.to_string();
                    if !cancel_for_check.is_cancelled() && message != "cancelled" {
                        let _ = events.send(ShareEnvelope {
                            id: id_for_task.clone(),
                            event: ShareEvent::Error { message },
                        });
                    }
                }
            }
        });
        Ok(())
    }

    pub async fn cancel(&self, id: &str) {
        if let Some((_, signal)) = self.preparing.lock().unwrap().get(id) {
            signal.cancel();
        }
        let transfer = self.active.lock().unwrap().remove(id);
        if let Some(transfer) = transfer {
            transfer.shutdown().await;
        }
        let recv = {
            let guard = self.receives.lock().unwrap();
            guard
                .get(id)
                .map(|handle| (handle.cancel.clone(), handle.done.clone()))
        };
        if let Some((cancel, mut done)) = recv {
            cancel.cancel();
            let _ = done.wait_for(|&finished| finished).await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_receive(
    data_dir: &Path,
    blobs_dir: &Path,
    ticket_str: &str,
    dest_dir: &Path,
    files: &[FileMeta],
    id: &str,
    events: &UnboundedSender<ShareEnvelope>,
    cancel: Arc<CancelSignal>,
) -> Result<()> {
    if cancel.is_cancelled() {
        anyhow::bail!("cancelled");
    }
    tokio::fs::create_dir_all(dest_dir).await.ok();
    tokio::fs::create_dir_all(blobs_dir).await.ok();

    let ticket: BlobTicket = ticket_str.parse().context("invalid share ticket")?;
    let provider = ticket.addr().id;
    let hash = ticket.hash();
    let format = ticket.format();
    let total: u64 = files.iter().map(|f| f.size).sum();
    let limit = announced_limit(files);

    let announced_targets: Vec<PathBuf> = if files.is_empty() {
        vec![dest_dir.join("risuko-received")]
    } else {
        files
            .iter()
            .map(|f| dest_dir.join(sanitize_rel_path(&f.name)))
            .collect()
    };
    let (preflight_stage, _) =
        StagingPool::create_for_targets(dest_dir, id, &announced_targets, Some(data_dir)).await?;
    preflight_stage.cleanup().await;
    if cancel.is_cancelled() {
        anyhow::bail!("cancelled");
    }

    let store: Store = tokio::select! {
        biased;
        _ = cancel.cancelled() => anyhow::bail!("cancelled"),
        res = FsStore::load(blobs_dir) => res.context("failed to open blob store")?.into(),
    };

    let lookup = MemoryLookup::new();
    lookup.add_endpoint_info(ticket.addr().clone());
    let endpoint = tokio::select! {
        biased;
        _ = cancel.cancelled() => {
            shutdown_store(store).await;
            anyhow::bail!("cancelled");
        }
        res = receive_endpoint_builder().address_lookup(lookup).bind() => match res {
            Ok(endpoint) => endpoint,
            Err(err) => {
                shutdown_store(store).await;
                return Err(err).context("failed to bind endpoint");
            }
        }
    };
    let _warmup = AbortOnDrop(spawn_online_warmup(endpoint.clone()));

    let path_handle = AbortOnDrop(spawn_path_poll(
        endpoint.clone(),
        provider,
        id.to_string(),
        events.clone(),
        cancel.flag(),
    ));

    let _ = events.send(ShareEnvelope {
        id: id.to_string(),
        event: ShareEvent::Connected,
    });

    let request = match format {
        BlobFormat::Raw => HashAndFormat::raw(hash),
        _ => HashAndFormat::hash_seq(hash),
    };

    let downloader = store.downloader(&endpoint);
    let download_result: Result<()> = async {
        let mut stream = tokio::select! {
            biased;
            _ = cancel.cancelled() => anyhow::bail!("cancelled"),
            res = downloader.download(request, Shuffled::new(vec![provider])).stream() => res?,
        };

        let mut last_emit: Option<Instant> = None;
        loop {
            let item = tokio::select! {
                biased;
                _ = cancel.cancelled() => anyhow::bail!("cancelled"),
                item = stream.next() => item,
            };
            let Some(item) = item else {
                break;
            };
            if cancel.is_cancelled() {
                anyhow::bail!("cancelled");
            }
            match item {
                DownloadProgressItem::Progress(offset) => {
                    if exceeds_announced(offset, limit) {
                        anyhow::bail!("sender sent more data than it announced");
                    }
                    emit_receive_progress(events, id, &mut last_emit, offset, total, false);
                }
                DownloadProgressItem::Error(err) => {
                    anyhow::bail!("download failed: {err}");
                }
                DownloadProgressItem::DownloadError => {
                    anyhow::bail!("download failed");
                }
                _ => {}
            }
        }
        emit_receive_progress(events, id, &mut last_emit, total, total, true);
        Ok(())
    }
    .await;
    path_handle.abort();
    drop(_warmup);
    endpoint.close().await;
    let _ = downloader.wait_idle().await;
    drop(downloader);
    if let Err(err) = download_result {
        shutdown_store(store).await;
        return Err(err);
    }

    if cancel.is_cancelled() {
        shutdown_store(store).await;
        anyhow::bail!("cancelled");
    }

    let mut expected_by_rel: HashMap<PathBuf, Vec<u64>> = HashMap::new();
    for meta in files {
        expected_by_rel
            .entry(sanitize_rel_path(&meta.name))
            .or_default()
            .push(meta.size);
    }
    let planned: Vec<(Hash, PathBuf, PathBuf)> = match format {
        BlobFormat::Raw => {
            let name = files.first().map(|f| f.name.as_str()).unwrap_or("");
            let rel = sanitize_rel_path(name);
            vec![(hash, dest_dir.join(&rel), rel)]
        }
        _ => {
            let collection = tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    shutdown_store(store).await;
                    anyhow::bail!("cancelled");
                }
                res = Collection::load(hash, &store) => match res {
                    Ok(collection) => collection,
                    Err(err) => {
                        shutdown_store(store).await;
                        return Err(err.into());
                    }
                }
            };
            if !files.is_empty() && collection.len() != files.len() {
                shutdown_store(store).await;
                anyhow::bail!("received collection entry count does not match announced files");
            }
            let mut remaining_counts: HashMap<PathBuf, usize> = expected_by_rel
                .iter()
                .map(|(rel, sizes)| (rel.clone(), sizes.len()))
                .collect();
            let mut out = Vec::with_capacity(collection.len());
            for (name, child) in collection.iter() {
                let rel = sanitize_rel_path(name);
                if !files.is_empty() {
                    let Some(rem) = remaining_counts.get_mut(&rel) else {
                        shutdown_store(store).await;
                        anyhow::bail!("received unexpected file in collection: {name}");
                    };
                    if *rem == 0 {
                        shutdown_store(store).await;
                        anyhow::bail!("received duplicate unexpected file in collection: {name}");
                    }
                    *rem -= 1;
                }
                out.push((*child, dest_dir.join(&rel), rel));
            }
            out
        }
    };

    let planned_targets: Vec<PathBuf> = planned
        .iter()
        .map(|(_, target, _)| target.clone())
        .collect();
    let (staging, staged_paths) =
        match StagingPool::create_for_targets(dest_dir, id, &planned_targets, Some(data_dir)).await
        {
            Ok(result) => result,
            Err(err) => {
                shutdown_store(store).await;
                return Err(err);
            }
        };

    if cancel.is_cancelled() {
        shutdown_store(store).await;
        staging.cleanup().await;
        anyhow::bail!("cancelled");
    }

    let mut planned_exports: Vec<(Hash, PathBuf)> = Vec::with_capacity(planned.len());
    let mut staged_entries: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(planned.len());
    let mut staged_rels: Vec<PathBuf> = Vec::with_capacity(planned.len());
    for ((child, target, rel), staged_path) in planned.into_iter().zip(staged_paths) {
        planned_exports.push((child, staged_path.clone()));
        staged_entries.push((staged_path, target));
        staged_rels.push(rel);
    }

    let concurrency = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(1, 8);
    let export_result =
        export_staged_groups(&store, planned_exports, concurrency, Some(cancel.clone())).await;
    shutdown_store(store).await;
    if let Err(err) = export_result {
        staging.cleanup().await;
        return Err(err);
    }
    if cancel.is_cancelled() {
        staging.cleanup().await;
        anyhow::bail!("cancelled");
    }

    if !files.is_empty() {
        for ((staged_path, _), rel) in staged_entries.iter().zip(staged_rels.iter()) {
            let actual = match tokio::fs::metadata(staged_path).await {
                Ok(m) => m.len(),
                Err(err) => {
                    staging.cleanup().await;
                    return Err(err.into());
                }
            };
            let matched = expected_by_rel
                .get_mut(rel)
                .and_then(|sizes| {
                    sizes
                        .iter()
                        .position(|s| *s == actual)
                        .map(|idx| sizes.swap_remove(idx))
                })
                .is_some();
            if !matched {
                staging.cleanup().await;
                anyhow::bail!(
                    "received file size ({actual}) does not match announced file metadata"
                );
            }
        }
    }

    let publish_result = publish_staged_files(
        staged_entries,
        id.to_string(),
        Some(data_dir.to_path_buf()),
        cancel.clone(),
    )
    .await;
    staging.cleanup().await;
    match publish_result {
        Ok(true) => Ok(()),
        Ok(false) => anyhow::bail!("cancelled"),
        Err(err) => Err(err),
    }
}

fn emit_receive_progress(
    events: &UnboundedSender<ShareEnvelope>,
    id: &str,
    last_emit: &mut Option<Instant>,
    transferred: u64,
    total: u64,
    force: bool,
) {
    let now = Instant::now();
    if !force && last_emit.is_some_and(|t| now.duration_since(t) < PROGRESS_EMIT_INTERVAL) {
        return;
    }
    *last_emit = Some(now);
    let _ = events.send(ShareEnvelope {
        id: id.to_string(),
        event: ShareEvent::Progress { transferred, total },
    });
}

fn spawn_path_poll(
    endpoint: Endpoint,
    remote: EndpointId,
    id: String,
    events: UnboundedSender<ShareEnvelope>,
    stop: Arc<AtomicBool>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut last = PathKind::Unknown;
        loop {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            if let Some(info) = endpoint.remote_info(remote).await {
                let kind = classify_path(&info);
                if kind != PathKind::Unknown && kind != last {
                    last = kind;
                    let _ = events.send(ShareEnvelope {
                        id: id.clone(),
                        event: ShareEvent::Path { path: kind },
                    });
                }
            }
            tokio::time::sleep(PATH_POLL_INTERVAL).await;
        }
    })
}

fn classify_path(info: &iroh::endpoint::RemoteInfo) -> PathKind {
    let mut direct = false;
    let mut relay = false;
    for addr in info.addrs() {
        if !matches!(addr.usage(), TransportAddrUsage::Active) {
            continue;
        }
        if addr.addr().is_ip() {
            direct = true;
        }
        if addr.addr().is_relay() {
            relay = true;
        }
    }
    match (direct, relay) {
        (true, true) => PathKind::Mixed,
        (true, false) => PathKind::Direct,
        (false, true) => PathKind::Relay,
        (false, false) => PathKind::Unknown,
    }
}

fn collect_dir(dir: &Path, prefix: &str, out: &mut Vec<(String, PathBuf, u64)>) -> Result<()> {
    let read = std::fs::read_dir(dir).with_context(|| format!("failed to read {dir:?}"))?;
    for entry in read {
        let entry = entry?;
        let file_type = entry.file_type()?;
        let name = entry.file_name().to_string_lossy().to_string();
        if name.is_empty() {
            continue;
        }
        let rel = format!("{prefix}/{name}");
        if file_type.is_dir() {
            collect_dir(&entry.path(), &rel, out)?;
        } else if file_type.is_file() {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            out.push((rel, entry.path(), size));
        }
    }
    Ok(())
}

const STAGING_PREFIX: &str = ".risuko-share-stage-";
const STAGING_OWNER_FILE: &str = ".risuko-share-stage-owner";
const STAGING_RECORD_PREFIX: &str = "stage-";
const STAGING_RECORD_SUFFIX: &str = ".meta";
const STAGING_RECORD_MAGIC_V1: &[u8; 6] = b"RSHS1\0";
const STAGING_RECORD_MAGIC_V2: &[u8; 6] = b"RSHS2\0";

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);
static ACTIVE_STAGING_RECORDS: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));
static ACTIVE_STAGING_DIRS: LazyLock<Mutex<HashSet<PathBuf>>> =
    LazyLock::new(|| Mutex::new(HashSet::new()));

fn encode_path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        path.as_os_str()
            .encode_wide()
            .flat_map(u16::to_le_bytes)
            .collect()
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        path.to_string_lossy().as_bytes().to_vec()
    }
}

fn decode_path_bytes(bytes: &[u8]) -> Option<PathBuf> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Some(PathBuf::from(OsStr::from_bytes(bytes)))
    }
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStringExt;
        if bytes.len() % 2 != 0 {
            return None;
        }
        let wide: Vec<u16> = bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|&chunk| u16::from_le_bytes(chunk))
            .collect();
        Some(PathBuf::from(OsString::from_wide(&wide)))
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        std::str::from_utf8(bytes).ok().map(PathBuf::from)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum RecoveryVolumeId {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    LinuxFsid {
        fs_type: u64,
        fsid: Vec<u8>,
        mount_root: Vec<u8>,
        mount_point: Vec<u8>,
    },
    #[cfg(any(target_os = "linux", target_os = "android"))]
    LinuxDev {
        dev: u64,
        mount_root: Vec<u8>,
        mount_point: Vec<u8>,
    },
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    Fsid(u64, Vec<u8>),
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    Dev(u64),
    #[cfg(windows)]
    WindowsGuid(String),
    #[cfg(all(not(unix), not(windows)))]
    Unknown,
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn encode_len_prefixed(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&bytes[..len as usize]);
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn decode_len_prefixed(bytes: &[u8]) -> Option<(&[u8], &[u8])> {
    if bytes.len() < 4 {
        return None;
    }
    let len = u32::from_le_bytes(bytes[..4].try_into().ok()?) as usize;
    let rest = &bytes[4..];
    if rest.len() < len {
        return None;
    }
    Some((&rest[..len], &rest[len..]))
}

fn recovery_volume_id(dir: &Path) -> Option<RecoveryVolumeId> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;

        let (mount_root, mount_point) = linux_mount_scope(dir)?;
        if let Ok(c_dir) = CString::new(dir.as_os_str().as_bytes()) {
            // SAFETY: libc::statfs is a plain C struct valid when zero-initialized
            let mut st: libc::statfs = unsafe { std::mem::zeroed() };
            // SAFETY: c_dir is NUL-terminated and st points to writable statfs storage
            if unsafe { libc::statfs(c_dir.as_ptr(), &mut st) } == 0 {
                // SAFETY: st.f_fsid is initialized POD storage from statfs
                let fsid = unsafe {
                    std::slice::from_raw_parts(
                        std::ptr::from_ref(&st.f_fsid).cast::<u8>(),
                        std::mem::size_of_val(&st.f_fsid),
                    )
                };
                if fsid.iter().any(|&b| b != 0) {
                    #[allow(clippy::unnecessary_cast)]
                    let fs_type = (st.f_type as u64) & 0xFFFF_FFFF;
                    return Some(RecoveryVolumeId::LinuxFsid {
                        fs_type,
                        fsid: fsid.to_vec(),
                        mount_root,
                        mount_point,
                    });
                }
            }
        }
        std::fs::metadata(dir)
            .ok()
            .map(|meta| RecoveryVolumeId::LinuxDev {
                dev: meta.dev(),
                mount_root,
                mount_point,
            })
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        use std::os::unix::fs::MetadataExt;

        if let Ok(c_dir) = CString::new(dir.as_os_str().as_bytes()) {
            // SAFETY: libc::statfs is a plain C struct valid when zero-initialized
            let mut st: libc::statfs = unsafe { std::mem::zeroed() };
            // SAFETY: c_dir is NUL-terminated and st points to writable statfs storage
            if unsafe { libc::statfs(c_dir.as_ptr(), &mut st) } == 0 {
                // SAFETY: st.f_fsid is initialized POD storage from statfs
                let fsid = unsafe {
                    std::slice::from_raw_parts(
                        std::ptr::from_ref(&st.f_fsid).cast::<u8>(),
                        std::mem::size_of_val(&st.f_fsid),
                    )
                };
                if fsid.iter().any(|&b| b != 0) {
                    #[allow(clippy::unnecessary_cast)]
                    let fs_type = (st.f_type as u64) & 0xFFFF_FFFF;
                    return Some(RecoveryVolumeId::Fsid(fs_type, fsid.to_vec()));
                }
            }
        }
        std::fs::metadata(dir)
            .ok()
            .map(|meta| RecoveryVolumeId::Dev(meta.dev()))
    }
    #[cfg(windows)]
    {
        use windows_sys::Win32::Storage::FileSystem::GetVolumeNameForVolumeMountPointW;

        let mount = windows_volume_mount_point(dir)?;
        let mount_w: Vec<u16> = mount.encode_utf16().chain(Some(0)).collect();
        let mut guid = vec![0u16; 64];
        loop {
            // SAFETY: mount_w is NUL-terminated and guid has capacity guid.len() u16 elements
            let ok = unsafe {
                GetVolumeNameForVolumeMountPointW(
                    mount_w.as_ptr(),
                    guid.as_mut_ptr(),
                    guid.len() as u32,
                )
            };
            if ok != 0 {
                let len = guid.iter().position(|&c| c == 0).unwrap_or(guid.len());
                if len == 0 {
                    return None;
                }
                return Some(RecoveryVolumeId::WindowsGuid(
                    String::from_utf16_lossy(&guid[..len]).to_ascii_lowercase(),
                ));
            }
            if !matches!(
                io::Error::last_os_error().raw_os_error(),
                Some(122 | 206 | 234)
            ) || guid.len() >= 1024
            {
                return None;
            }
            guid.resize(guid.len() * 2, 0);
        }
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        let _ = dir;
        Some(RecoveryVolumeId::Unknown)
    }
}

fn encode_recovery_volume_id(volume: Option<&RecoveryVolumeId>) -> Vec<u8> {
    let Some(volume) = volume else {
        return Vec::new();
    };
    #[cfg(any(target_os = "linux", target_os = "android"))]
    match volume {
        RecoveryVolumeId::LinuxFsid {
            fs_type,
            fsid,
            mount_root,
            mount_point,
        } => {
            let mut out =
                Vec::with_capacity(21 + fsid.len() + mount_root.len() + mount_point.len());
            out.push(13);
            out.extend_from_slice(&fs_type.to_le_bytes());
            encode_len_prefixed(&mut out, fsid);
            encode_len_prefixed(&mut out, mount_root);
            encode_len_prefixed(&mut out, mount_point);
            out
        }
        RecoveryVolumeId::LinuxDev {
            dev,
            mount_root,
            mount_point,
        } => {
            let mut out = Vec::with_capacity(17 + mount_root.len() + mount_point.len());
            out.push(14);
            out.extend_from_slice(&dev.to_le_bytes());
            encode_len_prefixed(&mut out, mount_root);
            encode_len_prefixed(&mut out, mount_point);
            out
        }
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    match volume {
        RecoveryVolumeId::Fsid(fs_type, fsid) => {
            let mut out = Vec::with_capacity(9 + fsid.len());
            out.push(10);
            out.extend_from_slice(&fs_type.to_le_bytes());
            out.extend_from_slice(fsid);
            out
        }
        RecoveryVolumeId::Dev(dev) => {
            let mut out = Vec::with_capacity(9);
            out.push(11);
            out.extend_from_slice(&dev.to_le_bytes());
            out
        }
    }
    #[cfg(windows)]
    match volume {
        RecoveryVolumeId::WindowsGuid(guid) => {
            let mut out = Vec::with_capacity(1 + guid.len());
            out.push(12);
            out.extend_from_slice(guid.as_bytes());
            out
        }
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        let _ = volume;
        vec![0]
    }
}

fn decode_recovery_volume_id(bytes: &[u8]) -> Option<RecoveryVolumeId> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        match bytes.first().copied()? {
            13 if bytes.len() > 9 => {
                let fs_type = u64::from_le_bytes(bytes[1..9].try_into().ok()?);
                let (fsid, rest) = decode_len_prefixed(&bytes[9..])?;
                let (mount_root, rest) = decode_len_prefixed(rest)?;
                let (mount_point, rest) = decode_len_prefixed(rest)?;
                if fsid.is_empty() || !rest.is_empty() {
                    return None;
                }
                Some(RecoveryVolumeId::LinuxFsid {
                    fs_type,
                    fsid: fsid.to_vec(),
                    mount_root: mount_root.to_vec(),
                    mount_point: mount_point.to_vec(),
                })
            }
            14 if bytes.len() > 9 => {
                let dev = u64::from_le_bytes(bytes[1..9].try_into().ok()?);
                let (mount_root, rest) = decode_len_prefixed(&bytes[9..])?;
                let (mount_point, rest) = decode_len_prefixed(rest)?;
                if !rest.is_empty() {
                    return None;
                }
                Some(RecoveryVolumeId::LinuxDev {
                    dev,
                    mount_root: mount_root.to_vec(),
                    mount_point: mount_point.to_vec(),
                })
            }
            _ => None,
        }
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    {
        match bytes.first().copied()? {
            10 if bytes.len() > 9 => {
                let fs_type = u64::from_le_bytes(bytes[1..9].try_into().ok()?);
                Some(RecoveryVolumeId::Fsid(fs_type, bytes[9..].to_vec()))
            }
            11 if bytes.len() == 9 => {
                let dev = u64::from_le_bytes(bytes[1..9].try_into().ok()?);
                Some(RecoveryVolumeId::Dev(dev))
            }
            _ => None,
        }
    }
    #[cfg(windows)]
    {
        if bytes.first() != Some(&12) || bytes.len() <= 1 {
            return None;
        }
        let text = std::str::from_utf8(&bytes[1..]).ok()?;
        Some(RecoveryVolumeId::WindowsGuid(text.to_string()))
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        (bytes == [0]).then_some(RecoveryVolumeId::Unknown)
    }
}

fn encode_staging_record(
    token: &str,
    staged_path: &Path,
    volume: Option<&RecoveryVolumeId>,
) -> io::Result<Vec<u8>> {
    let token_bytes = token.as_bytes();
    let path_bytes = encode_path_bytes(staged_path);
    let vol_bytes = encode_recovery_volume_id(volume);
    let token_len = u32::try_from(token_bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "staging token too long"))?;
    let path_len = u32::try_from(path_bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "staging path too long"))?;
    let vol_len = u32::try_from(vol_bytes.len())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "staging volume too long"))?;
    let mut out = Vec::with_capacity(
        STAGING_RECORD_MAGIC_V2.len() + 12 + token_bytes.len() + path_bytes.len() + vol_bytes.len(),
    );
    out.extend_from_slice(STAGING_RECORD_MAGIC_V2);
    out.extend_from_slice(&token_len.to_le_bytes());
    out.extend_from_slice(token_bytes);
    out.extend_from_slice(&path_len.to_le_bytes());
    out.extend_from_slice(&path_bytes);
    out.extend_from_slice(&vol_len.to_le_bytes());
    out.extend_from_slice(&vol_bytes);
    Ok(out)
}

fn decode_staging_record(bytes: &[u8]) -> Option<(String, PathBuf, Option<RecoveryVolumeId>)> {
    let (is_v2, rest) = if let Some(rest) = bytes.strip_prefix(STAGING_RECORD_MAGIC_V2) {
        (true, rest)
    } else {
        (false, bytes.strip_prefix(STAGING_RECORD_MAGIC_V1)?)
    };
    if rest.len() < 4 {
        return None;
    }
    let token_len = u32::from_le_bytes(rest[..4].try_into().ok()?) as usize;
    let rest = &rest[4..];
    if rest.len() < token_len + 4 {
        return None;
    }
    let token = std::str::from_utf8(&rest[..token_len]).ok()?;
    if token.is_empty() {
        return None;
    }
    let rest = &rest[token_len..];
    let path_len = u32::from_le_bytes(rest[..4].try_into().ok()?) as usize;
    let rest = &rest[4..];
    if path_len == 0 || rest.len() < path_len {
        return None;
    }
    let staged_path = decode_path_bytes(&rest[..path_len])?;
    let rest = &rest[path_len..];
    if !is_v2 {
        return rest
            .is_empty()
            .then_some((token.to_string(), staged_path, None));
    }
    if rest.len() < 4 {
        return None;
    }
    let vol_len = u32::from_le_bytes(rest[..4].try_into().ok()?) as usize;
    let vol_bytes = &rest[4..];
    if vol_bytes.len() != vol_len {
        return None;
    }
    let volume = if vol_len == 0 {
        None
    } else {
        decode_recovery_volume_id(vol_bytes)
    };
    Some((token.to_string(), staged_path, volume))
}

fn is_destination_volume_online(
    staged_path: &Path,
    recorded_vol: Option<&RecoveryVolumeId>,
) -> bool {
    let Some(expected) = recorded_vol else {
        return false;
    };
    let Some(parent) = staged_path.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return false;
    };
    deepest_existing_dir(parent)
        .and_then(|dir| recovery_volume_id(&dir))
        .is_some_and(|current| &current == expected)
}

fn staging_record_files(data_dir: &Path) -> Vec<PathBuf> {
    let Ok(read) = std::fs::read_dir(data_dir) else {
        return Vec::new();
    };
    read.flatten()
        .filter(|entry| {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            name.starts_with(STAGING_RECORD_PREFIX)
                && name.ends_with(STAGING_RECORD_SUFFIX)
                && entry.file_type().is_ok_and(|t| t.is_file())
        })
        .map(|entry| entry.path())
        .collect()
}

// The owner file goes last: without it a later start cannot tell that the folder is ours
fn remove_staging_dir(dir: &Path) -> io::Result<()> {
    // NotFound must not escape while the folder exists, the callers would drop its record
    let gone = |res: io::Result<()>| match res {
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        res => res,
    };
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_name() == STAGING_OWNER_FILE {
            continue;
        }
        gone(match entry.file_type() {
            Ok(kind) if kind.is_dir() => std::fs::remove_dir_all(entry.path()),
            Ok(_) => std::fs::remove_file(entry.path()),
            Err(err) => Err(err),
        })?;
    }
    // Windows keeps a deleted file on a FAT drive listed until its last handle closes
    for entry in std::fs::read_dir(dir)? {
        if entry?.file_name() != STAGING_OWNER_FILE {
            return Err(io::ErrorKind::DirectoryNotEmpty.into());
        }
    }
    gone(std::fs::remove_file(dir.join(STAGING_OWNER_FILE)))?;
    std::fs::remove_dir(dir)
}

fn reclaim_abandoned_staging_record(record_path: &Path) {
    if ACTIVE_STAGING_RECORDS.lock().unwrap().contains(record_path) {
        return;
    }
    let mut file = match std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(record_path)
    {
        Ok(file) => file,
        Err(_) => return,
    };
    match file.try_lock() {
        Ok(()) => {}
        Err(std::fs::TryLockError::WouldBlock) | Err(std::fs::TryLockError::Error(_)) => return,
    }
    if ACTIVE_STAGING_RECORDS.lock().unwrap().contains(record_path) {
        return;
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return;
    }
    let Some((token, staged_path, recorded_vol)) = decode_staging_record(&bytes) else {
        drop(file);
        let _ = std::fs::remove_file(record_path);
        return;
    };
    let name_ok = staged_path
        .file_name()
        .and_then(|n| n.to_str())
        .is_some_and(|n| n.starts_with(STAGING_PREFIX));
    if !name_ok {
        drop(file);
        let _ = std::fs::remove_file(record_path);
        return;
    }
    let discard_if_online = |file: std::fs::File| {
        if is_destination_volume_online(&staged_path, recorded_vol.as_ref()) {
            drop(file);
            let _ = std::fs::remove_file(record_path);
        }
    };
    match std::fs::symlink_metadata(&staged_path) {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            discard_if_online(file);
            return;
        }
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => {}
        Ok(_) => {
            discard_if_online(file);
            return;
        }
        Err(_) => return,
    }
    let owner_path = staged_path.join(STAGING_OWNER_FILE);
    match std::fs::symlink_metadata(&owner_path) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_file() => {
            let Ok(owner) = std::fs::read_to_string(&owner_path) else {
                return;
            };
            if owner != token {
                discard_if_online(file);
                return;
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            if !is_destination_volume_online(&staged_path, recorded_vol.as_ref()) {
                return;
            }
            let discard = match std::fs::remove_dir(&staged_path) {
                Ok(()) => true,
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::DirectoryNotEmpty
                    ) =>
                {
                    true
                }
                Err(_) => false,
            };
            drop(file);
            if discard {
                let _ = std::fs::remove_file(record_path);
            }
            return;
        }
        Ok(_) => {
            discard_if_online(file);
            return;
        }
        Err(_) => return,
    }
    let removed = match remove_staging_dir(&staged_path) {
        Ok(()) => true,
        Err(err) if err.kind() == io::ErrorKind::NotFound => true,
        Err(_) => false,
    };
    drop(file);
    if removed {
        let _ = std::fs::remove_file(record_path);
    }
}

fn common_ancestor(paths: &[&Path]) -> Option<PathBuf> {
    let first = *paths.first()?;
    let mut prefix: Vec<std::path::Component<'_>> = first.components().collect();
    for path in &paths[1..] {
        let mut common_len = 0;
        for (a, b) in prefix.iter().zip(path.components()) {
            if *a == b {
                common_len += 1;
            } else {
                break;
            }
        }
        prefix.truncate(common_len);
    }
    if prefix.is_empty() {
        None
    } else {
        Some(prefix.into_iter().collect())
    }
}

fn staging_parent_candidates(dest_dir: &Path, planned_targets: &[PathBuf]) -> Vec<PathBuf> {
    let mut candidates = vec![dest_dir.to_path_buf()];
    let mut seen: HashSet<PathBuf> = HashSet::from([dest_dir.to_path_buf()]);

    let target_parents: Vec<&Path> = planned_targets
        .iter()
        .filter_map(|t| t.parent())
        .filter(|p| {
            p.strip_prefix(dest_dir)
                .is_ok_and(|rel| !rel.as_os_str().is_empty())
        })
        .collect();

    if let Some(lca) = common_ancestor(&target_parents) {
        let mut chain = Vec::new();
        let mut cur = lca.as_path();
        while cur != dest_dir && cur.starts_with(dest_dir) {
            if cur.is_dir() {
                chain.push(cur.to_path_buf());
            }
            let Some(parent) = cur.parent() else {
                break;
            };
            cur = parent;
        }
        chain.reverse();
        for dir in chain {
            if seen.insert(dir.clone()) {
                candidates.push(dir);
            }
        }
    }

    let mut extra: Vec<(usize, PathBuf)> = Vec::new();
    for parent in target_parents {
        let mut cur = parent;
        while cur != dest_dir && cur.starts_with(dest_dir) {
            if cur.is_dir() && seen.insert(cur.to_path_buf()) {
                extra.push((cur.components().count(), cur.to_path_buf()));
            }
            let Some(up) = cur.parent() else {
                break;
            };
            cur = up;
        }
    }
    extra.sort();
    candidates.extend(extra.into_iter().map(|(_, p)| p));
    candidates
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
struct VolumeKey(
    #[cfg(any(target_os = "linux", target_os = "android"))] (u64, Option<u64>),
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))] u64,
    #[cfg(windows)] String,
    #[cfg(all(not(unix), not(windows)))] (),
);

#[cfg(any(test, target_os = "linux", target_os = "android"))]
fn unescape_mountinfo_bytes(raw: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(raw.len());
    let mut i = 0;
    while i < raw.len() {
        if raw[i] == b'\\' && i + 3 < raw.len() {
            let d0 = raw[i + 1];
            let d1 = raw[i + 2];
            let d2 = raw[i + 3];
            if (b'0'..=b'7').contains(&d0)
                && (b'0'..=b'7').contains(&d1)
                && (b'0'..=b'7').contains(&d2)
            {
                let val = ((d0 - b'0') << 6) | ((d1 - b'0') << 3) | (d2 - b'0');
                out.push(val);
                i += 4;
                continue;
            }
        }
        out.push(raw[i]);
        i += 1;
    }
    out
}

#[cfg(any(test, target_os = "linux", target_os = "android"))]
fn path_bytes_has_prefix(path: &[u8], mount_point: &[u8]) -> bool {
    if mount_point.is_empty() {
        return false;
    }
    if mount_point == b"/" {
        return path.starts_with(b"/");
    }
    path == mount_point
        || (path.starts_with(mount_point)
            && (mount_point.ends_with(b"/") || path.get(mount_point.len()) == Some(&b'/')))
}

#[cfg(any(test, target_os = "linux", target_os = "android"))]
#[derive(Clone, Debug, PartialEq, Eq)]
struct MountInfoEntry {
    mount_id: u64,
    parent_id: u64,
    mount_root: Vec<u8>,
    mount_point: Vec<u8>,
}

#[cfg(any(test, target_os = "linux", target_os = "android"))]
fn parse_mountinfo_entries(content: &[u8]) -> Vec<MountInfoEntry> {
    let mut entries = Vec::new();
    for line in content.split(|&b| b == b'\n') {
        let mut fields = line.split(|&b| b == b' ');
        let (Some(id_bytes), Some(parent_bytes)) = (fields.next(), fields.next()) else {
            continue;
        };
        let (Some(Ok(mount_id)), Some(Ok(parent_id))) = (
            std::str::from_utf8(id_bytes).ok().map(str::parse::<u64>),
            std::str::from_utf8(parent_bytes)
                .ok()
                .map(str::parse::<u64>),
        ) else {
            continue;
        };
        let (Some(_), Some(raw_mount_root), Some(raw_mount_point)) =
            (fields.next(), fields.next(), fields.next())
        else {
            continue;
        };
        entries.push(MountInfoEntry {
            mount_id,
            parent_id,
            mount_root: unescape_mountinfo_bytes(raw_mount_root),
            mount_point: unescape_mountinfo_bytes(raw_mount_point),
        });
    }
    entries
}

#[cfg(any(test, target_os = "linux", target_os = "android"))]
fn mount_info_from_mountinfo_bytes(
    content: &[u8],
    canonical_path: &[u8],
) -> Option<MountInfoEntry> {
    let entries = parse_mountinfo_entries(content);
    let ids: HashSet<u64> = entries.iter().map(|e| e.mount_id).collect();
    let mut current = entries
        .iter()
        .rev()
        .find(|e| {
            (e.parent_id == e.mount_id || !ids.contains(&e.parent_id))
                && path_bytes_has_prefix(canonical_path, &e.mount_point)
        })?
        .clone();
    let mut visited = HashSet::from([current.mount_id]);
    loop {
        let mut next: Option<&MountInfoEntry> = None;
        for candidate in &entries {
            if candidate.parent_id != current.mount_id
                || visited.contains(&candidate.mount_id)
                || candidate.mount_point.len() < current.mount_point.len()
                || !path_bytes_has_prefix(canonical_path, &candidate.mount_point)
            {
                continue;
            }
            if next.is_none_or(|best| candidate.mount_point.len() <= best.mount_point.len()) {
                next = Some(candidate);
            }
        }
        let Some(child) = next else {
            return Some(current);
        };
        visited.insert(child.mount_id);
        current = child.clone();
    }
}

#[cfg(any(test, target_os = "linux", target_os = "android"))]
fn mount_info_by_id(content: &[u8], wanted_id: u64) -> Option<MountInfoEntry> {
    parse_mountinfo_entries(content)
        .into_iter()
        .find(|entry| entry.mount_id == wanted_id)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn linux_statx_mount_id(dir: &Path) -> Option<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_dir = CString::new(dir.as_os_str().as_bytes()).ok()?;
    // SAFETY: libc::statx is a plain C struct valid when zero-initialized
    let mut stx: libc::statx = unsafe { std::mem::zeroed() };
    // SAFETY: c_dir is NUL-terminated and stx points to writable statx storage
    let rc = unsafe {
        libc::syscall(
            libc::SYS_statx,
            libc::AT_FDCWD,
            c_dir.as_ptr(),
            0 as libc::c_int,
            libc::STATX_MNT_ID,
            std::ptr::from_mut(&mut stx),
        )
    };
    if rc == 0 && (stx.stx_mask & libc::STATX_MNT_ID) != 0 {
        Some(stx.stx_mnt_id)
    } else {
        None
    }
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn linux_mount_id(dir: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;

    if let Some(id) = linux_statx_mount_id(dir) {
        return Some(id);
    }
    let canonical = std::fs::canonicalize(dir).ok()?;
    let content = std::fs::read("/proc/self/mountinfo").ok()?;
    mount_info_from_mountinfo_bytes(&content, canonical.as_os_str().as_bytes())
        .map(|entry| entry.mount_id)
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn linux_mount_scope(dir: &Path) -> Option<(Vec<u8>, Vec<u8>)> {
    use std::os::unix::ffi::OsStrExt;

    let content = std::fs::read("/proc/self/mountinfo").ok()?;
    if let Some(id) = linux_statx_mount_id(dir) {
        if let Some(entry) = mount_info_by_id(&content, id) {
            return Some((entry.mount_root, entry.mount_point));
        }
    }
    let canonical = std::fs::canonicalize(dir).ok()?;
    let entry = mount_info_from_mountinfo_bytes(&content, canonical.as_os_str().as_bytes())?;
    Some((entry.mount_root, entry.mount_point))
}

#[cfg(windows)]
fn windows_volume_mount_point(dir: &Path) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::GetVolumePathNameW;

    let resolved = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_path_buf());
    let wide: Vec<u16> = resolved.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buf = vec![0u16; wide.len().saturating_add(2).max(260)];
    loop {
        // SAFETY: wide is NUL-terminated and buf has capacity buf.len() u16 elements
        let ok = unsafe { GetVolumePathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) };
        if ok != 0 {
            let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
            return Some(String::from_utf16_lossy(&buf[..len]));
        }
        if !matches!(
            io::Error::last_os_error().raw_os_error(),
            Some(122 | 206 | 234)
        ) || buf.len() >= 32768
        {
            return None;
        }
        buf.resize(buf.len() * 2, 0);
    }
}

fn volume_key(dir: &Path) -> Option<VolumeKey> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = std::fs::metadata(dir).ok()?;
        Some(VolumeKey((meta.dev(), linux_mount_id(dir))))
    }
    #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
    {
        use std::os::unix::fs::MetadataExt;
        std::fs::metadata(dir)
            .ok()
            .map(|meta| VolumeKey(meta.dev()))
    }
    #[cfg(windows)]
    {
        windows_volume_mount_point(dir).map(|mount| VolumeKey(mount.to_ascii_lowercase()))
    }
    #[cfg(all(not(unix), not(windows)))]
    {
        let _ = dir;
        Some(VolumeKey(()))
    }
}

fn deepest_existing_dir(path: &Path) -> Option<PathBuf> {
    let mut cur = path;
    loop {
        if cur.is_dir() {
            return Some(cur.to_path_buf());
        }
        cur = cur.parent()?;
    }
}

fn staging_parent_candidates_for_volume(
    dest_dir: &Path,
    group_targets: &[PathBuf],
    existing_parents: &[PathBuf],
    target_volume: Option<&VolumeKey>,
    volume_cache: &mut HashMap<PathBuf, Option<VolumeKey>>,
) -> Vec<PathBuf> {
    let mut base = staging_parent_candidates(dest_dir, group_targets);
    let mut seen: HashSet<PathBuf> = base.iter().cloned().collect();
    for dir in existing_parents {
        if dir.is_dir() && seen.insert(dir.clone()) {
            base.push(dir.clone());
        }
    }
    let Some(wanted) = target_volume else {
        return base;
    };
    let mut same_vol = Vec::new();
    let mut other_vol = Vec::new();
    for dir in base {
        let vol = volume_cache
            .entry(dir.clone())
            .or_insert_with(|| volume_key(&dir))
            .clone();
        if vol.as_ref() == Some(wanted) {
            same_vol.push(dir);
        } else {
            other_vol.push(dir);
        }
    }
    same_vol.extend(other_vol);
    same_vol
}

fn resolve_target_under_parent(
    target: &Path,
    canonical_parent: &Path,
    cache: &mut HashMap<PathBuf, Option<PathBuf>>,
) -> Option<OsString> {
    let mut tail: Vec<OsString> = Vec::new();
    let mut cur = target;
    loop {
        let resolved = if let Some(cached) = cache.get(cur) {
            cached.clone()
        } else {
            let value = std::fs::canonicalize(cur).ok();
            cache.insert(cur.to_path_buf(), value.clone());
            value
        };
        if let Some(resolved_base) = resolved {
            if resolved_base == canonical_parent {
                return tail.last().cloned();
            }
            if let Ok(rel) = resolved_base.strip_prefix(canonical_parent) {
                if let Some(first) = rel.components().next() {
                    return Some(first.as_os_str().to_os_string());
                }
            }
            return None;
        }
        let name = cur.file_name()?.to_os_string();
        tail.push(name);
        cur = cur.parent()?;
    }
}

fn planned_first_components(parent_dir: &Path, planned_targets: &[PathBuf]) -> Vec<OsString> {
    let mut seen: HashSet<OsString> = HashSet::new();
    let mut out = Vec::new();
    let canonical_parent = std::fs::canonicalize(parent_dir).ok();
    let mut canonical_cache: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    for target in planned_targets {
        if let Ok(rel) = target.strip_prefix(parent_dir) {
            if let Some(first) = rel.components().next() {
                let name = first.as_os_str().to_os_string();
                if seen.insert(name.clone()) {
                    out.push(name);
                }
            }
        }
        if let Some(cp) = canonical_parent.as_deref() {
            if let Some(name) = resolve_target_under_parent(target, cp, &mut canonical_cache) {
                if seen.insert(name.clone()) {
                    out.push(name);
                }
            }
        }
    }
    out
}

fn matches_ascii_staging_name(child: &OsStr, candidate_name: &str) -> bool {
    child
        .to_string_lossy()
        .trim_end_matches(['.', ' '])
        .eq_ignore_ascii_case(candidate_name)
}

fn needs_fs_identity_probe(child: &OsStr) -> bool {
    let text = child.to_string_lossy();
    !text.is_ascii() || text.starts_with('.') || text.contains('~')
}

fn same_dir_entry(a: &Path, a_meta: &std::fs::Metadata, b: &Path) -> bool {
    let Ok(b_meta) = std::fs::symlink_metadata(b) else {
        return false;
    };
    if !b_meta.is_dir() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let _ = a;
        a_meta.dev() == b_meta.dev() && a_meta.ino() == b_meta.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = a_meta;
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(ca), Ok(cb)) => ca == cb,
            _ => false,
        }
    }
}

fn any_target_resolves_inside(candidate: &Path, planned_targets: &[PathBuf]) -> bool {
    let Ok(canonical_candidate) = std::fs::canonicalize(candidate) else {
        return false;
    };
    let mut cache: HashMap<PathBuf, Option<PathBuf>> = HashMap::new();
    for target in planned_targets {
        let mut cur = target.as_path();
        loop {
            let resolved = if let Some(cached) = cache.get(cur) {
                cached.clone()
            } else {
                let value = std::fs::canonicalize(cur).ok();
                cache.insert(cur.to_path_buf(), value.clone());
                value
            };
            if let Some(resolved_base) = resolved {
                if resolved_base.starts_with(&canonical_candidate) {
                    return true;
                }
                break;
            }
            let Some(parent) = cur.parent() else {
                break;
            };
            if parent.as_os_str().is_empty() {
                break;
            }
            cur = parent;
        }
    }
    false
}

fn has_staging_owner_file(dir: &Path) -> bool {
    let owner = dir.join(STAGING_OWNER_FILE);
    std::fs::symlink_metadata(&owner)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_file())
}

fn validate_publish_target(target: &Path) -> io::Result<()> {
    let Some(mut cur) = target.parent().filter(|p| !p.as_os_str().is_empty()) else {
        return Ok(());
    };
    let existing = loop {
        if std::fs::symlink_metadata(cur).is_ok() {
            break Some(cur);
        }
        let Some(parent) = cur.parent() else {
            break None;
        };
        if parent.as_os_str().is_empty() {
            break None;
        }
        cur = parent;
    };
    let Some(existing) = existing else {
        return Ok(());
    };
    let resolved = match std::fs::canonicalize(existing) {
        Ok(canonical) => canonical,
        Err(_) => existing
            .parent()
            .and_then(|p| std::fs::canonicalize(p).ok())
            .unwrap_or_else(|| existing.to_path_buf()),
    };
    {
        let active = ACTIVE_STAGING_DIRS.lock().unwrap();
        if active.iter().any(|stage| resolved.starts_with(stage)) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "refusing to publish {} inside an active staging directory",
                    target.display()
                ),
            ));
        }
    }
    for anc in resolved.ancestors() {
        let is_stage_name = anc
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.to_ascii_lowercase().starts_with(STAGING_PREFIX));
        if is_stage_name && has_staging_owner_file(anc) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!(
                    "refusing to publish {} inside a staging directory",
                    target.display()
                ),
            ));
        }
    }
    Ok(())
}

fn register_staging_record(
    records_dir: &Path,
    id: &str,
    seq: u64,
    token: &str,
    staged_path: &Path,
) -> io::Result<(PathBuf, std::fs::File, Option<RecoveryVolumeId>)> {
    std::fs::create_dir_all(records_dir)?;
    let abs_staged = std::fs::canonicalize(staged_path)
        .or_else(|_| std::path::absolute(staged_path))
        .unwrap_or_else(|_| staged_path.to_path_buf());
    let parent_vol = abs_staged.parent().and_then(recovery_volume_id);
    let encoded = encode_staging_record(token, &abs_staged, parent_vol.as_ref())?;
    for attempt in 0u64..1024 {
        let file_name = if attempt == 0 {
            format!("{STAGING_RECORD_PREFIX}{id}-{seq}{STAGING_RECORD_SUFFIX}")
        } else {
            format!("{STAGING_RECORD_PREFIX}{id}-{seq}-{attempt}{STAGING_RECORD_SUFFIX}")
        };
        let record_path = records_dir.join(file_name);
        if !ACTIVE_STAGING_RECORDS
            .lock()
            .unwrap()
            .insert(record_path.clone())
        {
            continue;
        }
        let mut file = match std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .open(&record_path)
        {
            Ok(file) => file,
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {
                ACTIVE_STAGING_RECORDS.lock().unwrap().remove(&record_path);
                continue;
            }
            Err(err) => {
                ACTIVE_STAGING_RECORDS.lock().unwrap().remove(&record_path);
                return Err(err);
            }
        };
        if let Err(err) = file.try_lock().map_err(|lock_err| match lock_err {
            std::fs::TryLockError::WouldBlock => {
                io::Error::new(io::ErrorKind::WouldBlock, "staging record already locked")
            }
            std::fs::TryLockError::Error(io_err) => io_err,
        }) {
            drop(file);
            let _ = std::fs::remove_file(&record_path);
            ACTIVE_STAGING_RECORDS.lock().unwrap().remove(&record_path);
            return Err(err);
        }
        if let Err(err) = file.write_all(&encoded).and_then(|()| file.flush()) {
            drop(file);
            let _ = std::fs::remove_file(&record_path);
            ACTIVE_STAGING_RECORDS.lock().unwrap().remove(&record_path);
            return Err(err);
        }
        return Ok((record_path, file, parent_vol));
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!(
            "too many colliding staging records in {}",
            records_dir.display()
        ),
    ))
}

struct StagingCleanupParts {
    path: PathBuf,
    canonical_path: Option<PathBuf>,
    token: String,
    record_path: Option<PathBuf>,
    record_file: Option<std::fs::File>,
    recorded_vol: Option<RecoveryVolumeId>,
}

fn cleanup_staging_sync(parts: StagingCleanupParts) {
    let target = parts.canonical_path.as_deref().unwrap_or(&parts.path);
    let can_discard_missing_record = || {
        parts.record_path.is_none()
            || (parts.canonical_path.is_some()
                && is_destination_volume_online(target, parts.recorded_vol.as_ref()))
    };
    let dir_removed = if target.as_os_str().is_empty() {
        true
    } else if parts.record_path.is_some()
        && parts.recorded_vol.is_some()
        && !is_destination_volume_online(target, parts.recorded_vol.as_ref())
    {
        false
    } else {
        match std::fs::symlink_metadata(target) {
            Err(err) if err.kind() == io::ErrorKind::NotFound => can_discard_missing_record(),
            Ok(meta) if !meta.file_type().is_symlink() && meta.is_dir() => {
                if parts.token.is_empty() {
                    false
                } else {
                    let owner_path = target.join(STAGING_OWNER_FILE);
                    match std::fs::symlink_metadata(&owner_path) {
                        Ok(m) if !m.file_type().is_symlink() && m.is_file() => {
                            match std::fs::read_to_string(&owner_path) {
                                Ok(owner) if owner == parts.token => {
                                    match remove_staging_dir(target) {
                                        Ok(()) => true,
                                        Err(err) if err.kind() == io::ErrorKind::NotFound => {
                                            can_discard_missing_record()
                                        }
                                        Err(_) => false,
                                    }
                                }
                                Ok(_) => can_discard_missing_record(),
                                Err(_) => false,
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {
                            can_discard_missing_record()
                        }
                        Ok(_) => can_discard_missing_record(),
                        Err(_) => false,
                    }
                }
            }
            Ok(_) => can_discard_missing_record(),
            Err(_) => false,
        }
    };
    if let Some(canonical) = parts.canonical_path {
        ACTIVE_STAGING_DIRS.lock().unwrap().remove(&canonical);
    }
    drop(parts.record_file);
    if let Some(record_path) = parts.record_path {
        if dir_removed {
            let _ = std::fs::remove_file(&record_path);
        }
        ACTIVE_STAGING_RECORDS.lock().unwrap().remove(&record_path);
    }
}

struct StagingDir {
    path: PathBuf,
    canonical_path: Option<PathBuf>,
    token: String,
    record_path: Option<PathBuf>,
    record_file: Option<std::fs::File>,
    recorded_vol: Option<RecoveryVolumeId>,
    cleaned: bool,
}

impl StagingDir {
    #[cfg(test)]
    async fn create_in(dest_dir: &Path, id: &str) -> Result<Self> {
        Self::create_for_targets(dest_dir, id, &[], None).await
    }

    #[cfg(test)]
    async fn create_for_targets(
        dest_dir: &Path,
        id: &str,
        planned_targets: &[PathBuf],
        records_dir: Option<&Path>,
    ) -> Result<Self> {
        let dest_dir = dest_dir.to_path_buf();
        let id = id.to_string();
        let planned_targets = planned_targets.to_vec();
        let records_dir = records_dir.map(Path::to_path_buf);
        tokio::task::spawn_blocking(move || {
            Self::create_for_targets_sync(&dest_dir, &id, &planned_targets, records_dir.as_deref())
        })
        .await
        .context("staging directory creation task failed")?
        .context("failed to create staging directory")
    }

    #[cfg(test)]
    fn create_for_targets_sync(
        dest_dir: &Path,
        id: &str,
        planned_targets: &[PathBuf],
        records_dir: Option<&Path>,
    ) -> io::Result<Self> {
        if !dest_dir.exists() {
            std::fs::create_dir_all(dest_dir)?;
        }
        let candidates = staging_parent_candidates(dest_dir, planned_targets);
        Self::create_in_candidates_sync(dest_dir, &candidates, id, planned_targets, records_dir)
    }

    fn create_in_candidates_sync(
        dest_dir: &Path,
        candidates: &[PathBuf],
        id: &str,
        planned_targets: &[PathBuf],
        records_dir: Option<&Path>,
    ) -> io::Result<Self> {
        let mut first_err: Option<io::Error> = None;
        for parent in candidates {
            match Self::create_in_parent_sync(parent, id, planned_targets, records_dir) {
                Ok(staging) => return Ok(staging),
                Err(err) => {
                    if first_err.is_none() {
                        first_err = Some(err);
                    }
                }
            }
        }
        Err(first_err.unwrap_or_else(|| {
            io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("no writable staging directory under {}", dest_dir.display()),
            )
        }))
    }

    fn create_in_parent_sync(
        parent_dir: &Path,
        id: &str,
        planned_targets: &[PathBuf],
        records_dir: Option<&Path>,
    ) -> io::Result<Self> {
        let planned_children = planned_first_components(parent_dir, planned_targets);
        let probe_children: Vec<&OsStr> = planned_children
            .iter()
            .map(OsString::as_os_str)
            .filter(|child| needs_fs_identity_probe(child))
            .collect();
        let builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        let builder = {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = builder;
            builder.mode(0o700);
            builder
        };
        let max_attempts = planned_children.len().saturating_add(1024);
        for _ in 0..max_attempts {
            let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
            let name = format!("{STAGING_PREFIX}{id}-{seq}");
            if planned_children
                .iter()
                .any(|child| matches_ascii_staging_name(child, &name))
            {
                continue;
            }
            let candidate = parent_dir.join(&name);
            match builder.create(&candidate) {
                Ok(()) => {}
                Err(err) if is_existing_entry_error(&err, &candidate) => continue,
                Err(err) => return Err(err),
            }
            if !probe_children.is_empty() {
                let collides = std::fs::symlink_metadata(&candidate)
                    .ok()
                    .is_some_and(|meta| {
                        probe_children
                            .iter()
                            .any(|child| same_dir_entry(&candidate, &meta, &parent_dir.join(child)))
                    });
                if collides {
                    let _ = std::fs::remove_dir(&candidate);
                    continue;
                }
            }
            if !planned_targets.is_empty()
                && any_target_resolves_inside(&candidate, planned_targets)
            {
                let _ = std::fs::remove_dir(&candidate);
                continue;
            }
            let nanos = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos());
            let token = format!("{}-{id}-{seq}-{nanos}", std::process::id());
            if let Err(err) = std::fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(candidate.join(STAGING_OWNER_FILE))
                .and_then(|mut f| f.write_all(token.as_bytes()))
            {
                let _ = std::fs::remove_dir_all(&candidate);
                return Err(err);
            }
            if let Err(err) = probe_atomic_noreplace_in_dir(&candidate) {
                let _ = std::fs::remove_dir_all(&candidate);
                return Err(err);
            }
            let canonical_path = std::fs::canonicalize(&candidate).ok();
            let (record_path, record_file, recorded_vol) = match records_dir {
                Some(records_dir) => {
                    let stage_for_record = canonical_path.as_deref().unwrap_or(&candidate);
                    match register_staging_record(records_dir, id, seq, &token, stage_for_record) {
                        Ok((record_path, record_file, recorded_vol)) => {
                            (Some(record_path), Some(record_file), recorded_vol)
                        }
                        Err(err) => {
                            let _ = std::fs::remove_dir_all(stage_for_record);
                            return Err(err);
                        }
                    }
                }
                None => (None, None, None),
            };
            if let Some(canonical) = canonical_path.as_ref() {
                ACTIVE_STAGING_DIRS
                    .lock()
                    .unwrap()
                    .insert(canonical.clone());
            }
            return Ok(Self {
                path: candidate,
                canonical_path,
                token,
                record_path,
                record_file,
                recorded_vol,
                cleaned: false,
            });
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "too many colliding staging directories in {}",
                parent_dir.display()
            ),
        ))
    }

    #[cfg(test)]
    fn path(&self) -> &Path {
        &self.path
    }

    fn file_path(&self, idx: usize) -> PathBuf {
        self.path.join(idx.to_string())
    }

    #[cfg(test)]
    async fn cleanup(mut self) {
        let parts = self.take_cleanup_parts();
        let _ = tokio::task::spawn_blocking(move || {
            cleanup_staging_sync(parts);
        })
        .await;
    }

    fn take_cleanup_parts(&mut self) -> StagingCleanupParts {
        self.cleaned = true;
        StagingCleanupParts {
            path: std::mem::take(&mut self.path),
            canonical_path: self.canonical_path.take(),
            token: std::mem::take(&mut self.token),
            record_path: self.record_path.take(),
            record_file: self.record_file.take(),
            recorded_vol: self.recorded_vol.take(),
        }
    }
}

struct StagingPool {
    stages: Vec<StagingDir>,
}

impl StagingPool {
    async fn create_for_targets(
        dest_dir: &Path,
        id: &str,
        planned_targets: &[PathBuf],
        records_dir: Option<&Path>,
    ) -> Result<(Self, Vec<PathBuf>)> {
        let dest_dir = dest_dir.to_path_buf();
        let id = id.to_string();
        let planned_targets = planned_targets.to_vec();
        let records_dir = records_dir.map(Path::to_path_buf);
        tokio::task::spawn_blocking(move || {
            Self::create_for_targets_sync(&dest_dir, &id, &planned_targets, records_dir.as_deref())
        })
        .await
        .context("staging directory creation task failed")?
        .context("failed to create staging directory")
    }

    fn create_for_targets_sync(
        dest_dir: &Path,
        id: &str,
        planned_targets: &[PathBuf],
        records_dir: Option<&Path>,
    ) -> io::Result<(Self, Vec<PathBuf>)> {
        if planned_targets.is_empty() {
            return Ok((Self { stages: Vec::new() }, Vec::new()));
        }
        if !dest_dir.exists() {
            std::fs::create_dir_all(dest_dir)?;
        }

        let mut volume_cache: HashMap<PathBuf, Option<VolumeKey>> = HashMap::new();
        let mut group_order: Vec<Option<VolumeKey>> = Vec::new();
        let mut groups: HashMap<Option<VolumeKey>, Vec<(usize, PathBuf, PathBuf)>> = HashMap::new();

        for (idx, target) in planned_targets.iter().enumerate() {
            let parent = target
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or(dest_dir);
            let existing = deepest_existing_dir(parent).unwrap_or_else(|| dest_dir.to_path_buf());
            let vol = volume_cache
                .entry(existing.clone())
                .or_insert_with(|| volume_key(&existing))
                .clone();
            if !groups.contains_key(&vol) {
                group_order.push(vol.clone());
            }
            groups
                .entry(vol)
                .or_default()
                .push((idx, target.clone(), existing));
        }

        let mut stages = Vec::with_capacity(group_order.len());
        let mut staged_paths = vec![PathBuf::new(); planned_targets.len()];
        for vol in group_order {
            let Some(items) = groups.remove(&vol) else {
                continue;
            };
            let group_targets: Vec<PathBuf> = items.iter().map(|(_, t, _)| t.clone()).collect();
            let existing_parents: Vec<PathBuf> = items.iter().map(|(_, _, e)| e.clone()).collect();
            let candidates = staging_parent_candidates_for_volume(
                dest_dir,
                &group_targets,
                &existing_parents,
                vol.as_ref(),
                &mut volume_cache,
            );
            let stage = StagingDir::create_in_candidates_sync(
                dest_dir,
                &candidates,
                id,
                planned_targets,
                records_dir,
            )?;
            for (idx, _, _) in items {
                staged_paths[idx] = stage.file_path(idx);
            }
            stages.push(stage);
        }

        Ok((Self { stages }, staged_paths))
    }

    async fn cleanup(mut self) {
        let parts: Vec<_> = self
            .stages
            .iter_mut()
            .map(StagingDir::take_cleanup_parts)
            .collect();
        if parts.is_empty() {
            return;
        }
        let _ = tokio::task::spawn_blocking(move || {
            for parts in parts {
                cleanup_staging_sync(parts);
            }
        })
        .await;
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        if self.cleaned {
            return;
        }
        let parts = self.take_cleanup_parts();
        cleanup_staging_sync(parts);
    }
}

fn is_existing_entry_error(err: &io::Error, path: &Path) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::AlreadyExists | io::ErrorKind::IsADirectory
    ) || (err.kind() == io::ErrorKind::PermissionDenied && std::fs::symlink_metadata(path).is_ok())
}

enum RenameNoReplace {
    Renamed,
    Exists,
    #[cfg(not(windows))]
    Unsupported,
}

fn try_rename_noreplace(src: &Path, dst: &Path) -> io::Result<RenameNoReplace> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        const RENAME_EXCL: libc::c_uint = 0x0000_0004;
        extern "C" {
            fn renamex_np(
                from: *const libc::c_char,
                to: *const libc::c_char,
                flags: libc::c_uint,
            ) -> libc::c_int;
        }

        let src_c = CString::new(src.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "interior NUL in source path")
        })?;
        let dst_c = CString::new(dst.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "interior NUL in target path")
        })?;
        // SAFETY: both CStrings are valid NUL-terminated paths for the duration of the call
        let rc = unsafe { renamex_np(src_c.as_ptr(), dst_c.as_ptr(), RENAME_EXCL) };
        if rc == 0 {
            return Ok(RenameNoReplace::Renamed);
        }
        let err = io::Error::last_os_error();
        if is_existing_entry_error(&err, dst) {
            return Ok(RenameNoReplace::Exists);
        }
        if err.raw_os_error().is_some_and(|code| {
            code == libc::ENOTSUP
                || code == libc::EOPNOTSUPP
                || code == libc::ENOSYS
                || code == libc::EINVAL
        }) {
            return Ok(RenameNoReplace::Unsupported);
        }
        Err(err)
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        const RENAME_NOREPLACE: libc::c_uint = 1;

        let src_c = CString::new(src.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "interior NUL in source path")
        })?;
        let dst_c = CString::new(dst.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "interior NUL in target path")
        })?;
        // SAFETY: both CStrings are valid NUL-terminated paths for the duration of the syscall
        let rc = unsafe {
            libc::syscall(
                libc::SYS_renameat2,
                libc::AT_FDCWD,
                src_c.as_ptr(),
                libc::AT_FDCWD,
                dst_c.as_ptr(),
                RENAME_NOREPLACE,
            )
        };
        if rc == 0 {
            return Ok(RenameNoReplace::Renamed);
        }
        let err = io::Error::last_os_error();
        if is_existing_entry_error(&err, dst) {
            return Ok(RenameNoReplace::Exists);
        }
        if err.raw_os_error().is_some_and(|code| {
            code == libc::EINVAL
                || code == libc::ENOSYS
                || code == libc::ENOTSUP
                || code == libc::EOPNOTSUPP
        }) {
            return Ok(RenameNoReplace::Unsupported);
        }
        Err(err)
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::MoveFileExW;

        let src_w: Vec<u16> = src.as_os_str().encode_wide().chain(Some(0)).collect();
        let dst_w: Vec<u16> = dst.as_os_str().encode_wide().chain(Some(0)).collect();
        // SAFETY: both UTF-16 slices are NUL-terminated for the duration of MoveFileExW
        let ok = unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), 0) };
        if ok != 0 {
            return Ok(RenameNoReplace::Renamed);
        }
        let err = io::Error::last_os_error();
        if is_existing_entry_error(&err, dst) {
            return Ok(RenameNoReplace::Exists);
        }
        Err(err)
    }

    #[cfg(not(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "linux",
        target_os = "android",
        target_os = "windows"
    )))]
    {
        let _ = (src, dst);
        Ok(RenameNoReplace::Unsupported)
    }
}

fn copy_reader_with_cancel(
    src: &mut std::fs::File,
    dst: &mut std::fs::File,
    cancel: Option<&CancelSignal>,
) -> io::Result<()> {
    let mut buf = [0u8; 64 * 1024];
    loop {
        if cancel.is_some_and(CancelSignal::is_cancelled) {
            return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
        }
        let n = src.read(&mut buf)?;
        if n == 0 {
            break;
        }
        dst.write_all(&buf[..n])?;
    }
    dst.flush()
}

fn probe_atomic_noreplace_in_dir(stage_dir: &Path) -> io::Result<()> {
    let probe_src = stage_dir.join(".probe-src");
    let probe_dst = stage_dir.join(".probe-dst");
    drop(
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&probe_src)?,
    );
    let result = match std::fs::hard_link(&probe_src, &probe_dst) {
        Ok(()) => Ok(()),
        Err(_) => match try_rename_noreplace(&probe_src, &probe_dst) {
            Ok(RenameNoReplace::Renamed | RenameNoReplace::Exists) => Ok(()),
            #[cfg(not(windows))]
            Ok(RenameNoReplace::Unsupported) => Err(io::Error::new(
                io::ErrorKind::Unsupported,
                format!(
                    "destination filesystem does not support atomic no-replace publication in {}",
                    stage_dir.display()
                ),
            )),
            Err(err) => Err(err),
        },
    };
    let _ = std::fs::remove_file(&probe_src);
    let _ = std::fs::remove_file(&probe_dst);
    result
}

fn copy_file_with_cancel(
    src_path: &Path,
    dst: &mut std::fs::File,
    cancel: Option<&CancelSignal>,
) -> io::Result<()> {
    let mut src = std::fs::File::open(src_path)?;
    copy_reader_with_cancel(&mut src, dst, cancel)
}

fn stage_payload_on_target_fs(
    staged_path: &Path,
    target_parent: &Path,
    target: &Path,
    id: &str,
    records_dir: Option<&Path>,
    cancel: Option<&CancelSignal>,
) -> io::Result<(StagingDir, PathBuf)> {
    let local_stage =
        StagingDir::create_in_parent_sync(target_parent, id, &[target.to_path_buf()], records_dir)?;
    let local_payload = local_stage.file_path(0);
    let mut dst = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&local_payload)?;
    copy_file_with_cancel(staged_path, &mut dst, cancel)?;
    risuko_util::sync_all(&dst)?;
    drop(dst);
    Ok((local_stage, local_payload))
}

fn try_publish_file_fallback_inner(
    staged_path: &Path,
    candidate: &Path,
    cancel: Option<&CancelSignal>,
) -> io::Result<bool> {
    if cancel.is_some_and(CancelSignal::is_cancelled) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    match try_rename_noreplace(staged_path, candidate) {
        Ok(RenameNoReplace::Renamed) => Ok(true),
        Ok(RenameNoReplace::Exists) => Ok(false),
        Err(err) => Err(err),
        #[cfg(not(windows))]
        Ok(RenameNoReplace::Unsupported) => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!(
                "destination filesystem does not support atomic no-replace publication for {}",
                candidate.display()
            ),
        )),
    }
}

#[cfg(test)]
fn try_publish_file_fallback_sync(staged_path: &Path, candidate: &Path) -> io::Result<bool> {
    try_publish_file_fallback_inner(staged_path, candidate, None)
}

fn try_publish_file_inner(
    staged_path: &Path,
    candidate: &Path,
    cancel: Option<&CancelSignal>,
) -> io::Result<bool> {
    if cancel.is_some_and(CancelSignal::is_cancelled) {
        return Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled"));
    }
    match std::fs::hard_link(staged_path, candidate) {
        Ok(()) => {
            let _ = std::fs::remove_file(staged_path);
            Ok(true)
        }
        Err(err) if is_existing_entry_error(&err, candidate) => Ok(false),
        Err(err)
            if matches!(
                err.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::CrossesDevices
            ) =>
        {
            Err(err)
        }
        Err(_) => try_publish_file_fallback_inner(staged_path, candidate, cancel),
    }
}

fn publish_staged_file_with_candidates(
    staged_path: &Path,
    target: &Path,
    cancel: Option<&CancelSignal>,
) -> io::Result<PathBuf> {
    if try_publish_file_inner(staged_path, target, cancel)? {
        return Ok(target.to_path_buf());
    }
    let parent = target.parent().map(Path::to_path_buf).unwrap_or_default();
    let stem = target
        .file_stem()
        .map(|s| s.to_string_lossy().to_string())
        .unwrap_or_else(|| "file".to_string());
    let ext = target
        .extension()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty());
    for n in 1..=9999 {
        let name = match &ext {
            Some(ext) => format!("{stem} ({n}).{ext}"),
            None => format!("{stem} ({n})"),
        };
        let candidate = parent.join(name);
        if try_publish_file_inner(staged_path, &candidate, cancel)? {
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("too many colliding files for {}", target.display()),
    ))
}

fn publish_staged_file_sync(
    staged_path: &Path,
    target: PathBuf,
    id: &str,
    records_dir: Option<&Path>,
    cancel: Option<&CancelSignal>,
) -> io::Result<PathBuf> {
    validate_publish_target(&target)?;
    match publish_staged_file_with_candidates(staged_path, &target, cancel) {
        Ok(published) => Ok(published),
        Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {
            let parent = target
                .parent()
                .filter(|p| !p.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."));
            let (_local_stage, local_payload) =
                stage_payload_on_target_fs(staged_path, parent, &target, id, records_dir, cancel)?;
            let published = publish_staged_file_with_candidates(&local_payload, &target, cancel)?;
            let _ = std::fs::remove_file(staged_path);
            Ok(published)
        }
        Err(err) => Err(err),
    }
}

async fn publish_staged_files(
    staged_entries: Vec<(PathBuf, PathBuf)>,
    id: String,
    records_dir: Option<PathBuf>,
    cancel: Arc<CancelSignal>,
) -> Result<bool> {
    let staged_paths: Vec<_> = staged_entries
        .iter()
        .map(|(path, _)| path.clone())
        .collect();
    // Windows cannot remove a file from a FAT drive while a flush still holds it open
    let abort = (!cfg!(windows)).then(|| Arc::clone(&cancel));
    let stop = Arc::clone(&cancel);
    let flushed = run_bounded_groups(staged_paths, FLUSH_JOBS, abort, move |path| {
        let stop = Arc::clone(&stop);
        async move {
            if !stop.is_cancelled() {
                tokio::task::spawn_blocking(move || risuko_util::sync_path(&path)).await??;
            }
            Ok(())
        }
    })
    .await;
    if cancel.is_cancelled() {
        return Ok(false);
    }
    flushed.context("failed to flush received file")?;
    tokio::task::spawn_blocking(move || -> io::Result<bool> {
        let mut created_dirs: HashSet<PathBuf> = HashSet::new();
        for (staged_path, target) in staged_entries {
            if cancel.is_cancelled() {
                return Ok(false);
            }
            validate_publish_target(&target)?;
            if let Some(parent) = target.parent() {
                if !parent.as_os_str().is_empty() && !created_dirs.contains(parent) {
                    if !parent.is_dir() {
                        std::fs::create_dir_all(parent)?;
                    }
                    created_dirs.insert(parent.to_path_buf());
                }
            }
            if cancel.is_cancelled() {
                return Ok(false);
            }
            match publish_staged_file_sync(
                &staged_path,
                target,
                &id,
                records_dir.as_deref(),
                Some(&cancel),
            ) {
                Ok(_) => {}
                Err(err) if err.kind() == io::ErrorKind::Interrupted && cancel.is_cancelled() => {
                    return Ok(false);
                }
                Err(err) => return Err(err),
            }
        }
        Ok(true)
    })
    .await
    .context("staged file publication task failed")?
    .context("failed to publish received file")
}

async fn export_hash_group(
    blobs: &Blobs,
    hash: Hash,
    staged_paths: Vec<PathBuf>,
    cancel: Option<Arc<CancelSignal>>,
) -> Result<()> {
    for staged_path in staged_paths {
        if cancel.as_deref().is_some_and(CancelSignal::is_cancelled) {
            anyhow::bail!("cancelled");
        }
        let export = export_staged_file(blobs, hash, staged_path);
        if let Some(cancel) = cancel.as_deref() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => anyhow::bail!("cancelled"),
                res = export => {
                    res?;
                }
            }
        } else {
            export.await?;
        }
    }
    Ok(())
}

async fn export_staged_file(blobs: &Blobs, hash: Hash, target: PathBuf) -> Result<()> {
    let export = |mode| {
        blobs.export_with_opts(ExportOptions {
            hash,
            mode,
            target: target.clone(),
        })
    };
    // iroh-blobs 0.104 only copies on error 18, Windows reports another drive as 17
    if export(ExportMode::TryReference).await.is_err() {
        export(ExportMode::Copy).await?;
    }
    Ok(())
}

async fn run_bounded_groups<T, F, Fut>(
    groups: impl IntoIterator<Item = T>,
    concurrency: usize,
    cancel: Option<Arc<CancelSignal>>,
    mut run_group: F,
) -> Result<()>
where
    F: FnMut(T) -> Fut,
    Fut: std::future::Future<Output = Result<()>> + Send + 'static,
{
    let concurrency = concurrency.max(1);
    let mut iter = groups.into_iter();
    let mut set = tokio::task::JoinSet::new();

    for _ in 0..concurrency {
        if cancel.as_deref().is_some_and(CancelSignal::is_cancelled) {
            set.shutdown().await;
            anyhow::bail!("cancelled");
        }
        let Some(group) = iter.next() else {
            break;
        };
        set.spawn(run_group(group));
    }

    loop {
        let next = if let Some(cancel) = cancel.as_deref() {
            tokio::select! {
                biased;
                _ = cancel.cancelled() => {
                    set.shutdown().await;
                    anyhow::bail!("cancelled");
                }
                res = set.join_next() => res,
            }
        } else {
            set.join_next().await
        };
        let Some(res) = next else {
            break;
        };
        match res {
            Ok(Ok(())) => {
                if cancel.as_deref().is_some_and(CancelSignal::is_cancelled) {
                    set.shutdown().await;
                    anyhow::bail!("cancelled");
                }
                if let Some(group) = iter.next() {
                    set.spawn(run_group(group));
                }
            }
            Ok(Err(err)) => {
                set.shutdown().await;
                return Err(err);
            }
            Err(err) => {
                set.shutdown().await;
                return Err(err.into());
            }
        }
    }

    Ok(())
}

async fn export_staged_groups(
    store: &Store,
    planned_exports: Vec<(Hash, PathBuf)>,
    concurrency: usize,
    cancel: Option<Arc<CancelSignal>>,
) -> Result<()> {
    let groups = group_targets_by_hash(planned_exports);
    if groups.len() <= 1 {
        if let Some((child, staged_paths)) = groups.into_iter().next() {
            export_hash_group(store.blobs(), child, staged_paths, cancel).await?;
        }
        return Ok(());
    }

    run_bounded_groups(
        groups,
        concurrency,
        cancel.clone(),
        |(child, staged_paths)| {
            let blobs = store.blobs().clone();
            let cancel = cancel.clone();
            async move { export_hash_group(&blobs, child, staged_paths, cancel).await }
        },
    )
    .await
}

fn group_targets_by_hash<T>(items: Vec<(Hash, T)>) -> Vec<(Hash, Vec<T>)> {
    let mut groups: Vec<(Hash, Vec<T>)> = Vec::new();
    let mut by_hash: HashMap<Hash, usize> = HashMap::new();
    for (hash, target) in items {
        if let Some(&idx) = by_hash.get(&hash) {
            groups[idx].1.push(target);
        } else {
            by_hash.insert(hash, groups.len());
            groups.push((hash, vec![target]));
        }
    }
    groups
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "file".to_string())
}

fn sanitize_rel_path(name: &str) -> PathBuf {
    let mut out = PathBuf::new();
    for component in name.split(['/', '\\']) {
        let component: String = component
            .trim()
            .chars()
            .map(|c| {
                if c.is_control()
                    || risuko_util::is_invisible_format_char(c)
                    || matches!(c, ':' | '<' | '>' | '|' | '?' | '*' | '"')
                {
                    '_'
                } else {
                    c
                }
            })
            .collect();
        if component.is_empty() || component == "." || component == ".." {
            continue;
        }
        if risuko_util::is_windows_device_name(&component)
            || component.to_ascii_lowercase().starts_with(STAGING_PREFIX)
        {
            out.push(format!("_{component}"));
            continue;
        }
        out.push(component);
    }
    if out.as_os_str().is_empty() {
        out.push("risuko-received");
    }
    out
}

fn is_valid_transfer_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

const ANNOUNCED_SLACK: u64 = 4 * 1024 * 1024;
const COLLECTION_ENTRY_OVERHEAD: u64 = 40;

fn announced_limit(files: &[FileMeta]) -> u64 {
    let total = files
        .iter()
        .try_fold(0u64, |sum, f| sum.checked_add(f.size))
        .unwrap_or(u64::MAX);
    let entries = files
        .iter()
        .try_fold(0u64, |sum, f| {
            let overhead = (f.name.len() as u64).checked_add(COLLECTION_ENTRY_OVERHEAD)?;
            sum.checked_add(overhead)
        })
        .unwrap_or(u64::MAX);
    total
        .saturating_add(total / 8)
        .saturating_add(entries)
        .saturating_add(ANNOUNCED_SLACK)
}

fn exceeds_announced(received: u64, limit: u64) -> bool {
    received > limit
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rel_path_neutralises_device_names() {
        assert_eq!(sanitize_rel_path("a/CON.txt"), PathBuf::from("a/_CON.txt"));
        assert_eq!(sanitize_rel_path("../x/y"), PathBuf::from("x/y"));
    }

    #[test]
    fn rel_path_keeps_components_with_reserved_characters() {
        assert_eq!(
            sanitize_rel_path("logs/run-12:30:01.txt"),
            PathBuf::from("logs/run-12_30_01.txt")
        );
        assert_eq!(sanitize_rel_path("a:b.txt"), PathBuf::from("a_b.txt"));
        assert_eq!(
            sanitize_rel_path("C:\\x\\y?.txt"),
            PathBuf::from("C_/x/y_.txt")
        );
    }

    #[test]
    fn rel_path_replaces_invisible_format_chars() {
        let spoofed = sanitize_rel_path("invoice\u{202E}fdp.exe");
        let spoofed = spoofed.to_string_lossy();
        assert!(!spoofed.chars().any(risuko_util::is_invisible_format_char));
        assert!(spoofed.ends_with(".exe"));

        let hidden = sanitize_rel_path("a\u{200B}b\u{2066}c.txt");
        assert!(!hidden
            .to_string_lossy()
            .chars()
            .any(risuko_util::is_invisible_format_char));

        assert_eq!(
            sanitize_rel_path("レポート.pdf"),
            PathBuf::from("レポート.pdf")
        );
    }

    #[test]
    fn transfer_id_validation() {
        assert!(is_valid_transfer_id("3f2b6c1e-8d4a-4c1b-9e0f-1a2b3c4d5e6f"));
        assert!(is_valid_transfer_id("abc_123"));
        for bad in ["", "../x", "a/b", "a\\b", "..", &"a".repeat(65), "a b"] {
            assert!(!is_valid_transfer_id(bad), "{bad:?}");
        }
    }

    fn meta(name: &str, size: u64) -> FileMeta {
        FileMeta {
            name: name.to_string(),
            size,
        }
    }

    #[test]
    fn announced_size_allowance() {
        let files = [meta("a", 1000)];
        let limit = announced_limit(&files);
        let allowance = 1000 / 8 + 4 * 1024 * 1024 + 1 + COLLECTION_ENTRY_OVERHEAD;
        assert_eq!(limit, 1000 + allowance);
        assert!(!exceeds_announced(1000, limit));
        assert!(!exceeds_announced(limit, limit));
        assert!(exceeds_announced(limit + 1, limit));

        let huge = announced_limit(&[meta("a", u64::MAX)]);
        assert!(!exceeds_announced(u64::MAX, huge));
    }

    #[test]
    fn announced_zero_size_still_has_a_limit() {
        let limit = announced_limit(&[meta("empty", 0)]);
        assert!(exceeds_announced(u64::MAX, limit));
        assert!(exceeds_announced(limit + 1, limit));
        assert!(exceeds_announced(10 * 1024 * 1024, announced_limit(&[])));
    }

    #[test]
    fn announced_limit_covers_collection_metadata_of_many_files() {
        let name = "photos/2024/holiday/IMG_000000.jpg";
        let files: Vec<FileMeta> = (0..200_000).map(|_| meta(name, 0)).collect();
        let count = files.len() as u64;
        let hash_seq = 32 * (count + 1);
        let names = 13 + 3 + count * (name.len() as u64 + 1);
        assert!(hash_seq + names > ANNOUNCED_SLACK);
        assert!(!exceeds_announced(
            hash_seq + names,
            announced_limit(&files)
        ));
    }

    #[test]
    fn receiver_forces_final_progress_emit() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut last_emit = Some(Instant::now());
        emit_receive_progress(&tx, "t1", &mut last_emit, 100, 100, true);

        let env = rx
            .try_recv()
            .expect("forced final emit must punch through the throttle");
        assert_eq!(env.id, "t1");
        assert!(matches!(
            env.event,
            ShareEvent::Progress {
                transferred: 100,
                total: 100
            }
        ));
    }

    #[test]
    fn sweep_removes_only_transfer_dirs() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["send-a", "recv-b", "keep"] {
            std::fs::create_dir(dir.path().join(name)).unwrap();
            std::fs::write(dir.path().join(name).join("f"), b"x").unwrap();
        }
        let mut stale = stale_dirs(dir.path());
        stale.sort();
        assert_eq!(
            stale,
            [dir.path().join("recv-b"), dir.path().join("send-a")]
        );
    }

    #[tokio::test]
    async fn abort_on_drop_stops_task() {
        let task = tokio::spawn(std::future::pending::<()>());
        let abort = task.abort_handle();
        drop(AbortOnDrop(task));
        tokio::task::yield_now().await;
        assert!(abort.is_finished());
    }

    #[tokio::test]
    async fn the_warmup_task_ends_when_its_guard_is_dropped() {
        let endpoint = endpoint_builder().bind().await.unwrap();
        let task = spawn_online_warmup(endpoint.clone());
        let handle = task.abort_handle();
        tokio::task::yield_now().await;
        assert!(!handle.is_finished());

        drop(AbortOnDrop(task));
        tokio::time::timeout(Duration::from_secs(5), async {
            while !handle.is_finished() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("warm-up task outlived its guard");
    }

    async fn direct_addr(endpoint: &Endpoint) -> iroh::EndpointAddr {
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let addr = endpoint.addr();
                if addr.ip_addrs().next().is_some() {
                    return addr;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("endpoint never reported a direct address")
    }

    #[tokio::test]
    async fn test_endpoints_connect_over_loopback_without_relays() {
        const ALPN: &[u8] = b"risuko-share-test";
        let server = endpoint_builder()
            .alpns(vec![ALPN.to_vec()])
            .bind()
            .await
            .unwrap();
        let client = endpoint_builder().bind().await.unwrap();

        let addr = direct_addr(&server).await;
        assert_eq!(addr.relay_urls().count(), 0);
        assert!(addr.ip_addrs().all(|a| a.ip().is_loopback()));

        let accept = tokio::spawn({
            let server = server.clone();
            async move {
                let conn = server.accept().await.unwrap().await.unwrap();
                conn.remote_id()
            }
        });
        let conn = tokio::time::timeout(Duration::from_secs(10), client.connect(addr, ALPN))
            .await
            .expect("connect timed out")
            .unwrap();
        assert_eq!(conn.remote_id(), server.id());
        assert_eq!(accept.await.unwrap(), client.id());
    }

    async fn wait_for_outcome(
        events: &mut tokio::sync::mpsc::UnboundedReceiver<ShareEnvelope>,
        id: &str,
    ) -> ShareEvent {
        tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                let envelope = events.recv().await.expect("event channel closed");
                if envelope.id == id
                    && matches!(
                        envelope.event,
                        ShareEvent::Completed | ShareEvent::Error { .. }
                    )
                {
                    return envelope.event;
                }
            }
        })
        .await
        .expect("receive did not finish")
    }

    async fn wait_until_gone(path: &Path) {
        tokio::time::timeout(Duration::from_secs(10), async {
            while tokio::fs::try_exists(path).await.unwrap_or(true) {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .unwrap_or_else(|_| panic!("{path:?} was not removed"));
    }

    fn files_under(root: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        let mut dirs = vec![root.to_path_buf()];
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap() {
                let entry = entry.unwrap();
                if entry.file_type().unwrap().is_dir() {
                    dirs.push(entry.path());
                } else {
                    files.push(entry.path().strip_prefix(root).unwrap().to_path_buf());
                }
            }
        }
        files.sort();
        files
    }

    #[tokio::test]
    async fn a_received_collection_lands_in_the_destination_with_safe_names() {
        let sending = tempfile::tempdir().unwrap();
        let receiving = tempfile::tempdir().unwrap();
        let src = sending.path().join("src");
        std::fs::create_dir_all(src.join("album/inner")).unwrap();
        std::fs::write(src.join("plain.txt"), b"incoming plain").unwrap();
        std::fs::write(src.join("album/inner/deep.txt"), b"deep").unwrap();
        std::fs::write(src.join("re\u{200B}port.txt"), b"report").unwrap();
        let dest = receiving.path().join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("plain.txt"), b"already here").unwrap();
        let data = receiving.path().join("data");

        let (send_tx, _send_rx) = tokio::sync::mpsc::unbounded_channel();
        let sender = ShareManager::new(sending.path().join("data"), send_tx);
        let info = sender
            .start_send(
                "t1".to_string(),
                vec![
                    src.join("plain.txt"),
                    src.join("album"),
                    src.join("re\u{200B}port.txt"),
                ],
            )
            .await
            .unwrap();

        let (recv_tx, mut recv_rx) = tokio::sync::mpsc::unbounded_channel();
        let receiver = ShareManager::new(data.clone(), recv_tx);
        receiver
            .start_receive("t1".to_string(), info.ticket, dest.clone(), info.files)
            .unwrap();

        let outcome = wait_for_outcome(&mut recv_rx, "t1").await;
        assert!(matches!(outcome, ShareEvent::Completed), "{outcome:?}");
        wait_until_gone(&data.join("recv-t1")).await;

        assert_eq!(
            std::fs::read(dest.join("plain.txt")).unwrap(),
            b"already here"
        );
        assert_eq!(
            std::fs::read(dest.join("plain (1).txt")).unwrap(),
            b"incoming plain"
        );
        assert_eq!(
            std::fs::read(dest.join("album/inner/deep.txt")).unwrap(),
            b"deep"
        );
        assert_eq!(std::fs::read(dest.join("re_port.txt")).unwrap(), b"report");
        assert_eq!(
            files_under(receiving.path()),
            [
                "dest/album/inner/deep.txt",
                "dest/plain (1).txt",
                "dest/plain.txt",
                "dest/re_port.txt",
            ]
            .map(PathBuf::from)
        );
        sender.cancel("t1").await;
    }

    #[tokio::test]
    async fn a_transfer_larger_than_announced_is_aborted() {
        let sending = tempfile::tempdir().unwrap();
        let receiving = tempfile::tempdir().unwrap();
        let big = sending.path().join("big.bin");
        let sent = 6 * 1024 * 1024;
        std::fs::write(&big, vec![7u8; sent]).unwrap();
        let dest = receiving.path().join("dest");
        let data = receiving.path().join("data");

        let (send_tx, _send_rx) = tokio::sync::mpsc::unbounded_channel();
        let sender = ShareManager::new(sending.path().join("data"), send_tx);
        let info = sender
            .start_send("t2".to_string(), vec![big])
            .await
            .unwrap();
        let announced: Vec<FileMeta> = info.files.iter().map(|f| meta(&f.name, 1024)).collect();
        assert!(exceeds_announced(sent as u64, announced_limit(&announced)));

        let (recv_tx, mut recv_rx) = tokio::sync::mpsc::unbounded_channel();
        let receiver = ShareManager::new(data.clone(), recv_tx);
        receiver
            .start_receive("t2".to_string(), info.ticket, dest.clone(), announced)
            .unwrap();

        match wait_for_outcome(&mut recv_rx, "t2").await {
            ShareEvent::Error { message } => {
                assert_eq!(message, "sender sent more data than it announced")
            }
            other => panic!("{other:?}"),
        }
        wait_until_gone(&data.join("recv-t2")).await;
        assert_eq!(files_under(receiving.path()), Vec::<PathBuf>::new());
        sender.cancel("t2").await;
    }

    #[tokio::test]
    async fn sender_progress_counts_every_file_of_a_request() {
        use iroh_blobs::provider::{
            events::{TransferCompleted, TransferProgress, TransferStarted},
            TransferStats,
        };

        let (updates, rx) = irpc::channel::mpsc::channel::<RequestUpdate>(1);
        let (events, mut seen) = tokio::sync::mpsc::unbounded_channel();
        let tracker = Arc::new(Mutex::new(SendProgressTracker {
            total: 200,
            finished: 0,
            current_end: 0,
            last_emit: Instant::now(),
        }));
        watch_send_request(
            rx,
            2,
            "t".to_string(),
            events,
            Arc::new(AtomicBool::new(false)),
            tracker,
        );

        let started = |index, size| -> RequestUpdate {
            let hash = Hash::EMPTY;
            TransferStarted { index, hash, size }.into()
        };
        let sent = |end_offset| -> RequestUpdate { TransferProgress { end_offset }.into() };
        let completed: RequestUpdate = TransferCompleted {
            stats: Box::new(TransferStats {
                payload_bytes_sent: 96 + 50 + 200,
                other_bytes_sent: 0,
                other_bytes_read: 0,
                duration: Duration::ZERO,
            }),
        }
        .into();
        let steps = [
            (started(0, 96), 0),
            (sent(96), 0),
            (started(1, 50), 0),
            (sent(50), 0),
            (started(2, 100), 0),
            (sent(100), 100),
            (started(3, 100), 100),
            (sent(60), 160),
            (completed, 200),
        ];
        for (step, (update, expected)) in steps.into_iter().enumerate() {
            tokio::time::sleep(PROGRESS_EMIT_INTERVAL).await;
            updates.send(update).await.unwrap();
            let envelope = tokio::time::timeout(Duration::from_secs(5), seen.recv())
                .await
                .expect("no progress event")
                .unwrap();
            let ShareEvent::Progress { transferred, .. } = envelope.event else {
                panic!("{envelope:?}");
            };
            assert_eq!(transferred, expected, "step {step}");
        }
    }

    // a stalled client sends no ACKs or new credit, so only the initial windows carry data
    #[tokio::test]
    async fn the_receive_window_holds_a_fast_long_path() {
        const ALPN: &[u8] = b"risuko-share-window-test";
        const PAYLOAD: usize = 3 << 20;
        let server = bind_endpoint().await.unwrap();
        server.set_alpns(vec![ALPN.to_vec()]);
        let addr = direct_addr(&server).await;

        let (asked_tx, asked_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let client = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let endpoint = receive_endpoint_builder().bind().await.unwrap();
                let conn = endpoint.connect(addr, ALPN).await.unwrap();
                let (mut send, _recv) = conn.open_bi().await.unwrap();
                send.write_all(b"?").await.unwrap();
                asked_rx.await.unwrap();
                let _ = release_rx.recv();
            });
        });

        let conn = server.accept().await.unwrap().await.unwrap();
        let (mut send, mut recv) = conn.accept_bi().await.unwrap();
        recv.read_exact(&mut [0u8; 1]).await.unwrap();
        asked_tx.send(()).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;

        let written =
            tokio::time::timeout(Duration::from_secs(10), send.write_all(&vec![0u8; PAYLOAD]))
                .await;
        release_tx.send(()).unwrap();
        client.join().unwrap();
        written.expect("the window is too small").unwrap();
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn export_copies_when_the_store_file_cannot_be_renamed() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let blobs_dir = dir.path().join("store");
        let store: Store = FsStore::load(&blobs_dir).await.unwrap().into();
        let payload = vec![0xCDu8; 32 * 1024];
        let src = dir.path().join("src.bin");
        std::fs::write(&src, &payload).unwrap();
        let added = store
            .blobs()
            .add_path_with_opts(AddPathOptions {
                path: src,
                mode: ImportMode::Copy,
                format: BlobFormat::Raw,
            })
            .await
            .unwrap();
        store.wait_idle().await.unwrap();

        let owned = blobs_dir.join("data");
        let locked = std::fs::Permissions::from_mode(0o500);
        std::fs::set_permissions(&owned, locked).unwrap();
        let target = dir.path().join("out.bin");
        let result =
            export_staged_groups(&store, vec![(added.hash, target.clone())], 1, None).await;
        std::fs::set_permissions(&owned, std::fs::Permissions::from_mode(0o700)).unwrap();
        let _ = store.shutdown().await;

        result.unwrap();
        assert_eq!(std::fs::read(target).unwrap(), payload);
    }

    #[tokio::test]
    async fn nothing_is_published_when_a_staged_file_cannot_be_flushed() {
        let dir = tempfile::tempdir().unwrap();
        let staged = dir.path().join("staged");
        std::fs::write(&staged, b"payload").unwrap();
        let first = dir.path().join("first.bin");
        let entries = vec![
            (staged, first.clone()),
            (dir.path().join("missing"), dir.path().join("second.bin")),
        ];

        let cancel = Arc::new(CancelSignal::new());
        let result = publish_staged_files(entries, "flush".to_string(), None, cancel).await;

        assert!(result.is_err());
        assert!(!first.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_a_preparing_send_stops_the_import() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let big = dir.path().join("big.bin");
        // sparse, and far too large to hash within the time limit
        std::fs::File::create(&big)
            .unwrap()
            .set_len(64 << 30)
            .unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let manager = Arc::new(ShareManager::new(data.clone(), tx));
        let send = tokio::spawn({
            let manager = manager.clone();
            async move { manager.start_send("prep".to_string(), vec![big]).await }
        });

        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert!(!send.is_finished());
        manager.cancel("prep").await;

        let err = tokio::time::timeout(Duration::from_secs(4), send)
            .await
            .expect("send kept preparing")
            .unwrap()
            .unwrap_err();
        assert_eq!(err.to_string(), "Share cancelled");
        assert_eq!(std::fs::read_dir(&data).unwrap().count(), 0);
        assert!(manager.active.lock().unwrap().is_empty());
        assert!(manager.preparing.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn publish_staged_file_tracks_collisions_matches_filesystem_identity_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path();
        std::fs::write(dest.join("plain.txt"), b"existing").unwrap();
        std::fs::create_dir(dest.join("subdir")).unwrap();

        let staging = StagingDir::create_in(dest, "pub-test").await.unwrap();
        let staging_path = staging.path().to_path_buf();
        assert!(staging_path.is_dir());
        assert!(staging_path
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with(".risuko-share-stage-pub-test-"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&staging_path)
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o700);
        }

        let mut next_idx = 0usize;
        let mut publish = |target: PathBuf, content: &[u8]| -> PathBuf {
            let staged = staging.file_path(next_idx);
            next_idx += 1;
            std::fs::write(&staged, content).unwrap();
            let published =
                publish_staged_file_sync(&staged, target, "pub-test", None, None).unwrap();
            assert!(
                !staged.exists(),
                "staged file should be removed after publish"
            );
            assert_eq!(std::fs::read(&published).unwrap(), content);
            published
        };

        let first = publish(dest.join("plain.txt"), b"first");
        let second = publish(dest.join("plain.txt"), b"second");
        let colliding_suffix = publish(dest.join("plain (1).txt"), b"suffix");
        let untouched = publish(dest.join("unique.txt"), b"unique");
        let dir_collision = publish(dest.join("subdir"), b"dir-file");

        assert_eq!(first, dest.join("plain (1).txt"));
        assert_eq!(second, dest.join("plain (2).txt"));
        assert_eq!(colliding_suffix, dest.join("plain (1) (1).txt"));
        assert_eq!(untouched, dest.join("unique.txt"));
        assert_eq!(dir_collision, dest.join("subdir (1)"));

        let case_collides = std::fs::symlink_metadata(dest.join("UNIQUE.TXT")).is_ok();
        let upper = publish(dest.join("UNIQUE.TXT"), b"upper");
        if case_collides {
            assert_eq!(upper, dest.join("UNIQUE (1).TXT"));
        } else {
            assert_eq!(upper, dest.join("UNIQUE.TXT"));
        }
        assert_eq!(std::fs::read(dest.join("unique.txt")).unwrap(), b"unique");

        let nfc = publish(dest.join("\u{00E9}.txt"), b"nfc");
        assert_eq!(nfc, dest.join("\u{00E9}.txt"));
        let unicode_collides = std::fs::symlink_metadata(dest.join("e\u{0301}.txt")).is_ok();
        let nfd = publish(dest.join("e\u{0301}.txt"), b"nfd");
        if unicode_collides {
            assert_eq!(nfd, dest.join("e\u{0301} (1).txt"));
        } else {
            assert_eq!(nfd, dest.join("e\u{0301}.txt"));
        }

        let bare = publish(dest.join("trailing"), b"bare");
        assert_eq!(bare, dest.join("trailing"));
        let dot_collides = std::fs::symlink_metadata(dest.join("trailing.")).is_ok();
        let dotted = publish(dest.join("trailing."), b"dotted");
        if dot_collides {
            assert_eq!(dotted, dest.join("trailing (1)"));
        } else {
            assert_eq!(dotted, dest.join("trailing."));
        }

        let fallback_staged = staging.file_path(next_idx);
        next_idx += 1;
        std::fs::write(&fallback_staged, b"fallback-payload").unwrap();
        #[cfg(unix)]
        let staged_ino = {
            use std::os::unix::fs::MetadataExt;
            std::fs::metadata(&fallback_staged).unwrap().ino()
        };
        assert!(
            !try_publish_file_fallback_sync(&fallback_staged, &dest.join("plain.txt")).unwrap()
        );
        assert!(!try_publish_file_fallback_sync(&fallback_staged, &dest.join("subdir")).unwrap());
        assert!(fallback_staged.exists());
        assert!(
            try_publish_file_fallback_sync(&fallback_staged, &dest.join("fallback.txt")).unwrap()
        );
        assert!(!fallback_staged.exists());
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            assert_eq!(
                std::fs::metadata(dest.join("fallback.txt")).unwrap().ino(),
                staged_ino
            );
        }
        assert_eq!(
            std::fs::read(dest.join("fallback.txt")).unwrap(),
            b"fallback-payload"
        );

        // Dropping StagingDir cleans up the staging directory and any unpublished files
        let leftover = staging.file_path(next_idx);
        std::fs::write(&leftover, b"leftover").unwrap();
        assert!(leftover.exists());
        drop(staging);
        assert!(!staging_path.exists());

        assert_eq!(std::fs::read(dest.join("plain.txt")).unwrap(), b"existing");
    }

    #[tokio::test]
    async fn run_bounded_groups_stops_before_starting_next_group_after_failure_at_concurrency_one()
    {
        let started = Arc::new(Mutex::new(Vec::new()));
        let err = run_bounded_groups(0..3usize, 1, None, |idx| {
            let started = started.clone();
            async move {
                started.lock().unwrap().push(idx);
                if idx == 0 {
                    anyhow::bail!("group 0 failed");
                }
                Ok(())
            }
        })
        .await
        .unwrap_err();

        assert_eq!(err.to_string(), "group 0 failed");
        assert_eq!(*started.lock().unwrap(), vec![0]);
    }

    #[tokio::test]
    async fn run_bounded_groups_bounds_concurrency_and_skips_queued_groups_on_error() {
        let started = Arc::new(Mutex::new(Vec::new()));
        let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let max_active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let first_started = Arc::new(tokio::sync::Notify::new());

        let err = run_bounded_groups(0..4usize, 2, None, |idx| {
            let started = started.clone();
            let active = active.clone();
            let max_active = max_active.clone();
            let first_started = first_started.clone();
            async move {
                started.lock().unwrap().push(idx);
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                max_active.fetch_max(current, Ordering::SeqCst);
                if idx == 0 {
                    first_started.notify_one();
                    std::future::pending::<()>().await;
                }
                if idx == 1 {
                    first_started.notified().await;
                    active.fetch_sub(1, Ordering::SeqCst);
                    anyhow::bail!("group 1 failed");
                }
                active.fetch_sub(1, Ordering::SeqCst);
                Ok(())
            }
        })
        .await
        .unwrap_err();

        assert_eq!(err.to_string(), "group 1 failed");
        assert!(max_active.load(Ordering::SeqCst) <= 2);
        let mut started = started.lock().unwrap().clone();
        started.sort();
        assert_eq!(started, vec![0, 1]);
    }

    #[tokio::test]
    async fn export_staged_groups_at_concurrency_one_does_not_export_second_group_after_error() {
        let dir = tempfile::tempdir().unwrap();
        let blobs_dir = dir.path().join("store");
        let dest = dir.path().join("dest");
        std::fs::create_dir_all(&blobs_dir).unwrap();
        let store: Store = FsStore::load(&blobs_dir).await.unwrap().into();

        let src_file = dir.path().join("ok.bin");
        std::fs::write(&src_file, vec![0xABu8; 32 * 1024]).unwrap();
        let added = store
            .blobs()
            .add_path_with_opts(AddPathOptions {
                path: src_file,
                mode: ImportMode::Copy,
                format: BlobFormat::Raw,
            })
            .await
            .unwrap();
        let missing_hash = Hash::new(b"definitely-missing-from-store");

        let staging = StagingDir::create_in(&dest, "fail-fast").await.unwrap();
        let staging_path = staging.path().to_path_buf();
        let second_staged = staging.file_path(1);

        let result = export_staged_groups(
            &store,
            vec![
                (missing_hash, staging.file_path(0)),
                (added.hash, second_staged.clone()),
            ],
            1,
            None,
        )
        .await;
        let _ = store.shutdown().await;

        assert!(result.is_err());
        assert!(
            !second_staged.exists(),
            "second group must never be started after first group fails"
        );
        drop(staging);
        assert!(!staging_path.exists());
        assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0);
    }

    #[test]
    fn group_targets_by_hash_serializes_identical_hashes_in_order() {
        let h1 = Hash::new(b"same");
        let h2 = Hash::new(b"other");
        let grouped = group_targets_by_hash(vec![(h1, "a"), (h2, "b"), (h1, "c")]);
        assert_eq!(grouped, vec![(h1, vec!["a", "c"]), (h2, vec!["b"])]);
    }

    #[tokio::test]
    async fn a_received_collection_with_identical_non_inline_files_exports_all_copies() {
        let sending = tempfile::tempdir().unwrap();
        let receiving = tempfile::tempdir().unwrap();
        let src = sending.path().join("src");
        std::fs::create_dir_all(&src).unwrap();
        // Exceed iroh-blobs' 16 KiB inline threshold so TryReference moves owned blob files
        let identical = vec![0x42u8; 64 * 1024];
        let distinct = vec![0x24u8; 64 * 1024];
        std::fs::write(src.join("copy1.bin"), &identical).unwrap();
        std::fs::write(src.join("copy2.bin"), &identical).unwrap();
        std::fs::write(src.join("copy3.bin"), &identical).unwrap();
        std::fs::write(src.join("other.bin"), &distinct).unwrap();
        let dest = receiving.path().join("dest");
        let data = receiving.path().join("data");

        let (send_tx, _send_rx) = tokio::sync::mpsc::unbounded_channel();
        let sender = ShareManager::new(sending.path().join("data"), send_tx);
        let info = sender
            .start_send(
                "t4".to_string(),
                vec![
                    src.join("copy1.bin"),
                    src.join("copy2.bin"),
                    src.join("copy3.bin"),
                    src.join("other.bin"),
                ],
            )
            .await
            .unwrap();

        let (recv_tx, mut recv_rx) = tokio::sync::mpsc::unbounded_channel();
        let receiver = ShareManager::new(data.clone(), recv_tx);
        receiver
            .start_receive("t4".to_string(), info.ticket, dest.clone(), info.files)
            .unwrap();

        let outcome = wait_for_outcome(&mut recv_rx, "t4").await;
        assert!(matches!(outcome, ShareEvent::Completed), "{outcome:?}");
        wait_until_gone(&data.join("recv-t4")).await;

        assert_eq!(std::fs::read(dest.join("copy1.bin")).unwrap(), identical);
        assert_eq!(std::fs::read(dest.join("copy2.bin")).unwrap(), identical);
        assert_eq!(std::fs::read(dest.join("copy3.bin")).unwrap(), identical);
        assert_eq!(std::fs::read(dest.join("other.bin")).unwrap(), distinct);
        assert_eq!(
            std::fs::read_dir(&dest).unwrap().count(),
            4,
            "staging directory should be removed after publication"
        );

        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let m1 = std::fs::metadata(dest.join("copy1.bin")).unwrap();
            let m2 = std::fs::metadata(dest.join("copy2.bin")).unwrap();
            let m3 = std::fs::metadata(dest.join("copy3.bin")).unwrap();
            assert_ne!(m1.ino(), m2.ino());
            assert_ne!(m2.ino(), m3.ino());
            assert_ne!(m1.ino(), m3.ino());
            assert_eq!(m1.nlink(), 1);
            assert_eq!(m2.nlink(), 1);
            assert_eq!(m3.nlink(), 1);
        }

        // Mutating one copy in place must not mutate sibling copies (not hard-linked together)
        {
            use std::io::Write;
            let mut copy1 = std::fs::OpenOptions::new()
                .write(true)
                .open(dest.join("copy1.bin"))
                .unwrap();
            copy1.write_all(b"MUTATED!").unwrap();
        }
        assert_eq!(std::fs::read(dest.join("copy2.bin")).unwrap(), identical);
        assert_eq!(std::fs::read(dest.join("copy3.bin")).unwrap(), identical);
        sender.cancel("t4").await;
    }

    #[tokio::test]
    async fn a_received_single_file_publishes_without_clobbering_existing_file() {
        let sending = tempfile::tempdir().unwrap();
        let receiving = tempfile::tempdir().unwrap();
        let src = sending.path().join("single.bin");
        let payload = vec![0x5Au8; 64 * 1024];
        std::fs::write(&src, &payload).unwrap();
        let dest = receiving.path().join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("single.bin"), b"existing single").unwrap();
        let data = receiving.path().join("data");

        let (send_tx, _send_rx) = tokio::sync::mpsc::unbounded_channel();
        let sender = ShareManager::new(sending.path().join("data"), send_tx);
        let info = sender
            .start_send("t5".to_string(), vec![src])
            .await
            .unwrap();

        let (recv_tx, mut recv_rx) = tokio::sync::mpsc::unbounded_channel();
        let receiver = ShareManager::new(data.clone(), recv_tx);
        receiver
            .start_receive("t5".to_string(), info.ticket, dest.clone(), info.files)
            .unwrap();

        let outcome = wait_for_outcome(&mut recv_rx, "t5").await;
        assert!(matches!(outcome, ShareEvent::Completed), "{outcome:?}");
        wait_until_gone(&data.join("recv-t5")).await;

        assert_eq!(
            std::fs::read(dest.join("single.bin")).unwrap(),
            b"existing single"
        );
        assert_eq!(std::fs::read(dest.join("single (1).bin")).unwrap(), payload);
        assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 2);
        sender.cancel("t5").await;
    }

    #[tokio::test]
    async fn a_received_collection_dedupes_colliding_entries_without_clobbering() {
        let sending = tempfile::tempdir().unwrap();
        let receiving = tempfile::tempdir().unwrap();
        let src_a = sending.path().join("a");
        let src_b = sending.path().join("b");
        std::fs::create_dir_all(&src_a).unwrap();
        std::fs::create_dir_all(&src_b).unwrap();
        std::fs::write(src_a.join("dup.txt"), b"first").unwrap();
        std::fs::write(src_b.join("dup.txt"), b"second").unwrap();
        let dest = receiving.path().join("dest");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::write(dest.join("dup.txt"), b"already here").unwrap();
        let data = receiving.path().join("data");

        let (send_tx, _send_rx) = tokio::sync::mpsc::unbounded_channel();
        let sender = ShareManager::new(sending.path().join("data"), send_tx);
        let info = sender
            .start_send(
                "t3".to_string(),
                vec![src_a.join("dup.txt"), src_b.join("dup.txt")],
            )
            .await
            .unwrap();

        let (recv_tx, mut recv_rx) = tokio::sync::mpsc::unbounded_channel();
        let receiver = ShareManager::new(data.clone(), recv_tx);
        receiver
            .start_receive("t3".to_string(), info.ticket, dest.clone(), info.files)
            .unwrap();

        let outcome = wait_for_outcome(&mut recv_rx, "t3").await;
        assert!(matches!(outcome, ShareEvent::Completed), "{outcome:?}");
        wait_until_gone(&data.join("recv-t3")).await;

        assert_eq!(
            std::fs::read(dest.join("dup.txt")).unwrap(),
            b"already here"
        );
        assert_eq!(std::fs::read(dest.join("dup (1).txt")).unwrap(), b"first");
        assert_eq!(std::fs::read(dest.join("dup (2).txt")).unwrap(), b"second");
        sender.cancel("t3").await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn staging_uses_existing_writable_nested_dir_when_dest_root_is_read_only() {
        use std::os::unix::fs::PermissionsExt;

        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("ro-root");
        let inbox = dest.join("inbox");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o555)).unwrap();

        let planned = vec![inbox.join("a.txt"), inbox.join("new-sub").join("b.txt")];
        let staging = StagingDir::create_for_targets(&dest, "nested", &planned, Some(&data))
            .await
            .unwrap();
        let staging_path = staging.path().to_path_buf();
        assert_eq!(staging_path.parent(), Some(inbox.as_path()));
        assert!(!inbox.join("new-sub").exists());

        std::fs::write(staging.file_path(0), b"alpha").unwrap();
        std::fs::write(staging.file_path(1), b"beta").unwrap();
        let entries = vec![
            (staging.file_path(0), planned[0].clone()),
            (staging.file_path(1), planned[1].clone()),
        ];
        let published = publish_staged_files(
            entries,
            "nested".to_string(),
            Some(data.clone()),
            Arc::new(CancelSignal::new()),
        )
        .await
        .unwrap();
        assert!(published);
        staging.cleanup().await;

        assert!(!staging_path.exists());
        assert_eq!(std::fs::read(&planned[0]).unwrap(), b"alpha");
        assert_eq!(std::fs::read(&planned[1]).unwrap(), b"beta");
        assert_eq!(staging_record_files(&data).len(), 0);

        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[tokio::test]
    async fn staging_allocator_skips_planned_target_first_component_collisions() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        std::fs::create_dir_all(&dest).unwrap();

        let id = "collide";
        let base = STAGING_SEQ.load(Ordering::Relaxed);
        let mut planned = Vec::new();
        for offset in 0..64u64 {
            let seq = base + offset;
            let exact = format!("{STAGING_PREFIX}{id}-{seq}");
            let upper = exact.to_ascii_uppercase();
            planned.push(dest.join(exact).join("a.txt"));
            planned.push(dest.join(upper).join("b.txt"));
        }

        let staging = StagingDir::create_for_targets(&dest, id, &planned, None)
            .await
            .unwrap();
        let stage_name = staging
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(!planned.iter().any(|target| {
            target
                .strip_prefix(&dest)
                .ok()
                .and_then(|rel| rel.components().next())
                .is_some_and(|c| {
                    c.as_os_str()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&stage_name)
                })
        }));

        let first_target = planned[0].clone();
        std::fs::write(staging.file_path(0), b"safe-payload").unwrap();
        let published = publish_staged_files(
            vec![(staging.file_path(0), first_target.clone())],
            id.to_string(),
            None,
            Arc::new(CancelSignal::new()),
        )
        .await
        .unwrap();
        assert!(published);
        staging.cleanup().await;
        assert_eq!(std::fs::read(&first_target).unwrap(), b"safe-payload");
    }

    #[cfg(windows)]
    #[tokio::test]
    async fn a_cleanup_blocked_by_an_open_file_is_finished_by_the_next_start() {
        use std::os::windows::fs::OpenOptionsExt as _;
        const FILE_SHARE_READ_WRITE: u32 = 0x1 | 0x2;

        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let staging = StagingDir::create_for_targets(&dest, "held", &[], Some(&data))
            .await
            .unwrap();
        let stage = staging.path().to_path_buf();
        let payload = staging.file_path(0);
        std::fs::write(&payload, b"payload").unwrap();
        let held = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ_WRITE)
            .open(&payload)
            .unwrap();

        staging.cleanup().await;
        assert!(stage.join(STAGING_OWNER_FILE).is_file());
        let records = staging_record_files(&data);
        assert_eq!(records.len(), 1);

        drop(held);
        reclaim_abandoned_staging_record(&records[0]);
        assert!(!stage.exists());
        assert!(staging_record_files(&data).is_empty());
    }

    #[tokio::test]
    async fn startup_recovery_reclaims_only_abandoned_tracked_staging_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::create_dir_all(&data).unwrap();

        let abandoned_dir = dest.join(format!("{STAGING_PREFIX}old-1"));
        std::fs::create_dir_all(&abandoned_dir).unwrap();
        std::fs::write(abandoned_dir.join(STAGING_OWNER_FILE), b"tok-abandoned").unwrap();
        std::fs::write(abandoned_dir.join("0"), b"stale-payload").unwrap();
        let abandoned_record = data.join(format!(
            "{STAGING_RECORD_PREFIX}old-1{STAGING_RECORD_SUFFIX}"
        ));
        std::fs::write(
            &abandoned_record,
            encode_staging_record(
                "tok-abandoned",
                &abandoned_dir,
                recovery_volume_id(&dest).as_ref(),
            )
            .unwrap(),
        )
        .unwrap();

        let user_dir = dest.join("user-folder");
        std::fs::create_dir_all(&user_dir).unwrap();
        std::fs::write(user_dir.join("keep.txt"), b"important").unwrap();
        let bad_record = data.join(format!(
            "{STAGING_RECORD_PREFIX}bad-1{STAGING_RECORD_SUFFIX}"
        ));
        std::fs::write(
            &bad_record,
            encode_staging_record("tok-user", &user_dir, recovery_volume_id(&dest).as_ref())
                .unwrap(),
        )
        .unwrap();

        let mismatched_dir = dest.join(format!("{STAGING_PREFIX}user-2"));
        std::fs::create_dir_all(&mismatched_dir).unwrap();
        std::fs::write(mismatched_dir.join("keep.txt"), b"no-marker").unwrap();
        let mismatch_record = data.join(format!(
            "{STAGING_RECORD_PREFIX}mismatch-2{STAGING_RECORD_SUFFIX}"
        ));
        std::fs::write(
            &mismatch_record,
            encode_staging_record(
                "tok-mismatch",
                &mismatched_dir,
                recovery_volume_id(&dest).as_ref(),
            )
            .unwrap(),
        )
        .unwrap();

        let ownerless_dir = dest.join(format!("{STAGING_PREFIX}empty-3"));
        std::fs::create_dir_all(&ownerless_dir).unwrap();
        let ownerless_record = data.join(format!(
            "{STAGING_RECORD_PREFIX}empty-3{STAGING_RECORD_SUFFIX}"
        ));
        std::fs::write(
            &ownerless_record,
            encode_staging_record(
                "tok-empty",
                &ownerless_dir,
                recovery_volume_id(&dest).as_ref(),
            )
            .unwrap(),
        )
        .unwrap();

        let active = StagingDir::create_for_targets(&dest, "active", &[], Some(&data))
            .await
            .unwrap();
        let active_path = active.path().to_path_buf();
        std::fs::write(active.file_path(0), b"in-flight").unwrap();

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let _mgr = ShareManager::new(data.clone(), tx);

        wait_until_gone(&abandoned_dir).await;
        wait_until_gone(&abandoned_record).await;
        wait_until_gone(&ownerless_dir).await;
        wait_until_gone(&ownerless_record).await;
        wait_until_gone(&bad_record).await;
        wait_until_gone(&mismatch_record).await;

        assert_eq!(
            std::fs::read(user_dir.join("keep.txt")).unwrap(),
            b"important"
        );
        assert_eq!(
            std::fs::read(mismatched_dir.join("keep.txt")).unwrap(),
            b"no-marker"
        );
        assert!(active_path.is_dir());
        assert_eq!(std::fs::read(active.file_path(0)).unwrap(), b"in-flight");

        active.cleanup().await;
        assert!(!active_path.exists());
        assert!(staging_record_files(&data).is_empty());
    }

    #[tokio::test]
    async fn publish_staged_files_stops_when_cancelled_and_cleans_up_after_worker_exits() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        std::fs::create_dir_all(&dest).unwrap();

        let staging = StagingDir::create_in(&dest, "cancel-pub").await.unwrap();
        let staging_path = staging.path().to_path_buf();
        let mut entries = Vec::new();
        for idx in 0..8usize {
            let staged = staging.file_path(idx);
            std::fs::write(&staged, format!("file-{idx}")).unwrap();
            entries.push((staged, dest.join(format!("sub-{idx}")).join("item.txt")));
        }

        let cancel = Arc::new(CancelSignal::new());
        cancel.cancel();

        let published = publish_staged_files(entries, "cancel-pub".to_string(), None, cancel)
            .await
            .unwrap();
        assert!(!published);
        staging.cleanup().await;

        assert!(!staging_path.exists());
        assert_eq!(std::fs::read_dir(&dest).unwrap().count(), 0);
    }

    #[tokio::test]
    async fn share_manager_cancel_waits_for_blocking_publisher_even_with_overlapping_cancels() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&dest).unwrap();

        let staging = StagingDir::create_for_targets(&dest, "cancel-mid", &[], Some(&data))
            .await
            .unwrap();
        let staging_path = staging.path().to_path_buf();
        let total_files = 400usize;
        let mut entries = Vec::with_capacity(total_files);
        for idx in 0..total_files {
            let staged = staging.file_path(idx);
            std::fs::write(&staged, format!("payload-{idx}")).unwrap();
            entries.push((staged, dest.join(format!("dir-{idx}")).join("item.txt")));
        }

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let manager = Arc::new(ShareManager::new(data.clone(), tx));
        let cancel = Arc::new(CancelSignal::new());
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        manager.receives.lock().unwrap().insert(
            "cancel-mid".to_string(),
            ReceiveHandle {
                cancel: cancel.clone(),
                done: done_rx,
            },
        );
        let receives = manager.receives.clone();
        let data_for_task = data.clone();
        tokio::spawn(async move {
            let _finish = ReceiveFinishGuard {
                receives,
                id: "cancel-mid".to_string(),
                done: done_tx,
            };
            let _ = publish_staged_files(
                entries,
                "cancel-mid".to_string(),
                Some(data_for_task),
                cancel,
            )
            .await;
            staging.cleanup().await;
        });

        tokio::time::timeout(Duration::from_secs(5), async {
            while !dest.join("dir-0").join("item.txt").exists() {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("publisher never began writing");

        let m1 = manager.clone();
        let m2 = manager.clone();
        let ((), ()) = tokio::join!(m1.cancel("cancel-mid"), m2.cancel("cancel-mid"));

        assert!(!staging_path.exists());
        assert!(staging_record_files(&data).is_empty());
        assert!(!manager.receives.lock().unwrap().contains_key("cancel-mid"));
        let snapshot_after_cancel = files_under(&dest);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(files_under(&dest), snapshot_after_cancel);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn staging_allocator_checks_resolved_symlink_ancestors_without_breaking_ordinary_aliases()
    {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        let external = dir.path().join("external");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::create_dir_all(&external).unwrap();
        std::os::unix::fs::symlink(&dest, dest.join("self-alias")).unwrap();
        std::os::unix::fs::symlink(&external, dest.join("ext-alias")).unwrap();

        let id = "alias";
        let base = STAGING_SEQ.load(Ordering::Relaxed);
        let mut planned = Vec::new();
        for offset in 0..64u64 {
            let seq = base + offset;
            let stage_name = format!("{STAGING_PREFIX}{id}-{seq}");
            planned.push(dest.join("self-alias").join(stage_name).join("photo.png"));
        }
        planned.push(dest.join("ext-alias").join("keep.txt"));

        let (pool, staged_paths) = StagingPool::create_for_targets(&dest, id, &planned, None)
            .await
            .unwrap();
        let stage_name = pool.stages[0]
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert!(!planned.iter().any(|target| {
            target.components().any(|c| {
                c.as_os_str()
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&stage_name)
            })
        }));

        std::fs::write(&staged_paths[0], b"through-self-alias").unwrap();
        std::fs::write(staged_paths.last().unwrap(), b"through-ext-alias").unwrap();
        let published = publish_staged_files(
            vec![
                (staged_paths[0].clone(), planned[0].clone()),
                (
                    staged_paths.last().unwrap().clone(),
                    planned.last().unwrap().clone(),
                ),
            ],
            id.to_string(),
            None,
            Arc::new(CancelSignal::new()),
        )
        .await
        .unwrap();
        assert!(published);
        pool.cleanup().await;

        assert_eq!(std::fs::read(&planned[0]).unwrap(), b"through-self-alias");
        assert_eq!(
            std::fs::read(external.join("keep.txt")).unwrap(),
            b"through-ext-alias"
        );
    }

    #[test]
    fn target_local_cross_volume_staging_registers_and_retires_recovery_record() {
        let dir = tempfile::tempdir().unwrap();
        let src_dir = dir.path().join("src");
        let dst_dir = dir.path().join("dst");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&src_dir).unwrap();
        std::fs::create_dir_all(&dst_dir).unwrap();

        let src_file = src_dir.join("payload.bin");
        std::fs::write(&src_file, b"cross-vol-data").unwrap();
        let target = dst_dir.join("final.bin");

        let (local_stage, local_payload) =
            stage_payload_on_target_fs(&src_file, &dst_dir, &target, "xdev", Some(&data), None)
                .unwrap();
        assert_eq!(staging_record_files(&data).len(), 1);
        assert_eq!(std::fs::read(&local_payload).unwrap(), b"cross-vol-data");

        drop(local_stage);
        assert!(staging_record_files(&data).is_empty());
        assert_eq!(std::fs::read_dir(&dst_dir).unwrap().count(), 0);
    }

    #[test]
    fn staging_parent_candidates_for_volume_prefers_target_volume_over_ancestor_volume() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        let mounted = dest.join("mounted");
        std::fs::create_dir_all(&mounted).unwrap();

        #[cfg(any(target_os = "linux", target_os = "android"))]
        let (vol_a, vol_b) = (VolumeKey((101u64, Some(10))), VolumeKey((101u64, Some(20))));
        #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
        let (vol_a, vol_b) = (VolumeKey(101u64), VolumeKey(202u64));
        #[cfg(windows)]
        let (vol_a, vol_b) = (VolumeKey("c:\\".to_string()), VolumeKey("d:\\".to_string()));
        #[cfg(all(not(unix), not(windows)))]
        let (vol_a, vol_b) = (VolumeKey(()), VolumeKey(()));

        let mut cache = HashMap::from([
            (dest.clone(), Some(vol_a)),
            (mounted.clone(), Some(vol_b.clone())),
        ]);
        let candidates = staging_parent_candidates_for_volume(
            &dest,
            &[mounted.join("photo.bin")],
            std::slice::from_ref(&mounted),
            Some(&vol_b),
            &mut cache,
        );
        #[cfg(any(unix, windows))]
        assert_eq!(candidates.first(), Some(&mounted));
        #[cfg(all(not(unix), not(windows)))]
        assert!(!candidates.is_empty());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fallback_publish_does_not_clobber_or_unlink_dangling_symlink() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path();
        let staging = StagingDir::create_in(dest, "symlink-test").await.unwrap();
        let staged = staging.file_path(0);
        std::fs::write(&staged, b"payload").unwrap();

        let link = dest.join("dangling.txt");
        std::os::unix::fs::symlink(dest.join("does-not-exist"), &link).unwrap();

        assert!(!try_publish_file_fallback_sync(&staged, &link).unwrap());
        assert!(std::fs::symlink_metadata(&link).is_ok());
        assert!(staged.exists());

        let published =
            publish_staged_file_sync(&staged, link.clone(), "symlink-test", None, None).unwrap();
        assert_eq!(published, dest.join("dangling (1).txt"));
        assert!(std::fs::symlink_metadata(&link).is_ok());
        assert_eq!(std::fs::read(&published).unwrap(), b"payload");
        staging.cleanup().await;
    }

    #[test]
    fn probe_atomic_noreplace_succeeds_and_leaves_no_probe_files() {
        let dir = tempfile::tempdir().unwrap();
        probe_atomic_noreplace_in_dir(dir.path()).unwrap();
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn staging_allocator_skips_candidates_targeted_by_dangling_symlink_alias() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        let external = dir.path().join("external");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::create_dir_all(&external).unwrap();

        let id = "dangling-alias";
        let base = STAGING_SEQ.load(Ordering::Relaxed);
        let mut planned = Vec::new();
        for offset in 0..32u64 {
            let seq = base + offset;
            let link_path = dest.join(format!("alias-{offset}"));
            let future_stage = dest.join(format!("{STAGING_PREFIX}{id}-{seq}"));
            std::os::unix::fs::symlink(&future_stage, &link_path).unwrap();
            planned.push(link_path.join("photo.png"));
        }
        std::os::unix::fs::symlink(&external, dest.join("ext-alias")).unwrap();
        planned.push(dest.join("ext-alias").join("keep.txt"));

        let (pool, staged_paths) = StagingPool::create_for_targets(&dest, id, &planned, None)
            .await
            .unwrap();
        let chosen = std::fs::canonicalize(pool.stages[0].path()).unwrap();
        for target in &planned {
            if let Some(parent) = target.parent() {
                if let Ok(resolved) = std::fs::canonicalize(parent) {
                    assert!(!resolved.starts_with(&chosen));
                }
            }
        }

        let ext_idx = planned.len() - 1;
        std::fs::write(&staged_paths[ext_idx], b"external-ok").unwrap();
        let published = publish_staged_files(
            vec![(staged_paths[ext_idx].clone(), planned[ext_idx].clone())],
            id.to_string(),
            None,
            Arc::new(CancelSignal::new()),
        )
        .await
        .unwrap();
        assert!(published);
        pool.cleanup().await;
        assert_eq!(
            std::fs::read(external.join("keep.txt")).unwrap(),
            b"external-ok"
        );
    }

    #[test]
    fn mount_id_from_mountinfo_distinguishes_bind_mounts_and_handles_non_utf8_bytes() {
        let mut mountinfo = Vec::new();
        mountinfo.extend_from_slice(
            b"25 1 259:2 / / rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
81 25 259:2 /var/data /mnt/dest/bind\\040dir rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
95 25 259:2 /var/other /mnt/dest/bind\\040dir rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
108 25 259:2 /var/raw /mnt/dest/raw-",
        );
        mountinfo.push(0xFF);
        mountinfo.extend_from_slice(b"-mount rw,relatime - ext4 /dev/nvme0n1p2 rw\n");

        let root_entry =
            mount_info_from_mountinfo_bytes(&mountinfo, b"/mnt/dest/file.bin").unwrap();
        assert_eq!(root_entry.mount_id, 25);
        assert_eq!(root_entry.mount_root, b"/");
        assert_eq!(root_entry.mount_point, b"/");

        let bind_entry =
            mount_info_from_mountinfo_bytes(&mountinfo, b"/mnt/dest/bind dir/sub/file.bin")
                .unwrap();
        assert_eq!(bind_entry.mount_id, 95);
        assert_eq!(bind_entry.mount_root, b"/var/other");
        assert_eq!(bind_entry.mount_point, b"/mnt/dest/bind dir");
        assert_eq!(
            mount_info_by_id(&mountinfo, 81).unwrap().mount_root,
            b"/var/data"
        );

        assert_eq!(
            mount_info_from_mountinfo_bytes(&mountinfo, b"/mnt/dest/bind dir2/file.bin")
                .unwrap()
                .mount_id,
            25
        );
        let mut non_utf8_target = b"/mnt/dest/raw-".to_vec();
        non_utf8_target.push(0xFF);
        non_utf8_target.extend_from_slice(b"-mount/file.bin");
        let raw_entry = mount_info_from_mountinfo_bytes(&mountinfo, &non_utf8_target).unwrap();
        assert_eq!(raw_entry.mount_id, 108);
        assert_eq!(raw_entry.mount_root, b"/var/raw");

        let overmounted = b"\
25 1 259:2 / / rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
50 25 259:2 /var/hidden /mnt/a/b rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
60 25 259:2 /var/over /mnt/a rw,relatime - ext4 /dev/nvme0n1p2 rw\n";
        let visible = mount_info_from_mountinfo_bytes(overmounted, b"/mnt/a/b/file.bin").unwrap();
        assert_eq!(visible.mount_id, 60);
        assert_eq!(visible.mount_root, b"/var/over");
        assert_eq!(visible.mount_point, b"/mnt/a");

        let stacked_overmount = b"\
1 1 259:2 / / rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
40 1 259:2 /var/a /mnt/a rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
50 40 259:2 /var/b /mnt/a/b rw,relatime - ext4 /dev/nvme0n1p2 rw\n\
60 40 259:2 /var/top /mnt/a rw,relatime - ext4 /dev/nvme0n1p2 rw\n";
        let top = mount_info_from_mountinfo_bytes(stacked_overmount, b"/mnt/a/b/file.bin").unwrap();
        assert_eq!(top.mount_id, 60);
        assert_eq!(top.mount_root, b"/var/top");
    }

    #[tokio::test]
    async fn publish_rejects_targets_resolving_into_another_live_staging_dir() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        std::fs::create_dir_all(&dest).unwrap();

        let other_stage = StagingDir::create_in(&dest, "other").await.unwrap();
        let other_name = other_stage
            .path()
            .file_name()
            .unwrap()
            .to_string_lossy()
            .into_owned();
        assert_eq!(
            sanitize_rel_path(&format!("{other_name}/evil.txt")),
            PathBuf::from(format!("_{other_name}")).join("evil.txt")
        );

        let my_stage = StagingDir::create_in(&dest, "mine").await.unwrap();
        let my_payload = my_stage.file_path(0);
        std::fs::write(&my_payload, b"data").unwrap();

        let direct_target = other_stage.path().join("evil.txt");
        let err =
            publish_staged_file_sync(&my_payload, direct_target, "mine", None, None).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        #[cfg(unix)]
        {
            let alias = dest.join("sneaky-link");
            std::os::unix::fs::symlink(other_stage.path(), &alias).unwrap();
            let err = publish_staged_file_sync(
                &my_payload,
                alias.join("nested").join("evil.txt"),
                "mine",
                None,
                None,
            )
            .unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

            let leaf_symlink = dest.join("report.txt");
            std::os::unix::fs::symlink(other_stage.path(), &leaf_symlink).unwrap();
            let published =
                publish_staged_file_sync(&my_payload, leaf_symlink.clone(), "mine", None, None)
                    .unwrap();
            assert_eq!(published, dest.join("report (1).txt"));
            assert_eq!(std::fs::read(&published).unwrap(), b"data");
            assert!(std::fs::symlink_metadata(&leaf_symlink)
                .unwrap()
                .file_type()
                .is_symlink());
        }

        my_stage.cleanup().await;
        other_stage.cleanup().await;
    }

    #[test]
    fn recovery_keeps_record_while_destination_volume_is_offline_and_reclaims_when_returned() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::create_dir_all(&data).unwrap();

        let staged = dest.join(format!("{STAGING_PREFIX}usb-9"));
        let current_vol = recovery_volume_id(&dest);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let offline_vol = match current_vol.clone() {
            Some(RecoveryVolumeId::LinuxFsid { fs_type, fsid, .. }) => {
                RecoveryVolumeId::LinuxFsid {
                    fs_type,
                    fsid,
                    mount_root: b"/bind-source".to_vec(),
                    mount_point: b"/unmounted-bind-target".to_vec(),
                }
            }
            Some(RecoveryVolumeId::LinuxDev { dev, .. }) => RecoveryVolumeId::LinuxDev {
                dev,
                mount_root: b"/bind-source".to_vec(),
                mount_point: b"/unmounted-bind-target".to_vec(),
            },
            None => RecoveryVolumeId::LinuxFsid {
                fs_type: u64::MAX,
                fsid: vec![0xDE, 0xAD, 0xBE, 0xEF],
                mount_root: b"/bind-source".to_vec(),
                mount_point: b"/unmounted-bind-target".to_vec(),
            },
        };
        #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
        let offline_vol = RecoveryVolumeId::Fsid(u64::MAX, vec![0xDE, 0xAD, 0xBE, 0xEF]);
        #[cfg(windows)]
        let offline_vol = RecoveryVolumeId::WindowsGuid(
            "\\\\?\\volume{00000000-0000-0000-0000-000000000000}\\".to_string(),
        );
        #[cfg(all(not(unix), not(windows)))]
        let offline_vol = RecoveryVolumeId::Unknown;

        let record_path = data.join(format!(
            "{STAGING_RECORD_PREFIX}usb-9{STAGING_RECORD_SUFFIX}"
        ));
        std::fs::write(
            &record_path,
            encode_staging_record("tok-usb", &staged, Some(&offline_vol)).unwrap(),
        )
        .unwrap();

        if current_vol.as_ref() != Some(&offline_vol) {
            reclaim_abandoned_staging_record(&record_path);
            assert!(record_path.exists());

            std::fs::create_dir_all(&staged).unwrap();
            std::fs::write(staged.join("replacement-file"), b"keep").unwrap();
            reclaim_abandoned_staging_record(&record_path);
            assert!(record_path.exists());
            assert_eq!(
                std::fs::read(staged.join("replacement-file")).unwrap(),
                b"keep"
            );

            std::fs::write(staged.join(STAGING_OWNER_FILE), b"other-token").unwrap();
            reclaim_abandoned_staging_record(&record_path);
            assert!(record_path.exists());
            assert_eq!(
                std::fs::read(staged.join("replacement-file")).unwrap(),
                b"keep"
            );
            std::fs::remove_dir_all(&staged).unwrap();
        }

        let unverified_record = data.join(format!(
            "{STAGING_RECORD_PREFIX}unverified-10{STAGING_RECORD_SUFFIX}"
        ));
        std::fs::write(
            &unverified_record,
            encode_staging_record("tok-unverified", &staged, None).unwrap(),
        )
        .unwrap();
        reclaim_abandoned_staging_record(&unverified_record);
        assert!(unverified_record.exists());
        let _ = std::fs::remove_file(&unverified_record);

        std::fs::create_dir_all(&staged).unwrap();
        std::fs::write(staged.join(STAGING_OWNER_FILE), b"tok-usb").unwrap();
        std::fs::write(staged.join("0"), b"stale-on-usb").unwrap();

        reclaim_abandoned_staging_record(&record_path);
        assert!(!staged.exists());
        assert!(!record_path.exists());
    }

    #[tokio::test]
    async fn start_receive_rejects_duplicate_active_id() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let dest = dir.path().join("dest");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&dest).unwrap();

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mgr = ShareManager::new(data, tx);
        let cancel = Arc::new(CancelSignal::new());
        let (done_tx, done_rx) = tokio::sync::watch::channel(false);
        mgr.receives.lock().unwrap().insert(
            "dup-id".to_string(),
            ReceiveHandle {
                cancel,
                done: done_rx,
            },
        );

        let err = mgr
            .start_receive(
                "dup-id".to_string(),
                "invalid-ticket".to_string(),
                dest,
                Vec::new(),
            )
            .unwrap_err();
        assert!(err.to_string().contains("already active"));
        drop(done_tx);
    }

    #[tokio::test]
    async fn start_send_reusing_id_isolates_store_dirs_and_teardown() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let file = dir.path().join("payload.txt");
        std::fs::write(&file, b"hello").unwrap();

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mgr = ShareManager::new(data.clone(), tx);

        let _ = mgr
            .start_send("reused".to_string(), vec![file.clone()])
            .await
            .unwrap();
        let first_dir = mgr
            .active
            .lock()
            .unwrap()
            .get("reused")
            .unwrap()
            .blobs_dir
            .clone();
        let first_gen = mgr.active.lock().unwrap().get("reused").unwrap().generation;
        assert!(first_dir.is_dir());

        let old_transfer = mgr.active.lock().unwrap().remove("reused").unwrap();

        let _ = mgr
            .start_send("reused".to_string(), vec![file])
            .await
            .unwrap();
        let second_dir = mgr
            .active
            .lock()
            .unwrap()
            .get("reused")
            .unwrap()
            .blobs_dir
            .clone();
        let second_gen = mgr.active.lock().unwrap().get("reused").unwrap().generation;
        assert_ne!(first_dir, second_dir);
        assert_ne!(first_gen, second_gen);
        assert!(second_dir.is_dir());

        old_transfer.shutdown().await;
        assert!(!first_dir.exists());
        assert!(second_dir.is_dir());
        assert!(mgr.active.lock().unwrap().contains_key("reused"));

        mgr.cancel("reused").await;
        assert!(!second_dir.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn recovery_reclaims_canonical_stage_after_destination_symlink_retargets() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let real_a = root.path().join("real-a");
        let real_b = root.path().join("real-b");
        let inbox = root.path().join("inbox");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&real_a).unwrap();
        std::fs::create_dir_all(&real_b).unwrap();
        std::os::unix::fs::symlink(&real_a, &inbox).unwrap();

        let mut staging = StagingDir::create_for_targets(&inbox, "sym-rec", &[], Some(&data))
            .await
            .unwrap();
        let canonical_stage = std::fs::canonicalize(staging.path()).unwrap();
        assert!(canonical_stage.starts_with(std::fs::canonicalize(&real_a).unwrap()));
        std::fs::write(staging.file_path(0), b"orphaned").unwrap();
        let parts = staging.take_cleanup_parts();
        if let Some(canonical) = parts.canonical_path {
            ACTIVE_STAGING_DIRS.lock().unwrap().remove(&canonical);
        }
        let record_path = parts.record_path.unwrap();
        drop(parts.record_file);
        ACTIVE_STAGING_RECORDS.lock().unwrap().remove(&record_path);

        std::fs::remove_file(&inbox).unwrap();
        std::os::unix::fs::symlink(&real_b, &inbox).unwrap();

        reclaim_abandoned_staging_record(&record_path);
        assert!(!canonical_stage.exists());
        assert!(!record_path.exists());

        std::fs::remove_file(&inbox).unwrap();
        std::os::unix::fs::symlink(&real_a, &inbox).unwrap();
        let (pool, staged_paths) = StagingPool::create_for_targets(
            &inbox,
            "sym-clean",
            &[inbox.join("item.txt")],
            Some(&data),
        )
        .await
        .unwrap();
        let normal_canonical_stage =
            std::fs::canonicalize(staged_paths[0].parent().unwrap()).unwrap();
        assert!(normal_canonical_stage.starts_with(std::fs::canonicalize(&real_a).unwrap()));
        std::fs::write(&staged_paths[0], b"cancelled-payload").unwrap();

        std::fs::remove_file(&inbox).unwrap();
        std::os::unix::fs::symlink(&real_b, &inbox).unwrap();

        pool.cleanup().await;
        assert!(!normal_canonical_stage.exists());
        assert!(staging_record_files(&data).is_empty());
        assert_eq!(std::fs::read_dir(&real_b).unwrap().count(), 0);
    }

    #[test]
    fn cleanup_staging_refuses_mismatched_volume_and_foreign_owner() {
        let root = tempfile::tempdir().unwrap();
        let data = root.path().join("data");
        let dest = root.path().join("dest");
        std::fs::create_dir_all(&data).unwrap();
        std::fs::create_dir_all(&dest).unwrap();

        let current_vol = recovery_volume_id(&dest);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let offline_vol = match &current_vol {
            Some(RecoveryVolumeId::LinuxFsid {
                fs_type,
                fsid,
                mount_root,
                ..
            }) => RecoveryVolumeId::LinuxFsid {
                fs_type: *fs_type,
                fsid: fsid.clone(),
                mount_root: mount_root.clone(),
                mount_point: b"/unmounted-cleanup-target".to_vec(),
            },
            _ => RecoveryVolumeId::LinuxFsid {
                fs_type: u64::MAX,
                fsid: vec![0xDE, 0xAD, 0xBE, 0xEF],
                mount_root: b"/".to_vec(),
                mount_point: b"/unmounted-cleanup-target".to_vec(),
            },
        };
        #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
        let offline_vol = RecoveryVolumeId::Fsid(u64::MAX, vec![0xDE, 0xAD, 0xBE, 0xEF]);
        #[cfg(windows)]
        let offline_vol = RecoveryVolumeId::WindowsGuid(
            "\\\\?\\volume{00000000-0000-0000-0000-000000000000}\\".to_string(),
        );
        #[cfg(all(not(unix), not(windows)))]
        let offline_vol = RecoveryVolumeId::Unknown;

        let foreign_stage = dest.join(format!("{STAGING_PREFIX}foreign-1"));
        std::fs::create_dir_all(&foreign_stage).unwrap();
        let canonical = std::fs::canonicalize(&foreign_stage).unwrap();
        std::fs::write(foreign_stage.join(STAGING_OWNER_FILE), b"tok-1").unwrap();
        std::fs::write(foreign_stage.join("keep.txt"), b"keep").unwrap();

        let record_path = data.join(format!(
            "{STAGING_RECORD_PREFIX}foreign-1{STAGING_RECORD_SUFFIX}"
        ));
        std::fs::write(&record_path, b"rec").unwrap();
        if current_vol.as_ref() != Some(&offline_vol) {
            cleanup_staging_sync(StagingCleanupParts {
                path: foreign_stage.clone(),
                canonical_path: Some(canonical.clone()),
                token: "tok-1".to_string(),
                record_path: Some(record_path.clone()),
                record_file: None,
                recorded_vol: Some(offline_vol),
            });
            assert!(foreign_stage.is_dir());
            assert_eq!(
                std::fs::read(foreign_stage.join("keep.txt")).unwrap(),
                b"keep"
            );
            assert!(record_path.exists());
        }

        cleanup_staging_sync(StagingCleanupParts {
            path: foreign_stage.clone(),
            canonical_path: Some(canonical),
            token: "different-tok".to_string(),
            record_path: Some(record_path.clone()),
            record_file: None,
            recorded_vol: current_vol,
        });
        assert!(foreign_stage.is_dir());
        assert_eq!(
            std::fs::read(foreign_stage.join("keep.txt")).unwrap(),
            b"keep"
        );
    }

    #[tokio::test]
    async fn receive_transport_disallows_peer_streams_and_caps_connection_window() {
        const ALPN: &[u8] = b"risuko-share-cap-test";
        const STREAM_PAYLOAD: usize = 3 << 20;
        let server_transport = QuicTransportConfig::builder().send_window(64 << 20).build();
        let server = endpoint_builder()
            .transport_config(server_transport)
            .bind()
            .await
            .unwrap();
        server.set_alpns(vec![ALPN.to_vec()]);
        let addr = direct_addr(&server).await;

        let (stall_tx, stall_rx) = tokio::sync::oneshot::channel::<()>();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let client = std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(async move {
                let endpoint = receive_endpoint_builder().bind().await.unwrap();
                let conn = endpoint.connect(addr, ALPN).await.unwrap();
                let mut streams = Vec::new();
                for _ in 0..3 {
                    let (mut send, recv) = conn.open_bi().await.unwrap();
                    send.write_all(b"?").await.unwrap();
                    streams.push((send, recv));
                }
                stall_rx.await.unwrap();
                let _ = release_rx.recv();
                drop(streams);
            });
        });

        let conn = server.accept().await.unwrap().await.unwrap();
        let mut sends = Vec::new();
        for _ in 0..3 {
            let (send, mut recv) = conn.accept_bi().await.unwrap();
            recv.read_exact(&mut [0u8; 1]).await.unwrap();
            sends.push(send);
        }

        assert!(
            tokio::time::timeout(Duration::from_millis(200), conn.open_bi())
                .await
                .is_err()
        );
        assert!(
            tokio::time::timeout(Duration::from_millis(200), conn.open_uni())
                .await
                .is_err()
        );

        stall_tx.send(()).unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;

        let chunk = vec![0u8; STREAM_PAYLOAD];
        tokio::time::timeout(Duration::from_secs(10), sends[0].write_all(&chunk))
            .await
            .expect("first stream within connection window")
            .unwrap();
        tokio::time::timeout(Duration::from_secs(10), sends[1].write_all(&chunk))
            .await
            .expect("second stream within connection window")
            .unwrap();
        assert!(
            tokio::time::timeout(Duration::from_millis(400), sends[2].write_all(&chunk))
                .await
                .is_err()
        );

        release_tx.send(()).unwrap();
        client.join().unwrap();
        server.close().await;
    }

    #[test]
    fn reclaim_ownerless_staging_dir_requires_verified_online_volume() {
        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::create_dir_all(&data).unwrap();

        let current_vol = recovery_volume_id(&dest);
        #[cfg(any(target_os = "linux", target_os = "android"))]
        let offline_vol = match current_vol.clone() {
            Some(RecoveryVolumeId::LinuxFsid { fs_type, fsid, .. }) => {
                RecoveryVolumeId::LinuxFsid {
                    fs_type,
                    fsid,
                    mount_root: b"/bind-source".to_vec(),
                    mount_point: b"/unmounted-ownerless-target".to_vec(),
                }
            }
            Some(RecoveryVolumeId::LinuxDev { dev, .. }) => RecoveryVolumeId::LinuxDev {
                dev,
                mount_root: b"/bind-source".to_vec(),
                mount_point: b"/unmounted-ownerless-target".to_vec(),
            },
            None => RecoveryVolumeId::LinuxFsid {
                fs_type: u64::MAX,
                fsid: vec![0xDE, 0xAD, 0xBE, 0xEF],
                mount_root: b"/bind-source".to_vec(),
                mount_point: b"/unmounted-ownerless-target".to_vec(),
            },
        };
        #[cfg(all(unix, not(any(target_os = "linux", target_os = "android"))))]
        let offline_vol = RecoveryVolumeId::Fsid(u64::MAX, vec![0xDE, 0xAD, 0xBE, 0xEF]);
        #[cfg(windows)]
        let offline_vol = RecoveryVolumeId::WindowsGuid(
            "\\\\?\\volume{00000000-0000-0000-0000-000000000000}\\".to_string(),
        );
        #[cfg(all(not(unix), not(windows)))]
        let offline_vol = RecoveryVolumeId::Unknown;

        let empty_offline = dest.join(format!("{STAGING_PREFIX}offline-empty"));
        std::fs::create_dir_all(&empty_offline).unwrap();
        let offline_record = data.join(format!(
            "{STAGING_RECORD_PREFIX}offline-empty{STAGING_RECORD_SUFFIX}"
        ));
        std::fs::write(
            &offline_record,
            encode_staging_record("tok-off", &empty_offline, Some(&offline_vol)).unwrap(),
        )
        .unwrap();
        if current_vol.as_ref() != Some(&offline_vol) {
            reclaim_abandoned_staging_record(&offline_record);
            assert!(empty_offline.is_dir());
            assert!(offline_record.exists());
        }

        let empty_v1 = dest.join(format!("{STAGING_PREFIX}v1-empty"));
        std::fs::create_dir_all(&empty_v1).unwrap();
        let v1_record = data.join(format!(
            "{STAGING_RECORD_PREFIX}v1-empty{STAGING_RECORD_SUFFIX}"
        ));
        let token = b"tok-v1";
        let path_bytes = encode_path_bytes(&empty_v1);
        let mut v1_bytes = Vec::new();
        v1_bytes.extend_from_slice(STAGING_RECORD_MAGIC_V1);
        v1_bytes.extend_from_slice(&(token.len() as u32).to_le_bytes());
        v1_bytes.extend_from_slice(token);
        v1_bytes.extend_from_slice(&(path_bytes.len() as u32).to_le_bytes());
        v1_bytes.extend_from_slice(&path_bytes);
        std::fs::write(&v1_record, v1_bytes).unwrap();
        reclaim_abandoned_staging_record(&v1_record);
        assert!(empty_v1.is_dir());
        assert!(v1_record.exists());

        let nonempty_online = dest.join(format!("{STAGING_PREFIX}online-nonempty"));
        std::fs::create_dir_all(&nonempty_online).unwrap();
        std::fs::write(nonempty_online.join("keep.txt"), b"keep").unwrap();
        let nonempty_record = data.join(format!(
            "{STAGING_RECORD_PREFIX}online-nonempty{STAGING_RECORD_SUFFIX}"
        ));
        std::fs::write(
            &nonempty_record,
            encode_staging_record("tok-nonempty", &nonempty_online, current_vol.as_ref()).unwrap(),
        )
        .unwrap();
        reclaim_abandoned_staging_record(&nonempty_record);
        assert!(nonempty_online.is_dir());
        assert_eq!(
            std::fs::read(nonempty_online.join("keep.txt")).unwrap(),
            b"keep"
        );
        assert!(!nonempty_record.exists());

        let empty_online = dest.join(format!("{STAGING_PREFIX}online-empty"));
        std::fs::create_dir_all(&empty_online).unwrap();
        let online_record = data.join(format!(
            "{STAGING_RECORD_PREFIX}online-empty{STAGING_RECORD_SUFFIX}"
        ));
        std::fs::write(
            &online_record,
            encode_staging_record("tok-online", &empty_online, current_vol.as_ref()).unwrap(),
        )
        .unwrap();
        reclaim_abandoned_staging_record(&online_record);
        assert!(!empty_online.exists());
        assert!(!online_record.exists());
    }

    #[cfg(unix)]
    #[test]
    fn reclaim_ownerless_staging_dir_keeps_record_on_permission_denied() {
        use std::os::unix::fs::PermissionsExt;

        // SAFETY: geteuid has no preconditions
        if unsafe { libc::geteuid() } == 0 {
            return;
        }

        let dir = tempfile::tempdir().unwrap();
        let dest = dir.path().join("dest");
        let data = dir.path().join("data");
        std::fs::create_dir_all(&dest).unwrap();
        std::fs::create_dir_all(&data).unwrap();

        let staged = dest.join(format!("{STAGING_PREFIX}perm-denied"));
        std::fs::create_dir_all(&staged).unwrap();
        let record_path = data.join(format!(
            "{STAGING_RECORD_PREFIX}perm-denied{STAGING_RECORD_SUFFIX}"
        ));
        std::fs::write(
            &record_path,
            encode_staging_record("tok-perm", &staged, recovery_volume_id(&dest).as_ref()).unwrap(),
        )
        .unwrap();

        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o500)).unwrap();
        reclaim_abandoned_staging_record(&record_path);
        std::fs::set_permissions(&dest, std::fs::Permissions::from_mode(0o700)).unwrap();

        assert!(staged.is_dir());
        assert!(record_path.exists());

        reclaim_abandoned_staging_record(&record_path);
        assert!(!staged.exists());
        assert!(!record_path.exists());
    }

    #[tokio::test]
    async fn start_send_preparing_tracks_generations_and_cleans_up_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        let file = dir.path().join("payload.txt");
        std::fs::write(&file, b"hello").unwrap();

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let manager = Arc::new(ShareManager::new(data, tx));

        let (entered1_tx, entered1_rx) = tokio::sync::oneshot::channel::<()>();
        let (release1_tx, release1_rx) = tokio::sync::oneshot::channel::<()>();
        let send1 = tokio::spawn({
            let manager = manager.clone();
            let file = file.clone();
            async move {
                manager
                    .start_send_with("same".to_string(), vec![file], move || async move {
                        let _ = entered1_tx.send(());
                        let _ = release1_rx.await;
                        bind_endpoint().await
                    })
                    .await
            }
        });
        entered1_rx.await.unwrap();

        let (gen1, cancel1) = manager
            .preparing
            .lock()
            .unwrap()
            .get("same")
            .cloned()
            .unwrap();
        assert!(!cancel1.is_cancelled());

        let (entered2_tx, entered2_rx) = tokio::sync::oneshot::channel::<()>();
        let (_release2_tx, release2_rx) = tokio::sync::oneshot::channel::<()>();
        let send2 = tokio::spawn({
            let manager = manager.clone();
            let file = file.clone();
            async move {
                manager
                    .start_send_with("same".to_string(), vec![file], move || async move {
                        let _ = entered2_tx.send(());
                        if release2_rx.await.is_err() {
                            anyhow::bail!("aborted");
                        }
                        bind_endpoint().await
                    })
                    .await
            }
        });
        entered2_rx.await.unwrap();

        assert!(cancel1.is_cancelled());
        let (gen2, cancel2) = manager
            .preparing
            .lock()
            .unwrap()
            .get("same")
            .cloned()
            .unwrap();
        assert_ne!(gen1, gen2);
        assert!(!cancel2.is_cancelled());

        let _ = release1_tx.send(());
        let err1 = send1.await.unwrap().unwrap_err();
        assert_eq!(err1.to_string(), SEND_CANCELLED);

        let current_gen = manager
            .preparing
            .lock()
            .unwrap()
            .get("same")
            .map(|(g, _)| *g);
        assert_eq!(current_gen, Some(gen2));

        send2.abort();
        let _ = send2.await;
        assert!(cancel2.is_cancelled());
        assert!(manager.preparing.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn start_send_closes_endpoint_when_store_load_fails() {
        let dir = tempfile::tempdir().unwrap();
        let blocked_data = dir.path().join("not-a-dir");
        std::fs::write(&blocked_data, b"file").unwrap();
        let file = dir.path().join("payload.txt");
        std::fs::write(&file, b"hello").unwrap();

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let manager = ShareManager::new(blocked_data, tx);
        let (bound_tx, bound_rx) = tokio::sync::oneshot::channel::<Endpoint>();

        let err = manager
            .start_send_with("bad-store".to_string(), vec![file], move || async move {
                let endpoint = bind_endpoint().await?;
                let _ = bound_tx.send(endpoint.clone());
                Ok(endpoint)
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("failed to open blob store"));

        let endpoint = bound_rx.await.unwrap();
        assert!(endpoint.is_closed());
        assert!(manager.preparing.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn start_send_shuts_down_store_when_endpoint_task_fails() {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("data");
        std::fs::create_dir_all(&data).unwrap();
        let file = dir.path().join("payload.txt");
        std::fs::write(&file, b"hello").unwrap();

        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let manager = ShareManager::new(data.clone(), tx);

        let (generation, blobs_dir) = unique_send_blobs_dir(&data, "bad-ep");
        let cancel = Arc::new(CancelSignal::new());
        let err = manager
            .start_send_inner(
                "bad-ep".to_string(),
                vec![file.clone()],
                generation,
                blobs_dir.clone(),
                cancel,
                || async { anyhow::bail!("synthetic bind failure") },
            )
            .await
            .unwrap_err();
        assert!(err.to_string().contains("synthetic bind failure"));

        let reopened = FsStore::load(&blobs_dir).await.unwrap();
        shutdown_store(reopened.into()).await;
        std::fs::remove_dir_all(&blobs_dir).unwrap();

        let err = manager
            .start_send_with("bad-ep-2".to_string(), vec![file], || async {
                anyhow::bail!("synthetic bind failure")
            })
            .await
            .unwrap_err();
        assert!(err.to_string().contains("synthetic bind failure"));
        assert_eq!(std::fs::read_dir(&data).unwrap().count(), 0);
        assert!(manager.preparing.lock().unwrap().is_empty());
        assert!(manager.active.lock().unwrap().is_empty());
    }
}
