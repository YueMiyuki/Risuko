use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::oneshot;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

use crate::error::SlskError;
use crate::peers::PeerLink;
use crate::session::{
    lock, ActiveUpload, Inner, QueuedUpload, Session, UploadInfo, UploadState,
    CODE_TRANSFER_REQUEST, CODE_UPLOAD_DENIED, CODE_UPLOAD_FAILED,
};
use crate::transfer::transfer_chunk;
use crate::wire::{Reader, Writer};

const RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);
const OFFSET_TIMEOUT: Duration = Duration::from_secs(30);
const WRITE_IDLE: Duration = Duration::from_secs(60);
const LINGER: Duration = Duration::from_secs(5);
const CHUNK: usize = 64 * 1024;
const MAX_TOTAL_QUEUED: usize = 512;

enum UploadError {
    Cancelled,
    Disconnected,
    Unshared(&'static str),
    PeerRejected(String),
    Transient(SlskError),
}

impl From<SlskError> for UploadError {
    fn from(error: SlskError) -> Self {
        match error {
            SlskError::Cancelled => Self::Cancelled,
            SlskError::Disconnected => Self::Disconnected,
            other => Self::Transient(other),
        }
    }
}

impl From<std::io::Error> for UploadError {
    fn from(error: std::io::Error) -> Self {
        Self::Transient(SlskError::Io(error))
    }
}

pub(crate) fn spawn_scheduler(inner: Arc<Inner>) {
    tokio::spawn(async move {
        loop {
            tokio::select! {
                () = inner.wake_uploads.notified() => {}
                () = sleep(Duration::from_secs(5)) => {}
                () = inner.closed.cancelled() => return,
            }
            while let Some(item) = inner.next_upload() {
                let worker = inner.clone();
                tokio::spawn(async move { worker.run_upload(item).await });
            }
        }
    });
}

struct Waiter<'a> {
    inner: &'a Inner,
    token: u32,
}

impl Drop for Waiter<'_> {
    fn drop(&mut self) {
        lock(&self.inner.state).up_waiters.remove(&self.token);
    }
}

struct Started {
    real: PathBuf,
    id: u64,
    user: String,
    vpath: String,
    sent: Arc<AtomicU64>,
    speed: Arc<AtomicU64>,
    cancel: CancellationToken,
}

impl Inner {
    pub(crate) fn enqueue_upload(
        self: &Arc<Self>,
        user: &str,
        link: &PeerLink,
        vpath: &str,
    ) -> Result<(), &'static str> {
        let Some((real, size)) = self.cfg.shares.indexed_entry(vpath) else {
            return Err("File not shared.");
        };
        {
            let mut state = lock(&self.state);
            if !self.sharing.load(Ordering::Acquire) {
                return Err("File not shared.");
            }
            let duplicate = state
                .queue
                .iter()
                .any(|item| item.user == user && item.vpath == vpath)
                || state
                    .active
                    .values()
                    .any(|item| item.user == user && item.vpath == vpath);
            if duplicate {
                return Ok(());
            }
            let queued = state.queue.iter().filter(|item| item.user == user).count();
            if queued >= self.queue_limit.load(Ordering::Relaxed)
                || state.queue.len() >= MAX_TOTAL_QUEUED
            {
                return Err("Too many files queued.");
            }
            state.queue.push_back(QueuedUpload {
                user: user.to_string(),
                vpath: vpath.to_string(),
                size,
                real,
                link: link.clone(),
            });
        }
        self.wake_uploads.notify_one();
        Ok(())
    }

    fn next_upload(&self) -> Option<Started> {
        let slots = self.slots.load(Ordering::Relaxed);
        let mut state = lock(&self.state);
        if state.active.len() >= slots {
            return None;
        }
        let load = |user: &str, state: &crate::session::State| {
            state
                .active
                .values()
                .filter(|item| item.user == user)
                .count()
        };
        let index = state
            .queue
            .iter()
            .enumerate()
            .min_by_key(|(position, item)| (load(&item.user, &state), *position))
            .map(|(position, _)| position)?;
        let item = state.queue.remove(index)?;
        let id = self.new_id();
        let sent = Arc::new(AtomicU64::new(0));
        let speed = Arc::new(AtomicU64::new(0));
        let cancel = CancellationToken::new();
        state.active.insert(
            id,
            ActiveUpload {
                user: item.user.clone(),
                vpath: item.vpath.clone(),
                size: item.size,
                real: item.real.clone(),
                link: item.link,
                sent: sent.clone(),
                speed: speed.clone(),
                cancel: cancel.clone(),
            },
        );
        Some(Started {
            real: item.real,
            id,
            user: item.user,
            vpath: item.vpath,
            sent,
            speed,
            cancel,
        })
    }

    fn record_upload_speed(&self, bytes: u64, elapsed: Duration) {
        let millis = elapsed.as_millis().max(1) as u64;
        if bytes < 64 * 1024 {
            return;
        }
        let speed = u32::try_from(bytes.saturating_mul(1000) / millis).unwrap_or(u32::MAX);
        let previous = self.avg_upload_speed.load(Ordering::Relaxed);
        let average = if previous == 0 {
            speed
        } else {
            ((u64::from(previous) * 3 + u64::from(speed)) / 4) as u32
        };
        self.avg_upload_speed.store(average, Ordering::Relaxed);
        self.send_server(Writer::new().u32(speed).frame32(121));
    }

    // The downloader is told, or it would wait in our queue for ever
    fn retire_uploads(&self, reason: &str, hit: impl Fn(&str, &str, &Path) -> bool) -> bool {
        let mut denied = Vec::new();
        {
            let mut state = lock(&self.state);
            state.queue.retain(|item| {
                let retired = hit(&item.user, &item.vpath, &item.real);
                if retired {
                    denied.push((item.user.clone(), item.vpath.clone(), item.link.clone()));
                }
                !retired
            });
            for item in state.active.values() {
                if !item.cancel.is_cancelled() && hit(&item.user, &item.vpath, &item.real) {
                    item.cancel.cancel();
                    denied.push((item.user.clone(), item.vpath.clone(), item.link.clone()));
                }
            }
        }
        self.send_denials(reason, &denied);
        !denied.is_empty()
    }

    fn send_denials(&self, reason: &str, denied: &[(String, String, PeerLink)]) {
        for (user, vpath, link) in denied {
            let frame = Writer::new()
                .str(vpath)
                .str(reason)
                .frame32(CODE_UPLOAD_DENIED);
            if link.is_open() {
                link.send(frame);
            } else {
                self.send_to(user, frame);
            }
        }
    }

    pub(crate) fn drop_all_uploads(&self) {
        self.retire_uploads("File not shared.", |_, _, _| true);
    }

    pub(crate) fn drop_stale_uploads(&self) {
        self.retire_uploads("File not shared.", |_, vpath, real| {
            self.cfg.shares.indexed_path(vpath).as_deref() != Some(real)
        });
    }

    pub(crate) fn on_transfer_response(&self, payload: &[u8]) -> Result<(), SlskError> {
        let mut reader = Reader::new(payload);
        let token = reader.u32()?;
        let allowed = reader.bool()?;
        let reason = if allowed {
            String::new()
        } else {
            reader.str().unwrap_or_default()
        };
        if let Some(waiter) = lock(&self.state).up_waiters.remove(&token) {
            let _ = waiter.send(if allowed { Ok(()) } else { Err(reason) });
        }
        Ok(())
    }

    async fn run_upload(self: Arc<Self>, job: Started) {
        let result = tokio::select! {
            biased;
            () = job.cancel.cancelled() => Err(UploadError::Cancelled),
            () = self.closed.cancelled() => Err(UploadError::Disconnected),
            result = self.transfer_upload(&job) => result,
        };
        job.speed.store(0, Ordering::Relaxed);
        lock(&self.state).active.remove(&job.id);
        match result {
            Ok((bytes, elapsed)) => self.record_upload_speed(bytes, elapsed),
            Err(UploadError::Cancelled | UploadError::Disconnected) => {}
            Err(UploadError::PeerRejected(reason)) => {
                tracing::debug!(
                    "[slsk] upload of {} rejected by {}: {reason}",
                    job.vpath,
                    job.user
                );
            }
            Err(UploadError::Unshared(reason)) => {
                if !job.cancel.is_cancelled() {
                    self.send_to(
                        &job.user,
                        Writer::new()
                            .str(&job.vpath)
                            .str(reason)
                            .frame32(CODE_UPLOAD_DENIED),
                    );
                }
            }
            Err(UploadError::Transient(error)) => {
                tracing::debug!(
                    "[slsk] upload of {} to {} ended: {error}",
                    job.vpath,
                    job.user
                );
                if !job.cancel.is_cancelled() {
                    self.send_to(
                        &job.user,
                        Writer::new().str(&job.vpath).frame32(CODE_UPLOAD_FAILED),
                    );
                }
            }
        }
        self.wake_uploads.notify_one();
    }

    async fn transfer_upload(
        self: &Arc<Self>,
        job: &Started,
    ) -> Result<(u64, Duration), UploadError> {
        if !self.sharing.load(Ordering::Acquire) {
            return Err(UploadError::Unshared("File not shared."));
        }
        let shares = self.cfg.shares.clone();
        let vpath = job.vpath.clone();
        let real = job.real.clone();
        let file = tokio::task::spawn_blocking(move || shares.resolve(&vpath))
            .await
            .ok()
            .flatten()
            .filter(|file| file.real_path == real)
            .ok_or(UploadError::Unshared("File not shared."))?;
        let size = file.size;
        if let Some(active) = lock(&self.state).active.get_mut(&job.id) {
            active.size = size;
        }
        let link = self.peer_link(&job.user).await?;
        let token = self.new_token();
        let (tx, rx) = oneshot::channel();
        lock(&self.state).up_waiters.insert(token, tx);
        let waiter = Waiter { inner: self, token };
        link.send(
            Writer::new()
                .u32(1)
                .u32(token)
                .str(&job.vpath)
                .u64(size)
                .frame32(CODE_TRANSFER_REQUEST),
        );
        let answer = timeout(RESPONSE_TIMEOUT, rx).await;
        drop(waiter);
        if answer.is_err() {
            self.close_link(&job.user, link.id);
        }
        match answer {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(reason))) => return Err(UploadError::PeerRejected(reason)),
            _ => return Err(SlskError::Timeout("waiting for the transfer response").into()),
        }
        let (mut stream, _) = self.open_connection(&job.user, "F").await?;
        timeout(WRITE_IDLE, stream.write_all(&token.to_le_bytes()))
            .await
            .map_err(|_| SlskError::Timeout("sending file token"))??;
        let mut offset = [0u8; 8];
        timeout(OFFSET_TIMEOUT, stream.read_exact(&mut offset))
            .await
            .map_err(|_| SlskError::Timeout("waiting for the file offset"))??;
        let offset = u64::from_le_bytes(offset);
        if offset > size {
            return Err(UploadError::PeerRejected("invalid resume offset".into()));
        }
        let shares = self.cfg.shares.clone();
        let vpath = job.vpath.clone();
        let real = job.real.clone();
        let (handle, shared) = tokio::task::spawn_blocking(move || shares.open(&vpath))
            .await
            .ok()
            .flatten()
            .filter(|(_, file)| file.real_path == real)
            .ok_or(UploadError::Unshared("File not shared."))?;
        if shared.size < size {
            return Err(SlskError::Io(std::io::ErrorKind::UnexpectedEof.into()).into());
        }
        let mut handle = tokio::fs::File::from_std(handle);
        handle.seek(std::io::SeekFrom::Start(offset)).await?;
        job.sent.store(offset, Ordering::Relaxed);
        let started = Instant::now();
        let mut window_start = started;
        let mut window_bytes = 0u64;
        let mut buf = vec![0u8; CHUNK];
        let mut position = offset;
        while position < size {
            let step = transfer_chunk(self.cfg.upload_throttle.as_ref(), CHUNK);
            let want = step.min((size - position) as usize);
            let count = handle.read(&mut buf[..want]).await?;
            if count == 0 {
                return Err(SlskError::Io(std::io::ErrorKind::UnexpectedEof.into()).into());
            }
            if let Some(throttle) = &self.cfg.upload_throttle {
                throttle.acquire(count).await;
            }
            timeout(WRITE_IDLE, stream.write_all(&buf[..count]))
                .await
                .map_err(|_| SlskError::Timeout("sending file data"))??;
            position += count as u64;
            job.sent.store(position, Ordering::Relaxed);
            window_bytes += count as u64;
            let elapsed_ms = window_start.elapsed().as_millis() as u64;
            if elapsed_ms >= 500 {
                job.speed.store(
                    window_bytes.saturating_mul(1000) / elapsed_ms,
                    Ordering::Relaxed,
                );
                window_start = Instant::now();
                window_bytes = 0;
            } else if job.speed.load(Ordering::Relaxed) == 0 {
                let total_ms = started.elapsed().as_millis().max(1) as u64;
                job.speed.store(
                    position.saturating_sub(offset).saturating_mul(1000) / total_ms,
                    Ordering::Relaxed,
                );
            }
        }
        timeout(WRITE_IDLE, stream.flush())
            .await
            .map_err(|_| SlskError::Timeout("flushing file data"))??;
        let elapsed = started.elapsed();
        let mut tail = [0u8; 1];
        let _ = timeout(LINGER, stream.read(&mut tail)).await;
        Ok((size - offset, elapsed))
    }
}

impl Session {
    pub fn uploads(&self) -> Vec<UploadInfo> {
        let state = lock(&self.inner().state);
        let active = state.active.values().map(|item| {
            let sent = item.sent.load(Ordering::Relaxed);
            let speed = item.speed.load(Ordering::Relaxed);
            UploadInfo {
                username: item.user.clone(),
                path: item.vpath.clone(),
                size: item.size,
                sent,
                speed,
                state: UploadState::Active,
            }
        });
        let queued = state
            .queue
            .iter()
            .enumerate()
            .map(|(index, item)| UploadInfo {
                username: item.user.clone(),
                path: item.vpath.clone(),
                size: item.size,
                sent: 0,
                speed: 0,
                state: UploadState::Queued(index as u32 + 1),
            });
        active.chain(queued).collect()
    }

    pub fn upload_speed(&self) -> u64 {
        lock(&self.inner().state)
            .active
            .values()
            .map(|item| item.speed.load(Ordering::Relaxed))
            .sum()
    }

    pub fn cancel_upload(&self, user: &str, path: &str) -> bool {
        self.inner().retire_uploads("Cancelled", |owner, vpath, _| {
            owner == user && vpath == path
        })
    }

    pub fn clear_upload_queue(&self) {
        let inner = self.inner();
        let denied: Vec<_> = {
            let mut state = lock(&inner.state);
            state
                .queue
                .drain(..)
                .map(|item| (item.user, item.vpath, item.link))
                .collect()
        };
        inner.send_denials("Cancelled", &denied);
    }
}
