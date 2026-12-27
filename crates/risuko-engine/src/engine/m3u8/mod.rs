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
use super::media::find_ffmpeg;
use super::options::json_u64;
use super::speed_meter::SpeedMeter;
use super::util::redact_url;
use parser::{MediaPlaylist, Playlist, Variant};
use request::Requests;
use segments::Part;

pub(crate) use output::default_name;
pub use parser::is_m3u8_uri;
pub(crate) use staging::remove_folders;

pub(crate) const NEEDS_FFMPEG: &str = "The sound of this stream is a separate track. \
    Joining it with the picture needs ffmpeg, which was not found";

struct Track {
    url: String,
    playlist: MediaPlaylist,
}

impl Track {
    fn new(url: &str, playlist: MediaPlaylist) -> Result<Self, String> {
        if !playlist.is_complete {
            return Err("Live streams (no #EXT-X-ENDLIST) are not supported".to_string());
        }
        if playlist.segments.is_empty() {
            return Err("Media playlist has no segments".to_string());
        }
        tracing::info!(
            "[m3u8] Found {} segments in {}",
            playlist.segments.len(),
            redact_url(url)
        );
        Ok(Self {
            url: url.to_string(),
            playlist,
        })
    }

    fn identity<'a>(&'a self, task_uri: &'a str, bandwidth: u64) -> staging::Identity<'a> {
        staging::Identity {
            task_uri,
            media_url: &self.url,
            bandwidth,
            segments: &self.playlist.segments,
            media_sequence: self.playlist.media_sequence,
        }
    }

    async fn load(url: &str, requests: &Requests<'_>, has_data: bool) -> Result<Self, String> {
        match requests.playlist(url, has_data).await? {
            Playlist::Media(playlist) => Self::new(url, playlist),
            Playlist::Master(_) => {
                Err("Expected media playlist after variant resolution".to_string())
            }
        }
    }
}

struct Source {
    bandwidth: u64,
    video: Track,
    audio: Option<Track>,
}

struct Staged {
    folder: PathBuf,
    name: String,
    video: Vec<PathBuf>,
    // empty when the video has its sound inside
    audio: Vec<PathBuf>,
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
    let output = output::assemble(&staged, dir, to_mp4, &job.cancel).await?;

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
    let source = find_tracks(job, &requests).await?;

    let name = if job.out.is_empty() {
        default_name(uri)
    } else {
        job.out.clone()
    };
    let folder = staging::folder(
        dir,
        &job.gid,
        &name,
        &source.video.identity(uri, source.bandwidth),
    );
    let make = |folder: &Path| {
        std::fs::create_dir_all(folder).map_err(|e| format!("Failed to create temp dir: {e}"))
    };
    make(&folder)?;
    staging::adopt_progress_file(&folder, source.video.playlist.segments.len())?;
    let video = segments::parts(&source.video.playlist, &folder);
    let audio = match &source.audio {
        Some(audio) => {
            let identity = audio.identity(uri, source.bandwidth);
            let folder = staging::audio_folder(&folder, &identity);
            make(&folder)?;
            segments::parts(&audio.playlist, &folder)
        }
        None => Vec::new(),
    };

    let paths = |parts: &[Part]| parts.iter().map(|part| part.path.clone()).collect();
    let staged = Staged {
        folder,
        name,
        video: paths(&video),
        audio: paths(&audio),
    };
    let download = segments::Download {
        requests: &requests,
        parts: segments::mixed(video, audio),
        throttle: &job.throttle,
        progress: &job.progress,
        received,
        concurrency,
    };
    download.run().await?;
    Ok(staged)
}

async fn find_tracks(job: &Job, requests: &Requests<'_>) -> Result<Source, String> {
    let has_data = job.progress.completed.load(Ordering::Relaxed) > 0;
    let variants = match requests.playlist(job.uri(), has_data).await? {
        Playlist::Media(media) => {
            return Ok(Source {
                bandwidth: 0,
                video: Track::new(job.uri(), media)?,
                audio: None,
            })
        }
        Playlist::Master(variants) => variants,
    };
    let variant =
        select_variant(&variants, job.options()).ok_or("Master playlist has no variants")?;
    tracing::info!(
        "[m3u8] Selected variant: bandwidth={}, url={}",
        variant.bandwidth,
        redact_url(&variant.url)
    );
    if variant.audio_url.is_some() && find_ffmpeg().await.is_none() {
        return Err(NEEDS_FFMPEG.to_string());
    }
    let audio = match &variant.audio_url {
        Some(url) => Some(Track::load(url, requests, has_data).await?),
        None => None,
    };
    Ok(Source {
        bandwidth: variant.bandwidth,
        video: Track::load(&variant.url, requests, has_data).await?,
        audio,
    })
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
