use std::fs::File;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures_util::FutureExt;
use risuko_http::header::{HeaderMap, ACCEPT_ENCODING, RANGE};
use risuko_http::Client;
use risuko_util::limiter::Throttle;
use tokio_util::sync::CancellationToken;

use super::error::HttpError;
use super::headers::redirect_target;
use super::plan::{Assignment, Claim, Plan};
use super::transfer::{
    reconnect_delay, sleep, transfer, within, Broken, Counters, Flow, Interrupted, Sink,
};
use super::{reply, sidecar::Validators};

const ERROR_BACKOFF_STEP: Duration = Duration::from_millis(50);
const ERROR_BACKOFF_MAX: Duration = Duration::from_millis(250);

pub(super) struct Shared {
    pub client: Client,
    pub plan: Arc<Plan>,
    pub headers: Vec<HeaderMap>,
    pub file: Arc<File>,
    pub completed: Arc<AtomicU64>,
    // Ends the connections without pausing the task
    pub cancel: CancellationToken,
    pub throttle: Throttle,
    // Empty with several mirrors, whose validators differ
    pub expected: Validators,
    pub idle: Option<Duration>,
    pub max_retries: u32,
    pub buffer: usize,
    pub has_changed: AtomicBool,
}

impl Shared {
    async fn claim(&self) -> Result<Option<Box<Assignment>>, HttpError> {
        loop {
            if self.cancel.is_cancelled() {
                return Err(HttpError::Cancelled);
            }
            let changed = self.plan.changed.notified();
            tokio::pin!(changed);
            // Registered before looking, so that a piece given back in between is not missed
            changed.as_mut().enable();
            match self.plan.claim(&self.cancel) {
                Claim::Take(work) => return Ok(Some(work)),
                Claim::Done => return Ok(None),
                Claim::Wait => {}
            }
            self.plan.state().waiting += 1;
            let woken = self.cancel.run_until_cancelled(changed).await;
            self.plan.state().waiting -= 1;
            woken.ok_or(HttpError::Cancelled)?;
        }
    }

    // Only the very range that was asked for, of the very file, may reach the disk
    fn check(&self, work: &Assignment, status: u16, answer: &HeaderMap) -> Result<(), HttpError> {
        let etag = self.expected.etag.as_deref();
        let has_validator = reply::strong(etag).is_some() || self.expected.last_modified.is_some();
        if matches!(status, 200 | 206) && reply::etag_differs(answer, etag) {
            return Err(HttpError::Changed("ETag mismatch"));
        }
        if status == 412 && has_validator {
            return Err(HttpError::Changed("precondition failed"));
        }
        if status >= 400 {
            tracing::warn!(
                "Piece request got HTTP {status} for {}-{}",
                work.start,
                work.end
            );
            return Err(HttpError::Status(status));
        }
        let wrong = |what: String| Err(HttpError::Source(what));
        if status != 206 {
            return wrong(format!(
                "Expected 206 Partial Content with matching Content-Range, got {status}"
            ));
        }
        let Some(range) = reply::content_range(answer) else {
            return wrong("Expected a usable Content-Range header".to_string());
        };
        if range.start != work.start {
            return wrong(format!(
                "Expected 206 Partial Content with matching Content-Range: \
                 requested start {} but got {}",
                work.start, range.start
            ));
        }
        if let Some(total) = range.total.filter(|&total| total != self.plan.length) {
            return wrong(format!(
                "mirror size mismatch: expected total {} but got {total} (serving a different file)",
                self.plan.length
            ));
        }
        if let Some(coding) = reply::coding(answer) {
            return wrong(format!(
                "Server answered the range request with Content-Encoding: {coding}"
            ));
        }
        Ok(())
    }

    async fn fetch(
        &self,
        work: &Assignment,
        final_url: &mut Option<String>,
    ) -> Result<(), HttpError> {
        let headers = &self.headers[work.source];
        let (uri, headers) = redirect_target(&work.uri, work.redirected.as_deref(), headers);
        let etag = self.expected.etag.as_deref();
        let last_modified = self.expected.last_modified.as_deref();
        // Set after the task's own headers, so that a coded body never lands at decoded offsets
        let request = self
            .client
            .get(uri)
            .headers(headers)
            .header(ACCEPT_ENCODING, "identity")
            .header(RANGE, format!("bytes={}-{}", work.start, work.end));
        let request = reply::with_validators(request, etag, last_modified);
        let network = |what: String| HttpError::Network(format!("HTTP request failed: {what}"));
        let response = match within(self.idle, &work.stop, request.send()).await {
            Ok(response) => response.map_err(|e| network(e.to_string()))?,
            Err(Interrupted::Cancelled) => return Err(HttpError::Cancelled),
            Err(Interrupted::TimedOut) => return Err(network("read timeout".to_string())),
        };
        let response = reply::refuse_cloudflare(response, uri, &work.stop).await?;
        let status = response.status().as_u16();
        if let Err(error) = self.check(work, status, response.headers()) {
            if status >= 400 {
                reply::drain(response, &work.stop).await;
            }
            return Err(error);
        }
        *final_url = Some(response.url().to_string());

        let limit = work.end - work.start + 1;
        let sink = Sink::new(
            self.file.clone(),
            work.start,
            self.buffer,
            Some(limit),
            Counters {
                completed: self.completed.clone(),
                piece: Some((self.plan.clone(), work.piece)),
            },
        );
        let flow = Flow {
            cancel: &work.stop,
            throttle: &self.throttle,
            idle: self.idle,
        };
        match transfer(response.bytes_stream(), sink, Some(limit), flow).await {
            Ok(_) => Ok(()),
            Err(Broken::Cancelled) => Err(HttpError::Cancelled),
            Err(Broken::Idle) => Err(HttpError::Network("Stream error: read timeout".to_string())),
            Err(Broken::Stream(e)) => Err(HttpError::Network(format!("Stream error: {e}"))),
            Err(Broken::Storage(e)) => Err(HttpError::Storage(e)),
        }
    }
}

#[derive(Default)]
struct Trouble {
    retries: u32,
    // Errors in a row, with or without progress
    streak: u32,
}

pub(super) async fn run(shared: Arc<Shared>, worker: usize) -> Result<(), HttpError> {
    let plan = &shared.plan;
    let mut trouble = Trouble::default();
    while let Some(work) = shared.claim().await? {
        let started = Instant::now();
        let mut final_url = None;
        // The future is large, so it lives on the heap rather than in the task
        let outcome = shared.fetch(&work, &mut final_url).boxed().await;
        let written = plan.written(work.piece);
        let downloaded = u64::from(written.saturating_sub(work.already));
        let is_whole = written >= plan.piece_len(work.piece);
        if work.redirected.is_none() {
            if let Some(url) = &final_url {
                plan.record_redirect(work.source, url);
            }
        }
        plan.settle(work.piece);
        if downloaded > 0 {
            trouble.retries = 0;
            plan.record_success(work.source, downloaded, started.elapsed().as_secs_f64());
        }

        let error = match outcome {
            Ok(()) => {
                trouble.streak = 0;
                if is_whole || downloaded > 0 {
                    continue;
                }
                trouble.retries += 1;
                shared.give_up_after_retries(
                    worker,
                    &work,
                    &trouble,
                    "server closed stream early",
                )?;
                shared
                    .wait(Duration::from_secs(u64::from(trouble.retries)))
                    .await?;
                continue;
            }
            // Stopped to move the piece elsewhere, not by the task
            Err(HttpError::Cancelled) if !shared.cancel.is_cancelled() => continue,
            Err(HttpError::Changed(what)) => {
                shared.has_changed.store(true, Ordering::Release);
                shared.cancel.cancel();
                return Err(HttpError::Changed(what));
            }
            Err(error @ (HttpError::Cancelled | HttpError::Storage(_))) => return Err(error),
            Err(error) => error,
        };
        if work.redirected.is_some() && matches!(error, HttpError::Status(401 | 403 | 404 | 410)) {
            plan.forget_redirect(work.source);
            continue;
        }
        shared
            .after_failure(worker, &work, &mut trouble, downloaded, error)
            .await?;
    }
    Ok(())
}

impl Shared {
    async fn wait(&self, delay: Duration) -> Result<(), HttpError> {
        match sleep(&self.cancel, delay).await {
            true => Ok(()),
            false => Err(HttpError::Cancelled),
        }
    }

    fn give_up_after_retries(
        &self,
        worker: usize,
        work: &Assignment,
        trouble: &Trouble,
        why: &str,
    ) -> Result<(), HttpError> {
        if trouble.retries <= self.max_retries {
            return Ok(());
        }
        Err(HttpError::Failed(format!(
            "Worker {worker} failed after {} retries on piece {}: {why}",
            self.max_retries, work.piece
        )))
    }

    async fn after_failure(
        &self,
        worker: usize,
        work: &Assignment,
        trouble: &mut Trouble,
        downloaded: u64,
        error: HttpError,
    ) -> Result<(), HttpError> {
        let plan = &self.plan;
        let piece = work.piece;
        trouble.streak = trouble.streak.saturating_add(1);
        if downloaded > 0 {
            tracing::warn!("Piece {piece} broke off after {downloaded} bytes: {error}");
            let backoff = ERROR_BACKOFF_STEP
                .saturating_mul(trouble.streak)
                .min(ERROR_BACKOFF_MAX);
            return self.wait(backoff).await;
        }
        trouble.retries += 1;
        plan.record_failure(work.source);
        self.give_up_after_retries(worker, work, trouble, &error.to_string())?;
        tracing::warn!(
            "Worker {worker} piece {piece} attempt {}/{}: {error}",
            trouble.retries,
            self.max_retries
        );
        let is_unanswered =
            matches!(error, HttpError::Network(ref m) if m.starts_with("HTTP request"));
        let delay = if is_unanswered && plan.are_all_failing() {
            reconnect_delay(trouble.retries)
        } else {
            Duration::from_secs(u64::from(trouble.retries))
        };
        // A long back-off must not hold up a download the other connections finished
        tokio::select! {
            _ = plan.wait_until_finished() => Ok(()),
            waited = self.wait(delay) => waited,
        }
    }
}
