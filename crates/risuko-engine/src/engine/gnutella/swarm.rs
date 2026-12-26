use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use sha1::{Digest, Sha1};
use tokio::task::JoinSet;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::link::{expected_sha1, expected_tree_root, SourceAddr};
use super::sources::{admit, Source, CORRUPT, MAX_SOURCES};
use super::worker::{self, Report, Shared};
use crate::engine::job::Job;
use crate::engine::segmented::{read_chunks, stop_workers, Part, MAX_WORKERS};

const SEGMENT_BYTES: u64 = 4 * 1024 * 1024;
const NO_SOURCE: &str = "no source has the requested file";

#[derive(Clone, Copy)]
pub(super) struct Tuning {
    pub segment: u64,
    pub retry_base: Duration,
}

impl Default for Tuning {
    fn default() -> Self {
        Self {
            segment: SEGMENT_BYTES,
            retry_base: Duration::from_secs(2),
        }
    }
}

pub(super) struct SwarmFetch<'a> {
    pub sources: Vec<SourceAddr>,
    pub urn: &'a str,
    pub file_size: u64,
    // The partial file is named after this, the finished one after `out_path`
    pub named_path: &'a Path,
    pub out_path: &'a Path,
    pub auto_rename: bool,
    pub tuning: Tuning,
}

struct Swarm {
    shared: Arc<Shared>,
    sources: Vec<Source>,
    running: JoinSet<Report>,
    retry_base: Duration,
    last_error: Option<String>,
}

impl Swarm {
    fn new(shared: Arc<Shared>, addresses: Vec<SourceAddr>, retry_base: Duration) -> Self {
        let mut sources: Vec<Source> = Vec::new();
        for addr in addresses {
            // a link may name several addresses on one host; peers name each host and port once
            let fresh = !sources.iter().any(|source| source.addr == addr);
            if fresh && addr.wire_safe() && sources.len() < MAX_SOURCES {
                sources.push(Source::new(addr));
            }
        }
        Self {
            shared,
            sources,
            running: JoinSet::new(),
            retry_base,
            last_error: None,
        }
    }

    fn start_ready(&mut self) {
        let shared = &self.shared;
        let now = Instant::now();
        for (index, source) in self.sources.iter_mut().enumerate() {
            if self.running.len() >= MAX_WORKERS {
                break;
            }
            if !source.dead && shared.part.checks.banned(index as u32) {
                source.dead = true;
                self.last_error = Some(CORRUPT.into());
            }
            if !source.ready(now) {
                continue;
            }
            let has_work = shared
                .part
                .plan
                .lock()
                .find(
                    shared.segment,
                    source.known.available.as_ref(),
                    source.known.whole_only.then_some(0),
                )
                .is_some();
            if !has_work {
                continue;
            }
            source.active = true;
            source.retry_at = None;
            self.running.spawn(worker::run(
                shared.clone(),
                index,
                source.addr.clone(),
                source.known.clone(),
            ));
        }
    }

    fn take(&mut self, report: Report) -> Result<(), String> {
        let source = &mut self.sources[report.index];
        source.known = report.known;
        if let Some(message) = source.ended(report.exit, report.served, self.retry_base)? {
            self.last_error = Some(message);
        }
        let from_local = source.local;
        admit(&mut self.sources, from_local, report.found);
        Ok(())
    }

    async fn idle(&mut self) -> Result<(), String> {
        let part = &self.shared.part;
        let now = Instant::now();
        let live = || self.sources.iter().filter(|source| !source.dead);
        let wake = live()
            .filter_map(|source| source.retry_at)
            .filter(|at| *at > now)
            .min();
        if let Some(wake) = wake {
            return tokio::select! {
                () = part.cancel.cancelled() => Err("network: cancelled".into()),
                () = tokio::time::sleep_until(wake) => Ok(()),
            };
        }
        // Only sources that send the whole file are left, so what is there is fetched again
        let restartable = live().next().is_some()
            && live().all(|source| source.known.whole_only)
            && !part.plan.lock().done().is_empty();
        if restartable {
            part.start_over();
            return Ok(());
        }
        Err(self
            .last_error
            .take()
            .map_or_else(|| NO_SOURCE.into(), |message| format!("network: {message}")))
    }

    async fn run(&mut self, connections: &std::sync::atomic::AtomicU32) -> Result<(), String> {
        let shared = self.shared.clone();
        let part = &shared.part;
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            if part.plan.lock().complete() {
                if !part.checks.known() {
                    return Ok(());
                }
                if self.running.is_empty() {
                    part.verify()
                        .await
                        .map_err(|error| format!("network: {error}"))?;
                    if part.checks.all_verified() {
                        return Ok(());
                    }
                    continue;
                }
            }
            self.start_ready();
            connections.store(self.running.len() as u32, Ordering::Relaxed);
            if self.running.is_empty() {
                self.idle().await?;
                continue;
            }
            tokio::select! {
                () = part.cancel.cancelled() => return Err("network: cancelled".into()),
                _ = tick.tick() => part.save_if_changed().await,
                Some(joined) = self.running.join_next() => {
                    let report = joined.map_err(|error| format!("network: worker stopped: {error}"))?;
                    self.take(report).map_err(|error| format!("network: {error}"))?;
                }
            }
        }
    }
}

async fn file_sha1(path: PathBuf, cancel: CancellationToken) -> Result<[u8; 20], String> {
    tokio::task::spawn_blocking(move || {
        let file = std::fs::File::open(&path).map_err(|error| format!("io: {error}"))?;
        let mut hasher = Sha1::new();
        read_chunks(file, u64::MAX, &cancel, |bytes| hasher.update(bytes))
            .map_err(|error| format!("network: {error}"))?;
        Ok(hasher.finalize().into())
    })
    .await
    .map_err(|error| format!("network: {error}"))?
}

pub(super) async fn fetch(
    job: &Job,
    req: SwarmFetch<'_>,
    proxy: risuko_http::ProxyConnector,
) -> Result<PathBuf, String> {
    let part = Part::open(job, req.named_path, req.file_size, req.urn.to_string()).await?;
    let shared = Arc::new(Shared {
        part,
        urn: req.urn.to_string(),
        tree_root: expected_tree_root(req.urn),
        proxy,
        segment: req.tuning.segment.max(1),
    });
    let mut swarm = Swarm::new(shared.clone(), req.sources, req.tuning.retry_base);
    let connections = &job.progress.connections;
    let outcome = swarm.run(connections).await;
    let part = &shared.part;
    stop_workers(&mut swarm.running, part.cancel.is_cancelled()).await;
    connections.store(0, Ordering::Relaxed);
    if let Err(error) = outcome {
        part.save().await;
        return Err(error);
    }
    if let Some(expected) = expected_sha1(req.urn) {
        if file_sha1(part.path.clone(), part.cancel.clone()).await? != expected {
            part.discard().await;
            return Err("network: sha1 mismatch".into());
        }
    }
    part.publish(req.out_path, req.auto_rename).await
}

#[cfg(test)]
mod tests;
