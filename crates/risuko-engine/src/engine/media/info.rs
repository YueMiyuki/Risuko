use std::time::Duration;

use serde_json::{Map, Value};
use tokio_util::sync::CancellationToken;

use super::process::{self, last_lines, RunError};
use super::{command, is_http_media_url, yt_dlp_version};

const TIMEOUT: Duration = Duration::from_secs(60);
const MAX_BYTES: usize = 8 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct MediaFormat {
    pub format_id: String,
    pub ext: String,
    pub resolution: String,
    pub fps: Option<f64>,
    pub abr: Option<f64>,
    pub filesize: Option<u64>,
    pub filesize_approx: Option<u64>,
    pub audio_only: bool,
    pub video_only: bool,
}

#[derive(Debug, Clone)]
pub struct MediaInfo {
    pub title: String,
    pub formats: Vec<MediaFormat>,
}

fn format(value: &Value) -> Option<MediaFormat> {
    let text = |key: &str| value.get(key).and_then(Value::as_str);
    let number = |key: &str| value.get(key).and_then(Value::as_f64);
    let resolution = text("resolution").map_or_else(
        || match (number("width"), number("height")) {
            (Some(width), Some(height)) => format!("{width}x{height}"),
            _ => "audio only".to_string(),
        },
        str::to_string,
    );
    Some(MediaFormat {
        format_id: text("format_id")?.to_string(),
        ext: text("ext").unwrap_or("unknown").to_string(),
        resolution,
        fps: number("fps"),
        abr: number("abr"),
        filesize: number("filesize").map(|size| size as u64),
        filesize_approx: number("filesize_approx").map(|size| size as u64),
        audio_only: text("vcodec").is_none_or(|codec| codec == "none"),
        video_only: text("acodec").is_none_or(|codec| codec == "none"),
    })
}

fn parse(output: &[u8], url: &str) -> Result<MediaInfo, String> {
    let output = String::from_utf8_lossy(output);
    let first = output
        .lines()
        .find(|line| !line.trim().is_empty())
        .ok_or("yt-dlp returned no output")?;
    let json: Value =
        serde_json::from_str(first).map_err(|e| format!("failed to parse yt-dlp JSON: {e}"))?;
    let formats = json.get("formats").and_then(Value::as_array);
    Ok(MediaInfo {
        title: json
            .get("title")
            .and_then(Value::as_str)
            .unwrap_or(url)
            .to_string(),
        formats: formats.into_iter().flatten().filter_map(format).collect(),
    })
}

pub async fn get_media_info(url: &str, options: &Map<String, Value>) -> Result<MediaInfo, String> {
    if !is_http_media_url(url) {
        return Err("Media URL must use http or https".to_string());
    }
    yt_dlp_version().await?;
    let (command, _home) = command::info(url, options)?;
    let never = CancellationToken::new();
    let done = process::run(command, MAX_BYTES, Some(TIMEOUT), &never)
        .await
        .map_err(|error| match error {
            RunError::Io(e) => format!("failed to run yt-dlp: {e}"),
            RunError::TimedOut | RunError::Cancelled => {
                "yt-dlp metadata lookup timed out".to_string()
            }
            RunError::TooMuchOutput => "yt-dlp metadata output exceeded 8 MiB limit".to_string(),
        })?;
    if !done.status.success() {
        return Err(match last_lines(&done.errors, 3) {
            errors if errors.is_empty() => {
                format!("yt-dlp failed with exit code {:?}", done.status.code())
            }
            errors => errors,
        });
    }
    parse(&done.stdout, url)
}
