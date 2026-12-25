use super::util::is_cross_device_error;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicU8, AtomicUsize, Ordering};
use std::sync::Arc;

use bytes::Bytes;
use futures_util::StreamExt;
use risuko_http::header::{
    HeaderMap, HeaderName, HeaderValue, ACCEPT_ENCODING, ACCEPT_RANGES, CONTENT_ENCODING,
    CONTENT_LENGTH, CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_MATCH, IF_RANGE, IF_UNMODIFIED_SINCE,
    LAST_MODIFIED, RANGE, TRANSFER_ENCODING,
};
use risuko_http::Client;
use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::options::json_bool;
use super::resume_meta::{self, ResumeMeta};
use super::speed_limiter::{parse_speed_limit, SpeedEma, SpeedLimiter, MIN_EMA_SAMPLE_SECS};
use super::task::{MirrorStat, MirrorState};
use risuko_bt::limiter::{tightest, Throttle};

mod client;
mod finish;
mod multi;
mod pieces;
mod probe;
mod sidecar;
mod stream;
#[cfg(test)]
mod test_support;
mod verify;

use super::CHUNK_META_SUFFIX;
use super::{cookie_store, falloc, hasher, netrc, uri_selector, util};

use client::*;
use finish::*;
use multi::*;
use pieces::*;
use probe::*;
use sidecar::*;
use stream::*;
#[cfg(test)]
use test_support::*;
use verify::*;

pub(crate) use client::{
    apply_netrc_auth, apply_netrc_auth_with, build_headers, load_cookie_jar, COOKIE_HOST_OPTION,
    COOKIE_HTTP_OPTION, COOKIE_MIRRORS_OPTION,
};
pub(super) use client::{headers_for_uri, static_headers_for_uri};
pub use client::{ClientCache, CLOUDFLARE_MARKER};
pub use finish::relocate_partial;
pub(super) use finish::{relocate_file_pair, sync_directory};
pub use pieces::MirrorTracker;
pub(crate) use probe::initial_part_path;
pub use probe::{filename_from_content_disposition, infer_filename_from_uri, sanitize_filename};
pub(super) use stream::spawn_speed_tracker;
pub(crate) use verify::verify_checksum_option;

pub(super) const PART_SUFFIX: &str = ".part";
const DEFAULT_MIN_SPLIT_SIZE: u64 = 1024 * 1024;
const CHUNK_MAX_RETRIES: u32 = 5;
pub const PIECE_SIZE: u64 = 1024 * 1024;
const META_VERSION: u32 = 2;
const MAX_PIECE_SIZE: u64 = 16 * 1024 * 1024;
const MAX_MULTI_CHUNK_LENGTH: u64 = MAX_PIECE_SIZE << 20;
pub(super) const MAX_FILENAME_BYTES: usize = 255 - PART_SUFFIX.len() - CHUNK_META_SUFFIX.len() - 8;
const META_SAVE_INTERVAL: std::time::Duration = std::time::Duration::from_secs(10);
const PARTIAL_ERROR_BACKOFF_STEP: std::time::Duration = std::time::Duration::from_millis(50);
const PARTIAL_ERROR_BACKOFF_MAX: std::time::Duration = std::time::Duration::from_millis(250);
const RECLAIM_MIN_AGE: std::time::Duration = std::time::Duration::from_secs(2);
const RECLAIM_CHECK_INTERVAL: std::time::Duration = std::time::Duration::from_millis(500);
const RECLAIM_RECONNECT_SECS: f64 = 1.0;
const RECLAIM_STALL: std::time::Duration = std::time::Duration::from_secs(5);
const RECLAIM_RECHECK: std::time::Duration = std::time::Duration::from_secs(15);
const RECLAIM_RATE_WINDOW: std::time::Duration = std::time::Duration::from_secs(3);
const SMALL_PART_LEN: u64 = 64 * 1024;
const PROBE_QUICK_FAILURE: std::time::Duration = std::time::Duration::from_secs(5);
const MAX_SHARED_CLIENTS: usize = 8;
const VERIFY_CANCELLED: &str = "Download cancelled";
const STALE_PART_REMOVED: &str = "stale partial file removed";
const NO_PIECE_RECORD: &str = "cannot save which pieces are done";

const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 60;
const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 60;
const DEFAULT_NZB_BODY_TIMEOUT_SECS: u64 = 30;
const DEFAULT_LOWEST_SPEED_TIMEOUT_SECS: u64 = 30;

pub async fn fetch_for_metalink_probe(
    uri: &str,
    options: &Map<String, Value>,
) -> Result<Vec<u8>, String> {
    const CAP: u64 = 4 * 1024 * 1024;
    const PROBE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
    tokio::time::timeout(
        PROBE_TIMEOUT,
        fetch_capped(uri, options, CAP, "metalink probe", PROBE_TIMEOUT),
    )
    .await
    .map_err(|_| "metalink probe timed out".to_string())?
}

pub async fn fetch_for_nzb(uri: &str, options: &Map<String, Value>) -> Result<Vec<u8>, String> {
    const CAP: u64 = 16 * 1024 * 1024;
    let body_timeout = parse_duration_secs_option(
        options.get("nzb-body-timeout"),
        DEFAULT_NZB_BODY_TIMEOUT_SECS,
    );
    fetch_capped(uri, options, CAP, "NZB URL", body_timeout).await
}

async fn fetch_capped(
    uri: &str,
    options: &Map<String, Value>,
    cap: u64,
    what: &str,
    body_timeout: std::time::Duration,
) -> Result<Vec<u8>, String> {
    let client = build_client(options, true, false, load_cookie_jar(options))?;
    let mut headers = build_headers(options);
    apply_netrc_auth(&mut headers, uri, options);
    let header_timeout =
        parse_duration_secs_option(options.get("connect-timeout"), DEFAULT_CONNECT_TIMEOUT_SECS);
    let response = tokio::time::timeout(header_timeout, client.get(uri).headers(headers).send())
        .await
        .map_err(|_| format!("{what} response timed out"))?
        .map_err(|e| format!("{what} fetch failed: {e}"))?
        .error_for_status()
        .map_err(|e| format!("{what} returned an error: {e}"))?;

    if response.content_length().is_some_and(|length| length > cap) {
        return Err(format!("{what} payload too large"));
    }

    let mut bytes = Vec::with_capacity(response.content_length().unwrap_or(0).min(cap) as usize);
    let mut stream = response.bytes_stream();
    let mut total = 0u64;
    loop {
        let item = tokio::time::timeout(body_timeout, stream.next())
            .await
            .map_err(|_| format!("{what} response body timed out"))?;
        let Some(item) = item else { break };
        let chunk = item.map_err(|e| format!("{what} body read failed: {e}"))?;
        total = total.saturating_add(chunk.len() as u64);
        if total > cap {
            return Err(format!("{what} payload too large"));
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[allow(clippy::too_many_arguments)]
pub async fn run_http_download_multi(
    uris: &[String],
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
    chunk_completed: Vec<Arc<AtomicU64>>,
    adopted_filename: Arc<risuko_util::sync::Mutex<Option<String>>>,
) -> Result<PathBuf, String> {
    let tracker = MirrorTracker::default();
    let clients = ClientCache::default();
    run_http_download_tracked(
        uris,
        dir,
        out,
        options,
        total,
        completed,
        speed,
        connections,
        cancel_token,
        global_limiter,
        task_limiter,
        chunk_completed,
        adopted_filename,
        &tracker,
        &clients,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn run_http_download_tracked(
    uris: &[String],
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
    chunk_completed: Vec<Arc<AtomicU64>>,
    adopted_filename: Arc<risuko_util::sync::Mutex<Option<String>>>,
    tracker: &MirrorTracker,
    clients: &ClientCache,
) -> Result<PathBuf, String> {
    if uris.is_empty() {
        return Err("no URIs provided".to_string());
    }
    let throttle = Throttle::new(global_limiter, task_limiter);
    let strategy = super::uri_selector::strategy_from_options(options);
    let mut stats = super::uri_selector::ServerStats::default();
    let mut tried: Vec<usize> = Vec::new();
    let mut last_err: Option<String> = None;
    let mut left_early: Vec<usize> = Vec::new();
    let mut begun_filename: Option<String> = None;

    loop {
        let picked = super::uri_selector::pick(strategy, uris, &stats, &tried);
        let second_pass = picked.is_none();
        let idx = match picked {
            Some(i) => {
                tried.push(i);
                i
            }
            None if !left_early.is_empty() => left_early.remove(0),
            None => {
                return Err(last_err.unwrap_or_else(|| {
                    "all mirrors exhausted with no successful download".to_string()
                }))
            }
        };
        let has_fallback =
            !second_pass && super::uri_selector::pick(strategy, uris, &stats, &tried).is_some();
        let gave_up_early = AtomicBool::new(false);
        // Mirrors still waiting for their turn must not sit through this one's long back-off
        let last_in_line = !has_fallback && left_early.is_empty();
        let uri = &uris[idx];
        if uris.len() > 1 {
            tracing::info!(
                "Mirror {}/{}: {}",
                tried.len(),
                uris.len(),
                super::uri_selector::host_of(uri)
            );
        }

        // The next mirror goes on with the partial file of an earlier one
        let begun = adopted_filename
            .lock()
            .clone()
            .or_else(|| begun_filename.clone())
            .filter(|name| {
                let part = part_file_path(Path::new(dir), name);
                fs::metadata(part).is_ok_and(|part| part.len() > 0)
            });

        let attempt_token = cancel_token.child_token();
        let result = run_single_uri_download(
            uri,
            uris,
            dir,
            begun.as_deref().unwrap_or(out),
            options,
            total.clone(),
            completed.clone(),
            speed.clone(),
            connections.clone(),
            attempt_token,
            throttle.clone(),
            chunk_completed.clone(),
            adopted_filename.clone(),
            &mut begun_filename,
            false,
            tracker,
            clients,
            has_fallback.then_some(&gave_up_early),
            last_in_line,
        )
        .await;

        match result {
            Ok(path) => return Ok(path),
            Err(e) => {
                if cancel_token.is_cancelled() {
                    return Err(e);
                }
                stats.record_failure(&super::uri_selector::host_of(uri));
                tracing::warn!("Mirror {} failed: {e}", super::uri_selector::host_of(uri));
                if gave_up_early.load(Ordering::Relaxed) {
                    left_early.push(idx);
                }
                if !second_pass {
                    last_err = Some(e);
                }
                // The progress stays: without it the partial file counts as unused and is overwritten
                speed.store(0, Ordering::Relaxed);
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_single_uri_download(
    uri: &str,
    all_uris: &[String],
    dir: &str,
    out: &str,
    options: &Map<String, Value>,
    total: Arc<AtomicU64>,
    completed: Arc<AtomicU64>,
    speed: Arc<AtomicU64>,
    connections: Arc<AtomicU32>,
    cancel_token: CancellationToken,
    throttle: Throttle,
    chunk_completed: Vec<Arc<AtomicU64>>,
    adopted_filename: Arc<risuko_util::sync::Mutex<Option<String>>>,
    begun_filename: &mut Option<String>,
    is_stale_retry: bool,
    tracker: &MirrorTracker,
    clients: &ClientCache,
    fallback: Option<&AtomicBool>,
    last_in_line: bool,
) -> Result<PathBuf, String> {
    tracing::info!(
        "Starting download: uri={}, dir={dir}, out={out}",
        super::util::redact_url(uri)
    );
    let dir_path = Path::new(dir);
    fs::create_dir_all(dir_path).map_err(|e| format!("Failed to create dir: {e}"))?;

    let out_was_empty = out.is_empty();
    let mut filename = if out_was_empty {
        infer_filename_from_uri(uri)
    } else {
        out.to_string()
    };
    filename = sanitize_filename(&filename);

    let url_inferred = sanitize_filename(&infer_filename_from_uri(uri));
    let url_inferred_part = format!("{url_inferred}{PART_SUFFIX}");
    let filename_was_url_derived = out_was_empty
        || filename == url_inferred
        || filename == url_inferred_part
        || filename.trim_end_matches(PART_SUFFIX) == url_inferred
        || is_placeholder_download_name(&filename)
        || is_placeholder_download_name(filename.trim_end_matches(PART_SUFFIX));

    let part_name = if filename.ends_with(PART_SUFFIX) {
        filename.clone()
    } else {
        format!("{filename}{PART_SUFFIX}")
    };
    let mut part_path = dir_path.join(&part_name);

    let split = options
        .get("split")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .unwrap_or(8)
        .max(1) as usize;
    let max_worker_retries = options
        .get("max-worker-retries")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .map(|v| v.max(1).min(u64::from(u32::MAX)) as u32)
        .unwrap_or(CHUNK_MAX_RETRIES);

    let max_conn_per_server = options
        .get("max-connection-per-server")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .map(|v| v.max(1).min(u64::from(u32::MAX)) as usize)
        .unwrap_or(split);
    let mirror_strategy = super::uri_selector::strategy_from_options(options);

    let min_split_size = parse_size_option(options.get("min-split-size"))
        .unwrap_or(DEFAULT_MIN_SPLIT_SIZE)
        .max(1);

    let cookie_jar = load_cookie_jar(options);
    let client = build_client(options, false, false, cookie_jar.clone())?;
    let range_client = match cookie_jar {
        _ if split <= 1 => client.clone(),
        Some(jar) => build_client(options, false, true, Some(jar))?,
        None => clients.range_client(options)?,
    };
    let base_headers = build_headers(options);
    let headers = headers_for_uri(&base_headers, uri, primary_uri(all_uris, uri), options);
    let stall = StallWatchdog::from_options(options);
    let falloc_mode = {
        let mode = super::falloc::Mode::from_option(options.get("file-allocation"));
        if cfg!(target_os = "android") && mode == super::falloc::Mode::Falloc {
            super::falloc::Mode::None
        } else {
            mode
        }
    };

    let whole_checksum = parse_whole_checksum_option(options)?;
    let piece_checksums = parse_piece_checksums_option(options)?;

    let use_remote_time = options
        .get("remote-time")
        .and_then(json_bool)
        .unwrap_or(false);

    let auto_rename = options
        .get("auto-file-renaming")
        .and_then(json_bool)
        .unwrap_or(true);

    let existing_size = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);

    let mut last_modified_header: Option<String> = None;

    let is_http = is_http_scheme(uri);

    let has_cf_clearance = effective_cookies_have_name(&client, &headers, uri, "cf_clearance");
    let wants_range_probe = split > 1 || filename_was_url_derived;

    let idle_timeout = Some(parse_duration_secs_option(
        options.get("timeout"),
        DEFAULT_IDLE_TIMEOUT_SECS,
    ))
    .filter(|d| !d.is_zero());

    let has_sidecar = existing_size > 0 && chunk_meta_path(&part_path).exists();
    let mut probe_error: Option<String> = None;
    let mut probe_response: Option<risuko_http::Response> = None;
    let probe_for_name: Option<ProbeResult> = if is_http && wants_range_probe && !has_cf_clearance {
        let mut attempt: u32 = 0;
        loop {
            let sent = std::time::Instant::now();
            let probed = match with_idle_timeout(
                idle_timeout,
                &cancel_token,
                probe_range_support(&range_client, uri, &headers),
            )
            .await
            {
                Ok(result) => result,
                Err(IdleError::Cancelled) => return Err("Download cancelled".to_string()),
                Err(IdleError::TimedOut) => Err("Range probe timed out".to_string()),
            };
            let e = match probed {
                Ok((p, response)) => {
                    probe_response = response;
                    break Some(p);
                }
                Err(e) => e,
            };
            let retries = if has_sidecar {
                max_worker_retries
            } else {
                u32::from(split > 1 && worth_one_more_probe(&e, sent.elapsed(), fallback.is_some()))
            };
            if !e.contains(CLOUDFLARE_MARKER) && attempt < retries && !cancel_token.is_cancelled() {
                attempt += 1;
                tracing::warn!("Range probe attempt {attempt}/{retries} failed: {e}");
                let delay = if has_sidecar && last_in_line && is_probe_transport_error(&e) {
                    reconnect_delay(attempt)
                } else {
                    std::time::Duration::from_secs(u64::from(attempt))
                };
                if !cancellable_sleep(&cancel_token, delay).await {
                    return Err("Download cancelled".to_string());
                }
                continue;
            }
            tracing::warn!("Range probe failed, falling back to single: {e}");
            if has_sidecar || (fallback.is_some() && is_probe_transport_error(&e)) {
                probe_error = Some(e);
            }
            break None;
        }
    } else {
        if is_http && wants_range_probe && has_cf_clearance {
            tracing::debug!("Skipping range probe because cf_clearance is present");
        }
        None
    };

    if filename_was_url_derived {
        if let Some(suggested) = probe_for_name
            .as_ref()
            .and_then(|p| p.suggested_filename.as_ref())
        {
            if let Some((new_name, new_part)) =
                adopt_suggested_filename(suggested, &filename, &part_path, dir_path)
            {
                tracing::info!(
                    "Adopting Content-Disposition filename: {filename:?} -> {new_name:?}"
                );
                *adopted_filename.lock() = Some(new_name.clone());
                filename = new_name;
                part_path = new_part;
            }
        } else if is_http {
            tracing::debug!(
                "No Content-Disposition filename available, keeping URL-derived name {filename:?}"
            );
        }
    }

    if filename_was_url_derived {
        if let Some(content_type) = probe_for_name
            .as_ref()
            .and_then(|p| p.content_type.as_deref())
        {
            if let Some((new_name, new_part)) =
                adopt_content_type_extension(&filename, content_type, &part_path, dir_path)
            {
                tracing::info!("Adding Content-Type extension: {filename:?} -> {new_name:?}");
                *adopted_filename.lock() = Some(new_name.clone());
                filename = new_name;
                part_path = new_part;
            }
        }
    }
    let mut existing_size = existing_size;
    let (part_claim, renamed) = super::part_claim::claim_or_rename(
        dir_path,
        &filename,
        &part_path,
        options,
        auto_rename,
        &cancel_token,
    )
    .await?;
    if let Some(renamed) = renamed {
        *adopted_filename.lock() = Some(renamed.filename.clone());
        filename = renamed.filename;
        part_path = renamed.part_path;
        existing_size = 0;
    }
    let has_sidecar = existing_size > 0 && chunk_meta_path(&part_path).exists();
    // An earlier mirror that saved nothing may have used another name
    if let Some(adopted) = adopted_filename.lock().as_mut() {
        adopted.clone_from(&filename);
    }
    *begun_filename = Some(filename.clone());

    if let Some(e) = probe_error {
        if has_sidecar {
            return Err(if e.contains(CLOUDFLARE_MARKER) {
                e
            } else {
                format!("Range probe failed, partial progress kept: {e}")
            });
        }
        if is_probe_transport_error(&e) {
            if let Some(gave_up_early) = fallback.filter(|_| existing_size == 0) {
                gave_up_early.store(true, Ordering::Relaxed);
                return Err(e);
            }
        }
    }

    let resume_multi = has_sidecar;
    let sidecar_probe = if is_http && probe_for_name.is_none() && resume_multi {
        probe_from_sidecar(&part_path)
    } else {
        None
    };
    let settle = |result: Result<PathBuf, String>| {
        if result.is_err() && !part_path.exists() {
            completed.store(0, Ordering::Relaxed);
        }
        result
    };
    let mut stale_from_multi: Option<String> = None;
    if is_http && (split > 1 || sidecar_probe.is_some()) {
        match probe_for_name.as_ref().or(sidecar_probe.as_ref()) {
            Some(probe) if multi_chunk_eligible(probe, resume_multi, min_split_size) => {
                if use_remote_time {
                    last_modified_header = probe.last_modified.clone();
                }
                let workers = if resume_multi {
                    split
                } else {
                    (probe.content_length / min_split_size).min(split as u64) as usize
                };
                connections.store(workers as u32, Ordering::Relaxed);
                tracing::debug!(
                    "run_single_uri_download calling run_multi_chunk: part_path={part_path:?}, filename={filename:?}"
                );
                let mirror_headers = build_mirror_headers(all_uris, &base_headers, options);
                let result = run_multi_chunk(
                    &range_client,
                    all_uris,
                    mirror_strategy,
                    max_conn_per_server,
                    &part_path,
                    probe.content_length,
                    workers,
                    &mirror_headers,
                    total.clone(),
                    completed.clone(),
                    speed.clone(),
                    cancel_token.clone(),
                    &filename,
                    dir_path,
                    throttle.clone(),
                    probe.etag.clone(),
                    probe.last_modified.clone(),
                    url_origin(uri),
                    &chunk_completed,
                    stall.clone(),
                    falloc_mode,
                    max_worker_retries,
                    auto_rename,
                    idle_timeout,
                    probe
                        .final_url
                        .as_ref()
                        .map(|f| (uri.to_string(), f.clone())),
                    (&piece_checksums, &whole_checksum),
                    tracker,
                )
                .await;
                match result {
                    Err(ref e) if e.contains(STALE_PART_REMOVED) && !is_stale_retry => {
                        stale_from_multi = result.err();
                    }
                    Err(ref e) if e.contains(NO_PIECE_RECORD) => {
                        tracing::warn!("Falling back to a single connection: {e}");
                    }
                    other => {
                        if let Ok(ref path) = other {
                            if let Some(ref lm) = last_modified_header {
                                apply_remote_file_time(path, lm);
                            }
                        }
                        return settle(other);
                    }
                }
            }
            Some(_) => {
                tracing::info!("File too small for multi-chunk, using single connection");
            }
            None => {
                if has_cf_clearance {
                    tracing::info!(
                        "Range probe skipped (cf_clearance present), using single connection"
                    );
                } else {
                    tracing::info!("Server does not support ranges, using single connection");
                }
            }
        }
    }

    if stale_from_multi.is_none() && chunk_meta_path(&part_path).exists() && existing_size > 0 {
        tracing::info!("Removing pre-allocated .part before single-connection fallback");
        let _ = fs::remove_file(&part_path);
        delete_chunk_meta(&part_path);
        resume_meta::delete(&part_path);
    }
    connections.store(1, Ordering::Relaxed);
    tracker.clear();

    // Reuse the probe's Range shape; some signed-URL CDNs (e.g. Quark) reject a plain GET with 412
    let probe_confirmed_range = is_http
        && split > 1
        && probe_for_name
            .as_ref()
            .map(|p| p.range_supported)
            .unwrap_or(false);
    let single_client = if probe_confirmed_range {
        &range_client
    } else {
        &client
    };

    let mut single_attempt: u32 = 0;
    let mut high_water = fs::metadata(&part_path).map(|m| m.len()).unwrap_or(0);
    let mut skip_if_range = false;
    let result = if let Some(e) = stale_from_multi {
        Err(e)
    } else {
        loop {
            let was_skipping_if_range = skip_if_range;
            let attempt = run_single_download(
                single_client,
                uri,
                &part_path,
                &headers,
                total.clone(),
                completed.clone(),
                speed.clone(),
                cancel_token.clone(),
                &filename,
                dir_path,
                throttle.clone(),
                stall.clone(),
                filename_was_url_derived,
                probe_confirmed_range,
                auto_rename,
                idle_timeout,
                (&piece_checksums, &whole_checksum),
                probe_response.take(),
                &mut skip_if_range,
            )
            .await;

            match attempt {
                Err(ref e)
                    if !cancel_token.is_cancelled()
                        && !(was_skipping_if_range && e == "HTTP error: 412")
                        && is_transient_single_error(e, all_uris.len() <= 1) =>
                {
                    let resumed = completed.load(Ordering::Relaxed);
                    let progressed = resumed > high_water;
                    if progressed {
                        high_water = resumed;
                        single_attempt = 0;
                    }
                    if single_attempt >= max_worker_retries {
                        break attempt;
                    }
                    if let Some(gave_up_early) = fallback.filter(|_| resumed == 0) {
                        gave_up_early.store(true, Ordering::Relaxed);
                        break attempt;
                    }
                    single_attempt += 1;
                    tracing::warn!(
                        "Single-connection attempt {single_attempt}/{max_worker_retries} failed \
                     ({e}); resuming from {resumed} bytes"
                    );
                    speed.store(0, Ordering::Relaxed);
                    // A server that never answered is more likely down for good than briefly away
                    let lost = resumed > 0 && e.starts_with("Download failed:");
                    let delay = if !progressed && last_in_line && lost {
                        reconnect_delay(single_attempt)
                    } else {
                        std::time::Duration::from_secs(u64::from(single_attempt))
                    };
                    if !cancellable_sleep(&cancel_token, delay).await {
                        break Err("Download cancelled".to_string());
                    }
                    continue;
                }
                other => break other,
            }
        }
    };

    if let Err(ref e) = result {
        if e.contains(STALE_PART_REMOVED) && !is_stale_retry {
            tracing::info!("Retrying download after stale .part removal");
            delete_chunk_meta(&part_path);
            resume_meta::delete(&part_path);
            completed.store(0, Ordering::Relaxed);
            total.store(0, Ordering::Relaxed);
            speed.store(0, Ordering::Relaxed);
            for cc in &chunk_completed {
                cc.store(0, Ordering::Relaxed);
            }
            drop(part_claim);
            return Box::pin(run_single_uri_download(
                uri,
                all_uris,
                dir,
                out,
                options,
                total,
                completed,
                speed,
                connections,
                cancel_token,
                throttle,
                chunk_completed,
                adopted_filename,
                begun_filename,
                true,
                tracker,
                clients,
                fallback,
                last_in_line,
            ))
            .await;
        }
    }

    match result {
        Ok((path, lm)) => {
            if use_remote_time {
                if let Some(ref lm_str) = lm {
                    apply_remote_file_time(&path, lm_str);
                }
            }
            Ok(path)
        }
        Err(e) => settle(Err(e)),
    }
}
