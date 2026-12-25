mod decrypt;
mod output;
mod parser;
mod request;
mod segments;
mod staging;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use serde_json::{Map, Value};

use super::job::Job;
use super::options::json_u64;
use super::speed_meter::SpeedMeter;
use super::util::redact_url;
use parser::{MediaPlaylist, Playlist, Variant};
use request::Requests;

pub(crate) use output::default_name;
pub use parser::is_m3u8_uri;
pub(crate) use staging::remove_folders;

struct Staged {
    folder: PathBuf,
    name: String,
    segments: Vec<PathBuf>,
}

pub(crate) async fn run_m3u8_download(job: &Job) -> Result<PathBuf, String> {
    tracing::info!("[m3u8] Starting download: {}", redact_url(job.uri()));
    let dir = Path::new(&job.dir);
    std::fs::create_dir_all(dir).map_err(|e| format!("Failed to create dir: {e}"))?;

    let staged = {
        let meter = SpeedMeter::start(&job.progress, &job.cancel);
        // everything up to the merge may be dropped at any point
        tokio::select! {
            biased;
            () = job.cancel.cancelled() => return Err("cancelled".to_string()),
            staged = fetch(job, dir, meter.received()) => staged?,
        }
    };
    let to_mp4 = job
        .options()
        .get("m3u8-output-format")
        .and_then(Value::as_str)
        == Some("mp4");
    let output = output::assemble(staged.segments, dir, &staged.name, to_mp4, &job.cancel).await?;

    if let Ok(file) = std::fs::metadata(&output) {
        job.progress.total.store(file.len(), Ordering::Relaxed);
        job.progress.completed.store(file.len(), Ordering::Relaxed);
    }
    let _ = tokio::fs::remove_dir_all(&staged.folder).await;
    tracing::info!("[m3u8] Download complete: {}", output.display());
    Ok(output)
}

async fn fetch(job: &Job, dir: &Path, received: &AtomicU64) -> Result<Staged, String> {
    let (uri, options) = (job.uri(), job.options());
    let concurrency = concurrency(options);
    let requests = Requests::new(uri, options, concurrency > 1)?;
    let (media_url, bandwidth, playlist) = media_playlist(job, &requests).await?;
    let MediaPlaylist {
        segments,
        media_sequence,
        is_complete,
    } = playlist;
    if !is_complete {
        return Err("Live streams (no #EXT-X-ENDLIST) are not supported".to_string());
    }
    if segments.is_empty() {
        return Err("Media playlist has no segments".to_string());
    }
    tracing::info!(
        "[m3u8] Downloading {} segments from {}",
        segments.len(),
        redact_url(&media_url)
    );

    let name = if job.out.is_empty() {
        default_name(uri)
    } else {
        job.out.clone()
    };
    let folder = staging::folder(
        dir,
        &job.gid,
        &name,
        &staging::Identity {
            task_uri: uri,
            media_url: &media_url,
            bandwidth,
            segments: &segments,
            media_sequence,
        },
    );
    std::fs::create_dir_all(&folder).map_err(|e| format!("Failed to create temp dir: {e}"))?;
    staging::adopt_progress_file(&folder, segments.len())?;

    let download = segments::Download {
        requests: &requests,
        dir: &folder,
        segments: &segments,
        media_sequence,
        throttle: &job.throttle,
        progress: &job.progress,
        received,
        concurrency,
    };
    let segments = download.run().await?;
    Ok(Staged {
        folder,
        name,
        segments,
    })
}

async fn media_playlist(
    job: &Job,
    requests: &Requests<'_>,
) -> Result<(String, u64, MediaPlaylist), String> {
    let has_data = job.progress.completed.load(Ordering::Relaxed) > 0;
    let variants = match requests.playlist(job.uri(), has_data).await? {
        Playlist::Media(media) => return Ok((job.uri().to_string(), 0, media)),
        Playlist::Master(variants) => variants,
    };
    let variant =
        select_variant(&variants, job.options()).ok_or("Master playlist has no variants")?;
    if variant.has_separate_audio {
        tracing::warn!(
            "[m3u8] Variant uses a separate audio rendition, which is not downloaded; the output has no audio"
        );
    }
    tracing::info!(
        "[m3u8] Selected variant: bandwidth={}, url={}",
        variant.bandwidth,
        redact_url(&variant.url)
    );
    match requests.playlist(&variant.url, has_data).await? {
        Playlist::Media(media) => Ok((variant.url.clone(), variant.bandwidth, media)),
        Playlist::Master(_) => Err("Expected media playlist after variant resolution".to_string()),
    }
}

// The chosen link may carry a new token by now, so a variant alone on its path is the same one
fn select_variant<'a>(
    variants: &'a [Variant],
    options: &Map<String, Value>,
) -> Option<&'a Variant> {
    if let Some(chosen) = options.get("m3u8-variant-url").and_then(Value::as_str) {
        if let Some(exact) = variants.iter().find(|variant| variant.url == chosen) {
            return Some(exact);
        }
        let path = staging::url_path(chosen);
        let mut same_path = variants
            .iter()
            .filter(|variant| staging::url_path(&variant.url) == path);
        if let (Some(only), None) = (same_path.next(), same_path.next()) {
            return Some(only);
        }
    }
    variants.iter().max_by_key(|variant| variant.bandwidth)
}

fn concurrency(options: &Map<String, Value>) -> usize {
    let count = |key: &str| options.get(key).and_then(json_u64);
    let split = count("split").unwrap_or(5).max(1);
    let per_server = count("max-connection-per-server").map_or(split, |limit| limit.max(1));
    usize::try_from(split.min(per_server)).unwrap_or(usize::MAX)
}

#[cfg(test)]
mod tests;
