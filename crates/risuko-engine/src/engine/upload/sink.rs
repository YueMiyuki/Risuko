use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use risuko_http::{RequestBuilder, Response};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::config::SinkConfig;
use super::ftp::FtpSink;
use super::s3::S3Sink;
use super::sftp::SftpSink;
use super::webdav::WebdavSink;
use crate::engine::util::{atomic_saturating_sub, ERROR_SNIPPET_BYTES};

pub(super) const UPLOAD_STALL_TIMEOUT: Duration = Duration::from_secs(180);
pub(super) const UPLOAD_CLEANUP_TIMEOUT: Duration = Duration::from_secs(20);

pub(super) enum Sink {
    Webdav(WebdavSink),
    S3(S3Sink),
    Sftp(SftpSink),
    Ftp(FtpSink),
}

impl Sink {
    pub(super) fn new(config: &SinkConfig) -> Result<Self, String> {
        Ok(match config {
            SinkConfig::Webdav(c) => Self::Webdav(WebdavSink::new(c.clone())?),
            SinkConfig::S3(c) => Self::S3(S3Sink::new(c.clone())?),
            SinkConfig::Sftp(c) => Self::Sftp(SftpSink::new(c.clone())?),
            SinkConfig::Ftp(c) => Self::Ftp(FtpSink::new(c.clone())?),
        })
    }

    // `remote` has passed `validate_remote_relative`
    pub(super) async fn upload(
        &self,
        source: &Source,
        remote: &str,
        control: &Control,
    ) -> Result<(), UploadError> {
        match self {
            Self::Webdav(sink) => sink.upload(source, remote, control).await,
            Self::S3(sink) => sink.upload(source, remote, control).await,
            Self::Sftp(sink) => sink.upload(source, remote, control).await,
            Self::Ftp(sink) => sink.upload(source, remote, control).await,
        }
    }

    pub(super) async fn test(&self) -> Result<(), String> {
        match self {
            Self::Webdav(sink) => sink.test().await,
            Self::S3(sink) => sink.test().await,
            Self::Sftp(sink) => sink.test().await,
            Self::Ftp(sink) => sink.test().await,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct UploadError {
    pub message: String,
    pub retryable: bool,
}

impl UploadError {
    pub(super) fn fatal(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: false,
        }
    }

    pub(super) fn transient(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: true,
        }
    }

    pub(super) fn http(status: u16, message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            retryable: status == 408 || status == 429 || status >= 500,
        }
    }

    pub(super) fn cancelled() -> Self {
        Self::fatal("cancelled")
    }

    pub(super) fn stalled() -> Self {
        Self::transient(format!(
            "upload stalled: no data moved for {}s",
            UPLOAD_STALL_TIMEOUT.as_secs()
        ))
    }
}

impl std::fmt::Display for UploadError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

// The local file as it was when an attempt began
pub(super) struct Source {
    pub path: PathBuf,
    pub len: u64,
    modified: Option<SystemTime>,
}

impl Source {
    pub(super) async fn open(path: &Path) -> Result<Self, UploadError> {
        let unreadable =
            |e: std::io::Error| UploadError::fatal(format!("open {}: {e}", path.display()));
        let file = tokio::fs::File::open(path).await.map_err(unreadable)?;
        let meta = file.metadata().await.map_err(unreadable)?;
        Ok(Self {
            path: path.to_path_buf(),
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }

    // What was sent is not the file any more, so it must not be deleted or counted as sent,
    // but a file that was moved away meanwhile has nothing newer to send
    pub(super) async fn check_unchanged(&self) -> Result<(), UploadError> {
        let path = self.path.display();
        match tokio::fs::metadata(&self.path).await {
            Ok(now) if (now.len(), now.modified().ok()) == (self.len, self.modified) => Ok(()),
            Ok(_) => Err(UploadError::transient(format!(
                "{path} changed while it was being uploaded"
            ))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(UploadError::fatal(format!("open {path}: {e}"))),
        }
    }
}

#[derive(Default)]
pub(super) struct Control {
    pub cancel: CancellationToken,
    pub sent: Arc<AtomicU64>,
}

impl Control {
    pub(super) async fn unless_cancelled<T>(
        &self,
        step: impl Future<Output = Result<T, UploadError>>,
    ) -> Result<T, UploadError> {
        tokio::select! {
            biased;
            () = self.cancel.cancelled() => Err(UploadError::cancelled()),
            result = step => result,
        }
    }
}

// Sends a range of the file as the request body. Bytes of a refused or broken
// request are taken off the progress again, as the range will be sent once more
pub(super) async fn send_file(
    request: RequestBuilder,
    source: &Source,
    offset: u64,
    len: u64,
    control: &Control,
) -> Result<Response, UploadError> {
    let moved = Arc::new(std::sync::Mutex::new(Instant::now()));
    let counted = Arc::new(AtomicU64::new(0));
    let (last_move, mine, total) = (moved.clone(), counted.clone(), control.sent.clone());
    let body = risuko_http::file_stream_body_range_with_progress(
        source.path.clone(),
        offset,
        len,
        move |sent| {
            *last_move.lock().unwrap_or_else(|e| e.into_inner()) = Instant::now();
            let delta = sent.saturating_sub(mine.swap(sent, Ordering::Relaxed));
            total.fetch_add(delta, Ordering::Relaxed);
        },
        Some(control.cancel.clone()),
    );
    let request = request
        .stream_body(body)
        .header("content-length", len.to_string());
    let idle = || moved.lock().unwrap_or_else(|e| e.into_inner()).elapsed();
    let result = unless_stalled(request.send(), idle).await;
    if !matches!(&result, Ok(Ok(response)) if response.status().is_success()) {
        atomic_saturating_sub(&control.sent, counted.load(Ordering::Relaxed));
    }
    result?.map_err(|e| UploadError::transient(format!("PUT failed: {e}")))
}

pub(super) async fn refused(what: &str, response: Response) -> UploadError {
    let status = response.status();
    let location = response
        .headers()
        .get("location")
        .and_then(|v| v.to_str().ok())
        .map(|l| format!(" (Location: {l})"))
        .unwrap_or_default();
    let body = response.snippet(ERROR_SNIPPET_BYTES).await;
    UploadError::http(
        status.as_u16(),
        format!("{what} returned {status}{location}: {body}"),
    )
}

async fn unless_stalled<T>(
    step: impl Future<Output = T>,
    idle: impl Fn() -> Duration,
) -> Result<T, UploadError> {
    tokio::pin!(step);
    loop {
        let left = UPLOAD_STALL_TIMEOUT.saturating_sub(idle());
        if left.is_zero() {
            return Err(UploadError::stalled());
        }
        tokio::select! {
            result = &mut step => return Ok(result),
            () = tokio::time::sleep(left) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_file_that_was_moved_away_is_sent_and_one_that_grew_is_not() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f");
        std::fs::write(&path, "data").unwrap();
        let source = Source::open(&path).await.unwrap();
        std::fs::write(&path, "data and more").unwrap();
        assert!(source.check_unchanged().await.unwrap_err().retryable);
        std::fs::remove_file(&path).unwrap();
        source.check_unchanged().await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_transfer_that_stops_moving_is_given_up() {
        let started = Instant::now();
        let stuck = unless_stalled(std::future::pending::<()>(), || started.elapsed()).await;
        assert!(stuck.unwrap_err().retryable);

        let slow = tokio::time::sleep(UPLOAD_STALL_TIMEOUT * 3);
        unless_stalled(slow, || Duration::ZERO).await.unwrap();
    }
}
