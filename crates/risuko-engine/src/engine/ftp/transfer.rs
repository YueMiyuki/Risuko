use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use risuko_util::limiter::Throttle;
use serde_json::{Map, Value};
use tokio::io::{AsyncWrite, AsyncWriteExt, BufWriter};
use tokio_util::sync::CancellationToken;

use super::output;
use super::server::Server;
use crate::engine::http::verify_checksum_option;
use crate::engine::job::Job;
use crate::engine::options::json_u64;
use crate::engine::resume_meta::{self, ResumeMeta};
use crate::engine::speed_meter::SpeedMeter;

const WRITE_BUFFER_BYTES: usize = 512 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Error {
    Transient(String),
    // more bytes than the server announced, which is no progress even though more arrived
    Grew(String),
    Fatal(String),
    Cancelled,
}

impl Error {
    pub fn message(self) -> String {
        match self {
            Self::Transient(message) | Self::Grew(message) | Self::Fatal(message) => message,
            Self::Cancelled => "Download cancelled".to_string(),
        }
    }
}

pub(super) struct Remote {
    pub size: Option<u64>,
    pub mtime: Option<i64>,
}

pub(super) trait Source: Sized {
    const NAME: &'static str;

    async fn connect(server: &Server<'_>) -> Result<Self, Error>;
    async fn stat(&mut self) -> Result<Remote, Error>;
    async fn open(&mut self, offset: u64, size: Option<u64>) -> Result<u64, Error>;
    async fn read(&mut self) -> Result<&[u8], Error>;
    async fn close(&mut self) -> Result<(), String>;
}

async fn cancellable<F: Future>(cancel: &CancellationToken, step: F) -> Result<F::Output, Error> {
    tokio::select! {
        biased;
        () = cancel.cancelled() => Err(Error::Cancelled),
        done = step => Ok(done),
    }
}

pub(super) async fn download<S: Source>(server: &Server<'_>, job: &Job) -> Result<PathBuf, String> {
    let output = output::claim(job, &server.uri.path).await?;
    let completed = &job.progress.completed;
    {
        let meter = SpeedMeter::start(&job.progress, &job.cancel);
        let mut budget = Budget::new(job.options(), completed.load(Ordering::Relaxed));
        while let Err(error) = attempt::<S>(server, job, &output.part_path, meter.received()).await
        {
            let wait = budget.after(error, completed.load(Ordering::Relaxed))?;
            cancellable(&job.cancel, tokio::time::sleep(wait))
                .await
                .map_err(Error::message)?;
        }
    }
    job.progress
        .total
        .store(completed.load(Ordering::Relaxed), Ordering::Relaxed);

    verify_checksum_option(&output.part_path, job.options(), &job.cancel).await?;
    crate::engine::util::flush_file(&output.part_path)
        .await
        .map_err(|e| format!("Failed to flush output: {e}"))?;
    if job.cancel.is_cancelled() {
        return Err(Error::Cancelled.message());
    }
    let path = output.finalize(Path::new(&job.dir))?;
    resume_meta::delete(&output.part_path);
    Ok(path)
}

async fn attempt<S: Source>(
    server: &Server<'_>,
    job: &Job,
    part: &Path,
    received: &AtomicU64,
) -> Result<(), Error> {
    let (cancel, progress) = (&job.cancel, &job.progress);
    let mut source = cancellable(cancel, S::connect(server)).await??;
    let remote = cancellable(cancel, source.stat()).await??;
    progress.connections.store(1, Ordering::Relaxed);
    if let Some(size) = remote.size {
        progress.total.store(size, Ordering::Relaxed);
    }
    let current = ResumeMeta {
        size: remote.size,
        mtime: remote.mtime,
        ..Default::default()
    };
    let mut existing = std::fs::metadata(part).map_or(0, |file| file.len());
    if resume_meta::should_restart(part, existing, &current) {
        tracing::warn!("The remote file changed since the partial was started, restarting");
        let _ = std::fs::remove_file(part);
        resume_meta::delete(part);
        existing = 0;
    }
    let known = remote
        .size
        .or_else(|| Some(progress.total.load(Ordering::Relaxed)).filter(|total| *total > 0));
    if existing > 0 && known == Some(existing) {
        progress.completed.store(existing, Ordering::Relaxed);
        let _ = cancellable(cancel, source.close()).await?;
        return Ok(());
    }
    let wanted = match known {
        Some(known) if existing > known => 0,
        _ => existing,
    };
    let start = cancellable(cancel, source.open(wanted, remote.size)).await??;
    if start > 0 {
        tracing::info!("Resuming {} download from byte {start}", S::NAME);
    }
    progress.completed.store(start, Ordering::Relaxed);

    let file = if start > 0 {
        tokio::fs::OpenOptions::new().append(true).open(part).await
    } else {
        tokio::fs::File::create(part).await
    };
    let file = file.map_err(|e| Error::Fatal(format!("Failed to open part file: {e}")))?;
    if start == 0 {
        let part = part.to_path_buf();
        let _ = tokio::task::spawn_blocking(move || resume_meta::save(&part, &current)).await;
    }
    let mut file = BufWriter::with_capacity(WRITE_BUFFER_BYTES, file);
    let counts = Counts {
        completed: &progress.completed,
        received,
    };
    let got = copy(&mut source, &mut file, start, counts, cancel, &job.throttle).await?;
    let closed = cancellable(cancel, source.close()).await?;
    check_length(S::NAME, got, remote.size, closed)
}

struct Counts<'a> {
    completed: &'a AtomicU64,
    received: &'a AtomicU64,
}

async fn copy<S: Source>(
    source: &mut S,
    file: &mut BufWriter<impl AsyncWrite + Unpin>,
    start: u64,
    counts: Counts<'_>,
    cancel: &CancellationToken,
    throttle: &Throttle,
) -> Result<u64, Error> {
    let mut got = start;
    let ended = loop {
        let data = match cancellable(cancel, source.read()).await {
            Ok(Ok(data)) => data,
            Ok(Err(error)) | Err(error) => break Err(error),
        };
        if data.is_empty() {
            break Ok(());
        }
        if let Err(error) = cancellable(cancel, throttle.acquire(data.len())).await {
            break Err(error);
        }
        // no flush after this: the writer may have lost bytes it had already taken
        file.write_all(data)
            .await
            .map_err(|e| Error::Fatal(format!("Failed to write: {e}")))?;
        got += data.len() as u64;
        counts.completed.store(got, Ordering::Relaxed);
        counts
            .received
            .fetch_add(data.len() as u64, Ordering::Relaxed);
    };
    file.flush()
        .await
        .map_err(|e| Error::Fatal(format!("Failed to flush: {e}")))?;
    ended.map(|()| got)
}

fn check_length(
    name: &str,
    got: u64,
    size: Option<u64>,
    closed: Result<(), String>,
) -> Result<(), Error> {
    let Some(size) = size else {
        // only the server's goodbye says that the whole file came
        return closed.map_err(|e| Error::Transient(format!("{name} finalize failed: {e}")));
    };
    let count = format!("got {got} of {size} bytes");
    if got > size {
        return Err(Error::Grew(format!("{name} size mismatch: {count}")));
    }
    if got < size {
        let reply = closed.err().map(|e| format!(" ({e})")).unwrap_or_default();
        return Err(Error::Transient(format!(
            "{name} incomplete transfer: {count}{reply}"
        )));
    }
    // an idle control connection can fail the closing reply although every byte arrived
    if let Err(e) = closed {
        tracing::warn!("{name} finalize failed: {e}");
    }
    Ok(())
}

struct Budget {
    max_tries: u64,
    retry_wait: Option<u64>,
    tries: u64,
    // a high-water mark, so a server that restarts from 0 each time still runs out of tries
    furthest: u64,
}

impl Budget {
    fn new(options: &Map<String, Value>, have: u64) -> Self {
        let number = |key: &str| options.get(key).and_then(json_u64);
        Self {
            max_tries: number("max-tries").unwrap_or(5),
            retry_wait: number("retry-wait").filter(|secs| *secs > 0),
            tries: 0,
            furthest: have,
        }
    }

    fn after(&mut self, error: Error, reached: u64) -> Result<Duration, String> {
        match &error {
            Error::Transient(_) if reached > self.furthest => {
                self.furthest = reached;
                self.tries = 0;
            }
            Error::Transient(_) | Error::Grew(_) => {}
            Error::Fatal(_) | Error::Cancelled => return Err(error.message()),
        }
        self.tries += 1;
        let message = error.message();
        if self.max_tries != 0 && self.tries >= self.max_tries {
            return Err(message);
        }
        let secs = self
            .retry_wait
            .unwrap_or_else(|| (1 << self.tries.min(5)).min(30));
        let wait = Duration::from_secs(secs);
        tracing::warn!(
            "Transfer attempt {} failed ({message}), retrying in {wait:?}",
            self.tries
        );
        Ok(wait)
    }
}

#[cfg(test)]
mod tests;
