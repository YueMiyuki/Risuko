use std::future::Future;
use std::io::{Read, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use risuko_util::limiter::Throttle;
use risuko_util::sync::Mutex;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncSeekExt, AsyncWriteExt, BufWriter};
use tokio::task::JoinSet;
use tokio::time::{timeout, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

pub(crate) mod blockcheck;
mod map;
mod plan;
mod ranges;

use blockcheck::{BlockChecks, PartFile};
pub(crate) use map::{finalize_part, map_path_for, part_path_for, read_map};
pub(crate) use plan::Plan;
pub(crate) use ranges::RangeSet;

use super::job::Job;

pub(crate) const MAX_WORKERS: usize = 4;
const MAX_FAILURES: u32 = 3;

#[derive(Debug)]
pub(crate) enum Exit {
    Idle,
    Busy(Option<u64>),
    Corrupt,
    Gone(String),
    Failed(String),
    Fatal(String),
    Cancelled,
}

impl Exit {
    pub(crate) fn fatal(error: impl std::fmt::Display) -> Self {
        Self::Fatal(error.to_string())
    }
}

pub(crate) fn retry_delay(base: Duration, failures: u32) -> Option<Duration> {
    (failures < MAX_FAILURES).then(|| base * 2u32.pow(failures.saturating_sub(1)))
}

pub(crate) struct Wording {
    pub stalled: &'static str,
    pub closed: &'static str,
}

pub(crate) struct Part {
    pub path: PathBuf,
    pub size: u64,
    pub plan: Mutex<Plan>,
    pub checks: BlockChecks,
    pub completed: Arc<AtomicU64>,
    pub cancel: CancellationToken,
    throttle: Throttle,
    content_id: String,
    saved: AtomicU64,
}

impl Part {
    pub(crate) async fn open(
        job: &Job,
        out_path: &Path,
        size: u64,
        content_id: String,
    ) -> Result<Self, String> {
        let path = part_path_for(out_path);
        let done = map::prepare(&path, size, &content_id)
            .await
            .map_err(|error| format!("io: {error}"))?;
        map::write_map(&path, size, &content_id, &done).await;
        let total = done.total();
        job.progress.completed.store(total, Ordering::Relaxed);
        Ok(Self {
            path,
            size,
            plan: Mutex::new(Plan::new(size, done)),
            checks: BlockChecks::default(),
            completed: job.progress.completed.clone(),
            cancel: job.cancel.clone(),
            throttle: job.throttle.clone(),
            content_id,
            saved: AtomicU64::new(total),
        })
    }

    pub(crate) fn file(&self) -> PartFile<'_> {
        PartFile {
            plan: &self.plan,
            part_path: &self.path,
            size: self.size,
            completed: &self.completed,
        }
    }

    pub(crate) async fn verify(&self) -> Result<(), String> {
        self.checks.verify(&self.file(), &self.cancel).await
    }

    pub(crate) async fn verify_exit(&self) -> Result<(), Exit> {
        self.verify().await.map_err(|error| {
            if self.cancel.is_cancelled() {
                Exit::Cancelled
            } else {
                Exit::Fatal(error)
            }
        })
    }

    pub(crate) async fn save_if_changed(&self) {
        if self.plan.lock().done().total() != self.saved.load(Ordering::Relaxed) {
            self.save().await;
        }
    }

    pub(crate) async fn save(&self) {
        let done = self.plan.lock().done().clone();
        self.saved.store(done.total(), Ordering::Relaxed);
        map::write_map(&self.path, self.size, &self.content_id, &done).await;
    }

    pub(crate) fn start_over(&self) {
        self.plan.lock().clear();
        self.checks.forget();
        self.completed.store(0, Ordering::Relaxed);
    }

    pub(crate) async fn writer(&self) -> Result<Writer, Exit> {
        let file = tokio::fs::OpenOptions::new()
            .write(true)
            .open(&self.path)
            .await
            .map_err(Exit::fatal)?;
        Ok(Writer(BufWriter::with_capacity(256 * 1024, file)))
    }

    pub(crate) async fn settle(
        &self,
        writer: &mut Writer,
        claim: (u64, u64),
        received: u64,
        sender: u32,
    ) -> Result<(), Exit> {
        let flushed = writer.0.flush().await;
        let kept = if flushed.is_ok() { received } else { 0 };
        self.completed.fetch_sub(received - kept, Ordering::Relaxed);
        self.plan.lock().settle(claim, kept);
        flushed.map_err(Exit::fatal)?;
        self.checks.settled(sender, claim.0, claim.0 + kept);
        if !self.cancel.is_cancelled() {
            self.verify_exit().await?;
        }
        if self.checks.banned(sender) {
            return Err(Exit::Corrupt);
        }
        Ok(())
    }

    pub(crate) async fn publish(
        &self,
        out_path: &Path,
        auto_rename: bool,
    ) -> Result<PathBuf, String> {
        let path = finalize_part(&self.path, out_path, auto_rename).await?;
        let _ = tokio::fs::remove_file(map_path_for(&self.path)).await;
        Ok(path)
    }

    pub(crate) async fn discard(&self) {
        let _ = tokio::fs::remove_file(&self.path).await;
        let _ = tokio::fs::remove_file(map_path_for(&self.path)).await;
    }
}

pub(crate) struct Writer(BufWriter<tokio::fs::File>);

impl Writer {
    pub(crate) async fn seek(&mut self, offset: u64) -> Result<(), Exit> {
        self.0
            .seek(SeekFrom::Start(offset))
            .await
            .map(drop)
            .map_err(Exit::fatal)
    }

    pub(crate) async fn copy(
        &mut self,
        part: &Part,
        source: &mut (impl AsyncRead + Unpin),
        len: u64,
        idle: Duration,
        wording: &Wording,
        received: &mut u64,
    ) -> Result<(), Exit> {
        let mut buf = vec![0u8; 64 * 1024];
        let mut left = len;
        while left > 0 {
            let take = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
            let n = tokio::select! {
                () = part.cancel.cancelled() => return Err(Exit::Cancelled),
                read = timeout(idle, source.read(&mut buf[..take])) => match read {
                    Ok(Ok(0)) => return Err(Exit::Failed(wording.closed.into())),
                    Ok(Ok(n)) => n,
                    Ok(Err(error)) => return Err(Exit::Failed(error.to_string())),
                    Err(_) => return Err(Exit::Failed(wording.stalled.into())),
                },
            };
            tokio::select! {
                () = part.cancel.cancelled() => return Err(Exit::Cancelled),
                () = part.throttle.acquire(n) => {}
            }
            self.0.write_all(&buf[..n]).await.map_err(Exit::fatal)?;
            left -= n as u64;
            *received += n as u64;
            part.completed.fetch_add(n as u64, Ordering::Relaxed);
        }
        Ok(())
    }
}

pub(crate) fn chosen_name(job: &Job) -> Option<&str> {
    job.options
        .get_str("out")
        .map(str::trim)
        .filter(|name| !name.is_empty())
}

pub(crate) fn rate_since(bytes: u64, since: Instant) -> u64 {
    (bytes as f64 / since.elapsed().as_secs_f64()) as u64
}

pub(crate) async fn stop_workers<T: 'static>(running: &mut JoinSet<T>, cancelled: bool) {
    if cancelled {
        let drained = timeout(Duration::from_secs(5), async {
            while running.join_next().await.is_some() {}
        });
        if drained.await.is_ok() {
            return;
        }
    }
    running.shutdown().await;
}

pub(crate) async fn with_speed<T>(
    work: impl Future<Output = T>,
    counter: &AtomicU64,
    speed: &AtomicU64,
) -> T {
    tokio::pin!(work);
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut previous = counter.load(Ordering::Relaxed);
    let result = loop {
        tokio::select! {
            result = &mut work => break result,
            _ = tick.tick() => {
                let current = counter.load(Ordering::Relaxed);
                speed.store(current.saturating_sub(previous), Ordering::Relaxed);
                previous = current;
            }
        }
    };
    speed.store(0, Ordering::Relaxed);
    result
}

pub(crate) fn read_chunks(
    mut source: impl Read,
    len: u64,
    cancel: &CancellationToken,
    mut feed: impl FnMut(&[u8]),
) -> Result<u64, String> {
    let mut buf = vec![0u8; 1024 * 1024];
    let mut left = len;
    while left > 0 {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let take = buf.len().min(usize::try_from(left).unwrap_or(usize::MAX));
        let n = source
            .read(&mut buf[..take])
            .map_err(|error| error.to_string())?;
        if n == 0 {
            break;
        }
        feed(&buf[..n]);
        left -= n as u64;
    }
    Ok(len - left)
}
