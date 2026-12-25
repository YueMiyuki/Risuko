use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::config::{validate_remote_relative, SinkConfig, UploadSinkRecord};
use super::manager::UploadSinkManager;
use super::post_action;
use super::sink::{Control, Sink, Source, UploadError};
use crate::engine::events::AppEvent;
use crate::engine::util::now_secs;
use crate::traits::EventSink;

const MAX_FINISHED_JOBS: usize = 200;

const MAX_UPLOAD_ATTEMPTS: u32 = 3;

const RETRY_STEP: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 2000 });

const ANNOUNCE_GAP: Duration = Duration::from_secs(1);

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum JobStatus {
    Queued,
    Active,
    Complete,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadJob {
    pub id: String,
    pub gid: String,
    pub sink_id: String,
    pub local_path: PathBuf,
    pub remote_relative: String,
    pub size: u64,
    pub uploaded: u64,
    pub status: JobStatus,
    pub error: Option<String>,
    pub created_at: u64,
    pub started_at: Option<u64>,
    pub finished_at: Option<u64>,
}

struct Slot {
    number: u64,
    job: UploadJob,
    cancel: CancellationToken,
    sent: Arc<AtomicU64>,
    // Taken by the worker, so that no secret outlives the upload
    destination: Option<Box<UploadSinkRecord>>,
}

#[derive(Default)]
pub(super) struct Queue {
    jobs: HashMap<String, Slot>,
    waiting: VecDeque<String>,
    finished: VecDeque<String>,
    workers: usize,
    enqueued: u64,
}

impl Queue {
    fn finish(&mut self, id: &str, status: JobStatus, error: Option<String>) {
        let Some(slot) = self.jobs.get_mut(id) else {
            return;
        };
        slot.destination = None;
        slot.job.status = status;
        slot.job.error = error;
        slot.job.uploaded = match status {
            JobStatus::Complete => slot.job.size,
            _ => slot.sent.load(Ordering::Relaxed).min(slot.job.size),
        };
        slot.job.finished_at = Some(now_secs());
        self.finished.push_back(id.to_string());
        while self.finished.len() > MAX_FINISHED_JOBS {
            if let Some(oldest) = self.finished.pop_front() {
                self.jobs.remove(&oldest);
            }
        }
    }
}

struct Order {
    id: String,
    local_path: PathBuf,
    remote: String,
    destination: UploadSinkRecord,
    control: Control,
}

// The sink a worker used last, kept for its open connections
type Reused = Option<(SinkConfig, Sink)>;

impl UploadSinkManager {
    fn queue(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub async fn list_jobs(&self) -> Vec<UploadJob> {
        let queue = self.queue();
        let mut slots: Vec<&Slot> = queue.jobs.values().collect();
        // Many jobs share a second, and the list must not shuffle between two looks
        slots.sort_by_key(|slot| std::cmp::Reverse(slot.number));
        slots
            .into_iter()
            .map(|slot| {
                let mut job = slot.job.clone();
                if job.status == JobStatus::Active {
                    job.uploaded = slot.sent.load(Ordering::Relaxed).min(job.size);
                }
                job
            })
            .collect()
    }

    pub async fn has_pending_jobs(&self) -> bool {
        self.queue()
            .jobs
            .values()
            .any(|slot| matches!(slot.job.status, JobStatus::Queued | JobStatus::Active))
    }

    pub async fn cancel_job(&self, id: &str) -> Result<(), String> {
        {
            let mut queue = self.queue();
            let status = queue.jobs.get(id).map(|slot| {
                slot.cancel.cancel();
                slot.job.status
            });
            match status {
                Some(JobStatus::Queued) => queue.finish(id, JobStatus::Cancelled, None),
                Some(JobStatus::Active) => return Ok(()),
                _ => return Err(format!("job {id} not found")),
            }
        }
        self.announcer.announce();
        Ok(())
    }

    pub async fn clear_history(&self) {
        let mut queue = self.queue();
        for id in std::mem::take(&mut queue.finished) {
            queue.jobs.remove(&id);
        }
    }

    pub async fn enqueue_for_file(
        self: &Arc<Self>,
        gid: &str,
        local_path: PathBuf,
        remote_relative: String,
        task_kind: &str,
        keep_local: bool,
    ) {
        let remote_relative = match validate_remote_relative(&remote_relative) {
            Ok(safe) => safe,
            Err(e) => return skip(&local_path, &e),
        };
        let size = match tokio::fs::metadata(&local_path).await {
            Ok(meta) if meta.is_file() => meta.len(),
            Ok(_) => return skip(&local_path, "not a file"),
            Err(e) => return skip(&local_path, &e.to_string()),
        };
        let category = local_path
            .file_name()
            .and_then(|name| name.to_str())
            .and_then(super::resolve_category);
        let Some(destination) = self.destination_for(
            &local_path,
            size,
            category.as_deref(),
            task_kind,
            keep_local,
        ) else {
            return;
        };

        let id = risuko_util::format_uuid_v4(rand::random());
        let job = UploadJob {
            id: id.clone(),
            gid: gid.to_string(),
            sink_id: destination.id.clone(),
            local_path,
            remote_relative,
            size,
            uploaded: 0,
            status: JobStatus::Queued,
            error: None,
            created_at: now_secs(),
            started_at: None,
            finished_at: None,
        };
        let limit = self.max_concurrency();
        let needs_worker = {
            let mut queue = self.queue();
            queue.enqueued += 1;
            let number = queue.enqueued;
            queue.jobs.insert(
                id.clone(),
                Slot {
                    number,
                    job,
                    cancel: CancellationToken::new(),
                    sent: Arc::default(),
                    destination: Some(Box::new(destination)),
                },
            );
            queue.waiting.push_back(id);
            let needs_worker = queue.workers < limit;
            queue.workers += usize::from(needs_worker);
            needs_worker
        };
        self.announcer.announce();
        if needs_worker {
            tokio::spawn(self.clone().work());
        }
    }

    // A worker lives only while jobs wait
    async fn work(self: Arc<Self>) {
        let mut reused = None;
        while let Some(order) = self.next_order() {
            self.announcer.announce();
            self.run(order, &mut reused).await;
            self.announcer.announce();
        }
    }

    fn next_order(&self) -> Option<Order> {
        let mut queue = self.queue();
        while let Some(id) = queue.waiting.pop_front() {
            let Some(slot) = queue.jobs.get_mut(&id) else {
                continue;
            };
            // A cancelled job is left in the line and passed over here
            if slot.job.status != JobStatus::Queued {
                continue;
            }
            let Some(destination) = slot.destination.take() else {
                continue;
            };
            slot.job.status = JobStatus::Active;
            slot.job.started_at = Some(now_secs());
            return Some(Order {
                local_path: slot.job.local_path.clone(),
                remote: slot.job.remote_relative.clone(),
                destination: *destination,
                control: Control {
                    cancel: slot.cancel.clone(),
                    sent: slot.sent.clone(),
                },
                id,
            });
        }
        queue.workers -= 1;
        None
    }

    async fn run(&self, order: Order, reused: &mut Reused) {
        let result = self.send(&order, reused).await;
        let (status, error) = if order.control.cancel.is_cancelled() {
            (JobStatus::Cancelled, None)
        } else {
            match result {
                Ok(source) => {
                    let after = post_action::run(&source, &order.remote, &order.destination).await;
                    let warning = after.err().map(|e| {
                        tracing::warn!("upload {}: {e}", order.id);
                        format!("Uploaded, but {e}")
                    });
                    self.mark_used(&order.destination.id);
                    (JobStatus::Complete, warning)
                }
                Err(e) => (JobStatus::Failed, Some(e.message)),
            }
        };
        self.queue().finish(&order.id, status, error);
    }

    async fn send(&self, order: &Order, reused: &mut Reused) -> Result<Source, UploadError> {
        let config = self.current_config(&order.destination);
        let sink = match reused {
            Some((used, sink)) if *used == config => sink,
            _ => {
                let sink = Sink::new(&config)
                    .map_err(|e| UploadError::fatal(format!("sink init failed: {e}")))?;
                &reused.insert((config, sink)).1
            }
        };
        let mut attempt = 1;
        loop {
            match self.attempt(sink, order).await {
                Err(e) if e.retryable && attempt < MAX_UPLOAD_ATTEMPTS => {
                    tracing::warn!(
                        "upload {}: attempt {attempt} failed ({e}), retrying",
                        order.id
                    );
                    let pause = async {
                        tokio::time::sleep(RETRY_STEP * attempt).await;
                        Ok(())
                    };
                    order.control.unless_cancelled(pause).await?;
                    attempt += 1;
                }
                other => return other,
            }
        }
    }

    async fn attempt(&self, sink: &Sink, order: &Order) -> Result<Source, UploadError> {
        if order.control.cancel.is_cancelled() {
            return Err(UploadError::cancelled());
        }
        let source = Source::open(&order.local_path).await?;
        order.control.sent.store(0, Ordering::Relaxed);
        if let Some(slot) = self.queue().jobs.get_mut(&order.id) {
            slot.job.size = source.len;
        }
        sink.upload(&source, &order.remote, &order.control).await?;
        source.check_unchanged().await?;
        Ok(source)
    }
}

fn skip(path: &Path, why: &str) {
    tracing::warn!("upload: skipping {}: {why}", path.display());
}

// Tells that the jobs changed, at most once per ANNOUNCE_GAP
pub(super) struct Announcer {
    events: Arc<dyn EventSink>,
    gate: Mutex<Gate>,
}

#[derive(Default)]
struct Gate {
    open_at: Option<Instant>,
    is_owed: bool,
}

impl Announcer {
    pub(super) fn new(events: Arc<dyn EventSink>) -> Arc<Self> {
        Arc::new(Self {
            events,
            gate: Mutex::default(),
        })
    }

    pub(super) fn announce(self: &Arc<Self>) {
        let mut gate = self.gate.lock().unwrap_or_else(|e| e.into_inner());
        if gate.is_owed {
            return;
        }
        let now = Instant::now();
        match gate.open_at {
            Some(open_at) if now < open_at => {
                gate.is_owed = true;
                let this = self.clone();
                tokio::spawn(async move {
                    tokio::time::sleep_until(open_at).await;
                    {
                        let mut gate = this.gate.lock().unwrap_or_else(|e| e.into_inner());
                        gate.is_owed = false;
                        gate.open_at = Some(Instant::now() + ANNOUNCE_GAP);
                    }
                    this.events.emit(AppEvent::UploadsChanged);
                });
            }
            _ => {
                gate.open_at = Some(now + ANNOUNCE_GAP);
                drop(gate);
                self.events.emit(AppEvent::UploadsChanged);
            }
        }
    }
}

#[cfg(test)]
mod tests;
