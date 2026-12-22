use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use risuko_http::BoxedIo;
use risuko_util::limiter::Throttle;
use tokio::io::{AsyncReadExt, AsyncSeekExt, AsyncWriteExt};
use tokio::sync::mpsc;
use tokio::time::{sleep, sleep_until, timeout, Instant, Interval};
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
const MAX_NUMBERED_NAMES: u32 = 10_000;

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
        let mut start_by = Instant::now();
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
            let deadline = granted.is_some().then_some(start_by);
            let event = tokio::select! {
                () = job.cancel.cancelled() => return Err(SlskError::Cancelled),
                () = inner.closed.cancelled() => return Err(SlskError::Disconnected),
                step = next_step(&mut poll, &mut rx, deadline) => match step {
                    Step::Poll => {
                        if std::mem::take(&mut requeue) {
                            linked = false;
                        } else {
                            inner.send_to(
                                user,
                                Writer::new().str(path).frame32(CODE_PLACE_REQUEST),
                            );
                        }
                        continue;
                    }
                    Step::Event(event) => event,
                    Step::Expired => None,
                },
            };
            let Some(event) = event else {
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
                DlEvent::Granted { token, size } => {
                    granted = Some((token, size));
                    start_by = Instant::now() + GRANT_TO_STREAM;
                }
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

enum Step {
    Poll,
    Event(Option<DlEvent>),
    Expired,
}

// The deadline is absolute: queue polls must not push the start of a granted upload further away
async fn next_step(
    poll: &mut Interval,
    events: &mut mpsc::UnboundedReceiver<DlEvent>,
    deadline: Option<Instant>,
) -> Step {
    tokio::select! {
        biased;
        () = sleep_until(deadline.unwrap_or_else(Instant::now)), if deadline.is_some() => Step::Expired,
        event = events.recv() => Step::Event(event),
        _ = poll.tick() => Step::Poll,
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

async fn finish(job: &DownloadJob) -> Result<PathBuf, SlskError> {
    if job.cancel.is_cancelled() {
        return Err(SlskError::Cancelled);
    }
    let (part, wanted) = (job.part_path.clone(), job.final_path.clone());
    let keep_existing = job.keep_existing;
    tokio::task::spawn_blocking(move || commit(&part, &wanted, keep_existing))
        .await
        .map_err(std::io::Error::other)?
        .map_err(SlskError::Io)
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
            tokio::select! {
                () = job.cancel.cancelled() => {
                    let _ = file.flush().await;
                    return Err(SlskError::Cancelled);
                }
                () = throttle.acquire(count) => {}
            }
        }
        file.write_all(&buf[..count]).await?;
        received += count as u64;
        job.completed.store(received, Ordering::Relaxed);
    }
    file.flush().await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn queue_polls_do_not_postpone_the_start_deadline() {
        let (_tx, mut events) = mpsc::unbounded_channel();
        let mut poll = tokio::time::interval(POLL_QUEUE);
        let started = Instant::now();
        let deadline = Some(started + GRANT_TO_STREAM);
        let mut polls = 0;
        while !matches!(
            next_step(&mut poll, &mut events, deadline).await,
            Step::Expired
        ) {
            polls += 1;
            assert!(polls < 5, "the deadline never fired");
        }
        assert_eq!(started.elapsed(), GRANT_TO_STREAM);
    }

    #[tokio::test]
    async fn cancelling_interrupts_a_throttled_download_and_keeps_the_partial_file() {
        let dir = tempfile::tempdir().unwrap();
        let limiter = Arc::new(risuko_util::limiter::RateLimiter::new(1));
        let job = DownloadJob {
            target: SlskTarget {
                username: "bob".into(),
                path: "song.mp3".into(),
                size: None,
            },
            part_path: dir.path().join("song.part"),
            final_path: dir.path().join("song.mp3"),
            keep_existing: true,
            total: Arc::default(),
            completed: Arc::default(),
            phase: Arc::default(),
            throttle: Some(Arc::new(Throttle::new(
                limiter,
                Arc::new(risuko_util::limiter::RateLimiter::unlimited()),
            ))),
            cancel: CancellationToken::new(),
        };
        let (near, mut far) = tokio::io::duplex(4 * CHUNK);
        far.write_all(&vec![7; 2 * CHUNK]).await.unwrap();
        let cancel = job.cancel.clone();
        tokio::spawn(async move {
            sleep(Duration::from_millis(100)).await;
            cancel.cancel();
        });
        let received = timeout(
            Duration::from_secs(5),
            receive_file(&job, BoxedIo::new(near), 2 * CHUNK as u64),
        )
        .await
        .expect("cancel was not observed");
        assert!(
            matches!(received, Err(SlskError::Cancelled)),
            "{received:?}"
        );
        assert!(matches!(finish(&job).await, Err(SlskError::Cancelled)));
        assert!(job.part_path.exists() && !job.final_path.exists());
    }

    #[test]
    fn finished_downloads_never_replace_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let wanted = dir.path().join("song.mp3");
        std::fs::write(&wanted, b"mine").unwrap();
        let mut saved = Vec::new();
        for body in ["one", "two"] {
            let part = dir.path().join(format!("{body}.part"));
            std::fs::write(&part, body).unwrap();
            saved.push(commit(&part, &wanted, true).unwrap());
        }
        assert_eq!(std::fs::read(&wanted).unwrap(), b"mine");
        assert_eq!(
            saved,
            [
                dir.path().join("song (1).mp3"),
                dir.path().join("song (2).mp3")
            ]
        );
        assert_eq!(std::fs::read(&saved[1]).unwrap(), b"two");
    }
}
