use crate::{
    node::{
        close_endpoint_task, remove_dir_all_retrying, shutdown_store, spawn_path_poll,
        ONLINE_TIMEOUT,
    },
    receive::file_name,
    util::{CancelSignal, PROGRESS_EMIT_INTERVAL},
    FileMeta, SendInfo, ShareEnvelope, ShareEvent, ShareManager,
};
use anyhow::{Context as _, Result};
use iroh::{protocol::Router, Endpoint, EndpointId};
use iroh_blobs::{
    api::{
        blobs::{AddPathOptions, ImportMode},
        Store,
    },
    format::collection::Collection,
    provider::events::{
        ConnectMode, EventMask, EventSender, ProviderMessage, RequestMode, RequestUpdate,
    },
    store::fs::FsStore,
    ticket::BlobTicket,
    BlobFormat, BlobsProtocol, Hash,
};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};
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

const SEND_CANCELLED: &str = "Share cancelled";

static SEND_STORE_COUNTER: AtomicU64 = AtomicU64::new(0);

pub(crate) fn unique_send_blobs_dir(data_dir: &Path, id: &str) -> (u64, PathBuf) {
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

pub(crate) struct ActiveTransfer {
    generation: u64,
    _router: Router,
    store: Store,
    blobs_dir: PathBuf,
    stop: Arc<AtomicBool>,
    tasks: Vec<tokio::task::JoinHandle<()>>,
}

impl ActiveTransfer {
    pub(crate) async fn shutdown(self) {
        self.stop.store(true, Ordering::Relaxed);
        for task in self.tasks {
            task.abort();
        }
        self._router.shutdown().await.ok();
        shutdown_store(self.store).await;
        remove_dir_all_retrying(&self.blobs_dir).await;
    }
}

pub(crate) type PreparingMap = Arc<Mutex<HashMap<String, (u64, Arc<CancelSignal>)>>>;

pub(crate) struct PrepareGuard {
    pub(crate) preparing: PreparingMap,
    pub(crate) id: String,
    pub(crate) generation: u64,
    pub(crate) cancel: Arc<CancelSignal>,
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

impl ShareManager {
    pub(crate) async fn start_send_inner<F, Fut>(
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

#[cfg(test)]
mod tests;
