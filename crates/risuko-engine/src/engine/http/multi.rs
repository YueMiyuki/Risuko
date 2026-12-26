use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use risuko_http::header::HeaderMap;
use risuko_http::Client;
use risuko_util::limiter::tightest;
use tokio::task::JoinSet;
use tokio::time::MissedTickBehavior;
use tokio_util::sync::CancellationToken;

use super::balance;
use super::error::HttpError;
use super::headers::{headers_for_uri, redirect_target};
use super::meter::{self, alongside};
use super::monitor::Monitor;
use super::plan::{piece_size_for, Plan};
use super::probe::{accepts_new_ranges, Remote};
use super::settings::Settings;
use super::sidecar::{self, ChunkMeta, Validators};
use super::transfer::{buffer_size, sync_file};
use super::worker::{self, Shared};
use crate::engine::job::Job;
use crate::engine::part_file::finalize;
use crate::engine::{falloc, resume_meta};

const SAVE_INTERVAL: Duration = Duration::from_secs(10);

pub(super) struct Pieces<'a> {
    pub job: &'a Job,
    pub settings: &'a Settings,
    pub monitor: &'a Monitor,
    pub client: Client,
    pub base_headers: &'a HeaderMap,
    pub uri: &'a str,
    pub part: &'a Path,
    pub name: &'a str,
}

#[derive(Clone)]
struct Progress {
    plan: Arc<Plan>,
    validators: Validators,
    part: PathBuf,
    file: Arc<fs::File>,
}

impl Progress {
    async fn save(&self) {
        let progress = self.clone();
        let _ = tokio::task::spawn_blocking(move || {
            // Taken before the sync, so that it lists nothing the sync may have missed
            let meta = ChunkMeta::capture(&progress.plan, &progress.validators);
            if risuko_util::sync_data(&progress.file).is_ok() {
                let _ = meta.write(&progress.part);
            }
        })
        .await;
    }

    async fn save_every_interval(&self, stop: &CancellationToken) {
        let mut tick = tokio::time::interval(SAVE_INTERVAL);
        tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
        tick.tick().await;
        let mut saved = 0;
        while stop.run_until_cancelled(tick.tick()).await.is_some() {
            let written: u64 = (0..self.plan.piece_count())
                .map(|piece| u64::from(self.plan.written(piece)))
                .sum();
            if written != saved {
                saved = written;
                self.save().await;
            }
        }
    }
}

impl Pieces<'_> {
    pub(super) async fn download(
        self,
        remote: &Remote,
        connections: usize,
    ) -> Result<PathBuf, HttpError> {
        let job = self.job;
        let progress = self.prepare(remote, connections).await?;
        let plan = progress.plan.clone();
        let workers = connections
            .min(
                self.settings
                    .per_server
                    .saturating_mul(plan.endpoint_count()),
            )
            .max(1);
        tracing::info!(
            "Downloading {} bytes in {} pieces over {workers} connections",
            plan.length,
            plan.piece_count()
        );
        job.progress
            .connections
            .store(workers as u32, Ordering::Relaxed);
        let _running = self.monitor.attach(plan);

        let shared = Arc::new(self.share(remote, &progress, workers));
        let is_stalled = AtomicBool::new(false);
        let outcome = self.run(&shared, &progress, workers, &is_stalled).await;
        job.progress.speed.store(0, Ordering::Relaxed);

        if shared.has_changed.load(Ordering::Acquire) {
            let _ = fs::remove_file(self.part);
            sidecar::delete(self.part);
            return Err(HttpError::Stale(" (server file changed)"));
        }
        if is_stalled.load(Ordering::Relaxed) {
            progress.save().await;
            return Err(meter::stall_message(self.settings.stall).into());
        }
        self.complete(progress, outcome).await
    }

    async fn prepare(&self, remote: &Remote, connections: usize) -> Result<Progress, HttpError> {
        let job = self.job;
        let length = remote.length;
        job.progress.total.store(length, Ordering::Relaxed);

        let had_pieces = sidecar::path(self.part).exists();
        let saved = ChunkMeta::load(self.part, length, &remote.validators);
        // A record of another mirror keeps its validators, which still describe the file there
        let validators = match &saved {
            Some(meta) if meta.was_saved_by_another_server(&remote.validators.origin) => {
                meta.validators()
            }
            _ => remote.validators.clone(),
        };
        let piece_size = saved.as_ref().map_or_else(
            || piece_size_for(length, connections),
            |meta| u64::from(meta.piece_size),
        );
        let plan = Arc::new(Plan::new(
            length,
            piece_size,
            &job.uris,
            self.settings.per_server,
            self.settings.is_inorder,
        ));
        let resumed: u64 = saved
            .iter()
            .flat_map(|meta| &meta.pieces)
            .map(|piece| plan.restore(piece.i as usize, piece.c))
            .sum();
        job.progress.completed.store(resumed, Ordering::Relaxed);
        if let Some(url) = &remote.final_url {
            if let Some(source) = job.uris.iter().position(|uri| uri == self.uri) {
                plan.record_redirect(source, url);
            }
        }
        let file = self.open(&plan, &validators, had_pieces).await?;
        Ok(Progress {
            plan,
            validators,
            part: self.part.to_path_buf(),
            file,
        })
    }

    fn share(&self, remote: &Remote, progress: &Progress, workers: usize) -> Shared {
        let job = self.job;
        let options = job.options();
        let primary = job.uris.first().map_or(self.uri, String::as_str);
        Shared {
            client: self.client.clone(),
            plan: progress.plan.clone(),
            headers: job
                .uris
                .iter()
                .map(|uri| headers_for_uri(self.base_headers, uri, primary, options))
                .collect(),
            file: progress.file.clone(),
            completed: job.progress.completed.clone(),
            cancel: job.cancel.child_token(),
            throttle: job.throttle.clone(),
            expected: if job.uris.len() > 1 {
                Validators::default()
            } else {
                remote.validators.clone()
            },
            idle: self.settings.idle,
            max_retries: self.settings.max_retries,
            buffer: buffer_size(workers),
            has_changed: AtomicBool::new(false),
        }
    }

    async fn complete(
        &self,
        progress: Progress,
        (failure, is_cancelled): (Option<HttpError>, bool),
    ) -> Result<PathBuf, HttpError> {
        let job = self.job;
        if failure.is_some() || is_cancelled {
            progress.save().await;
            match failure {
                None => return Err(HttpError::Cancelled),
                Some(error) if !progress.plan.is_finished() => return Err(error),
                Some(_) => {}
            }
        }
        // The record goes only once the data is durable and in its place
        sync_file(&progress.file)
            .await
            .map_err(|e| HttpError::Storage(format!("fsync before rename failed: {e}")))?;
        let integrity = &self.settings.integrity;
        // A pause from here on keeps the part, so the record has to list every piece
        if !integrity.is_empty() || job.cancel.is_cancelled() {
            progress.save().await;
        }
        if let Err(error) = integrity.verify(self.part, &job.cancel).await {
            if error != HttpError::Cancelled {
                sidecar::delete(self.part);
            }
            return Err(error);
        }
        if job.cancel.is_cancelled() {
            return Err(HttpError::Cancelled);
        }
        let dir = Path::new(&job.dir);
        let path = finalize(self.part, self.name, dir, self.settings.can_auto_rename)?;
        sidecar::delete(self.part);
        Ok(path)
    }

    async fn open(
        &self,
        plan: &Arc<Plan>,
        validators: &Validators,
        had_pieces: bool,
    ) -> Result<Arc<fs::File>, HttpError> {
        let file = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(self.part)
            .map_err(|e| HttpError::Storage(format!("Failed to create file: {e}")))?;
        let meta = ChunkMeta::capture(plan, validators);
        let part = self.part.to_path_buf();
        let (length, mode) = (plan.length, self.settings.allocation);
        let file = tokio::task::spawn_blocking(move || {
            sidecar::preallocate(&file, &part, &meta, had_pieces, |file| {
                falloc::allocate(file, length, mode)
            })
            .map(|()| file)
        })
        .await
        .map_err(|e| HttpError::Storage(format!("pre-allocation task failed: {e}")))??;
        resume_meta::delete(self.part);
        Ok(Arc::new(file))
    }

    async fn run(
        &self,
        shared: &Arc<Shared>,
        progress: &Progress,
        workers: usize,
        is_stalled: &AtomicBool,
    ) -> (Option<HttpError>, bool) {
        let mut tasks = JoinSet::new();
        for worker in 0..workers {
            tasks.spawn(worker::run(shared.clone(), worker));
        }
        let stop = CancellationToken::new();
        let collect = async {
            let (mut failure, mut is_cancelled) = (None, false);
            while let Some(ended) = tasks.join_next().await {
                let error = match ended {
                    Ok(Ok(())) => continue,
                    Ok(Err(HttpError::Cancelled)) => {
                        is_cancelled = true;
                        continue;
                    }
                    Ok(Err(error)) => error,
                    Err(e) => HttpError::Failed(format!("Worker task failed: {e}")),
                };
                // Without room on the disk the others cannot go on either
                if matches!(error, HttpError::Storage(_)) {
                    shared.cancel.cancel();
                }
                failure.get_or_insert(error);
            }
            stop.cancel();
            (failure, is_cancelled)
        };
        let watchers = async {
            tokio::join!(
                meter::watch(
                    &self.job.progress,
                    self.settings.stall,
                    is_stalled,
                    &shared.cancel
                ),
                balance_connections(shared),
            );
        };
        let (outcome, ()) = tokio::join!(
            alongside(collect, watchers),
            progress.save_every_interval(&stop)
        );
        outcome
    }
}

async fn balance_connections(shared: &Shared) {
    let plan = &shared.plan;
    let has_one_server = plan.endpoint_count() == 1 && plan.per_server > 1;
    if !plan.can_rebalance && !has_one_server {
        return;
    }
    let mut tick = tokio::time::interval(balance::CHECK_INTERVAL);
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    loop {
        tick.tick().await;
        plan.rebalance();
        if !has_one_server {
            continue;
        }
        let limit = tightest(
            shared.throttle.global().limit_bps(),
            shared.throttle.task().limit_bps(),
        );
        for lagging in plan.lagging(limit, Instant::now()) {
            let (uri, redirected) = plan.source(lagging.source);
            let headers = &shared.headers[lagging.source];
            let (uri, headers) = redirect_target(&uri, redirected.as_deref(), headers);
            // An expired link refuses new requests but keeps serving the open ones
            let accepted = accepts_new_ranges(
                &shared.client,
                uri,
                &headers,
                plan.offset(lagging.piece),
                shared.expected.etag.as_deref(),
                shared.expected.last_modified.as_deref(),
            );
            match accepted.await {
                Some(true) => plan.stop_lease(&lagging),
                Some(false) => {}
                None => plan.recheck_later(&lagging),
            }
        }
    }
}
