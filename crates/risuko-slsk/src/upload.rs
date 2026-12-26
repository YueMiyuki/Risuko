use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use risuko_http::BoxedIo;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use crate::download::{transfer_chunk, CHUNK};
use crate::error::SlskError;
use crate::links::PeerLink;
use crate::requests::{
    CODE_PLACE_RESPONSE, CODE_TRANSFER_REQUEST, CODE_UPLOAD_DENIED, CODE_UPLOAD_FAILED,
};
use crate::session::{Inner, Session};
use crate::waiters::lock;
use crate::wire::{Reader, Writer};

mod queue;

use queue::Upload;
pub(crate) use queue::Uploads;
pub use queue::{UploadInfo, UploadState};

const RESPONSE_TIMEOUT: Duration = Duration::from_secs(60);
const OFFSET_TIMEOUT: Duration = Duration::from_secs(30);
const WRITE_IDLE: Duration = Duration::from_secs(60);
const LINGER: Duration = Duration::from_secs(5);
const SPEED_WINDOW: u128 = 500;
const MAX_TOTAL_QUEUED: usize = 512;
const NOT_SHARED: &str = "File not shared.";

enum Failure {
    Unshared,
    Rejected(String),
    Broken(SlskError),
}

impl<E: Into<SlskError>> From<E> for Failure {
    fn from(error: E) -> Self {
        Self::Broken(error.into())
    }
}

fn denial(path: &str, reason: &str) -> Vec<u8> {
    Writer::new()
        .str(path)
        .str(reason)
        .frame32(CODE_UPLOAD_DENIED)
}

fn short_read() -> Failure {
    std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into()
}

pub(crate) async fn schedule(inner: Arc<Inner>) {
    loop {
        inner.wake_uploads.notified().await;
        loop {
            let slots = inner.slots.load(Ordering::Relaxed);
            let Some(upload) = lock(&inner.uploads).start_next(slots) else {
                break;
            };
            tokio::spawn(inner.clone().run_upload(upload));
        }
    }
}

impl Inner {
    pub fn enqueue_upload(
        &self,
        user: &str,
        link: &PeerLink,
        path: &str,
    ) -> Result<(), &'static str> {
        let Some((real, size)) = self.cfg.shares.indexed(path) else {
            return Err(NOT_SHARED);
        };
        {
            let mut uploads = lock(&self.uploads);
            if !self.is_sharing() {
                return Err(NOT_SHARED);
            }
            let mut known = uploads.queue.iter().chain(&uploads.active);
            if known.any(|upload| upload.is(user, path)) {
                return Ok(());
            }
            let queued = uploads.queue.iter().filter(|it| it.user == user).count();
            if queued >= self.queue_limit.load(Ordering::Relaxed)
                || uploads.queue.len() >= MAX_TOTAL_QUEUED
            {
                return Err("Too many files queued.");
            }
            uploads.queue.push_back(Arc::new(Upload {
                user: user.to_string(),
                path: path.to_string(),
                real,
                link: link.clone(),
                size: AtomicU64::new(size),
                sent: AtomicU64::new(0),
                speed: AtomicU64::new(0),
                cancel: CancellationToken::new(),
            }));
        }
        self.wake_uploads.notify_one();
        Ok(())
    }

    pub fn on_place_request(&self, user: &str, link: &PeerLink, path: &str) {
        let place = lock(&self.uploads)
            .queue
            .iter()
            .position(|upload| upload.is(user, path));
        if let Some(index) = place {
            let reply = Writer::new().str(path).u32(index as u32 + 1);
            link.send(reply.frame32(CODE_PLACE_RESPONSE));
        }
    }

    pub fn on_transfer_response(&self, reader: &mut Reader<'_>) -> Result<(), SlskError> {
        let token = reader.u32()?;
        let reply = if reader.bool()? {
            Ok(())
        } else {
            Err(reader.str().unwrap_or_default())
        };
        self.upload_replies.answer(&token, reply);
        Ok(())
    }

    // The downloader is told, or it would wait in our queue for ever
    fn retire_uploads(&self, reason: &str, is_retired: impl Fn(&str, &str, &Path) -> bool) -> bool {
        let is_retired = |upload: &Upload| is_retired(&upload.user, &upload.path, &upload.real);
        let mut denied = Vec::new();
        {
            let mut uploads = lock(&self.uploads);
            uploads.queue.retain(|upload| {
                let retired = is_retired(upload);
                if retired {
                    denied.push(upload.clone());
                }
                !retired
            });
            for upload in &uploads.active {
                if !upload.cancel.is_cancelled() && is_retired(upload) {
                    upload.cancel.cancel();
                    denied.push(upload.clone());
                }
            }
        }
        for upload in &denied {
            let frame = denial(&upload.path, reason);
            if upload.link.is_open() {
                upload.link.send(frame);
            } else {
                self.send_to(&upload.user, frame);
            }
        }
        !denied.is_empty()
    }

    pub fn drop_all_uploads(&self) {
        self.retire_uploads(NOT_SHARED, |_, _, _| true);
    }

    pub fn drop_stale_uploads(&self) {
        self.retire_uploads(NOT_SHARED, |_, path, real| {
            self.cfg
                .shares
                .indexed(path)
                .is_none_or(|(now, _)| now != real)
        });
    }

    async fn run_upload(self: Arc<Self>, upload: Arc<Upload>) {
        let transfer = upload
            .cancel
            .run_until_cancelled(self.transfer_upload(&upload));
        let outcome = self.closed.run_until_cancelled(transfer).await.flatten();
        upload.speed.store(0, Ordering::Relaxed);
        lock(&self.uploads)
            .active
            .retain(|it| !Arc::ptr_eq(it, &upload));
        let (user, path) = (&upload.user, &upload.path);
        match outcome {
            None => {}
            Some(Ok((bytes, elapsed))) => self.record_upload_speed(bytes, elapsed),
            Some(Err(Failure::Rejected(reason))) => {
                tracing::debug!("[slsk] upload of {path} rejected by {user}: {reason}");
            }
            Some(Err(Failure::Unshared)) => self.send_to(user, denial(path, NOT_SHARED)),
            Some(Err(Failure::Broken(error))) => {
                tracing::debug!("[slsk] upload of {path} to {user} ended: {error}");
                let failed = Writer::new().str(path).frame32(CODE_UPLOAD_FAILED);
                self.send_to(user, failed);
            }
        }
        self.wake_uploads.notify_one();
    }

    fn record_upload_speed(&self, bytes: u64, elapsed: Duration) {
        if bytes < 64 * 1024 {
            return;
        }
        let millis = elapsed.as_millis().max(1) as u64;
        let speed = u32::try_from(bytes.saturating_mul(1000) / millis).unwrap_or(u32::MAX);
        let previous = self.average_upload_speed.load(Ordering::Relaxed);
        let average = match previous {
            0 => speed,
            _ => ((u64::from(previous) * 3 + u64::from(speed)) / 4) as u32,
        };
        self.average_upload_speed.store(average, Ordering::Relaxed);
        self.send_server(Writer::new().u32(speed).frame32(121));
    }

    async fn transfer_upload(
        self: &Arc<Self>,
        upload: &Upload,
    ) -> Result<(u64, Duration), Failure> {
        if !self.is_sharing() {
            return Err(Failure::Unshared);
        }
        let (_, size) = self.open_shared(upload).await?;
        upload.size.store(size, Ordering::Relaxed);
        let mut stream = self.offer(upload, size).await?;
        let mut offset = [0u8; 8];
        timeout(OFFSET_TIMEOUT, stream.read_exact(&mut offset))
            .await
            .map_err(|_| SlskError::Timeout("waiting for the file offset"))??;
        let offset = u64::from_le_bytes(offset);
        if offset > size {
            return Err(Failure::Rejected("invalid resume offset".into()));
        }
        // Opened again: the file may have changed while the peer made up its mind
        let (file, size_now) = self.open_shared(upload).await?;
        if size_now < size {
            return Err(short_read());
        }
        let mut file = tokio::fs::File::from_std(file);
        file.seek(std::io::SeekFrom::Start(offset)).await?;
        let started = Instant::now();
        self.send_file(upload, &mut file, &mut stream, offset..size)
            .await?;
        let elapsed = started.elapsed();
        // The downloader closes once it has everything
        let _ = timeout(LINGER, stream.read(&mut [0u8; 1])).await;
        Ok((size - offset, elapsed))
    }

    async fn open_shared(&self, upload: &Upload) -> Result<(std::fs::File, u64), Failure> {
        let shares = self.cfg.shares.clone();
        let path = upload.path.clone();
        tokio::task::spawn_blocking(move || shares.open(&path))
            .await
            .ok()
            .flatten()
            .filter(|(_, real, _)| *real == upload.real)
            .map(|(file, _, size)| (file, size))
            .ok_or(Failure::Unshared)
    }

    // Asks the downloader to take the file, then opens the connection it goes over
    async fn offer(self: &Arc<Self>, upload: &Upload, size: u64) -> Result<BoxedIo, Failure> {
        let link = self.peer_link(&upload.user).await?;
        let token = self.new_token();
        let mut waiting = self.upload_replies.wait(token);
        let request = Writer::new().u32(1).u32(token).str(&upload.path).u64(size);
        link.send(request.frame32(CODE_TRANSFER_REQUEST));
        match timeout(RESPONSE_TIMEOUT, &mut waiting.answer).await {
            Ok(Ok(Ok(()))) => {}
            Ok(Ok(Err(reason))) => return Err(Failure::Rejected(reason)),
            answer => {
                if answer.is_err() {
                    self.close_link(&upload.user, link.id);
                }
                return Err(SlskError::Timeout("waiting for the transfer response").into());
            }
        }
        let (mut stream, _) = self.open_connection(&upload.user, "F").await?;
        timeout(WRITE_IDLE, stream.write_all(&token.to_le_bytes()))
            .await
            .map_err(|_| SlskError::Timeout("sending file token"))??;
        Ok(stream)
    }

    async fn send_file(
        &self,
        upload: &Upload,
        file: &mut tokio::fs::File,
        stream: &mut BoxedIo,
        range: std::ops::Range<u64>,
    ) -> Result<(), Failure> {
        let throttle = self.cfg.upload_throttle.as_ref();
        let mut position = range.start;
        upload.sent.store(position, Ordering::Relaxed);
        let started = Instant::now();
        let (mut window_start, mut window_bytes) = (started, 0u64);
        let mut buf = vec![0u8; CHUNK];
        while position < range.end {
            let want = transfer_chunk(throttle).min((range.end - position) as usize);
            let count = file.read(&mut buf[..want]).await?;
            if count == 0 {
                return Err(short_read());
            }
            if let Some(throttle) = throttle {
                throttle.acquire(count).await;
            }
            timeout(WRITE_IDLE, stream.write_all(&buf[..count]))
                .await
                .map_err(|_| SlskError::Timeout("sending file data"))??;
            position += count as u64;
            upload.sent.store(position, Ordering::Relaxed);
            window_bytes += count as u64;
            let window = window_start.elapsed().as_millis();
            if window >= SPEED_WINDOW {
                let speed = window_bytes.saturating_mul(1000) / window as u64;
                upload.speed.store(speed, Ordering::Relaxed);
                (window_start, window_bytes) = (Instant::now(), 0);
            } else if upload.speed.load(Ordering::Relaxed) == 0 {
                let total = started.elapsed().as_millis().max(1) as u64;
                let speed = (position - range.start).saturating_mul(1000) / total;
                upload.speed.store(speed, Ordering::Relaxed);
            }
        }
        timeout(WRITE_IDLE, stream.flush())
            .await
            .map_err(|_| SlskError::Timeout("flushing file data"))??;
        Ok(())
    }
}

impl Session {
    pub fn uploads(&self) -> Vec<UploadInfo> {
        let uploads = lock(&self.inner().uploads);
        let active = uploads
            .active
            .iter()
            .map(|upload| upload.info(UploadState::Active));
        let queued = uploads
            .queue
            .iter()
            .zip(1..)
            .map(|(upload, place)| upload.info(UploadState::Queued(place)));
        active.chain(queued).collect()
    }

    pub fn upload_speed(&self) -> u64 {
        lock(&self.inner().uploads)
            .active
            .iter()
            .map(|upload| upload.speed.load(Ordering::Relaxed))
            .sum()
    }

    pub fn cancel_upload(&self, user: &str, path: &str) -> bool {
        self.inner()
            .retire_uploads("Cancelled", |owner, it, _| owner == user && it == path)
    }
}
