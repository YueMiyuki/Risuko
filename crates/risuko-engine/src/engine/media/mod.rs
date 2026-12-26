mod command;
mod download;
mod info;
pub(crate) mod process;

use std::ffi::OsStr;
use std::process::Output;
use std::time::Duration;

use serde_json::{Map, Value};
use tokio::sync::OnceCell;
use tokio_util::sync::CancellationToken;

pub use download::{run_media_download, MediaReport};
pub use info::{get_media_info, MediaFormat, MediaInfo};
use process::{hidden_command, RunError};

const PROBE_TIMEOUT: Duration = Duration::from_secs(10);
const MAX_PROBE_BYTES: usize = 256 * 1024;

const MEDIA_HOSTS: &[&str] = &[
    "youtube.com",
    "youtu.be",
    "youtube-nocookie.com",
    "twitch.tv",
    "vimeo.com",
    "dailymotion.com",
    "dai.ly",
    "bilibili.com",
    "b23.tv",
    "nicovideo.jp",
    "tiktok.com",
    "twitter.com",
    "x.com",
    "instagram.com",
    "facebook.com",
    "fb.watch",
    "reddit.com",
    "redd.it",
    "soundcloud.com",
    "bandcamp.com",
    "streamable.com",
    "rumble.com",
    "odysee.com",
    "bitchute.com",
    "ted.com",
    "vk.com",
];

fn web_host(uri: &str) -> Option<String> {
    let url = url::Url::parse(uri.trim()).ok()?;
    matches!(url.scheme(), "http" | "https").then(|| url.host_str().map(str::to_ascii_lowercase))?
}

fn is_on(host: &str, sites: &[&str]) -> bool {
    sites.iter().any(|site| {
        host.strip_suffix(site)
            .is_some_and(|front| front.is_empty() || front.ends_with('.'))
    })
}

pub fn is_youtube_uri(uri: &str) -> bool {
    web_host(uri).is_some_and(|host| {
        is_on(&host, &["youtube.com", "youtube-nocookie.com"]) || host == "youtu.be"
    })
}

pub fn is_media_uri(uri: &str) -> bool {
    web_host(uri).is_some_and(|host| is_on(&host, MEDIA_HOSTS))
}

pub fn is_http_media_url(uri: &str) -> bool {
    web_host(uri).is_some()
}

pub fn is_force_ytdlp(options: &Map<String, Value>) -> bool {
    options
        .get("force-ytdlp")
        .and_then(crate::engine::options::json_bool)
        .unwrap_or(false)
}

pub async fn probe_output(program: impl AsRef<OsStr>, arg: &str) -> std::io::Result<Output> {
    let mut command = hidden_command(program);
    command.arg(arg);
    let never = CancellationToken::new();
    match process::run(command, MAX_PROBE_BYTES, Some(PROBE_TIMEOUT), &never).await {
        Ok(done) => Ok(Output {
            status: done.status,
            stdout: done.stdout,
            stderr: done.errors,
        }),
        Err(RunError::Io(error)) => Err(error),
        Err(RunError::TimedOut | RunError::Cancelled) => Err(std::io::ErrorKind::TimedOut.into()),
        Err(RunError::TooMuchOutput) => Err(std::io::ErrorKind::InvalidData.into()),
    }
}

async fn yt_dlp_version() -> Result<&'static str, String> {
    static VERSION: OnceCell<String> = OnceCell::const_new();
    let version = VERSION.get_or_try_init(|| async {
        let output = probe_output("yt-dlp", "--version")
            .await
            .map_err(|e| format!("yt-dlp is not available in PATH: {e}"))?;
        if !output.status.success() {
            return Err("yt-dlp is not available in PATH".to_string());
        }
        Ok(String::from_utf8_lossy(&output.stdout).trim().to_string())
    });
    version.await.map(String::as_str)
}

pub async fn find_ffmpeg() -> Option<std::path::PathBuf> {
    static FOUND: OnceCell<()> = OnceCell::const_new();
    let found = FOUND.get_or_try_init(|| async {
        match probe_output("ffmpeg", "-version").await {
            Ok(output) if output.status.success() => Ok(()),
            _ => Err(()),
        }
    });
    found.await.is_ok().then(|| "ffmpeg".into())
}

#[cfg(test)]
mod tests;
