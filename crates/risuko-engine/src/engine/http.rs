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
use super::CHUNK_META_SUFFIX;

#[derive(Clone, Copy)]
struct ChunkRange {
    start: u64,
    end: u64,
}

impl ChunkRange {
    fn new(start: u64, end: u64) -> Self {
        debug_assert!(end >= start);
        Self { start, end }
    }

    fn to_range_header_value(self) -> String {
        format!("bytes={}-{}", self.start, self.end)
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
struct PieceProgress {
    i: u32,
    c: u32,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct ChunkMeta {
    version: u32,
    content_length: u64,
    piece_size: u32,
    etag: Option<String>,
    #[serde(default)]
    last_modified: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
    pieces: Vec<PieceProgress>,
}

impl ChunkMeta {
    fn validated_elsewhere(&self, origin: &Option<String>) -> bool {
        has_resume_validator(&self.etag, &self.last_modified)
            && matches!((&self.origin, origin), (Some(saved), Some(current)) if saved != current)
    }
}

fn url_origin(uri: &str) -> Option<String> {
    let url = url::Url::parse(uri).ok()?;
    let host = url.host_str()?.to_ascii_lowercase();
    Some(match url.port_or_known_default() {
        Some(port) => format!("{}://{host}:{port}", url.scheme()),
        None => format!("{}://{host}", url.scheme()),
    })
}

fn etags_strongly_equal(a: &str, b: &str) -> bool {
    fn is_strong(tag: &str) -> bool {
        let bytes = tag.as_bytes();
        bytes.len() >= 2
            && bytes.first() == Some(&b'"')
            && bytes.last() == Some(&b'"')
            && !tag.starts_with("W/")
    }

    is_strong(a) && is_strong(b) && a == b
}

fn is_strong_etag(tag: &str) -> bool {
    etags_strongly_equal(tag, tag)
}

fn has_resume_validator(etag: &Option<String>, last_modified: &Option<String>) -> bool {
    etag.as_deref().is_some_and(is_strong_etag) || last_modified.is_some()
}

fn multi_chunk_eligible(probe: &ProbeResult, resume_multi: bool, min_split_size: u64) -> bool {
    probe.range_supported
        && (1..=MAX_MULTI_CHUNK_LENGTH).contains(&probe.content_length)
        && (resume_multi || probe.content_length / min_split_size >= 2)
}

fn choose_piece_size(content_length: u64, workers: usize) -> u64 {
    let target = content_length / (workers.max(1) as u64).saturating_mul(4);
    (target / PIECE_SIZE * PIECE_SIZE).clamp(PIECE_SIZE, MAX_PIECE_SIZE)
}

fn chunk_meta_path(part_path: &Path) -> PathBuf {
    let mut p = part_path.as_os_str().to_owned();
    p.push(CHUNK_META_SUFFIX);
    PathBuf::from(p)
}

fn part_file_path(dir: &Path, out: &str) -> PathBuf {
    let out = sanitize_filename(out);
    let name = if out.ends_with(PART_SUFFIX) {
        out
    } else {
        format!("{out}{PART_SUFFIX}")
    };
    dir.join(name)
}

pub fn relocate_partial(
    old_dir: &str,
    old_out: &str,
    new_dir: &str,
    new_out: &str,
) -> Result<bool, String> {
    if old_out.trim().is_empty() || new_out.trim().is_empty() {
        return Err("Cannot relocate partial: output name is empty".to_string());
    }
    if old_dir == new_dir && old_out == new_out {
        return Ok(false);
    }
    let old_part = part_file_path(Path::new(old_dir), old_out);
    let new_part = part_file_path(Path::new(new_dir), new_out);
    if !old_part.exists() {
        return Ok(false);
    }
    if old_part == new_part {
        return Ok(true);
    }
    let old_meta = chunk_meta_path(&old_part);
    let new_meta = chunk_meta_path(&new_part);
    if new_part.exists() || new_meta.exists() {
        let dest = if new_part.exists() {
            new_part.display().to_string()
        } else {
            new_meta.display().to_string()
        };
        return Err(format!(
            "Cannot relocate partial: destination already exists ({dest})"
        ));
    }
    if let Some(parent) = new_part.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create destination dir {}: {e}", parent.display()))?;
    }
    relocate_file_pair(&old_part, &new_part, &old_meta, &new_meta)?;
    resume_meta::relocate(&old_part, &new_part);
    Ok(true)
}

pub(super) fn sync_directory(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        let directory = fs::File::open(path)
            .map_err(|e| format!("Failed to open {} for sync: {e}", path.display()))?;
        risuko_util::sync_all(&directory)
            .map_err(|e| format!("Failed to sync directory {}: {e}", path.display()))
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        Ok(())
    }
}

pub(super) fn copy_file_durable(src: &Path, dst: &Path, what: &str) -> Result<(), String> {
    fs::copy(src, dst).map_err(|e| {
        format!(
            "Failed to copy {what} {} -> {}: {e}",
            src.display(),
            dst.display()
        )
    })?;
    risuko_util::sync_path(dst).map_err(|e| format!("Failed to sync {}: {e}", dst.display()))
}

pub(super) fn relocate_file_pair(
    old_part: &Path,
    new_part: &Path,
    old_meta: &Path,
    new_meta: &Path,
) -> Result<(), String> {
    let meta_exists = old_meta.exists();
    match fs::rename(old_part, new_part) {
        Ok(()) => {
            if meta_exists {
                if let Err(e) = fs::rename(old_meta, new_meta) {
                    let _ = fs::rename(new_part, old_part);
                    return Err(format!(
                        "Failed to move chunk meta {}: {e}",
                        old_meta.display()
                    ));
                }
            }
            Ok(())
        }
        Err(e) if is_cross_device_error(&e) => {
            copy_file_durable(old_part, new_part, "partial").inspect_err(|_| {
                let _ = fs::remove_file(new_part);
            })?;
            if meta_exists {
                if let Err(meta_err) = copy_file_durable(old_meta, new_meta, "chunk meta") {
                    let _ = fs::remove_file(new_meta);
                    let _ = fs::remove_file(new_part);
                    return Err(meta_err);
                }
            }
            if let Some(parent) = new_part.parent() {
                if let Err(e) = sync_directory(parent) {
                    let _ = fs::remove_file(new_part);
                    if meta_exists {
                        let _ = fs::remove_file(new_meta);
                    }
                    return Err(e);
                }
            }
            if let Err(e) = fs::remove_file(old_part) {
                tracing::warn!(
                    "Failed to remove source partial {}: {e}",
                    old_part.display()
                );
            }
            if meta_exists {
                if let Err(e) = fs::remove_file(old_meta) {
                    tracing::warn!(
                        "Failed to remove source chunk meta {}: {e}",
                        old_meta.display()
                    );
                }
            }
            Ok(())
        }
        Err(e) => Err(format!(
            "Failed to move partial {}: {e}",
            old_part.display()
        )),
    }
}

pub fn sanitize_filename(name: &str) -> String {
    let base = Path::new(name)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "download".to_string());
    let base = if base.is_empty() || base == "." || base == ".." {
        "download".to_string()
    } else if cfg!(windows) {
        super::util::safe_filename(&base, "download")
    } else {
        base.chars()
            .map(|c| {
                if risuko_util::is_invisible_format_char(c) || c.is_control() {
                    '_'
                } else {
                    c
                }
            })
            .collect()
    };
    risuko_util::truncate_filename(&base, MAX_FILENAME_BYTES)
}

#[cfg(test)]
fn save_piece_meta(
    part_path: &Path,
    queue: &PieceQueue,
    content_length: u64,
    etag: &Option<String>,
    last_modified: &Option<String>,
    origin: &Option<String>,
) {
    let meta = snapshot_piece_meta(queue, content_length, etag, last_modified, origin);
    write_piece_meta(part_path, &meta).unwrap();
}

fn snapshot_piece_meta(
    queue: &PieceQueue,
    content_length: u64,
    etag: &Option<String>,
    last_modified: &Option<String>,
    origin: &Option<String>,
) -> ChunkMeta {
    let pieces: Vec<PieceProgress> = if has_resume_validator(etag, last_modified) {
        queue
            .pieces
            .iter()
            .enumerate()
            .filter_map(|(i, p)| {
                let c = p.completed.load(Ordering::Relaxed);
                if c == 0 {
                    None
                } else {
                    Some(PieceProgress { i: i as u32, c })
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    ChunkMeta {
        version: META_VERSION,
        content_length,
        piece_size: queue.piece_size as u32,
        etag: etag.clone(),
        last_modified: last_modified.clone(),
        origin: origin.clone(),
        pieces,
    }
}

fn write_piece_meta(part_path: &Path, meta: &ChunkMeta) -> std::io::Result<()> {
    let path = chunk_meta_path(part_path);
    if !has_resume_validator(&meta.etag, &meta.last_modified) && path.exists() {
        return Ok(());
    }
    let json = serde_json::to_string(meta).map_err(std::io::Error::other)?;
    crate::traits::write_file_atomically(&path, json.as_bytes()).map_err(std::io::Error::other)
}

fn load_piece_meta(
    part_path: &Path,
    content_length: u64,
    etag: &Option<String>,
    last_modified: &Option<String>,
    origin: &Option<String>,
) -> Option<ChunkMeta> {
    let path = chunk_meta_path(part_path);
    let data = fs::read_to_string(&path).ok()?;
    let mut meta: ChunkMeta = serde_json::from_str(&data).ok()?;
    if meta.version != META_VERSION
        || meta.content_length != content_length
        || !(PIECE_SIZE..=MAX_PIECE_SIZE).contains(&u64::from(meta.piece_size))
    {
        let _ = fs::remove_file(&path);
        return None;
    }

    let file_len = match fs::metadata(part_path) {
        Ok(m) if m.len() <= content_length => m.len(),
        _ => {
            let _ = fs::remove_file(&path);
            return None;
        }
    };

    let saved_strong = meta.etag.as_deref().is_some_and(is_strong_etag);
    let current_strong = etag.as_deref().is_some_and(is_strong_etag);
    let validators_match = match (saved_strong, current_strong) {
        (true, true) => matches!(
            (&meta.etag, etag),
            (Some(saved), Some(current)) if etags_strongly_equal(saved, current)
        ),
        (false, false) => {
            matches!((&meta.last_modified, last_modified), (Some(a), Some(b)) if a == b)
        }
        _ => false,
    };
    if !validators_match && !meta.validated_elsewhere(origin) {
        let _ = fs::remove_file(&path);
        return None;
    }

    let piece_size = u64::from(meta.piece_size);
    for pp in &mut meta.pieces {
        let offset = u64::from(pp.i) * piece_size;
        let on_disk = file_len.saturating_sub(offset).min(u64::from(u32::MAX)) as u32;
        pp.c = pp.c.min(on_disk);
    }
    meta.pieces.retain(|pp| pp.c > 0);

    Some(meta)
}

fn delete_chunk_meta(part_path: &Path) {
    let path = chunk_meta_path(part_path);
    let _ = fs::remove_file(&path);
    let mut tmp = path.into_os_string();
    tmp.push(".tmp");
    let _ = fs::remove_file(tmp);
}

fn truncate_oversized_part(file: &fs::File, content_length: u64) -> std::io::Result<()> {
    if file.metadata()?.len() > content_length {
        file.set_len(content_length)?;
    }
    Ok(())
}

// The sidecar goes first: a full-length part without one looks complete to a single-connection resume
fn preallocate_part(
    file: &fs::File,
    part_path: &Path,
    meta: &ChunkMeta,
    pieced: bool,
    allocate: impl FnOnce(&fs::File) -> std::io::Result<()>,
) -> std::io::Result<()> {
    truncate_oversized_part(file, meta.content_length)?;
    let before = file.metadata()?.len();
    let had_sidecar = chunk_meta_path(part_path).exists();
    if let Err(e) = write_piece_meta(part_path, meta) {
        if !had_sidecar {
            // Only a single-connection part may stay, any other could have holes
            if pieced || before >= meta.content_length {
                let _ = file.set_len(0);
            }
            return Err(std::io::Error::other(format!("{NO_PIECE_RECORD}: {e}")));
        }
    }
    allocate(file).inspect_err(|_| {
        if !had_sidecar && file.set_len(before).is_ok() {
            delete_chunk_meta(part_path);
        }
    })
}

const PIECE_FREE: u8 = 0;
const PIECE_INFLIGHT: u8 = 1;
const PIECE_DONE: u8 = 2;

struct Piece {
    offset: u64,
    length: u32,
    completed: Arc<AtomicU32>,
    state: AtomicU8,
}

struct PieceQueue {
    pieces: Vec<Piece>,
    piece_size: u64,
    next_hint: AtomicUsize,
    free_count: AtomicUsize,
    inflight_count: AtomicUsize,
    done_count: AtomicUsize,
    changed: tokio::sync::Notify,
}

impl PieceQueue {
    #[cfg(test)]
    fn new(content_length: u64) -> Self {
        Self::with_piece_size(content_length, PIECE_SIZE)
    }

    fn with_piece_size(content_length: u64, piece_size: u64) -> Self {
        debug_assert!(content_length > 0);
        let n = content_length.div_ceil(piece_size) as usize;
        let mut pieces = Vec::with_capacity(n);
        for i in 0..n {
            let offset = i as u64 * piece_size;
            let length = std::cmp::min(piece_size, content_length - offset) as u32;
            pieces.push(Piece {
                offset,
                length,
                completed: Arc::new(AtomicU32::new(0)),
                state: AtomicU8::new(PIECE_FREE),
            });
        }
        Self {
            pieces,
            piece_size,
            next_hint: AtomicUsize::new(0),
            free_count: AtomicUsize::new(n),
            inflight_count: AtomicUsize::new(0),
            done_count: AtomicUsize::new(0),
            changed: tokio::sync::Notify::new(),
        }
    }

    fn claim_next(&self) -> Option<usize> {
        let n = self.pieces.len();
        if n == 0 || self.free_count.load(Ordering::Acquire) == 0 {
            return None;
        }
        let start = self.next_hint.load(Ordering::Relaxed) % n;
        for di in 0..n {
            let i = (start + di) % n;
            let p = &self.pieces[i];
            if p.state
                .compare_exchange(
                    PIECE_FREE,
                    PIECE_INFLIGHT,
                    Ordering::AcqRel,
                    Ordering::Relaxed,
                )
                .is_ok()
            {
                self.free_count.fetch_sub(1, Ordering::AcqRel);
                self.inflight_count.fetch_add(1, Ordering::AcqRel);
                self.next_hint.store(i + 1, Ordering::Relaxed);
                return Some(i);
            }
        }
        None
    }

    fn transition_state(&self, idx: usize, next: u8) {
        let prev = self.pieces[idx].state.swap(next, Ordering::AcqRel);
        if prev == next {
            return;
        }
        match prev {
            PIECE_FREE => {
                self.free_count.fetch_sub(1, Ordering::AcqRel);
            }
            PIECE_INFLIGHT => {
                self.inflight_count.fetch_sub(1, Ordering::AcqRel);
            }
            PIECE_DONE => {
                self.done_count.fetch_sub(1, Ordering::AcqRel);
            }
            _ => {}
        }
        match next {
            PIECE_FREE => {
                self.free_count.fetch_add(1, Ordering::AcqRel);
            }
            PIECE_INFLIGHT => {
                self.inflight_count.fetch_add(1, Ordering::AcqRel);
            }
            PIECE_DONE => {
                self.done_count.fetch_add(1, Ordering::AcqRel);
            }
            _ => {}
        }
    }

    fn release(&self, idx: usize) {
        self.transition_state(idx, PIECE_FREE);
        let cur = self.next_hint.load(Ordering::Relaxed);
        if idx < cur {
            self.next_hint.store(idx, Ordering::Relaxed);
        }
        self.changed.notify_waiters();
    }

    fn has_inflight(&self) -> bool {
        self.inflight_count.load(Ordering::Acquire) > 0
    }

    fn has_free(&self) -> bool {
        self.free_count.load(Ordering::Acquire) > 0
    }

    fn complete(&self, idx: usize) {
        self.transition_state(idx, PIECE_DONE);
        self.changed.notify_waiters();
    }

    async fn wait_for_change(&self) {
        let changed = self.changed.notified();
        tokio::pin!(changed);
        // Register before re-checking so a release in between is not missed
        changed.as_mut().enable();
        if self.has_inflight() && !self.has_free() {
            changed.await;
        }
    }

    fn is_finished(&self) -> bool {
        self.done_count.load(Ordering::Acquire) == self.pieces.len()
    }

    async fn wait_until_finished(&self) {
        loop {
            let changed = self.changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.is_finished() {
                return;
            }
            changed.await;
        }
    }
}

const DEFAULT_CONNECT_TIMEOUT_SECS: u64 = 60;
const DEFAULT_IDLE_TIMEOUT_SECS: u64 = 60;
const DEFAULT_NZB_BODY_TIMEOUT_SECS: u64 = 30;
const DEFAULT_LOWEST_SPEED_TIMEOUT_SECS: u64 = 30;

#[derive(Clone)]
struct StallWatchdog {
    lowest_speed: u64,
    timeout: std::time::Duration,
    flag: Arc<AtomicBool>,
}

impl StallWatchdog {
    fn disabled() -> Self {
        Self {
            lowest_speed: 0,
            timeout: std::time::Duration::ZERO,
            flag: Arc::new(AtomicBool::new(false)),
        }
    }

    fn from_options(options: &Map<String, Value>) -> Self {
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

fn parse_duration_secs_option(v: Option<&Value>, default: u64) -> std::time::Duration {
    let secs = v
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        })
        .unwrap_or(default);
    std::time::Duration::from_secs(secs)
}

fn parse_whole_checksum_option(
    options: &Map<String, Value>,
) -> Result<Option<super::hasher::WholeChecksum>, String> {
    match options.get("checksum").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => super::hasher::WholeChecksum::parse(s.trim()).map(Some),
        _ => Ok(None),
    }
}

fn parse_piece_checksums_option(
    options: &Map<String, Value>,
) -> Result<Option<super::hasher::PieceChecksums>, String> {
    match options.get("piece-checksums").and_then(Value::as_str) {
        Some(s) if !s.trim().is_empty() => super::hasher::PieceChecksums::parse(s.trim()).map(Some),
        _ => Ok(None),
    }
}

async fn verify_whole_file(
    path: &Path,
    expected: &super::hasher::WholeChecksum,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let path = path.to_path_buf();
    let expected = expected.clone();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        use std::io::Read;
        let mut f = std::fs::File::open(&path).map_err(|e| format!("open for verify: {e}"))?;
        let mut hasher = super::hasher::Hasher::new(expected.algo);
        let mut buf = vec![0u8; 1024 * 1024];
        loop {
            if cancel.is_cancelled() {
                return Err(VERIFY_CANCELLED.to_string());
            }
            let n = f
                .read(&mut buf)
                .map_err(|e| format!("read for verify: {e}"))?;
            if n == 0 {
                break;
            }
            hasher.update(&buf[..n]);
        }
        let got = hasher.finalize_hex();
        if expected.matches(&got) {
            Ok(())
        } else {
            Err(format!(
                "checksum mismatch ({}): expected {}, got {}",
                expected.algo.name(),
                expected.hex,
                got
            ))
        }
    })
    .await
    .map_err(|e| format!("verify task panicked: {e}"))?
}

async fn verify_piece_checksums(
    path: &Path,
    content_length: u64,
    expected: &super::hasher::PieceChecksums,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let expected_count = content_length.div_ceil(PIECE_SIZE) as usize;
    if expected.hexes.len() != expected_count {
        return Err(format!(
            "piece-checksums count mismatch: got {} hashes for {} pieces",
            expected.hexes.len(),
            expected_count
        ));
    }
    let path = path.to_path_buf();
    let expected = expected.clone();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        use std::io::Read;
        let mut f = std::fs::File::open(&path).map_err(|e| format!("open for verify: {e}"))?;
        let piece_size = PIECE_SIZE as usize;
        let mut buf = vec![0u8; piece_size];
        for (i, want) in expected.hexes.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(VERIFY_CANCELLED.to_string());
            }
            let offset = i as u64 * PIECE_SIZE;
            let remaining = content_length.saturating_sub(offset) as usize;
            let take = remaining.min(piece_size);
            f.read_exact(&mut buf[..take])
                .map_err(|e| format!("read piece {i}: {e}"))?;
            let mut hasher = super::hasher::Hasher::new(expected.algo);
            hasher.update(&buf[..take]);
            let got = hasher.finalize_hex();
            if !want.eq_ignore_ascii_case(&got) {
                return Err(format!(
                    "piece {} checksum mismatch ({}): expected {}, got {}",
                    i,
                    expected.algo.name(),
                    want,
                    got
                ));
            }
        }
        Ok(())
    })
    .await
    .map_err(|e| format!("verify task panicked: {e}"))?
}

async fn verify_pieces_and_whole(
    path: &Path,
    content_length: u64,
    piece_expected: &super::hasher::PieceChecksums,
    whole_expected: &super::hasher::WholeChecksum,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let expected_count = content_length.div_ceil(PIECE_SIZE) as usize;
    if piece_expected.hexes.len() != expected_count {
        return Err(format!(
            "piece-checksums count mismatch: got {} hashes for {} pieces",
            piece_expected.hexes.len(),
            expected_count
        ));
    }
    let path = path.to_path_buf();
    let piece_expected = piece_expected.clone();
    let whole_expected = whole_expected.clone();
    let cancel = cancel.clone();
    tokio::task::spawn_blocking(move || -> Result<(), String> {
        use std::io::Read;
        let mut f = std::fs::File::open(&path).map_err(|e| format!("open for verify: {e}"))?;
        let piece_size = PIECE_SIZE as usize;
        let mut buf = vec![0u8; piece_size];
        let mut whole_hasher = super::hasher::Hasher::new(whole_expected.algo);
        for (i, want) in piece_expected.hexes.iter().enumerate() {
            if cancel.is_cancelled() {
                return Err(VERIFY_CANCELLED.to_string());
            }
            let offset = i as u64 * PIECE_SIZE;
            let remaining = content_length.saturating_sub(offset) as usize;
            let take = remaining.min(piece_size);
            f.read_exact(&mut buf[..take])
                .map_err(|e| format!("read piece {i}: {e}"))?;
            whole_hasher.update(&buf[..take]);
            let mut hasher = super::hasher::Hasher::new(piece_expected.algo);
            hasher.update(&buf[..take]);
            let got = hasher.finalize_hex();
            if !want.eq_ignore_ascii_case(&got) {
                return Err(format!(
                    "piece {} checksum mismatch ({}): expected {}, got {}",
                    i,
                    piece_expected.algo.name(),
                    want,
                    got
                ));
            }
        }
        loop {
            if cancel.is_cancelled() {
                return Err(VERIFY_CANCELLED.to_string());
            }
            let n = f
                .read(&mut buf)
                .map_err(|e| format!("read for verify: {e}"))?;
            if n == 0 {
                break;
            }
            whole_hasher.update(&buf[..n]);
        }
        let got = whole_hasher.finalize_hex();
        if whole_expected.matches(&got) {
            Ok(())
        } else {
            Err(format!(
                "checksum mismatch ({}): expected {}, got {}",
                whole_expected.algo.name(),
                whole_expected.hex,
                got
            ))
        }
    })
    .await
    .map_err(|e| format!("verify task panicked: {e}"))?
}

async fn verify_output(
    path: &Path,
    content_length: u64,
    piece_checksums: &Option<super::hasher::PieceChecksums>,
    whole_checksum: &Option<super::hasher::WholeChecksum>,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let discard = |what: &str, e: String| {
        if e != VERIFY_CANCELLED {
            tracing::warn!("{what} failed, deleting output: {e}");
            let _ = fs::remove_file(path);
        }
        e
    };
    if let (Some(piece_expected), Some(whole_expected)) = (piece_checksums, whole_checksum) {
        return verify_pieces_and_whole(
            path,
            content_length,
            piece_expected,
            whole_expected,
            cancel,
        )
        .await
        .map_err(|e| discard("integrity check", e));
    }
    if let Some(expected) = piece_checksums {
        verify_piece_checksums(path, content_length, expected, cancel)
            .await
            .map_err(|e| discard("piece checksum", e))?;
    }
    if let Some(expected) = whole_checksum {
        verify_whole_file(path, expected, cancel)
            .await
            .map_err(|e| discard("integrity check", e))?;
    }
    Ok(())
}

pub(crate) async fn verify_checksum_option(
    path: &Path,
    options: &Map<String, Value>,
) -> Result<(), String> {
    let whole_checksum = parse_whole_checksum_option(options)?;
    verify_output(path, 0, &None, &whole_checksum, &CancellationToken::new()).await
}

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

#[derive(Default)]
pub struct ClientCache(
    risuko_util::sync::Mutex<std::collections::HashMap<[Option<String>; 4], Client>>,
);

impl ClientCache {
    pub(crate) fn range_client(&self, options: &Map<String, Value>) -> Result<Client, String> {
        let key = ["user-agent", "connect-timeout", "all-proxy", "no-proxy"]
            .map(|name| options.get(name).map(Value::to_string));
        let mut clients = self.0.lock();
        if let Some(client) = clients.get(&key) {
            return Ok(client.clone());
        }
        let client = build_client(options, false, true, None)?;
        if clients.len() >= MAX_SHARED_CLIENTS {
            clients.clear();
        }
        clients.insert(key, client.clone());
        Ok(client)
    }

    pub(crate) fn clear(&self) {
        self.0.lock().clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.lock().len()
    }
}

fn build_client(
    options: &Map<String, Value>,
    decompress: bool,
    http1_only: bool,
    cookie_jar: Option<std::sync::Arc<risuko_http::Jar>>,
) -> Result<Client, String> {
    let ua = options
        .get("user-agent")
        .and_then(|v| v.as_str())
        .unwrap_or("Mozilla/5.0");

    let connect_timeout =
        parse_duration_secs_option(options.get("connect-timeout"), DEFAULT_CONNECT_TIMEOUT_SECS);

    let mut builder = Client::builder()
        .user_agent(ua)
        .redirect(risuko_http::redirect::Policy::limited(10))
        .connect_timeout(connect_timeout)
        .tcp_nodelay(true)
        .http1_only(http1_only)
        .tcp_keepalive(std::time::Duration::from_secs(60))
        .pool_idle_timeout(std::time::Duration::from_secs(
            // Shared between tasks, so a connection the network dropped must not linger
            if http1_only && cookie_jar.is_none() {
                5
            } else {
                90
            },
        ))
        .pool_max_idle_per_host(64);

    if decompress {
        builder = builder.gzip(true).deflate(true);
    }

    if let Some(proxy_url) = options
        .get("all-proxy")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let proxy = risuko_http::Proxy::all(proxy_url)
            .map_err(|e| format!("Invalid configured proxy: {e}"))?;
        builder = builder.proxy(proxy);
    }

    if let Some(no_proxy) = options
        .get("no-proxy")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let matcher = risuko_http::NoProxy::parse(no_proxy);
        if !matcher.is_empty() {
            builder = builder.no_proxy(matcher);
        }
    }

    if let Some(jar) = cookie_jar {
        builder = builder.cookie_provider(jar);
    }

    builder
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {e}"))
}

pub(crate) fn load_cookie_jar(
    options: &Map<String, Value>,
) -> Option<std::sync::Arc<risuko_http::Jar>> {
    let cookies_path = options
        .get("load-cookies")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())?;
    let f = match std::fs::File::open(cookies_path) {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!("Failed to open cookie file {cookies_path}: {e}");
            return None;
        }
    };
    let jar = std::sync::Arc::new(risuko_http::Jar::new());
    match jar.load_netscape(f) {
        Ok(n) => {
            tracing::info!("Loaded {n} cookies from {cookies_path}");
            Some(jar)
        }
        Err(e) => {
            tracing::warn!("Failed to parse cookie file {cookies_path}: {e}");
            None
        }
    }
}

pub(crate) fn build_headers(options: &Map<String, Value>) -> HeaderMap {
    let mut headers = HeaderMap::new();

    if let Some(header_val) = options.get("header") {
        let lines: Vec<&str> = if let Some(s) = header_val.as_str() {
            s.split('\n').collect()
        } else if let Some(arr) = header_val.as_array() {
            arr.iter().filter_map(|v| v.as_str()).collect()
        } else {
            Vec::new()
        };
        for h in lines {
            let trimmed = h.trim();
            if let Some(colon) = trimmed.find(':') {
                let name = trimmed[..colon].trim();
                let value = trimmed[colon + 1..].trim();
                if let (Ok(n), Ok(v)) = (
                    HeaderName::from_bytes(name.as_bytes()),
                    HeaderValue::from_str(value),
                ) {
                    headers.insert(n, v);
                }
            }
        }
    }

    if let Some(referer) = options
        .get("referer")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        if let Ok(v) = HeaderValue::from_str(referer) {
            headers.insert(risuko_http::header::REFERER, v);
        }
    }

    if !headers.contains_key(risuko_http::header::USER_AGENT) {
        if let Some(user_agent) = options
            .get("user-agent")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            if let Ok(v) = HeaderValue::from_str(user_agent) {
                headers.insert(risuko_http::header::USER_AGENT, v);
            }
        }
    }

    if let Some(cookie) = options
        .get("cookie")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        if let Ok(v) = HeaderValue::from_str(cookie) {
            headers.insert(risuko_http::header::COOKIE, v);
        }
    }

    headers
}

pub(crate) fn apply_netrc_auth(headers: &mut HeaderMap, uri: &str, options: &Map<String, Value>) {
    apply_netrc_auth_with(headers, uri, options, |path| {
        super::netrc::Netrc::from_path(path).ok().map(Arc::new)
    });
}

pub(crate) fn apply_netrc_auth_with<F>(
    headers: &mut HeaderMap,
    uri: &str,
    options: &Map<String, Value>,
    load_netrc: F,
) where
    F: FnOnce(&std::path::Path) -> Option<Arc<super::netrc::Netrc>>,
{
    if headers.contains_key(risuko_http::header::AUTHORIZATION) {
        return;
    }
    if options.get("no-netrc").and_then(json_bool).unwrap_or(false)
        || options
            .get("risuko-rpc-untrusted")
            .and_then(json_bool)
            .unwrap_or(false)
    {
        return;
    }
    let parsed = match url::Url::parse(uri) {
        Ok(u) => u,
        Err(_) => return,
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let user = percent_encoding::percent_decode_str(parsed.username()).decode_utf8_lossy();
        let pass = percent_encoding::percent_decode_str(parsed.password().unwrap_or_default())
            .decode_utf8_lossy();
        insert_basic_auth(headers, &user, &pass);
        return;
    }
    let host = match parsed.host_str() {
        Some(h) => h.to_ascii_lowercase(),
        None => return,
    };
    let path = options
        .get("netrc-path")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(super::netrc::default_netrc_path);
    let Some(path) = path else { return };
    let Some(netrc) = load_netrc(&path) else {
        return;
    };
    let allow_default = parsed.scheme().eq_ignore_ascii_case("https");
    let Some(entry) = netrc.lookup_for_scheme(&host, allow_default) else {
        return;
    };
    let user = entry.login.as_deref().unwrap_or("");
    let pass = entry.password.as_deref().unwrap_or("");
    if user.is_empty() && pass.is_empty() {
        return;
    }
    if insert_basic_auth(headers, user, pass) {
        tracing::debug!("Applied netrc credentials for {host}");
    }
}

fn insert_basic_auth(headers: &mut HeaderMap, user: &str, pass: &str) -> bool {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
    match HeaderValue::from_str(&format!("Basic {encoded}")) {
        Ok(value) => {
            headers.insert(risuko_http::header::AUTHORIZATION, value);
            true
        }
        Err(_) => false,
    }
}

fn build_mirror_headers(
    all_uris: &[String],
    base_headers: &HeaderMap,
    options: &Map<String, Value>,
) -> Vec<HeaderMap> {
    all_uris
        .iter()
        .map(|u| headers_for_uri(base_headers, u, primary_uri(all_uris, u), options))
        .collect()
}

pub(crate) const COOKIE_HOST_OPTION: &str = "risuko-cookie-host";
pub(crate) const COOKIE_HTTP_OPTION: &str = "risuko-cookie-http";
pub(crate) const COOKIE_MIRRORS_OPTION: &str = "risuko-cookie-mirrors";

fn primary_uri<'a>(all_uris: &'a [String], fallback: &'a str) -> &'a str {
    all_uris.first().map_or(fallback, String::as_str)
}

fn is_https_uri(uri: &str) -> bool {
    uri.split_once("://")
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"))
}

pub(super) fn static_headers_for_uri(
    base_headers: &HeaderMap,
    uri: &str,
    primary: &str,
    options: &Map<String, Value>,
) -> HeaderMap {
    let mut headers = base_headers.clone();
    let shared_auth = options
        .get("send-auth-to-all-mirrors")
        .and_then(json_bool)
        .unwrap_or(false);
    if uri != primary && !same_origin(uri, primary) && !(shared_auth && is_https_uri(uri)) {
        headers.remove(risuko_http::header::AUTHORIZATION);
    }
    if let Some(mirrors) = options
        .get(COOKIE_MIRRORS_OPTION)
        .and_then(Value::as_object)
    {
        if let Some(cookie_str) = mirrors.get(uri).and_then(Value::as_str) {
            match HeaderValue::from_str(cookie_str) {
                Ok(value) if !cookie_str.is_empty() => {
                    headers.insert(risuko_http::header::COOKIE, value);
                }
                _ => {
                    headers.remove(risuko_http::header::COOKIE);
                }
            }
            return headers;
        }
    }
    if let Some(scope) = options.get(COOKIE_HOST_OPTION).and_then(Value::as_str) {
        let in_scope = super::cookie_store::host_of(uri)
            .is_some_and(|host| super::cookie_store::host_matches(&host, scope));
        if !in_scope {
            headers.remove(risuko_http::header::COOKIE);
        } else if !is_https_uri(uri) {
            if let Some(plain) = options.get(COOKIE_HTTP_OPTION).and_then(Value::as_str) {
                match HeaderValue::from_str(plain) {
                    Ok(value) if !plain.is_empty() => {
                        headers.insert(risuko_http::header::COOKIE, value);
                    }
                    _ => {
                        headers.remove(risuko_http::header::COOKIE);
                    }
                }
            }
        }
    }
    headers
}

pub(super) fn headers_for_uri(
    base_headers: &HeaderMap,
    uri: &str,
    primary: &str,
    options: &Map<String, Value>,
) -> HeaderMap {
    let mut headers = static_headers_for_uri(base_headers, uri, primary, options);
    apply_netrc_auth(&mut headers, uri, options);
    headers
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

struct ProbeResult {
    content_length: u64,
    etag: Option<String>,
    last_modified: Option<String>,
    suggested_filename: Option<String>,
    content_type: Option<String>,
    range_supported: bool,
    final_url: Option<String>,
}

fn probe_from_sidecar(part_path: &Path) -> Option<ProbeResult> {
    let data = fs::read_to_string(chunk_meta_path(part_path)).ok()?;
    let meta: ChunkMeta = serde_json::from_str(&data).ok()?;
    let file_len = fs::metadata(part_path).ok()?.len();
    if meta.version != META_VERSION
        || meta.content_length == 0
        || file_len > meta.content_length
        || !has_resume_validator(&meta.etag, &meta.last_modified)
    {
        return None;
    }
    Some(ProbeResult {
        content_length: meta.content_length,
        etag: meta.etag,
        last_modified: meta.last_modified,
        suggested_filename: None,
        content_type: None,
        range_supported: true,
        final_url: None,
    })
}

pub const CLOUDFLARE_MARKER: &str = "[cloudflare-challenge]";

fn looks_like_cloudflare_block(headers: &HeaderMap, status: u16) -> bool {
    if !matches!(status, 403 | 429 | 503) {
        return false;
    }
    let header_str = |name: &str| -> Option<String> {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_ascii_lowercase())
    };

    if headers.get("cf-ray").is_some() {
        return true;
    }
    if let Some(server) = header_str("server") {
        if server.contains("cloudflare") {
            return true;
        }
    }
    if let Some(mitigated) = header_str("cf-mitigated") {
        if mitigated.contains("challenge") {
            return true;
        }
    }
    false
}

fn headers_have_cookie_name(headers: &HeaderMap, name: &str) -> bool {
    headers
        .get(risuko_http::header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| cookie_header_has_name(raw, name))
}

fn cookie_header_has_name(raw: &str, name: &str) -> bool {
    raw.split(';')
        .filter_map(|kv| kv.split('=').next())
        .map(str::trim)
        .any(|cookie_name| cookie_name.eq_ignore_ascii_case(name))
}

fn effective_cookies_have_name(
    client: &Client,
    headers: &HeaderMap,
    uri: &str,
    name: &str,
) -> bool {
    if headers.contains_key(risuko_http::header::COOKIE) {
        return headers_have_cookie_name(headers, name);
    }
    url::Url::parse(uri)
        .ok()
        .and_then(|u| client.jar_cookies(&u))
        .and_then(|v| v.to_str().ok().map(|raw| cookie_header_has_name(raw, name)))
        .unwrap_or(false)
}

fn log_cloudflare_diagnostic(
    client: &Client,
    req_headers: &HeaderMap,
    resp_headers: &HeaderMap,
    uri: &str,
) {
    use risuko_http::header::{COOKIE, USER_AGENT};

    let sanitized_uri = match url::Url::parse(uri) {
        Ok(mut u) => {
            u.set_query(None);
            u.set_fragment(None);
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.to_string()
        }
        Err(_) => {
            let mut s = uri;
            if let Some(pos) = s.find('?') {
                s = &s[..pos];
            }
            if let Some(pos) = s.find('#') {
                s = &s[..pos];
            }
            s.to_string()
        }
    };

    let manual_cookie = req_headers
        .get(COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let effective_cookie = manual_cookie.or_else(|| {
        url::Url::parse(uri)
            .ok()
            .and_then(|u| client.jar_cookies(&u))
            .and_then(|v| v.to_str().ok().map(str::to_owned))
    });

    let (cookie_names, cookie_len, has_cf_clearance) = match effective_cookie {
        Some(raw) => {
            let names: Vec<&str> = raw
                .split(';')
                .filter_map(|kv| kv.split('=').next())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            let has_clearance = names.iter().any(|n| n.eq_ignore_ascii_case("cf_clearance"));
            (names.join(","), raw.len(), has_clearance)
        }
        None => ("<none>".to_string(), 0, false),
    };

    let sent_ua = req_headers
        .get(USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("<client-level>");

    let resp_str = |name: &str| -> String {
        resp_headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("<absent>")
            .to_string()
    };

    tracing::warn!(
        "cloudflare-diagnostic uri={sanitized_uri} \
         sent[cf_clearance={has_cf_clearance} cookie_names={cookie_names} \
         cookie_len={cookie_len} req_ua={sent_ua}] \
         resp[cf-ray={} cf-mitigated={} cf-cache-status={} server={}]",
        resp_str("cf-ray"),
        resp_str("cf-mitigated"),
        resp_str("cf-cache-status"),
        resp_str("server"),
    );
}

fn cloudflare_error(uri: &str, status: u16) -> String {
    let host = url::Url::parse(uri)
        .ok()
        .and_then(|u| u.host_str().map(|s| s.to_string()))
        .unwrap_or_else(|| "unknown".to_string());
    format!("{CLOUDFLARE_MARKER} host={host} status={status}")
}

fn loggable_headers(headers: &HeaderMap) -> String {
    headers
        .iter()
        .filter_map(|(name, value)| {
            let name_str = name.as_str();
            if matches!(
                name_str.to_lowercase().as_str(),
                "authorization" | "set-cookie" | "cookie" | "proxy-authorization"
            ) {
                None
            } else {
                Some(format!("{}: {:?}", name_str, value))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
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

async fn drain_response_body(resp: risuko_http::Response) {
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

pub(crate) fn initial_part_path(dir: &str, out: &str, uri: &str) -> PathBuf {
    let name = if out.is_empty() {
        sanitize_filename(&infer_filename_from_uri(uri))
    } else {
        sanitize_filename(out)
    };
    let part_name = if name.ends_with(PART_SUFFIX) {
        name
    } else {
        format!("{name}{PART_SUFFIX}")
    };
    Path::new(dir).join(part_name)
}

async fn cancellable_sleep(cancel_token: &CancellationToken, dur: std::time::Duration) -> bool {
    tokio::select! {
        _ = cancel_token.cancelled() => false,
        _ = tokio::time::sleep(dur) => true,
    }
}

fn same_origin(a: &str, b: &str) -> bool {
    match (url::Url::parse(a), url::Url::parse(b)) {
        (Ok(a), Ok(b)) => {
            a.scheme() == b.scheme()
                && a.host_str().map(str::to_ascii_lowercase)
                    == b.host_str().map(str::to_ascii_lowercase)
                && a.port_or_known_default() == b.port_or_known_default()
        }
        _ => false,
    }
}

fn cross_origin_headers(headers: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for name in [
        risuko_http::header::USER_AGENT,
        risuko_http::header::REFERER,
    ] {
        if let Some(v) = headers.get(&name) {
            out.insert(name, v.clone());
        }
    }
    out
}

fn reconnect_delay(attempt: u32) -> std::time::Duration {
    std::time::Duration::from_secs((1u64 << attempt.min(5)).min(30))
}

fn is_probe_transport_error(error: &str) -> bool {
    error.starts_with("Range probe request failed") || error == "Range probe timed out"
}

fn worth_one_more_probe(error: &str, took: std::time::Duration, has_fallback: bool) -> bool {
    match error.strip_prefix("Range probe HTTP error: ") {
        Some(status) => matches!(status, "429" | "500" | "502" | "503" | "504"),
        None => {
            !has_fallback
                && took < PROBE_QUICK_FAILURE
                && error.starts_with("Range probe request failed")
        }
    }
}

async fn probe_range_support(
    client: &Client,
    uri: &str,
    headers: &HeaderMap,
) -> Result<(ProbeResult, Option<risuko_http::Response>), String> {
    let resp = client
        .get(uri)
        .headers(headers.clone())
        .header(RANGE, "bytes=0-0")
        .header(ACCEPT_ENCODING, "identity")
        .send()
        .await
        .map_err(|e| format!("Range probe request failed: {e}"))?;

    let status = resp.status().as_u16();

    if looks_like_cloudflare_block(resp.headers(), status) {
        log_cloudflare_diagnostic(client, headers, resp.headers(), uri);
        let err = cloudflare_error(uri, status);
        drain_response_body(resp).await;
        return Err(err);
    }

    if status >= 400 {
        drain_response_body(resp).await;
        return Err(format!("Range probe HTTP error: {status}"));
    }

    tracing::debug!(
        "Range probe: uri={uri}, status={status}, accept-ranges={:?}, content-range={:?}, \
         content-length={:?}, content-encoding={:?}",
        resp.headers().get(ACCEPT_RANGES),
        resp.headers().get(CONTENT_RANGE),
        resp.headers().get(CONTENT_LENGTH),
        resp.headers().get(CONTENT_ENCODING),
    );

    let etag = resp
        .headers()
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let last_modified = resp
        .headers()
        .get(LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.to_string());
    let suggested_filename = filename_from_content_disposition(resp.headers());
    let content_type = content_type_from_headers(resp.headers());

    let no_range = ProbeResult {
        content_length: 0,
        etag: etag.clone(),
        last_modified: last_modified.clone(),
        suggested_filename: suggested_filename.clone(),
        content_type: content_type.clone(),
        range_supported: false,
        final_url: None,
    };

    let content_encoding = resp
        .headers()
        .get(CONTENT_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if !content_encoding.is_empty() && !content_encoding.eq_ignore_ascii_case("identity") {
        tracing::info!(
            "Range probe: Content-Encoding={content_encoding}; falling back to single connection"
        );
        return Ok((no_range, None));
    }
    // A one byte or Content-Range 200 may be the probed range rather than the file
    let whole_body = status == 200
        && resp.content_length() != Some(1)
        && resp.headers().get(CONTENT_RANGE).is_none();
    let transfer_encoding = resp
        .headers()
        .get(TRANSFER_ENCODING)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if transfer_encoding
        .split(',')
        .any(|t| t.trim().eq_ignore_ascii_case("chunked"))
    {
        tracing::info!("Range probe: Transfer-Encoding=chunked; falling back to single connection");
        return Ok((no_range, whole_body.then_some(resp)));
    }

    if status == 206 {
        let total = resp
            .headers()
            .get(CONTENT_RANGE)
            .and_then(|v| v.to_str().ok())
            .and_then(parse_content_range)
            .and_then(|cr| cr.total);
        if let Some(total) = total {
            let final_url = Some(resp.url().to_string());
            if resp.content_length().is_some_and(|n| n <= 1024) {
                let _ = resp.bytes_limited(1024).await;
            }
            let probe = ProbeResult {
                content_length: total,
                etag,
                last_modified,
                suggested_filename,
                content_type,
                range_supported: true,
                final_url,
            };
            return Ok((probe, None));
        }
        return Ok((no_range, None));
    }

    Ok((no_range, whole_body.then_some(resp)))
}

fn with_validators(
    req: risuko_http::RequestBuilder,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> risuko_http::RequestBuilder {
    let (name, value) = match (strong_etag(etag), last_modified) {
        (Some(etag), _) => (IF_MATCH, etag),
        (None, Some(last_modified)) => (IF_UNMODIFIED_SINCE, last_modified),
        (None, None) => return req,
    };
    match HeaderValue::from_str(value) {
        Ok(value) => req.header(name, value),
        Err(_) => req,
    }
}

fn strong_etag(etag: Option<&str>) -> Option<&str> {
    etag.filter(|etag| etags_strongly_equal(etag, etag))
}

fn etag_differs(resp: &risuko_http::Response, etag: Option<&str>) -> bool {
    let actual = resp.headers().get(ETAG).and_then(|v| v.to_str().ok());
    matches!((strong_etag(etag), actual), (Some(expected), Some(actual)) if !etags_strongly_equal(actual, expected))
}

async fn accepts_new_ranges(
    client: &Client,
    uri: &str,
    headers: &HeaderMap,
    offset: u64,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> Option<bool> {
    let probe = async {
        let req = client
            .get(uri)
            .headers(headers.clone())
            .header(ACCEPT_ENCODING, "identity")
            .header(RANGE, format!("bytes={offset}-{offset}"));
        let resp = with_validators(req, etag, last_modified)
            .send()
            .await
            .ok()?;
        let accepted = resp.status().as_u16() == 206 && !etag_differs(&resp, etag);
        if resp.content_length().is_some_and(|n| n <= 1024) {
            let _ = resp.bytes_limited(1024).await;
        }
        Some(accepted)
    };
    tokio::time::timeout(RECLAIM_STALL, probe).await.ok()?
}

fn is_http_scheme(uri: &str) -> bool {
    let lower = uri.get(..8).unwrap_or(uri).to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

fn endpoint_key(uri: &str) -> String {
    match url::Url::parse(uri) {
        Ok(u) => {
            let host = u.host_str().unwrap_or("").to_ascii_lowercase();
            match u.port_or_known_default() {
                Some(p) => format!("{host}:{p}"),
                None if host.is_empty() => uri.to_string(),
                None => host,
            }
        }
        Err(_) => uri.to_string(),
    }
}

struct PieceLease {
    mirror: usize,
    started: std::time::Instant,
    start_completed: u32,
    length: u32,
    completed: Arc<AtomicU32>,
    stop: CancellationToken,
    watch: Option<LeaseWatch>,
}

struct LaggingLease {
    piece: usize,
    mirror: usize,
    started: std::time::Instant,
}

struct LeaseWatch {
    seen: u32,
    moved_at: std::time::Instant,
    sample: Option<(std::time::Instant, u32)>,
    rate: Option<f64>,
}

impl PieceLease {
    fn mature(&self, now: std::time::Instant) -> bool {
        !self.stop.is_cancelled() && now.duration_since(self.started) >= RECLAIM_MIN_AGE
    }

    fn rate(&self, now: std::time::Instant) -> f64 {
        let done = self
            .completed
            .load(Ordering::Relaxed)
            .saturating_sub(self.start_completed);
        f64::from(done) / now.duration_since(self.started).as_secs_f64().max(0.001)
    }

    fn remaining(&self) -> f64 {
        f64::from(
            self.length
                .saturating_sub(self.completed.load(Ordering::Relaxed)),
        )
    }

    fn observe(&mut self, now: std::time::Instant) -> (std::time::Duration, Option<f64>) {
        let done = self.completed.load(Ordering::Relaxed);
        let watch = self.watch.get_or_insert(LeaseWatch {
            seen: self.start_completed,
            moved_at: self.started,
            sample: None,
            rate: None,
        });
        if done != watch.seen {
            watch.seen = done;
            watch.moved_at = now;
        }
        match watch.sample {
            None if done > self.start_completed => watch.sample = Some((now, done)),
            Some((at, bytes)) if now.saturating_duration_since(at) >= RECLAIM_RATE_WINDOW => {
                let secs = now.saturating_duration_since(at).as_secs_f64();
                watch.rate = Some(f64::from(done.saturating_sub(bytes)) / secs);
                watch.sample = Some((now, done));
            }
            _ => {}
        }
        (now.saturating_duration_since(watch.moved_at), watch.rate)
    }
}

struct MirrorPool {
    uris: Vec<String>,
    keys: Vec<String>,
    strategy: super::uri_selector::Strategy,
    stats: risuko_util::sync::Mutex<super::uri_selector::ServerStats>,
    active: risuko_util::sync::Mutex<std::collections::HashMap<String, usize>>,
    max_conn_per_server: usize,
    resolved: risuko_util::sync::Mutex<Vec<Option<String>>>,
    changed: AtomicBool,
    rebalance: bool,
    endgame: AtomicBool,
    leases: risuko_util::sync::Mutex<std::collections::HashMap<usize, PieceLease>>,
    settled: Vec<AtomicU64>,
    idle: AtomicUsize,
    reclaimed: risuko_util::sync::Mutex<
        std::collections::HashMap<(usize, usize), Option<std::time::Instant>>,
    >,
    throttle: Throttle,
}

impl MirrorPool {
    fn new(
        uris: Vec<String>,
        strategy: super::uri_selector::Strategy,
        max_conn_per_server: usize,
        probed: Option<(String, String)>,
    ) -> Self {
        let keys: Vec<String> = uris.iter().map(|u| endpoint_key(u)).collect();
        let rebalance = strategy != super::uri_selector::Strategy::Inorder
            && keys.iter().collect::<std::collections::HashSet<_>>().len() > 1;
        let resolved = uris
            .iter()
            .map(|u| match &probed {
                Some((orig, fin)) if orig == u && fin != u && is_http_scheme(fin) => {
                    Some(fin.clone())
                }
                _ => None,
            })
            .collect();
        let settled = uris.iter().map(|_| AtomicU64::new(0)).collect();
        Self {
            resolved: risuko_util::sync::Mutex::new(resolved),
            changed: AtomicBool::new(false),
            uris,
            keys,
            strategy,
            stats: risuko_util::sync::Mutex::new(super::uri_selector::ServerStats::default()),
            active: risuko_util::sync::Mutex::new(std::collections::HashMap::new()),
            max_conn_per_server: max_conn_per_server.max(1),
            rebalance,
            endgame: AtomicBool::new(false),
            leases: risuko_util::sync::Mutex::new(std::collections::HashMap::new()),
            settled,
            idle: AtomicUsize::new(0),
            reclaimed: risuko_util::sync::Mutex::new(std::collections::HashMap::new()),
            throttle: Throttle::unlimited(),
        }
    }

    fn distinct_endpoints(&self) -> usize {
        let mut s = std::collections::HashSet::new();
        for k in &self.keys {
            s.insert(k.as_str());
        }
        s.len().max(1)
    }

    fn has_live(&self) -> bool {
        !self.uris.is_empty()
    }

    fn acquire(&self) -> Option<(usize, String)> {
        let stats = self.stats.lock();
        let mut active = self.active.lock();
        let all_blacklisted = self.keys.iter().all(|k| stats.is_blacklisted(k));
        let eligible: Vec<usize> = (0..self.uris.len())
            .filter(|&i| {
                let k = &self.keys[i];
                let at_cap = active.get(k).copied().unwrap_or(0) >= self.max_conn_per_server;
                let blacklisted = !all_blacklisted && stats.is_blacklisted(k);
                !at_cap && !blacklisted
            })
            .collect();
        let chosen = *eligible.first()?;
        let active_of = |i: usize| active.get(&self.keys[i]).copied().unwrap_or(0);
        let ema_of = |i: usize| stats.get(&self.keys[i]).map(|s| s.ema_bps).unwrap_or(0.0);
        let chosen = if self.rebalance {
            let rates = self.rates(&stats, &self.leases.lock(), std::time::Instant::now());
            let by_rate = |a: &usize, b: &usize| {
                rates[*a]
                    .unwrap_or(0.0)
                    .partial_cmp(&rates[*b].unwrap_or(0.0))
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then(b.cmp(a))
            };
            let fastest = eligible
                .iter()
                .copied()
                .filter(|&i| rates[i].is_some())
                .max_by(by_rate);
            match fastest {
                Some(i) if self.endgame.load(Ordering::Acquire) => i,
                _ => {
                    let known_max = rates.iter().flatten().copied().fold(0.0, f64::max);
                    let fallback = if known_max > 0.0 { known_max } else { 1.0 };
                    let load = |i: usize| {
                        (active_of(i) + 1) as f64 / rates[i].unwrap_or(fallback).max(1.0)
                    };
                    *eligible
                        .iter()
                        .min_by(|&&a, &&b| {
                            load(a)
                                .partial_cmp(&load(b))
                                .unwrap_or(std::cmp::Ordering::Equal)
                                .then(a.cmp(&b))
                        })
                        .unwrap_or(&chosen)
                }
            }
        } else {
            match self.strategy {
                super::uri_selector::Strategy::Inorder => eligible[0],
                super::uri_selector::Strategy::Adaptive => *eligible
                    .iter()
                    .min_by(|&&a, &&b| {
                        active_of(a).cmp(&active_of(b)).then(
                            ema_of(b)
                                .partial_cmp(&ema_of(a))
                                .unwrap_or(std::cmp::Ordering::Equal),
                        )
                    })
                    .unwrap_or(&chosen),
                super::uri_selector::Strategy::Feedback => *eligible
                    .iter()
                    .min_by_key(|&&i| (active_of(i), i))
                    .unwrap_or(&chosen),
            }
        };
        let key = self.keys[chosen].clone();
        *active.entry(key.clone()).or_insert(0) += 1;
        Some((chosen, key))
    }

    fn target(&self, idx: usize, base: &HeaderMap) -> (String, HeaderMap, bool) {
        let cached = self.resolved.lock().get(idx).cloned().flatten();
        match cached {
            Some(url) => {
                let headers = if same_origin(&self.uris[idx], &url) {
                    base.clone()
                } else {
                    cross_origin_headers(base)
                };
                (url, headers, true)
            }
            None => (self.uris[idx].clone(), base.clone(), false),
        }
    }

    fn record_resolved(&self, idx: usize, final_url: &str) {
        if final_url != self.uris[idx] && is_http_scheme(final_url) {
            if let Some(slot) = self.resolved.lock().get_mut(idx) {
                *slot = Some(final_url.to_string());
            }
        }
    }

    fn forget_resolved(&self, idx: usize) {
        if let Some(slot) = self.resolved.lock().get_mut(idx) {
            *slot = None;
        }
    }

    fn release(&self, key: &str) {
        let mut active = self.active.lock();
        if let Some(c) = active.get_mut(key) {
            *c = c.saturating_sub(1);
        }
    }
    fn record_success(&self, key: &str, bytes: u64, secs: f64) {
        self.stats.lock().record_success(key, bytes, secs);
    }
    fn record_failure(&self, key: &str) {
        self.stats.lock().record_failure(key);
    }

    // Back off longer only once every endpoint is failing, so no other mirror is kept waiting
    fn retry_delay(&self, error: &str, retry_count: u32) -> std::time::Duration {
        let stats = self.stats.lock();
        let all_failing = self
            .keys
            .iter()
            .all(|k| stats.get(k).is_some_and(|s| s.fail_count > 0));
        if all_failing && error.starts_with("HTTP request failed") {
            reconnect_delay(retry_count)
        } else {
            std::time::Duration::from_secs(u64::from(retry_count))
        }
    }

    fn lease(&self, piece: usize, lease: PieceLease) {
        self.leases.lock().insert(piece, lease);
    }

    fn end_lease(&self, piece: usize) {
        let mut leases = self.leases.lock();
        if let Some(lease) = leases.remove(&piece) {
            let done = lease
                .completed
                .load(Ordering::Relaxed)
                .saturating_sub(lease.start_completed);
            if let Some(settled) = self.settled.get(lease.mirror) {
                settled.fetch_add(u64::from(done), Ordering::Relaxed);
            }
        }
    }

    fn mirror_usage(&self) -> Vec<(u64, u32, bool)> {
        let stats = self.stats.lock();
        let leases = self.leases.lock();
        let mut usage: Vec<(u64, u32, bool)> = self
            .settled
            .iter()
            .zip(&self.keys)
            .map(|(settled, key)| {
                (
                    settled.load(Ordering::Relaxed),
                    0,
                    stats.is_blacklisted(key),
                )
            })
            .collect();
        for lease in leases.values() {
            if let Some(slot) = usage.get_mut(lease.mirror) {
                let done = lease
                    .completed
                    .load(Ordering::Relaxed)
                    .saturating_sub(lease.start_completed);
                slot.0 += u64::from(done);
                slot.1 += 1;
            }
        }
        usage
    }

    fn rates(
        &self,
        stats: &super::uri_selector::ServerStats,
        leases: &std::collections::HashMap<usize, PieceLease>,
        now: std::time::Instant,
    ) -> Vec<Option<f64>> {
        let mut live: std::collections::HashMap<&str, (f64, u32)> =
            std::collections::HashMap::new();
        for lease in leases.values().filter(|l| l.mature(now)) {
            let entry = live
                .entry(self.keys[lease.mirror].as_str())
                .or_insert((0.0, 0));
            entry.0 += lease.rate(now);
            entry.1 += 1;
        }
        self.keys
            .iter()
            .map(|k| match live.get(k.as_str()) {
                Some(&(sum, n)) => Some(sum / f64::from(n)),
                None => stats.get(k).map(|s| s.ema_bps).filter(|&r| r > 0.0),
            })
            .collect()
    }

    fn has_room(
        &self,
        key: &str,
        stats: &super::uri_selector::ServerStats,
        active: &std::collections::HashMap<String, usize>,
    ) -> bool {
        !stats.is_blacklisted(key)
            && active.get(key).copied().unwrap_or(0) < self.max_conn_per_server
    }

    fn rebalance_tick(&self) -> bool {
        if !self.rebalance {
            return false;
        }
        if self.endgame.load(Ordering::Acquire) {
            self.reclaim_slowest()
        } else {
            self.shed_slow_connection()
        }
    }

    fn shed_slow_connection(&self) -> bool {
        let stats = self.stats.lock();
        let active = self.active.lock();
        let leases = self.leases.lock();
        let now = std::time::Instant::now();
        let rates = self.rates(&stats, &leases, now);
        let mut by_key: std::collections::HashMap<&str, f64> = std::collections::HashMap::new();
        for (i, rate) in rates.iter().enumerate() {
            if let Some(rate) = rate {
                by_key.insert(self.keys[i].as_str(), *rate);
            }
        }
        if by_key.len() < 2 {
            return false;
        }
        let best = by_key
            .iter()
            .filter(|(k, _)| self.has_room(k, &stats, &active))
            .map(|(_, &r)| r)
            .fold(0.0, f64::max);
        let rate_sum: f64 = by_key.values().sum();
        let total: usize = active.values().sum();
        if best <= 0.0 || rate_sum <= 0.0 {
            return false;
        }
        let over_share = |key: &str| {
            let Some(&rate) = by_key.get(key) else {
                return false;
            };
            let held = active.get(key).copied().unwrap_or(0);
            let share = (total as f64 * rate / rate_sum).ceil().max(1.0) as usize;
            rate * 2.0 < best && held > share
        };
        let victim = leases
            .iter()
            .filter(|(_, l)| l.mature(now) && over_share(&self.keys[l.mirror]))
            .min_by(|a, b| {
                a.1.rate(now)
                    .partial_cmp(&b.1.rate(now))
                    .unwrap_or(std::cmp::Ordering::Equal)
            });
        let Some((piece, lease)) = victim else {
            return false;
        };
        tracing::info!(
            "Moving piece {piece} off slow mirror {}",
            self.keys[lease.mirror]
        );
        lease.stop.cancel();
        true
    }

    fn lagging_leases(&self, now: std::time::Instant) -> Vec<LaggingLease> {
        let stats = self.stats.lock();
        let mut leases = self.leases.lock();
        let mut once = self.reclaimed.lock();
        let ema = self
            .keys
            .first()
            .and_then(|k| stats.get(k))
            .map_or(0.0, |s| s.ema_bps);
        let limit = tightest(
            self.throttle.global().limit_bps(),
            self.throttle.task().limit_bps(),
        );
        // Under a limit every connection waits its turn, which must not look like a stall
        let stall_after = reclaim_stall_after(limit, leases.len());
        let idle = self.endgame.load(Ordering::Acquire) && self.idle.load(Ordering::Acquire) > 0;
        let mut found = Vec::new();
        for (&piece, lease) in leases.iter_mut() {
            let (silent, recent) = lease.observe(now);
            let remaining = lease.remaining();
            if !idle || !lease.mature(now) || remaining <= 0.0 {
                continue;
            }
            // The limiter sets the rates under a limit, so they say nothing about the connection
            let lagging = limit == 0
                && ema > 0.0
                && recent.is_some_and(|rate| {
                    let eta_fresh = remaining / ema + RECLAIM_RECONNECT_SECS;
                    rate * 4.0 < ema && remaining / rate.max(1.0) > eta_fresh * 2.0
                });
            let key = (piece, lease.mirror);
            let due = once
                .get(&key)
                .is_none_or(|again| again.is_some_and(|at| now >= at));
            if (silent >= stall_after || lagging) && due {
                once.insert(key, None);
                found.push(LaggingLease {
                    piece,
                    mirror: lease.mirror,
                    started: lease.started,
                });
            }
        }
        found
    }

    fn stop_lease(&self, lagging: &LaggingLease) {
        let leases = self.leases.lock();
        if let Some(lease) = leases
            .get(&lagging.piece)
            .filter(|lease| lease.started == lagging.started)
        {
            tracing::info!(
                "Reclaiming piece {} from a lagging connection",
                lagging.piece
            );
            lease.stop.cancel();
        }
    }

    fn recheck_lease(&self, lagging: &LaggingLease) {
        let later = std::time::Instant::now() + RECLAIM_RECHECK;
        self.reclaimed
            .lock()
            .insert((lagging.piece, lagging.mirror), Some(later));
    }

    fn reclaim_slowest(&self) -> bool {
        let stats = self.stats.lock();
        let mut booked = self.active.lock().clone();
        let leases = self.leases.lock();
        let mut once = self.reclaimed.lock();
        let now = std::time::Instant::now();
        let rates = self.rates(&stats, &leases, now);
        let mut reclaimed = false;
        for (piece, lease) in leases.iter() {
            let remaining = lease.remaining();
            if !lease.mature(now) || remaining <= 0.0 {
                continue;
            }
            let victim_key = &self.keys[lease.mirror];
            let alt = (0..self.uris.len())
                .filter(|&i| {
                    let k = &self.keys[i];
                    k != victim_key && self.has_room(k, &stats, &booked)
                })
                .filter_map(|i| rates[i].map(|rate| (i, rate)))
                .max_by(|a, b| a.1.total_cmp(&b.1));
            let Some((alt, alt_rate)) = alt else {
                continue;
            };
            let eta_here = remaining / lease.rate(now).max(1.0);
            let eta_alt = remaining / alt_rate.max(f64::MIN_POSITIVE) + RECLAIM_RECONNECT_SECS;
            let key = (*piece, lease.mirror);
            if alt_rate > 0.0 && eta_here > eta_alt * 2.0 && !once.contains_key(&key) {
                once.insert(key, None);
                tracing::info!("Reclaiming piece {piece} from slow mirror {victim_key}");
                lease.stop.cancel();
                reclaimed = true;
                // A piece sent back to the slow mirror could not be reclaimed again
                *booked.entry(self.keys[alt].clone()).or_insert(0) += 1;
            }
        }
        reclaimed
    }
}

const MIRROR_SPEED_WINDOW: std::time::Duration = std::time::Duration::from_millis(500);

#[derive(Default)]
pub struct MirrorTracker {
    pool: risuko_util::sync::Mutex<Option<Arc<MirrorPool>>>,
    last: risuko_util::sync::Mutex<Vec<MirrorStat>>,
    sample: risuko_util::sync::Mutex<Option<(std::time::Instant, Vec<u64>)>>,
}

struct MirrorTrackerAttachment<'a>(&'a MirrorTracker);

impl Drop for MirrorTrackerAttachment<'_> {
    fn drop(&mut self) {
        self.0.detach();
    }
}

impl MirrorTracker {
    #[cfg(test)]
    pub(crate) fn with_stats(stats: Vec<MirrorStat>) -> Self {
        Self {
            last: risuko_util::sync::Mutex::new(stats),
            ..Self::default()
        }
    }

    fn attach(&self, pool: Arc<MirrorPool>) -> MirrorTrackerAttachment<'_> {
        *self.sample.lock() = None;
        *self.pool.lock() = Some(pool);
        MirrorTrackerAttachment(self)
    }

    fn clear(&self) {
        *self.pool.lock() = None;
        *self.sample.lock() = None;
        self.last.lock().clear();
    }

    fn detach(&self) {
        let mut stats = self.snapshot();
        for stat in &mut stats {
            stat.speed = 0;
            stat.connections = 0;
            if stat.state == MirrorState::Active {
                stat.state = MirrorState::Idle;
            }
        }
        *self.pool.lock() = None;
        *self.sample.lock() = None;
        *self.last.lock() = stats;
    }

    pub fn snapshot(&self) -> Vec<MirrorStat> {
        let Some(pool) = self.pool.lock().clone() else {
            return self.last.lock().clone();
        };
        let usage = pool.mirror_usage();
        let now = std::time::Instant::now();
        let mut last = self.last.lock();
        let mut sample = self.sample.lock();
        let speeds: Vec<u64> = match sample.as_ref() {
            Some((at, _)) if now.duration_since(*at) < MIRROR_SPEED_WINDOW => usage
                .iter()
                .enumerate()
                .map(|(i, _)| last.get(i).map(|s| s.speed).unwrap_or(0))
                .collect(),
            Some((at, prev)) if prev.len() == usage.len() => {
                let secs = now.duration_since(*at).as_secs_f64();
                let speeds = usage
                    .iter()
                    .zip(prev)
                    .map(|(u, p)| (u.0.saturating_sub(*p) as f64 / secs) as u64)
                    .collect();
                *sample = Some((now, usage.iter().map(|u| u.0).collect()));
                speeds
            }
            _ => {
                *sample = Some((now, usage.iter().map(|u| u.0).collect()));
                vec![0; usage.len()]
            }
        };
        let stats: Vec<MirrorStat> = pool
            .uris
            .iter()
            .zip(usage)
            .zip(speeds)
            .map(
                |((uri, (completed, connections, failing)), speed)| MirrorStat {
                    uri: uri.clone(),
                    completed,
                    speed,
                    connections,
                    state: if failing {
                        MirrorState::Failing
                    } else if connections > 0 {
                        MirrorState::Active
                    } else {
                        MirrorState::Idle
                    },
                },
            )
            .collect();
        *last = stats.clone();
        stats
    }
}

async fn run_multi_chunk(
    client: &Client,
    uris: &[String],
    strategy: super::uri_selector::Strategy,
    max_conn_per_server: usize,
    part_path: &Path,
    content_length: u64,
    split: usize,
    mirror_headers: &[HeaderMap],
    total: Arc<AtomicU64>,
    completed: Arc<AtomicU64>,
    speed: Arc<AtomicU64>,
    cancel_token: CancellationToken,
    filename: &str,
    dir_path: &Path,
    throttle: Throttle,
    expected_etag: Option<String>,
    expected_last_modified: Option<String>,
    validator_origin: Option<String>,
    chunk_completed: &[Arc<AtomicU64>],
    stall: StallWatchdog,
    falloc_mode: super::falloc::Mode,
    max_retries: u32,
    auto_rename: bool,
    idle_timeout: Option<std::time::Duration>,
    probed_url: Option<(String, String)>,
    integrity: (
        &Option<super::hasher::PieceChecksums>,
        &Option<super::hasher::WholeChecksum>,
    ),
    tracker: &MirrorTracker,
) -> Result<PathBuf, String> {
    total.store(content_length, Ordering::Relaxed);

    let pieced = chunk_meta_path(part_path).exists();
    let resumed_meta = load_piece_meta(
        part_path,
        content_length,
        &expected_etag,
        &expected_last_modified,
        &validator_origin,
    );
    let (meta_etag, meta_last_modified, meta_origin) = match &resumed_meta {
        Some(meta) if meta.validated_elsewhere(&validator_origin) => (
            meta.etag.clone(),
            meta.last_modified.clone(),
            meta.origin.clone(),
        ),
        _ => (
            expected_etag.clone(),
            expected_last_modified.clone(),
            validator_origin,
        ),
    };
    let piece_size = resumed_meta
        .as_ref()
        .map(|m| u64::from(m.piece_size))
        .unwrap_or_else(|| choose_piece_size(content_length, split));
    let queue = Arc::new(PieceQueue::with_piece_size(content_length, piece_size));
    tracing::info!(
        "Multi-piece download: {} pieces ({} KiB each), {} workers, {} bytes total",
        queue.pieces.len(),
        piece_size / 1024,
        split,
        content_length
    );

    let mut total_resumed: u64 = 0;
    if let Some(meta) = resumed_meta {
        for pp in &meta.pieces {
            if let Some(p) = queue.pieces.get(pp.i as usize) {
                let c = std::cmp::min(pp.c, p.length);
                p.completed.store(c, Ordering::Relaxed);
                total_resumed += c as u64;
                if c == p.length {
                    queue.complete(pp.i as usize);
                }
            }
        }
        tracing::info!("Resuming multi-piece download: {total_resumed}/{content_length} bytes");
    }
    completed.store(total_resumed, Ordering::Relaxed);
    for cc in chunk_completed {
        cc.store(0, Ordering::Relaxed);
    }

    let file = {
        let f = fs::OpenOptions::new()
            .create(true)
            .write(true)
            .truncate(false)
            .open(part_path)
            .map_err(|e| format!("Failed to create file: {e}"))?;
        let meta = snapshot_piece_meta(
            &queue,
            content_length,
            &meta_etag,
            &meta_last_modified,
            &meta_origin,
        );
        let part = part_path.to_path_buf();
        let f = tokio::task::spawn_blocking(move || {
            preallocate_part(&f, &part, &meta, pieced, |f| {
                super::falloc::allocate(f, content_length, falloc_mode)
            })
            .map(|_| f)
        })
        .await
        .map_err(|e| format!("pre-allocation task failed: {e}"))?
        .map_err(|e| format!("Failed to pre-allocate file: {e}"))?;
        resume_meta::delete(part_path);
        Arc::new(f)
    };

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

    let save_part = part_path.to_path_buf();
    let save_file = Arc::clone(&file);
    let save_queue = Arc::clone(&queue);
    let save_etag = meta_etag.clone();
    let save_lm = meta_last_modified.clone();
    let save_origin = meta_origin.clone();
    let save_cancel = cancel_token.clone();
    let save_stop = CancellationToken::new();
    let save_stop_rx = save_stop.clone();
    let save_completed = completed.clone();
    let save_task = tokio::spawn(async move {
        let mut last_saved = save_completed.load(Ordering::Relaxed);
        let mut tick = tokio::time::interval(META_SAVE_INTERVAL);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tick.tick().await;
        loop {
            tokio::select! {
                _ = save_cancel.cancelled() => break,
                _ = save_stop_rx.cancelled() => break,
                _ = tick.tick() => {
                    let now = save_completed.load(Ordering::Relaxed);
                    if now == last_saved {
                        continue;
                    }
                    last_saved = now;
                    let (part, file, queue, etag, lm, origin) = (
                        save_part.clone(),
                        Arc::clone(&save_file),
                        Arc::clone(&save_queue),
                        save_etag.clone(),
                        save_lm.clone(),
                        save_origin.clone(),
                    );
                    let _ = tokio::task::spawn_blocking(move || {
                        let meta =
                            snapshot_piece_meta(&queue, content_length, &etag, &lm, &origin);
                        if risuko_util::sync_data(&file).is_err() {
                            return;
                        }
                        let _ = write_piece_meta(&part, &meta);
                    })
                    .await;
                }
            }
        }
    });

    let multi_mirror = uris.len() > 1;
    let mut pool = MirrorPool::new(uris.to_vec(), strategy, max_conn_per_server, probed_url);
    pool.throttle = throttle.clone();
    let pool = Arc::new(pool);
    let worker_token = cancel_token.child_token();
    let _tracked = tracker.attach(Arc::clone(&pool));
    let mirror_headers = Arc::new(mirror_headers.to_vec());
    let piece_etag = if multi_mirror {
        None
    } else {
        expected_etag.clone()
    };
    let piece_last_modified = if multi_mirror {
        None
    } else {
        expected_last_modified.clone()
    };
    let expected_total = Some(content_length);
    let effective_workers = split
        .min(max_conn_per_server.saturating_mul(pool.distinct_endpoints()))
        .max(1);
    let single_endpoint = pool.distinct_endpoints() == 1 && effective_workers > 1;
    let balancer = (pool.rebalance || single_endpoint).then(|| {
        let pool = Arc::clone(&pool);
        let stop = worker_token.clone();
        let client = client.clone();
        let mirror_headers = Arc::clone(&mirror_headers);
        let queue = Arc::clone(&queue);
        let etag = piece_etag.clone();
        let last_modified = piece_last_modified.clone();
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(RECLAIM_CHECK_INTERVAL);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
            let rebalance = async {
                loop {
                    tick.tick().await;
                    pool.rebalance_tick();
                    if !single_endpoint {
                        continue;
                    }
                    for lagging in pool.lagging_leases(std::time::Instant::now()) {
                        let headers = mirror_headers
                            .get(lagging.mirror)
                            .or_else(|| mirror_headers.first());
                        let Some(headers) = headers else { continue };
                        let (uri, headers, _) = pool.target(lagging.mirror, headers);
                        let offset = queue.pieces[lagging.piece].offset;
                        // An expired link refuses new requests but keeps serving the open ones
                        let accepted = accepts_new_ranges(
                            &client,
                            &uri,
                            &headers,
                            offset,
                            etag.as_deref(),
                            last_modified.as_deref(),
                        );
                        match accepted.await {
                            Some(true) => pool.stop_lease(&lagging),
                            Some(false) => {}
                            None => pool.recheck_lease(&lagging),
                        }
                    }
                }
            };
            tokio::select! {
                _ = stop.cancelled() => {}
                () = rebalance => {}
            }
        })
    });

    let mut workers = futures_util::stream::FuturesUnordered::new();
    for w in 0..effective_workers {
        let client = client.clone();
        let pool = Arc::clone(&pool);
        let mirror_headers = Arc::clone(&mirror_headers);
        let file = Arc::clone(&file);
        let queue = Arc::clone(&queue);
        let completed = Arc::clone(&completed);
        let cancel_token = worker_token.clone();
        let throttle = throttle.clone();
        let etag = piece_etag.clone();
        let lm = piece_last_modified.clone();
        let wc = chunk_completed.get(w).cloned();

        workers.push(tokio::spawn(async move {
            piece_worker(
                w,
                &client,
                pool,
                &mirror_headers,
                file,
                queue,
                completed,
                cancel_token,
                throttle,
                etag,
                lm,
                expected_total,
                wc,
                max_retries,
                idle_timeout,
            )
            .await
        }));
    }

    let mut errors = Vec::new();
    while let Some(result) = workers.next().await {
        match result {
            Ok(Ok(())) => {}
            Ok(Err(e)) => errors.push(e),
            Err(e) => errors.push(format!("Worker task panicked: {e}")),
        }
    }

    speed_task.abort();
    if let Some(balancer) = balancer {
        balancer.abort();
    }
    // Let the save task finish so no save lands after delete_chunk_meta below
    save_stop.cancel();
    let _ = save_task.await;
    speed.store(0, Ordering::Relaxed);

    if pool.changed.load(Ordering::Acquire) {
        let _ = fs::remove_file(part_path);
        delete_chunk_meta(part_path);
        return Err(format!(
            "Download will retry: {STALE_PART_REMOVED} (server file changed)"
        ));
    }

    if stall.flag.load(Ordering::Acquire) {
        let meta = snapshot_piece_meta(
            &queue,
            content_length,
            &meta_etag,
            &meta_last_modified,
            &meta_origin,
        );
        if sync_file(&file).await.is_ok() {
            let part = part_path.to_path_buf();
            let _ = tokio::task::spawn_blocking(move || write_piece_meta(&part, &meta)).await;
        }
        return Err(format!(
            "Download stalled: speed below {} B/s for {}s",
            stall.lowest_speed,
            stall.timeout.as_secs(),
        ));
    }

    if !errors.is_empty() {
        let meta = snapshot_piece_meta(
            &queue,
            content_length,
            &meta_etag,
            &meta_last_modified,
            &meta_origin,
        );
        if sync_file(&file).await.is_ok() {
            let part = part_path.to_path_buf();
            let _ = tokio::task::spawn_blocking(move || write_piece_meta(&part, &meta)).await;
        }

        if errors.iter().all(|e| e.contains("cancelled")) {
            return Err("Download cancelled".to_string());
        }
        if !queue.is_finished() {
            let real_errors: Vec<&String> =
                errors.iter().filter(|e| !e.contains("cancelled")).collect();
            if !real_errors.is_empty() {
                return Err(real_errors
                    .iter()
                    .map(|e| e.as_str())
                    .collect::<Vec<_>>()
                    .join("; "));
            }
        }
    }

    // Sync before deleting the sidecar; on failure abort so the sidecar survives
    if let Err(e) = sync_file(&file).await {
        return Err(format!("fsync before rename failed: {e}"));
    }
    // A pause from here on keeps the part, so the sidecar has to list every piece
    if integrity.0.is_some() || integrity.1.is_some() || cancel_token.is_cancelled() {
        let meta = snapshot_piece_meta(
            &queue,
            content_length,
            &meta_etag,
            &meta_last_modified,
            &meta_origin,
        );
        let part = part_path.to_path_buf();
        let _ = tokio::task::spawn_blocking(move || write_piece_meta(&part, &meta)).await;
    }
    if let Err(e) = verify_output(
        part_path,
        content_length,
        integrity.0,
        integrity.1,
        &cancel_token,
    )
    .await
    {
        if e != VERIFY_CANCELLED {
            delete_chunk_meta(part_path);
        }
        return Err(e);
    }
    if cancel_token.is_cancelled() {
        return Err(VERIFY_CANCELLED.to_string());
    }
    tracing::debug!("run_multi_chunk finalizing: part_path={part_path:?}, filename={filename:?}");
    let path = finalize_download(part_path, filename, dir_path, auto_rename)?;
    delete_chunk_meta(part_path);
    Ok(path)
}

fn http_error_status(error: &str) -> Option<u16> {
    error.strip_prefix("HTTP error: ")?.trim().parse().ok()
}

fn charge_retry_if_no_progress(retry_count: &mut u32, downloaded: u64) -> bool {
    if downloaded > 0 {
        *retry_count = 0;
        false
    } else {
        *retry_count = retry_count.saturating_add(1);
        true
    }
}

fn partial_error_backoff(error_streak: u32) -> std::time::Duration {
    PARTIAL_ERROR_BACKOFF_STEP
        .saturating_mul(error_streak.max(1))
        .min(PARTIAL_ERROR_BACKOFF_MAX)
}

#[derive(Debug, PartialEq, Eq)]
enum PieceDownloadError {
    Cancelled,
    Changed(String),
    Source(String),
    Storage(String),
}

#[allow(clippy::too_many_arguments)]
async fn piece_worker(
    worker_id: usize,
    client: &Client,
    pool: Arc<MirrorPool>,
    mirror_headers: &[HeaderMap],
    file: Arc<std::fs::File>,
    queue: Arc<PieceQueue>,
    completed: Arc<AtomicU64>,
    cancel_token: CancellationToken,
    throttle: Throttle,
    expected_etag: Option<String>,
    expected_last_modified: Option<String>,
    expected_total: Option<u64>,
    worker_completed: Option<Arc<AtomicU64>>,
    max_retries: u32,
    idle_timeout: Option<std::time::Duration>,
) -> Result<(), String> {
    let mut retry_count: u32 = 0;
    let mut source_error_streak: u32 = 0;
    loop {
        if cancel_token.is_cancelled() {
            return Err("Download cancelled".to_string());
        }

        let idx = match queue.claim_next() {
            Some(i) => i,
            None if queue.has_inflight() => {
                pool.endgame.store(true, Ordering::Release);
                pool.idle.fetch_add(1, Ordering::AcqRel);
                tokio::select! {
                    _ = cancel_token.cancelled() => return Err("Download cancelled".to_string()),
                    _ = queue.wait_for_change() => {}
                }
                pool.idle.fetch_sub(1, Ordering::AcqRel);
                continue;
            }
            None => return Ok(()),
        };

        let piece_offset = queue.pieces[idx].offset;
        let piece_length = queue.pieces[idx].length;
        let piece_completed = Arc::clone(&queue.pieces[idx].completed);

        let already = piece_completed.load(Ordering::Relaxed);
        if already >= piece_length {
            queue.complete(idx);
            continue;
        }

        let range = ChunkRange::new(
            piece_offset + already as u64,
            piece_offset + piece_length as u64 - 1,
        );

        let (mirror_idx, mirror_key) = loop {
            match pool.acquire() {
                Some(picked) => break picked,
                None => {
                    if !pool.has_live() {
                        queue.release(idx);
                        return Err(format!(
                            "Worker {worker_id}: all mirrors failed on piece {idx}"
                        ));
                    }
                    if cancel_token.is_cancelled() {
                        queue.release(idx);
                        return Err("Download cancelled".to_string());
                    }
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            }
        };
        let base_headers = match mirror_headers
            .get(mirror_idx)
            .or_else(|| mirror_headers.first())
        {
            Some(h) => h,
            None => {
                pool.release(&mirror_key);
                queue.release(idx);
                return Err(format!("Worker {worker_id}: no mirror headers available"));
            }
        };
        let (uri, headers, used_resolved) = pool.target(mirror_idx, base_headers);
        let headers = &headers;
        let started = std::time::Instant::now();
        let mut observed_url: Option<String> = None;
        let transfer = cancel_token.child_token();
        pool.lease(
            idx,
            PieceLease {
                mirror: mirror_idx,
                started,
                start_completed: already,
                length: piece_length,
                completed: Arc::clone(&piece_completed),
                stop: transfer.clone(),
                watch: None,
            },
        );

        let outcome = download_piece_stream(
            client,
            &uri,
            headers,
            range,
            &file,
            &completed,
            &transfer,
            &throttle,
            expected_etag.as_deref(),
            expected_last_modified.as_deref(),
            worker_completed.as_ref(),
            &piece_completed,
            expected_total,
            idle_timeout,
            &mut observed_url,
        )
        .await;
        pool.end_lease(idx);
        pool.release(&mirror_key);
        if !used_resolved {
            if let Some(final_url) = observed_url.as_deref() {
                pool.record_resolved(mirror_idx, final_url);
            }
        }

        let now_completed = piece_completed.load(Ordering::Relaxed);
        let downloaded = (now_completed as u64).saturating_sub(already as u64);

        if matches!(outcome, Err(PieceDownloadError::Cancelled)) && !cancel_token.is_cancelled() {
            if downloaded > 0 {
                pool.record_success(&mirror_key, downloaded, started.elapsed().as_secs_f64());
            }
            if now_completed >= piece_length {
                queue.complete(idx);
            } else {
                queue.release(idx);
            }
            continue;
        }

        match outcome {
            Ok(()) => {
                source_error_streak = 0;
                if now_completed >= piece_length {
                    pool.record_success(&mirror_key, downloaded, started.elapsed().as_secs_f64());
                    queue.complete(idx);
                    retry_count = 0;
                } else if now_completed > already {
                    pool.record_success(&mirror_key, downloaded, started.elapsed().as_secs_f64());
                    queue.release(idx);
                    retry_count = 0;
                } else {
                    queue.release(idx);
                    charge_retry_if_no_progress(&mut retry_count, downloaded);
                    if retry_count > max_retries {
                        return Err(format!(
                            "Worker {worker_id} failed after {max_retries} retries on \
                             piece {idx}: server closed stream early"
                        ));
                    }
                    tracing::warn!(
                        "Worker {worker_id} piece {idx} attempt \
                         {retry_count}/{max_retries}: early EOF, will retry"
                    );
                    if !cancellable_sleep(
                        &cancel_token,
                        std::time::Duration::from_secs(retry_count as u64),
                    )
                    .await
                    {
                        return Err("Download cancelled".to_string());
                    }
                }
            }
            Err(PieceDownloadError::Cancelled) => {
                queue.release(idx);
                return Err("Download cancelled".to_string());
            }
            Err(PieceDownloadError::Changed(error)) => {
                queue.release(idx);
                pool.changed.store(true, Ordering::Release);
                cancel_token.cancel();
                return Err(format!("Worker {worker_id}: {error}"));
            }
            Err(PieceDownloadError::Storage(error)) => {
                queue.release(idx);
                return Err(format!(
                    "Worker {worker_id} local storage failure on piece {idx}: {error}"
                ));
            }
            Err(PieceDownloadError::Source(error)) => {
                queue.release(idx);
                if used_resolved && matches!(http_error_status(&error), Some(401 | 403 | 404 | 410))
                {
                    tracing::debug!("Cached redirect target rejected ({error}); re-resolving");
                    pool.forget_resolved(mirror_idx);
                    continue;
                }
                source_error_streak = source_error_streak.saturating_add(1);
                if !charge_retry_if_no_progress(&mut retry_count, downloaded) {
                    pool.record_success(&mirror_key, downloaded, started.elapsed().as_secs_f64());
                    let backoff = partial_error_backoff(source_error_streak);
                    tracing::warn!(
                        "Worker {worker_id} piece {idx} on {mirror_key} failed after writing \
                         {downloaded} bytes: {error}; retry budget reset, retrying in {}ms",
                        backoff.as_millis()
                    );
                    if !cancellable_sleep(&cancel_token, backoff).await {
                        return Err("Download cancelled".to_string());
                    }
                    continue;
                }
                pool.record_failure(&mirror_key);
                if retry_count > max_retries {
                    return Err(format!(
                        "Worker {worker_id} failed after {max_retries} retries on \
                         piece {idx}: {error}"
                    ));
                }
                tracing::warn!(
                    "Worker {worker_id} piece {idx} on {mirror_key} attempt \
                     {retry_count}/{max_retries}: {error}, will retry"
                );
                let delay = pool.retry_delay(&error, retry_count);
                // A long back-off must not hold up a download the other workers finished
                tokio::select! {
                    _ = queue.wait_until_finished() => {}
                    slept = cancellable_sleep(&cancel_token, delay) => {
                        if !slept {
                            return Err("Download cancelled".to_string());
                        }
                    }
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn download_piece_stream(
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
enum IdleError {
    Cancelled,
    TimedOut,
}

async fn with_idle_timeout<T>(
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

#[derive(Debug, PartialEq, Eq)]
struct ContentRange {
    start: u64,
    end: u64,
    total: Option<u64>,
}

fn parse_content_range(value: &str) -> Option<ContentRange> {
    let value = value.trim();
    let (unit, rest) = value.split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (span, total) = rest.trim().split_once('/')?;
    let (start, end) = span.split_once('-')?;
    let start = start.trim().parse::<u64>().ok()?;
    let end = end.trim().parse::<u64>().ok()?;
    if end < start {
        return None;
    }
    let total = match total.trim() {
        "*" => None,
        t => Some(t.parse::<u64>().ok()?),
    };
    Some(ContentRange { start, end, total })
}

fn parse_size_option(value: Option<&Value>) -> Option<u64> {
    let v = value?;
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    let s = v.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    let (num, mult): (&str, u64) = match s.as_bytes().last() {
        Some(b'K') | Some(b'k') => (&s[..s.len() - 1], 1024),
        Some(b'M') | Some(b'm') => (&s[..s.len() - 1], 1024 * 1024),
        Some(b'G') | Some(b'g') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1),
    };
    num.trim().parse::<u64>().ok()?.checked_mul(mult)
}

fn pwrite_all(file: &std::fs::File, offset: u64, buf: &[u8]) -> std::io::Result<()> {
    risuko_util::pwrite_all(file, offset, buf)
}

async fn sync_file(file: &Arc<std::fs::File>) -> Result<(), String> {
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

fn is_transient_single_error(e: &str, sole_source: bool) -> bool {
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

fn reclaim_stall_after(limit: u64, active_leases: usize) -> std::time::Duration {
    match limit {
        0 => RECLAIM_STALL,
        limit => RECLAIM_STALL.max(
            std::time::Duration::try_from_secs_f64(
                4.0 * active_leases as f64 * Throttle::quantum_for(limit) as f64 / limit as f64,
            )
            .unwrap_or(std::time::Duration::MAX),
        ),
    }
}

async fn run_single_download(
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

fn unsatisfied_range_total(headers: &HeaderMap) -> Option<u64> {
    let v = headers.get(CONTENT_RANGE)?.to_str().ok()?.trim();
    let rest = v.strip_prefix("bytes")?.trim_start().strip_prefix("*/")?;
    rest.trim().parse().ok()
}

async fn verify_part(
    part_path: &Path,
    integrity: (
        &Option<super::hasher::PieceChecksums>,
        &Option<super::hasher::WholeChecksum>,
    ),
    cancel: &CancellationToken,
) -> Result<(), String> {
    if integrity.0.is_none() && integrity.1.is_none() {
        return Ok(());
    }
    let len = match fs::metadata(part_path) {
        Ok(meta) => meta.len(),
        Err(e) => {
            let _ = fs::remove_file(part_path);
            return Err(format!("stat for verify: {e}"));
        }
    };
    verify_output(part_path, len, integrity.0, integrity.1, cancel).await
}

pub(super) fn spawn_speed_tracker(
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

async fn run_speed_tracker(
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

fn finalize_download(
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
        super::util::dedup_path(dir_path, &final_name)
    } else {
        dir_path.join(&final_name)
    };
    tracing::debug!(
        "finalize_download: part_path={part_path:?}, filename={filename:?}, final_path={final_path:?}"
    );
    if part_path != final_path {
        fs::rename(part_path, &final_path).map_err(|e| format!("Failed to rename: {e}"))?;
    }
    Ok(final_path)
}

fn apply_remote_file_time(path: &Path, last_modified_str: &str) {
    if let Some(time) = parse_http_date(last_modified_str) {
        if let Err(e) = set_file_mtime(path, time) {
            tracing::warn!("Failed to set remote file time on {}: {e}", path.display());
        } else {
            tracing::info!(
                "Set remote file time on {}: {last_modified_str}",
                path.display()
            );
        }
    } else {
        tracing::warn!("Could not parse Last-Modified header: {last_modified_str}");
    }
}

fn parse_http_date(s: &str) -> Option<std::time::SystemTime> {
    httpdate::parse_http_date(s.trim()).ok()
}

fn set_file_mtime(path: &Path, time: std::time::SystemTime) -> std::io::Result<()> {
    let times = fs::FileTimes::new().set_modified(time);

    #[cfg(windows)]
    let file = {
        use std::os::windows::fs::OpenOptionsExt;

        const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x02000000;
        fs::OpenOptions::new()
            .write(true)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)?
    };

    #[cfg(not(windows))]
    let file = fs::File::open(path).or_else(|_| fs::OpenOptions::new().write(true).open(path))?;

    file.set_times(times)
}

fn adopt_suggested_filename(
    suggested: &str,
    current_filename: &str,
    current_part_path: &Path,
    dir_path: &Path,
) -> Option<(String, std::path::PathBuf)> {
    let candidate = sanitize_filename(suggested);
    tracing::debug!(
        "adopt_suggested_filename: candidate={candidate:?}, current={current_filename:?}, \
         current_part={current_part_path:?}"
    );
    if candidate.is_empty() || candidate == current_filename {
        tracing::debug!("adopt_suggested_filename: rejected (empty or same name)");
        return None;
    }
    let current_has_bytes = current_part_path.exists()
        && fs::metadata(current_part_path)
            .map(|m| m.len() > 0)
            .unwrap_or(false);
    tracing::debug!("adopt_suggested_filename: current_has_bytes={current_has_bytes}");
    if current_has_bytes {
        tracing::debug!("adopt_suggested_filename: rejected (current .part has bytes)");
        return None;
    }
    let new_part = if candidate.ends_with(PART_SUFFIX) {
        dir_path.join(&candidate)
    } else {
        dir_path.join(format!("{candidate}{PART_SUFFIX}"))
    };
    let new_part_has_bytes = new_part != current_part_path
        && new_part.exists()
        && fs::metadata(&new_part)
            .map(|m| m.len() > 0)
            .unwrap_or(false);
    tracing::debug!(
        "adopt_suggested_filename: new_part={new_part:?}, new_part_has_bytes={new_part_has_bytes}"
    );
    if new_part_has_bytes {
        tracing::debug!("adopt_suggested_filename: rejected (target .part has bytes)");
        return None;
    }
    tracing::debug!("adopt_suggested_filename: accepted -> {candidate:?}, {new_part:?}");
    Some((candidate, new_part))
}

fn adopt_content_type_extension(
    current_filename: &str,
    content_type: &str,
    current_part_path: &Path,
    dir_path: &Path,
) -> Option<(String, std::path::PathBuf)> {
    let candidate = filename_with_content_type_extension(current_filename, Some(content_type))?;
    let new_part = dir_path.join(format!("{candidate}{PART_SUFFIX}"));
    if current_part_path.exists()
        && fs::metadata(current_part_path)
            .map(|m| m.len() > 0)
            .unwrap_or(false)
    {
        return Some((candidate, current_part_path.to_path_buf()));
    }
    if new_part != current_part_path
        && new_part.exists()
        && fs::metadata(&new_part)
            .map(|m| m.len() > 0)
            .unwrap_or(false)
    {
        return None;
    }
    Some((candidate, new_part))
}

fn filename_with_content_type_extension(
    filename: &str,
    content_type: Option<&str>,
) -> Option<String> {
    if filename_has_extension(filename) {
        return None;
    }
    let ext = extension_from_content_type(content_type?)?;
    let base = filename.strip_suffix(PART_SUFFIX).unwrap_or(filename);
    Some(format!("{base}.{ext}"))
}

fn filename_has_extension(filename: &str) -> bool {
    let base = filename.strip_suffix(PART_SUFFIX).unwrap_or(filename);
    Path::new(base)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| !ext.trim().is_empty())
        .unwrap_or(false)
}

fn content_type_from_headers(headers: &HeaderMap) -> Option<String> {
    let value = headers.get(CONTENT_TYPE)?.to_str().ok()?;
    let mime = value.split(';').next()?.trim().to_ascii_lowercase();
    if mime.is_empty() {
        None
    } else {
        Some(mime)
    }
}

fn extension_from_content_type(content_type: &str) -> Option<&'static str> {
    match content_type {
        "image/png" => Some("png"),
        "image/jpeg" | "image/jpg" => Some("jpg"),
        "image/gif" => Some("gif"),
        "image/webp" => Some("webp"),
        "image/bmp" => Some("bmp"),
        "image/svg+xml" => Some("svg"),
        "image/avif" => Some("avif"),
        "video/mp4" => Some("mp4"),
        "video/x-matroska" => Some("mkv"),
        "video/webm" => Some("webm"),
        "video/quicktime" => Some("mov"),
        "video/x-msvideo" => Some("avi"),
        "audio/mpeg" => Some("mp3"),
        "audio/aac" => Some("aac"),
        "audio/ogg" => Some("ogg"),
        "audio/wav" | "audio/x-wav" => Some("wav"),
        "audio/flac" => Some("flac"),
        "application/pdf" => Some("pdf"),
        "application/zip" => Some("zip"),
        "application/gzip" => Some("gz"),
        "application/x-7z-compressed" => Some("7z"),
        "application/vnd.rar" => Some("rar"),
        "application/json" => Some("json"),
        "application/xml" | "text/xml" => Some("xml"),
        "application/x-bittorrent" => Some("torrent"),
        "text/plain" => Some("txt"),
        "text/html" => Some("html"),
        "text/css" => Some("css"),
        "text/csv" => Some("csv"),
        "text/vtt" => Some("vtt"),
        _ => None,
    }
}

pub fn infer_filename_from_uri(uri: &str) -> String {
    let without_hash = uri.split('#').next().unwrap_or(uri);
    let without_query = without_hash.split('?').next().unwrap_or(without_hash);
    let candidate = without_query.rsplit('/').next().unwrap_or("").trim();
    if candidate.is_empty() || !candidate.contains('.') {
        "download".to_string()
    } else {
        url_decode(candidate)
    }
}

fn is_placeholder_download_name(name: &str) -> bool {
    if name == "download" {
        return true;
    }
    let Some(rest) = name.strip_prefix("download-") else {
        return false;
    };
    !rest.is_empty() && rest.chars().all(|c| c.is_ascii_hexdigit())
}

pub fn filename_from_content_disposition(headers: &HeaderMap) -> Option<String> {
    let raw_bytes = headers.get("content-disposition")?.as_bytes();
    let raw = String::from_utf8_lossy(raw_bytes);

    let mut star_value: Option<String> = None;
    let mut plain_value: Option<String> = None;

    for part in raw.split(';') {
        let part = part.trim();
        if let Some(rest) = part
            .strip_prefix("filename*=")
            .or_else(|| part.strip_prefix("FILENAME*="))
        {
            if let Some(encoded) = rest
                .split_once('\'')
                .and_then(|(_charset, remainder)| remainder.split_once('\''))
                .map(|(_lang, encoded)| encoded)
            {
                star_value = Some(url_decode(encoded.trim_matches('"')));
            }
        } else if let Some(rest) = part
            .strip_prefix("filename=")
            .or_else(|| part.strip_prefix("FILENAME="))
            .or_else(|| part.strip_prefix("Filename="))
        {
            let val = rest.trim().trim_matches('"').trim_matches('\'');
            if !val.is_empty() {
                plain_value = Some(url_decode(val));
            }
        }
    }

    let candidate = star_value.or(plain_value)?;
    let trimmed = candidate.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(sanitize_filename(trimmed))
    }
}

fn url_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(s)
        .decode_utf8_lossy()
        .into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn loggable_headers_leave_out_credentials() {
        let mut map = HeaderMap::new();
        map.insert(
            "set-cookie",
            HeaderValue::from_static("sid=cookie-secret-1"),
        );
        map.insert(
            "Authorization",
            HeaderValue::from_static("Bearer token-secret-2"),
        );
        map.insert("cookie", HeaderValue::from_static("jar=cookie-secret-3"));
        map.insert(
            "proxy-authorization",
            HeaderValue::from_static("Basic proxy-secret-4"),
        );
        map.insert("content-type", HeaderValue::from_static("text/html"));
        let text = loggable_headers(&map);
        assert!(text.contains("content-type"), "{text}");
        for secret in [
            "cookie-secret-1",
            "token-secret-2",
            "cookie-secret-3",
            "proxy-secret-4",
        ] {
            assert!(!text.contains(secret), "{text}");
        }
    }

    #[test]
    fn temporary_http_statuses_are_retried_on_a_single_connection() {
        for status in [
            "412 Precondition Failed",
            "429 Too Many Requests",
            "503 Service Unavailable",
        ] {
            assert!(is_transient_single_error(
                &format!("HTTP error: {status}"),
                true
            ));
        }
        for status in [
            "403 Forbidden",
            "404 Not Found",
            "416 Range Not Satisfiable",
        ] {
            assert!(!is_transient_single_error(
                &format!("HTTP error: {status}"),
                true
            ));
        }
        assert!(!is_transient_single_error(
            "HTTP error: 503 Service Unavailable",
            false
        ));
        assert!(is_transient_single_error(
            "HTTP error: 412 Precondition Failed",
            false
        ));
    }

    #[test]
    fn scoped_cookies_are_not_sent_to_other_hosts() {
        let mut base = HeaderMap::new();
        base.insert(
            risuko_http::header::COOKIE,
            HeaderValue::from_static("sid=1"),
        );
        let mut options = Map::new();
        options.insert("no-netrc".into(), Value::Bool(true));
        let has_cookie = |uri: &str, options: &Map<String, Value>| {
            headers_for_uri(&base, uri, uri, options).contains_key(risuko_http::header::COOKIE)
        };
        assert!(has_cookie("https://mirror.test/f", &options));

        options.insert(
            COOKIE_HOST_OPTION.into(),
            Value::String("example.com".into()),
        );
        assert!(has_cookie("https://example.com/f", &options));
        assert!(has_cookie("https://dl.example.com/f", &options));
        assert!(!has_cookie("https://example.com.evil.test/f", &options));
        assert!(!has_cookie("https://mirror.test/f", &options));
    }

    #[test]
    fn secure_cookies_stay_off_plain_http_mirrors() {
        let mut base = HeaderMap::new();
        base.insert(
            risuko_http::header::COOKIE,
            HeaderValue::from_static("s=1; p=2"),
        );
        let mut options = Map::new();
        options.insert("no-netrc".into(), Value::Bool(true));
        options.insert(
            COOKIE_HOST_OPTION.into(),
            Value::String("example.com".into()),
        );
        options.insert(COOKIE_HTTP_OPTION.into(), Value::String("p=2".into()));
        let primary = "https://example.com/f";
        let cookie = |uri: &str, options: &Map<String, Value>| {
            headers_for_uri(&base, uri, primary, options)
                .get(risuko_http::header::COOKIE)
                .map(|v| v.to_str().unwrap().to_string())
        };
        assert_eq!(cookie(primary, &options).as_deref(), Some("s=1; p=2"));
        assert_eq!(
            cookie("HTTP://dl.example.com/f", &options).as_deref(),
            Some("p=2")
        );
        assert_eq!(cookie("http://mirror.test/f", &options), None);

        options.insert(COOKIE_HTTP_OPTION.into(), Value::String(String::new()));
        assert_eq!(cookie("http://example.com/f", &options), None);
    }

    #[test]
    fn authorization_reaches_only_mirrors_on_the_primary_origin() {
        let base = h(&[("authorization", "Bearer t"), ("user-agent", "ua")]);
        let mut options = Map::new();
        options.insert("no-netrc".into(), Value::Bool(true));
        let primary = "https://a.test/f";
        let has_auth = |uri: &str| {
            headers_for_uri(&base, uri, primary, &options)
                .contains_key(risuko_http::header::AUTHORIZATION)
        };
        assert!(has_auth(primary));
        assert!(has_auth("https://A.test:443/other/f"));
        assert!(!has_auth("https://b.test/f"));
        assert!(!has_auth("http://a.test/f"));
        assert!(!has_auth("https://a.test:8443/f"));

        let all = vec![primary.to_string(), "https://b.test/f".to_string()];
        let per_mirror = build_mirror_headers(&all, &base, &options);
        assert!(per_mirror[0].contains_key(risuko_http::header::AUTHORIZATION));
        assert!(!per_mirror[1].contains_key(risuko_http::header::AUTHORIZATION));
        assert_eq!(per_mirror[1].get("user-agent").unwrap(), "ua");

        let with_creds = headers_for_uri(&base, "https://u:p@b.test/f", primary, &Map::new());
        assert_eq!(
            with_creds.get(risuko_http::header::AUTHORIZATION).unwrap(),
            "Basic dTpw"
        );
    }

    #[test]
    fn shared_authorization_reaches_only_https_mirrors() {
        let base = h(&[("authorization", "Bearer t")]);
        let mut options = Map::new();
        options.insert("no-netrc".into(), Value::Bool(true));
        options.insert("send-auth-to-all-mirrors".into(), Value::Bool(true));
        let auth = |uri: &str, primary: &str| {
            headers_for_uri(&base, uri, primary, &options)
                .get(risuko_http::header::AUTHORIZATION)
                .map(|v| v.to_str().unwrap().to_string())
        };
        let primary = "https://a.test/f";
        for uri in ["https://b.test/f", "HTTPS://c.test/f"] {
            assert_eq!(auth(uri, primary).as_deref(), Some("Bearer t"));
        }
        for uri in ["http://a.test/f", "http://b.test/f", "HTTP://c.test/f"] {
            assert_eq!(auth(uri, primary), None);
        }
        assert_eq!(
            auth("http://a.test/g", "http://a.test/f").as_deref(),
            Some("Bearer t")
        );
    }

    #[test]
    fn url_credentials_become_basic_auth() {
        let mut headers = HeaderMap::new();
        apply_netrc_auth(
            &mut headers,
            "https://us%40er:p%3Ass@example.com/file",
            &Map::new(),
        );
        assert_eq!(
            headers.get(risuko_http::header::AUTHORIZATION).unwrap(),
            "Basic dXNAZXI6cDpzcw=="
        );
    }

    #[test]
    fn overlong_filenames_are_truncated_on_a_char_boundary() {
        assert_eq!(sanitize_filename("report.pdf"), "report.pdf");
        let long = format!("{}.mkv", "\u{6f22}".repeat(120));
        let name = sanitize_filename(&long);
        assert!(name.len() <= MAX_FILENAME_BYTES);
        assert!(name.ends_with(".mkv"));
        assert!(name.starts_with('\u{6f22}'));
        let no_ext = sanitize_filename(&"a".repeat(400));
        if cfg!(windows) {
            assert!(no_ext.len() <= MAX_FILENAME_BYTES);
        } else {
            assert_eq!(no_ext.len(), MAX_FILENAME_BYTES);
        }
    }

    #[test]
    fn control_characters_never_reach_a_file_name() {
        for (name, ext) in [
            ("a\u{0}b.zip", ".zip"),
            ("line\nbreak\r.txt", ".txt"),
            ("esc\u{1b}[31m.bin", ".bin"),
        ] {
            let sanitized = sanitize_filename(name);
            assert!(
                !sanitized.chars().any(char::is_control),
                "control character kept in {sanitized:?}"
            );
            assert!(sanitized.ends_with(ext), "extension lost in {sanitized:?}");
        }
        assert_eq!(sanitize_filename("report.pdf"), "report.pdf");
    }

    #[test]
    fn oversized_totals_are_not_split() {
        let probe = |content_length| ProbeResult {
            content_length,
            etag: None,
            last_modified: None,
            suggested_filename: None,
            content_type: None,
            range_supported: true,
            final_url: None,
        };
        assert!(multi_chunk_eligible(
            &probe(8 * PIECE_SIZE),
            false,
            PIECE_SIZE
        ));
        assert!(multi_chunk_eligible(
            &probe(MAX_MULTI_CHUNK_LENGTH),
            false,
            PIECE_SIZE
        ));
        assert!(!multi_chunk_eligible(&probe(u64::MAX), false, PIECE_SIZE));
        assert!(!multi_chunk_eligible(&probe(u64::MAX), true, PIECE_SIZE));
        assert!(!multi_chunk_eligible(&probe(0), true, PIECE_SIZE));
        assert!(!multi_chunk_eligible(&probe(PIECE_SIZE), false, PIECE_SIZE));
    }

    fn h(pairs: &[(&str, &str)]) -> HeaderMap {
        let mut hm = HeaderMap::new();
        for (k, v) in pairs {
            hm.insert(
                HeaderName::from_bytes(k.as_bytes()).unwrap(),
                HeaderValue::from_str(v).unwrap(),
            );
        }
        hm
    }

    #[test]
    fn filename_from_quoted_attachment() {
        let headers = h(&[(
            "content-disposition",
            "attachment; filename=\"StoragePeek.jar\"",
        )]);
        assert_eq!(
            filename_from_content_disposition(&headers).as_deref(),
            Some("StoragePeek.jar")
        );
    }

    #[test]
    fn filename_from_unquoted_attachment() {
        let headers = h(&[("content-disposition", "attachment; filename=Build_v2.zip")]);
        assert_eq!(
            filename_from_content_disposition(&headers).as_deref(),
            Some("Build_v2.zip")
        );
    }

    #[test]
    fn filename_from_rfc5987() {
        let headers = h(&[(
            "content-disposition",
            "attachment; filename*=UTF-8''Storage%20Peek.jar",
        )]);
        assert_eq!(
            filename_from_content_disposition(&headers).as_deref(),
            Some("Storage Peek.jar")
        );
    }

    #[test]
    fn build_headers_parses_header_array() {
        let mut options = Map::new();
        options.insert(
            "header".to_string(),
            Value::Array(vec![
                Value::String("User-Agent: pan.baidu.com".to_string()),
                Value::String("Referer: https://pan.baidu.com/disk/home".to_string()),
                Value::String("Cookie: BDUSS=deadbeef".to_string()),
            ]),
        );
        let headers = build_headers(&options);
        assert_eq!(
            headers.get(risuko_http::header::USER_AGENT).unwrap(),
            "pan.baidu.com"
        );
        assert_eq!(
            headers.get(risuko_http::header::REFERER).unwrap(),
            "https://pan.baidu.com/disk/home"
        );
        assert_eq!(
            headers.get(risuko_http::header::COOKIE).unwrap(),
            "BDUSS=deadbeef"
        );
    }

    #[test]
    fn build_headers_parses_header_string() {
        let mut options = Map::new();
        options.insert(
            "header".to_string(),
            Value::String("User-Agent: pan.baidu.com\nReferer: https://pan.baidu.com/".to_string()),
        );
        let headers = build_headers(&options);
        assert_eq!(
            headers.get(risuko_http::header::USER_AGENT).unwrap(),
            "pan.baidu.com"
        );
        assert_eq!(
            headers.get(risuko_http::header::REFERER).unwrap(),
            "https://pan.baidu.com/"
        );
    }

    #[test]
    fn build_headers_adds_user_agent_option_unless_header_sets_one() {
        let mut options = Map::new();
        options.insert("user-agent".to_string(), Value::String("ua-option".into()));
        let headers = build_headers(&options);
        assert_eq!(
            headers.get(risuko_http::header::USER_AGENT).unwrap(),
            "ua-option"
        );

        options.insert(
            "header".to_string(),
            Value::String("User-Agent: ua-header".into()),
        );
        let headers = build_headers(&options);
        assert_eq!(
            headers.get(risuko_http::header::USER_AGENT).unwrap(),
            "ua-header"
        );
    }

    #[test]
    fn headers_have_cookie_name_matches_case_insensitively() {
        let headers = h(&[("cookie", "a=1; cf_clearance=abc; xf_session=def")]);

        assert!(headers_have_cookie_name(&headers, "CF_CLEARANCE"));
        assert!(headers_have_cookie_name(&headers, "xf_session"));
        assert!(!headers_have_cookie_name(&headers, "missing"));
    }

    #[test]
    fn effective_cookies_have_name_checks_client_jar() {
        let url = url::Url::parse("https://example.com/file.bin").unwrap();
        let jar = Arc::new(risuko_http::Jar::new());
        let header =
            risuko_http::HeaderValue::from_static("cf_clearance=abc; Path=/; Domain=example.com");
        jar.set_cookies(&mut std::iter::once(&header), &url);
        let client = Client::builder().cookie_provider(jar).build().unwrap();

        assert!(effective_cookies_have_name(
            &client,
            &HeaderMap::new(),
            url.as_str(),
            "cf_clearance",
        ));
    }

    #[test]
    fn effective_cookies_have_name_treats_manual_cookie_as_authoritative() {
        let url = url::Url::parse("https://example.com/file.bin").unwrap();
        let jar = Arc::new(risuko_http::Jar::new());
        let header =
            risuko_http::HeaderValue::from_static("cf_clearance=abc; Path=/; Domain=example.com");
        jar.set_cookies(&mut std::iter::once(&header), &url);
        let client = Client::builder().cookie_provider(jar).build().unwrap();
        let headers = h(&[("cookie", "session=manual")]);

        assert!(!effective_cookies_have_name(
            &client,
            &headers,
            url.as_str(),
            "cf_clearance",
        ));
    }

    #[test]
    fn filename_from_rfc5987_utf8_multibyte() {
        let headers = h(&[(
            "content-disposition",
            "attachment; filename*=UTF-8''%E4%B8%AD.txt",
        )]);
        assert_eq!(
            filename_from_content_disposition(&headers).as_deref(),
            Some("\u{4e2d}.txt")
        );
    }

    #[test]
    fn filename_strips_path_traversal() {
        let headers = h(&[(
            "content-disposition",
            "attachment; filename=\"../../etc/passwd\"",
        )]);
        let got = filename_from_content_disposition(&headers).unwrap();
        assert!(!got.contains('/'));
        assert!(!got.contains('\\'));
    }

    #[test]
    fn filename_absent_returns_none() {
        let headers = h(&[("content-type", "application/zip")]);
        assert_eq!(filename_from_content_disposition(&headers), None);
    }

    #[test]
    fn content_type_adds_extension_to_extensionless_filename() {
        assert_eq!(
            filename_with_content_type_extension("download", Some("image/png")).as_deref(),
            Some("download.png")
        );
        assert_eq!(
            filename_with_content_type_extension("download.part", Some("image/png")).as_deref(),
            Some("download.png")
        );
    }

    #[test]
    fn content_type_does_not_replace_existing_extension() {
        assert_eq!(
            filename_with_content_type_extension("photo.jpg", Some("image/png")),
            None
        );
    }

    #[test]
    fn content_type_ignores_unknown_mime() {
        assert_eq!(
            filename_with_content_type_extension("download", Some("application/octet-stream")),
            None
        );
    }

    #[test]
    fn cloudflare_detection_cf_ray_403() {
        let headers = h(&[("cf-ray", "abc-IAD"), ("server", "cloudflare")]);
        assert!(looks_like_cloudflare_block(&headers, 403));
    }

    #[test]
    fn cloudflare_detection_503_challenge() {
        let headers = h(&[("server", "cloudflare"), ("cf-mitigated", "challenge")]);
        assert!(looks_like_cloudflare_block(&headers, 503));
    }

    #[test]
    fn cloudflare_detection_429_with_cf_ray() {
        let headers = h(&[("cf-ray", "xyz-LHR")]);
        assert!(looks_like_cloudflare_block(&headers, 429));
    }

    #[test]
    fn cloudflare_detection_skipped_on_2xx() {
        let headers = h(&[("server", "cloudflare"), ("cf-ray", "abc")]);
        assert!(!looks_like_cloudflare_block(&headers, 200));
    }

    #[test]
    fn cloudflare_detection_skipped_on_plain_403() {
        let headers = h(&[("server", "nginx")]);
        assert!(!looks_like_cloudflare_block(&headers, 403));
    }

    #[test]
    fn cloudflare_error_includes_marker_and_host() {
        let msg = cloudflare_error("https://dl.example.com/file.zip", 403);
        assert!(msg.starts_with(CLOUDFLARE_MARKER));
        assert!(msg.contains("host=dl.example.com"));
        assert!(msg.contains("status=403"));
    }

    #[test]
    fn piece_queue_partitions_content_into_1mib_pieces() {
        let total = PIECE_SIZE * 3 + 7;
        let q = PieceQueue::new(total);
        assert_eq!(q.pieces.len(), 4);
        assert_eq!(q.pieces[0].offset, 0);
        assert_eq!(q.pieces[0].length, PIECE_SIZE as u32);
        assert_eq!(q.pieces[3].offset, PIECE_SIZE * 3);
        assert_eq!(q.pieces[3].length, 7);
        let sum: u64 = q.pieces.iter().map(|p| p.length as u64).sum();
        assert_eq!(sum, total);
    }

    #[test]
    fn claim_marks_inflight_and_skips_busy_pieces() {
        let q = PieceQueue::new(PIECE_SIZE * 3);
        let a = q.claim_next().unwrap();
        let b = q.claim_next().unwrap();
        let c = q.claim_next().unwrap();
        assert_ne!(a, b);
        assert_ne!(b, c);
        assert!(q.claim_next().is_none(), "queue should be exhausted");
    }

    #[test]
    fn release_returns_piece_to_pool_for_work_stealing() {
        let q = PieceQueue::new(PIECE_SIZE * 2);
        let a = q.claim_next().unwrap();
        let b = q.claim_next().unwrap();
        assert!(q.claim_next().is_none());
        q.release(a);
        let stolen = q.claim_next().unwrap();
        assert_eq!(stolen, a);
        q.complete(b);
        q.complete(a);
        assert!(q.claim_next().is_none());
    }

    #[test]
    fn complete_prevents_reclaim() {
        let q = PieceQueue::new(PIECE_SIZE * 2);
        let a = q.claim_next().unwrap();
        q.complete(a);
        let b = q.claim_next().unwrap();
        assert_ne!(b, a, "completed piece must not be reclaimed");
        q.complete(b);
        assert!(q.claim_next().is_none());
    }

    #[test]
    fn partial_error_progress_resets_retry_budget() {
        let mut retry_count = 3;

        assert!(!charge_retry_if_no_progress(&mut retry_count, 1));
        assert_eq!(retry_count, 0);
        assert!(charge_retry_if_no_progress(&mut retry_count, 0));
        assert_eq!(retry_count, 1);
    }

    #[test]
    fn productive_source_errors_use_a_bounded_backoff() {
        assert_eq!(
            partial_error_backoff(1),
            std::time::Duration::from_millis(50)
        );
        assert_eq!(
            partial_error_backoff(3),
            std::time::Duration::from_millis(150)
        );
        assert_eq!(partial_error_backoff(u32::MAX), PARTIAL_ERROR_BACKOFF_MAX);
    }

    #[tokio::test]
    async fn piece_writer_failures_are_classified_as_storage_errors() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("read-only.bin");
        std::fs::write(&path, b"existing").unwrap();
        let file = Arc::new(std::fs::File::open(path).unwrap());
        let completed = Arc::new(AtomicU64::new(0));
        let piece_completed = Arc::new(AtomicU32::new(0));
        let writer = ChunkWriter::spawn(
            file,
            0,
            Some(1),
            Arc::clone(&completed),
            None,
            Some(Arc::clone(&piece_completed)),
        );
        let _ = writer.send(Bytes::from_static(b"x")).await;

        let error = finish_piece_writer(writer).await.unwrap_err();

        assert!(matches!(error, PieceDownloadError::Storage(_)));
        assert_eq!(completed.load(Ordering::Relaxed), 0);
        assert_eq!(piece_completed.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn chunk_writer_flushes_partial_buffer_after_flush_interval() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("partial.bin");
        let file = Arc::new(
            std::fs::OpenOptions::new()
                .create(true)
                .write(true)
                .read(true)
                .truncate(true)
                .open(&path)
                .unwrap(),
        );
        let completed = Arc::new(AtomicU64::new(0));
        let worker_completed = Arc::new(AtomicU64::new(0));
        let piece_completed = Arc::new(AtomicU32::new(0));
        let writer = ChunkWriter::spawn(
            file,
            0,
            None,
            Arc::clone(&completed),
            Some(Arc::clone(&worker_completed)),
            Some(Arc::clone(&piece_completed)),
        );

        assert!(writer.send(Bytes::from_static(b"small-chunk")).await);

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
        while completed.load(Ordering::Relaxed) < 11
            || worker_completed.load(Ordering::Relaxed) < 11
            || piece_completed.load(Ordering::Relaxed) < 11
        {
            assert!(
                tokio::time::Instant::now() < deadline,
                "ChunkWriter did not flush partial buffer within deadline"
            );
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        assert_eq!(completed.load(Ordering::Relaxed), 11);
        assert_eq!(worker_completed.load(Ordering::Relaxed), 11);
        assert_eq!(piece_completed.load(Ordering::Relaxed), 11);
        assert_eq!(std::fs::read(&path).unwrap(), b"small-chunk");

        assert_eq!(writer.finish().await.unwrap(), 11);
    }

    #[test]
    fn relocate_partial_moves_part_and_chunks_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let old_dir = dir.path().join("old");
        let new_dir = dir.path().join("new");
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::create_dir_all(&new_dir).unwrap();

        let old_part = old_dir.join("file.bin.part");
        let old_meta = {
            let mut p = old_part.as_os_str().to_owned();
            p.push(CHUNK_META_SUFFIX);
            std::path::PathBuf::from(p)
        };
        std::fs::write(&old_part, b"partial-bytes").unwrap();
        std::fs::write(&old_meta, b"{\"version\":2}").unwrap();

        let moved = relocate_partial(
            old_dir.to_str().unwrap(),
            "file.bin",
            new_dir.to_str().unwrap(),
            "renamed.bin",
        )
        .expect("relocate");
        assert!(moved);
        assert!(!old_part.exists());
        assert!(!old_meta.exists());
        let new_part = new_dir.join("renamed.bin.part");
        let new_meta = {
            let mut p = new_part.as_os_str().to_owned();
            p.push(CHUNK_META_SUFFIX);
            std::path::PathBuf::from(p)
        };
        assert!(new_part.exists());
        assert!(new_meta.exists());
        assert_eq!(std::fs::read(&new_part).unwrap(), b"partial-bytes");
    }

    #[test]
    fn relocate_partial_noop_when_unchanged() {
        let dir = tempfile::tempdir().unwrap();
        let moved = relocate_partial(
            dir.path().to_str().unwrap(),
            "a.bin",
            dir.path().to_str().unwrap(),
            "a.bin",
        )
        .unwrap();
        assert!(!moved);
    }

    #[test]
    fn relocate_partial_strips_path_separators_from_output_names() {
        let dir = tempfile::tempdir().unwrap();
        let old_dir = dir.path().join("old");
        let new_dir = dir.path().join("new");
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::create_dir_all(&new_dir).unwrap();
        std::fs::write(old_dir.join("safe.bin.part"), b"partial").unwrap();

        let moved = relocate_partial(
            old_dir.to_str().unwrap(),
            "../safe.bin",
            new_dir.to_str().unwrap(),
            "subdir/renamed.bin",
        )
        .expect("relocate sanitized names");
        assert!(moved);
        assert!(new_dir.join("renamed.bin.part").exists());
        assert!(!new_dir.join("subdir").exists());
        assert!(!dir.path().join("safe.bin.part").exists());
    }

    #[test]
    fn relocate_partial_rejects_orphan_chunks_sidecar() {
        let dir = tempfile::tempdir().unwrap();
        let old_dir = dir.path().join("old");
        let new_dir = dir.path().join("new");
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::create_dir_all(&new_dir).unwrap();
        std::fs::write(old_dir.join("file.bin.part"), b"partial").unwrap();
        let dest_part = new_dir.join("file.bin.part");
        let mut dest_meta = dest_part.as_os_str().to_owned();
        dest_meta.push(CHUNK_META_SUFFIX);
        std::fs::write(std::path::PathBuf::from(dest_meta), b"{}").unwrap();

        let err = relocate_partial(
            old_dir.to_str().unwrap(),
            "file.bin",
            new_dir.to_str().unwrap(),
            "file.bin",
        )
        .expect_err("orphan sidecar");
        assert!(err.contains("already exists"));
        assert!(old_dir.join("file.bin.part").exists());
    }

    #[test]
    fn relocate_partial_moves_the_resume_record() {
        let dir = tempfile::tempdir().unwrap();
        let old_dir = dir.path().join("old");
        let new_dir = dir.path().join("new");
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::create_dir_all(&new_dir).unwrap();
        let old_part = old_dir.join("file.bin.part");
        std::fs::write(&old_part, b"partial-bytes").unwrap();
        let record = ResumeMeta {
            etag: Some("\"v1\"".to_string()),
            ..Default::default()
        };
        resume_meta::save(&old_part, &record);

        let moved = relocate_partial(
            old_dir.to_str().unwrap(),
            "file.bin",
            new_dir.to_str().unwrap(),
            "renamed.bin",
        )
        .expect("relocate");

        assert!(moved);
        assert!(!resume_meta::path(&old_part).exists());
        assert_eq!(
            resume_meta::load(&new_dir.join("renamed.bin.part")),
            Some(record)
        );
    }

    #[test]
    fn detects_cross_device_rename_errors() {
        #[cfg(unix)]
        {
            let err = std::io::Error::from_raw_os_error(18);
            assert!(is_cross_device_error(&err));
        }
        #[cfg(windows)]
        {
            let err = std::io::Error::from_raw_os_error(17);
            assert!(is_cross_device_error(&err));
        }
        let other = std::io::Error::other("permission denied");
        assert!(!is_cross_device_error(&other));
    }

    #[test]
    fn byte_range_resume_requires_matching_strong_etags() {
        assert!(etags_strongly_equal("\"abc\"", "\"abc\""));
        assert!(!etags_strongly_equal("\"abc\"", "\"xyz\""));
        assert!(!etags_strongly_equal("W/\"abc\"", "\"abc\""));
        assert!(!etags_strongly_equal("W/\"abc\"", "W/\"abc\""));
        assert!(!etags_strongly_equal("abc", "abc"));
    }

    #[test]
    fn piece_meta_round_trip_is_sparse() {
        let dir = std::env::temp_dir().join(format!("risuko_piecemeta_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let part = dir.join("file.bin.part");
        std::fs::write(&part, vec![0u8; (PIECE_SIZE * 3) as usize]).unwrap();

        let q = Arc::new(PieceQueue::new(PIECE_SIZE * 3));
        q.pieces[0]
            .completed
            .store(PIECE_SIZE as u32, Ordering::Relaxed);
        q.complete(0);
        q.pieces[1]
            .completed
            .store(PIECE_SIZE as u32 / 2, Ordering::Relaxed);

        let etag = Some("\"abc\"".to_string());
        save_piece_meta(&part, &q, PIECE_SIZE * 3, &etag, &None, &None);

        let loaded = load_piece_meta(&part, PIECE_SIZE * 3, &etag, &None, &None).expect("meta");
        assert_eq!(loaded.version, META_VERSION);
        assert_eq!(loaded.content_length, PIECE_SIZE * 3);
        assert_eq!(loaded.pieces.len(), 2);
        let p0 = loaded.pieces.iter().find(|p| p.i == 0).unwrap();
        let p1 = loaded.pieces.iter().find(|p| p.i == 1).unwrap();
        assert_eq!(p0.c, PIECE_SIZE as u32);
        assert_eq!(p1.c, PIECE_SIZE as u32 / 2);

        let other = Some("\"xyz\"".to_string());
        assert!(load_piece_meta(&part, PIECE_SIZE * 3, &other, &None, &None).is_none());

        save_piece_meta(&part, &q, PIECE_SIZE * 3, &etag, &None, &None);
        let weak = Some("W/\"abc\"".to_string());
        assert!(load_piece_meta(&part, PIECE_SIZE * 3, &weak, &None, &None).is_none());

        let lm = Some("Wed, 21 Oct 2015 07:28:00 GMT".to_string());
        save_piece_meta(&part, &q, PIECE_SIZE * 3, &None, &lm, &None);
        assert!(load_piece_meta(&part, PIECE_SIZE * 3, &etag, &lm, &None).is_none());

        delete_chunk_meta(&part);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn meta_fixture(
        name: &str,
        file_len: u64,
        content_length: u64,
    ) -> (tempfile::TempDir, PathBuf, Arc<PieceQueue>) {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join(format!("{name}.part"));
        let f = fs::File::create(&part).unwrap();
        f.set_len(file_len).unwrap();
        let q = Arc::new(PieceQueue::new(content_length));
        (dir, part, q)
    }

    #[test]
    fn short_part_file_resumes_and_clamps_progress() {
        let (_dir, part, q) = meta_fixture("short", PIECE_SIZE + PIECE_SIZE / 2, PIECE_SIZE * 4);
        q.pieces[0]
            .completed
            .store(PIECE_SIZE as u32, Ordering::Relaxed);
        q.pieces[1]
            .completed
            .store(PIECE_SIZE as u32, Ordering::Relaxed);
        q.pieces[3].completed.store(10, Ordering::Relaxed);
        let etag = Some("\"abc\"".to_string());
        save_piece_meta(&part, &q, PIECE_SIZE * 4, &etag, &None, &None);

        let meta = load_piece_meta(&part, PIECE_SIZE * 4, &etag, &None, &None).expect("meta");
        let c_of = |i: u32| meta.pieces.iter().find(|p| p.i == i).map(|p| p.c);
        assert_eq!(c_of(0), Some(PIECE_SIZE as u32));
        assert_eq!(c_of(1), Some(PIECE_SIZE as u32 / 2));
        assert_eq!(c_of(3), None, "piece wholly past EOF restarts");
    }

    #[test]
    fn a_progress_snapshot_is_not_affected_by_later_writes() {
        let (_dir, part, q) = meta_fixture("snapshot", PIECE_SIZE * 2, PIECE_SIZE * 2);
        q.pieces[0].completed.store(5, Ordering::Relaxed);
        let etag = Some("\"abc\"".to_string());
        let meta = snapshot_piece_meta(&q, PIECE_SIZE * 2, &etag, &None, &None);
        q.pieces[0]
            .completed
            .store(PIECE_SIZE as u32, Ordering::Relaxed);
        write_piece_meta(&part, &meta).unwrap();

        let loaded = load_piece_meta(&part, PIECE_SIZE * 2, &etag, &None, &None).expect("meta");
        assert_eq!(loaded.pieces.len(), 1);
        assert_eq!(loaded.pieces[0].i, 0);
        assert_eq!(loaded.pieces[0].c, 5);
    }

    #[test]
    fn oversized_part_file_discards_sidecar() {
        let (_dir, part, q) = meta_fixture("big", PIECE_SIZE * 2 + 1, PIECE_SIZE * 2);
        let etag = Some("\"abc\"".to_string());
        q.pieces[0].completed.store(1, Ordering::Relaxed);
        save_piece_meta(&part, &q, PIECE_SIZE * 2, &etag, &None, &None);
        assert!(load_piece_meta(&part, PIECE_SIZE * 2, &etag, &None, &None).is_none());
    }

    #[test]
    fn oversized_part_is_cut_back_to_the_content_length() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("big.part");
        let f = fs::File::create(&part).unwrap();
        f.set_len(100).unwrap();
        truncate_oversized_part(&f, 40).unwrap();
        assert_eq!(fs::metadata(&part).unwrap().len(), 40);

        f.set_len(100).unwrap();
        truncate_oversized_part(&f, 200).unwrap();
        assert_eq!(fs::metadata(&part).unwrap().len(), 100);
    }

    #[test]
    fn last_modified_resumes_without_strong_etag() {
        let (_dir, part, q) = meta_fixture("lm", PIECE_SIZE * 2, PIECE_SIZE * 2);
        q.pieces[0].completed.store(5, Ordering::Relaxed);
        let lm = Some("Wed, 21 Oct 2015 07:28:00 GMT".to_string());
        let weak = Some("W/\"x\"".to_string());
        save_piece_meta(&part, &q, PIECE_SIZE * 2, &weak, &lm, &None);
        assert!(load_piece_meta(&part, PIECE_SIZE * 2, &None, &lm, &None).is_some());

        let other = Some("Thu, 22 Oct 2015 07:28:00 GMT".to_string());
        save_piece_meta(&part, &q, PIECE_SIZE * 2, &weak, &lm, &None);
        assert!(load_piece_meta(&part, PIECE_SIZE * 2, &weak, &other, &None).is_none());

        delete_chunk_meta(&part);
        save_piece_meta(&part, &q, PIECE_SIZE * 2, &weak, &None, &None);
        assert!(chunk_meta_path(&part).exists());
        assert!(probe_from_sidecar(&part).is_none());
        assert!(load_piece_meta(&part, PIECE_SIZE * 2, &weak, &None, &None).is_none());
        assert!(!chunk_meta_path(&part).exists());
    }

    #[test]
    fn validators_from_another_mirror_do_not_discard_progress() {
        let (_dir, part, q) = meta_fixture("origin", PIECE_SIZE * 2, PIECE_SIZE * 2);
        q.pieces[0].completed.store(5, Ordering::Relaxed);
        let etag_a = Some("\"a\"".to_string());
        let etag_b = Some("\"b\"".to_string());
        let origin_a = url_origin("https://a.example/file.bin");
        let origin_b = url_origin("https://b.example/file.bin");
        assert_eq!(url_origin("HTTPS://A.Example:443/other"), origin_a);
        assert_ne!(origin_a, origin_b);

        save_piece_meta(&part, &q, PIECE_SIZE * 2, &etag_a, &None, &origin_a);
        let meta = load_piece_meta(&part, PIECE_SIZE * 2, &etag_b, &None, &origin_b).expect("meta");
        assert_eq!(meta.pieces.len(), 1);
        assert_eq!(meta.etag, etag_a);
        assert_eq!(meta.origin, origin_a);

        assert!(load_piece_meta(&part, PIECE_SIZE * 2, &etag_b, &None, &origin_a).is_none());

        save_piece_meta(&part, &q, PIECE_SIZE * 2, &etag_a, &None, &None);
        assert!(load_piece_meta(&part, PIECE_SIZE * 2, &etag_b, &None, &origin_b).is_none());

        for current in [&origin_a, &origin_b] {
            save_piece_meta(&part, &q, PIECE_SIZE * 2, &etag_a, &None, &origin_a);
            assert!(load_piece_meta(&part, PIECE_SIZE * 3, &etag_a, &None, current).is_none());
        }
    }

    #[test]
    fn piece_size_scales_with_file_and_resume_keeps_saved_size() {
        assert_eq!(choose_piece_size(100 * PIECE_SIZE, 16), PIECE_SIZE);
        assert_eq!(choose_piece_size(1024 * PIECE_SIZE, 16), 16 * PIECE_SIZE);
        assert_eq!(choose_piece_size(10_000 * PIECE_SIZE, 16), MAX_PIECE_SIZE);
        let (_dir, part, _) = meta_fixture("ps", 0, 8 * PIECE_SIZE);
        let q = PieceQueue::with_piece_size(8 * PIECE_SIZE, 4 * PIECE_SIZE);
        assert_eq!(q.pieces.len(), 2);
        q.pieces[0].completed.store(7, Ordering::Relaxed);
        let etag = Some("\"abc\"".to_string());
        save_piece_meta(&part, &q, 8 * PIECE_SIZE, &etag, &None, &None);
        let meta = load_piece_meta(&part, 8 * PIECE_SIZE, &etag, &None, &None).expect("meta");
        assert_eq!(u64::from(meta.piece_size), 4 * PIECE_SIZE);
    }

    #[test]
    fn content_range_parsing() {
        assert_eq!(
            parse_content_range("bytes 5-9/20"),
            Some(ContentRange {
                start: 5,
                end: 9,
                total: Some(20)
            })
        );
        assert_eq!(
            parse_content_range("bytes 0-0/*"),
            Some(ContentRange {
                start: 0,
                end: 0,
                total: None
            })
        );
        assert!(parse_content_range("items 0-1/2").is_none());
        assert!(parse_content_range("bytes 9-5/20").is_none());
        assert!(parse_content_range("bytes */20").is_none());
        assert!(parse_content_range("garbage").is_none());
    }

    #[test]
    fn blacklist_is_a_preference_for_mirror_pool() {
        use super::super::uri_selector::Strategy;
        let pool = MirrorPool::new(
            vec!["http://a.test/f".to_string()],
            Strategy::Feedback,
            4,
            None,
        );
        for _ in 0..5 {
            pool.record_failure("a.test:80");
        }
        assert!(pool.has_live());
        let (idx, key) = pool.acquire().expect("sole mirror stays usable");
        assert_eq!(idx, 0);
        pool.release(&key);

        let pool = MirrorPool::new(
            vec!["http://a.test/f".to_string(), "http://b.test/f".to_string()],
            Strategy::Feedback,
            4,
            None,
        );
        for _ in 0..5 {
            pool.record_failure("a.test:80");
        }
        assert_eq!(pool.acquire().map(|p| p.0), Some(1));
    }

    #[test]
    fn inorder_pool_skips_a_blacklisted_first_mirror() {
        use super::super::uri_selector::Strategy;
        let pool = MirrorPool::new(
            vec!["http://a.test/f".to_string(), "http://b.test/f".to_string()],
            Strategy::Inorder,
            4,
            None,
        );
        assert_eq!(pool.acquire().map(|p| p.0), Some(0));
        pool.release("a.test:80");
        for _ in 0..3 {
            pool.record_failure("a.test:80");
        }
        assert_eq!(pool.acquire().map(|p| p.0), Some(1));
    }

    fn two_mirror_pool() -> MirrorPool {
        MirrorPool::new(
            vec![
                "http://fast.test/f".to_string(),
                "http://slow.test/f".to_string(),
            ],
            super::super::uri_selector::Strategy::Feedback,
            16,
            None,
        )
    }

    fn lease_at(
        pool: &MirrorPool,
        piece: usize,
        mirror: usize,
        age: std::time::Duration,
        done: u32,
    ) -> CancellationToken {
        let stop = CancellationToken::new();
        pool.leases.lock().insert(
            piece,
            PieceLease {
                mirror,
                started: std::time::Instant::now() - age,
                start_completed: 0,
                length: PIECE_SIZE as u32,
                completed: Arc::new(AtomicU32::new(done)),
                stop: stop.clone(),
                watch: None,
            },
        );
        stop
    }

    fn picks(pool: &MirrorPool, n: usize) -> Vec<usize> {
        (0..n).map(|_| pool.acquire().unwrap().0).collect()
    }

    #[test]
    fn unmeasured_mirrors_share_connections_evenly() {
        assert_eq!(picks(&two_mirror_pool(), 4), vec![0, 1, 0, 1]);
    }

    #[test]
    fn connections_follow_measured_speed() {
        let pool = two_mirror_pool();
        pool.record_success("fast.test:80", 2_000_000, 1.0);
        pool.record_success("slow.test:80", 1_000_000, 1.0);
        let chosen = picks(&pool, 9);
        assert_eq!(chosen.iter().filter(|&&i| i == 0).count(), 6);
        assert_eq!(chosen.iter().filter(|&&i| i == 1).count(), 3);
    }

    #[test]
    fn an_untested_mirror_counts_as_fast_as_the_best_measured_one() {
        let pool = MirrorPool::new(
            vec![
                "http://fast.test/f".to_string(),
                "http://slow.test/f".to_string(),
                "http://new.test/f".to_string(),
            ],
            super::super::uri_selector::Strategy::Feedback,
            16,
            None,
        );
        pool.record_success("fast.test:80", 1_000_000, 1.0);
        pool.record_success("slow.test:80", 10_000, 1.0);
        assert_eq!(picks(&pool, 4), vec![0, 2, 0, 2]);
    }

    #[test]
    fn endgame_prefers_the_fastest_measured_mirror() {
        let pool = two_mirror_pool();
        pool.record_success("slow.test:80", 1_000_000, 1.0);
        pool.record_success("fast.test:80", 1_100_000, 1.0);
        assert_eq!(picks(&pool, 2), vec![0, 1]);
        pool.release("fast.test:80");
        pool.release("slow.test:80");
        pool.active.lock().insert("fast.test:80".to_string(), 5);
        assert_eq!(pool.acquire().map(|p| p.0), Some(1));
        pool.release("slow.test:80");
        pool.endgame.store(true, Ordering::Relaxed);
        assert_eq!(pool.acquire().map(|p| p.0), Some(0));
    }

    #[test]
    fn a_crawling_mirror_sheds_connections_down_to_one() {
        let pool = two_mirror_pool();
        pool.record_success("fast.test:80", 4 * 1024 * 1024, 1.0);
        pool.active.lock().insert("fast.test:80".to_string(), 4);
        pool.active.lock().insert("slow.test:80".to_string(), 3);
        let stops: Vec<CancellationToken> = (0..3)
            .map(|i| lease_at(&pool, i, 1, std::time::Duration::from_secs(3), 96 * 1024))
            .collect();
        assert!(pool.rebalance_tick());
        assert_eq!(stops.iter().filter(|s| s.is_cancelled()).count(), 1);

        pool.active.lock().insert("slow.test:80".to_string(), 1);
        pool.leases.lock().retain(|_, l| !l.stop.is_cancelled());
        pool.leases.lock().remove(&2);
        let before = stops.iter().filter(|s| s.is_cancelled()).count();
        assert!(!pool.rebalance_tick(), "a mirror keeps its last connection");
        assert_eq!(stops.iter().filter(|s| s.is_cancelled()).count(), before);
    }

    #[test]
    fn comparable_mirrors_keep_their_connections() {
        let pool = two_mirror_pool();
        pool.record_success("fast.test:80", 1024 * 1024, 1.0);
        pool.active.lock().insert("fast.test:80".to_string(), 1);
        pool.active.lock().insert("slow.test:80".to_string(), 3);
        let stops: Vec<CancellationToken> = (0..3)
            .map(|i| lease_at(&pool, i, 1, std::time::Duration::from_secs(2), 1200 * 1024))
            .collect();
        assert!(!pool.rebalance_tick());
        assert!(stops.iter().all(|s| !s.is_cancelled()));
    }

    #[test]
    fn a_piece_crawling_on_a_slow_mirror_is_reclaimed_in_the_endgame() {
        let pool = two_mirror_pool();
        pool.endgame.store(true, Ordering::Relaxed);
        pool.record_success("fast.test:80", 10 * 1024 * 1024, 1.0);
        let first = lease_at(&pool, 1, 1, std::time::Duration::from_secs(3), 4096);
        let second = lease_at(&pool, 2, 1, std::time::Duration::from_secs(3), 8192);
        assert!(pool.rebalance_tick());
        assert!(first.is_cancelled() && second.is_cancelled());
        assert!(!pool.rebalance_tick(), "a piece is reclaimed once");
    }

    #[test]
    fn young_leases_and_near_done_pieces_are_left_alone_in_the_endgame() {
        let pool = two_mirror_pool();
        pool.endgame.store(true, Ordering::Relaxed);
        pool.record_success("fast.test:80", 1024 * 1024, 1.0);
        let young = lease_at(&pool, 0, 1, std::time::Duration::from_millis(500), 0);
        let nearly = lease_at(
            &pool,
            1,
            1,
            std::time::Duration::from_secs(2),
            PIECE_SIZE as u32 - 200 * 1024,
        );
        assert!(!pool.rebalance_tick());
        assert!(!young.is_cancelled() && !nearly.is_cancelled());
    }

    #[test]
    fn a_single_endpoint_never_rebalances() {
        let pool = MirrorPool::new(
            vec!["http://a.test/f".to_string(), "http://a.test/g".to_string()],
            super::super::uri_selector::Strategy::Feedback,
            4,
            None,
        );
        assert!(!pool.rebalance);
        let stop = lease_at(&pool, 0, 1, std::time::Duration::from_secs(3), 0);
        pool.endgame.store(true, Ordering::Relaxed);
        assert!(!pool.rebalance_tick());
        assert!(!stop.is_cancelled());
    }

    fn single_server_pool() -> MirrorPool {
        let pool = MirrorPool::new(
            vec!["http://a.test/f".to_string()],
            super::super::uri_selector::Strategy::Feedback,
            16,
            None,
        );
        pool.record_success("a.test:80", 4 * 1024 * 1024, 1.0);
        pool.endgame.store(true, Ordering::Relaxed);
        pool.idle.store(1, Ordering::Relaxed);
        pool
    }

    #[test]
    fn a_silent_connection_on_the_only_server_is_reclaimed_once() {
        let pool = single_server_pool();
        let age = std::time::Duration::from_secs(6);
        pool.idle.store(0, Ordering::Relaxed);
        let stop = lease_at(&pool, 0, 0, age, 4096);
        pool.leases.lock().get_mut(&0).unwrap().start_completed = 4096;
        let now = std::time::Instant::now();
        assert!(pool.lagging_leases(now).is_empty(), "nobody is free");

        pool.idle.store(1, Ordering::Relaxed);
        let found = pool.lagging_leases(now);
        assert_eq!(found.len(), 1);
        assert!(!stop.is_cancelled(), "the link is checked first");
        assert!(pool.lagging_leases(now).is_empty(), "checked once");

        pool.recheck_lease(&found[0]);
        assert!(pool.lagging_leases(now).is_empty(), "asked again at once");
        assert!(pool.lagging_leases(now + RECLAIM_STALL).is_empty());
        let found = pool.lagging_leases(now + RECLAIM_RECHECK * 2);
        pool.stop_lease(&found[0]);
        assert!(stop.is_cancelled());

        let again = lease_at(&pool, 0, 0, age, 0);
        pool.stop_lease(&found[0]);
        assert!(!again.is_cancelled(), "a newer connection was stopped");
        let later = now + RECLAIM_RECHECK * 4;
        assert!(pool.lagging_leases(later).is_empty(), "reclaimed twice");
    }

    #[test]
    fn a_crawling_connection_on_the_only_server_is_reclaimed() {
        for limit in [0u64, 8 * 1024 * 1024] {
            let pool = single_server_pool();
            pool.throttle.task().set_limit(limit);
            let age = std::time::Duration::from_secs(3);
            lease_at(&pool, 0, 0, age, 4096);
            lease_at(&pool, 1, 0, age, 4096);
            let start = std::time::Instant::now();
            assert!(pool.lagging_leases(start).is_empty());
            for (piece, bytes) in [(0, 8 * 1024), (1, 900 * 1024)] {
                pool.leases.lock()[&piece]
                    .completed
                    .store(bytes, Ordering::Relaxed);
            }
            let found = pool.lagging_leases(start + RECLAIM_RATE_WINDOW);
            let pieces: Vec<usize> = found.iter().map(|lagging| lagging.piece).collect();
            let expected: &[usize] = if limit == 0 { &[0] } else { &[] };
            assert_eq!(pieces, expected, "limit {limit}");
        }
    }

    #[test]
    fn waiting_for_a_low_speed_limit_is_not_a_stall() {
        let pool = single_server_pool();
        pool.throttle.task().set_limit(4096);
        lease_at(&pool, 0, 0, std::time::Duration::from_secs(8), 0);
        assert!(pool.lagging_leases(std::time::Instant::now()).is_empty());
    }

    #[test]
    fn a_piece_is_not_reclaimed_twice_between_mirrors() {
        let pool = two_mirror_pool();
        pool.endgame.store(true, Ordering::Relaxed);
        pool.record_success("fast.test:80", 10 * 1024 * 1024, 1.0);
        let age = std::time::Duration::from_secs(3);
        let first = lease_at(&pool, 0, 1, age, 0);
        assert!(pool.rebalance_tick());
        assert!(first.is_cancelled());
        let second = lease_at(&pool, 0, 1, age, 0);
        assert!(!pool.rebalance_tick());
        assert!(!second.is_cancelled());
    }

    #[test]
    fn a_piece_that_stalls_on_its_second_mirror_moves_on() {
        let pool = two_mirror_pool();
        pool.endgame.store(true, Ordering::Relaxed);
        pool.record_success("fast.test:80", 10 * 1024 * 1024, 1.0);
        pool.record_success("slow.test:80", 1024 * 1024, 1.0);
        let age = std::time::Duration::from_secs(5);
        for mirror in [1, 0] {
            let stalled = lease_at(&pool, 0, mirror, age, 0);
            assert!(pool.rebalance_tick());
            assert!(stalled.is_cancelled());
        }
        lease_at(&pool, 0, 1, age, 0);
        assert!(!pool.rebalance_tick(), "every mirror had its turn");
    }

    #[test]
    fn a_reclaim_that_finds_no_free_slot_is_left_for_later() {
        let pool = MirrorPool::new(
            vec![
                "http://fast.test/f".to_string(),
                "http://slow.test/f".to_string(),
            ],
            super::super::uri_selector::Strategy::Feedback,
            2,
            None,
        );
        pool.endgame.store(true, Ordering::Relaxed);
        pool.record_success("fast.test:80", 10 * 1024 * 1024, 1.0);
        pool.active.lock().insert("fast.test:80".to_string(), 1);
        let age = std::time::Duration::from_secs(3);
        let stops = [
            lease_at(&pool, 0, 1, age, 4096),
            lease_at(&pool, 1, 1, age, 4096),
        ];

        assert!(pool.rebalance_tick());
        let cancelled = stops.iter().filter(|s| s.is_cancelled()).count();
        assert_eq!(cancelled, 1, "only one fast slot is free");

        let left = usize::from(stops[0].is_cancelled());
        pool.end_lease(1 - left);
        assert!(pool.rebalance_tick());
        assert!(stops[left].is_cancelled());
    }

    #[test]
    fn a_stalled_disk_holds_at_most_four_mebibytes_of_chunks() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .max_blocking_threads(1)
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            for (chunk, fits) in [
                (400 * 1024, 10),
                (16 * 1024, CHUNK_CHANNEL_CAPACITY),
                (8 * 1024 * 1024, 1),
            ] {
                let (release, held) = std::sync::mpsc::channel::<()>();
                let blocker = tokio::task::spawn_blocking(move || held.recv());
                let dir = tempfile::tempdir().unwrap();
                let file = Arc::new(fs::File::create(dir.path().join("f")).unwrap());
                let writer =
                    ChunkWriter::spawn(file, 0, None, Arc::new(AtomicU64::new(0)), None, None);
                let bytes = Bytes::from(vec![0u8; chunk]);
                let mut queued = 0;
                while tokio::time::timeout(
                    std::time::Duration::from_millis(20),
                    writer.send(bytes.clone()),
                )
                .await
                .is_ok()
                {
                    queued += 1;
                    assert!(queued <= 64);
                }
                assert_eq!(queued, fits, "{chunk} byte chunks");
                drop(release);
                let _ = blocker.await;
                assert_eq!(writer.finish().await.unwrap(), (chunk * fits) as u64);
            }
        });
    }

    #[test]
    fn the_sidecar_exists_before_the_part_is_preallocated() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("f.part");
        fs::write(&part, b"partial").unwrap();
        let file = fs::OpenOptions::new().write(true).open(&part).unwrap();
        let queue = PieceQueue::new(4 * PIECE_SIZE);
        let meta = snapshot_piece_meta(&queue, 4 * PIECE_SIZE, &None, &None, &None);

        let result = preallocate_part(&file, &part, &meta, false, |file| {
            assert!(chunk_meta_path(&part).exists());
            file.set_len(2 * PIECE_SIZE)?;
            Err(std::io::Error::other("disk full"))
        });

        assert!(result.is_err());
        assert_eq!(fs::read(&part).unwrap(), b"partial");
        assert!(!chunk_meta_path(&part).exists());

        write_piece_meta(&part, &meta).unwrap();
        let full = |_: &fs::File| Err(std::io::Error::other("full"));
        let _ = preallocate_part(&file, &part, &meta, true, full);
        assert!(chunk_meta_path(&part).exists(), "an older sidecar stays");
    }

    #[test]
    fn a_part_is_not_allocated_without_its_record() {
        let dir = tempfile::tempdir().unwrap();
        // Leaves no room for the longer name of the record
        let part = dir.path().join("a".repeat(250));
        let queue = PieceQueue::new(4 * PIECE_SIZE);
        let meta = snapshot_piece_meta(&queue, 4 * PIECE_SIZE, &None, &None, &None);
        for (on_disk, pieced, kept) in [
            (7, false, 7),
            (7, true, 0),
            (4 * PIECE_SIZE, false, 0),
            (0, false, 0),
        ] {
            let file = fs::File::create(&part).unwrap();
            file.set_len(on_disk).unwrap();
            let result = preallocate_part(&file, &part, &meta, pieced, |file| {
                file.set_len(4 * PIECE_SIZE)
            });
            assert!(result.is_err());
            assert_eq!(file.metadata().unwrap().len(), kept, "{on_disk} {pieced}");
        }
    }

    #[test]
    fn an_older_record_makes_up_for_one_that_cannot_be_written() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("f.part");
        let file = fs::File::create(&part).unwrap();
        fs::create_dir(chunk_meta_path(&part)).unwrap();
        let queue = PieceQueue::new(4 * PIECE_SIZE);
        let etag = Some("\"a\"".to_string());
        let meta = snapshot_piece_meta(&queue, 4 * PIECE_SIZE, &etag, &None, &None);
        assert!(write_piece_meta(&part, &meta).is_err());
        let allocate = |file: &fs::File| file.set_len(4 * PIECE_SIZE);
        preallocate_part(&file, &part, &meta, true, allocate).unwrap();
        assert_eq!(file.metadata().unwrap().len(), 4 * PIECE_SIZE);
    }

    #[tokio::test]
    async fn a_cancelled_verification_keeps_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("f.part");
        fs::write(&path, b"abc").unwrap();
        let whole = Some(
            super::super::hasher::WholeChecksum::parse(&format!("sha-256={}", "0".repeat(64)))
                .unwrap(),
        );
        let pieces = Some(
            super::super::hasher::PieceChecksums::parse(&format!("sha-256={}", "0".repeat(64)))
                .unwrap(),
        );
        let cancel = CancellationToken::new();
        cancel.cancel();

        for (pieces, whole) in [(&None, &whole), (&pieces, &None), (&pieces, &whole)] {
            let result = verify_output(&path, 3, pieces, whole, &cancel).await;
            assert_eq!(result, Err(VERIFY_CANCELLED.to_string()));
            assert!(path.exists());
        }
    }

    fn unreachable_worker(
        max_retries: u32,
    ) -> (
        Arc<MirrorPool>,
        Arc<PieceQueue>,
        tokio::task::JoinHandle<Result<(), String>>,
    ) {
        let port = {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            listener.local_addr().unwrap().port()
        };
        let pool = Arc::new(MirrorPool::new(
            vec![format!("http://127.0.0.1:{port}/f")],
            super::super::uri_selector::Strategy::Feedback,
            1,
            None,
        ));
        let queue = Arc::new(PieceQueue::new(PIECE_SIZE));
        let (worker_pool, worker_queue) = (Arc::clone(&pool), Arc::clone(&queue));
        let worker = tokio::spawn(async move {
            piece_worker(
                0,
                &Client::builder().build().unwrap(),
                worker_pool,
                &[HeaderMap::new()],
                Arc::new(tempfile::tempfile().unwrap()),
                worker_queue,
                Arc::new(AtomicU64::new(0)),
                CancellationToken::new(),
                Throttle::unlimited(),
                None,
                None,
                None,
                None,
                max_retries,
                None,
            )
            .await
        });
        (pool, queue, worker)
    }

    #[tokio::test]
    async fn an_unanswered_piece_request_waits_longer_each_time() {
        let started = std::time::Instant::now();
        let (_, _, worker) = unreachable_worker(1);

        let result = worker.await.unwrap();

        assert!(result.unwrap_err().contains("HTTP request failed"));
        assert!(started.elapsed() >= std::time::Duration::from_millis(1900));
    }

    #[tokio::test]
    async fn a_worker_backing_off_leaves_once_the_download_is_finished() {
        let (pool, queue, worker) = unreachable_worker(5);
        let failed = || {
            let stats = pool.stats.lock();
            stats.get(&pool.keys[0]).is_some_and(|s| s.fail_count > 0)
        };
        while !failed() {
            assert!(!worker.is_finished());
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        queue.complete(0);

        let left = tokio::time::timeout(std::time::Duration::from_secs(1), worker).await;
        assert_eq!(left.expect("still backing off").unwrap(), Ok(()));
    }

    #[test]
    fn the_long_back_off_waits_until_every_mirror_is_failing() {
        let pool = two_mirror_pool();
        let delay = |error| pool.retry_delay(error, 3).as_secs();
        pool.record_failure(&pool.keys[0]);
        assert_eq!(delay("HTTP request failed: refused"), 3);
        pool.record_failure(&pool.keys[1]);
        assert_eq!(delay("HTTP request failed: refused"), 8);
        assert_eq!(delay("HTTP error: 503"), 3);
        pool.record_success(&pool.keys[1], 1, 1.0);
        assert_eq!(delay("HTTP request failed: refused"), 3);
    }

    #[test]
    fn only_quick_or_temporary_probe_failures_are_tried_again() {
        let quick = std::time::Duration::from_millis(100);
        let slow = PROBE_QUICK_FAILURE;
        assert!(worth_one_more_probe(
            "Range probe HTTP error: 503",
            slow,
            true
        ));
        assert!(!worth_one_more_probe(
            "Range probe HTTP error: 404",
            quick,
            false
        ));
        assert!(worth_one_more_probe(
            "Range probe request failed: reset",
            quick,
            false
        ));
        assert!(!worth_one_more_probe(
            "Range probe request failed: reset",
            slow,
            false
        ));
        assert!(!worth_one_more_probe(
            "Range probe request failed: reset",
            quick,
            true
        ));
        assert!(!worth_one_more_probe("Range probe timed out", quick, false));
        let delays: Vec<u64> = (1..=6).map(|n| reconnect_delay(n).as_secs()).collect();
        assert_eq!(delays, [2, 4, 8, 16, 30, 30]);
    }

    #[test]
    fn mirror_usage_counts_live_and_finished_bytes() {
        let pool = two_mirror_pool();
        let completed = Arc::new(AtomicU32::new(100));
        pool.lease(
            3,
            PieceLease {
                mirror: 1,
                started: std::time::Instant::now(),
                start_completed: 100,
                length: PIECE_SIZE as u32,
                completed: Arc::clone(&completed),
                stop: CancellationToken::new(),
                watch: None,
            },
        );
        completed.store(600, Ordering::Relaxed);
        assert_eq!(pool.mirror_usage(), vec![(0, 0, false), (500, 1, false)]);

        completed.store(900, Ordering::Relaxed);
        pool.end_lease(3);
        assert_eq!(pool.mirror_usage(), vec![(0, 0, false), (800, 0, false)]);

        for _ in 0..3 {
            pool.record_failure("fast.test:80");
        }
        assert_eq!(pool.mirror_usage()[0], (0, 0, true));
    }

    #[test]
    fn tracker_reports_per_mirror_state_and_keeps_totals_after_detach() {
        let pool = Arc::new(two_mirror_pool());
        let tracker = MirrorTracker::default();
        assert!(tracker.snapshot().is_empty());
        {
            let _attached = tracker.attach(Arc::clone(&pool));
            let completed = Arc::new(AtomicU32::new(0));
            pool.lease(
                0,
                PieceLease {
                    mirror: 0,
                    started: std::time::Instant::now(),
                    start_completed: 0,
                    length: PIECE_SIZE as u32,
                    completed: Arc::clone(&completed),
                    stop: CancellationToken::new(),
                    watch: None,
                },
            );
            completed.store(4096, Ordering::Relaxed);
            for _ in 0..3 {
                pool.record_failure("slow.test:80");
            }
            let live = tracker.snapshot();
            assert_eq!(live[0].uri, "http://fast.test/f");
            assert_eq!(
                (live[0].completed, live[0].connections, live[0].state),
                (4096, 1, MirrorState::Active)
            );
            assert_eq!(live[1].state, MirrorState::Failing);
        }
        let kept = tracker.snapshot();
        assert_eq!(
            (
                kept[0].completed,
                kept[0].connections,
                kept[0].speed,
                kept[0].state
            ),
            (4096, 0, 0, MirrorState::Idle)
        );
        assert_eq!(kept[1].state, MirrorState::Failing);

        tracker.clear();
        assert!(tracker.snapshot().is_empty());
    }

    #[test]
    fn resolved_target_strips_headers_cross_origin() {
        use super::super::uri_selector::Strategy;
        let orig = "https://a.test/f".to_string();
        let pool = MirrorPool::new(
            vec![orig.clone()],
            Strategy::Feedback,
            4,
            Some((orig.clone(), "https://cdn.test/x?sig=1".to_string())),
        );
        let base = h(&[
            ("authorization", "Bearer t"),
            ("cookie", "a=b"),
            ("x-token", "secret"),
            ("user-agent", "ua"),
        ]);
        let (url, headers, cached) = pool.target(0, &base);
        assert!(cached);
        assert_eq!(url, "https://cdn.test/x?sig=1");
        assert!(headers.get("authorization").is_none());
        assert!(headers.get("cookie").is_none());
        assert!(headers.get("x-token").is_none());
        assert_eq!(headers.get("user-agent").unwrap(), "ua");

        pool.record_resolved(0, "https://a.test/other");
        pool.forget_resolved(0);
        let (url, headers, cached) = pool.target(0, &base);
        assert!(!cached);
        assert_eq!(url, orig);
        assert!(headers.get("authorization").is_some());

        pool.record_resolved(0, "https://a.test/real");
        let (_, headers, cached) = pool.target(0, &base);
        assert!(cached);
        assert!(headers.get("authorization").is_some());
    }

    #[test]
    fn unsatisfied_range_total_parses_star_form() {
        let headers = h(&[("content-range", "bytes */1234")]);
        assert_eq!(unsatisfied_range_total(&headers), Some(1234));
        assert_eq!(
            unsatisfied_range_total(&h(&[("content-range", "bytes 0-1/5")])),
            None
        );
    }

    #[test]
    fn chunk_meta_save_is_atomic_and_probe_from_sidecar_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let part = dir.path().join("f.bin.part");
        fs::write(&part, vec![0u8; 10]).unwrap();
        let queue = PieceQueue::new(PIECE_SIZE * 2);
        queue.pieces[0].completed.store(5, Ordering::Relaxed);
        let etag = Some("\"abc\"".to_string());
        save_piece_meta(&part, &queue, PIECE_SIZE * 2, &etag, &None, &None);
        assert!(!dir.path().join("f.bin.part.chunks.tmp").exists());
        let probe = probe_from_sidecar(&part).expect("sidecar usable");
        assert_eq!(probe.content_length, PIECE_SIZE * 2);
        assert_eq!(probe.etag, etag);
        assert!(probe.range_supported);
        delete_chunk_meta(&part);
        assert!(probe_from_sidecar(&part).is_none());
    }

    #[test]
    fn same_origin_compares_scheme_host_port() {
        assert!(same_origin("https://a.test/x", "https://A.test:443/y"));
        assert!(!same_origin("https://a.test/x", "http://a.test/x"));
        assert!(!same_origin("https://a.test/x", "https://b.test/x"));
        assert!(!same_origin("https://a.test:8443/x", "https://a.test/x"));
    }

    #[test]
    fn queue_reports_inflight_pieces() {
        let q = PieceQueue::new(PIECE_SIZE * 2);
        assert!(!q.has_inflight());
        let a = q.claim_next().unwrap();
        assert!(q.has_inflight());
        q.complete(a);
        assert!(!q.has_inflight());
    }

    #[tokio::test]
    async fn idle_worker_wakes_when_the_last_piece_completes() {
        let q = Arc::new(PieceQueue::new(PIECE_SIZE));
        let idx = q.claim_next().unwrap();
        let waiter = tokio::spawn({
            let q = Arc::clone(&q);
            async move { q.wait_for_change().await }
        });
        tokio::task::yield_now().await;
        q.complete(idx);
        tokio::time::timeout(std::time::Duration::from_secs(1), waiter)
            .await
            .expect("completion wakes the idle worker")
            .unwrap();
        q.wait_for_change().await;
    }

    #[tokio::test]
    async fn idle_timeout_fires_and_cancel_wins() {
        let cancel = CancellationToken::new();
        let r = with_idle_timeout(
            Some(std::time::Duration::from_millis(20)),
            &cancel,
            std::future::pending::<()>(),
        )
        .await;
        assert_eq!(r, Err(IdleError::TimedOut));
        let r = with_idle_timeout(None, &cancel, async { 7 }).await;
        assert_eq!(r, Ok(7));
        cancel.cancel();
        let r = with_idle_timeout(None, &cancel, std::future::pending::<()>()).await;
        assert_eq!(r, Err(IdleError::Cancelled));
    }

    #[tokio::test]
    async fn a_checksum_option_is_verified_and_a_mismatch_removes_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("file.bin");
        std::fs::write(&path, b"abc").unwrap();
        let mut options = Map::new();
        assert!(verify_checksum_option(&path, &options).await.is_ok());

        options.insert(
            "checksum".into(),
            Value::String(
                "sha-256=ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
            ),
        );
        assert!(verify_checksum_option(&path, &options).await.is_ok());
        assert!(path.exists());

        options.insert(
            "checksum".into(),
            Value::String(
                "sha-256=0000000000000000000000000000000000000000000000000000000000000000".into(),
            ),
        );
        assert!(verify_checksum_option(&path, &options).await.is_err());
        assert!(!path.exists());
    }

    #[test]
    fn the_first_part_path_follows_the_name_or_the_link() {
        assert_eq!(
            initial_part_path("/d", "", "http://h/a/file.bin"),
            Path::new("/d/file.bin.part")
        );
        assert_eq!(
            initial_part_path("/d", "named.iso", "http://h/a/file.bin"),
            Path::new("/d/named.iso.part")
        );
    }

    #[test]
    fn adopt_suggested_filename_proceeds_when_finalized_target_exists() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path();
        let current_part = dir_path.join("download.part");
        std::fs::write(&current_part, b"").unwrap();
        std::fs::write(dir_path.join("Report.pdf"), b"existing").unwrap();

        let (name, new_part) =
            adopt_suggested_filename("Report.pdf", "download", &current_part, dir_path).unwrap();
        assert_eq!(name, "Report.pdf");
        assert_eq!(new_part, dir_path.join("Report.pdf.part"));
    }

    #[test]
    fn adopt_suggested_filename_skips_when_other_part_in_progress() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path();
        let current_part = dir_path.join("download.part");
        std::fs::write(&current_part, b"").unwrap();
        std::fs::write(dir_path.join("Report.pdf.part"), b"halfway").unwrap();

        let result = adopt_suggested_filename("Report.pdf", "download", &current_part, dir_path);
        assert!(
            result.is_none(),
            "must not adopt when another .part is mid-flight"
        );
    }

    #[test]
    fn finalize_download_dedups_when_target_exists() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path();
        std::fs::write(dir_path.join("Report.pdf"), b"original").unwrap();
        let part = dir_path.join("Report.pdf.part");
        std::fs::write(&part, b"second download").unwrap();

        let final_path = finalize_download(&part, "Report.pdf", dir_path, true).unwrap();

        assert_eq!(final_path, dir_path.join("Report.1.pdf"));
        assert_eq!(
            std::fs::read(dir_path.join("Report.pdf")).unwrap(),
            b"original"
        );
        assert_eq!(std::fs::read(&final_path).unwrap(), b"second download");
    }

    #[test]
    fn finalize_download_overwrites_when_renaming_disabled() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path();
        std::fs::write(dir_path.join("Report.pdf"), b"original").unwrap();
        let part = dir_path.join("Report.pdf.part");
        std::fs::write(&part, b"second download").unwrap();

        let final_path = finalize_download(&part, "Report.pdf", dir_path, false).unwrap();

        assert_eq!(final_path, dir_path.join("Report.pdf"));
        assert_eq!(std::fs::read(&final_path).unwrap(), b"second download");
    }

    #[test]
    fn adopt_suggested_filename_proceeds_when_target_clear() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path();
        let current_part = dir_path.join("download.part");
        std::fs::write(&current_part, b"").unwrap();

        let (name, new_part) =
            adopt_suggested_filename("Report.pdf", "download", &current_part, dir_path).unwrap();
        assert_eq!(name, "Report.pdf");
        assert_eq!(new_part, dir_path.join("Report.pdf.part"));
    }

    #[test]
    fn apply_remote_file_time_sets_last_modified() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("download.bin");
        std::fs::write(&path, b"content").unwrap();

        let last_modified = "Sun, 06 Nov 1994 08:49:37 GMT";
        let expected = parse_http_date(last_modified).unwrap();
        apply_remote_file_time(&path, last_modified);

        let actual = std::fs::metadata(&path).unwrap().modified().unwrap();
        let difference = actual
            .duration_since(expected)
            .unwrap_or_else(|error| error.duration());
        assert!(
            difference <= std::time::Duration::from_secs(2),
            "expected mtime {expected:?}, got {actual:?}"
        );
    }

    #[test]
    fn apply_remote_file_time_ignores_set_time_errors() {
        let dir = tempfile::tempdir().unwrap();
        let missing_path = dir.path().join("missing.bin");

        apply_remote_file_time(&missing_path, "Sun, 06 Nov 1994 08:49:37 GMT");

        assert!(!missing_path.exists());
    }

    #[tokio::test]
    async fn speed_tracker_publishes_the_rate_and_clears_it_on_cancel() {
        let completed = Arc::new(AtomicU64::new(0));
        let speed = Arc::new(AtomicU64::new(0));
        let cancel = CancellationToken::new();
        let handle = spawn_speed_tracker(completed.clone(), speed.clone(), cancel.clone());

        let mut seen = 0;
        for _ in 0..20 {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            completed.fetch_add(25_000, Ordering::Relaxed);
            seen = speed.load(Ordering::Relaxed);
            if seen > 0 {
                break;
            }
        }
        assert!(seen > 0, "speed stayed at zero");

        cancel.cancel();
        handle.await.unwrap();
        assert_eq!(speed.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn reclaim_stall_after_uses_explicit_limit_and_saturates_without_panic() {
        assert_eq!(reclaim_stall_after(0, 4), RECLAIM_STALL);
        let limit = 10 * 1024;
        let expected = std::time::Duration::from_secs_f64(
            4.0 * 4.0 * Throttle::quantum_for(limit) as f64 / limit as f64,
        );
        assert_eq!(reclaim_stall_after(limit, 4), expected.max(RECLAIM_STALL));
        assert_eq!(reclaim_stall_after(1, usize::MAX), std::time::Duration::MAX);

        use super::super::uri_selector::Strategy;
        let global = Arc::new(SpeedLimiter::new(1));
        let task = Arc::new(SpeedLimiter::new(0));
        let mut pool = MirrorPool::new(vec!["http://a.test/f".into()], Strategy::Feedback, 4, None);
        pool.throttle = Throttle::new(global.clone(), task);
        let now = std::time::Instant::now();
        let completed = Arc::new(AtomicU32::new(0));
        pool.leases.lock().insert(
            0,
            PieceLease {
                mirror: 0,
                started: now - std::time::Duration::from_secs(60),
                start_completed: 0,
                completed,
                length: PIECE_SIZE as u32,
                stop: CancellationToken::new(),
                watch: None,
            },
        );
        pool.endgame.store(true, Ordering::Release);
        pool.idle.store(1, Ordering::Release);
        assert!(pool.lagging_leases(now).is_empty());
        global.set_limit(0);
        assert_eq!(pool.lagging_leases(now).len(), 1);
    }
}
