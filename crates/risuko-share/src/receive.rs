use crate::{
    node::{receive_endpoint_builder, remove_dir_all_retrying, shutdown_store, watch_path},
    publish::{export, publish},
    stage::{Stages, STAGE_PREFIX},
    util::{concurrency, Cancel, Reporter},
    FileMeta, ShareEvent,
};
use anyhow::{Context as _, Result};
use iroh::{address_lookup::MemoryLookup, Endpoint};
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
};

const CANCELLED: &str = "cancelled";
const FALLBACK_NAME: &str = "risuko-received";
// What a sender may send beyond the sizes it announced, for hashes and names
const ANNOUNCED_SLACK: u64 = 4 * 1024 * 1024;
const COLLECTION_ENTRY_OVERHEAD: u64 = 40;

pub(crate) struct Job {
    pub data_dir: PathBuf,
    pub ticket: String,
    pub dest_dir: PathBuf,
    pub files: Vec<FileMeta>,
    pub report: Reporter,
    pub cancel: Cancel,
}

// A received file in its staging folder, and where it belongs
struct Staged {
    hash: Hash,
    staged: PathBuf,
    target: PathBuf,
    // Relative to the destination, as announced
    name: PathBuf,
}

impl Job {
    pub async fn run(self) {
        let blobs_dir = self.data_dir.join(format!("recv-{}", self.report.id()));
        let received = self.receive(&blobs_dir).await;
        remove_dir_all_retrying(&blobs_dir).await;
        match received {
            Ok(()) => self.report.send(ShareEvent::Completed),
            Err(_) if self.cancel.is_cancelled() => {}
            Err(err) => self.report.send(ShareEvent::Error {
                message: format!("{err:#}"),
            }),
        }
    }

    fn check_cancelled(&self) -> Result<()> {
        anyhow::ensure!(!self.cancel.is_cancelled(), CANCELLED);
        Ok(())
    }

    async fn receive(&self, blobs_dir: &Path) -> Result<()> {
        self.check_cancelled()?;
        tokio::fs::create_dir_all(&self.dest_dir)
            .await
            .context("failed to create the destination folder")?;
        tokio::fs::create_dir_all(blobs_dir).await.ok();
        let ticket: BlobTicket = self.ticket.parse().context("invalid share ticket")?;
        self.check_destination().await?;
        self.check_cancelled()?;

        let store: Store = self
            .cancel
            .run(FsStore::load(blobs_dir))
            .await
            .context(CANCELLED)?
            .context("failed to open blob store")?
            .into();
        // The stages outlive the fetch, so they are removed only after the store let go of them
        let mut stages = Stages::new(&self.dest_dir, &self.data_dir);
        let fetched = self.fetch(&store, &ticket, &mut stages).await;
        shutdown_store(store).await;

        let published = match fetched {
            Ok(entries) => publish(entries, &self.data_dir, &self.cancel).await,
            Err(err) => Err(err),
        };
        stages.remove().await;
        published
    }

    // Fails on a destination that cannot be written to before anything is downloaded
    async fn check_destination(&self) -> Result<()> {
        let mut targets: Vec<PathBuf> = self
            .files
            .iter()
            .map(|file| self.dest_dir.join(sanitize_rel_path(&file.name)))
            .collect();
        if targets.is_empty() {
            targets.push(self.dest_dir.join(FALLBACK_NAME));
        }
        let mut stages = Stages::new(&self.dest_dir, &self.data_dir);
        stages.place(targets).await?;
        stages.remove().await;
        Ok(())
    }

    // Downloads into the store, exports into staging folders, and checks what arrived
    async fn fetch(
        &self,
        store: &Store,
        ticket: &BlobTicket,
        stages: &mut Stages,
    ) -> Result<Vec<(PathBuf, PathBuf)>> {
        let lookup = MemoryLookup::new();
        lookup.add_endpoint_info(ticket.addr().clone());
        let builder = receive_endpoint_builder().address_lookup(lookup);
        let endpoint = self
            .cancel
            .run(builder.bind())
            .await
            .context(CANCELLED)?
            .context("failed to bind endpoint")?;
        let downloaded = self
            .cancel
            .run(self.download(store, &endpoint, ticket))
            .await;
        // Closed at once: the sender counts the share as done when we disconnect
        endpoint.close().await;
        downloaded.context(CANCELLED)??;
        let staged = self.cancel.run(self.stage(store, ticket, stages)).await;
        staged.context(CANCELLED)?
    }

    // Pairs of a file in a staging folder and the place it belongs
    async fn stage(
        &self,
        store: &Store,
        ticket: &BlobTicket,
        stages: &mut Stages,
    ) -> Result<Vec<(PathBuf, PathBuf)>> {
        let mut planned = self.plan(store, ticket).await?;
        let targets = planned.iter().map(|file| file.target.clone()).collect();
        let staged = stages.place(targets).await?;
        for (file, staged) in planned.iter_mut().zip(staged) {
            file.staged = staged;
        }
        let exports = planned
            .iter()
            .map(|file| (file.hash, file.staged.clone()))
            .collect();
        export(store, exports, concurrency(8)).await?;
        self.check_sizes(&planned).await?;
        Ok(planned
            .into_iter()
            .map(|file| (file.staged, file.target))
            .collect())
    }

    async fn download(
        &self,
        store: &Store,
        endpoint: &Endpoint,
        ticket: &BlobTicket,
    ) -> Result<()> {
        let provider = ticket.addr().id;
        let _path = watch_path(endpoint.clone(), provider, self.report.clone());
        self.report.send(ShareEvent::Connected);
        let request = match ticket.format() {
            BlobFormat::Raw => HashAndFormat::raw(ticket.hash()),
            BlobFormat::HashSeq => HashAndFormat::hash_seq(ticket.hash()),
        };
        let total: u64 = self.files.iter().map(|file| file.size).sum();
        let limit = announced_limit(&self.files);
        let downloader = store.downloader(endpoint);
        let mut items = downloader
            .download(request, Shuffled::new(vec![provider]))
            .stream()
            .await?;
        let mut last_emit = None;
        while let Some(item) = items.next().await {
            match item {
                DownloadProgressItem::Progress(offset) => {
                    anyhow::ensure!(offset <= limit, "sender sent more data than it announced");
                    self.report.progress(&mut last_emit, offset, total, false);
                }
                DownloadProgressItem::Error(err) => anyhow::bail!("download failed: {err}"),
                DownloadProgressItem::DownloadError => anyhow::bail!("download failed"),
                _ => {}
            }
        }
        self.report.progress(&mut last_emit, total, total, true);
        Ok(())
    }

    // Where each received blob goes. Only the announced files are accepted
    async fn plan(&self, store: &Store, ticket: &BlobTicket) -> Result<Vec<Staged>> {
        let entries: Vec<(String, Hash)> = match ticket.format() {
            BlobFormat::Raw => {
                let name = self.files.first().map(|file| file.name.clone());
                vec![(name.unwrap_or_default(), ticket.hash())]
            }
            BlobFormat::HashSeq => Collection::load(ticket.hash(), store)
                .await?
                .into_iter()
                .collect(),
        };
        let mut left: HashMap<PathBuf, usize> = HashMap::new();
        for file in &self.files {
            *left.entry(sanitize_rel_path(&file.name)).or_default() += 1;
        }
        anyhow::ensure!(
            self.files.is_empty() || entries.len() == self.files.len(),
            "received collection entry count does not match announced files"
        );
        let mut planned = Vec::with_capacity(entries.len());
        for (name, hash) in entries {
            let rel = sanitize_rel_path(&name);
            if !self.files.is_empty() {
                let count = left.get_mut(&rel).filter(|count| **count > 0);
                *count.with_context(|| {
                    format!("received unexpected file in collection: {name}")
                })? -= 1;
            }
            planned.push(Staged {
                hash,
                staged: PathBuf::new(),
                target: self.dest_dir.join(&rel),
                name: rel,
            });
        }
        Ok(planned)
    }

    async fn check_sizes(&self, planned: &[Staged]) -> Result<()> {
        if self.files.is_empty() {
            return Ok(());
        }
        let mut sizes: HashMap<PathBuf, Vec<u64>> = HashMap::new();
        for file in &self.files {
            let name = sanitize_rel_path(&file.name);
            sizes.entry(name).or_default().push(file.size);
        }
        for file in planned {
            let actual = tokio::fs::metadata(&file.staged).await?.len();
            let announced = sizes.get_mut(&file.name).and_then(|sizes| {
                let index = sizes.iter().position(|size| *size == actual)?;
                Some(sizes.swap_remove(index))
            });
            anyhow::ensure!(
                announced.is_some(),
                "received file size ({actual}) does not match announced file metadata"
            );
        }
        Ok(())
    }
}

// The sender's names are not trusted: no absolute paths, no "..", nothing hidden in the characters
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
            || component.to_ascii_lowercase().starts_with(STAGE_PREFIX)
        {
            out.push(format!("_{component}"));
        } else {
            out.push(component);
        }
    }
    if out.as_os_str().is_empty() {
        out.push(FALLBACK_NAME);
    }
    out
}

fn announced_limit(files: &[FileMeta]) -> u64 {
    let total = files
        .iter()
        .fold(0u64, |sum, file| sum.saturating_add(file.size));
    let entries = files.iter().fold(0u64, |sum, file| {
        sum.saturating_add(file.name.len() as u64 + COLLECTION_ENTRY_OVERHEAD)
    });
    total
        .saturating_add(total / 8)
        .saturating_add(entries)
        .saturating_add(ANNOUNCED_SLACK)
}

#[cfg(test)]
mod tests;
