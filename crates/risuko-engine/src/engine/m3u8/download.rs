use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::parser::{self, ParsedPlaylist, Variant};
use super::segment;
use super::staging::{self, Playlist};
use crate::engine::http;
use crate::engine::job::{Job, Progress};
use crate::engine::speed_limiter::{SpeedEma, MIN_EMA_SAMPLE_SECS};

pub(crate) async fn run_m3u8_download(job: &Job) -> Result<PathBuf, String> {
    let (uri, dir, out, options) = (job.uri(), job.dir.as_str(), job.out.as_str(), job.options());
    let Progress {
        total,
        completed,
        speed,
        connections,
    } = &job.progress;
    let cancel_token = &job.cancel.child_token();
    tracing::info!(
        "[m3u8] Starting download: uri={}, dir={dir}, out={out}",
        crate::engine::util::redact_url(uri)
    );

    let dir_path = Path::new(dir);
    std::fs::create_dir_all(dir_path).map_err(|e| format!("Failed to create dir: {e}"))?;

    let headers = RequestHeaders::new(options, uri);
    let concurrency = segment_concurrency(options);
    let client = build_client(options, concurrency > 1)?;

    let has_data = completed.load(Ordering::Relaxed) > 0;
    let playlist =
        parser::fetch_and_parse_playlist(uri, &client, &headers, has_data, cancel_token).await?;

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
                cancel_token,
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

    check_cancelled(cancel_token)?;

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
    let playlist = Playlist {
        task_uri: uri,
        media_url: &media_playlist_url,
        bandwidth,
        segments: &segments,
        media_sequence,
    };
    let temp_dir = staging::folder(dir_path, &job.gid, &filename, &playlist);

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
        job.throttle.clone(),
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

    check_cancelled(cancel_token)?;

    let final_ts_path =
        concatenate_segments_unique(&seg_paths, dir_path, &filename, cancel_token).await?;

    if let Ok(meta) = tokio::fs::metadata(&final_ts_path).await {
        let file_size = meta.len();
        total.store(file_size, Ordering::Relaxed);
        completed.store(file_size, Ordering::Relaxed);
    }

    let output_format = options
        .get("m3u8-output-format")
        .and_then(|v| v.as_str())
        .unwrap_or("ts");

    let final_path = finish_output(final_ts_path, output_format, cancel_token).await?;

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
        let path = staging::url_path(chosen_url);
        let mut same_path = variants
            .iter()
            .filter(|v| staging::url_path(&v.url) == path);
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

pub(crate) fn infer_filename_from_uri(uri: &str) -> String {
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

    async fn download(uri: &str, dir: &Path, token: CancellationToken) -> Result<PathBuf, String> {
        let mut options = Map::new();
        options.insert("split".into(), 1.into());
        options.insert("no-netrc".into(), true.into());
        let job = Job {
            gid: "g1".into(),
            out: "v.ts".into(),
            cancel: token,
            ..Job::new(vec![uri.into()], dir.to_str().unwrap(), options)
        };
        run_m3u8_download(&job).await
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
