use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Instant;

use super::sftp_wire::{OpenFlags, RawSftpSession, SftpError, StatusCode, LIMITS_EXT};
use futures_util::stream::{FuturesUnordered, StreamExt};
use risuko_bt::limiter::Throttle;
use russh::client;
use serde_json::{Map, Value};
use tokio::io::AsyncWriteExt;
use tokio_util::sync::CancellationToken;

use super::ftp_download::{
    claim_output, host_port, http_proxy_from_options, option_str, read_timeout_from_options,
    retry_transient,
};
use super::{is_pasted_private_key, FtpUri};
use crate::engine::resume_meta::{self, ResumeMeta};
use crate::engine::speed_limiter::{SpeedEma, SpeedLimiter};
use crate::engine::ssh_known_hosts::TofuHandler;

const BUF_SIZE: usize = 64 * 1024;
const MAX_READ_LEN: usize = 256 * 1024;
const WRITE_BUF_SIZE: usize = 512 * 1024;
const SFTP_READ_AHEAD: usize = 64;
const SFTP_MAX_READ_AHEAD: usize = 256;
const SFTP_READ_WINDOW: usize = 16 * 1024 * 1024;
const SFTP_CANCEL_CLOSE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(200);

struct SftpReadChunk {
    offset: u64,
    requested_len: usize,
    data: Vec<u8>,
}

struct OrderedChunkBuffer {
    next_offset: u64,
    pending: BTreeMap<u64, Vec<u8>>,
}

impl OrderedChunkBuffer {
    fn new(next_offset: u64) -> Self {
        Self {
            next_offset,
            pending: BTreeMap::new(),
        }
    }

    fn push(&mut self, chunk: SftpReadChunk) {
        if !chunk.data.is_empty() {
            self.pending.insert(chunk.offset, chunk.data);
        }
    }

    fn pop_ready(&mut self) -> Option<Vec<u8>> {
        let data = self.pending.remove(&self.next_offset)?;
        self.next_offset += data.len() as u64;
        Some(data)
    }
}

fn next_sftp_read_len(file_size: u64, offset: u64, max_len: usize) -> Option<usize> {
    if file_size > 0 {
        if offset >= file_size {
            None
        } else {
            Some(max_len.min((file_size - offset) as usize))
        }
    } else {
        Some(max_len)
    }
}

fn can_read_more(in_flight: usize, span: u64, max_read_len: usize) -> bool {
    let depth =
        (SFTP_READ_WINDOW / max_read_len.max(1)).clamp(SFTP_READ_AHEAD, SFTP_MAX_READ_AHEAD);
    in_flight < depth && span < (depth * max_read_len) as u64
}

fn short_read_gap(chunk: &SftpReadChunk, file_size: u64) -> Option<(u64, usize)> {
    let actual_len = chunk.data.len();
    if actual_len == 0 || actual_len >= chunk.requested_len {
        return None;
    }

    let gap_offset = chunk.offset + actual_len as u64;
    if file_size > 0 && gap_offset >= file_size {
        return None;
    }

    let mut gap_len = chunk.requested_len - actual_len;
    if file_size > 0 {
        gap_len = gap_len.min((file_size - gap_offset) as usize);
    }
    (gap_len > 0).then_some((gap_offset, gap_len))
}

async fn read_sftp_range(
    sftp: Arc<RawSftpSession>,
    handle: Arc<[u8]>,
    offset: u64,
    len: usize,
) -> Result<SftpReadChunk, String> {
    let data = match sftp.read(&handle, offset, len as u32).await {
        Ok(data) => data.data,
        Err(SftpError::Status(status)) if status.status_code == StatusCode::Eof => Vec::new(),
        Err(e) => return Err(format!("SFTP read error: {e}")),
    };

    Ok(SftpReadChunk {
        offset,
        requested_len: len,
        data,
    })
}

async fn next_read<S, T>(
    reads: &mut FuturesUnordered<S>,
    timeout: Option<std::time::Duration>,
) -> Result<Option<T>, String>
where
    S: std::future::Future<Output = T>,
{
    match timeout {
        Some(limit) => tokio::time::timeout(limit, reads.next())
            .await
            .map_err(|_| "SFTP read error: timed out".to_string()),
        None => Ok(reads.next().await),
    }
}

async fn run_sftp_read_loop<F, Fut, W>(
    mut read_range: F,
    local_file: &mut tokio::io::BufWriter<W>,
    file_size: u64,
    resume_offset: u64,
    max_read_len: usize,
    completed: &AtomicU64,
    speed: &AtomicU64,
    cancel_token: &CancellationToken,
    throttle: &Throttle,
    read_timeout: Option<std::time::Duration>,
) -> Result<u64, String>
where
    F: FnMut(u64, usize) -> Fut,
    Fut: std::future::Future<Output = Result<SftpReadChunk, String>>,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut bytes_downloaded = resume_offset;
    let mut last_speed_time = Instant::now();
    let mut interval_bytes: u64 = 0;
    let mut ema = SpeedEma::new();
    let mut next_read_offset = resume_offset;
    let mut saw_eof = false;
    let mut reads = FuturesUnordered::new();
    let mut ordered = OrderedChunkBuffer::new(resume_offset);

    while can_read_more(reads.len(), next_read_offset - resume_offset, max_read_len) {
        let Some(len) = next_sftp_read_len(file_size, next_read_offset, max_read_len) else {
            break;
        };
        reads.push(read_range(next_read_offset, len));
        next_read_offset += len as u64;
    }

    let mut transfer_result: Result<(), String> = Ok(());

    'transfer: while !reads.is_empty() {
        if cancel_token.is_cancelled() {
            transfer_result = Err("Download cancelled".to_string());
            break;
        }

        let chunk = match tokio::select! {
            result = next_read(&mut reads, read_timeout) => match result {
                Ok(chunk) => chunk,
                Err(e) => {
                    transfer_result = Err(e);
                    break;
                }
            },
            _ = cancel_token.cancelled() => {
                transfer_result = Err("Download cancelled".to_string());
                break;
            }
        } {
            Some(Ok(chunk)) => chunk,
            Some(Err(e)) => {
                transfer_result = Err(e);
                break;
            }
            None => break,
        };

        if chunk.data.is_empty() {
            saw_eof = true;
        } else {
            if let Some((gap_offset, gap_len)) = short_read_gap(&chunk, file_size) {
                reads.push(read_range(gap_offset, gap_len));
            }
            ordered.push(chunk);

            while let Some(data) = ordered.pop_ready() {
                let n = data.len();
                tokio::select! {
                    _ = throttle.acquire(n) => {}
                    _ = cancel_token.cancelled() => {
                        transfer_result = Err("Download cancelled".to_string());
                        break 'transfer;
                    }
                }

                if let Err(e) = local_file.write_all(&data).await {
                    drop(reads);
                    return Err(format!("Failed to write: {e}"));
                }

                bytes_downloaded += n as u64;
                completed.store(bytes_downloaded, Ordering::Relaxed);
                interval_bytes += n as u64;

                let elapsed = last_speed_time.elapsed();
                if elapsed.as_millis() >= 500 {
                    speed.store(
                        ema.update(interval_bytes, elapsed.as_secs_f64()),
                        Ordering::Relaxed,
                    );
                    interval_bytes = 0;
                    last_speed_time = Instant::now();
                }
            }
        }

        while !saw_eof
            && can_read_more(
                reads.len(),
                next_read_offset.saturating_sub(ordered.next_offset),
                max_read_len,
            )
        {
            let Some(len) = next_sftp_read_len(file_size, next_read_offset, max_read_len) else {
                break;
            };
            reads.push(read_range(next_read_offset, len));
            next_read_offset += len as u64;
        }
    }

    drop(reads);

    let flush_result = local_file
        .flush()
        .await
        .map_err(|e| format!("Failed to flush: {e}"));

    match (transfer_result, flush_result) {
        (Ok(()), Ok(())) => Ok(bytes_downloaded),
        (Ok(()), Err(flush_err)) => Err(flush_err),
        (Err(_), Err(flush_err)) => Err(flush_err),
        (Err(err), Ok(())) => Err(err),
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run_sftp_download(
    parsed: &FtpUri,
    dir: &str,
    out: &str,
    options: &Map<String, Value>,
    total: Arc<AtomicU64>,
    completed: Arc<AtomicU64>,
    speed: Arc<AtomicU64>,
    connections: Arc<AtomicU32>,
    cancel_token: CancellationToken,
    global_limiter: Arc<SpeedLimiter>,
    task_limiter: Arc<SpeedLimiter>,
    adopted_filename: Arc<risuko_util::sync::Mutex<Option<String>>>,
) -> Result<PathBuf, String> {
    tracing::info!(
        "Starting SFTP download: host={}, path={}",
        parsed.host,
        parsed.path,
    );

    let dir_path = Path::new(dir);
    fs::create_dir_all(dir_path).map_err(|e| format!("Failed to create dir: {e}"))?;

    let output = claim_output(
        dir_path,
        &parsed.path,
        out,
        options,
        &cancel_token,
        &adopted_filename,
    )
    .await?;

    let saved = crate::engine::saved_login::for_download(options, parsed).await?;
    let (user, password, private_key_source, key_passphrase) = match saved {
        Some(login) => (login.user, login.password, login.private_key, None),
        None => (
            parsed
                .user
                .clone()
                .or_else(|| option_str(options, "sftp-user"))
                .or_else(|| option_str(options, "ftp-user"))
                .unwrap_or_else(|| "root".to_string()),
            parsed
                .password
                .clone()
                .or_else(|| option_str(options, "sftp-passwd"))
                .or_else(|| option_str(options, "ftp-passwd")),
            option_str(options, "sftp-private-key"),
            option_str(options, "sftp-private-key-passphrase"),
        ),
    };

    let throttle = Throttle::new(global_limiter, task_limiter);
    let job = SftpJob {
        parsed,
        options,
        part_path: &output.part_path,
        user: &user,
        password: password.as_deref(),
        private_key_source: private_key_source.as_deref(),
        key_passphrase: key_passphrase.as_deref(),
        total: &total,
        completed: &completed,
        speed: &speed,
        connections: &connections,
        cancel_token: &cancel_token,
        throttle: &throttle,
        read_timeout: read_timeout_from_options(options),
    };
    retry_transient(options, &cancel_token, &completed, || async {
        sftp_attempt(&job)
            .await
            .inspect_err(|_| speed.store(0, Ordering::Relaxed))
    })
    .await?;

    crate::engine::http::verify_checksum_option(&output.part_path, options).await?;
    crate::engine::util::flush_file(&output.part_path)
        .await
        .map_err(|e| format!("Failed to flush output: {e}"))?;
    if cancel_token.is_cancelled() {
        return Err("Download cancelled".to_string());
    }

    let final_path = super::ftp_download::finalize_download(
        &output.part_path,
        &output.filename,
        dir_path,
        output.auto_rename,
    )?;
    resume_meta::delete(&output.part_path);
    tracing::info!("SFTP download complete: {}", final_path.display());
    Ok(final_path)
}

struct SftpJob<'a> {
    parsed: &'a FtpUri,
    options: &'a Map<String, Value>,
    part_path: &'a Path,
    user: &'a str,
    password: Option<&'a str>,
    private_key_source: Option<&'a str>,
    key_passphrase: Option<&'a str>,
    total: &'a Arc<AtomicU64>,
    completed: &'a Arc<AtomicU64>,
    speed: &'a Arc<AtomicU64>,
    connections: &'a Arc<AtomicU32>,
    cancel_token: &'a CancellationToken,
    throttle: &'a Throttle,
    read_timeout: Option<std::time::Duration>,
}

fn sftp_inactivity_timeout(read_timeout: Option<std::time::Duration>) -> std::time::Duration {
    read_timeout.map_or(std::time::Duration::from_secs(120), |t| {
        t.max(std::time::Duration::from_secs(60))
    })
}

fn sftp_connect_error(e: russh::Error) -> String {
    match e {
        russh::Error::UnknownKey => format!("SSH host verification failed: {e}"),
        russh::Error::NoCommonAlgo { .. } => format!("SSH handshake rejected: {e}"),
        other => format!("SSH connect failed: {other}"),
    }
}

async fn sftp_attempt(job: &SftpJob<'_>) -> Result<(), String> {
    let parsed = job.parsed;
    let options = job.options;
    let part_path = job.part_path;
    let total = job.total;
    let completed = job.completed;
    let speed = job.speed;
    let connections = job.connections;
    let cancel_token = job.cancel_token;
    let throttle = job.throttle;
    let read_timeout = job.read_timeout;
    let user = job.user;
    let password = job.password;
    let private_key_source = job.private_key_source;
    let key_passphrase = job.key_passphrase;

    let config = Arc::new(client::Config {
        window_size: 16 * 1024 * 1024,
        maximum_packet_size: 256 * 1024,
        nodelay: true,
        keepalive_interval: Some(std::time::Duration::from_secs(30)),
        inactivity_timeout: Some(sftp_inactivity_timeout(read_timeout)),
        preferred: crate::engine::ssh_auth::preferred_algorithms(),
        ..Default::default()
    });

    let addr = host_port(&parsed.host, parsed.port);
    let http_proxy = http_proxy_from_options(options)?;
    let connect = async {
        if let Some(proxy) = http_proxy {
            let stream = proxy
                .connect_tcp(&parsed.host, parsed.port)
                .await
                .map_err(|e| format!("SFTP proxy connect failed: {e}"))?;
            client::connect_stream(config, stream, TofuHandler::new(addr.clone())).await
        } else {
            client::connect(config, &addr, TofuHandler::new(addr.clone())).await
        }
        .map_err(sftp_connect_error)
    };
    let mut session = match read_timeout {
        Some(limit) => tokio::time::timeout(limit, connect)
            .await
            .map_err(|_| "SSH connect failed: timed out".to_string())??,
        None => connect.await?,
    };
    if let Err(e) = crate::engine::ssh_auth::verify_kex_host_signature(&session) {
        let _ = tokio::time::timeout(
            SFTP_CANCEL_CLOSE_TIMEOUT,
            session.disconnect(russh::Disconnect::HostKeyNotVerifiable, "", ""),
        )
        .await;
        return Err(e);
    }

    let key = match private_key_source.filter(|source| !source.is_empty()) {
        Some(source) => match load_private_key(source, key_passphrase).await {
            Ok(key) => Some(key),
            Err(e) => {
                tracing::warn!("Failed to load SSH key: {e}");
                None
            }
        },
        None => None,
    };
    let channel =
        crate::engine::ssh_auth::open_sftp_channel(&mut session, user, key, password, read_timeout)
            .await?;

    let sftp = RawSftpSession::new(channel.into_stream());
    match read_timeout {
        Some(timeout) => sftp.set_timeout(timeout.as_secs().max(1)),
        None => sftp.set_timeout(0),
    }
    let version = sftp
        .init()
        .await
        .map_err(|e| format!("SFTP session init failed: {e}"))?;
    let mut max_read_len = BUF_SIZE;
    if version.extensions.get(LIMITS_EXT).is_some_and(|v| v == "1") {
        match sftp.limits().await {
            Ok(limits) => {
                if limits.max_read_len > 0 {
                    max_read_len = (limits.max_read_len as usize).min(MAX_READ_LEN);
                }
                sftp.set_limits(limits.into());
            }
            Err(e) => tracing::warn!("SFTP limits extension failed: {e}"),
        }
    }
    let sftp = Arc::new(sftp);

    connections.store(1, Ordering::Relaxed);

    let remote_path = &parsed.path;
    let (file_size, mtime) = match sftp.stat(remote_path).await {
        Ok(attrs) => (
            attrs.attrs.size.unwrap_or(0),
            attrs.attrs.mtime.map(i64::from),
        ),
        Err(e) => {
            tracing::warn!("SFTP stat failed (continuing without size): {e}");
            (0, None)
        }
    };
    if file_size > 0 {
        total.store(file_size, Ordering::Relaxed);
    }
    let current = ResumeMeta {
        size: (file_size > 0).then_some(file_size),
        mtime,
        ..Default::default()
    };

    let existing_size = if part_path.exists() {
        fs::metadata(part_path).map(|m| m.len()).unwrap_or(0)
    } else {
        0
    };

    let stale = resume_meta::should_restart(part_path, existing_size, &current);
    if stale {
        tracing::warn!("SFTP remote file changed since the partial was started; restarting from 0");
    }

    let resume_offset =
        if !stale && existing_size > 0 && file_size > 0 && existing_size <= file_size {
            existing_size
        } else {
            0
        };

    if resume_offset > 0 {
        completed.store(resume_offset, Ordering::Relaxed);
        tracing::info!("Resuming SFTP download from byte {resume_offset}");
    }

    let handle: Arc<[u8]> = sftp
        .open(remote_path, OpenFlags::READ)
        .await
        .map_err(|e| format!("SFTP open failed: {e}"))?
        .handle
        .into();

    let raw_file = if resume_offset > 0 {
        tokio::fs::OpenOptions::new()
            .write(true)
            .append(true)
            .open(&part_path)
            .await
            .map_err(|e| format!("Failed to open part file: {e}"))?
    } else {
        tokio::fs::File::create(&part_path)
            .await
            .map_err(|e| format!("Failed to create part file: {e}"))?
    };
    let mut local_file = tokio::io::BufWriter::with_capacity(WRITE_BUF_SIZE, raw_file);
    if resume_offset == 0 {
        let meta_path = part_path.to_path_buf();
        let meta = current.clone();
        let _ = tokio::task::spawn_blocking(move || resume_meta::save(&meta_path, &meta)).await;
    }

    let transfer_result = run_sftp_read_loop(
        |offset, len| read_sftp_range(sftp.clone(), handle.clone(), offset, len),
        &mut local_file,
        file_size,
        resume_offset,
        max_read_len,
        completed.as_ref(),
        speed.as_ref(),
        cancel_token,
        throttle,
        read_timeout,
    )
    .await;
    drop(local_file);

    let bytes_downloaded = match transfer_result {
        Ok(bytes) => {
            sftp.close(&handle)
                .await
                .map_err(|e| format!("SFTP close failed: {e}"))?;
            bytes
        }
        Err(err) => {
            if err == "Download cancelled" {
                let _ = tokio::time::timeout(SFTP_CANCEL_CLOSE_TIMEOUT, sftp.close(&handle)).await;
            }
            return Err(err);
        }
    };

    if file_size > 0 && bytes_downloaded != file_size {
        return Err(format!(
            "SFTP incomplete transfer: got {bytes_downloaded} of {file_size} bytes"
        ));
    }

    if file_size == 0 {
        total.store(bytes_downloaded, Ordering::Relaxed);
    }
    completed.store(bytes_downloaded, Ordering::Relaxed);
    speed.store(0, Ordering::Relaxed);
    connections.store(0, Ordering::Relaxed);
    Ok(())
}

async fn load_private_key(
    source: &str,
    passphrase: Option<&str>,
) -> Result<russh::keys::PrivateKey, String> {
    let pem_content = if is_pasted_private_key(source) {
        source.to_string()
    } else {
        let home_relative = source
            .strip_prefix("~/")
            .or_else(|| source.strip_prefix("~\\"));
        let path = match (home_relative, dirs::home_dir()) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => PathBuf::from(source),
        };

        tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| format!("Failed to read SSH key file '{}': {e}", path.display()))?
    };

    let pass = passphrase.map(str::to_string);
    tokio::task::spawn_blocking(move || {
        russh::keys::decode_secret_key(&pem_content, pass.as_deref())
            .map_err(|e| format!("Failed to decode SSH key: {e}"))
    })
    .await
    .map_err(|e| format!("Failed to decode SSH key: {e}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(offset: u64, requested_len: usize, data: &[u8]) -> SftpReadChunk {
        SftpReadChunk {
            offset,
            requested_len,
            data: data.to_vec(),
        }
    }

    #[test]
    fn ordered_chunk_buffer_waits_for_missing_offsets() {
        let mut buffer = OrderedChunkBuffer::new(0);
        buffer.push(chunk(4, 4, b"efgh"));

        assert!(buffer.pop_ready().is_none());

        buffer.push(chunk(0, 4, b"abcd"));
        assert_eq!(buffer.pop_ready().as_deref(), Some(&b"abcd"[..]));
        assert_eq!(buffer.pop_ready().as_deref(), Some(&b"efgh"[..]));
        assert!(buffer.pop_ready().is_none());
    }

    #[test]
    fn short_read_gap_requests_only_the_missing_range() {
        let c = chunk(64, 16, b"abcd");

        assert_eq!(short_read_gap(&c, 100), Some((68, 12)));
        assert_eq!(short_read_gap(&c, 68), None);
        assert_eq!(short_read_gap(&chunk(64, 4, b"abcd"), 100), None);
    }

    #[test]
    fn next_sftp_read_len_caps_to_remaining_known_size() {
        assert_eq!(next_sftp_read_len(100, 0, BUF_SIZE), Some(100));
        assert_eq!(next_sftp_read_len(100, 99, BUF_SIZE), Some(1));
        assert_eq!(next_sftp_read_len(100, 100, BUF_SIZE), None);
        assert_eq!(next_sftp_read_len(0, u64::MAX, BUF_SIZE), Some(BUF_SIZE));
        assert_eq!(next_sftp_read_len(1 << 20, 0, 32 * 1024), Some(32 * 1024));
        assert_eq!(next_sftp_read_len(0, 0, 32 * 1024), Some(32 * 1024));
    }

    struct FailingFlushWriter;

    impl tokio::io::AsyncWrite for FailingFlushWriter {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            std::task::Poll::Ready(Err(std::io::Error::other("disk full")))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Err(std::io::Error::other("disk full")))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn sftp_read_loop_flushes_buffered_bytes_on_read_error() {
        let dir = tempfile::tempdir().unwrap();
        let part_path = dir.path().join("file.bin.part");
        let raw_file = tokio::fs::File::create(&part_path).await.unwrap();
        let mut local_file = tokio::io::BufWriter::with_capacity(WRITE_BUF_SIZE, raw_file);
        let completed = Arc::new(AtomicU64::new(0));
        let speed = AtomicU64::new(0);
        let cancel = CancellationToken::new();
        let throttle = Throttle::new(
            Arc::new(SpeedLimiter::new(0)),
            Arc::new(SpeedLimiter::new(0)),
        );

        let result = run_sftp_read_loop(
            |offset, len| {
                let completed = Arc::clone(&completed);
                async move {
                    if offset == 0 {
                        Ok(chunk(0, len, b"buffered-sftp-bytes"))
                    } else {
                        while completed.load(Ordering::Relaxed) < 19 {
                            tokio::task::yield_now().await;
                        }
                        Err("SFTP read error: connection reset".to_string())
                    }
                }
            },
            &mut local_file,
            38,
            0,
            19,
            completed.as_ref(),
            &speed,
            &cancel,
            &throttle,
            None,
        )
        .await;
        drop(local_file);

        assert_eq!(result, Err("SFTP read error: connection reset".to_string()));
        assert_eq!(completed.load(Ordering::Relaxed), 19);
        assert_eq!(fs::read(&part_path).unwrap(), b"buffered-sftp-bytes");
    }

    #[tokio::test]
    async fn sftp_read_loop_flushes_buffered_bytes_on_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let part_path = dir.path().join("file.bin.part");
        let raw_file = tokio::fs::File::create(&part_path).await.unwrap();
        let mut local_file = tokio::io::BufWriter::with_capacity(WRITE_BUF_SIZE, raw_file);
        let completed = Arc::new(AtomicU64::new(0));
        let speed = AtomicU64::new(0);
        let cancel = CancellationToken::new();
        let throttle = Throttle::new(
            Arc::new(SpeedLimiter::new(0)),
            Arc::new(SpeedLimiter::new(0)),
        );

        let result = run_sftp_read_loop(
            |offset, len| {
                let cancel = cancel.clone();
                let completed = Arc::clone(&completed);
                async move {
                    if offset == 0 {
                        Ok(chunk(0, len, b"before-cancel"))
                    } else {
                        while completed.load(Ordering::Relaxed) < 13 {
                            tokio::task::yield_now().await;
                        }
                        cancel.cancel();
                        std::future::pending().await
                    }
                }
            },
            &mut local_file,
            26,
            0,
            13,
            completed.as_ref(),
            &speed,
            &cancel,
            &throttle,
            None,
        )
        .await;
        drop(local_file);

        assert_eq!(result, Err("Download cancelled".to_string()));
        assert_eq!(completed.load(Ordering::Relaxed), 13);
        assert_eq!(fs::read(&part_path).unwrap(), b"before-cancel");
    }

    #[tokio::test]
    async fn sftp_read_loop_propagates_flush_failure_on_error() {
        let mut local_file =
            tokio::io::BufWriter::with_capacity(WRITE_BUF_SIZE, FailingFlushWriter);
        let completed = Arc::new(AtomicU64::new(0));
        let speed = AtomicU64::new(0);
        let cancel = CancellationToken::new();
        let throttle = Throttle::new(
            Arc::new(SpeedLimiter::new(0)),
            Arc::new(SpeedLimiter::new(0)),
        );

        let result = run_sftp_read_loop(
            |offset, len| {
                let completed = Arc::clone(&completed);
                async move {
                    if offset == 0 {
                        Ok(chunk(0, len, b"buffered"))
                    } else {
                        while completed.load(Ordering::Relaxed) < 8 {
                            tokio::task::yield_now().await;
                        }
                        Err("SFTP read error: reset".to_string())
                    }
                }
            },
            &mut local_file,
            16,
            0,
            8,
            completed.as_ref(),
            &speed,
            &cancel,
            &throttle,
            None,
        )
        .await;

        assert!(
            result
                .as_ref()
                .err()
                .is_some_and(|err| err.starts_with("Failed to flush:")),
            "{result:?}"
        );
    }

    #[derive(Default)]
    struct DeferredWriteErrorWriter {
        write_calls: usize,
        flush_calls: usize,
        fail_next_write: bool,
        written: Vec<u8>,
    }

    impl tokio::io::AsyncWrite for DeferredWriteErrorWriter {
        fn poll_write(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            self.write_calls += 1;
            if self.write_calls == 1 {
                self.fail_next_write = true;
                return std::task::Poll::Ready(Ok(buf.len()));
            }
            if self.fail_next_write {
                self.fail_next_write = false;
                return std::task::Poll::Ready(Err(std::io::Error::other("disk full")));
            }
            self.written.extend_from_slice(buf);
            std::task::Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(
            mut self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            self.flush_calls += 1;
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn sftp_read_loop_does_not_flush_newer_bytes_after_write_error() {
        let mut local_file =
            tokio::io::BufWriter::with_capacity(16, DeferredWriteErrorWriter::default());
        let completed = AtomicU64::new(0);
        let speed = AtomicU64::new(0);
        let cancel = CancellationToken::new();
        let throttle = Throttle::new(
            Arc::new(SpeedLimiter::new(0)),
            Arc::new(SpeedLimiter::new(0)),
        );

        let err = run_sftp_read_loop(
            |offset, len| async move {
                let bytes: &[u8] = match offset {
                    0 => b"0123456789",
                    10 => b"abcdefghij",
                    20 => b"klmnopqrst",
                    _ => b"",
                };
                Ok(chunk(offset, len, &bytes[..len.min(bytes.len())]))
            },
            &mut local_file,
            30,
            0,
            10,
            &completed,
            &speed,
            &cancel,
            &throttle,
            None,
        )
        .await
        .unwrap_err();

        assert_eq!(err, "Failed to write: disk full");
        let inner = local_file.into_inner();
        assert_eq!(inner.write_calls, 2);
        assert_eq!(inner.flush_calls, 0);
        assert!(
            inner.written.is_empty(),
            "newer buffered bytes must not be flushed after a write error"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_lost_reply_stops_the_reads_one_window_ahead() {
        let requests = std::cell::Cell::new(0);
        let mut local_file = tokio::io::BufWriter::new(Vec::new());
        let throttle = Throttle::new(
            Arc::new(SpeedLimiter::new(0)),
            Arc::new(SpeedLimiter::new(0)),
        );
        let result = run_sftp_read_loop(
            |offset, len| {
                requests.set(requests.get() + 1);
                async move {
                    if offset == 0 {
                        std::future::pending().await
                    } else {
                        Ok(chunk(offset, len, &vec![0u8; len]))
                    }
                }
            },
            &mut local_file,
            64 * 1024,
            0,
            64,
            &AtomicU64::new(0),
            &AtomicU64::new(0),
            &CancellationToken::new(),
            &throttle,
            Some(std::time::Duration::from_secs(60)),
        )
        .await;

        assert_eq!(result, Err("SFTP read error: timed out".to_string()));
        assert_eq!(requests.get(), SFTP_MAX_READ_AHEAD);
    }

    #[tokio::test(start_paused = true)]
    async fn small_reads_are_queued_deeper() {
        for (max_read_len, depth) in [(64 * 1024, 256), (255 * 1024, 64)] {
            let requests = std::cell::Cell::new(0);
            let mut local_file = tokio::io::BufWriter::new(Vec::new());
            let throttle = Throttle::new(
                Arc::new(SpeedLimiter::new(0)),
                Arc::new(SpeedLimiter::new(0)),
            );
            let result = run_sftp_read_loop(
                |_, _| {
                    requests.set(requests.get() + 1);
                    std::future::pending()
                },
                &mut local_file,
                64 << 20,
                0,
                max_read_len,
                &AtomicU64::new(0),
                &AtomicU64::new(0),
                &CancellationToken::new(),
                &throttle,
                Some(std::time::Duration::from_secs(60)),
            )
            .await;

            assert_eq!(result, Err("SFTP read error: timed out".to_string()));
            assert_eq!(requests.get(), depth, "{max_read_len}");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_never_sends_its_banner_times_out() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let parsed =
            super::super::parse_ftp_uri(&format!("sftp://127.0.0.1:{port}/file.bin")).unwrap();
        let options = Map::new();
        let counter = Arc::new(AtomicU64::new(0));
        let connections = Arc::new(AtomicU32::new(0));
        let cancel = CancellationToken::new();
        let throttle = Throttle::new(
            Arc::new(SpeedLimiter::new(0)),
            Arc::new(SpeedLimiter::new(0)),
        );
        let job = SftpJob {
            parsed: &parsed,
            options: &options,
            part_path: Path::new("unused.part"),
            user: "user",
            password: None,
            private_key_source: None,
            key_passphrase: None,
            total: &counter,
            completed: &counter,
            speed: &counter,
            connections: &connections,
            cancel_token: &cancel,
            throttle: &throttle,
            read_timeout: Some(std::time::Duration::from_secs(60)),
        };

        let result = tokio::time::timeout(std::time::Duration::from_secs(600), sftp_attempt(&job))
            .await
            .expect("the connect never gave up");
        assert_eq!(result, Err("SSH connect failed: timed out".to_string()));
    }

    #[test]
    fn permanent_ssh_rejections_are_not_retried_and_inactivity_exceeds_keepalive() {
        use super::super::ftp_download::is_transient_error;

        let unknown = sftp_connect_error(russh::Error::UnknownKey);
        assert!(!is_transient_error(&unknown), "{unknown}");

        let no_common = sftp_connect_error(russh::Error::NoCommonAlgo {
            kind: russh::AlgorithmKind::Key,
            ours: vec!["ssh-ed25519".into()],
            theirs: vec!["ssh-rsa".into()],
        });
        assert!(!is_transient_error(&no_common), "{no_common}");

        let downgrade =
            crate::engine::ssh_auth::verify_host_signature_blob(b"\x00\x00\x00\x07ssh-rsa")
                .unwrap_err();
        assert!(!is_transient_error(&downgrade), "{downgrade}");

        let disconnect = sftp_connect_error(russh::Error::Disconnect);
        assert!(is_transient_error(&disconnect), "{disconnect}");

        let keepalive = std::time::Duration::from_secs(30);
        assert!(sftp_inactivity_timeout(None) > keepalive);
        assert!(sftp_inactivity_timeout(Some(std::time::Duration::from_secs(5))) > keepalive);
        assert_eq!(
            sftp_inactivity_timeout(Some(std::time::Duration::from_secs(180))),
            std::time::Duration::from_secs(180)
        );
    }
}
