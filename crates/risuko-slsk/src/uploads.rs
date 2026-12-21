use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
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
use crate::wire::{Reader, Writer};

const RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);
const OFFSET_TIMEOUT: Duration = Duration::from_secs(30);
const WRITE_IDLE: Duration = Duration::from_secs(60);
const LINGER: Duration = Duration::from_secs(5);
const CHUNK: usize = 64 * 1024;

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

struct Started {
    progress: Arc<Mutex<Option<(Instant, u64)>>>,
    id: u64,
    user: String,
    vpath: String,
    sent: Arc<AtomicU64>,
    cancel: CancellationToken,
}

impl Inner {
    pub(crate) fn enqueue_upload(self: &Arc<Self>, user: &str, link: &PeerLink, vpath: &str) {
        let deny = |reason: &str| {
            link.send(
                Writer::new()
                    .str(vpath)
                    .str(reason)
                    .frame32(CODE_UPLOAD_DENIED),
            );
        };
        if !self.sharing.load(Ordering::Relaxed) {
            return deny("File not shared.");
        }
        let Some(file) = self.cfg.shares.resolve(vpath) else {
            return deny("File not shared.");
        };
        {
            let mut state = lock(&self.state);
            let duplicate = state
                .queue
                .iter()
                .any(|item| item.user == user && item.vpath == vpath)
                || state
                    .active
                    .values()
                    .any(|item| item.user == user && item.vpath == vpath);
            if duplicate {
                return;
            }
            let queued = state.queue.iter().filter(|item| item.user == user).count();
            if queued >= self.cfg.max_queued_per_user {
                drop(state);
                return deny("Too many files queued.");
            }
            state.queue.push_back(QueuedUpload {
                user: user.to_string(),
                vpath: vpath.to_string(),
                size: file.size,
            });
        }
        self.wake_uploads.notify_one();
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
        let progress = Arc::new(Mutex::new(None));
        let cancel = CancellationToken::new();
        state.active.insert(
            id,
            ActiveUpload {
                user: item.user.clone(),
                vpath: item.vpath.clone(),
                size: item.size,
                sent: sent.clone(),
                progress: progress.clone(),
                cancel: cancel.clone(),
            },
        );
        Some(Started {
            progress,
            id,
            user: item.user,
            vpath: item.vpath,
            sent,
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

    pub(crate) fn drop_all_uploads(&self) {
        let mut state = lock(&self.state);
        state.queue.clear();
        for item in state.active.values() {
            item.cancel.cancel();
        }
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
        let result = self.transfer_upload(&job).await;
        lock(&self.state).active.remove(&job.id);
        if let Ok((bytes, elapsed)) = &result {
            self.record_upload_speed(*bytes, *elapsed);
        }
        if let Err(error) = result {
            tracing::debug!(
                "[slsk] upload of {} to {} ended: {error}",
                job.vpath,
                job.user
            );
            self.send_to(
                &job.user,
                Writer::new().str(&job.vpath).frame32(CODE_UPLOAD_FAILED),
            );
        }
        self.wake_uploads.notify_one();
    }

    async fn transfer_upload(
        self: &Arc<Self>,
        job: &Started,
    ) -> Result<(u64, Duration), SlskError> {
        if !self.sharing.load(Ordering::Relaxed) {
            return Err(SlskError::Denied("sharing is turned off".into()));
        }
        let file = self
            .cfg
            .shares
            .resolve(&job.vpath)
            .ok_or_else(|| SlskError::Denied("file is no longer shared".into()))?;
        let size = file.size;
        let link = self.peer_link(&job.user).await?;
        let token = self.new_token();
        let (tx, rx) = oneshot::channel();
        lock(&self.state).up_waiters.insert(token, tx);
        link.send(
            Writer::new()
                .u32(1)
                .u32(token)
                .str(&job.vpath)
                .u64(size)
                .frame32(CODE_TRANSFER_REQUEST),
        );
        let answer = tokio::select! {
            answer = timeout(RESPONSE_TIMEOUT, rx) => answer,
            () = job.cancel.cancelled() => {
                lock(&self.state).up_waiters.remove(&token);
                return Err(SlskError::Cancelled);
            }
        };
        lock(&self.state).up_waiters.remove(&token);
        if answer.is_err() {
            self.close_link(&job.user, link.id);
        }
        match answer {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(reason))) => return Err(SlskError::Denied(reason)),
            _ => return Err(SlskError::Timeout("waiting for the transfer response")),
        }
        let mut stream = self.open_connection(&job.user, "F").await?;
        stream.write_all(&token.to_le_bytes()).await?;
        let mut offset = [0u8; 8];
        timeout(OFFSET_TIMEOUT, stream.read_exact(&mut offset))
            .await
            .map_err(|_| SlskError::Timeout("waiting for the file offset"))??;
        let offset = u64::from_le_bytes(offset);
        if offset > size {
            return Err(SlskError::Denied("invalid resume offset".into()));
        }
        let mut handle = tokio::fs::File::open(&file.real_path).await?;
        handle.seek(std::io::SeekFrom::Start(offset)).await?;
        job.sent.store(offset, Ordering::Relaxed);
        let started = Instant::now();
        *lock(&job.progress) = Some((started, offset));
        let mut buf = vec![0u8; CHUNK];
        let mut position = offset;
        while position < size {
            let want = CHUNK.min((size - position) as usize);
            let count = handle.read(&mut buf[..want]).await?;
            if count == 0 {
                return Err(SlskError::Io(std::io::ErrorKind::UnexpectedEof.into()));
            }
            if let Some(throttle) = &self.cfg.upload_throttle {
                throttle.acquire(count).await;
            }
            tokio::select! {
                written = timeout(WRITE_IDLE, stream.write_all(&buf[..count])) => {
                    written.map_err(|_| SlskError::Timeout("sending file data"))??;
                }
                () = job.cancel.cancelled() => return Err(SlskError::Cancelled),
                () = self.closed.cancelled() => return Err(SlskError::Disconnected),
            }
            position += count as u64;
            job.sent.store(position, Ordering::Relaxed);
        }
        stream.flush().await?;
        let mut tail = [0u8; 1];
        let _ = timeout(LINGER, stream.read(&mut tail)).await;
        Ok((size - offset, started.elapsed()))
    }
}

impl Session {
    pub fn uploads(&self) -> Vec<UploadInfo> {
        let state = lock(&self.inner.state);
        let active = state.active.values().map(|item| {
            let sent = item.sent.load(Ordering::Relaxed);
            let speed = lock(&item.progress).map_or(0, |(started, base)| {
                let millis = started.elapsed().as_millis().max(1) as u64;
                sent.saturating_sub(base).saturating_mul(1000) / millis
            });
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

    pub fn cancel_upload(&self, user: &str, path: &str) -> bool {
        let mut state = lock(&self.inner.state);
        let before = state.queue.len();
        state
            .queue
            .retain(|item| !(item.user == user && item.vpath == path));
        let mut found = state.queue.len() != before;
        for item in state.active.values() {
            if item.user == user && item.vpath == path {
                item.cancel.cancel();
                found = true;
            }
        }
        found
    }

    pub fn clear_upload_queue(&self) {
        lock(&self.inner.state).queue.clear();
    }
}
