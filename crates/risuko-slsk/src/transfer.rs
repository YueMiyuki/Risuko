use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use risuko_http::BoxedIo;
use risuko_util::limiter::Throttle;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;

use crate::error::SlskError;
use crate::peers::PeerLink;
use crate::session::{
    lock, DlEvent, DlSlot, Inner, Session, CODE_PLACE_REQUEST, CODE_QUEUE_UPLOAD,
    CODE_TRANSFER_RESPONSE,
};
use crate::types::SlskTarget;
use crate::wire::{Reader, Writer};

const FILE_TOKEN_TIMEOUT: Duration = Duration::from_secs(15);
const GRANT_TO_STREAM: Duration = Duration::from_secs(90);
const READ_IDLE: Duration = Duration::from_secs(60);
const POLL_QUEUE: Duration = Duration::from_secs(60);
const MAX_FAILURES: u32 = 6;
const MAX_DENIED_RETRIES: u32 = 30;
const DENIED_RETRY_DELAY: Duration = Duration::from_secs(120);

fn denial_is_temporary(reason: &str) -> bool {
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
const CHUNK: usize = 64 * 1024;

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

struct SlotGuard {
    inner: Arc<Inner>,
    key: (String, String),
}

impl Drop for SlotGuard {
    fn drop(&mut self) {
        let mut state = lock(&self.inner.state);
        state.downloads.remove(&self.key);
        state.dl_tokens.retain(|_, key| *key != self.key);
    }
}

impl Inner {
    pub(crate) fn on_transfer_request(
        self: &Arc<Self>,
        user: &str,
        link: &PeerLink,
        payload: &[u8],
    ) -> Result<(), SlskError> {
        let mut reader = Reader::new(payload);
        let direction = reader.u32()?;
        let token = reader.u32()?;
        let path = reader.str()?;
        if direction == 0 {
            let reply = Writer::new()
                .u32(token)
                .bool(false)
                .str("Queued")
                .frame32(CODE_TRANSFER_RESPONSE);
            link.send(reply);
            self.enqueue_upload(user, link, &path);
            return Ok(());
        }
        let size = reader.u64()?;
        let accepted = {
            let mut state = lock(&self.state);
            let key = state
                .downloads
                .keys()
                .find(|(owner, p)| owner == user && (p == &path || p.eq_ignore_ascii_case(&path)))
                .cloned();
            match key {
                Some(key) => {
                    state.dl_tokens.insert(token, key);
                    true
                }
                None => false,
            }
        };
        let reply = if accepted {
            Writer::new()
                .u32(token)
                .bool(true)
                .frame32(CODE_TRANSFER_RESPONSE)
        } else {
            Writer::new()
                .u32(token)
                .bool(false)
                .str("Cancelled")
                .frame32(CODE_TRANSFER_RESPONSE)
        };
        link.send(reply);
        if accepted {
            self.dl_event(user, &path, DlEvent::Granted { token, size });
        }
        Ok(())
    }

    pub(crate) fn on_queue_upload(
        self: &Arc<Self>,
        user: &str,
        link: &PeerLink,
        payload: &[u8],
    ) -> Result<(), SlskError> {
        let path = Reader::new(payload).str()?;
        self.enqueue_upload(user, link, &path);
        Ok(())
    }

    pub(crate) fn on_place_request(
        &self,
        user: &str,
        link: &PeerLink,
        payload: &[u8],
    ) -> Result<(), SlskError> {
        let path = Reader::new(payload).str()?;
        let place = lock(&self.state)
            .queue
            .iter()
            .position(|item| item.user == user && item.vpath == path);
        if let Some(index) = place {
            link.send(
                Writer::new()
                    .str(&path)
                    .u32(index as u32 + 1)
                    .frame32(crate::session::CODE_PLACE_RESPONSE),
            );
        }
        Ok(())
    }

    pub(crate) async fn on_file_stream(self: Arc<Self>, user: String, mut stream: BoxedIo) {
        let mut token = [0u8; 4];
        let read = timeout(FILE_TOKEN_TIMEOUT, stream.read_exact(&mut token)).await;
        if !matches!(read, Ok(Ok(_))) {
            return;
        }
        let token = u32::from_le_bytes(token);
        let key = lock(&self.state).dl_tokens.get(&token).cloned();
        match key {
            Some((owner, path)) if owner == user => {
                self.dl_event(&user, &path, DlEvent::File(stream))
            }
            _ => {}
        }
    }
}

impl Session {
    pub async fn download(&self, job: DownloadJob) -> Result<PathBuf, SlskError> {
        let inner = &self.inner;
        let key = (job.target.username.clone(), job.target.path.clone());
        let (tx, mut rx) = mpsc::unbounded_channel();
        {
            let mut state = lock(&inner.state);
            if state.downloads.contains_key(&key) {
                return Err(SlskError::Invalid(
                    "this file is already being downloaded".into(),
                ));
            }
            state.downloads.insert(key.clone(), DlSlot { tx });
        }
        let _slot = SlotGuard {
            inner: inner.clone(),
            key,
        };
        let user = job.target.username.as_str();
        let path = job.target.path.as_str();
        let mut failures = 0u32;
        let mut denied_retries = 0u32;
        let mut granted: Option<(u32, u64)> = None;
        let mut linked = false;
        let mut requeue = false;
        let mut poll = tokio::time::interval(POLL_QUEUE);
        poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            if !self.is_alive() {
                return Err(SlskError::Disconnected);
            }
            if !linked {
                job.set_phase(DownloadPhase::Connecting);
                let link = tokio::select! {
                    link = inner.peer_link(user) => link,
                    () = job.cancel.cancelled() => return Err(SlskError::Cancelled),
                };
                match link {
                    Ok(link) => {
                        link.send(Writer::new().str(path).frame32(CODE_QUEUE_UPLOAD));
                        linked = true;
                        job.set_phase(DownloadPhase::Queued(None));
                    }
                    Err(error) => {
                        failures += 1;
                        if failures >= MAX_FAILURES {
                            return Err(error);
                        }
                        job.set_phase(if matches!(error, SlskError::UserOffline(_)) {
                            DownloadPhase::Offline
                        } else {
                            DownloadPhase::Unreachable
                        });
                        tokio::select! {
                            () = sleep(Duration::from_secs(10 * u64::from(failures))) => {}
                            () = job.cancel.cancelled() => return Err(SlskError::Cancelled),
                        }
                        continue;
                    }
                }
            }
            let wait = if granted.is_some() {
                GRANT_TO_STREAM
            } else {
                Duration::from_secs(24 * 3600)
            };
            let event = tokio::select! {
                () = job.cancel.cancelled() => return Err(SlskError::Cancelled),
                () = inner.closed.cancelled() => return Err(SlskError::Disconnected),
                _ = poll.tick() => {
                    if std::mem::take(&mut requeue) {
                        linked = false;
                    } else {
                        inner.send_to(user, Writer::new().str(path).frame32(CODE_PLACE_REQUEST));
                    }
                    continue;
                }
                event = timeout(wait, rx.recv()) => event,
            };
            let Ok(Some(event)) = event else {
                failures += 1;
                if failures >= MAX_FAILURES {
                    return Err(SlskError::Timeout(
                        "waiting for the peer to start the upload",
                    ));
                }
                granted = None;
                linked = false;
                continue;
            };
            match event {
                DlEvent::Place(place) => job.set_phase(DownloadPhase::Queued(Some(place))),
                DlEvent::Granted { token, size } => granted = Some((token, size)),
                DlEvent::Denied(reason) => {
                    denied_retries += 1;
                    if !denial_is_temporary(&reason) || denied_retries > MAX_DENIED_RETRIES {
                        return Err(SlskError::Denied(reason));
                    }
                    job.set_phase(DownloadPhase::Retrying);
                    granted = None;
                    linked = false;
                    tokio::select! {
                        () = sleep(DENIED_RETRY_DELAY) => {}
                        () = job.cancel.cancelled() => return Err(SlskError::Cancelled),
                    }
                }
                // Uploaders close idle connections while a file waits, so that alone is no failure
                DlEvent::LinkLost if granted.is_none() => requeue = true,
                DlEvent::Failed | DlEvent::LinkLost => {
                    job.set_phase(DownloadPhase::Retrying);
                    failures += 1;
                    if failures >= MAX_FAILURES {
                        return Err(SlskError::Denied(
                            "the peer keeps failing the upload".into(),
                        ));
                    }
                    granted = None;
                    linked = false;
                    sleep(Duration::from_secs(3)).await;
                }
                DlEvent::File(stream) => {
                    let Some((_, size)) = granted.take() else {
                        continue;
                    };
                    job.set_phase(DownloadPhase::Transferring);
                    match receive_file(&job, stream, size).await {
                        Ok(()) => return finish(&job).await,
                        Err(SlskError::Cancelled) => return Err(SlskError::Cancelled),
                        Err(error @ SlskError::Io(_)) if failures + 1 >= MAX_FAILURES => {
                            return Err(error)
                        }
                        Err(_) => {
                            failures += 1;
                            linked = false;
                            sleep(Duration::from_secs(3)).await;
                        }
                    }
                }
            }
        }
    }
}

async fn finish(job: &DownloadJob) -> Result<PathBuf, SlskError> {
    if let Some(parent) = job.final_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    tokio::fs::rename(&job.part_path, &job.final_path).await?;
    Ok(job.final_path.clone())
}

async fn receive_file(job: &DownloadJob, mut stream: BoxedIo, size: u64) -> Result<(), SlskError> {
    if let Some(parent) = job.part_path.parent() {
        tokio::fs::create_dir_all(parent).await?;
    }
    let existing = tokio::fs::metadata(&job.part_path)
        .await
        .map(|meta| meta.len())
        .unwrap_or(0);
    let offset = if existing > size { 0 } else { existing };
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
    stream.write_all(&offset.to_le_bytes()).await?;
    let mut received = offset;
    let mut buf = vec![0u8; CHUNK];
    while received < size {
        let want = CHUNK.min((size - received) as usize);
        let read = tokio::select! {
            () = job.cancel.cancelled() => {
                let _ = file.flush().await;
                return Err(SlskError::Cancelled);
            }
            read = timeout(READ_IDLE, stream.read(&mut buf[..want])) => read,
        };
        let count = read.map_err(|_| SlskError::Timeout("receiving file data"))??;
        if count == 0 {
            file.flush().await?;
            return Err(SlskError::Io(std::io::ErrorKind::UnexpectedEof.into()));
        }
        if let Some(throttle) = &job.throttle {
            throttle.acquire(count).await;
        }
        file.write_all(&buf[..count]).await?;
        received += count as u64;
        job.completed.store(received, Ordering::Relaxed);
    }
    file.flush().await?;
    Ok(())
}
