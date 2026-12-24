use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;

use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::parser::{self, ParsedPlaylist, Variant};
use super::segment;
use crate::engine::http;
use crate::engine::speed_limiter::{SpeedEma, SpeedLimiter, MIN_EMA_SAMPLE_SECS};

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct StagingLeaseKey {
    dir: PathBuf,
    name: String,
    name_lower: String,
    case_sensitive: bool,
}

impl StagingLeaseKey {
    fn new(dir_path: &Path, dir_name: &str) -> Self {
        let dir = std::fs::canonicalize(dir_path).unwrap_or_else(|_| dir_path.to_path_buf());
        let case_sensitive = dir_case_insensitivity(&dir) == Some(false);
        Self {
            dir,
            name: dir_name.to_string(),
            name_lower: dir_name.to_lowercase(),
            case_sensitive,
        }
    }

    fn conflicts_with(&self, other: &Self) -> bool {
        if self.dir != other.dir {
            return false;
        }
        if self.case_sensitive && other.case_sensitive {
            self.name == other.name
        } else {
            self.name_lower == other.name_lower
        }
    }
}

struct ActiveStagingLease {
    id: u64,
    key: StagingLeaseKey,
}

#[derive(Default)]
pub(crate) struct M3u8StagingLeases {
    next_id: AtomicU64,
    active: risuko_util::sync::Mutex<Vec<ActiveStagingLease>>,
}

pub(crate) struct M3u8StagingLeaseGuard {
    leases: Arc<M3u8StagingLeases>,
    entries: Vec<(u64, StagingLeaseKey)>,
}

impl M3u8StagingLeaseGuard {
    fn release_key(&mut self, key: &StagingLeaseKey) {
        if let Some(pos) = self.entries.iter().position(|(_, k)| k == key) {
            let (id, _) = self.entries.remove(pos);
            self.leases.active.lock().retain(|entry| entry.id != id);
        }
    }
}

impl Drop for M3u8StagingLeaseGuard {
    fn drop(&mut self) {
        let mut active = self.leases.active.lock();
        for (id, _) in &self.entries {
            active.retain(|entry| entry.id != *id);
        }
    }
}

impl M3u8StagingLeases {
    pub(crate) fn try_acquire_single(
        self: &Arc<Self>,
        key: StagingLeaseKey,
    ) -> Option<M3u8StagingLeaseGuard> {
        let mut active = self.active.lock();
        if active.iter().any(|entry| entry.key.conflicts_with(&key)) {
            return None;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        active.push(ActiveStagingLease {
            id,
            key: key.clone(),
        });
        Some(M3u8StagingLeaseGuard {
            leases: Arc::clone(self),
            entries: vec![(id, key)],
        })
    }

    pub(crate) fn try_acquire_pair(
        self: &Arc<Self>,
        first: StagingLeaseKey,
        second: StagingLeaseKey,
    ) -> Option<M3u8StagingLeaseGuard> {
        let mut active = self.active.lock();
        if active
            .iter()
            .any(|entry| entry.key.conflicts_with(&first) || entry.key.conflicts_with(&second))
        {
            return None;
        }
        let first_id = self.next_id.fetch_add(1, Ordering::Relaxed);
        active.push(ActiveStagingLease {
            id: first_id,
            key: first.clone(),
        });
        if second != first {
            let second_id = self.next_id.fetch_add(1, Ordering::Relaxed);
            active.push(ActiveStagingLease {
                id: second_id,
                key: second.clone(),
            });
            Some(M3u8StagingLeaseGuard {
                leases: Arc::clone(self),
                entries: vec![(first_id, first), (second_id, second)],
            })
        } else {
            Some(M3u8StagingLeaseGuard {
                leases: Arc::clone(self),
                entries: vec![(first_id, first)],
            })
        }
    }
}

#[derive(Clone, Default)]
pub(crate) struct M3u8StagingResume {
    pub source_gid: Option<String>,
    pub blocked_dirs: Vec<String>,
    pub can_adopt_source: bool,
    pub leases: Option<Arc<M3u8StagingLeases>>,
    pub resolved_dir: Option<Arc<risuko_util::sync::Mutex<Option<ResolvedM3u8TempDir>>>>,
    pub has_data: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ResolvedM3u8TempDir {
    pub dir_name: String,
    pub adopted_from_source: bool,
    pub used_own_gid: bool,
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_m3u8_download_with_resume(
    gid: &str,
    uri: &str,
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
    staging_resume: Option<M3u8StagingResume>,
) -> Result<PathBuf, String> {
    tracing::info!(
        "[m3u8] Starting download: uri={}, dir={dir}, out={out}",
        crate::engine::util::redact_url(uri)
    );

    let dir_path = Path::new(dir);
    std::fs::create_dir_all(dir_path).map_err(|e| format!("Failed to create dir: {e}"))?;

    let headers = RequestHeaders::new(options, uri);
    let concurrency = segment_concurrency(options);
    let client = build_client(options, concurrency > 1)?;

    let has_data = staging_resume.as_ref().is_some_and(|r| r.has_data);
    let playlist =
        parser::fetch_and_parse_playlist(uri, &client, &headers, has_data, &cancel_token).await?;

    let mut bandwidth = 0;
    let (media_playlist_url, media_playlist) = match playlist {
        ParsedPlaylist::Master { variants } => {
            if variants.is_empty() {
                return Err("Master playlist has no variants".to_string());
            }
            let variant = select_variant(&variants, options);
            if variant.separate_audio {
                tracing::warn!(
                    "[m3u8] Variant uses a separate audio rendition, which is not downloaded; the output has no audio"
                );
            }
            tracing::info!(
                "[m3u8] Selected variant: bandwidth={}, url={}",
                variant.bandwidth,
                crate::engine::util::redact_url(&variant.url)
            );
            bandwidth = variant.bandwidth;
            let media = parser::fetch_and_parse_playlist(
                &variant.url,
                &client,
                &headers,
                has_data,
                &cancel_token,
            )
            .await?;
            (variant.url.clone(), media)
        }
        media @ ParsedPlaylist::Media { .. } => (uri.to_string(), media),
    };

    let ParsedPlaylist::Media {
        segments,
        media_sequence,
        end_list,
    } = media_playlist
    else {
        return Err("Expected media playlist after variant resolution".to_string());
    };

    if !end_list {
        return Err("Live streams (no #EXT-X-ENDLIST) are not supported".to_string());
    }

    if segments.is_empty() {
        return Err("Media playlist has no segments".to_string());
    }

    check_cancelled(&cancel_token)?;

    let total_segments = segments.len();
    tracing::info!(
        "[m3u8] Downloading {total_segments} segments from {}",
        crate::engine::util::redact_url(&media_playlist_url)
    );

    let filename = if out.is_empty() {
        infer_filename_from_uri(uri)
    } else {
        out.to_string()
    };
    let (temp_dir, resolved, _staging_lease) = resolve_playlist_temp_dir(
        dir_path,
        gid,
        &filename,
        uri,
        &media_playlist_url,
        bandwidth,
        &segments,
        media_sequence,
        staging_resume.as_ref(),
    )
    .await?;
    if let Some(slot) = staging_resume
        .as_ref()
        .and_then(|r| r.resolved_dir.as_ref())
    {
        *slot.lock() = Some(resolved);
    }

    let speed_completed = completed.clone();
    let speed_val = speed.clone();
    let speed_cancel = cancel_token.clone();
    let speed_tracker = tokio::spawn(async move {
        run_speed_tracker(speed_completed, speed_val, speed_cancel).await;
    });

    let segments_result = segment::download_segments(
        &segments,
        media_sequence,
        &temp_dir,
        &client,
        &headers,
        total.clone(),
        completed.clone(),
        connections.clone(),
        cancel_token.clone(),
        global_limiter,
        task_limiter,
        concurrency,
    )
    .await;

    let (seg_paths, progress) = match segments_result {
        Ok(result) => result,
        Err(e) => {
            cancel_token.cancel();
            speed.store(0, Ordering::Relaxed);
            speed_tracker.abort();
            return Err(e);
        }
    };

    speed.store(0, Ordering::Relaxed);
    speed_tracker.abort();

    check_cancelled(&cancel_token)?;

    let final_ts_path =
        concatenate_segments_unique(&seg_paths, dir_path, &filename, &cancel_token).await?;

    if let Ok(meta) = tokio::fs::metadata(&final_ts_path).await {
        let file_size = meta.len();
        total.store(file_size, Ordering::Relaxed);
        completed.store(file_size, Ordering::Relaxed);
    }

    let output_format = options
        .get("m3u8-output-format")
        .and_then(|v| v.as_str())
        .unwrap_or("ts");

    let final_path = finish_output(final_ts_path, output_format, &cancel_token).await?;

    segment::cleanup_progress(&progress);
    let _ = tokio::fs::remove_dir_all(&temp_dir).await;
    speed.store(0, Ordering::Relaxed);

    tracing::info!("[m3u8] Download complete: {}", final_path.display());
    Ok(final_path)
}

async fn finish_output(
    final_ts_path: PathBuf,
    output_format: &str,
    cancel_token: &CancellationToken,
) -> Result<PathBuf, String> {
    let final_path = if output_format == "mp4" {
        let remuxed = match remux_to_mp4(&final_ts_path, cancel_token).await {
            Ok(mp4_path) => match crate::engine::util::flush_file(&mp4_path).await {
                Ok(()) => Ok(mp4_path),
                Err(e) => {
                    let _ = tokio::fs::remove_file(&mp4_path).await;
                    Err(format!("the .mp4 could not be flushed: {e}"))
                }
            },
            Err(e) => Err(e),
        };
        match remuxed {
            Ok(mp4_path) => {
                let _ = tokio::fs::remove_file(&final_ts_path).await;
                mp4_path
            }
            Err(e) if e == "cancelled" => {
                let _ = tokio::fs::remove_file(&final_ts_path).await;
                return Err(e);
            }
            Err(e) => {
                tracing::warn!("[m3u8] ffmpeg remux failed, keeping .ts output: {e}");
                final_ts_path
            }
        }
    } else {
        final_ts_path
    };
    // the segments are still on disk, so a paused task keeps no output and merges again on resume
    if let Err(e) = check_cancelled(cancel_token) {
        let _ = tokio::fs::remove_file(&final_path).await;
        return Err(e);
    }
    Ok(final_path)
}

fn check_cancelled(cancel_token: &CancellationToken) -> Result<(), String> {
    if cancel_token.is_cancelled() {
        return Err("cancelled".to_string());
    }
    Ok(())
}

async fn run_speed_tracker(
    completed: Arc<AtomicU64>,
    speed: Arc<AtomicU64>,
    cancel_token: CancellationToken,
) {
    let mut last_bytes = completed.load(Ordering::Relaxed);
    let mut last_time = tokio::time::Instant::now();
    let mut ema = SpeedEma::new();
    let mut interval = tokio::time::interval(std::time::Duration::from_millis(500));
    interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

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
    }
}

fn select_variant<'a>(variants: &'a [Variant], options: &Map<String, Value>) -> &'a Variant {
    if let Some(chosen_url) = options.get("m3u8-variant-url").and_then(|v| v.as_str()) {
        if let Some(v) = variants.iter().find(|v| v.url == chosen_url) {
            return v;
        }
        let path = url_path(chosen_url);
        let mut same_path = variants.iter().filter(|v| url_path(&v.url) == path);
        if let (Some(v), None) = (same_path.next(), same_path.next()) {
            return v;
        }
    }

    variants
        .iter()
        .max_by_key(|v| v.bandwidth)
        .unwrap_or(&variants[0])
}

#[derive(Clone, PartialEq, Eq)]
struct NetrcStamp {
    path: PathBuf,
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    ino: u64,
    #[cfg(unix)]
    ctime_nsec: i64,
}

fn netrc_stamp(path: &Path) -> Option<NetrcStamp> {
    let meta = std::fs::metadata(path).ok()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(NetrcStamp {
            path: path.to_path_buf(),
            len: meta.len(),
            modified: meta.modified().ok(),
            ino: meta.ino(),
            ctime_nsec: meta.ctime_nsec(),
        })
    }
    #[cfg(not(unix))]
    {
        Some(NetrcStamp {
            path: path.to_path_buf(),
            len: meta.len(),
            modified: meta.modified().ok(),
        })
    }
}

#[derive(Clone)]
pub(super) struct RequestHeaders {
    base: risuko_http::header::HeaderMap,
    primary: String,
    options: Map<String, Value>,
    cache: Arc<
        risuko_util::sync::Mutex<std::collections::HashMap<String, risuko_http::header::HeaderMap>>,
    >,
    netrc_cache:
        Arc<risuko_util::sync::Mutex<Option<(NetrcStamp, Arc<crate::engine::netrc::Netrc>)>>>,
}

impl RequestHeaders {
    pub(super) fn new(options: &Map<String, Value>, primary: &str) -> Self {
        Self {
            base: http::build_headers(options),
            primary: primary.to_string(),
            options: options.clone(),
            cache: Arc::new(risuko_util::sync::Mutex::new(
                std::collections::HashMap::new(),
            )),
            netrc_cache: Arc::new(risuko_util::sync::Mutex::new(None)),
        }
    }

    fn load_netrc_cached(&self, path: &Path) -> Option<Arc<crate::engine::netrc::Netrc>> {
        let Some(stamp) = netrc_stamp(path) else {
            *self.netrc_cache.lock() = None;
            return None;
        };
        if let Some((cached_stamp, cached_netrc)) = self.netrc_cache.lock().as_ref() {
            if *cached_stamp == stamp {
                return Some(Arc::clone(cached_netrc));
            }
        }
        let parsed = crate::engine::netrc::Netrc::from_path(path)
            .ok()
            .map(Arc::new);
        let mut guard = self.netrc_cache.lock();
        *guard = parsed.as_ref().map(|n| (stamp, Arc::clone(n)));
        parsed
    }

    pub(super) fn for_url(&self, url: &str) -> risuko_http::header::HeaderMap {
        let key = header_cache_key(url);
        let cached = self.cache.lock().get(&key).cloned();
        let mut headers = match cached {
            Some(cached) => cached,
            None => {
                let computed =
                    http::static_headers_for_uri(&self.base, url, &self.primary, &self.options);
                let mut cache = self.cache.lock();
                if cache.len() < 64 {
                    cache.insert(key, computed.clone());
                }
                computed
            }
        };
        http::apply_netrc_auth_with(&mut headers, url, &self.options, |path| {
            self.load_netrc_cached(path)
        });
        headers
    }
}

fn header_cache_key(url: &str) -> String {
    if let Ok(parsed) = url::Url::parse(url) {
        let scheme = parsed.scheme();
        let user = parsed.username();
        let pass = parsed.password().unwrap_or_default();
        let host = parsed.host_str().unwrap_or_default();
        let port = parsed.port_or_known_default().unwrap_or(0);
        format!("{scheme}://{user}:{pass}@{host}:{port}")
    } else {
        url.to_string()
    }
}

fn client_headers(options: &Map<String, Value>) -> risuko_http::header::HeaderMap {
    let mut headers = http::build_headers(options);
    headers.remove(risuko_http::header::AUTHORIZATION);
    headers.remove(risuko_http::header::COOKIE);
    headers
}

fn segment_concurrency(options: &Map<String, Value>) -> usize {
    let count = |key: &str| {
        options.get(key).and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
    };
    let split = count("split").unwrap_or(5).max(1);
    let per_server = count("max-connection-per-server").map_or(split, |n| n.max(1));
    usize::try_from(split.min(per_server)).unwrap_or(usize::MAX)
}

fn build_client(
    options: &Map<String, Value>,
    http1_only: bool,
) -> Result<risuko_http::Client, String> {
    let connect_timeout = options
        .get("connect-timeout")
        .and_then(|v| v.as_u64().or_else(|| v.as_str()?.trim().parse().ok()))
        .filter(|secs| *secs > 0)
        .unwrap_or(30);
    let mut builder = risuko_http::Client::builder()
        .redirect(risuko_http::redirect::Policy::limited(10))
        // HTTP/1.1 gives every concurrent segment its own connection
        .http1_only(http1_only)
        .connect_timeout(std::time::Duration::from_secs(connect_timeout))
        .tcp_nodelay(true)
        .tcp_keepalive(std::time::Duration::from_secs(60));

    let headers = client_headers(options);
    if !headers.contains_key(risuko_http::header::USER_AGENT) {
        builder = builder.user_agent("Mozilla/5.0");
    }
    builder = builder.default_headers(headers);

    if let Some(proxy_url) = options
        .get("all-proxy")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let proxy =
            risuko_http::Proxy::all(proxy_url).map_err(|e| format!("Invalid proxy: {e}"))?;
        builder = builder.proxy(proxy);
    }

    if let Some(no_proxy) = options
        .get("no-proxy")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|value| !value.is_empty())
    {
        let matcher = risuko_http::NoProxy::parse(no_proxy);
        if !matcher.is_empty() {
            builder = builder.no_proxy(matcher);
        }
    }

    if let Some(jar) = http::load_cookie_jar(options) {
        builder = builder.cookie_provider(jar);
    }

    builder
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {e}"))
}

fn infer_filename_from_uri(uri: &str) -> String {
    let path = uri.split('?').next().unwrap_or(uri);
    let path = path.split('#').next().unwrap_or(path);
    let name = path.rsplit('/').next().unwrap_or("download");

    if let Some(stem) = name
        .strip_suffix(".m3u8")
        .or_else(|| name.strip_suffix(".m3u"))
    {
        format!("{stem}.ts")
    } else if name.is_empty() {
        "download.ts".to_string()
    } else {
        format!("{name}.ts")
    }
}

fn playlist_hash(playlist_url: &str, segments: &[parser::Segment], media_sequence: u64) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    playlist_url.hash(&mut hasher);
    media_sequence.hash(&mut hasher);
    for seg in segments {
        seg.url.hash(&mut hasher);
        if let Some(br) = &seg.byte_range {
            br.offset.hash(&mut hasher);
            br.length.hash(&mut hasher);
        }
    }
    hasher.finish()
}

fn url_path(url: &str) -> String {
    url::Url::parse(url).map_or_else(|_| url.to_string(), |parsed| parsed.path().to_string())
}

fn token_free_identity(
    task_uri: &str,
    media_url: &str,
    bandwidth: u64,
    segments: &[parser::Segment],
) -> Option<(String, Vec<parser::Segment>)> {
    let has_query = |url: &str| url::Url::parse(url).is_ok_and(|u| u.query().is_some());
    let server_issued_query = media_url != task_uri && has_query(media_url);
    if !server_issued_query && !segments.iter().any(|seg| has_query(&seg.url)) {
        return None;
    }
    let mut seen = std::collections::HashSet::new();
    let mut bare = segments.to_vec();
    for seg in &mut bare {
        seg.url = url_path(&seg.url);
        let range = seg.byte_range.as_ref().map(|r| (r.offset, r.length));
        if !seen.insert((seg.url.clone(), range)) {
            return None;
        }
    }
    let playlist = format!("{task_uri}\n{bandwidth}\n{}", url_path(media_url));
    Some((playlist, bare))
}

#[allow(clippy::too_many_arguments)]
async fn resolve_playlist_temp_dir(
    dir_path: &Path,
    gid: &str,
    filename: &str,
    task_uri: &str,
    media_url: &str,
    bandwidth: u64,
    segments: &[parser::Segment],
    media_sequence: u64,
    resume: Option<&M3u8StagingResume>,
) -> Result<(PathBuf, ResolvedM3u8TempDir, Option<M3u8StagingLeaseGuard>), String> {
    // a partial download already named after the full URLs keeps that name
    let named_in_full = || {
        let source = resume.and_then(|r| r.source_gid.as_deref());
        std::iter::once(gid)
            .chain(source)
            .map(|gid| temp_dir_name_for(gid, filename, media_url, segments, media_sequence))
            .chain([legacy_temp_dir_name_for(
                filename,
                media_url,
                segments,
                media_sequence,
            )])
            .any(|name| is_real_dir(&dir_path.join(name)))
    };
    let stable = token_free_identity(task_uri, media_url, bandwidth, segments);
    let (key_url, key_segments) = match &stable {
        Some((url, bare)) if !named_in_full() => (url.as_str(), bare.as_slice()),
        _ => (media_url, segments),
    };
    resolve_m3u8_temp_dir(
        dir_path,
        gid,
        filename,
        key_url,
        key_segments,
        media_sequence,
        resume,
    )
    .await
}

const MAX_DIR_NAME_BYTES: usize = 255;

fn gid_component(gid: &str) -> String {
    gid.chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
}

fn temp_dir_file_component(filename: &str, gid: &str) -> String {
    let safe = crate::engine::util::safe_filename(filename, "download");
    let fixed = ".m3u8_".len() + 1 + gid_component(gid).len() + 1 + 16;
    risuko_util::truncate_filename(&safe, MAX_DIR_NAME_BYTES.saturating_sub(fixed))
}

fn temp_dir_name_for(
    gid: &str,
    filename: &str,
    playlist_url: &str,
    segments: &[parser::Segment],
    media_sequence: u64,
) -> String {
    format!(
        ".m3u8_{}_{}_{:016x}",
        temp_dir_file_component(filename, gid),
        gid_component(gid),
        playlist_hash(playlist_url, segments, media_sequence)
    )
}

fn legacy_temp_dir_name_for(
    filename: &str,
    playlist_url: &str,
    segments: &[parser::Segment],
    media_sequence: u64,
) -> String {
    format!(
        ".m3u8_{}_{:016x}",
        crate::engine::util::safe_filename(filename, "download"),
        playlist_hash(playlist_url, segments, media_sequence)
    )
}

fn is_real_dir(path: &Path) -> bool {
    std::fs::symlink_metadata(path)
        .is_ok_and(|meta| !meta.file_type().is_symlink() && meta.is_dir())
}

fn path_is_absent(path: &Path) -> bool {
    matches!(
        std::fs::symlink_metadata(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound
    )
}

async fn adopt_temp_dir(dir: &Path, old_name: &str, new_name: &str) -> bool {
    let old = dir.join(old_name);
    let new = dir.join(new_name);
    if !is_real_dir(&old) || !path_is_absent(&new) {
        return false;
    }
    match tokio::fs::rename(&old, &new).await {
        Ok(()) => {
            tracing::info!("[m3u8] Adopted temp dir {old_name} as {new_name}");
            true
        }
        Err(e) => {
            tracing::warn!("[m3u8] Failed to adopt temp dir {old_name}: {e}");
            false
        }
    }
}

async fn adopt_legacy_temp_dir(dir: &Path, legacy_name: &str, new_name: &str) {
    let _ = adopt_temp_dir(dir, legacy_name, new_name).await;
}

const MIGRATED_FROM_MARKER: &str = ".risuko-migrated-from";

fn migration_marker_value(old_gid: &str, new_gid: &str) -> String {
    format!("{old_gid}->{new_gid}")
}

fn read_regular_marker(marker: &Path) -> Option<String> {
    use std::io::Read;
    let meta = std::fs::symlink_metadata(marker).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let mut file = opts.open(marker).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut content = String::new();
    file.read_to_string(&mut content).ok()?;
    Some(content)
}

fn has_migration_marker(dir: &Path, expected: &str) -> bool {
    let marker = dir.join(MIGRATED_FROM_MARKER);
    read_regular_marker(&marker).as_deref() == Some(expected)
}

fn create_new_marker(marker: &Path, expected: &str) -> std::io::Result<()> {
    use std::io::Write;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(marker)?;
    if let Err(e) = file.write_all(expected.as_bytes()) {
        drop(file);
        let _ = std::fs::remove_file(marker);
        return Err(e);
    }
    Ok(())
}

fn write_migration_marker(dir: &Path, expected: &str) -> std::io::Result<bool> {
    if !is_real_dir(dir) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "migration directory is not a real directory",
        ));
    }
    let marker = dir.join(MIGRATED_FROM_MARKER);
    match create_new_marker(&marker, expected) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {
            let meta = std::fs::symlink_metadata(&marker)?;
            if meta.file_type().is_symlink() || !meta.is_file() {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::InvalidInput,
                    "migration marker path is not a regular file",
                ));
            }
            if read_regular_marker(&marker).as_deref() == Some(expected) {
                return Ok(false);
            }
            std::fs::remove_file(&marker)?;
            create_new_marker(&marker, expected)?;
            Ok(true)
        }
        Err(e) => Err(e),
    }
}

fn remove_migration_marker_if_regular(dir: &Path) {
    let marker = dir.join(MIGRATED_FROM_MARKER);
    if let Ok(meta) = std::fs::symlink_metadata(&marker) {
        if !meta.file_type().is_symlink() && meta.is_file() {
            let _ = std::fs::remove_file(&marker);
        }
    }
}

fn is_valid_migration_dir_name(name: &str) -> bool {
    let mut comps = Path::new(name).components();
    let Some(std::path::Component::Normal(seg)) = comps.next() else {
        return false;
    };
    if comps.next().is_some() || seg.to_str() != Some(name) {
        return false;
    }
    name.starts_with(".m3u8_")
        && name
            .rsplit_once('_')
            .is_some_and(|(_, hash)| is_hash16(hash))
}

pub(crate) fn has_migration_marker_for(
    dir: &str,
    name: &str,
    old_gid: &str,
    new_gid: &str,
) -> bool {
    if !is_valid_migration_dir_name(name) {
        return false;
    }
    let target = Path::new(dir).join(name);
    is_real_dir(&target) && has_migration_marker(&target, &migration_marker_value(old_gid, new_gid))
}

pub(crate) fn clear_migration_markers(dir: &str, dirs: &[String]) {
    let root = Path::new(dir);
    for name in dirs {
        if !is_valid_migration_dir_name(name) {
            continue;
        }
        let target = root.join(name);
        if is_real_dir(&target) {
            remove_migration_marker_if_regular(&target);
        }
    }
}

fn flip_first_ascii_alpha(name: &str) -> Option<String> {
    let mut out = String::with_capacity(name.len());
    let mut flipped = false;
    for ch in name.chars() {
        if !flipped && ch.is_ascii_alphabetic() {
            out.push(if ch.is_ascii_lowercase() {
                ch.to_ascii_uppercase()
            } else {
                ch.to_ascii_lowercase()
            });
            flipped = true;
        } else {
            out.push(ch);
        }
    }
    flipped.then_some(out)
}

fn same_fs_entry(a: &Path, b: &Path) -> Option<bool> {
    let a_meta = std::fs::symlink_metadata(a).ok()?;
    let b_meta = match std::fs::symlink_metadata(b) {
        Ok(m) => m,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Some(false),
        Err(_) => return None,
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        Some(a_meta.dev() == b_meta.dev() && a_meta.ino() == b_meta.ino())
    }
    #[cfg(not(unix))]
    {
        let _ = (a_meta, b_meta);
        match (std::fs::canonicalize(a), std::fs::canonicalize(b)) {
            (Ok(ca), Ok(cb)) => Some(ca == cb),
            _ => None,
        }
    }
}

pub(crate) fn dir_case_insensitivity(dir: &Path) -> Option<bool> {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;
        if let Ok(c_dir) = CString::new(dir.as_os_str().as_bytes()) {
            // SAFETY: c_dir is a valid NUL-terminated path for the duration of pathconf
            let res = unsafe { libc::pathconf(c_dir.as_ptr(), libc::_PC_CASE_SENSITIVE) };
            if res == 0 {
                return Some(true);
            }
            if res > 0 {
                return Some(false);
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    {
        use std::os::unix::io::AsRawFd;
        const FS_CASEFOLD_FL: libc::c_int = 0x4000_0000;
        if let Ok(file) = std::fs::File::open(dir) {
            let mut flags: libc::c_int = 0;
            // SAFETY: file descriptor is open and flags points to writable c_int storage
            let ioctl_rc =
                unsafe { libc::ioctl(file.as_raw_fd(), libc::FS_IOC_GETFLAGS, &mut flags) };
            if ioctl_rc == 0 && (flags & FS_CASEFOLD_FL) != 0 {
                return Some(true);
            }
            // SAFETY: libc::statfs is a plain C struct valid when zero-initialized
            let mut st: libc::statfs = unsafe { std::mem::zeroed() };
            // SAFETY: file descriptor is open and st points to writable statfs storage
            if unsafe { libc::fstatfs(file.as_raw_fd(), &mut st) } == 0 {
                #[allow(clippy::unnecessary_cast)]
                let fs_type = (st.f_type as u64) & 0xFFFF_FFFF;
                match fs_type {
                    0x0000_4D44 | 0x2011_BAB0 | 0xFF53_4D42 | 0xFE53_4D42 | 0x0000_517B
                    | 0x5346_544E | 0x7366_746E => return Some(true),
                    0x0000_EF53 | 0xF2F5_2010 | 0x0102_1994 if ioctl_rc == 0 => {
                        return Some(false);
                    }
                    0x5846_5342 | 0x9123_683E => return Some(false),
                    _ => {}
                }
            }
        }
    }

    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use std::os::windows::io::AsRawHandle;
        use windows_sys::Win32::Storage::FileSystem::{
            FileCaseSensitiveInfo, GetFileInformationByHandleEx, FILE_CASE_SENSITIVE_INFO,
            FILE_FLAG_BACKUP_SEMANTICS,
        };
        const FILE_READ_ATTRIBUTES: u32 = 0x0080;
        const FILE_CS_FLAG_CASE_SENSITIVE_DIR: u32 = 1;
        if let Ok(file) = std::fs::OpenOptions::new()
            .access_mode(FILE_READ_ATTRIBUTES)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(dir)
        {
            let mut info = FILE_CASE_SENSITIVE_INFO { Flags: 0 };
            // SAFETY: file handle is open and info points to writable FILE_CASE_SENSITIVE_INFO storage
            let ok = unsafe {
                GetFileInformationByHandleEx(
                    file.as_raw_handle(),
                    FileCaseSensitiveInfo,
                    std::ptr::from_mut(&mut info).cast(),
                    std::mem::size_of::<FILE_CASE_SENSITIVE_INFO>() as u32,
                )
            };
            if ok != 0 {
                return Some((info.Flags & FILE_CS_FLAG_CASE_SENSITIVE_DIR) == 0);
            }
        }
    }

    if let Ok(entries) = std::fs::read_dir(dir) {
        for entry in entries.flatten().take(64) {
            let name = entry.file_name();
            let Some(name) = name.to_str() else { continue };
            let Some(flipped) = flip_first_ascii_alpha(name) else {
                continue;
            };
            if let Some(same) = same_fs_entry(&entry.path(), &dir.join(flipped)) {
                return Some(same);
            }
        }
    }

    None
}

fn strip_prefix_case<'a>(name: &'a str, prefix: &str, case_insensitive: bool) -> Option<&'a str> {
    if !case_insensitive {
        return name.strip_prefix(prefix);
    }
    let mut name_chars = name.char_indices();
    for p_ch in prefix.chars() {
        let (_, n_ch) = name_chars.next()?;
        if !n_ch.to_lowercase().eq(p_ch.to_lowercase()) {
            return None;
        }
    }
    let rest_start = name_chars.next().map_or(name.len(), |(idx, _)| idx);
    Some(&name[rest_start..])
}

fn canonical_lease_key(dir_path: &Path, dir_name: &str) -> StagingLeaseKey {
    StagingLeaseKey::new(dir_path, dir_name)
}

fn dir_is_empty(path: &Path) -> bool {
    std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none())
}

async fn resolve_m3u8_temp_dir(
    dir_path: &Path,
    gid: &str,
    filename: &str,
    media_playlist_url: &str,
    segments: &[parser::Segment],
    media_sequence: u64,
    resume: Option<&M3u8StagingResume>,
) -> Result<(PathBuf, ResolvedM3u8TempDir, Option<M3u8StagingLeaseGuard>), String> {
    let new_name = temp_dir_name_for(gid, filename, media_playlist_url, segments, media_sequence);
    let legacy_name =
        legacy_temp_dir_name_for(filename, media_playlist_url, segments, media_sequence);
    let source_gid = resume.and_then(|r| r.source_gid.as_deref());
    let source_name = source_gid
        .map(|old| temp_dir_name_for(old, filename, media_playlist_url, segments, media_sequence))
        .filter(|src| src != &new_name);
    let case_insensitive = dir_case_insensitivity(dir_path) != Some(false);
    let new_name_lower = case_insensitive.then(|| new_name.to_lowercase());
    let new_path = dir_path.join(&new_name);
    let new_owned_by_marker = source_gid.is_some_and(|old| {
        is_real_dir(&new_path) && has_migration_marker(&new_path, &migration_marker_value(old, gid))
    });
    let new_is_blocked = !new_owned_by_marker
        && resume.is_some_and(|r| {
            r.blocked_dirs.iter().any(|blocked| {
                blocked == &new_name
                    || new_name_lower
                        .as_deref()
                        .is_some_and(|lower| blocked.to_lowercase() == lower)
            })
        });
    let can_adopt = resume.is_none_or(|r| r.can_adopt_source);
    let leases = resume.and_then(|r| r.leases.as_ref());

    let new_key = canonical_lease_key(dir_path, &new_name);

    if new_is_blocked && !path_is_absent(&new_path) {
        if !can_adopt {
            return Err(format!(
                "M3U8 staging directory conflict for {gid}: target {new_name} is occupied and source staging directory is owned by another task"
            ));
        }
        let Some(src_name) = source_name else {
            return Err(format!(
                "M3U8 staging directory conflict for {gid}: target {new_name} is occupied"
            ));
        };
        let src_path = dir_path.join(&src_name);
        if !path_is_absent(&src_path) && !is_real_dir(&src_path) {
            return Err(format!(
                "M3U8 staging directory conflict for {gid}: target {new_name} is occupied and source directory {src_name} is not a real directory"
            ));
        }
        let src_key = canonical_lease_key(dir_path, &src_name);
        let guard = match leases {
            Some(leases) => Some(leases.try_acquire_single(src_key).ok_or_else(|| {
                format!(
                    "M3U8 staging directory conflict for {gid}: target {new_name} is occupied and source directory {src_name} is in use"
                )
            })?),
            None => None,
        };
        return Ok((
            src_path,
            ResolvedM3u8TempDir {
                dir_name: src_name,
                adopted_from_source: false,
                used_own_gid: false,
            },
            guard,
        ));
    }

    if let Some(src_name) = source_name.as_deref() {
        let src_path = dir_path.join(src_name);
        if can_adopt
            && is_real_dir(&src_path)
            && (path_is_absent(&new_path) || (is_real_dir(&new_path) && dir_is_empty(&new_path)))
        {
            let src_key = canonical_lease_key(dir_path, src_name);
            let pair_guard = match leases {
                Some(leases) => leases.try_acquire_pair(new_key.clone(), src_key.clone()),
                None => None,
            };
            if leases.is_none() || pair_guard.is_some() {
                let mut guard = pair_guard;
                let can_try_adopt = if is_real_dir(&new_path) {
                    std::fs::remove_dir(&new_path).is_ok()
                } else {
                    path_is_absent(&new_path)
                };
                if can_try_adopt && is_real_dir(&src_path) {
                    let marker_state = source_gid.map(|old| {
                        let expected = migration_marker_value(old, gid);
                        write_migration_marker(&src_path, &expected)
                    });
                    let marker_ok = match &marker_state {
                        Some(Ok(_)) | None => true,
                        Some(Err(e)) => {
                            tracing::warn!(
                                "[m3u8] Failed to write migration marker before adopting {}: {e}",
                                src_path.display()
                            );
                            false
                        }
                    };
                    if marker_ok && adopt_temp_dir(dir_path, src_name, &new_name).await {
                        if let Some(g) = guard.as_mut() {
                            g.release_key(&src_key);
                        }
                        return Ok((
                            new_path,
                            ResolvedM3u8TempDir {
                                dir_name: new_name,
                                adopted_from_source: true,
                                used_own_gid: true,
                            },
                            guard,
                        ));
                    }
                    if matches!(marker_state, Some(Ok(true))) {
                        remove_migration_marker_if_regular(&src_path);
                    }
                    if is_real_dir(&src_path) && path_is_absent(&new_path) {
                        if let Some(g) = guard.as_mut() {
                            g.release_key(&new_key);
                        }
                        return Ok((
                            src_path,
                            ResolvedM3u8TempDir {
                                dir_name: src_name.to_string(),
                                adopted_from_source: false,
                                used_own_gid: false,
                            },
                            guard,
                        ));
                    }
                }
                if let Some(g) = guard.as_mut() {
                    g.release_key(&src_key);
                }
                if path_is_absent(&new_path) {
                    adopt_legacy_temp_dir(dir_path, &legacy_name, &new_name).await;
                }
                return Ok((
                    new_path,
                    ResolvedM3u8TempDir {
                        dir_name: new_name,
                        adopted_from_source: false,
                        used_own_gid: true,
                    },
                    guard,
                ));
            }
        }
    }

    let guard = match leases {
        Some(leases) => Some(leases.try_acquire_single(new_key).ok_or_else(|| {
            format!("M3U8 staging directory {new_name} is already in use by another worker")
        })?),
        None => None,
    };
    if path_is_absent(&new_path) {
        adopt_legacy_temp_dir(dir_path, &legacy_name, &new_name).await;
    }

    Ok((
        new_path,
        ResolvedM3u8TempDir {
            dir_name: new_name,
            adopted_from_source: false,
            used_own_gid: true,
        },
        guard,
    ))
}

fn is_hash16(s: &str) -> bool {
    s.len() == 16 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

fn resolved_filename(uri: &str, out: &str) -> String {
    if out.is_empty() {
        infer_filename_from_uri(uri)
    } else {
        out.to_string()
    }
}

fn temp_dir_prefix_for_filename(gid: &str, filename: &str) -> String {
    format!(
        ".m3u8_{}_{}_",
        temp_dir_file_component(filename, gid),
        gid_component(gid)
    )
}

pub(crate) fn temp_dir_prefix(gid: &str, uri: &str, out: &str) -> String {
    let filename = resolved_filename(uri, out);
    temp_dir_prefix_for_filename(gid, &filename)
}

pub(crate) fn legacy_temp_dir_prefix(uri: &str, out: &str) -> String {
    let filename = resolved_filename(uri, out);
    format!(
        ".m3u8_{}_",
        crate::engine::util::safe_filename(&filename, "download")
    )
}

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct TempDirMigrationOutcome {
    pub migrated: usize,
    pub failed: usize,
    pub read_failed: bool,
    pub migrated_dirs: Vec<String>,
    pub blocked_dirs: Vec<String>,
}

impl TempDirMigrationOutcome {
    pub fn is_complete(&self) -> bool {
        !self.read_failed && self.failed == 0
    }
}

pub fn migrate_temp_dirs(
    old_gid: &str,
    new_gid: &str,
    dir: &str,
    uri: &str,
    out: &str,
) -> TempDirMigrationOutcome {
    let mut outcome = TempDirMigrationOutcome::default();
    let filename = resolved_filename(uri, out);
    let old_prefix = temp_dir_prefix_for_filename(old_gid, &filename);
    let new_prefix = temp_dir_prefix_for_filename(new_gid, &filename);
    let case_insensitive = dir_case_insensitivity(Path::new(dir)) == Some(true);
    if old_prefix == new_prefix
        || (case_insensitive && old_prefix.to_lowercase() == new_prefix.to_lowercase())
    {
        return outcome;
    }
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return outcome,
        Err(e) => {
            tracing::warn!("[m3u8] Failed to read temp dir container {dir}: {e}");
            outcome.read_failed = true;
            return outcome;
        }
    };
    let expected_marker = migration_marker_value(old_gid, new_gid);
    let mut old_entries: Vec<(PathBuf, String)> = Vec::new();
    for entry in entries {
        let entry = match entry {
            Ok(entry) => entry,
            Err(e) => {
                tracing::warn!("[m3u8] Failed to read directory entry in {dir}: {e}");
                outcome.read_failed = true;
                continue;
            }
        };
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        if let Some(hash) = strip_prefix_case(name, &old_prefix, case_insensitive) {
            if !is_hash16(hash) {
                continue;
            }
            match entry.file_type() {
                Ok(t) if t.is_dir() => old_entries.push((entry.path(), hash.to_string())),
                Ok(_) => {}
                Err(e) => {
                    tracing::warn!(
                        "[m3u8] Failed to inspect temp dir {}: {e}",
                        entry.path().display()
                    );
                    outcome.failed += 1;
                }
            }
            continue;
        }
        if let Some(hash) = strip_prefix_case(name, &new_prefix, case_insensitive) {
            if !is_hash16(hash) {
                continue;
            }
            if entry.file_type().is_ok_and(|t| t.is_dir())
                && has_migration_marker(&entry.path(), &expected_marker)
            {
                outcome.migrated_dirs.push(name.to_string());
            }
        }
    }
    for (old_path, hash) in old_entries {
        let target_name = format!("{new_prefix}{hash}");
        let target = Path::new(dir).join(&target_name);
        match std::fs::symlink_metadata(&target) {
            Ok(_) => {
                tracing::warn!(
                    "[m3u8] Cannot migrate temp dir {} -> {}: target already exists",
                    old_path.display(),
                    target.display()
                );
                outcome.failed += 1;
                outcome.blocked_dirs.push(target_name);
                continue;
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => {
                tracing::warn!(
                    "[m3u8] Failed to check migration target {}: {e}",
                    target.display()
                );
                outcome.failed += 1;
                continue;
            }
        }
        let marker_created = match write_migration_marker(&old_path, &expected_marker) {
            Ok(created) => created,
            Err(e) => {
                tracing::warn!(
                    "[m3u8] Failed to write migration marker in {}: {e}",
                    old_path.display()
                );
                outcome.failed += 1;
                continue;
            }
        };
        match std::fs::rename(&old_path, &target) {
            Ok(()) => {
                outcome.migrated += 1;
                outcome.migrated_dirs.push(target_name);
            }
            Err(e) => {
                if marker_created {
                    remove_migration_marker_if_regular(&old_path);
                }
                tracing::warn!(
                    "[m3u8] Failed to migrate temp dir {} -> {}: {e}",
                    old_path.display(),
                    target.display()
                );
                outcome.failed += 1;
            }
        }
    }
    outcome.migrated_dirs.sort();
    outcome.migrated_dirs.dedup();
    outcome.blocked_dirs.sort();
    outcome.blocked_dirs.dedup();
    outcome
}

pub(crate) fn remove_temp_dirs_for(
    dir: &str,
    uri: &str,
    out: &str,
    gid_prefixes: &[String],
    exact_owner: Option<(&str, &[String])>,
    include_legacy: bool,
) {
    let filename = resolved_filename(uri, out);
    let case_insensitive = dir_case_insensitivity(Path::new(dir)) == Some(true);
    let legacy_prefix = include_legacy.then(|| {
        format!(
            ".m3u8_{}_",
            crate::engine::util::safe_filename(&filename, "download")
        )
    });
    let prefixes: Vec<String> = gid_prefixes
        .iter()
        .map(|gid| temp_dir_prefix_for_filename(gid, &filename))
        .collect();
    let exact = exact_owner.map(|(gid, dirs)| {
        (
            temp_dir_prefix_for_filename(gid, &filename),
            dirs.iter()
                .map(|d| {
                    if case_insensitive {
                        d.to_lowercase()
                    } else {
                        d.clone()
                    }
                })
                .collect::<std::collections::HashSet<String>>(),
        )
    });
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let by_prefix = prefixes
            .iter()
            .any(|prefix| strip_prefix_case(name, prefix, case_insensitive).is_some_and(is_hash16));
        let by_exact = exact.as_ref().is_some_and(|(prefix, dirs)| {
            let key_matches = if case_insensitive {
                dirs.contains(&name.to_lowercase())
            } else {
                dirs.contains(name)
            };
            key_matches && strip_prefix_case(name, prefix, case_insensitive).is_some_and(is_hash16)
        });
        let by_legacy = legacy_prefix.as_deref().is_some_and(|prefix| {
            strip_prefix_case(name, prefix, case_insensitive).is_some_and(is_hash16)
        });
        if !(by_prefix || by_exact || by_legacy) {
            continue;
        }
        if entry.file_type().map(|t| t.is_dir()).unwrap_or(false) {
            if let Err(e) = std::fs::remove_dir_all(entry.path()) {
                tracing::warn!("[m3u8] Failed to remove {}: {e}", entry.path().display());
            }
        }
    }
}

#[cfg(test)]
pub fn remove_temp_dirs(gid: &str, dir: &str, uri: &str, out: &str) {
    remove_temp_dirs_for(dir, uri, out, &[gid.to_string()], None, true);
}

fn final_path_candidate(dir: &Path, filename: &str, n: u32) -> PathBuf {
    let sanitized = crate::engine::util::safe_filename(filename, "download");
    if n == 0 {
        return dir.join(sanitized);
    }

    let (stem, ext) = match sanitized.rfind('.') {
        Some(dot) if dot > 0 => (&sanitized[..dot], &sanitized[dot..]),
        _ => (sanitized.as_str(), ""),
    };

    let numbered = if ext.is_empty() {
        format!("{stem}.{n}")
    } else {
        format!("{stem}.{n}{ext}")
    };
    dir.join(numbered)
}

async fn concatenate_segments_unique(
    segment_paths: &[PathBuf],
    output_dir: &Path,
    filename: &str,
    cancel_token: &CancellationToken,
) -> Result<PathBuf, String> {
    let output_path = reserve_unique_output_path(output_dir, filename).await?;
    if let Err(e) = concatenate_segments(segment_paths, &output_path, cancel_token).await {
        let _ = tokio::fs::remove_file(&output_path).await;
        return Err(e);
    }
    Ok(output_path)
}

async fn concatenate_segments(
    segment_paths: &[PathBuf],
    output_path: &Path,
    cancel_token: &CancellationToken,
) -> Result<(), String> {
    let segment_paths = segment_paths.to_vec();
    let output_path = output_path.to_path_buf();
    let cancel_token = cancel_token.clone();
    tokio::task::spawn_blocking(move || {
        #[cfg(not(target_os = "linux"))]
        use std::io::{Read, Write};
        let mut output = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&output_path)
            .map_err(|e| format!("Failed to create output file: {e}"))?;
        #[cfg(not(target_os = "linux"))]
        let mut buf = vec![0u8; 2 * 1024 * 1024];
        for path in &segment_paths {
            check_cancelled(&cancel_token)?;
            let mut seg_file = std::fs::File::open(path)
                .map_err(|e| format!("Failed to open segment {}: {e}", path.display()))?;
            #[cfg(target_os = "linux")]
            {
                std::io::copy(&mut seg_file, &mut output)
                    .map_err(|e| format!("Failed to write to output: {e}"))?;
            }
            #[cfg(not(target_os = "linux"))]
            {
                loop {
                    let n = seg_file
                        .read(&mut buf)
                        .map_err(|e| format!("Failed to read segment {}: {e}", path.display()))?;
                    if n == 0 {
                        break;
                    }
                    output
                        .write_all(&buf[..n])
                        .map_err(|e| format!("Failed to write to output: {e}"))?;
                }
            }
        }
        risuko_util::sync_all(&output).map_err(|e| format!("Failed to flush output: {e}"))
    })
    .await
    .map_err(|e| format!("Segment merge task failed: {e}"))?
}

async fn run_cancellable_command(
    command: &mut tokio::process::Command,
    cancel_token: &CancellationToken,
) -> Result<(std::process::ExitStatus, Vec<u8>), String> {
    use tokio::io::AsyncReadExt;

    command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .map_err(|e| format!("ffmpeg execution failed: {e}"))?;
    let stderr_handle = child.stderr.take().map(|mut stderr| {
        tokio::spawn(async move {
            let mut buf = Vec::new();
            let _ = stderr.read_to_end(&mut buf).await;
            buf
        })
    });
    let status = tokio::select! {
        status = child.wait() => status.map_err(|e| format!("ffmpeg execution failed: {e}")),
        _ = cancel_token.cancelled() => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            if let Some(handle) = stderr_handle {
                let _ = handle.await;
            }
            return Err("cancelled".to_string());
        }
    };
    let stderr = match stderr_handle {
        Some(handle) => handle.await.unwrap_or_default(),
        None => Vec::new(),
    };
    Ok((status?, stderr))
}

async fn remux_to_mp4(ts_path: &Path, cancel_token: &CancellationToken) -> Result<PathBuf, String> {
    let ffmpeg = crate::engine::media::find_ffmpeg()
        .await
        .ok_or_else(|| "ffmpeg is not available in PATH".to_string())?;
    let parent = ts_path
        .parent()
        .ok_or_else(|| "M3U8 output path has no parent directory".to_string())?;
    let mp4_name = ts_path
        .file_name()
        .and_then(|name| name.to_str())
        .map(|name| {
            let mut name = name.to_string();
            if let Some(dot) = name.rfind('.') {
                name.replace_range(dot.., ".mp4");
                name
            } else {
                format!("{name}.mp4")
            }
        })
        .ok_or_else(|| "M3U8 output filename is not valid UTF-8".to_string())?;
    let mp4_path = reserve_unique_output_path(parent, &mp4_name).await?;

    let mut command = crate::engine::media::hidden_command(ffmpeg);
    command
        .arg("-i")
        .arg(ts_path)
        .arg("-c")
        .arg("copy")
        .arg("-movflags")
        .arg("+faststart")
        .arg("-y")
        .arg(&mp4_path);
    let (status, stderr) = match run_cancellable_command(&mut command, cancel_token).await {
        Ok(result) => result,
        Err(e) => {
            let _ = tokio::fs::remove_file(&mp4_path).await;
            return Err(e);
        }
    };

    if !status.success() {
        let _ = tokio::fs::remove_file(&mp4_path).await;
        let stderr = String::from_utf8_lossy(&stderr);
        return Err(format!("ffmpeg remux failed: {stderr}"));
    }

    Ok(mp4_path)
}

async fn reserve_unique_output_path(dir: &Path, filename: &str) -> Result<PathBuf, String> {
    for n in 0u32.. {
        let path = final_path_candidate(dir, filename, n);
        match tokio::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
            .await
        {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("Failed to reserve output file: {e}")),
        }
    }

    Err("Failed to reserve output filename".to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    const PRIMARY: &str = "https://site.example/a.m3u8";

    #[test]
    fn headers_come_from_task_options() {
        let mut options = Map::new();
        options.insert(
            "header".into(),
            serde_json::json!(["Authorization: Bearer t", "X-Test: 1"]),
        );
        options.insert("referer".into(), "https://site.example/".into());
        options.insert("cookie".into(), "a=b".into());
        let headers = RequestHeaders::new(&options, PRIMARY).for_url(PRIMARY);
        assert_eq!(headers["authorization"], "Bearer t");
        assert_eq!(headers["referer"], "https://site.example/");
        assert_eq!(headers["cookie"], "a=b");
        let defaults = client_headers(&options);
        assert!(!defaults.contains_key(risuko_http::header::AUTHORIZATION));
        assert!(!defaults.contains_key(risuko_http::header::COOKIE));
        assert_eq!(defaults["referer"], "https://site.example/");
        assert!(build_client(&options, true).is_ok());
    }

    fn cookie_options(scope: Option<&str>) -> Map<String, Value> {
        let mut options = Map::new();
        options.insert("cookie".into(), "sid=abc".into());
        if let Some(scope) = scope {
            options.insert(http::COOKIE_HOST_OPTION.into(), scope.into());
        }
        options
    }

    fn cookie_for(options: &Map<String, Value>, url: &str) -> Option<String> {
        RequestHeaders::new(options, PRIMARY)
            .for_url(url)
            .get(risuko_http::header::COOKIE)
            .map(|value| value.to_str().unwrap().to_string())
    }

    #[test]
    fn unscoped_cookie_goes_to_every_host() {
        let options = cookie_options(None);
        for url in [PRIMARY, "https://cdn.other.example/1.ts"] {
            assert_eq!(
                cookie_for(&options, url).as_deref(),
                Some("sid=abc"),
                "{url}"
            );
        }
    }

    #[test]
    fn scoped_cookie_goes_only_to_its_host() {
        let options = cookie_options(Some("site.example"));
        assert_eq!(cookie_for(&options, PRIMARY).as_deref(), Some("sid=abc"));
        assert_eq!(
            cookie_for(&options, "https://cdn.other.example/a.m3u8"),
            None
        );
    }

    #[test]
    fn scoped_cookie_reaches_subdomains_of_its_host() {
        let options = cookie_options(Some("site.example"));
        assert_eq!(
            cookie_for(&options, "https://video.site.example/a.m3u8").as_deref(),
            Some("sid=abc")
        );
        assert_eq!(cookie_for(&options, "https://notsite.example/a.m3u8"), None);
    }

    #[test]
    fn credentials_follow_the_request_host() {
        let same_host = "https://site.example/seg1.ts";
        let other_host = "https://cdn.other.example/seg1.ts";
        let plain_same_host = "http://site.example/seg1.ts";

        let mut options = Map::new();
        options.insert(
            "header".into(),
            serde_json::json!(["Authorization: Bearer t"]),
        );
        options.insert("no-netrc".into(), Value::Bool(true));
        let headers = RequestHeaders::new(&options, PRIMARY);
        let authorization = |url: &str| {
            headers
                .for_url(url)
                .get(risuko_http::header::AUTHORIZATION)
                .map(|value| value.to_str().unwrap().to_string())
        };
        assert_eq!(authorization(PRIMARY).as_deref(), Some("Bearer t"));
        assert_eq!(authorization(same_host).as_deref(), Some("Bearer t"));
        assert_eq!(authorization(other_host), None);

        let mut options = cookie_options(Some("site.example"));
        assert_eq!(cookie_for(&options, same_host).as_deref(), Some("sid=abc"));
        assert_eq!(cookie_for(&options, "https://cdn.other.example/key"), None);
        options.insert(http::COOKIE_HTTP_OPTION.into(), "plain=1".into());
        assert_eq!(cookie_for(&options, same_host).as_deref(), Some("sid=abc"));
        assert_eq!(
            cookie_for(&options, plain_same_host).as_deref(),
            Some("plain=1")
        );
        options.insert(http::COOKIE_HTTP_OPTION.into(), "".into());
        assert_eq!(cookie_for(&options, plain_same_host), None);

        let options = cookie_options(None);
        for url in [same_host, other_host, plain_same_host] {
            assert_eq!(
                cookie_for(&options, url).as_deref(),
                Some("sid=abc"),
                "{url}"
            );
        }
    }

    #[test]
    fn netrc_credentials_apply_and_stay_on_the_task_host() {
        let dir = tempfile::tempdir().unwrap();
        let netrc = dir.path().join("netrc");
        std::fs::write(&netrc, "machine site.example login u password p\n").unwrap();
        let mut options = Map::new();
        options.insert("netrc-path".into(), netrc.to_string_lossy().into());
        let headers = RequestHeaders::new(&options, PRIMARY);
        let has_auth = |url: &str| {
            headers
                .for_url(url)
                .contains_key(risuko_http::header::AUTHORIZATION)
        };
        assert!(has_auth(PRIMARY));
        assert!(has_auth("https://site.example/1.ts"));
        assert!(!has_auth("https://cdn.example/1.ts"));
    }

    #[tokio::test]
    async fn split_downloads_use_one_connection_per_segment() {
        use tokio::io::AsyncReadExt;
        async fn client_hello(options: &Map<String, Value>) -> Vec<u8> {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let url = format!(
                "https://127.0.0.1:{}/",
                listener.local_addr().unwrap().port()
            );
            let client = build_client(options, segment_concurrency(options) > 1).unwrap();
            let request = tokio::spawn(async move { client.get(&url).send().await.map(drop) });
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut hello = vec![0u8; 5];
            stream.read_exact(&mut hello).await.unwrap();
            let body = u16::from_be_bytes([hello[3], hello[4]]);
            hello.resize(5 + usize::from(body), 0);
            stream.read_exact(&mut hello[5..]).await.unwrap();
            request.abort();
            hello
        }
        let offers_h2 = |hello: &[u8]| hello.windows(3).any(|w| w == b"\x02h2");
        let mut options = Map::new();
        options.insert("split".into(), 16.into());
        assert!(!offers_h2(&client_hello(&options).await));
        options.insert("split".into(), 1.into());
        assert!(offers_h2(&client_hello(&options).await));
    }

    #[test]
    fn segment_concurrency_respects_the_per_server_limit() {
        let mut options = Map::new();
        assert_eq!(segment_concurrency(&options), 5);
        options.insert("split".into(), "16".into());
        assert_eq!(segment_concurrency(&options), 16);
        options.insert("max-connection-per-server".into(), "3".into());
        assert_eq!(segment_concurrency(&options), 3);
        options.insert("max-connection-per-server".into(), 32.into());
        assert_eq!(segment_concurrency(&options), 16);
        options.insert("max-connection-per-server".into(), 0.into());
        assert_eq!(segment_concurrency(&options), 1);
    }

    #[test]
    fn a_chosen_variant_with_a_new_token_is_still_chosen() {
        let variant = |url: &str, bandwidth| Variant {
            bandwidth,
            url: url.to_string(),
            separate_audio: false,
        };
        let variants = [
            variant("https://e.com/low.m3u8?t=2", 1),
            variant("https://e.com/high.m3u8?t=2", 2),
        ];
        let mut options = Map::new();
        options.insert(
            "m3u8-variant-url".into(),
            "https://e.com/low.m3u8?t=1".into(),
        );
        assert_eq!(select_variant(&variants, &options).bandwidth, 1);

        let same_path = [
            variant("https://e.com/v.m3u8?q=low", 1),
            variant("https://e.com/v.m3u8?q=high", 2),
        ];
        options.insert(
            "m3u8-variant-url".into(),
            "https://e.com/v.m3u8?q=gone".into(),
        );
        assert_eq!(select_variant(&same_path, &options).bandwidth, 2);
    }

    #[test]
    fn only_tokens_are_left_out_of_the_playlist_identity() {
        let task = "https://e.com/p.m3u8?video=1";
        let identity = |task: &str, media: &str, segments: &[parser::Segment]| {
            token_free_identity(task, media, 0, segments)
                .map(|(playlist, bare)| temp_dir_name_for("g", "v.ts", &playlist, &bare, 0))
        };
        let first = [
            seg("https://a.example/0.ts?t=1"),
            seg("https://a.example/1.ts?t=1"),
        ];
        let again = [
            seg("https://b.example/0.ts?t=2"),
            seg("https://b.example/1.ts?t=2"),
        ];
        assert_eq!(identity(task, task, &first), identity(task, task, &again));
        assert!(identity(task, task, &first).is_some());
        assert_ne!(
            identity(task, task, &first),
            identity("https://e.com/p.m3u8?video=2", task, &first)
        );
        let numbered = [seg("https://e.com/get?n=0"), seg("https://e.com/get?n=1")];
        assert_eq!(identity(task, task, &numbered), None);
        assert_eq!(identity(task, task, &[seg("https://e.com/0.ts")]), None);
        assert!(identity(
            task,
            "https://e.com/m.m3u8?t=1",
            &[seg("https://e.com/0.ts")]
        )
        .is_some());
    }

    #[tokio::test]
    async fn a_partial_download_named_after_full_urls_is_still_found() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://e.com/p.m3u8";
        let segments = [seg("https://e.com/0.ts?sig=stable")];
        let moved_task = M3u8StagingResume {
            source_gid: Some("old".to_string()),
            blocked_dirs: Vec::new(),
            can_adopt_source: true,
            leases: None,
            resolved_dir: None,
            has_data: false,
        };
        for (old_name, resume) in [
            (temp_dir_name_for("g1", "v.ts", url, &segments, 0), None),
            (legacy_temp_dir_name_for("v.ts", url, &segments, 0), None),
            (
                temp_dir_name_for("old", "v.ts", url, &segments, 0),
                Some(&moved_task),
            ),
        ] {
            std::fs::create_dir_all(root.path().join(&old_name)).unwrap();
            std::fs::write(root.path().join(&old_name).join("kept"), b"x").unwrap();
            let (path, _, _) = resolve_playlist_temp_dir(
                root.path(),
                "g1",
                "v.ts",
                url,
                url,
                0,
                &segments,
                0,
                resume,
            )
            .await
            .unwrap();
            assert!(path.join("kept").exists(), "{old_name}");
            std::fs::remove_dir_all(path).unwrap();
        }
    }

    async fn download(uri: &str, dir: &Path, token: CancellationToken) -> Result<PathBuf, String> {
        let mut options = Map::new();
        options.insert("split".into(), 1.into());
        options.insert("no-netrc".into(), true.into());
        run_m3u8_download_with_resume(
            "g1",
            uri,
            dir.to_str().unwrap(),
            "v.ts",
            &options,
            Arc::default(),
            Arc::default(),
            Arc::default(),
            Arc::default(),
            token,
            Arc::new(SpeedLimiter::new(0)),
            Arc::new(SpeedLimiter::new(0)),
            None,
        )
        .await
    }

    #[tokio::test]
    async fn a_resume_with_new_tokens_keeps_the_finished_segments() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let uri = format!(
            "http://127.0.0.1:{}/p.m3u8",
            listener.local_addr().unwrap().port()
        );
        let requests = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = requests.clone();
        tokio::spawn(async move {
            let mut fetches = 0;
            while let Ok((mut stream, _)) = listener.accept().await {
                let mut head = [0u8; 4096];
                let n = stream.read(&mut head).await.unwrap_or(0);
                let head = String::from_utf8_lossy(&head[..n]);
                let path = head.split(' ').nth(1).unwrap_or_default().to_string();
                seen.lock().unwrap().push(path.clone());
                let body = if path == "/p.m3u8" {
                    fetches += 1;
                    format!(
                        "#EXTM3U\n#EXTINF:1,\nseg0.ts?t={fetches}\n#EXTINF:1,\nseg1.ts?t={fetches}\n#EXT-X-ENDLIST\n"
                    )
                } else if path == "/seg1.ts?t=1" {
                    tokio::spawn(async move {
                        let _stream = stream;
                        std::future::pending::<()>().await;
                    });
                    continue;
                } else {
                    path[1..5].to_string()
                };
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });

        let dir = tempfile::tempdir().unwrap();
        let token = CancellationToken::new();
        let (stop, seen) = (token.clone(), requests.clone());
        tokio::spawn(async move {
            while !seen.lock().unwrap().iter().any(|p| p == "/seg1.ts?t=1") {
                tokio::time::sleep(std::time::Duration::from_millis(5)).await;
            }
            stop.cancel();
        });
        assert_eq!(
            download(&uri, dir.path(), token).await,
            Err("cancelled".to_string())
        );

        let output = download(&uri, dir.path(), CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(std::fs::read(output).unwrap(), b"seg0seg1");
        let first_segment = requests
            .lock()
            .unwrap()
            .iter()
            .filter(|p| p.starts_with("/seg0"))
            .count();
        assert_eq!(first_segment, 1);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn a_paused_merge_leaves_no_output_file() {
        let dir = tempfile::tempdir().unwrap();
        let segment = dir.path().join("a");
        std::fs::write(&segment, b"data").unwrap();
        let token = CancellationToken::new();
        token.cancel();
        let merged =
            concatenate_segments_unique(std::slice::from_ref(&segment), dir.path(), "v.ts", &token)
                .await;
        assert_eq!(merged, Err("cancelled".to_string()));
        assert!(!dir.path().join("v.ts").exists());
        assert!(segment.exists());
    }

    #[tokio::test]
    async fn a_pause_after_the_merge_removes_the_output() {
        let dir = tempfile::tempdir().unwrap();
        let token = CancellationToken::new();
        token.cancel();
        for format in ["ts", "mp4"] {
            let merged = dir.path().join("v.ts");
            std::fs::write(&merged, b"data").unwrap();
            assert_eq!(
                finish_output(merged, format, &token).await,
                Err("cancelled".to_string()),
                "{format}"
            );
            assert!(!dir.path().join("v.ts").exists(), "{format}");
        }
    }

    #[test]
    fn test_infer_filename_from_uri() {
        assert_eq!(
            infer_filename_from_uri("https://example.com/video.m3u8"),
            "video.ts"
        );
        assert_eq!(
            infer_filename_from_uri("https://example.com/live/stream.m3u8?token=abc"),
            "stream.ts"
        );
        assert_eq!(
            infer_filename_from_uri("https://example.com/path/"),
            "download.ts"
        );
        assert_eq!(
            infer_filename_from_uri("https://example.com/video.m3u"),
            "video.ts"
        );
    }

    fn seg(url: &str) -> parser::Segment {
        parser::Segment {
            url: url.to_string(),
            byte_range: None,
            encryption: None,
        }
    }

    #[test]
    fn temp_dir_names_are_stable_per_playlist() {
        let one = [seg("https://e.com/1.ts")];
        let a = temp_dir_name_for("g1", "video.ts", "https://e.com/p.m3u8", &one, 0);
        let b = temp_dir_name_for("g1", "video.ts", "https://e.com/p.m3u8", &one, 0);
        let changed = [seg("https://e.com/2.ts")];
        let c = temp_dir_name_for("g1", "video.ts", "https://e.com/p.m3u8", &changed, 0);
        assert!(a.starts_with(".m3u8_video.ts_g1_"));
        assert_eq!(a, b);
        assert_ne!(a, c);
    }

    #[test]
    fn two_tasks_with_same_inputs_get_different_temp_dirs() {
        let one = [seg("https://e.com/1.ts")];
        let a = temp_dir_name_for("aaaa", "video.ts", "https://e.com/p.m3u8", &one, 0);
        let b = temp_dir_name_for("bbbb", "video.ts", "https://e.com/p.m3u8", &one, 0);
        assert_ne!(a, b);
        let legacy = legacy_temp_dir_name_for("video.ts", "https://e.com/p.m3u8", &one, 0);
        assert!(a.ends_with(&legacy[".m3u8_video.ts".len()..]));
        assert_ne!(a, legacy);
    }

    #[test]
    fn remove_temp_dirs_only_matches_own_and_legacy_dirs() {
        let dir = std::env::temp_dir().join(format!("risuko-m3u8-rm-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mine = dir.join(".m3u8_video.ts_gidone_00000000000000ab");
        let legacy = dir.join(".m3u8_video.ts_00000000000000cd");
        let sibling = dir.join(".m3u8_video.ts_gidtwo_00000000000000ab");
        let other = dir.join(".m3u8_other.ts_gidone_00000000000000ab");
        let bad = dir.join(".m3u8_video.ts_gidone_notahash");
        for d in [&mine, &legacy, &sibling, &other, &bad] {
            std::fs::create_dir_all(d).unwrap();
        }
        remove_temp_dirs(
            "gidone",
            dir.to_str().unwrap(),
            "https://e.com/p.m3u8",
            "video.ts",
        );
        assert!(!mine.exists());
        assert!(!legacy.exists());
        assert!(sibling.exists());
        assert!(other.exists());
        assert!(bad.exists());
        let inferred = dir.join(".m3u8_p.ts_gidone_0000000000000001");
        std::fs::create_dir_all(&inferred).unwrap();
        remove_temp_dirs("gidone", dir.to_str().unwrap(), "https://e.com/p.m3u8", "");
        assert!(!inferred.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn temp_dir_names_fit_in_a_single_path_component() {
        let one = [seg("https://e.com/1.ts")];
        for name in [
            format!("{}.ts", "a".repeat(240)),
            format!("{}.ts", "字".repeat(100)),
        ] {
            let dir_name =
                temp_dir_name_for("0123456789abcdef", &name, "https://e.com/p.m3u8", &one, 0);
            assert!(dir_name.len() <= MAX_DIR_NAME_BYTES, "{}", dir_name.len());
        }
    }

    #[test]
    fn long_named_temp_dirs_are_removed_with_the_task() {
        let root = tempfile::tempdir().unwrap();
        let one = [seg("https://e.com/1.ts")];
        let gid = "0123456789abcdef";
        let url = "https://e.com/p.m3u8";
        let long_name = format!("{}.ts", "a".repeat(240));
        let temp = root
            .path()
            .join(temp_dir_name_for(gid, &long_name, url, &one, 0));
        std::fs::create_dir_all(&temp).unwrap();
        remove_temp_dirs(gid, root.path().to_str().unwrap(), url, &long_name);
        assert!(!temp.exists());
    }

    #[test]
    fn migrate_temp_dirs_renames_only_matching_gid_dirs() {
        let root = tempfile::tempdir().unwrap();
        let one = [seg("https://e.com/1.ts")];
        let url = "https://e.com/p.m3u8";
        let old_dir = root
            .path()
            .join(temp_dir_name_for("old", "video.ts", url, &one, 0));
        let expected_new = root.path().join(temp_dir_name_for(
            "0123456789abcdef",
            "video.ts",
            url,
            &one,
            0,
        ));
        let legacy = root
            .path()
            .join(legacy_temp_dir_name_for("video.ts", url, &one, 0));
        let sibling = root
            .path()
            .join(temp_dir_name_for("othergid", "video.ts", url, &one, 0));
        let different_file = root
            .path()
            .join(temp_dir_name_for("old", "other.ts", url, &one, 0));
        for d in [&old_dir, &legacy, &sibling, &different_file] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(old_dir.join("seg0.ts"), b"segment-data").unwrap();

        let outcome = migrate_temp_dirs(
            "old",
            "0123456789abcdef",
            root.path().to_str().unwrap(),
            url,
            "video.ts",
        );
        let expected_new_name = temp_dir_name_for("0123456789abcdef", "video.ts", url, &one, 0);
        assert_eq!(
            outcome,
            TempDirMigrationOutcome {
                migrated: 1,
                failed: 0,
                read_failed: false,
                migrated_dirs: vec![expected_new_name],
                blocked_dirs: Vec::new(),
            }
        );
        assert!(outcome.is_complete());

        assert!(!old_dir.exists());
        assert_eq!(
            std::fs::read(expected_new.join("seg0.ts")).unwrap(),
            b"segment-data"
        );
        assert!(legacy.exists());
        assert!(sibling.exists());
        assert!(different_file.exists());

        // Also handles long filenames whose truncation width changes with GID length
        let long_name = format!("{}.ts", "a".repeat(240));
        let long_old = root
            .path()
            .join(temp_dir_name_for("dup", &long_name, url, &one, 0));
        let long_new_name = temp_dir_name_for("0123456789abcdef", &long_name, url, &one, 0);
        let long_new = root.path().join(&long_new_name);
        std::fs::create_dir_all(&long_old).unwrap();
        std::fs::write(long_old.join("seg1.ts"), b"long-seg").unwrap();

        let long_outcome = migrate_temp_dirs(
            "dup",
            "0123456789abcdef",
            root.path().to_str().unwrap(),
            url,
            &long_name,
        );
        assert_eq!(
            long_outcome,
            TempDirMigrationOutcome {
                migrated: 1,
                failed: 0,
                read_failed: false,
                migrated_dirs: vec![long_new_name],
                blocked_dirs: Vec::new(),
            }
        );

        assert!(!long_old.exists());
        assert_eq!(
            std::fs::read(long_new.join("seg1.ts")).unwrap(),
            b"long-seg"
        );
    }

    #[test]
    fn migrate_temp_dirs_reports_conflict_and_completes_once_resolved() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://e.com/p.m3u8";
        let one = [seg("https://e.com/1.ts")];
        let two = [seg("https://e.com/2.ts")];
        let new_gid = "0123456789abcdef";

        let old_first = root
            .path()
            .join(temp_dir_name_for("old", "video.ts", url, &one, 0));
        let new_first = root
            .path()
            .join(temp_dir_name_for(new_gid, "video.ts", url, &one, 0));
        let old_second = root
            .path()
            .join(temp_dir_name_for("old", "video.ts", url, &two, 0));
        let new_second = root
            .path()
            .join(temp_dir_name_for(new_gid, "video.ts", url, &two, 0));

        std::fs::create_dir_all(&old_first).unwrap();
        std::fs::create_dir_all(&old_second).unwrap();
        std::fs::create_dir_all(&new_second).unwrap();
        std::fs::write(old_first.join("seg0.ts"), b"first").unwrap();
        std::fs::write(old_second.join("seg1.ts"), b"second").unwrap();

        let new_first_name = temp_dir_name_for(new_gid, "video.ts", url, &one, 0);
        let new_second_name = temp_dir_name_for(new_gid, "video.ts", url, &two, 0);
        let partial = migrate_temp_dirs(
            "old",
            new_gid,
            root.path().to_str().unwrap(),
            url,
            "video.ts",
        );
        assert_eq!(
            partial,
            TempDirMigrationOutcome {
                migrated: 1,
                failed: 1,
                read_failed: false,
                migrated_dirs: vec![new_first_name.clone()],
                blocked_dirs: vec![new_second_name.clone()],
            }
        );
        assert!(!partial.is_complete());
        assert!(!old_first.exists());
        assert!(new_first.join(MIGRATED_FROM_MARKER).exists());
        assert_eq!(std::fs::read(new_first.join("seg0.ts")).unwrap(), b"first");
        assert!(old_second.exists());

        std::fs::remove_dir_all(&new_second).unwrap();
        let finished = migrate_temp_dirs(
            "old",
            new_gid,
            root.path().to_str().unwrap(),
            url,
            "video.ts",
        );
        let mut expected_migrated = vec![new_first_name, new_second_name];
        expected_migrated.sort();
        assert_eq!(
            finished,
            TempDirMigrationOutcome {
                migrated: 1,
                failed: 0,
                read_failed: false,
                migrated_dirs: expected_migrated,
                blocked_dirs: Vec::new(),
            }
        );
        assert!(finished.is_complete());
        assert!(!old_second.exists());
        assert!(new_first.join(MIGRATED_FROM_MARKER).exists());
        assert!(new_second.join(MIGRATED_FROM_MARKER).exists());
        clear_migration_markers(root.path().to_str().unwrap(), &finished.migrated_dirs);
        assert!(!new_first.join(MIGRATED_FROM_MARKER).exists());
        assert!(!new_second.join(MIGRATED_FROM_MARKER).exists());
        assert_eq!(std::fs::read(new_first.join("seg0.ts")).unwrap(), b"first");
        assert_eq!(
            std::fs::read(new_second.join("seg1.ts")).unwrap(),
            b"second"
        );
    }

    #[test]
    fn migrate_temp_dirs_distinguishes_missing_dir_from_read_failure() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://e.com/p.m3u8";
        let missing = root.path().join("does-not-exist");
        let missing_outcome = migrate_temp_dirs(
            "old",
            "0123456789abcdef",
            missing.to_str().unwrap(),
            url,
            "video.ts",
        );
        assert_eq!(missing_outcome, TempDirMigrationOutcome::default());
        assert!(missing_outcome.is_complete());

        let not_a_dir = root.path().join("file-not-dir");
        std::fs::write(&not_a_dir, b"x").unwrap();
        let read_err = migrate_temp_dirs(
            "old",
            "0123456789abcdef",
            not_a_dir.to_str().unwrap(),
            url,
            "video.ts",
        );
        assert_eq!(
            read_err,
            TempDirMigrationOutcome {
                migrated: 0,
                failed: 0,
                read_failed: true,
                migrated_dirs: Vec::new(),
                blocked_dirs: Vec::new(),
            }
        );
        assert!(!read_err.is_complete());
    }

    #[cfg(unix)]
    #[test]
    fn migrate_temp_dirs_reports_failed_rename_in_read_only_dir() {
        use std::os::unix::fs::PermissionsExt;

        // Root bypasses directory write permission bits on Unix
        if unsafe { libc::geteuid() } == 0 {
            return;
        }
        let root = tempfile::tempdir().unwrap();
        let url = "https://e.com/p.m3u8";
        let one = [seg("https://e.com/1.ts")];
        let old_dir = root
            .path()
            .join(temp_dir_name_for("old", "video.ts", url, &one, 0));
        let new_dir = root.path().join(temp_dir_name_for(
            "0123456789abcdef",
            "video.ts",
            url,
            &one,
            0,
        ));
        std::fs::create_dir_all(&old_dir).unwrap();
        std::fs::write(old_dir.join("seg0.ts"), b"segment").unwrap();

        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o555)).unwrap();
        let failed = migrate_temp_dirs(
            "old",
            "0123456789abcdef",
            root.path().to_str().unwrap(),
            url,
            "video.ts",
        );
        std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o755)).unwrap();

        assert_eq!(
            failed,
            TempDirMigrationOutcome {
                migrated: 0,
                failed: 1,
                read_failed: false,
                migrated_dirs: Vec::new(),
                blocked_dirs: Vec::new(),
            }
        );
        assert!(!failed.is_complete());
        assert!(old_dir.exists());
        assert!(!new_dir.exists());

        let recovered = migrate_temp_dirs(
            "old",
            "0123456789abcdef",
            root.path().to_str().unwrap(),
            url,
            "video.ts",
        );
        assert_eq!(
            recovered,
            TempDirMigrationOutcome {
                migrated: 1,
                failed: 0,
                read_failed: false,
                migrated_dirs: vec![temp_dir_name_for(
                    "0123456789abcdef",
                    "video.ts",
                    url,
                    &one,
                    0
                )],
                blocked_dirs: Vec::new(),
            }
        );
        assert!(recovered.is_complete());
        assert!(!old_dir.exists());
        assert_eq!(std::fs::read(new_dir.join("seg0.ts")).unwrap(), b"segment");
    }

    #[cfg(unix)]
    #[test]
    fn migrate_temp_dirs_refuses_symlink_migration_marker() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://e.com/p.m3u8";
        let one = [seg("https://e.com/1.ts")];
        let old_dir = root
            .path()
            .join(temp_dir_name_for("old", "video.ts", url, &one, 0));
        let new_dir = root.path().join(temp_dir_name_for(
            "0123456789abcdef",
            "video.ts",
            url,
            &one,
            0,
        ));
        std::fs::create_dir_all(&old_dir).unwrap();
        let victim = root.path().join("victim.txt");
        std::fs::write(&victim, b"untouched").unwrap();
        std::os::unix::fs::symlink(&victim, old_dir.join(MIGRATED_FROM_MARKER)).unwrap();

        let outcome = migrate_temp_dirs(
            "old",
            "0123456789abcdef",
            root.path().to_str().unwrap(),
            url,
            "video.ts",
        );
        assert_eq!(
            outcome,
            TempDirMigrationOutcome {
                migrated: 0,
                failed: 1,
                read_failed: false,
                migrated_dirs: Vec::new(),
                blocked_dirs: Vec::new(),
            }
        );
        assert!(!outcome.is_complete());
        assert!(old_dir.exists());
        assert!(!new_dir.exists());
        assert_eq!(std::fs::read(&victim).unwrap(), b"untouched");
        assert!(
            std::fs::symlink_metadata(old_dir.join(MIGRATED_FROM_MARKER))
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[tokio::test]
    async fn legacy_temp_dir_is_adopted_only_when_new_one_is_absent() {
        let dir = std::env::temp_dir().join(format!("risuko-m3u8-adopt-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let one = [seg("https://e.com/1.ts")];
        let legacy_name = legacy_temp_dir_name_for("video.ts", "https://e.com/p.m3u8", &one, 0);
        let new_name = temp_dir_name_for("g1", "video.ts", "https://e.com/p.m3u8", &one, 0);
        std::fs::create_dir_all(dir.join(&legacy_name)).unwrap();
        std::fs::write(dir.join(&legacy_name).join("seg0"), b"x").unwrap();

        adopt_legacy_temp_dir(&dir, &legacy_name, &new_name).await;
        assert!(!dir.join(&legacy_name).exists());
        assert!(dir.join(&new_name).join("seg0").exists());

        let other_name = temp_dir_name_for("g2", "video.ts", "https://e.com/p.m3u8", &one, 0);
        adopt_legacy_temp_dir(&dir, &legacy_name, &other_name).await;
        assert!(!dir.join(&other_name).exists());
        assert!(dir.join(&new_name).join("seg0").exists());

        std::fs::create_dir_all(dir.join(&legacy_name)).unwrap();
        adopt_legacy_temp_dir(&dir, &legacy_name, &new_name).await;
        assert!(dir.join(&legacy_name).exists());
        assert!(dir.join(&new_name).join("seg0").exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn concatenate_segments_joins_in_order() {
        let dir = std::env::temp_dir().join(format!("risuko-m3u8-cat-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let (a, b, out) = (dir.join("a"), dir.join("b"), dir.join("out"));
        std::fs::write(&a, b"hello ").unwrap();
        std::fs::write(&b, b"world").unwrap();
        std::fs::write(&out, b"").unwrap();
        concatenate_segments(&[a, b], &out, &CancellationToken::new())
            .await
            .unwrap();
        assert_eq!(std::fs::read(&out).unwrap(), b"hello world");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn final_path_candidate_deduplicates_stem_and_extension() {
        let dir = Path::new("/downloads");
        assert_eq!(
            final_path_candidate(dir, "video.ts", 0),
            dir.join("video.ts")
        );
        assert_eq!(
            final_path_candidate(dir, "video.ts", 1),
            dir.join("video.1.ts")
        );
        assert_eq!(final_path_candidate(dir, "video", 2), dir.join("video.2"));
    }

    #[tokio::test]
    async fn resolve_m3u8_temp_dir_adopts_exact_playlist_hash_without_touching_sibling() {
        let root = tempfile::tempdir().unwrap();
        let url1 = "https://e.com/ep1.m3u8";
        let url2 = "https://e.com/ep2.m3u8";
        let seg1 = [seg("https://e.com/ep1/0.ts")];
        let seg2 = [seg("https://e.com/ep2/0.ts")];

        let owner_dir_name = temp_dir_name_for("dup", "shared.ts", url1, &seg1, 0);
        let dup_old_name = temp_dir_name_for("dup", "shared.ts", url2, &seg2, 0);
        let dup_new_name = temp_dir_name_for("fresh01", "shared.ts", url2, &seg2, 0);
        std::fs::create_dir_all(root.path().join(&owner_dir_name)).unwrap();
        std::fs::write(root.path().join(&owner_dir_name).join("seg0"), b"owner").unwrap();
        std::fs::create_dir_all(root.path().join(&dup_old_name)).unwrap();
        std::fs::write(root.path().join(&dup_old_name).join("seg0"), b"dup").unwrap();

        let resume = M3u8StagingResume {
            source_gid: Some("dup".to_string()),
            blocked_dirs: Vec::new(),
            can_adopt_source: true,
            leases: None,
            resolved_dir: None,
            has_data: false,
        };
        let (path, resolved, _) = resolve_m3u8_temp_dir(
            root.path(),
            "fresh01",
            "shared.ts",
            url2,
            &seg2,
            0,
            Some(&resume),
        )
        .await
        .unwrap();

        assert_eq!(path, root.path().join(&dup_new_name));
        assert_eq!(
            resolved,
            ResolvedM3u8TempDir {
                dir_name: dup_new_name.clone(),
                adopted_from_source: true,
                used_own_gid: true,
            }
        );
        assert!(!root.path().join(&dup_old_name).exists());
        assert_eq!(std::fs::read(path.join("seg0")).unwrap(), b"dup");
        assert_eq!(
            std::fs::read(root.path().join(&owner_dir_name).join("seg0")).unwrap(),
            b"owner"
        );
    }

    #[tokio::test]
    async fn resolve_m3u8_temp_dir_avoids_blocked_target_and_uses_source_dir() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://e.com/p.m3u8";
        let one = [seg("https://e.com/1.ts")];
        let two = [seg("https://e.com/2.ts")];

        let moved_one = temp_dir_name_for("fresh01", "a.ts", url, &one, 0);
        let old_two = temp_dir_name_for("dup", "a.ts", url, &two, 0);
        let blocked_two = temp_dir_name_for("fresh01", "a.ts", url, &two, 0);
        std::fs::create_dir_all(root.path().join(&moved_one)).unwrap();
        std::fs::write(root.path().join(&moved_one).join("seg0"), b"moved-one").unwrap();
        std::fs::create_dir_all(root.path().join(&old_two)).unwrap();
        std::fs::write(root.path().join(&old_two).join("seg1"), b"still-old").unwrap();
        std::fs::create_dir_all(root.path().join(&blocked_two)).unwrap();
        std::fs::write(root.path().join(&blocked_two).join("keep"), b"foreign").unwrap();

        let leases = Arc::new(M3u8StagingLeases::default());
        let resume = M3u8StagingResume {
            source_gid: Some("dup".to_string()),
            blocked_dirs: vec![blocked_two.clone()],
            can_adopt_source: true,
            leases: Some(leases.clone()),
            resolved_dir: None,
            has_data: false,
        };

        let (path_one, resolved_one, _g1) =
            resolve_m3u8_temp_dir(root.path(), "fresh01", "a.ts", url, &one, 0, Some(&resume))
                .await
                .unwrap();
        assert_eq!(path_one, root.path().join(&moved_one));
        assert!(resolved_one.used_own_gid);
        assert_eq!(std::fs::read(path_one.join("seg0")).unwrap(), b"moved-one");

        let (path_two, resolved_two, guard_two) =
            resolve_m3u8_temp_dir(root.path(), "fresh01", "a.ts", url, &two, 0, Some(&resume))
                .await
                .unwrap();
        assert_eq!(path_two, root.path().join(&old_two));
        assert!(!resolved_two.used_own_gid);
        assert_eq!(std::fs::read(path_two.join("seg1")).unwrap(), b"still-old");
        assert_eq!(
            std::fs::read(root.path().join(&blocked_two).join("keep")).unwrap(),
            b"foreign"
        );
        drop(guard_two);

        let denied = M3u8StagingResume {
            can_adopt_source: false,
            ..resume.clone()
        };
        assert!(
            resolve_m3u8_temp_dir(root.path(), "fresh01", "a.ts", url, &two, 0, Some(&denied),)
                .await
                .is_err()
        );

        let owner_lease = leases
            .try_acquire_single(canonical_lease_key(root.path(), &old_two))
            .unwrap();
        assert!(
            resolve_m3u8_temp_dir(root.path(), "fresh01", "a.ts", url, &two, 0, Some(&resume),)
                .await
                .is_err()
        );
        drop(owner_lease);
    }

    #[tokio::test]
    async fn resolve_m3u8_temp_dir_reconciles_empty_fresh_dir_and_blocks_leased_source_adoption() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://e.com/ep.m3u8";
        let one = [seg("https://e.com/1.ts")];
        let src_name = temp_dir_name_for("dup", "video.ts", url, &one, 0);
        let new_name = temp_dir_name_for("fresh01", "video.ts", url, &one, 0);
        std::fs::create_dir_all(root.path().join(&src_name)).unwrap();
        std::fs::write(root.path().join(&src_name).join("seg0"), b"saved").unwrap();
        std::fs::create_dir_all(root.path().join(&new_name)).unwrap();

        let leases = Arc::new(M3u8StagingLeases::default());
        let resume = M3u8StagingResume {
            source_gid: Some("dup".to_string()),
            blocked_dirs: Vec::new(),
            can_adopt_source: true,
            leases: Some(leases.clone()),
            resolved_dir: None,
            has_data: false,
        };

        let owner_lease = leases
            .try_acquire_single(canonical_lease_key(root.path(), &src_name))
            .unwrap();
        let (path_while_leased, resolved_while_leased, guard_while_leased) = resolve_m3u8_temp_dir(
            root.path(),
            "fresh01",
            "video.ts",
            url,
            &one,
            0,
            Some(&resume),
        )
        .await
        .unwrap();
        assert_eq!(path_while_leased, root.path().join(&new_name));
        assert!(!resolved_while_leased.adopted_from_source);
        assert!(root.path().join(&src_name).is_dir());
        drop(guard_while_leased);
        drop(owner_lease);

        let (path_retry, resolved_retry, _guard_retry) = resolve_m3u8_temp_dir(
            root.path(),
            "fresh01",
            "video.ts",
            url,
            &one,
            0,
            Some(&resume),
        )
        .await
        .unwrap();
        assert_eq!(path_retry, root.path().join(&new_name));
        assert!(resolved_retry.adopted_from_source);
        assert!(!root.path().join(&src_name).exists());
        assert_eq!(std::fs::read(path_retry.join("seg0")).unwrap(), b"saved");
    }

    #[test]
    fn migrate_temp_dirs_recovers_owned_moved_dirs_after_crash_before_session_save() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://e.com/p.m3u8";
        let one = [seg("https://e.com/1.ts")];
        let two = [seg("https://e.com/2.ts")];
        let new_gid = "0123456789abcdef";

        let old1 = root
            .path()
            .join(temp_dir_name_for("dup", "a.ts", url, &one, 0));
        let old2 = root
            .path()
            .join(temp_dir_name_for("dup", "a.ts", url, &two, 0));
        let new1_name = temp_dir_name_for(new_gid, "a.ts", url, &one, 0);
        let blocker_name = temp_dir_name_for(new_gid, "a.ts", url, &two, 0);
        let blocker = root.path().join(&blocker_name);
        std::fs::create_dir_all(&old1).unwrap();
        std::fs::create_dir_all(&old2).unwrap();
        std::fs::create_dir_all(&blocker).unwrap();
        std::fs::write(old1.join("seg0"), b"one").unwrap();
        std::fs::write(blocker.join("keep"), b"foreign").unwrap();

        let first = migrate_temp_dirs("dup", new_gid, root.path().to_str().unwrap(), url, "a.ts");
        assert!(!first.is_complete());
        assert_eq!(first.migrated_dirs, vec![new1_name.clone()]);
        assert_eq!(first.blocked_dirs, vec![blocker_name.clone()]);

        let restarted =
            migrate_temp_dirs("dup", new_gid, root.path().to_str().unwrap(), url, "a.ts");
        assert!(!restarted.is_complete());
        assert_eq!(restarted.migrated, 0);
        assert_eq!(restarted.failed, 1);
        assert_eq!(restarted.migrated_dirs, vec![new1_name]);
        assert_eq!(restarted.blocked_dirs, vec![blocker_name]);
    }

    #[test]
    fn request_headers_do_not_cache_netrc_and_reflect_recovery_rotation_and_removal() {
        let root = tempfile::tempdir().unwrap();
        let netrc_path = root.path().join("creds.netrc");
        let mut options = Map::new();
        options.insert(
            "netrc-path".to_string(),
            Value::String(netrc_path.to_string_lossy().into_owned()),
        );
        let headers = RequestHeaders::new(&options, "https://cdn.example/master.m3u8");
        let seg_url = "https://cdn.example/seg0.ts";

        let before = headers.for_url(seg_url);
        assert!(!before.contains_key(risuko_http::header::AUTHORIZATION));

        std::fs::write(
            &netrc_path,
            "machine cdn.example login alice password secret\n",
        )
        .unwrap();
        let first = headers.for_url(seg_url);
        let first_auth = first
            .get(risuko_http::header::AUTHORIZATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();

        std::fs::write(
            &netrc_path,
            "machine cdn.example login alice password rotated\n",
        )
        .unwrap();
        let rotated = headers.for_url(seg_url);
        let rotated_auth = rotated
            .get(risuko_http::header::AUTHORIZATION)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();
        assert_ne!(first_auth, rotated_auth);

        std::fs::remove_file(&netrc_path).unwrap();
        let removed = headers.for_url(seg_url);
        assert!(!removed.contains_key(risuko_http::header::AUTHORIZATION));
    }

    #[test]
    fn clear_migration_markers_ignores_traversal_absolute_and_symlink_paths() {
        let root = tempfile::tempdir().unwrap();
        let download_dir = root.path().join("downloads");
        let outside_dir = root.path().join("outside");
        let valid_name = ".m3u8_a.ts_0123456789abcdef_fedcba9876543210";
        let valid_dir = download_dir.join(valid_name);
        std::fs::create_dir_all(&valid_dir).unwrap();
        std::fs::create_dir_all(&outside_dir).unwrap();

        let outside_marker = outside_dir.join(MIGRATED_FROM_MARKER);
        let valid_marker = valid_dir.join(MIGRATED_FROM_MARKER);
        std::fs::write(&outside_marker, b"keep-outside").unwrap();
        std::fs::write(&valid_marker, b"clear-me").unwrap();

        let names = vec![
            "../outside".to_string(),
            outside_dir.to_string_lossy().into_owned(),
            valid_name.to_string(),
        ];
        #[cfg(unix)]
        let names = {
            let link_name = ".m3u8_a.ts_1111111111111111_2222222222222222";
            std::os::unix::fs::symlink(&outside_dir, download_dir.join(link_name)).unwrap();
            [names, vec![link_name.to_string()]].concat()
        };

        clear_migration_markers(download_dir.to_str().unwrap(), &names);
        assert!(outside_marker.exists());
        assert!(!valid_marker.exists());
    }

    #[test]
    fn staging_leases_block_case_variant_when_acquired_under_unknown_case_mode() {
        let leases = Arc::new(M3u8StagingLeases::default());
        let dir = PathBuf::from("/tmp/nonexistent-case-mode-dir");
        let unknown_key = StagingLeaseKey {
            dir: dir.clone(),
            name: ".m3u8_Video.ts_dup_0123456789abcdef".to_string(),
            name_lower: ".m3u8_video.ts_dup_0123456789abcdef".to_string(),
            case_sensitive: false,
        };
        let later_sensitive_key = StagingLeaseKey {
            dir,
            name: ".m3u8_video.ts_dup_0123456789abcdef".to_string(),
            name_lower: ".m3u8_video.ts_dup_0123456789abcdef".to_string(),
            case_sensitive: true,
        };
        let _guard = leases.try_acquire_single(unknown_key).unwrap();
        assert!(leases.try_acquire_single(later_sensitive_key).is_none());
    }

    #[tokio::test]
    async fn runtime_adoption_of_cleared_blocker_leaves_marker_recognized_after_crash() {
        let root = tempfile::tempdir().unwrap();
        let url = "https://e.com/ep.m3u8";
        let one = [seg("https://e.com/1.ts")];
        let src_name = temp_dir_name_for("dup", "a.ts", url, &one, 0);
        let new_name = temp_dir_name_for("fresh01", "a.ts", url, &one, 0);
        let src_path = root.path().join(&src_name);
        let new_path = root.path().join(&new_name);
        std::fs::create_dir_all(&src_path).unwrap();
        std::fs::write(src_path.join("seg0"), b"saved").unwrap();

        let stale_blocked_resume = M3u8StagingResume {
            source_gid: Some("dup".to_string()),
            blocked_dirs: vec![new_name.clone()],
            can_adopt_source: true,
            leases: Some(Arc::new(M3u8StagingLeases::default())),
            resolved_dir: None,
            has_data: false,
        };

        let (adopted_path, adopted_meta, guard) = resolve_m3u8_temp_dir(
            root.path(),
            "fresh01",
            "a.ts",
            url,
            &one,
            0,
            Some(&stale_blocked_resume),
        )
        .await
        .unwrap();
        assert_eq!(adopted_path, new_path);
        assert!(adopted_meta.adopted_from_source);
        assert!(!src_path.exists());
        assert!(new_path.join(MIGRATED_FROM_MARKER).exists());
        drop(guard);

        let after_crash_scan =
            migrate_temp_dirs("dup", "fresh01", root.path().to_str().unwrap(), url, "a.ts");
        assert!(after_crash_scan.is_complete());
        assert_eq!(after_crash_scan.migrated_dirs, vec![new_name.clone()]);
        assert!(after_crash_scan.blocked_dirs.is_empty());

        let (resumed_path, resumed_meta, _guard2) = resolve_m3u8_temp_dir(
            root.path(),
            "fresh01",
            "a.ts",
            url,
            &one,
            0,
            Some(&stale_blocked_resume),
        )
        .await
        .unwrap();
        assert_eq!(resumed_path, new_path);
        assert!(resumed_meta.used_own_gid);
        assert_eq!(std::fs::read(resumed_path.join("seg0")).unwrap(), b"saved");

        #[cfg(unix)]
        {
            let external = root.path().join("external-marked");
            std::fs::create_dir_all(&external).unwrap();
            write_migration_marker(&external, &migration_marker_value("dup", "fresh01")).unwrap();
            let symlink_blocker = temp_dir_name_for("fresh01", "b.ts", url, &one, 0);
            let src_b = temp_dir_name_for("dup", "b.ts", url, &one, 0);
            std::fs::create_dir_all(root.path().join(&src_b)).unwrap();
            std::os::unix::fs::symlink(&external, root.path().join(&symlink_blocker)).unwrap();
            let symlink_resume = M3u8StagingResume {
                source_gid: Some("dup".to_string()),
                blocked_dirs: vec![symlink_blocker],
                can_adopt_source: true,
                leases: Some(Arc::new(M3u8StagingLeases::default())),
                resolved_dir: None,
                has_data: false,
            };
            let (chosen, meta, _guard3) = resolve_m3u8_temp_dir(
                root.path(),
                "fresh01",
                "b.ts",
                url,
                &one,
                0,
                Some(&symlink_resume),
            )
            .await
            .unwrap();
            assert_eq!(chosen, root.path().join(&src_b));
            assert!(!meta.used_own_gid);
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn resolve_m3u8_temp_dir_refuses_symlinked_source_dir() {
        let root = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let url = "https://e.com/p.m3u8";
        let one = [seg("https://e.com/1.ts")];
        let src_name = temp_dir_name_for("dup", "a.ts", url, &one, 0);
        let new_name = temp_dir_name_for("fresh01", "a.ts", url, &one, 0);
        let src_link = root.path().join(&src_name);
        let new_path = root.path().join(&new_name);
        std::os::unix::fs::symlink(outside.path(), &src_link).unwrap();

        let resume = M3u8StagingResume {
            source_gid: Some("dup".to_string()),
            blocked_dirs: Vec::new(),
            can_adopt_source: true,
            leases: Some(Arc::new(M3u8StagingLeases::default())),
            resolved_dir: None,
            has_data: false,
        };
        let (chosen, meta, _guard) =
            resolve_m3u8_temp_dir(root.path(), "fresh01", "a.ts", url, &one, 0, Some(&resume))
                .await
                .unwrap();
        assert_eq!(chosen, new_path);
        assert!(meta.used_own_gid);
        assert!(!meta.adopted_from_source);
        assert!(std::fs::symlink_metadata(&src_link)
            .unwrap()
            .file_type()
            .is_symlink());
        assert!(!outside.path().join(MIGRATED_FROM_MARKER).exists());

        std::fs::create_dir_all(&new_path).unwrap();
        let blocked_resume = M3u8StagingResume {
            blocked_dirs: vec![new_name],
            ..resume
        };
        assert!(resolve_m3u8_temp_dir(
            root.path(),
            "fresh01",
            "a.ts",
            url,
            &one,
            0,
            Some(&blocked_resume),
        )
        .await
        .is_err());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn cancelling_cancellable_command_kills_and_reaps_child_before_returning() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("child.pid");
        let cancel = CancellationToken::new();
        let mut command = tokio::process::Command::new("sh");
        command
            .arg("-c")
            .arg(format!("echo $$ > '{}'; exec sleep 60", pid_file.display()));

        let killer = cancel.clone();
        let pid_check = pid_file.clone();
        let trigger = tokio::spawn(async move {
            for _ in 0..200 {
                if let Ok(text) = tokio::fs::read_to_string(&pid_check).await {
                    if !text.trim().is_empty() {
                        break;
                    }
                }
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
            killer.cancel();
        });

        let err = run_cancellable_command(&mut command, &cancel)
            .await
            .unwrap_err();
        trigger.await.unwrap();
        assert_eq!(err, "cancelled");

        let pid: i32 = std::fs::read_to_string(&pid_file)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        let alive = std::process::Command::new("kill")
            .args(["-0", &pid.to_string()])
            .status()
            .unwrap()
            .success();
        assert!(
            !alive,
            "child process {pid} must be reaped before returning"
        );
    }
}
