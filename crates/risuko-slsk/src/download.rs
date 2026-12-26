mod file;
mod routing;

use file::{finish, receive_file};
pub(crate) use file::{transfer_chunk, CHUNK};
pub(crate) use routing::Downloads;
use routing::{DlEvent, Slot};

use std::future::Future;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use risuko_http::BoxedIo;
use risuko_util::limiter::Throttle;
use tokio::sync::mpsc;
use tokio::time::{sleep, sleep_until, Instant, Interval, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::error::SlskError;
use crate::requests::{CODE_PLACE_REQUEST, CODE_QUEUE_UPLOAD};
use crate::session::{Inner, Session};
use crate::types::SlskTarget;
use crate::waiters::lock;
use crate::wire::Writer;

const GRANT_TO_STREAM: Duration = Duration::from_secs(90);
const POLL_QUEUE: Duration = Duration::from_secs(60);
const RETRY_DELAY: Duration = Duration::from_secs(3);
const DENIED_RETRY_DELAY: Duration = Duration::from_secs(120);
const MAX_FAILURES: u32 = 6;
const MAX_DENIED_RETRIES: u32 = 30;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DownloadPhase {
    #[default]
    Connecting,
    Queued(Option<u32>),
    Transferring,
    Unreachable,
    Offline,
    Retrying,
}

pub struct DownloadJob {
    pub target: SlskTarget,
    pub part_path: PathBuf,
    pub final_path: PathBuf,
    pub keep_existing: bool,
    pub total: Arc<AtomicU64>,
    pub completed: Arc<AtomicU64>,
    pub phase: Arc<Mutex<DownloadPhase>>,
    pub throttle: Option<Arc<Throttle>>,
    pub cancel: CancellationToken,
}

impl DownloadJob {
    fn set_phase(&self, phase: DownloadPhase) {
        *lock(&self.phase) = phase;
    }
}

async fn stoppable<T>(
    cancel: &CancellationToken,
    closed: &CancellationToken,
    work: impl Future<Output = T>,
) -> Result<T, SlskError> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(SlskError::Cancelled),
        () = closed.cancelled() => Err(SlskError::Disconnected),
        done = work => Ok(done),
    }
}

#[derive(Clone, Copy)]
struct Grant {
    token: u32,
    size: u64,
    start_by: Instant,
}

struct Download<'a> {
    inner: &'a Arc<Inner>,
    job: &'a DownloadJob,
    events: mpsc::Receiver<DlEvent>,
    received: Option<Arc<AtomicU64>>,
    failures: u32,
    denials: u32,
    grant: Option<Grant>,
    // The peer has our request on a connection that is still open
    is_asked: bool,
    must_ask_again: bool,
}

impl Download<'_> {
    async fn stoppable<T>(&self, work: impl Future<Output = T>) -> Result<T, SlskError> {
        stoppable(&self.job.cancel, &self.inner.closed, work).await
    }

    fn count_failure(&mut self, error: SlskError) -> Result<(), SlskError> {
        self.failures += 1;
        if self.failures >= MAX_FAILURES {
            return Err(error);
        }
        Ok(())
    }

    async fn start_over(&mut self, delay: Duration) -> Result<(), SlskError> {
        self.job.set_phase(DownloadPhase::Retrying);
        self.grant = None;
        self.is_asked = false;
        self.stoppable(sleep(delay)).await
    }

    async fn ask(&mut self) -> Result<(), SlskError> {
        let user = self.job.target.username.as_str();
        self.job.set_phase(DownloadPhase::Connecting);
        match self.stoppable(self.inner.peer_link(user)).await? {
            Ok(link) => {
                let request = Writer::new().str(&self.job.target.path);
                link.send(request.frame32(CODE_QUEUE_UPLOAD));
                self.is_asked = true;
                self.job.set_phase(DownloadPhase::Queued(None));
                Ok(())
            }
            Err(error) => {
                let phase = if matches!(error, SlskError::UserOffline(_)) {
                    DownloadPhase::Offline
                } else {
                    DownloadPhase::Unreachable
                };
                self.count_failure(error)?;
                self.job.set_phase(phase);
                let delay = Duration::from_secs(10 * u64::from(self.failures));
                self.stoppable(sleep(delay)).await
            }
        }
    }

    async fn run(mut self) -> Result<PathBuf, SlskError> {
        let mut poll = tokio::time::interval(POLL_QUEUE);
        poll.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            if self.inner.closed.is_cancelled() {
                return Err(SlskError::Disconnected);
            }
            if !self.is_asked {
                self.ask().await?;
                continue;
            }
            let deadline = self.grant.map(|grant| grant.start_by);
            let step = stoppable(
                &self.job.cancel,
                &self.inner.closed,
                next_step(&mut poll, &mut self.events, deadline),
            )
            .await?;
            match step {
                Step::Poll if std::mem::take(&mut self.must_ask_again) => self.is_asked = false,
                Step::Poll => {
                    let request = Writer::new().str(&self.job.target.path);
                    let user = &self.job.target.username;
                    self.inner
                        .send_to(user, request.frame32(CODE_PLACE_REQUEST));
                }
                Step::Expired => {
                    self.count_failure(SlskError::Timeout(
                        "waiting for the peer to start the upload",
                    ))?;
                    self.grant = None;
                    self.is_asked = false;
                }
                Step::Event(None) => return Err(SlskError::Disconnected),
                Step::Event(Some(event)) => {
                    if let Some(path) = self.on_event(event).await? {
                        return Ok(path);
                    }
                }
            }
        }
    }

    async fn on_event(&mut self, event: DlEvent) -> Result<Option<PathBuf>, SlskError> {
        match event {
            DlEvent::Place(place) => self.job.set_phase(DownloadPhase::Queued(Some(place))),
            DlEvent::Granted { token, size } => {
                self.grant = Some(Grant {
                    token,
                    size,
                    start_by: Instant::now() + GRANT_TO_STREAM,
                });
            }
            DlEvent::Denied(reason) => {
                self.denials += 1;
                if !is_temporary_denial(&reason) || self.denials > MAX_DENIED_RETRIES {
                    return Err(SlskError::Denied(reason));
                }
                self.start_over(DENIED_RETRY_DELAY).await?;
            }
            // Uploaders close idle connections while a file waits, so that alone is no failure
            DlEvent::LinkLost if self.grant.is_none() => self.must_ask_again = true,
            DlEvent::Failed | DlEvent::LinkLost => {
                let reason = "the peer keeps failing the upload";
                self.count_failure(SlskError::Denied(reason.into()))?;
                self.start_over(RETRY_DELAY).await?;
            }
            DlEvent::File { token, stream } => {
                let Some(grant) = self.grant.filter(|grant| grant.token == token) else {
                    return Ok(None);
                };
                self.grant = None;
                return self.receive(stream, grant.size).await;
            }
        }
        Ok(None)
    }

    async fn receive(&mut self, stream: BoxedIo, size: u64) -> Result<Option<PathBuf>, SlskError> {
        self.job.set_phase(DownloadPhase::Transferring);
        let before = self.job.completed.load(Ordering::Relaxed);
        let closed = &self.inner.closed;
        let received = self.received.as_deref();
        let error = match receive_file(self.job, stream, size, closed, received).await {
            Ok(()) => return finish(self.job).await.map(Some),
            Err(error @ (SlskError::Cancelled | SlskError::Disconnected)) => return Err(error),
            Err(error) => error,
        };
        let after = self.job.completed.load(Ordering::Relaxed);
        if after.saturating_sub(before) >= CHUNK as u64 {
            self.failures = 0;
        } else {
            self.count_failure(error)?;
        }
        self.start_over(RETRY_DELAY).await?;
        Ok(None)
    }
}

const EVENT_QUEUE: usize = 64;

impl Session {
    pub async fn download_with_received(
        &self,
        job: DownloadJob,
        received: Option<Arc<AtomicU64>>,
    ) -> Result<PathBuf, SlskError> {
        let inner = self.inner();
        let key = (job.target.username.clone(), job.target.path.clone());
        let (tx, events) = mpsc::channel(EVENT_QUEUE);
        if !lock(&inner.downloads).add(key.clone(), tx) {
            return Err(SlskError::Invalid(
                "this file is already being downloaded".into(),
            ));
        }
        let _slot = Slot { inner, key };
        Download {
            inner,
            job: &job,
            events,
            received,
            failures: 0,
            denials: 0,
            grant: None,
            is_asked: false,
            must_ask_again: false,
        }
        .run()
        .await
    }
}

enum Step {
    Poll,
    Event(Option<DlEvent>),
    Expired,
}

// The deadline is absolute: queue polls must not push the start of a granted upload further away
async fn next_step(
    poll: &mut Interval,
    events: &mut mpsc::Receiver<DlEvent>,
    deadline: Option<Instant>,
) -> Step {
    tokio::select! {
        biased;
        () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => Step::Expired,
        event = events.recv() => Step::Event(event),
        _ = poll.tick() => Step::Poll,
    }
}

fn is_temporary_denial(reason: &str) -> bool {
    let reason = reason.to_ascii_lowercase();
    [
        "too many",
        "pending shutdown",
        "queued",
        "read error",
        "busy",
    ]
    .iter()
    .any(|needle| reason.contains(needle))
}

#[cfg(test)]
mod tests;
