use crate::{
    node::{receive_endpoint_builder, shutdown_store, spawn_online_warmup, spawn_path_poll},
    publish::{export_staged_groups, publish_staged_files},
    staging::{StagingPool, STAGING_PREFIX},
    util::{AbortOnDrop, CancelSignal, PROGRESS_EMIT_INTERVAL},
    FileMeta, ShareEnvelope, ShareEvent,
};
use anyhow::{Context as _, Result};
use iroh::address_lookup::MemoryLookup;
use iroh_blobs::{
    api::{
        downloader::{DownloadProgressItem, Shuffled},
        Store,
    },
    format::collection::Collection,
    store::fs::FsStore,
    ticket::BlobTicket,
    BlobFormat, Hash, HashAndFormat,
};
use n0_future::StreamExt as _;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Instant,
};
use tokio::sync::mpsc::UnboundedSender;

pub(crate) struct ReceiveHandle {
    pub(crate) cancel: Arc<CancelSignal>,
    pub(crate) done: tokio::sync::watch::Receiver<bool>,
}

pub(crate) struct ReceiveFinishGuard {
    pub(crate) receives: Arc<Mutex<HashMap<String, ReceiveHandle>>>,
    pub(crate) id: String,
    pub(crate) done: tokio::sync::watch::Sender<bool>,
}

impl Drop for ReceiveFinishGuard {
    fn drop(&mut self) {
        self.receives.lock().unwrap().remove(&self.id);
        let _ = self.done.send(true);
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_receive(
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

pub(crate) fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|s| s.to_string_lossy().to_string())
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "file".to_string())
}

pub(crate) fn sanitize_rel_path(name: &str) -> PathBuf {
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

pub(crate) fn is_valid_transfer_id(id: &str) -> bool {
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
mod tests;
