use super::*;

#[derive(Clone)]
pub(super) struct StallWatchdog {
    pub(super) lowest_speed: u64,
    pub(super) timeout: std::time::Duration,
    pub(super) flag: Arc<AtomicBool>,
}

impl StallWatchdog {
    fn disabled() -> Self {
        Self {
            lowest_speed: 0,
            timeout: std::time::Duration::ZERO,
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    pub(super) fn from_options(options: &Map<String, Value>) -> Self {
        let lowest_speed = options
            .get("lowest-speed-limit")
            .map(parse_speed_limit)
            .unwrap_or(0);
        let timeout = parse_duration_secs_option(
            options.get("lowest-speed-limit-timeout"),
            DEFAULT_LOWEST_SPEED_TIMEOUT_SECS,
        );
        Self {
            lowest_speed,
            timeout,
            flag: Arc::new(AtomicBool::new(false)),
        }
    }
}

async fn read_body_prefix(
    resp: risuko_http::Response,
    cap: usize,
    idle: Option<std::time::Duration>,
    cancel_token: &CancellationToken,
) -> Vec<u8> {
    let mut buf = Vec::new();
    let mut stream = resp.bytes_stream();
    while buf.len() < cap {
        match with_idle_timeout(idle, cancel_token, stream.next()).await {
            Ok(Some(Ok(bytes))) => {
                let take = (cap - buf.len()).min(bytes.len());
                buf.extend_from_slice(&bytes[..take]);
            }
            _ => break,
        }
    }
    buf
}

pub(super) async fn drain_response_body(resp: risuko_http::Response) {
    const MAX_DRAIN_BYTES: usize = 64 * 1024;
    const DRAIN_IDLE: std::time::Duration = std::time::Duration::from_secs(10);
    read_body_prefix(
        resp,
        MAX_DRAIN_BYTES,
        Some(DRAIN_IDLE),
        &CancellationToken::new(),
    )
    .await;
}

pub(super) async fn cancellable_sleep(
    cancel_token: &CancellationToken,
    dur: std::time::Duration,
) -> bool {
    tokio::select! {
        _ = cancel_token.cancelled() => false,
        _ = tokio::time::sleep(dur) => true,
    }
}

pub(super) fn reconnect_delay(attempt: u32) -> std::time::Duration {
    std::time::Duration::from_secs((1u64 << attempt.min(5)).min(30))
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum PieceDownloadError {
    Cancelled,
    Changed(String),
    Source(String),
    Storage(String),
}

#[allow(clippy::too_many_arguments)]
pub(super) async fn download_piece_stream(
    client: &Client,
    uri: &str,
    headers: &HeaderMap,
    range: ChunkRange,
    file: &Arc<std::fs::File>,
    completed: &Arc<AtomicU64>,
    cancel_token: &CancellationToken,
    throttle: &Throttle,
    expected_etag: Option<&str>,
    expected_last_modified: Option<&str>,
    worker_completed: Option<&Arc<AtomicU64>>,
    piece_completed: &Arc<AtomicU32>,
    expected_total: Option<u64>,
    idle_timeout: Option<std::time::Duration>,
    final_url: &mut Option<String>,
) -> Result<(), PieceDownloadError> {
    // Identity is forced after user headers so a coded body never lands at decoded offsets
    let req = client
        .get(uri)
        .headers(headers.clone())
        .header(ACCEPT_ENCODING, "identity")
        .header(RANGE, range.to_range_header_value());
    let req = with_validators(req, expected_etag, expected_last_modified);
    let strong_expected_etag = strong_etag(expected_etag);

    let resp = with_idle_timeout(idle_timeout, cancel_token, req.send())
        .await
        .map_err(|e| match e {
            IdleError::Cancelled => PieceDownloadError::Cancelled,
            IdleError::TimedOut => {
                PieceDownloadError::Source("HTTP request failed: read timeout".to_string())
            }
        })?
        .map_err(|e| PieceDownloadError::Source(format!("HTTP request failed: {e}")))?;

    let status = resp.status().as_u16();

    if looks_like_cloudflare_block(resp.headers(), status) {
        log_cloudflare_diagnostic(client, headers, resp.headers(), uri);
        let err = cloudflare_error(uri, status);
        drain_response_body(resp).await;
        return Err(PieceDownloadError::Source(err));
    }

    if (status == 200 || status == 206) && etag_differs(&resp, expected_etag) {
        drop(resp);
        return Err(PieceDownloadError::Changed(
            "Server file changed (ETag mismatch), aborting download".to_string(),
        ));
    }

    if status == 412 && (strong_expected_etag.is_some() || expected_last_modified.is_some()) {
        drop(resp);
        return Err(PieceDownloadError::Changed(
            "Server file changed (precondition failed), aborting download".to_string(),
        ));
    }

    if status >= 400 {
        let safe_headers = loggable_headers(resp.headers());

        let body_len = resp.content_length().unwrap_or(0);
        const MAX_SNIPPET_BYTES: usize = 256;
        let snippet = if body_len > 0 {
            let buf = read_body_prefix(resp, MAX_SNIPPET_BYTES, idle_timeout, cancel_token).await;
            String::from_utf8_lossy(&buf).to_string()
        } else {
            "<empty body>".to_string()
        };

        tracing::debug!(
            "Piece request got HTTP {status} for range {}; safe_headers=[{safe_headers}]; \
             body_len={body_len}; body_snippet={snippet:?}",
            range.to_range_header_value()
        );
        tracing::warn!(
            "Piece request got HTTP {status} for range {}",
            range.to_range_header_value()
        );
        return Err(PieceDownloadError::Source(format!("HTTP error: {status}")));
    }

    if status != 206 {
        return Err(PieceDownloadError::Source(format!(
            "Expected 206 Partial Content with matching Content-Range, got {status}"
        )));
    }
    let Some(cr) = resp
        .headers()
        .get(CONTENT_RANGE)
        .and_then(|v| v.to_str().ok())
    else {
        return Err(PieceDownloadError::Source(
            "Expected 206 Partial Content with matching Content-Range, \
             but Content-Range header is missing"
                .to_string(),
        ));
    };
    let Some(parsed) = parse_content_range(cr) else {
        return Err(PieceDownloadError::Source(format!(
            "Malformed Content-Range header: {cr:?}"
        )));
    };
    if parsed.start != range.start {
        return Err(PieceDownloadError::Source(format!(
            "Expected 206 Partial Content with matching Content-Range: \
             requested start {} but got {}",
            range.start, parsed.start
        )));
    }
    if let (Some(want_total), Some(got_total)) = (expected_total, parsed.total) {
        if got_total != want_total {
            return Err(PieceDownloadError::Source(format!(
                "mirror size mismatch: expected total {want_total} but got \
                 {got_total} (serving a different file)"
            )));
        }
    }

    let content_encoding = resp
        .headers()
        .get(CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .map(str::trim)
        .unwrap_or("");
    if !content_encoding.is_empty() && !content_encoding.eq_ignore_ascii_case("identity") {
        return Err(PieceDownloadError::Source(format!(
            "Server answered the range request with Content-Encoding: {content_encoding}"
        )));
    }
    *final_url = Some(resp.url().to_string());

    let mut stream = resp.bytes_stream();
    // Cap writes at the range length so an over-sending server cannot pwrite into the next piece
    let max_bytes = range.end - range.start + 1;
    let writer = ChunkWriter::spawn(
        Arc::clone(file),
        range.start,
        Some(max_bytes),
        Arc::clone(completed),
        worker_completed.cloned(),
        Some(Arc::clone(piece_completed)),
    );

    let mut received: u64 = 0;
    let mut last_activity = tokio::time::Instant::now();
    let sleep = tokio::time::sleep_until(
        last_activity + idle_timeout.unwrap_or(std::time::Duration::from_secs(3600)),
    );
    tokio::pin!(sleep);
    let cancelled = cancel_token.cancelled();
    tokio::pin!(cancelled);
    loop {
        let next = loop {
            if let Some(limit) = idle_timeout {
                tokio::select! {
                    biased;
                    _ = &mut cancelled => {
                        let _ = writer.finish().await;
                        return Err(PieceDownloadError::Cancelled);
                    }
                    item = stream.next() => break item,
                    _ = &mut sleep => {
                        let now = tokio::time::Instant::now();
                        if now.saturating_duration_since(last_activity) >= limit {
                            finish_piece_writer(writer).await?;
                            return Err(PieceDownloadError::Source(
                                "Stream error: read timeout".to_string(),
                            ));
                        }
                        sleep.as_mut().reset(last_activity + limit);
                    }
                }
            } else {
                tokio::select! {
                    biased;
                    _ = &mut cancelled => {
                        let _ = writer.finish().await;
                        return Err(PieceDownloadError::Cancelled);
                    }
                    item = stream.next() => break item,
                }
            }
        };
        match next {
            Some(Ok(mut bytes)) => {
                let room = max_bytes - received;
                if bytes.len() as u64 > room {
                    bytes.truncate(room as usize);
                }
                received += bytes.len() as u64;
                while !bytes.is_empty() {
                    let part = bytes.split_to(bytes.len().min(throttle.quantum()));
                    tokio::select! {
                        biased;
                        _ = &mut cancelled => {
                            let _ = writer.finish().await;
                            return Err(PieceDownloadError::Cancelled);
                        }
                        _ = throttle.acquire(part.len()) => {}
                    }
                    if !writer.send(part).await {
                        return match finish_piece_writer(writer).await {
                            Ok(_) => Err(PieceDownloadError::Storage(
                                "Writer task closed unexpectedly".to_string(),
                            )),
                            Err(error) => Err(error),
                        };
                    }
                }
                if received >= max_bytes {
                    finish_piece_writer(writer).await?;
                    return Ok(());
                }
                if idle_timeout.is_some() {
                    last_activity = tokio::time::Instant::now();
                }
            }
            Some(Err(e)) => {
                finish_piece_writer(writer).await?;
                return Err(PieceDownloadError::Source(format!("Stream error: {e}")));
            }
            None => {
                finish_piece_writer(writer).await?;
                return Ok(());
            }
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum IdleError {
    Cancelled,
    TimedOut,
}

pub(super) async fn with_idle_timeout<T>(
    limit: Option<std::time::Duration>,
    cancel_token: &CancellationToken,
    fut: impl std::future::Future<Output = T>,
) -> Result<T, IdleError> {
    tokio::select! {
        _ = cancel_token.cancelled() => Err(IdleError::Cancelled),
        out = async {
            match limit {
                Some(d) => tokio::time::timeout(d, fut).await.map_err(|_| IdleError::TimedOut),
                None => Ok(fut.await),
            }
        } => out,
    }
}

fn pwrite_all(file: &std::fs::File, offset: u64, buf: &[u8]) -> std::io::Result<()> {
    risuko_util::pwrite_all(file, offset, buf)
}

pub(super) async fn sync_file(file: &Arc<std::fs::File>) -> Result<(), String> {
    let file = Arc::clone(file);
    tokio::task::spawn_blocking(move || risuko_util::sync_all(&file))
        .await
        .map_err(|e| format!("sync task join error: {e}"))?
        .map_err(|e| format!("Sync failed: {e}"))
}

const CHUNK_WRITE_BUF_BYTES: usize = 256 * 1024;
const CHUNK_FLUSH_INTERVAL: std::time::Duration = std::time::Duration::from_millis(25);
const CHUNK_CHANNEL_CAPACITY: usize = 32;
const CHUNK_QUEUE_BYTES: usize = 4 * 1024 * 1024;

// Small chunks cost a whole slot so the queue never holds more than CHUNK_CHANNEL_CAPACITY
fn chunk_permits(len: usize) -> usize {
    len.clamp(
        CHUNK_QUEUE_BYTES / CHUNK_CHANNEL_CAPACITY,
        CHUNK_QUEUE_BYTES,
    )
}

struct ChunkQueue {
    items: std::collections::VecDeque<Bytes>,
    sender_closed: bool,
    receiver_closed: bool,
}

struct ChunkChannel {
    queue: risuko_util::sync::Mutex<ChunkQueue>,
    not_empty: risuko_util::sync::Condvar,
    permits: tokio::sync::Semaphore,
}

struct ChunkSender {
    channel: Arc<ChunkChannel>,
}

impl Drop for ChunkSender {
    fn drop(&mut self) {
        let mut q = self.channel.queue.lock();
        q.sender_closed = true;
        drop(q);
        self.channel.not_empty.notify_one();
    }
}

struct ChunkReceiverGuard(Arc<ChunkChannel>);

impl Drop for ChunkReceiverGuard {
    fn drop(&mut self) {
        self.0.queue.lock().receiver_closed = true;
        self.0.permits.close();
    }
}

struct ChunkWriter {
    tx: ChunkSender,
    join: tokio::task::JoinHandle<Result<u64, String>>,
}

impl ChunkWriter {
    fn spawn(
        file: Arc<std::fs::File>,
        start_offset: u64,
        max_bytes: Option<u64>,
        completed: Arc<AtomicU64>,
        worker_completed: Option<Arc<AtomicU64>>,
        piece_completed: Option<Arc<AtomicU32>>,
    ) -> Self {
        let channel = Arc::new(ChunkChannel {
            queue: risuko_util::sync::Mutex::new(ChunkQueue {
                items: std::collections::VecDeque::with_capacity(CHUNK_CHANNEL_CAPACITY),
                sender_closed: false,
                receiver_closed: false,
            }),
            not_empty: risuko_util::sync::Condvar::new(),
            permits: tokio::sync::Semaphore::new(CHUNK_QUEUE_BYTES),
        });
        let tx = ChunkSender {
            channel: Arc::clone(&channel),
        };
        let join = tokio::task::spawn_blocking(move || {
            let _receiver_guard = ChunkReceiverGuard(Arc::clone(&channel));
            let mut offset = start_offset;
            let mut written: u64 = 0;
            let mut remaining = max_bytes;
            let mut buf: Vec<u8> = Vec::new();
            let mut buf_since: Option<std::time::Instant> = None;
            let mut batch: Vec<Bytes> = Vec::new();

            let flush = |buf: &mut Vec<u8>,
                         offset: &mut u64,
                         written: &mut u64,
                         buf_since: &mut Option<std::time::Instant>|
             -> Result<(), String> {
                if buf.is_empty() {
                    *buf_since = None;
                    return Ok(());
                }
                if let Err(e) = pwrite_all(&file, *offset, buf) {
                    return Err(format!("Write failed: {e}"));
                }
                let n = buf.len() as u64;
                *offset += n;
                *written += n;
                buf.clear();
                *buf_since = None;
                completed.fetch_add(n, Ordering::Relaxed);
                if let Some(ref wc) = worker_completed {
                    wc.fetch_add(n, Ordering::Relaxed);
                }
                if let Some(ref pc) = piece_completed {
                    pc.fetch_add(n as u32, Ordering::Relaxed);
                }
                Ok(())
            };

            let push_chunk = |mut bytes: Bytes,
                              remaining: &mut Option<u64>,
                              buf: &mut Vec<u8>,
                              offset: &mut u64,
                              written: &mut u64,
                              buf_since: &mut Option<std::time::Instant>|
             -> Result<(), String> {
                if let Some(rem) = *remaining {
                    if rem == 0 {
                        return Ok(());
                    }
                    if (bytes.len() as u64) > rem {
                        bytes.truncate(rem as usize);
                    }
                }
                if bytes.is_empty() {
                    return Ok(());
                }
                let n = bytes.len() as u64;
                if let Some(rem) = remaining.as_mut() {
                    *rem -= n;
                }
                if buf.is_empty() && bytes.len() >= CHUNK_WRITE_BUF_BYTES {
                    if let Err(e) = pwrite_all(&file, *offset, &bytes) {
                        return Err(format!("Write failed: {e}"));
                    }
                    *offset += n;
                    *written += n;
                    completed.fetch_add(n, Ordering::Relaxed);
                    if let Some(ref wc) = worker_completed {
                        wc.fetch_add(n, Ordering::Relaxed);
                    }
                    if let Some(ref pc) = piece_completed {
                        pc.fetch_add(n as u32, Ordering::Relaxed);
                    }
                    return Ok(());
                }
                if buf.is_empty() {
                    *buf_since = Some(std::time::Instant::now());
                }
                if buf.capacity() == 0 {
                    buf.reserve(CHUNK_WRITE_BUF_BYTES);
                }
                buf.extend_from_slice(&bytes);
                if buf.len() >= CHUNK_WRITE_BUF_BYTES {
                    flush(buf, offset, written, buf_since)?;
                }
                Ok(())
            };

            loop {
                let (closed, timed_out) = {
                    let mut q = channel.queue.lock();
                    let mut timed_out = false;
                    if let Some(since) = buf_since {
                        let deadline = since + CHUNK_FLUSH_INTERVAL;
                        while q.items.is_empty() && !q.sender_closed {
                            let Some(remaining) =
                                deadline.checked_duration_since(std::time::Instant::now())
                            else {
                                timed_out = true;
                                break;
                            };
                            let (next_q, wait_res) = channel.not_empty.wait_timeout(q, remaining);
                            q = next_q;
                            if wait_res.timed_out() {
                                timed_out = true;
                                break;
                            }
                        }
                    } else {
                        while q.items.is_empty() && !q.sender_closed {
                            q = channel.not_empty.wait(q);
                        }
                    }
                    batch.extend(q.items.drain(..));
                    (q.sender_closed, timed_out)
                };

                for bytes in batch.drain(..) {
                    let held = chunk_permits(bytes.len());
                    push_chunk(
                        bytes,
                        &mut remaining,
                        &mut buf,
                        &mut offset,
                        &mut written,
                        &mut buf_since,
                    )?;
                    channel.permits.add_permits(held);
                }

                if closed {
                    flush(&mut buf, &mut offset, &mut written, &mut buf_since)?;
                    return Ok(written);
                }

                if timed_out
                    || buf_since.is_some_and(|since| since.elapsed() >= CHUNK_FLUSH_INTERVAL)
                {
                    flush(&mut buf, &mut offset, &mut written, &mut buf_since)?;
                }
            }
        });
        Self { tx, join }
    }

    async fn send(&self, bytes: Bytes) -> bool {
        let held = chunk_permits(bytes.len()) as u32;
        let Ok(permit) = self.tx.channel.permits.acquire_many(held).await else {
            return false;
        };
        let mut q = self.tx.channel.queue.lock();
        if q.receiver_closed {
            return false;
        }
        q.items.push_back(bytes);
        permit.forget();
        drop(q);
        self.tx.channel.not_empty.notify_one();
        true
    }

    async fn finish(self) -> Result<u64, String> {
        drop(self.tx);
        match self.join.await {
            Ok(r) => r,
            Err(e) => Err(format!("write task join error: {e}")),
        }
    }
}

async fn finish_piece_writer(writer: ChunkWriter) -> Result<u64, PieceDownloadError> {
    writer.finish().await.map_err(PieceDownloadError::Storage)
}

pub(super) fn is_transient_single_error(e: &str, sole_source: bool) -> bool {
    if e.contains("cancelled")
        || e.contains(STALE_PART_REMOVED)
        || e.contains("Cloudflare")
        || e.contains("cloudflare")
        || e.contains("checksum")
        || e.contains("stalled")
    {
        return false;
    }
    if let Some((_, status)) = e.split_once("HTTP error: ") {
        return status.starts_with("412")
            || (sole_source
                && ["408", "425", "429", "500", "502", "503", "504"]
                    .iter()
                    .any(|code| status.starts_with(code)));
    }
    e.contains("Download failed:")
        || e.contains("Stream error")
        || e.contains("error reading a body")
        || e.contains("Writer task")
        || e.contains("connection")
}

pub(super) async fn run_single_download(
    client: &Client,
    uri: &str,
    part_path: &Path,
    headers: &HeaderMap,
    total: Arc<AtomicU64>,
    completed: Arc<AtomicU64>,
    speed: Arc<AtomicU64>,
    cancel_token: CancellationToken,
    filename: &str,
    dir_path: &Path,
    throttle: Throttle,
    stall: StallWatchdog,
    filename_was_url_derived: bool,
    force_range: bool,
    auto_rename: bool,
    idle_timeout: Option<std::time::Duration>,
    integrity: (
        &Option<super::hasher::PieceChecksums>,
        &Option<super::hasher::WholeChecksum>,
    ),
    probed: Option<risuko_http::Response>,
    skip_if_range: &mut bool,
) -> Result<(PathBuf, Option<String>), String> {
    let on_disk = if part_path.exists() {
        fs::metadata(part_path).map(|m| m.len()).unwrap_or(0)
    } else {
        0
    };
    let saved = if on_disk > 0 {
        resume_meta::load(part_path)
    } else {
        None
    };
    // Only a crash leaves a short part without a record, and it has no validator to resume with
    let existing_size = if saved.is_none() && on_disk <= SMALL_PART_LEN {
        0
    } else {
        on_disk
    };

    completed.store(existing_size, Ordering::Relaxed);

    let mut req = client
        .get(uri)
        .headers(headers.clone())
        .header(ACCEPT_ENCODING, "identity");
    let mut sent_if_range = false;
    if existing_size > 0 {
        req = req.header(RANGE, format!("bytes={existing_size}-"));
        if !*skip_if_range {
            let validator = saved.as_ref().and_then(|meta| {
                meta.etag
                    .as_deref()
                    .filter(|tag| is_strong_etag(tag))
                    .or(meta.last_modified.as_deref())
            });
            if let Some(validator) = validator {
                req = req.header(IF_RANGE, validator);
                sent_if_range = true;
            }
        }
    } else if force_range {
        req = req.header(RANGE, "bytes=0-");
    }
    tracing::debug!(
        "Single download request: uri={uri}, existing={existing_size}, force_range={force_range}"
    );

    let resp = match probed.filter(|_| existing_size == 0) {
        Some(resp) => resp,
        None => with_idle_timeout(idle_timeout, &cancel_token, req.send())
            .await
            .map_err(|e| match e {
                IdleError::Cancelled => "Download cancelled".to_string(),
                IdleError::TimedOut => "Download failed: read timeout".to_string(),
            })?
            .map_err(|e| {
                if cancel_token.is_cancelled() {
                    "Download cancelled".to_string()
                } else {
                    format!("Download failed: {e}")
                }
            })?,
    };

    let status = resp.status().as_u16();

    if looks_like_cloudflare_block(resp.headers(), status) {
        log_cloudflare_diagnostic(client, headers, resp.headers(), uri);
        let err = cloudflare_error(uri, status);
        drain_response_body(resp).await;
        return Err(err);
    }

    let content_range = (status == 206)
        .then(|| {
            resp.headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range)
        })
        .flatten();
    let current_size = match status {
        200 => resp.content_length(),
        206 => content_range.as_ref().and_then(|cr| cr.total),
        416 => unsatisfied_range_total(resp.headers()),
        _ => None,
    };
    let current = ResumeMeta {
        etag: resp
            .headers()
            .get(ETAG)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string),
        last_modified: resp
            .headers()
            .get(LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string),
        size: current_size,
        ..Default::default()
    };
    let remote_changed = saved
        .as_ref()
        .is_some_and(|saved| saved.conflicts_with(&current));
    let if_range_size_ok = !*skip_if_range
        || matches!(
            (saved.as_ref().and_then(|meta| meta.size), current.size),
            (Some(saved_size), Some(resp_size)) if saved_size == resp_size
        );

    if status == 416 && existing_size > 0 && current_size == Some(existing_size) {
        if remote_changed || !if_range_size_ok {
            tracing::warn!(
                "Got 416 for a complete .part, but the remote file changed since the partial \
                 was started; deleting stale .part"
            );
            drain_response_body(resp).await;
            if let Err(e) = fs::remove_file(part_path) {
                return Err(format!("Failed to delete stale .part: {e}"));
            }
            resume_meta::delete(part_path);
            return Err(format!("Download will retry: {STALE_PART_REMOVED}"));
        }
        let last_modified = resp
            .headers()
            .get(LAST_MODIFIED)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);
        drain_response_body(resp).await;
        total.store(existing_size, Ordering::Relaxed);
        verify_part(part_path, integrity, &cancel_token).await?;
        if cancel_token.is_cancelled() {
            return Err(VERIFY_CANCELLED.to_string());
        }
        let final_path = finalize_download(part_path, filename, dir_path, auto_rename)?;
        resume_meta::delete(part_path);
        return Ok((final_path, last_modified));
    }

    if status == 416 && existing_size > 0 {
        tracing::warn!("Got 416 with existing_size={existing_size}, deleting stale .part");
        if let Err(e) = fs::remove_file(part_path) {
            return Err(format!("Failed to delete stale .part: {e}"));
        }
        resume_meta::delete(part_path);
        return Err(format!("Download will retry: {STALE_PART_REMOVED}"));
    }

    if status >= 400 {
        let safe_headers = loggable_headers(resp.headers());
        let body = read_body_prefix(resp, 512, idle_timeout, &cancel_token).await;
        let snippet = String::from_utf8_lossy(&body);
        tracing::warn!(
            "Single download got HTTP {status} for {}; force_range={force_range}",
            super::util::redact_url(uri)
        );
        tracing::debug!(
            "Single download HTTP {status} details: safe_headers=[{safe_headers}]; \
             body[..512]={snippet:?}"
        );
        if status == 412 && sent_if_range {
            tracing::warn!(
                "Server rejected the If-Range validator with 412; \
                 the next attempt retries without If-Range"
            );
            *skip_if_range = true;
        }
        return Err(format!("HTTP error: {status}"));
    }

    let write_offset = if existing_size > 0 && status != 206 {
        tracing::warn!(
            "Server ignored Range resume request (status {status}, existing={existing_size}); \
             restarting download from scratch"
        );
        completed.store(0, Ordering::Relaxed);
        0
    } else if existing_size > 0 && status == 206 {
        let range_valid = content_range.as_ref().is_some_and(|cr| {
            cr.start == existing_size
                && cr
                    .total
                    .is_none_or(|total| cr.end.checked_add(1) == Some(total))
        });

        if !range_valid {
            tracing::warn!(
                "Server returned 206 with mismatched Content-Range (expected start={existing_size}); \
                 deleting stale .part and retrying"
            );
            drain_response_body(resp).await;
            if let Err(e) = fs::remove_file(part_path) {
                return Err(format!("Failed to delete stale .part: {e}"));
            }
            resume_meta::delete(part_path);
            return Err(format!("Download will retry: {STALE_PART_REMOVED}"));
        }
        if remote_changed || !if_range_size_ok {
            tracing::warn!(
                "Server returned 206, but the remote file changed since the partial was started; \
                 deleting stale .part and retrying"
            );
            drain_response_body(resp).await;
            if let Err(e) = fs::remove_file(part_path) {
                return Err(format!("Failed to delete stale .part: {e}"));
            }
            resume_meta::delete(part_path);
            return Err(format!("Download will retry: {STALE_PART_REMOVED}"));
        }
        existing_size
    } else {
        existing_size
    };

    let resp_last_modified = resp
        .headers()
        .get(LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let final_filename = if filename_was_url_derived {
        filename_from_content_disposition(resp.headers())
            .or_else(|| {
                filename_with_content_type_extension(
                    filename,
                    content_type_from_headers(resp.headers()).as_deref(),
                )
            })
            .unwrap_or_else(|| filename.to_string())
    } else {
        filename.to_string()
    };

    let size = content_range
        .as_ref()
        .and_then(|cr| cr.total)
        .or_else(|| {
            resp.content_length()
                .filter(|&left| left > 0)
                .map(|left| write_offset + left)
        })
        .unwrap_or(0);
    total.store(size, Ordering::Relaxed);

    let file = {
        let f = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(part_path)
            .map_err(|e| format!("Failed to open file: {e}"))?;
        if write_offset == 0 && on_disk > 0 {
            f.set_len(0)
                .map_err(|e| format!("Failed to truncate stale .part: {e}"))?;
        }
        Arc::new(f)
    };
    // A short body is normally whole before a record could matter, so it is only saved on failure
    let record_deferred = write_offset == 0
        && resp
            .content_length()
            .is_some_and(|n| (1..=SMALL_PART_LEN).contains(&n));
    if record_deferred {
        resume_meta::delete(part_path);
    } else if write_offset == 0 {
        let meta_path = part_path.to_path_buf();
        let meta = current.clone();
        let _ = tokio::task::spawn_blocking(move || resume_meta::save(&meta_path, &meta)).await;
    }

    let speed_cancel = cancel_token.clone();
    let speed_completed = completed.clone();
    let speed_val = speed.clone();
    let speed_total = total.clone();
    let speed_stall = stall.clone();
    let speed_task = tokio::spawn(async move {
        run_speed_tracker(
            speed_completed,
            speed_val,
            speed_total,
            speed_cancel,
            speed_stall,
        )
        .await;
    });

    let mut stream = resp.bytes_stream();
    let writer = ChunkWriter::spawn(
        Arc::clone(&file),
        write_offset,
        None,
        Arc::clone(&completed),
        None,
        None,
    );

    let mut last_activity = tokio::time::Instant::now();
    let sleep = tokio::time::sleep_until(
        last_activity + idle_timeout.unwrap_or(std::time::Duration::from_secs(3600)),
    );
    tokio::pin!(sleep);
    let cancelled = cancel_token.cancelled();
    tokio::pin!(cancelled);
    let result: Result<(), String> = 'body: loop {
        let next = loop {
            if let Some(limit) = idle_timeout {
                tokio::select! {
                    biased;
                    _ = &mut cancelled => break Err("Download cancelled".to_string()),
                    item = stream.next() => break Ok(item),
                    _ = &mut sleep => {
                        let now = tokio::time::Instant::now();
                        if now.saturating_duration_since(last_activity) >= limit {
                            break Err("Download failed: read timeout".to_string());
                        }
                        sleep.as_mut().reset(last_activity + limit);
                    }
                }
            } else {
                tokio::select! {
                    biased;
                    _ = &mut cancelled => break Err("Download cancelled".to_string()),
                    item = stream.next() => break Ok(item),
                }
            }
        };
        let next = match next {
            Ok(item) => item,
            Err(err) => break Err(err),
        };
        match next {
            Some(Ok(mut bytes)) => {
                while !bytes.is_empty() {
                    let part = bytes.split_to(bytes.len().min(throttle.quantum()));
                    tokio::select! {
                        biased;
                        _ = &mut cancelled => break 'body Err("Download cancelled".to_string()),
                        _ = throttle.acquire(part.len()) => {}
                    }
                    if !writer.send(part).await {
                        break 'body Err("Writer task closed unexpectedly".to_string());
                    }
                }
                if idle_timeout.is_some() {
                    last_activity = tokio::time::Instant::now();
                }
            }
            Some(Err(e)) => {
                break Err(format!("Download failed: {e}"));
            }
            None => {
                break Ok(());
            }
        }
    };

    let writer_result = writer.finish().await;

    let result = match (result, writer_result) {
        (Ok(()), Ok(_)) => sync_file(&file).await,
        (Ok(()), Err(e)) => Err(e),
        (Err(e), _) => Err(e),
    };

    speed_task.abort();
    speed.store(0, Ordering::Relaxed);

    let finished = async {
        if stall.flag.load(Ordering::Acquire) {
            return Err(format!(
                "Download stalled: speed below {} B/s for {}s",
                stall.lowest_speed,
                stall.timeout.as_secs(),
            ));
        }
        result?;
        verify_part(part_path, integrity, &cancel_token).await?;
        if cancel_token.is_cancelled() {
            return Err(VERIFY_CANCELLED.to_string());
        }
        tracing::debug!(
            "run_single_download finalizing: part_path={part_path:?}, \
             final_filename={final_filename:?}"
        );
        finalize_download(part_path, &final_filename, dir_path, auto_rename)
    }
    .await;

    match finished {
        Ok(final_path) => {
            resume_meta::delete(part_path);
            Ok((final_path, resp_last_modified))
        }
        Err(e) => {
            if part_path.exists() {
                // The record also marks a part without validators as safe to resume
                if write_offset == 0 && (record_deferred || current.is_empty()) {
                    let meta_path = part_path.to_path_buf();
                    let _ = tokio::task::spawn_blocking(move || {
                        resume_meta::write(&meta_path, &current)
                    })
                    .await;
                } else if write_offset > 0 && current.size.is_some() {
                    let updated = match saved {
                        Some(mut meta) if meta.size.is_none() => {
                            meta.size = current.size;
                            Some(meta)
                        }
                        None => Some(current),
                        Some(_) => None,
                    };
                    if let Some(meta) = updated {
                        let meta_path = part_path.to_path_buf();
                        let _ = tokio::task::spawn_blocking(move || {
                            resume_meta::write(&meta_path, &meta)
                        })
                        .await;
                    }
                }
            }
            Err(e)
        }
    }
}

pub(in crate::engine) fn spawn_speed_tracker(
    completed: Arc<AtomicU64>,
    speed: Arc<AtomicU64>,
    cancel_token: CancellationToken,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(run_speed_tracker(
        completed,
        speed,
        Arc::new(AtomicU64::new(0)),
        cancel_token,
        StallWatchdog::disabled(),
    ))
}

pub(super) async fn run_speed_tracker(
    completed: Arc<AtomicU64>,
    speed: Arc<AtomicU64>,
    total: Arc<AtomicU64>,
    cancel_token: CancellationToken,
    stall: StallWatchdog,
) {
    let started_at = tokio::time::Instant::now();
    let mut last_bytes = completed.load(Ordering::Relaxed);
    let mut last_time = started_at;
    let mut ema = SpeedEma::new();
    let mut interval = tokio::time::interval(std::time::Duration::from_millis(250));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

    let mut below_since: Option<tokio::time::Instant> = None;
    let watchdog_active = stall.lowest_speed > 0;
    let unknown_len_grace = stall.timeout;

    loop {
        interval.tick().await;
        if cancel_token.is_cancelled() {
            break;
        }

        let now = tokio::time::Instant::now();
        let elapsed = now.duration_since(last_time).as_secs_f64();
        let current = completed.load(Ordering::Relaxed);

        if elapsed >= MIN_EMA_SAMPLE_SECS {
            let delta = current.saturating_sub(last_bytes);
            speed.store(ema.update(delta, elapsed), Ordering::Relaxed);
            last_bytes = current;
            last_time = now;
        }

        let t = total.load(Ordering::Relaxed);
        let armed =
            watchdog_active && (t > 0 || now.duration_since(started_at) >= unknown_len_grace);
        if armed {
            if ema.get() < stall.lowest_speed {
                let started = below_since.get_or_insert(now);
                if now.duration_since(*started) >= stall.timeout {
                    tracing::warn!(
                        "Download stalled: EMA {} B/s below {} B/s for {}s",
                        ema.get(),
                        stall.lowest_speed,
                        stall.timeout.as_secs(),
                    );
                    stall.flag.store(true, Ordering::Release);
                    cancel_token.cancel();
                    break;
                }
            } else {
                below_since = None;
            }
        }

        if t > 0 && current >= t {
            break;
        }
    }
    speed.store(0, Ordering::Relaxed);
}

#[cfg(test)]
mod tests;
