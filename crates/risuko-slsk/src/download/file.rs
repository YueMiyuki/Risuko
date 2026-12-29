use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use risuko_http::BoxedIo;
use risuko_util::limiter::{tightest, Throttle};
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::{stoppable, DownloadJob};
use crate::error::SlskError;

const OFFSET_WRITE_TIMEOUT: Duration = Duration::from_secs(30);
const READ_IDLE: Duration = Duration::from_secs(60);
const MAX_NUMBERED_NAMES: u32 = 10_000;
pub(crate) const CHUNK: usize = 64 * 1024;

pub(crate) fn transfer_chunk(throttle: Option<&Arc<Throttle>>) -> usize {
    let limit = throttle.map_or(0, |throttle| {
        tightest(throttle.global().limit_bps(), throttle.task().limit_bps())
    });
    if limit == 0 {
        CHUNK
    } else {
        usize::try_from(limit / 4)
            .unwrap_or(CHUNK)
            .clamp(1024, CHUNK)
    }
}

fn numbered(path: &Path, n: u32) -> PathBuf {
    if n == 0 {
        return path.to_path_buf();
    }
    let stem = path
        .file_stem()
        .map(|stem| stem.to_string_lossy().into_owned())
        .unwrap_or_default();
    let extension = path
        .extension()
        .map(|extension| format!(".{}", extension.to_string_lossy()))
        .unwrap_or_default();
    path.with_file_name(format!("{stem} ({n}){extension}"))
}

// Creating the name first means two downloads can never settle on the same one
fn reserve(path: &Path) -> std::io::Result<PathBuf> {
    for n in 0..MAX_NUMBERED_NAMES {
        let candidate = numbered(path, n);
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(_) => return Ok(candidate),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(std::io::ErrorKind::AlreadyExists.into())
}

fn commit(part: &Path, wanted: &Path, keep_existing: bool) -> std::io::Result<PathBuf> {
    if let Some(parent) = wanted.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if !keep_existing {
        std::fs::rename(part, wanted)?;
        return Ok(wanted.to_path_buf());
    }
    let target = reserve(wanted)?;
    if let Err(error) = std::fs::rename(part, &target) {
        let _ = std::fs::remove_file(&target);
        return Err(error);
    }
    Ok(target)
}

pub(super) async fn finish(job: &DownloadJob) -> Result<PathBuf, SlskError> {
    if job.cancel.is_cancelled() {
        return Err(SlskError::Cancelled);
    }
    let (part, wanted) = (job.part_path.clone(), job.final_path.clone());
    let keep_existing = job.keep_existing;
    let moved = tokio::task::spawn_blocking(move || commit(&part, &wanted, keep_existing))
        .await
        .map_err(std::io::Error::other)??;
    Ok(moved)
}

pub(super) async fn receive_file(
    job: &DownloadJob,
    mut stream: BoxedIo,
    size: u64,
    closed: &CancellationToken,
    received_counter: Option<&AtomicU64>,
) -> Result<(), SlskError> {
    if let Some(parent) = job.part_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let existing = tokio::fs::metadata(&job.part_path)
        .await
        .map(|meta| meta.len())
        .unwrap_or(0);
    let size_changed = job
        .target
        .size
        .is_some_and(|expected| expected != 0 && expected != size);
    let offset = if existing > size || size_changed {
        0
    } else {
        existing
    };
    let mut file = tokio::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&job.part_path)
        .await?;
    file.set_len(offset).await?;
    file.seek(std::io::SeekFrom::Start(offset)).await?;
    job.total.store(size, Ordering::Relaxed);
    job.completed.store(offset, Ordering::Relaxed);
    let copy = async {
        let offset_bytes = offset.to_le_bytes();
        timeout(OFFSET_WRITE_TIMEOUT, stream.write_all(&offset_bytes))
            .await
            .map_err(|_| SlskError::Timeout("sending file offset"))??;
        let mut received = offset;
        let mut buf = vec![0u8; CHUNK];
        while received < size {
            let want = transfer_chunk(job.throttle.as_ref()).min((size - received) as usize);
            let count = timeout(READ_IDLE, stream.read(&mut buf[..want]))
                .await
                .map_err(|_| SlskError::Timeout("receiving file data"))??;
            if count == 0 {
                return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
            }
            if let Some(throttle) = &job.throttle {
                throttle.acquire(count).await;
            }
            file.write_all(&buf[..count]).await?;
            received += count as u64;
            job.completed.store(received, Ordering::Relaxed);
            if let Some(counter) = received_counter {
                counter.fetch_add(count as u64, Ordering::Relaxed);
            }
        }
        Ok(())
    };
    let copied = stoppable(&job.cancel, closed, copy).await;
    // Also after a cancel: the partial file is what a later run resumes from
    file.flush().await?;
    copied?
}

#[cfg(test)]
mod tests;
