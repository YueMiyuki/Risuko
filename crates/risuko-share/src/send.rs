use crate::{
    lock,
    node::{bind_endpoint, remove_dir_all_retrying, shutdown_store},
    util::{concurrency, is_valid_transfer_id, unique_name, Cancel},
    FileMeta, SendInfo, ShareManager, Transfer, Transfers,
};
use anyhow::{Context as _, Result};
use iroh::{protocol::Router, Endpoint};
use iroh_blobs::{
    api::{
        blobs::{AddPathOptions, ImportMode},
        tags::TagInfo,
        Store,
    },
    format::collection::Collection,
    provider::events::{ConnectMode, EventMask, EventSender, RequestMode},
    store::fs::FsStore,
    ticket::BlobTicket,
    BlobFormat, BlobsProtocol, Hash,
};
use n0_future::{
    stream, task::AbortOnDropHandle, BufferedStreamExt as _, StreamExt as _, TryStreamExt,
};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

mod provider;

use provider::Provider;

const ONLINE_TIMEOUT: Duration = Duration::from_secs(6);
const SEND_CANCELLED: &str = "Share cancelled";

// A share that is being served. Dropping it stops the events, `shutdown` frees the rest
pub(crate) struct Sending {
    cancel: Cancel,
    router: Router,
    store: Store,
    blobs_dir: PathBuf,
    events: Option<AbortOnDropHandle<()>>,
}

impl Sending {
    pub async fn shutdown(self) {
        drop(self.events);
        self.router.shutdown().await.ok();
        shutdown_store(self.store).await;
        remove_dir_all_retrying(&self.blobs_dir).await;
    }
}

struct Preparing {
    transfers: Transfers,
    id: String,
    cancel: Cancel,
}

impl Drop for Preparing {
    fn drop(&mut self) {
        let mut transfers = lock(&self.transfers);
        if matches!(transfers.get(&self.id), Some(Transfer::Preparing(it)) if it.is_same(&self.cancel))
        {
            transfers.remove(&self.id);
        }
        self.cancel.cancel();
    }
}

impl ShareManager {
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
        let preparing = self.begin_send(&id)?;
        let blobs_dir = self.data_dir.join(format!("send-{id}-{}", unique_name()));
        let sent = self.serve(&preparing, paths, &blobs_dir, bind).await;
        if sent.is_err() {
            remove_dir_all_retrying(&blobs_dir).await;
        }
        sent
    }

    // A send under an id that is in use replaces the earlier one
    fn begin_send(&self, id: &str) -> Result<Preparing> {
        let cancel = Cancel::default();
        let previous = {
            let mut transfers = lock(&self.transfers);
            anyhow::ensure!(
                !matches!(transfers.get(id), Some(Transfer::Receiving { .. })),
                "transfer id already active"
            );
            transfers.insert(id.to_string(), Transfer::Preparing(cancel.clone()))
        };
        match previous {
            Some(Transfer::Preparing(previous)) => previous.cancel(),
            Some(Transfer::Sending(previous)) => {
                tokio::spawn(previous.shutdown());
            }
            Some(Transfer::Receiving { .. }) | None => {}
        }
        Ok(Preparing {
            transfers: self.transfers.clone(),
            id: id.to_string(),
            cancel,
        })
    }

    async fn serve<F, Fut>(
        &self,
        preparing: &Preparing,
        paths: Vec<PathBuf>,
        blobs_dir: &Path,
        bind: F,
    ) -> Result<SendInfo>
    where
        F: FnOnce() -> Fut + Send + 'static,
        Fut: std::future::Future<Output = Result<Endpoint>> + Send + 'static,
    {
        let cancel = preparing.cancel.clone();
        // Finding the relay takes a while, so it runs beside the hashing
        let going_online = tokio::spawn({
            let cancel = cancel.clone();
            async move {
                let endpoint = bind().await?;
                cancel
                    .run(tokio::time::timeout(ONLINE_TIMEOUT, endpoint.online()))
                    .await;
                anyhow::Ok(endpoint)
            }
        });
        let (store, imported) = match import(blobs_dir, paths, &cancel).await {
            Ok(imported) => imported,
            Err(err) => {
                cancel.cancel();
                if let Ok(Ok(endpoint)) = going_online.await {
                    endpoint.close().await;
                }
                return Err(err);
            }
        };
        let online = going_online.await.map_err(anyhow::Error::from);
        let endpoint = match online.and_then(|bound| bound) {
            Ok(endpoint) => endpoint,
            Err(err) => {
                shutdown_store(store).await;
                return Err(err);
            }
        };

        let mask = EventMask {
            connected: ConnectMode::Notify,
            get: RequestMode::NotifyLog,
            get_many: RequestMode::NotifyLog,
            ..EventMask::DEFAULT
        };
        let (event_tx, event_rx) = EventSender::channel(64, mask);
        let address = endpoint.addr();
        let blobs = BlobsProtocol::new(&store, Some(event_tx));
        let router = Router::builder(endpoint)
            .accept(iroh_blobs::ALPN, blobs)
            .spawn();
        let ticket = BlobTicket::new(address, imported.hash, imported.format).to_string();

        let events = Provider {
            transfers: self.transfers.clone(),
            cancel: cancel.clone(),
            endpoint: router.endpoint().clone(),
            report: self.reporter(&preparing.id),
            total: imported.files.iter().map(|file| file.size).sum(),
            format: imported.format,
        };
        let sending = Sending {
            cancel: cancel.clone(),
            router,
            store,
            blobs_dir: blobs_dir.to_path_buf(),
            events: Some(AbortOnDropHandle::new(tokio::spawn(events.run(event_rx)))),
        };
        let refused = {
            let mut transfers = lock(&self.transfers);
            // cancel() removes the entry, so it is either gone here or it sees the share
            match transfers.get(&preparing.id) {
                Some(Transfer::Preparing(it)) if it.is_same(&cancel) => {
                    transfers.insert(preparing.id.clone(), Transfer::Sending(sending));
                    None
                }
                _ => Some(sending),
            }
        };
        if let Some(sending) = refused {
            sending.shutdown().await;
            anyhow::bail!(SEND_CANCELLED);
        }
        Ok(SendInfo {
            ticket,
            files: imported.files,
        })
    }
}

struct Imported {
    files: Vec<FileMeta>,
    hash: Hash,
    format: BlobFormat,
}

async fn import(
    blobs_dir: &Path,
    paths: Vec<PathBuf>,
    cancel: &Cancel,
) -> Result<(Store, Imported)> {
    tokio::fs::create_dir_all(blobs_dir).await.ok();
    let store: Store = FsStore::load(blobs_dir)
        .await
        .context("failed to open blob store")?
        .into();
    let imported = cancel.run(import_selection(&store, paths)).await;
    match imported.unwrap_or_else(|| Err(anyhow::anyhow!(SEND_CANCELLED))) {
        Ok(imported) => Ok((store, imported)),
        Err(err) => {
            shutdown_store(store).await;
            Err(err)
        }
    }
}

struct Selected {
    name: String,
    path: PathBuf,
    size: u64,
}

async fn add(store: Store, path: PathBuf) -> Result<TagInfo> {
    let options = AddPathOptions {
        path,
        mode: ImportMode::TryReference,
        format: BlobFormat::Raw,
    };
    Ok(store.blobs().add_path_with_opts(options).await?)
}

async fn import_selection(store: &Store, paths: Vec<PathBuf>) -> Result<Imported> {
    let (entries, has_folder) = tokio::task::spawn_blocking(move || select_files(&paths)).await??;
    anyhow::ensure!(!entries.is_empty(), "no files to send");
    let (hash, format) = if let ([only], false) = (entries.as_slice(), has_folder) {
        let tag = add(store.clone(), only.path.clone()).await?;
        (tag.hash, tag.format)
    } else {
        // Owned items, or the future is not Send for every lifetime
        let owned: Vec<(String, PathBuf)> = entries
            .iter()
            .map(|entry| (entry.name.clone(), entry.path.clone()))
            .collect();
        let imports = stream::iter(owned)
            .map(|(name, path)| {
                let store = store.clone();
                async move { anyhow::Ok((name, add(store, path).await?.hash)) }
            })
            .buffered_ordered(concurrency(usize::MAX));
        let items: Vec<(String, Hash)> = TryStreamExt::try_collect(imports).await?;
        let tag = Collection::from_iter(items).store(store).await?;
        store.tags().create(tag.hash_and_format()).await?;
        (tag.hash(), BlobFormat::HashSeq)
    };
    let files = entries
        .into_iter()
        .map(|entry| FileMeta {
            name: entry.name,
            size: entry.size,
        })
        .collect();
    Ok(Imported {
        files,
        hash,
        format,
    })
}

pub(crate) fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().to_string())
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| "file".to_string())
}

// The files to send, named relative to what was picked, and whether a folder was picked
fn select_files(paths: &[PathBuf]) -> Result<(Vec<Selected>, bool)> {
    let mut entries = Vec::new();
    let mut has_folder = false;
    for path in paths {
        let path = std::path::absolute(path)?;
        let meta = std::fs::metadata(&path).context("failed to stat selection")?;
        let name = file_name(&path);
        if meta.is_dir() {
            has_folder = true;
            collect_folder(&path, &name, &mut entries)?;
        } else {
            let size = meta.len();
            entries.push(Selected { name, path, size });
        }
    }
    Ok((entries, has_folder))
}

fn collect_folder(dir: &Path, prefix: &str, out: &mut Vec<Selected>) -> Result<()> {
    let read = std::fs::read_dir(dir).with_context(|| format!("failed to read {dir:?}"))?;
    for entry in read {
        let entry = entry?;
        let kind = entry.file_type()?;
        let name = format!("{prefix}/{}", entry.file_name().to_string_lossy());
        if kind.is_dir() {
            collect_folder(&entry.path(), &name, out)?;
        } else if kind.is_file() {
            let size = entry.metadata().map(|meta| meta.len()).unwrap_or(0);
            let path = entry.path();
            out.push(Selected { name, path, size });
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
