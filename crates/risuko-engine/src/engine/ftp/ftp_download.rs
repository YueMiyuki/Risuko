use std::fs;
use std::future::Future;
use std::io;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::task::{Context, Poll};
use std::time::{Duration, Instant};

use super::client::{FtpClient, FtpError, Mode, PassiveFuture};
use rand::RngExt;
use serde_json::{Map, Value};
use tokio::io::AsyncReadExt as _;
use tokio::io::AsyncWriteExt;
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::oneshot;
use tokio_util::sync::CancellationToken;

use super::{FtpProtocol, FtpUri};
use crate::engine::options::json_bool;
use crate::engine::part_claim::{claim_or_rename, PartClaim};
use crate::engine::resume_meta::{self, ResumeMeta};
use crate::engine::speed_limiter::{SpeedEma, SpeedLimiter};
pub(super) use crate::engine::util::http_proxy_from_options;
use risuko_bt::limiter::Throttle;

const PART_SUFFIX: &str = ".part";
const BUF_SIZE: usize = 64 * 1024;
const WRITE_BUF_SIZE: usize = 256 * 1024;
const CANCEL_GRACE_TIMEOUT: Duration = Duration::from_millis(500);
const PROXY_BRIDGE_ACCEPT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const PROXY_BRIDGE_TOKEN_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(1);
const PROXY_BRIDGE_TOKEN_LEN: usize = 32;

macro_rules! ftp_transfer {
    ($ftp:expr, $parsed:expr, $part_path:expr, $file_size:expr,
     $total:expr, $completed:expr, $speed:expr,
     $connections:expr, $cancel_token:expr, $throttle:expr, $read_timeout:expr) => {{
        control_step($read_timeout, $ftp.binary_mode())
            .await?
            .map_err(|e| format!("Failed to set binary mode: {e}"))?;

        let remote_path = &$parsed.path;
        let remote_size = control_step($read_timeout, $ftp.size(remote_path))
            .await?
            .unwrap_or(0);
        if remote_size > 0 {
            $total.store(remote_size, Ordering::Relaxed);
        }
        let remote_mtime = control_step($read_timeout, $ftp.mdtm(remote_path))
            .await?
            .ok();
        let current = ResumeMeta {
            size: (remote_size > 0).then_some(remote_size),
            mtime: remote_mtime,
            ..Default::default()
        };

        $connections.store(1, Ordering::Relaxed);

        let existing_size = if $part_path.exists() {
            fs::metadata(&$part_path).map(|m| m.len()).unwrap_or(0)
        } else {
            0
        };
        let existing_size = if resume_meta::should_restart(&$part_path, existing_size, &current) {
            tracing::warn!(
                "FTP remote file changed since the partial was started; restarting from 0"
            );
            let _ = fs::remove_file(&$part_path);
            resume_meta::delete(&$part_path);
            0
        } else {
            existing_size
        };

        let effective_size = if remote_size > 0 {
            remote_size
        } else {
            $file_size
        };
        if existing_size > 0 && effective_size > 0 && existing_size == effective_size {
            $completed.store(existing_size, Ordering::Relaxed);
            tracing::info!("FTP .part already complete ({existing_size} bytes), skipping transfer");
            let _ = control_step($read_timeout, $ftp.quit()).await;
        } else {
            let mut resume_offset =
                if existing_size > 0 && (effective_size == 0 || existing_size < effective_size) {
                    match control_step($read_timeout, $ftp.resume_transfer(existing_size)).await? {
                        Ok(()) => existing_size,
                        Err(e) => {
                            tracing::warn!("FTP resume not supported: {e}");
                            0
                        }
                    }
                } else {
                    0
                };

            let mut restart_from_zero = false;
            let mut data_stream = {
                match control_step($read_timeout, $ftp.retr_as_stream(remote_path)).await? {
                    Ok(stream) => Some(stream),
                    Err(e) if resume_offset > 0 && non_transient_refusal(&e) => {
                        tracing::warn!(
                            "FTP server refused resuming at byte {resume_offset}, restarting from 0: {e}"
                        );
                        restart_from_zero = true;
                        None
                    }
                    Err(e) => return Err(retr_error(&e)),
                }
            };
            if restart_from_zero {
                resume_offset = 0;
                let _ = control_step($read_timeout, $ftp.resume_transfer(0)).await;
                data_stream = Some(
                    control_step($read_timeout, $ftp.retr_as_stream(remote_path))
                        .await?
                        .map_err(|e| retr_error(&e))?,
                );
            }
            let mut data_stream = data_stream.expect("data stream initialized");
            if resume_offset > 0 {
                $completed.store(resume_offset, Ordering::Relaxed);
                tracing::info!("Resuming FTP download from byte {resume_offset}");
            }

            let raw_file = if resume_offset > 0 {
                tokio::fs::OpenOptions::new()
                    .write(true)
                    .append(true)
                    .open(&$part_path)
                    .await
                    .map_err(|e| format!("Failed to open part file: {e}"))?
            } else {
                tokio::fs::File::create(&$part_path)
                    .await
                    .map_err(|e| format!("Failed to create part file: {e}"))?
            };
            let mut file = tokio::io::BufWriter::with_capacity(WRITE_BUF_SIZE, raw_file);
            if resume_offset == 0 {
                let meta_path = $part_path.to_path_buf();
                let meta = current.clone();
                let _ =
                    tokio::task::spawn_blocking(move || resume_meta::save(&meta_path, &meta)).await;
            }

            let transfer = copy_ftp_stream_to_file(
                &mut data_stream,
                &mut file,
                resume_offset,
                $completed.as_ref(),
                $speed.as_ref(),
                $cancel_token,
                $throttle,
                $read_timeout,
            )
            .await;
            drop(file);
            let bytes_downloaded = transfer?;

            // Idle control connection can fail the closing 226 although every byte arrived
            let finished = control_step($read_timeout, $ftp.finish_stream(data_stream))
                .await
                .and_then(|done| done.map_err(|e| e.to_string()));
            if let Err(e) = &finished {
                if remote_size == 0 {
                    return Err(format!("FTP finalize failed: {e}"));
                }
                tracing::warn!("FTP finalize failed: {e}");
            }
            if remote_size > 0 && bytes_downloaded > remote_size {
                return Err(format!(
                    "FTP size mismatch: got {bytes_downloaded} of {remote_size} bytes"
                ));
            }
            if remote_size > 0 && bytes_downloaded < remote_size {
                let reply = finished.err().map(|e| format!(" ({e})")).unwrap_or_default();
                return Err(format!(
                    "FTP incomplete transfer: got {bytes_downloaded} of {remote_size} bytes{reply}"
                ));
            }

            let _ = control_step($read_timeout, $ftp.quit()).await;
        }
        Ok::<(), String>(())
    }};
}

async fn copy_ftp_stream_to_file<R, W>(
    data_stream: &mut R,
    file: &mut tokio::io::BufWriter<W>,
    resume_offset: u64,
    completed: &AtomicU64,
    speed: &AtomicU64,
    cancel_token: &CancellationToken,
    throttle: &Throttle,
    read_timeout: Option<Duration>,
) -> Result<u64, String>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
{
    let mut bytes_downloaded = resume_offset;
    let mut buf = vec![0u8; BUF_SIZE];
    let mut last_speed_time = Instant::now();
    let mut interval_bytes: u64 = 0;
    let mut ema = SpeedEma::new();

    let transfer_result: Result<(), String> = loop {
        if cancel_token.is_cancelled() {
            break Err("Download cancelled".to_string());
        }

        let n = tokio::select! {
            result = read_with_timeout(data_stream, &mut buf, read_timeout) => {
                match result {
                    Ok(n) => n,
                    Err(e) => break Err(format!("FTP read error: {e}")),
                }
            }
            _ = cancel_token.cancelled() => {
                break Err("Download cancelled".to_string());
            }
        };

        if n == 0 {
            break Ok(());
        }

        tokio::select! {
            _ = throttle.acquire(n) => {}
            _ = cancel_token.cancelled() => {
                break Err("Download cancelled".to_string());
            }
        }

        if let Err(e) = file.write_all(&buf[..n]).await {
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
    };

    let flush_result = file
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

fn non_transient_refusal(error: &FtpError) -> bool {
    let FtpError::UnexpectedResponse(response) = error else {
        return false;
    };
    response.body.first() != Some(&b'4')
}

fn retr_error(error: &FtpError) -> String {
    let dropped = match error {
        FtpError::ConnectionError(_) => true,
        FtpError::UnexpectedResponse(response) => response.body.first() == Some(&b'4'),
        _ => false,
    };
    if dropped {
        format!("FTP data connection failed: {error}")
    } else {
        format!("FTP RETR failed: {error}")
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn run_ftp_ftps_download(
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
        "Starting FTP{} download: host={}, path={}",
        if parsed.protocol == FtpProtocol::Ftps {
            "S"
        } else {
            ""
        },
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

    let (user, password) = match crate::engine::saved_login::for_download(options, parsed).await? {
        Some(login) => (login.user, login.password.unwrap_or_default()),
        None => (
            parsed
                .user
                .clone()
                .or_else(|| option_str(options, "ftp-user"))
                .unwrap_or_else(|| "anonymous".to_string()),
            parsed
                .password
                .clone()
                .or_else(|| option_str(options, "ftp-passwd"))
                .unwrap_or_else(|| "risuko@".to_string()),
        ),
    };

    let http_proxy = http_proxy_from_options(options)?;
    let control_proxy = proxy_for_target(http_proxy, &parsed.host, parsed.port);
    let throttle = Throttle::new(global_limiter, task_limiter);
    let read_timeout = read_timeout_from_options(options);

    let job = FtpJob {
        parsed,
        options,
        part_path: &output.part_path,
        user: &user,
        password: &password,
        control_proxy,
        total: &total,
        completed: &completed,
        speed: &speed,
        connections: &connections,
        cancel_token: &cancel_token,
        throttle: &throttle,
        read_timeout,
    };
    retry_transient(options, &cancel_token, &completed, || async {
        // the back-off can be long, and a failed attempt leaves its last speed behind
        ftp_attempt(&job)
            .await
            .inspect_err(|_| speed.store(0, Ordering::Relaxed))
    })
    .await?;

    let bytes_done = completed.load(Ordering::Relaxed);
    if total.load(Ordering::Relaxed) == 0 {
        total.store(bytes_done, Ordering::Relaxed);
    }
    speed.store(0, Ordering::Relaxed);
    connections.store(0, Ordering::Relaxed);

    crate::engine::http::verify_checksum_option(&output.part_path, options).await?;
    crate::engine::util::flush_file(&output.part_path)
        .await
        .map_err(|e| format!("Failed to flush output: {e}"))?;
    if cancel_token.is_cancelled() {
        return Err("Download cancelled".to_string());
    }

    let final_path = finalize_download(
        &output.part_path,
        &output.filename,
        dir_path,
        output.auto_rename,
    )?;
    resume_meta::delete(&output.part_path);
    tracing::info!("FTP download complete: {}", final_path.display());
    Ok(final_path)
}

struct FtpJob<'a> {
    parsed: &'a FtpUri,
    options: &'a Map<String, Value>,
    part_path: &'a Path,
    user: &'a str,
    password: &'a str,
    control_proxy: Option<risuko_http::ProxyConnector>,
    total: &'a Arc<AtomicU64>,
    completed: &'a Arc<AtomicU64>,
    speed: &'a Arc<AtomicU64>,
    connections: &'a Arc<AtomicU32>,
    cancel_token: &'a CancellationToken,
    throttle: &'a Throttle,
    read_timeout: Option<Duration>,
}

async fn ftp_attempt(job: &FtpJob<'_>) -> Result<(), String> {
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
    let (user, password) = (job.user, job.password);
    let addr = host_port(&parsed.host, parsed.port);
    let file_size = total.load(Ordering::Relaxed);
    let control_proxy = job.control_proxy.clone();
    let ipv6 = parsed.host.contains(':');

    if parsed.protocol == FtpProtocol::Ftps {
        let verify_cert = options
            .get("check-certificate")
            .and_then(json_bool)
            .unwrap_or(true);
        if !verify_cert {
            tracing::warn!(
                "FTPS certificate verification disabled (check-certificate=false) for {}",
                parsed.host
            );
        }
        let connector = super::tls::ftps_tls_connector(!verify_cert);

        if parsed.port == 990 && control_proxy.is_some() {
            return Err("FTPS implicit proxying is unsupported".to_string());
        }
        let proxy_control = if let Some(proxy) = &control_proxy {
            Some(
                proxy_bridge(proxy.clone(), parsed.host.clone(), parsed.port)
                    .await
                    .map_err(|e| format!("FTPS proxy bridge failed: {e}"))?,
            )
        } else {
            None
        };
        let mut ftp = if parsed.port == 990 {
            control_step(
                read_timeout,
                FtpClient::connect_secure_implicit(&addr, connector, &parsed.host),
            )
            .await?
            .map_err(|e| format!("FTPS implicit connect failed: {e}"))?
        } else {
            let control = match proxy_control {
                Some(bridge) => control_step(read_timeout, bridge.connect())
                    .await?
                    .map_err(|e| format!("FTPS proxy connect failed: {e}"))?,
                None => control_step(read_timeout, TcpStream::connect(&addr))
                    .await?
                    .map_err(|e| format!("FTPS explicit connect failed: {e}"))?,
            };
            let plain = control_step(read_timeout, FtpClient::connect_with_stream(control))
                .await?
                .map_err(|e| format!("FTPS explicit connect failed: {e}"))?;
            control_step(read_timeout, plain.into_secure(connector, &parsed.host))
                .await?
                .map_err(|e| format!("FTPS AUTH TLS failed: {e}"))?
        };

        ftp.set_passive_nat_workaround(true);
        if ipv6 {
            ftp.set_mode(Mode::ExtendedPassive);
        }
        if let Some(proxy) = control_proxy {
            ftp = ftp.passive_stream_builder(passive_proxy_builder(proxy, parsed.host.clone()));
        }

        control_step(read_timeout, ftp.login(user, password))
            .await?
            .map_err(|e| format!("FTP login failed: {e}"))?;

        ftp_transfer!(
            ftp,
            parsed,
            part_path,
            file_size,
            total,
            completed,
            speed,
            connections,
            cancel_token,
            throttle,
            read_timeout
        )
    } else {
        let mut ftp = if let Some(proxy) = control_proxy.clone() {
            let bridge = proxy_bridge(proxy, parsed.host.clone(), parsed.port)
                .await
                .map_err(|e| format!("FTP proxy bridge failed: {e}"))?;
            let control = control_step(read_timeout, bridge.connect())
                .await?
                .map_err(|e| format!("FTP connect failed: {e}"))?;
            control_step(read_timeout, FtpClient::connect_with_stream(control))
                .await?
                .map_err(|e| format!("FTP connect failed: {e}"))?
        } else {
            control_step(read_timeout, FtpClient::connect(&addr))
                .await?
                .map_err(|e| format!("FTP connect failed: {e}"))?
        };

        ftp.set_passive_nat_workaround(true);
        if ipv6 {
            ftp.set_mode(Mode::ExtendedPassive);
        }
        if let Some(proxy) = control_proxy {
            ftp = ftp.passive_stream_builder(passive_proxy_builder(proxy, parsed.host.clone()));
        }

        control_step(read_timeout, ftp.login(user, password))
            .await?
            .map_err(|e| format!("FTP login failed: {e}"))?;

        ftp_transfer!(
            ftp,
            parsed,
            part_path,
            file_size,
            total,
            completed,
            speed,
            connections,
            cancel_token,
            throttle,
            read_timeout
        )
    }
}

fn passive_proxy_builder(
    proxy: risuko_http::ProxyConnector,
    host: String,
) -> impl Fn(std::net::SocketAddr) -> PassiveFuture + Send + Sync + 'static {
    move |remote| {
        let proxy = proxy.clone();
        let host = host.clone();
        sync_boxed(async move {
            proxy_bridge(proxy, host, remote.port())
                .await
                .map_err(FtpError::ConnectionError)?
                .connect()
                .await
                .map_err(FtpError::ConnectionError)
        })
    }
}

pub(super) fn host_port(host: &str, port: u16) -> String {
    if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    }
}

pub(super) struct ClaimedOutput {
    pub filename: String,
    pub part_path: PathBuf,
    pub auto_rename: bool,
    _claim: PartClaim,
}

pub(super) fn part_path_for(dir_path: &Path, filename: &str) -> PathBuf {
    if filename.ends_with(PART_SUFFIX) {
        dir_path.join(filename)
    } else {
        dir_path.join(format!("{filename}{PART_SUFFIX}"))
    }
}

pub(super) async fn claim_output(
    dir_path: &Path,
    remote_path: &str,
    out: &str,
    options: &Map<String, Value>,
    cancel_token: &CancellationToken,
    adopted_filename: &risuko_util::sync::Mutex<Option<String>>,
) -> Result<ClaimedOutput, String> {
    let mut filename = output_filename(remote_path, out);
    let mut part_path = part_path_for(dir_path, &filename);
    let auto_rename = options
        .get("auto-file-renaming")
        .and_then(json_bool)
        .unwrap_or(true);
    let (claim, renamed) = claim_or_rename(
        dir_path,
        &filename,
        &part_path,
        options,
        auto_rename,
        cancel_token,
    )
    .await?;
    if let Some(renamed) = renamed {
        *adopted_filename.lock() = Some(renamed.filename.clone());
        filename = renamed.filename;
        part_path = renamed.part_path;
    }
    Ok(ClaimedOutput {
        filename,
        part_path,
        auto_rename,
        _claim: claim,
    })
}

pub(super) fn output_filename(path: &str, out: &str) -> String {
    let raw = if out.is_empty() {
        basename_from_ftp_path(path)
    } else {
        out.to_string()
    };
    crate::engine::util::safe_filename(&raw, "download")
}

pub(super) fn read_timeout_from_options(options: &Map<String, Value>) -> Option<Duration> {
    let secs = option_u64(options, "timeout").unwrap_or(60);
    (secs > 0).then(|| Duration::from_secs(secs))
}

async fn control_step<F: Future>(limit: Option<Duration>, step: F) -> Result<F::Output, String> {
    match limit {
        Some(limit) => tokio::time::timeout(limit, step)
            .await
            .map_err(|_| "FTP control timed out".to_string()),
        None => Ok(step.await),
    }
}

async fn read_with_timeout<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    buf: &mut [u8],
    timeout: Option<Duration>,
) -> io::Result<usize> {
    match timeout {
        Some(limit) => tokio::time::timeout(limit, reader.read(buf))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "read timed out"))?,
        None => reader.read(buf).await,
    }
}

pub(super) fn option_u64(options: &Map<String, Value>, key: &str) -> Option<u64> {
    match options.get(key)? {
        Value::Number(n) => n.as_u64(),
        Value::String(s) => s.trim().parse().ok(),
        _ => None,
    }
}

pub(super) fn is_transient_error(error: &str) -> bool {
    const PREFIXES: &[&str] = &[
        "FTP read error",
        "FTP connect failed",
        "FTP proxy",
        "FTP incomplete",
        "FTP size mismatch",
        "FTP control timed out",
        "FTP data connection failed",
        "FTPS explicit connect failed",
        "FTPS implicit connect failed",
        "FTPS proxy",
        "FTPS AUTH TLS failed",
        "SSH connect failed",
        "SFTP proxy connect failed",
        "SFTP read error",
        "SFTP incomplete",
    ];
    PREFIXES.iter().any(|prefix| error.starts_with(prefix))
}

pub(super) async fn retry_transient<F, Fut>(
    options: &Map<String, Value>,
    cancel_token: &CancellationToken,
    completed: &AtomicU64,
    mut attempt: F,
) -> Result<(), String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let max_tries = option_u64(options, "max-tries").unwrap_or(5);
    let retry_wait = option_u64(options, "retry-wait").filter(|&secs| secs > 0);
    let mut tries: u64 = 0;
    // a high-water mark, so a server that restarts from 0 each time still runs out of tries
    let mut furthest = completed.load(Ordering::Relaxed);
    loop {
        if cancel_token.is_cancelled() {
            return Err("Download cancelled".to_string());
        }
        let attempt_fut = attempt();
        tokio::pin!(attempt_fut);
        let outcome = tokio::select! {
            biased;
            outcome = &mut attempt_fut => outcome,
            _ = cancel_token.cancelled() => {
                match tokio::time::timeout(CANCEL_GRACE_TIMEOUT, &mut attempt_fut).await {
                    Ok(Err(error)) if !is_transient_error(&error) => return Err(error),
                    Ok(Ok(())) | Ok(Err(_)) | Err(_) => {
                        return Err("Download cancelled".to_string());
                    }
                }
            }
        };
        let error = match outcome {
            Ok(()) => {
                if cancel_token.is_cancelled() {
                    return Err("Download cancelled".to_string());
                }
                return Ok(());
            }
            Err(error) => error,
        };
        let reached = completed.load(Ordering::Relaxed);
        // a file growing on the server overshoots further each time, which is not progress
        if reached > furthest && !error.starts_with("FTP size mismatch") {
            furthest = reached;
            tries = 0;
        }
        tries += 1;
        if !is_transient_error(&error) || (max_tries != 0 && tries >= max_tries) {
            return Err(error);
        }
        if cancel_token.is_cancelled() {
            return Err("Download cancelled".to_string());
        }
        let wait = Duration::from_secs(retry_wait.unwrap_or_else(|| (1 << tries.min(5)).min(30)));
        tracing::warn!("Transfer attempt {tries} failed ({error}), retrying in {wait:?}");
        tokio::select! {
            _ = tokio::time::sleep(wait) => {}
            _ = cancel_token.cancelled() => return Err("Download cancelled".to_string()),
        }
    }
}

pub(super) fn finalize_download(
    part_path: &Path,
    filename: &str,
    dir_path: &Path,
    auto_rename: bool,
) -> Result<PathBuf, String> {
    let final_name = if let Some(stripped) = filename.strip_suffix(PART_SUFFIX) {
        stripped.to_string()
    } else {
        filename.to_string()
    };
    let final_path = if auto_rename {
        crate::engine::util::reserve_unique_path(dir_path, &final_name)?
    } else {
        dir_path.join(&final_name)
    };
    if part_path != final_path {
        if let Err(e) = fs::rename(part_path, &final_path) {
            if auto_rename {
                let _ = fs::remove_file(&final_path);
            }
            return Err(format!("Failed to rename: {e}"));
        }
    }
    Ok(final_path)
}

pub(super) fn option_str(options: &Map<String, Value>, key: &str) -> Option<String> {
    options
        .get(key)
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(|s| s.to_string())
}

fn proxy_for_target(
    proxy: Option<risuko_http::ProxyConnector>,
    host: &str,
    port: u16,
) -> Option<risuko_http::ProxyConnector> {
    proxy.filter(|connector| {
        !connector
            .no_proxy()
            .is_some_and(|bypass| bypass.matches_host_port(host, Some(port)))
    })
}

async fn proxy_bridge(
    proxy: risuko_http::ProxyConnector,
    host: String,
    port: u16,
) -> io::Result<ProxyBridge> {
    let listener = TcpListener::bind("127.0.0.1:0").await?;
    let endpoint = listener.local_addr()?;
    let token: [u8; PROXY_BRIDGE_TOKEN_LEN] = rand::rng().random();
    let (ready_tx, ready_rx) = oneshot::channel();
    tokio::spawn(async move {
        let accepted = tokio::time::timeout(PROXY_BRIDGE_ACCEPT_TIMEOUT, async {
            loop {
                let (mut local, _) = listener.accept().await?;
                let mut presented = [0u8; PROXY_BRIDGE_TOKEN_LEN];
                let token_read = tokio::time::timeout(
                    PROXY_BRIDGE_TOKEN_READ_TIMEOUT,
                    local.read_exact(&mut presented),
                )
                .await;
                if matches!(token_read, Ok(Ok(_))) && presented == token {
                    return Ok::<_, io::Error>(local);
                }
            }
        })
        .await;
        match accepted {
            Ok(Ok(mut local)) => match proxy.connect_tcp(&host, port).await {
                Ok(mut tunneled) => {
                    let _ = ready_tx.send(Ok(()));
                    let _ = tokio::io::copy_bidirectional_with_sizes(
                        &mut local,
                        &mut tunneled,
                        8 * 1024,
                        64 * 1024,
                    )
                    .await;
                }
                Err(error) => {
                    let _ = ready_tx.send(Err(io::Error::other(error.to_string())));
                }
            },
            Ok(Err(error)) => {
                let _ = ready_tx.send(Err(error));
            }
            Err(_) => {
                let _ = ready_tx.send(Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "FTP proxy bridge accept timed out",
                )));
            }
        }
    });
    Ok(ProxyBridge {
        endpoint,
        token,
        ready: ready_rx,
    })
}

pub(super) struct ProxyBridge {
    endpoint: std::net::SocketAddr,
    token: [u8; PROXY_BRIDGE_TOKEN_LEN],
    ready: oneshot::Receiver<io::Result<()>>,
}

impl ProxyBridge {
    pub(super) async fn wait_ready(self) -> io::Result<()> {
        self.ready.await.map_err(|_| {
            io::Error::new(io::ErrorKind::ConnectionAborted, "FTP proxy bridge stopped")
        })??;
        Ok(())
    }

    async fn connect(self) -> io::Result<TcpStream> {
        let mut stream = TcpStream::connect(self.endpoint).await?;
        stream.write_all(&self.token).await?;
        self.wait_ready().await?;
        Ok(stream)
    }
}

struct SyncFuture<T> {
    state: Arc<StdMutex<Option<Pin<Box<dyn Future<Output = T> + Send>>>>>,
}

impl<T> Future for SyncFuture<T> {
    type Output = T;

    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let this = self.get_mut();
        let mut state = this.state.lock().unwrap_or_else(|error| error.into_inner());
        let Some(future) = state.as_mut() else {
            panic!("polled completed proxy future");
        };
        match future.as_mut().poll(cx) {
            Poll::Ready(value) => {
                state.take();
                Poll::Ready(value)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

fn sync_boxed<T, F>(future: F) -> Pin<Box<dyn Future<Output = T> + Send + Sync>>
where
    T: Send + 'static,
    F: Future<Output = T> + Send + 'static,
{
    Box::pin(SyncFuture {
        state: Arc::new(StdMutex::new(Some(Box::pin(future)))),
    })
}

pub(super) fn basename_from_ftp_path(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(idx) if !trimmed[idx + 1..].is_empty() => trimmed[idx + 1..].to_string(),
        _ => "download".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(start_paused = true)]
    async fn another_downloads_partial_is_left_alone() {
        use crate::engine::part_claim::RESERVED_PARTS_OPTION;

        let dir = tempfile::tempdir().unwrap();
        let theirs = dir.path().join("file.bin.part");
        fs::write(&theirs, b"paused elsewhere").unwrap();
        let mut options = Map::new();
        options.insert(
            RESERVED_PARTS_OPTION.into(),
            serde_json::json!([theirs.to_string_lossy()]),
        );
        let cancel = CancellationToken::new();
        let adopted = risuko_util::sync::Mutex::new(None);

        let output = claim_output(dir.path(), "/pub/file.bin", "", &options, &cancel, &adopted)
            .await
            .unwrap();
        assert_eq!(output.filename, "file.1.bin");
        assert_eq!(output.part_path, dir.path().join("file.1.bin.part"));
        assert_eq!(adopted.lock().as_deref(), Some("file.1.bin"));
        assert_eq!(fs::read(&theirs).unwrap(), b"paused elsewhere");

        options.insert("auto-file-renaming".into(), Value::Bool(false));
        assert!(
            claim_output(dir.path(), "/pub/file.bin", "", &options, &cancel, &adopted)
                .await
                .is_err()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_downloads_own_partial_is_resumed_and_a_second_writer_is_renamed() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("file.bin.part"), b"mine").unwrap();
        let cancel = CancellationToken::new();
        let adopted = risuko_util::sync::Mutex::new(None);
        let none = Map::new();

        let first = claim_output(dir.path(), "/pub/file.bin", "", &none, &cancel, &adopted)
            .await
            .unwrap();
        assert_eq!(first.filename, "file.bin");
        assert!(first.auto_rename);
        assert_eq!(*adopted.lock(), None);

        let second = claim_output(dir.path(), "/pub/file.bin", "", &none, &cancel, &adopted)
            .await
            .unwrap();
        assert_eq!(second.filename, "file.1.bin");
        drop(first);
        let named = claim_output(
            dir.path(),
            "/pub/file.bin",
            "kept.iso",
            &none,
            &cancel,
            &adopted,
        )
        .await
        .unwrap();
        assert_eq!(named.part_path, dir.path().join("kept.iso.part"));
    }

    #[test]
    fn host_port_brackets_ipv6_literals() {
        assert_eq!(host_port("example.com", 21), "example.com:21");
        assert_eq!(host_port("2001:db8::1", 21), "[2001:db8::1]:21");
    }

    #[test]
    fn output_filename_is_a_single_safe_component() {
        let name = output_filename("/x/..\\..\\evil:name.exe", "");
        assert!(!name.contains(['\\', '/', ':']), "{name}");
        assert_eq!(output_filename("/a/b/file.bin", ""), "file.bin");
        assert_eq!(output_filename("/a/b/file.bin", "../x/y.bin"), "_x_y.bin");
        assert_eq!(output_filename("/a/CON", ""), "download");
    }

    #[test]
    fn finalize_never_overwrites_existing_output() {
        let dir = std::env::temp_dir().join(format!("risuko-ftp-fin-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("a.bin"), b"old").unwrap();
        fs::write(dir.join("a.bin.part"), b"new").unwrap();
        let out = finalize_download(&dir.join("a.bin.part"), "a.bin", &dir, true).unwrap();
        assert_eq!(out, dir.join("a.1.bin"));
        assert_eq!(fs::read(dir.join("a.bin")).unwrap(), b"old");
        assert_eq!(fs::read(&out).unwrap(), b"new");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn only_connection_errors_are_retried() {
        assert!(is_transient_error("FTP read error: reset"));
        assert!(!is_transient_error("FTP login failed: 530"));
        assert!(!is_transient_error("Download cancelled"));
    }

    #[test]
    fn only_non_transient_refusals_restart_a_resumed_retr() {
        use super::super::client::Response;
        let reply = |code: u16, line: &str| {
            FtpError::UnexpectedResponse(Response::new(code, line.as_bytes().to_vec()))
        };
        assert!(non_transient_refusal(&reply(
            502,
            "502 REST not implemented\r\n"
        )));
        assert!(non_transient_refusal(&reply(
            554,
            "554 Invalid REST parameter\r\n"
        )));
        assert!(non_transient_refusal(&reply(
            550,
            "550 Restart not allowed\r\n"
        )));
        assert!(non_transient_refusal(&reply(200, "200 REST ignored\r\n")));
        assert!(!non_transient_refusal(&reply(
            425,
            "425 Can't open data connection\r\n"
        )));
        assert!(!non_transient_refusal(&reply(421, "421 Timeout\r\n")));
        assert!(!non_transient_refusal(&FtpError::ConnectionError(
            io::Error::from(io::ErrorKind::ConnectionReset)
        )));
        assert!(!non_transient_refusal(&FtpError::BadResponse));
    }

    #[tokio::test]
    async fn retry_transient_stops_on_fatal_and_exhausts_tries() {
        let mut options = Map::new();
        options.insert("max-tries".into(), Value::from(2));
        let token = CancellationToken::new();
        let calls = std::sync::atomic::AtomicU32::new(0);
        let result = retry_transient(&options, &token, &AtomicU64::new(0), || {
            calls.fetch_add(1, Ordering::Relaxed);
            async { Err("FTP login failed: 530".to_string()) }
        })
        .await;
        assert!(result.is_err());
        assert_eq!(calls.load(Ordering::Relaxed), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn progress_resets_the_retry_budget() {
        let mut options = Map::new();
        options.insert("max-tries".into(), Value::from(2));
        let completed = AtomicU64::new(0);
        let calls = AtomicU32::new(0);
        let result = retry_transient(&options, &CancellationToken::new(), &completed, || {
            let call = calls.fetch_add(1, Ordering::Relaxed) + 1;
            completed.store(u64::from(call.min(6)), Ordering::Relaxed);
            async move {
                if call < 6 {
                    Err("FTP read error: reset".to_string())
                } else {
                    Ok(())
                }
            }
        })
        .await;
        assert_eq!(result, Ok(()));
        assert_eq!(calls.load(Ordering::Relaxed), 6);
    }

    #[tokio::test(start_paused = true)]
    async fn a_restart_from_zero_that_gets_no_further_runs_out_of_tries() {
        let completed = AtomicU64::new(0);
        let calls = AtomicU32::new(0);
        let started = tokio::time::Instant::now();
        let result = retry_transient(&Map::new(), &CancellationToken::new(), &completed, || {
            calls.fetch_add(1, Ordering::Relaxed);
            completed.store(100, Ordering::Relaxed);
            async { Err("FTP read error: reset".to_string()) }
        })
        .await;
        assert!(result.is_err());
        assert_eq!(calls.load(Ordering::Relaxed), 5);
        assert_eq!(started.elapsed().as_secs(), 2 + 4 + 8 + 16);
    }

    #[tokio::test(start_paused = true)]
    async fn an_explicit_retry_wait_is_used_as_given() {
        let mut options = Map::new();
        options.insert("retry-wait".into(), Value::from(3));
        options.insert("max-tries".into(), Value::from(3));
        let started = tokio::time::Instant::now();
        let result = retry_transient(
            &options,
            &CancellationToken::new(),
            &AtomicU64::new(0),
            || async { Err("FTP read error: reset".to_string()) },
        )
        .await;
        assert!(result.is_err());
        assert_eq!(started.elapsed().as_secs(), 3 + 3);
    }

    #[test]
    fn a_dropped_data_connection_is_retried_but_a_refusal_is_not() {
        use super::super::client::Response;
        let reply = |code: u16| {
            FtpError::UnexpectedResponse(Response::new(code, format!("{code} no").into_bytes()))
        };
        let reset = FtpError::ConnectionError(io::Error::from(io::ErrorKind::ConnectionReset));
        assert!(is_transient_error(&retr_error(&reset)));
        assert!(is_transient_error(&retr_error(&reply(425))));
        assert!(!is_transient_error(&retr_error(&reply(550))));
        assert!(!is_transient_error(&retr_error(&FtpError::BadResponse)));
        assert!(!is_transient_error(&retr_error(&FtpError::InvalidAddress(
            "bad path".into()
        ))));
    }

    async fn flaky_ftp_server(listener: TcpListener, body: &'static [u8], growing: bool) {
        use tokio::io::{AsyncBufReadExt, BufReader};

        for session in 0..=u32::MAX {
            let (socket, _) = listener.accept().await.unwrap();
            let (reader, mut writer) = socket.into_split();
            let mut lines = BufReader::new(reader).lines();
            let mut data_listener = None;
            let mut offset = 0;
            writer.write_all(b"220 ready\r\n").await.unwrap();
            while let Ok(Some(line)) = lines.next_line().await {
                let (command, argument) = line.split_once(' ').unwrap_or((&line, ""));
                let reply = match command {
                    "USER" => "331 password please".to_string(),
                    "PASS" => "230 in".to_string(),
                    "TYPE" => "200 binary".to_string(),
                    "SIZE" if growing => format!("213 {}", session + 1),
                    "SIZE" => format!("213 {}", body.len()),
                    "REST" => {
                        offset = argument.parse().unwrap();
                        "350 restarting".to_string()
                    }
                    "PASV" => {
                        let data = TcpListener::bind("127.0.0.1:0").await.unwrap();
                        let port = data.local_addr().unwrap().port();
                        data_listener = Some(data);
                        format!("227 (127,0,0,1,{},{})", port >> 8, port & 255)
                    }
                    "RETR" if session == 0 && !growing => "425 no data connection".to_string(),
                    "RETR" => {
                        let (mut data, _) = data_listener.take().unwrap().accept().await.unwrap();
                        writer.write_all(b"150 sending\r\n").await.unwrap();
                        let (end, done) = if growing {
                            (session as usize + 2, "226 done")
                        } else if session == 1 {
                            (body.len() / 2, "426 transfer aborted")
                        } else {
                            (body.len(), "226 done")
                        };
                        data.write_all(&body[offset..end]).await.unwrap();
                        drop(data);
                        done.to_string()
                    }
                    "QUIT" => "221 bye".to_string(),
                    _ => "550 no".to_string(),
                };
                writer
                    .write_all(format!("{reply}\r\n").as_bytes())
                    .await
                    .unwrap();
            }
        }
    }

    #[tokio::test]
    async fn an_interrupted_download_resumes_by_itself() {
        const BODY: &[u8] = b"0123456789abcdefghij";
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(flaky_ftp_server(listener, BODY, false));
        let parsed =
            super::super::parse_ftp_uri(&format!("ftp://127.0.0.1:{port}/file.bin")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let speed = Arc::new(AtomicU64::new(999));
        let download = |max_tries: u64| {
            let mut options = Map::new();
            options.insert("retry-wait".into(), Value::from(1));
            options.insert("max-tries".into(), Value::from(max_tries));
            let speed = Arc::clone(&speed);
            let parsed = &parsed;
            let dir = dir.path().to_str().unwrap();
            async move {
                let counter = || Arc::new(AtomicU64::new(0));
                run_ftp_ftps_download(
                    parsed,
                    dir,
                    "",
                    &options,
                    counter(),
                    counter(),
                    speed,
                    Arc::new(AtomicU32::new(0)),
                    CancellationToken::new(),
                    Arc::new(SpeedLimiter::new(0)),
                    Arc::new(SpeedLimiter::new(0)),
                    Arc::new(risuko_util::sync::Mutex::new(None)),
                )
                .await
            }
        };

        assert!(download(1).await.is_err());
        assert_eq!(speed.load(Ordering::Relaxed), 0);

        let path = tokio::time::timeout(Duration::from_secs(20), download(5))
            .await
            .expect("download hung")
            .unwrap();

        assert_eq!(fs::read(path).unwrap(), BODY);
        server.abort();
    }

    #[tokio::test]
    async fn a_file_that_grows_on_every_attempt_runs_out_of_tries() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(flaky_ftp_server(listener, &[0; 4096], true));
        let parsed =
            super::super::parse_ftp_uri(&format!("ftp://127.0.0.1:{port}/file.log")).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let mut options = Map::new();
        options.insert("retry-wait".into(), Value::from(1));
        options.insert("max-tries".into(), Value::from(3));
        let counter = || Arc::new(AtomicU64::new(0));

        let result = tokio::time::timeout(
            Duration::from_secs(20),
            run_ftp_ftps_download(
                &parsed,
                dir.path().to_str().unwrap(),
                "",
                &options,
                counter(),
                counter(),
                counter(),
                Arc::new(AtomicU32::new(0)),
                CancellationToken::new(),
                Arc::new(SpeedLimiter::new(0)),
                Arc::new(SpeedLimiter::new(0)),
                Arc::new(risuko_util::sync::Mutex::new(None)),
            ),
        )
        .await
        .expect("the same file was downloaded over and over");

        assert!(result.is_err());
        server.abort();
    }

    #[tokio::test]
    async fn cancelling_interrupts_an_attempt_that_never_answers() {
        let options = Map::new();
        let token = CancellationToken::new();
        let canceller = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(20)).await;
            canceller.cancel();
        });
        let result = tokio::time::timeout(
            Duration::from_secs(2),
            retry_transient(
                &options,
                &token,
                &AtomicU64::new(0),
                std::future::pending::<Result<(), String>>,
            ),
        )
        .await
        .expect("a cancelled attempt kept running");
        assert_eq!(result, Err("Download cancelled".to_string()));
    }

    #[tokio::test]
    async fn a_control_step_times_out() {
        let error = control_step(
            Some(Duration::from_millis(20)),
            std::future::pending::<()>(),
        )
        .await
        .unwrap_err();
        assert_eq!(error, "FTP control timed out");
        assert!(is_transient_error(&error));
    }

    #[tokio::test]
    async fn a_control_step_without_a_limit_passes_through() {
        assert_eq!(control_step(None, async { 7 }).await, Ok(7));
    }

    #[test]
    fn bypassed_target_does_not_use_http_proxy() {
        let proxy = risuko_http::ProxyConnector::from_proxy(
            risuko_http::Proxy::all("http://127.0.0.1:8080").unwrap(),
        )
        .with_no_proxy(risuko_http::NoProxy::parse("bypass.example"));

        assert!(proxy_for_target(Some(proxy.clone()), "bypass.example", 990).is_none());
        assert!(proxy_for_target(Some(proxy), "proxy.example", 990).is_some());

        let port_qualified = risuko_http::ProxyConnector::from_proxy(
            risuko_http::Proxy::all("http://127.0.0.1:8080").unwrap(),
        )
        .with_no_proxy(risuko_http::NoProxy::parse("bypass.example:21"));
        assert!(proxy_for_target(Some(port_qualified.clone()), "bypass.example", 21).is_none());
        assert!(proxy_for_target(Some(port_qualified), "bypass.example", 50000).is_some());
    }

    #[tokio::test]
    async fn stalled_bridge_client_does_not_block_authenticated_client() {
        let upstream = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_addr = upstream.local_addr().unwrap();
        let bridge = proxy_bridge(
            risuko_http::ProxyConnector::direct(),
            upstream_addr.ip().to_string(),
            upstream_addr.port(),
        )
        .await
        .unwrap();

        let stalled = TcpStream::connect(bridge.endpoint).await.unwrap();
        let bridged = tokio::time::timeout(std::time::Duration::from_secs(3), bridge.connect())
            .await
            .expect("stalled client blocked the bridge")
            .unwrap();
        let _upstream_connection =
            tokio::time::timeout(std::time::Duration::from_secs(1), upstream.accept())
                .await
                .expect("authenticated bridge client did not reach upstream")
                .unwrap();

        drop(bridged);
        drop(stalled);
    }

    struct ChunkThenActionReader {
        first_chunk: Option<Vec<u8>>,
        action: ChunkAfterAction,
    }

    enum ChunkAfterAction {
        Error(io::ErrorKind),
        Cancel(CancellationToken),
    }

    impl tokio::io::AsyncRead for ChunkThenActionReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if let Some(chunk) = self.first_chunk.take() {
                buf.put_slice(&chunk);
                return Poll::Ready(Ok(()));
            }
            match &self.action {
                ChunkAfterAction::Error(kind) => Poll::Ready(Err(io::Error::from(*kind))),
                ChunkAfterAction::Cancel(token) => {
                    token.cancel();
                    Poll::Pending
                }
            }
        }
    }

    struct FailingFlushWriter;

    impl tokio::io::AsyncWrite for FailingFlushWriter {
        fn poll_write(
            self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            _buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            Poll::Ready(Err(io::Error::other("disk full")))
        }

        fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Err(io::Error::other("disk full")))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn copy_ftp_stream_flushes_buffered_bytes_on_read_error() {
        let dir = tempfile::tempdir().unwrap();
        let part_path = dir.path().join("file.bin.part");
        let raw = tokio::fs::File::create(&part_path).await.unwrap();
        let mut file = tokio::io::BufWriter::with_capacity(WRITE_BUF_SIZE, raw);
        let mut reader = ChunkThenActionReader {
            first_chunk: Some(b"hello buffered ftp".to_vec()),
            action: ChunkAfterAction::Error(io::ErrorKind::ConnectionReset),
        };
        let completed = AtomicU64::new(0);
        let speed = AtomicU64::new(0);
        let cancel = CancellationToken::new();
        let throttle = Throttle::new(
            Arc::new(SpeedLimiter::new(0)),
            Arc::new(SpeedLimiter::new(0)),
        );

        let err = copy_ftp_stream_to_file(
            &mut reader,
            &mut file,
            0,
            &completed,
            &speed,
            &cancel,
            &throttle,
            None,
        )
        .await
        .unwrap_err();
        drop(file);

        assert!(err.starts_with("FTP read error:"), "{err}");
        assert_eq!(completed.load(Ordering::Relaxed), 18);
        assert_eq!(fs::read(&part_path).unwrap(), b"hello buffered ftp");
    }

    #[tokio::test]
    async fn copy_ftp_stream_flushes_buffered_bytes_on_cancel() {
        let dir = tempfile::tempdir().unwrap();
        let part_path = dir.path().join("file.bin.part");
        let raw = tokio::fs::File::create(&part_path).await.unwrap();
        let mut file = tokio::io::BufWriter::with_capacity(WRITE_BUF_SIZE, raw);
        let cancel = CancellationToken::new();
        let mut reader = ChunkThenActionReader {
            first_chunk: Some(b"partial before cancel".to_vec()),
            action: ChunkAfterAction::Cancel(cancel.clone()),
        };
        let completed = AtomicU64::new(0);
        let speed = AtomicU64::new(0);
        let throttle = Throttle::new(
            Arc::new(SpeedLimiter::new(0)),
            Arc::new(SpeedLimiter::new(0)),
        );

        let err = copy_ftp_stream_to_file(
            &mut reader,
            &mut file,
            0,
            &completed,
            &speed,
            &cancel,
            &throttle,
            None,
        )
        .await
        .unwrap_err();
        drop(file);

        assert_eq!(err, "Download cancelled");
        assert_eq!(completed.load(Ordering::Relaxed), 21);
        assert_eq!(fs::read(&part_path).unwrap(), b"partial before cancel");
    }

    #[tokio::test]
    async fn copy_ftp_stream_propagates_flush_failure_on_error_and_cancel() {
        let cancel = CancellationToken::new();
        let completed = AtomicU64::new(0);
        let speed = AtomicU64::new(0);
        let throttle = Throttle::new(
            Arc::new(SpeedLimiter::new(0)),
            Arc::new(SpeedLimiter::new(0)),
        );

        let mut writer = tokio::io::BufWriter::with_capacity(WRITE_BUF_SIZE, FailingFlushWriter);
        let mut reader = ChunkThenActionReader {
            first_chunk: Some(b"buffered".to_vec()),
            action: ChunkAfterAction::Error(io::ErrorKind::ConnectionReset),
        };
        let err = copy_ftp_stream_to_file(
            &mut reader,
            &mut writer,
            0,
            &completed,
            &speed,
            &cancel,
            &throttle,
            None,
        )
        .await
        .unwrap_err();
        assert!(err.starts_with("Failed to flush:"), "{err}");

        let mut writer = tokio::io::BufWriter::with_capacity(WRITE_BUF_SIZE, FailingFlushWriter);
        let mut reader = ChunkThenActionReader {
            first_chunk: Some(b"buffered".to_vec()),
            action: ChunkAfterAction::Cancel(cancel.clone()),
        };
        let err = copy_ftp_stream_to_file(
            &mut reader,
            &mut writer,
            0,
            &completed,
            &speed,
            &cancel,
            &throttle,
            None,
        )
        .await
        .unwrap_err();
        assert!(err.starts_with("Failed to flush:"), "{err}");
    }

    #[tokio::test]
    async fn retry_transient_lets_cancelled_attempt_flush_before_returning() {
        let dir = tempfile::tempdir().unwrap();
        let part_path = dir.path().join("flushed.part");
        let options = Map::new();
        let token = CancellationToken::new();
        let throttle = Throttle::new(
            Arc::new(SpeedLimiter::new(0)),
            Arc::new(SpeedLimiter::new(0)),
        );
        let completed = AtomicU64::new(0);
        let speed = AtomicU64::new(0);

        let result = retry_transient(&options, &token, &AtomicU64::new(0), || {
            let part_path = part_path.clone();
            let token = token.clone();
            let throttle = &throttle;
            let completed = &completed;
            let speed = &speed;
            async move {
                let raw = tokio::fs::File::create(&part_path).await.unwrap();
                let mut file = tokio::io::BufWriter::with_capacity(WRITE_BUF_SIZE, raw);
                let mut reader = ChunkThenActionReader {
                    first_chunk: Some(b"graceful flush".to_vec()),
                    action: ChunkAfterAction::Cancel(token.clone()),
                };
                copy_ftp_stream_to_file(
                    &mut reader,
                    &mut file,
                    0,
                    completed,
                    speed,
                    &token,
                    throttle,
                    None,
                )
                .await
                .map(|_| ())
            }
        })
        .await;

        assert_eq!(result, Err("Download cancelled".to_string()));
        assert_eq!(fs::read(&part_path).unwrap(), b"graceful flush");
    }

    #[tokio::test(start_paused = true)]
    async fn retry_transient_returns_cancelled_when_attempt_finishes_ok_during_cancel_grace() {
        let options = Map::new();
        let token = CancellationToken::new();
        let (started_tx, started_rx) = oneshot::channel();
        let (finish_tx, finish_rx) = oneshot::channel();
        let started_tx = StdMutex::new(Some(started_tx));
        let finish_rx = StdMutex::new(Some(finish_rx));
        let finished_during_grace = Arc::new(std::sync::atomic::AtomicBool::new(false));

        let canceller = token.clone();
        let driver = tokio::spawn(async move {
            started_rx.await.unwrap();
            canceller.cancel();
            tokio::time::sleep(Duration::from_millis(20)).await;
            let _ = finish_tx.send(());
        });

        let flag = Arc::clone(&finished_during_grace);
        let result = retry_transient(&options, &token, &AtomicU64::new(0), || {
            let started_tx = started_tx.lock().unwrap().take();
            let finish_rx = finish_rx.lock().unwrap().take();
            let flag = Arc::clone(&flag);
            async move {
                if let Some(tx) = started_tx {
                    let _ = tx.send(());
                }
                if let Some(rx) = finish_rx {
                    let _ = rx.await;
                }
                flag.store(true, Ordering::SeqCst);
                Ok(())
            }
        })
        .await;
        driver.await.unwrap();

        assert!(finished_during_grace.load(Ordering::SeqCst));
        assert_eq!(result, Err("Download cancelled".to_string()));
    }

    struct MultiChunkReader {
        chunks: std::collections::VecDeque<&'static [u8]>,
    }

    impl tokio::io::AsyncRead for MultiChunkReader {
        fn poll_read(
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &mut tokio::io::ReadBuf<'_>,
        ) -> Poll<io::Result<()>> {
            if let Some(chunk) = self.chunks.pop_front() {
                buf.put_slice(chunk);
            }
            Poll::Ready(Ok(()))
        }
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
            mut self: Pin<&mut Self>,
            _cx: &mut Context<'_>,
            buf: &[u8],
        ) -> Poll<io::Result<usize>> {
            self.write_calls += 1;
            if self.write_calls == 1 {
                // Simulate a deferred async write failure: batch 1 is reported as
                // accepted now, not persisted, and surfaces its error on the next write
                self.fail_next_write = true;
                return Poll::Ready(Ok(buf.len()));
            }
            if self.fail_next_write {
                self.fail_next_write = false;
                return Poll::Ready(Err(io::Error::other("disk full")));
            }
            self.written.extend_from_slice(buf);
            Poll::Ready(Ok(buf.len()))
        }

        fn poll_flush(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            self.flush_calls += 1;
            Poll::Ready(Ok(()))
        }

        fn poll_shutdown(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
            Poll::Ready(Ok(()))
        }
    }

    #[tokio::test]
    async fn copy_ftp_stream_does_not_flush_newer_bytes_after_write_error() {
        let mut reader = MultiChunkReader {
            chunks: std::collections::VecDeque::from([
                &b"0123456789"[..],
                &b"abcdefghij"[..],
                &b"klmnopqrst"[..],
            ]),
        };
        let mut writer =
            tokio::io::BufWriter::with_capacity(16, DeferredWriteErrorWriter::default());
        let completed = AtomicU64::new(0);
        let speed = AtomicU64::new(0);
        let cancel = CancellationToken::new();
        let throttle = Throttle::new(
            Arc::new(SpeedLimiter::new(0)),
            Arc::new(SpeedLimiter::new(0)),
        );

        let err = copy_ftp_stream_to_file(
            &mut reader,
            &mut writer,
            0,
            &completed,
            &speed,
            &cancel,
            &throttle,
            None,
        )
        .await
        .unwrap_err();

        assert_eq!(err, "Failed to write: disk full");
        let inner = writer.into_inner();
        assert_eq!(inner.write_calls, 2);
        assert_eq!(inner.flush_calls, 0);
        assert!(
            inner.written.is_empty(),
            "newer buffered bytes must not be flushed after a write error"
        );
    }
}
