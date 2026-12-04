use std::{
    collections::{HashMap, HashSet},
    io,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use anyhow::{Context, Result};
use iroh::{
    address_lookup::MemoryLookup,
    endpoint::{presets, TransportAddrUsage},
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
    id: String,
    events: UnboundedSender<ShareEnvelope>,
    stop: Arc<AtomicBool>,
    tracker: Arc<Mutex<SendProgressTracker>>,
) {
    tokio::spawn(async move {
        while let Ok(Some(update)) = rx.recv().await {
            if stop.load(Ordering::Relaxed) {
                break;
            }
            let emit = {
                let mut state = tracker.lock().unwrap();
                let mut force = false;
                match update {
                    RequestUpdate::Started { .. } => {
                        state.current_end = 0;
                    }
                    RequestUpdate::Progress(progress) => {
                        state.current_end = progress.end_offset;
                    }
                    RequestUpdate::Completed(done) => {
                        state.finished += done.stats.payload_bytes_sent;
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

struct ActiveTransfer {
    _router: Router,
    store: Store,
    blobs_dir: PathBuf,
    stop: Arc<AtomicBool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl ActiveTransfer {
    async fn shutdown(self) {
        self.stop.store(true, Ordering::Relaxed);
        for task in self.tasks {
            task.abort();
        }
        self._router.shutdown().await.ok();
        let _ = self.store.shutdown().await;
        let _ = tokio::fs::remove_dir_all(&self.blobs_dir).await;
    }
}

struct ReceiveHandle {
    stop: Arc<AtomicBool>,
    task: tokio::task::JoinHandle<()>,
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

pub struct ShareManager {
    data_dir: PathBuf,
    events: UnboundedSender<ShareEnvelope>,
    active: Arc<Mutex<HashMap<String, ActiveTransfer>>>,
    receives: Arc<Mutex<HashMap<String, ReceiveHandle>>>,
}

impl ShareManager {
    pub fn new(data_dir: PathBuf, events: UnboundedSender<ShareEnvelope>) -> Self {
        let stale = stale_dirs(&data_dir);
        if !stale.is_empty() {
            std::thread::spawn(move || {
                for dir in stale {
                    let _ = std::fs::remove_dir_all(dir);
                }
            });
        }
        Self {
            data_dir,
            events,
            active: Arc::new(Mutex::new(HashMap::new())),
            receives: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    pub async fn start_send(&self, id: String, paths: Vec<PathBuf>) -> Result<SendInfo> {
        anyhow::ensure!(is_valid_transfer_id(&id), "invalid transfer id");
        anyhow::ensure!(!paths.is_empty(), "no files selected");
        let blobs_dir = self.data_dir.join(format!("send-{id}"));
        let result = self.start_send_inner(id, paths, blobs_dir.clone()).await;
        if result.is_err() {
            let _ = tokio::fs::remove_dir_all(&blobs_dir).await;
        }
        result
    }

    async fn start_send_inner(
        &self,
        id: String,
        paths: Vec<PathBuf>,
        blobs_dir: PathBuf,
    ) -> Result<SendInfo> {
        let endpoint_task = tokio::spawn(async {
            let endpoint = bind_endpoint().await?;
            let _ = tokio::time::timeout(ONLINE_TIMEOUT, endpoint.online()).await;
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

        let store: Store = FsStore::load(&blobs_dir)
            .await
            .context("failed to open blob store")?
            .into();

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
            let tt = collection.store(&store).await?;
            store.tags().create(tt.hash_and_format()).await?;
            (tt.hash(), BlobFormat::HashSeq)
        };

        let endpoint = endpoint_task.await??;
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
                let transfer = active.lock().unwrap().remove(&id_for_events);
                if let Some(transfer) = transfer {
                    tokio::spawn(transfer.shutdown());
                }
            }
        });

        let transfer = ActiveTransfer {
            _router: router,
            store,
            blobs_dir,
            stop,
            tasks: vec![event_task],
        };
        self.active.lock().unwrap().insert(id, transfer);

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
        let stop = Arc::new(AtomicBool::new(false));
        let events = self.events.clone();
        let receives = self.receives.clone();

        let stop_for_task = stop.clone();
        let id_for_task = id.clone();
        let dir_for_task = blobs_dir.clone();

        let handle = tokio::spawn(async move {
            let result = run_receive(
                &dir_for_task,
                &ticket,
                &dest_dir,
                &files,
                &id_for_task,
                &events,
                stop_for_task,
            )
            .await;

            match result {
                Ok(()) => {
                    let _ = events.send(ShareEnvelope {
                        id: id_for_task.clone(),
                        event: ShareEvent::Completed,
                    });
                }
                Err(err) => {
                    let message = err.to_string();
                    if message == "cancelled" {
                        receives.lock().unwrap().remove(&id_for_task);
                        let _ = tokio::fs::remove_dir_all(&dir_for_task).await;
                        return;
                    }
                    let _ = events.send(ShareEnvelope {
                        id: id_for_task.clone(),
                        event: ShareEvent::Error { message },
                    });
                }
            }

            receives.lock().unwrap().remove(&id_for_task);
            let _ = tokio::fs::remove_dir_all(&dir_for_task).await;
        });
        self.receives
            .lock()
            .unwrap()
            .insert(id, ReceiveHandle { stop, task: handle });
        Ok(())
    }

    pub async fn cancel(&self, id: &str) {
        let transfer = self.active.lock().unwrap().remove(id);
        if let Some(transfer) = transfer {
            transfer.shutdown().await;
        }
        let recv = self.receives.lock().unwrap().remove(id);
        if let Some(recv) = recv {
            recv.stop.store(true, Ordering::Relaxed);
            recv.task.abort();
            let _ = tokio::fs::remove_dir_all(self.data_dir.join(format!("recv-{id}"))).await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_receive(
    blobs_dir: &Path,
    ticket_str: &str,
    dest_dir: &Path,
    files: &[FileMeta],
    id: &str,
    events: &UnboundedSender<ShareEnvelope>,
    stop: Arc<AtomicBool>,
) -> Result<()> {
    tokio::fs::create_dir_all(dest_dir).await.ok();
    tokio::fs::create_dir_all(blobs_dir).await.ok();

    let ticket: BlobTicket = ticket_str.parse().context("invalid share ticket")?;
    let provider = ticket.addr().id;
    let hash = ticket.hash();
    let format = ticket.format();
    let total: u64 = files.iter().map(|f| f.size).sum();
    let limit = announced_limit(files);

    let store: Store = FsStore::load(blobs_dir)
        .await
        .context("failed to open blob store")?
        .into();

    let lookup = MemoryLookup::new();
    lookup.add_endpoint_info(ticket.addr().clone());
    let endpoint = endpoint_builder()
        .address_lookup(lookup)
        .bind()
        .await
        .context("failed to bind endpoint")?;
    let _warmup = AbortOnDrop(spawn_online_warmup(endpoint.clone()));

    let path_handle = AbortOnDrop(spawn_path_poll(
        endpoint.clone(),
        provider,
        id.to_string(),
        events.clone(),
        stop.clone(),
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
    let mut stream = downloader
        .download(request, Shuffled::new(vec![provider]))
        .stream()
        .await?;

    let mut last_emit: Option<Instant> = None;
    while let Some(item) = stream.next().await {
        if stop.load(Ordering::Relaxed) {
            path_handle.abort();
            anyhow::bail!("cancelled");
        }
        match item {
            DownloadProgressItem::Progress(offset) => {
                if exceeds_announced(offset, limit) {
                    path_handle.abort();
                    anyhow::bail!("sender sent more data than it announced");
                }
                emit_receive_progress(events, id, &mut last_emit, offset, total, false);
            }
            DownloadProgressItem::Error(err) => {
                path_handle.abort();
                anyhow::bail!("download failed: {err}");
            }
            DownloadProgressItem::DownloadError => {
                path_handle.abort();
                anyhow::bail!("download failed");
            }
            _ => {}
        }
    }
    emit_receive_progress(events, id, &mut last_emit, total, total, true);
    path_handle.abort();

    let planned: Vec<(Hash, PathBuf)> = match format {
        BlobFormat::Raw => {
            let name = files.first().map(|f| f.name.as_str()).unwrap_or("");
            vec![(hash, dest_dir.join(sanitize_rel_path(name)))]
        }
        _ => {
            let collection = match Collection::load(hash, &store).await {
                Ok(collection) => collection,
                Err(err) => {
                    let _ = store.shutdown().await;
                    return Err(err.into());
                }
            };
            collection
                .iter()
                .map(|(name, child)| (*child, dest_dir.join(sanitize_rel_path(name))))
                .collect()
        }
    };

    let staging = match StagingDir::create_in(dest_dir, id).await {
        Ok(staging) => staging,
        Err(err) => {
            let _ = store.shutdown().await;
            return Err(err);
        }
    };

    let mut planned_exports: Vec<(Hash, PathBuf)> = Vec::with_capacity(planned.len());
    let mut staged_entries: Vec<(PathBuf, PathBuf)> = Vec::with_capacity(planned.len());
    for (idx, (child, target)) in planned.into_iter().enumerate() {
        let staged_path = staging.file_path(idx);
        planned_exports.push((child, staged_path.clone()));
        staged_entries.push((staged_path, target));
    }

    let concurrency = std::thread::available_parallelism()
        .map_or(4, |n| n.get())
        .clamp(1, 8);
    let export_result = export_staged_groups(&store, planned_exports, concurrency).await;
    let _ = store.shutdown().await;
    export_result?;

    publish_staged_files(staged_entries).await?;
    drop(staging);
    Ok(())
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

static STAGING_SEQ: AtomicU64 = AtomicU64::new(0);

struct StagingDir {
    path: PathBuf,
}

impl StagingDir {
    async fn create_in(dest_dir: &Path, id: &str) -> Result<Self> {
        tokio::fs::create_dir_all(dest_dir).await.with_context(|| {
            format!(
                "failed to create destination directory {}",
                dest_dir.display()
            )
        })?;
        let dest_dir = dest_dir.to_path_buf();
        let id = id.to_string();
        tokio::task::spawn_blocking(move || Self::create_in_sync(&dest_dir, &id))
            .await
            .context("staging directory creation task failed")?
            .context("failed to create staging directory")
    }

    fn create_in_sync(dest_dir: &Path, id: &str) -> io::Result<Self> {
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        for _ in 0..1024 {
            let seq = STAGING_SEQ.fetch_add(1, Ordering::Relaxed);
            let candidate = dest_dir.join(format!(".risuko-share-stage-{id}-{seq}"));
            match builder.create(&candidate) {
                Ok(()) => return Ok(Self { path: candidate }),
                Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(err) => return Err(err),
            }
        }
        Err(io::Error::new(
            io::ErrorKind::AlreadyExists,
            format!(
                "too many colliding staging directories in {}",
                dest_dir.display()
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
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct RemoveOnDrop<'a> {
    path: &'a Path,
    armed: bool,
}

impl<'a> RemoveOnDrop<'a> {
    fn disarmed(path: &'a Path) -> Self {
        Self { path, armed: false }
    }

    fn arm(&mut self) {
        self.armed = true;
    }

    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for RemoveOnDrop<'_> {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(self.path);
        }
    }
}

fn is_existing_entry_error(err: &io::Error, path: &Path) -> bool {
    matches!(
        err.kind(),
        io::ErrorKind::AlreadyExists | io::ErrorKind::IsADirectory
    ) || (err.kind() == io::ErrorKind::PermissionDenied && std::fs::symlink_metadata(path).is_ok())
}

fn try_publish_file_fallback_sync(staged_path: &Path, candidate: &Path) -> io::Result<bool> {
    // Declare cleanup before opening `dst` so any open handle drops before removal on Windows.
    let mut cleanup = RemoveOnDrop::disarmed(candidate);
    let dst = match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(candidate)
    {
        Ok(file) => file,
        Err(err) if is_existing_entry_error(&err, candidate) => return Ok(false),
        Err(err) => return Err(err),
    };
    cleanup.arm();

    #[cfg(unix)]
    {
        drop(dst);
        match std::fs::rename(staged_path, candidate) {
            Ok(()) => {
                cleanup.disarm();
                Ok(true)
            }
            Err(err) if err.kind() == io::ErrorKind::CrossesDevices => {
                std::fs::copy(staged_path, candidate)?;
                cleanup.disarm();
                let _ = std::fs::remove_file(staged_path);
                Ok(true)
            }
            Err(err) => Err(err),
        }
    }

    #[cfg(not(unix))]
    {
        let mut dst = dst;
        let mut src = std::fs::File::open(staged_path)?;
        std::io::copy(&mut src, &mut dst)?;
        drop(dst);
        drop(src);
        cleanup.disarm();
        let _ = std::fs::remove_file(staged_path);
        Ok(true)
    }
}

fn try_publish_file_sync(staged_path: &Path, candidate: &Path) -> io::Result<bool> {
    match std::fs::hard_link(staged_path, candidate) {
        Ok(()) => {
            let _ = std::fs::remove_file(staged_path);
            Ok(true)
        }
        Err(err) if is_existing_entry_error(&err, candidate) => Ok(false),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Err(err),
        Err(_) => try_publish_file_fallback_sync(staged_path, candidate),
    }
}

fn publish_staged_file_sync(staged_path: &Path, target: PathBuf) -> io::Result<PathBuf> {
    if try_publish_file_sync(staged_path, &target)? {
        return Ok(target);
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
        if try_publish_file_sync(staged_path, &candidate)? {
            return Ok(candidate);
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        format!("too many colliding files for {}", target.display()),
    ))
}

async fn publish_staged_files(staged_entries: Vec<(PathBuf, PathBuf)>) -> Result<()> {
    tokio::task::spawn_blocking(move || -> io::Result<()> {
        let mut created_dirs: HashSet<PathBuf> = HashSet::new();
        for (_, target) in &staged_entries {
            if let Some(parent) = target.parent() {
                if !parent.as_os_str().is_empty() && !created_dirs.contains(parent) {
                    std::fs::create_dir_all(parent)?;
                    created_dirs.insert(parent.to_path_buf());
                }
            }
        }
        for (staged_path, target) in staged_entries {
            publish_staged_file_sync(&staged_path, target)?;
        }
        Ok(())
    })
    .await
    .context("staged file publication task failed")?
    .context("failed to publish received file")
}

async fn export_hash_group(blobs: &Blobs, hash: Hash, staged_paths: Vec<PathBuf>) -> Result<()> {
    for staged_path in staged_paths {
        blobs
            .export_with_opts(ExportOptions {
                hash,
                mode: ExportMode::TryReference,
                target: staged_path,
            })
            .await?;
    }
    Ok(())
}

async fn run_bounded_groups<T, F, Fut>(
    groups: impl IntoIterator<Item = T>,
    concurrency: usize,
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
        let Some(group) = iter.next() else {
            break;
        };
        set.spawn(run_group(group));
    }

    while let Some(res) = set.join_next().await {
        match res {
            Ok(Ok(())) => {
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
) -> Result<()> {
    let groups = group_targets_by_hash(planned_exports);
    if groups.len() <= 1 {
        if let Some((child, staged_paths)) = groups.into_iter().next() {
            export_hash_group(store.blobs(), child, staged_paths).await?;
        }
        return Ok(());
    }

    run_bounded_groups(groups, concurrency, |(child, staged_paths)| {
        let blobs = store.blobs().clone();
        async move { export_hash_group(&blobs, child, staged_paths).await }
    })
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
        if risuko_util::is_windows_device_name(&component) {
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
    let total = files.iter().fold(0u64, |sum, f| sum.saturating_add(f.size));
    let entries = files.iter().fold(0u64, |sum, f| {
        sum.saturating_add((f.name.len() as u64).saturating_add(COLLECTION_ENTRY_OVERHEAD))
    });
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
            let published = publish_staged_file_sync(&staged, target).unwrap();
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

        // Verify the fallback publisher used when hard_link is unsupported never replaces existing entries.
        let fallback_staged = staging.file_path(next_idx);
        next_idx += 1;
        std::fs::write(&fallback_staged, b"fallback-payload").unwrap();
        assert!(
            !try_publish_file_fallback_sync(&fallback_staged, &dest.join("plain.txt")).unwrap()
        );
        assert!(!try_publish_file_fallback_sync(&fallback_staged, &dest.join("subdir")).unwrap());
        assert!(fallback_staged.exists());
        assert!(
            try_publish_file_fallback_sync(&fallback_staged, &dest.join("fallback.txt")).unwrap()
        );
        assert!(!fallback_staged.exists());
        assert_eq!(
            std::fs::read(dest.join("fallback.txt")).unwrap(),
            b"fallback-payload"
        );

        // Dropping StagingDir cleans up the staging directory and any unpublished files.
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
        let err = run_bounded_groups(0..3usize, 1, |idx| {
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

        let err = run_bounded_groups(0..4usize, 2, |idx| {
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
        // Exceed iroh-blobs' 16 KiB inline threshold so TryReference moves owned blob files.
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

        // Mutating one copy in place must not mutate sibling copies (not hard-linked together).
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
}
