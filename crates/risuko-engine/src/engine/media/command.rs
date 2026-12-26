use std::path::{Path, PathBuf};

use serde_json::{Map, Value};
use tokio::process::Command;

use super::is_youtube_uri;
use super::process::hidden_command;
use crate::engine::options::{json_bool, json_u64};
use crate::engine::speed_limiter::parse_speed_limit;

const DEFAULT_OUTPUT: &str = "%(title)s [%(id)s].%(ext)s";

// A working folder of our own: yt-dlp reads yt-dlp.conf from the folder it runs in
pub(super) struct WorkDir(PathBuf);

impl WorkDir {
    fn create() -> std::io::Result<Self> {
        let suffix = risuko_util::format_uuid_v4_simple(rand::random());
        let path = std::env::temp_dir().join(format!("risuko-ytdlp-{suffix}"));
        std::fs::create_dir(&path)?;
        Ok(Self(path))
    }

    // A page title can put any line into yt-dlp's output, so our own lines carry this random name
    pub fn mark(&self) -> String {
        let name = self.0.file_name().unwrap_or_default();
        format!("__{}__", name.to_string_lossy())
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn text<'a>(options: &'a Map<String, Value>, key: &str) -> Option<&'a str> {
    options
        .get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn base(url: &str, options: &Map<String, Value>) -> Result<(Command, WorkDir), String> {
    let home = WorkDir::create()
        .map_err(|e| format!("failed to create a working folder for yt-dlp: {e}"))?;
    let mut command = hidden_command("yt-dlp");
    command.current_dir(&home.0);
    // piped output is otherwise written in the legacy code page on Windows
    command.args(["--encoding", "utf-8"]);
    if is_youtube_uri(url) {
        command.args(["--extractor-args", "youtube:player_client=web,default"]);
    }
    network(&mut command, url, options)?;
    Ok((command, home))
}

fn network(command: &mut Command, url: &str, options: &Map<String, Value>) -> Result<(), String> {
    if let Some(proxy) = text(options, "all-proxy").or_else(|| text(options, "proxy")) {
        risuko_http::Proxy::all(proxy).map_err(|e| format!("Invalid configured proxy: {e}"))?;
        let bypass = risuko_http::NoProxy::parse(text(options, "no-proxy").unwrap_or_default());
        if !risuko_http::Url::parse(url).is_ok_and(|url| bypass.matches_url(&url)) {
            command.args(["--proxy", proxy]);
        }
    }
    if let Some(user_agent) = text(options, "user-agent") {
        command.args(["--user-agent", user_agent]);
    }
    if let Some(referer) = text(options, "referer") {
        command.args(["--referer", referer]);
    }
    if let Some(file) = text(options, "cookies") {
        command.args(["--cookies", file]);
    } else if let Some(cookie) = text(options, "cookie") {
        command.arg("--add-header").arg(format!("Cookie: {cookie}"));
    }
    Ok(())
}

fn with_url(mut command: Command, url: &str) -> Command {
    // after this the link can never be read as an option
    command.arg("--").arg(url);
    command
}

pub(super) fn info(url: &str, options: &Map<String, Value>) -> Result<(Command, WorkDir), String> {
    let (mut command, home) = base(url, options)?;
    command.args(["--dump-json", "--no-playlist", "--flat-playlist"]);
    Ok((with_url(command, url), home))
}

pub(super) struct Download<'a> {
    pub url: &'a str,
    pub dir: &'a str,
    pub out: &'a str,
    pub options: &'a Map<String, Value>,
    pub version: &'a str,
    pub has_ffmpeg: bool,
    pub global_rate_limit: u64,
}

pub(super) fn download(job: &Download) -> Result<(Command, WorkDir), String> {
    let options = job.options;
    let (mut command, home) = base(job.url, options)?;
    let mark = home.mark();
    command.args(["--newline", "--no-color", "--progress", "--no-playlist"]);
    command
        .arg("--print")
        .arg(format!("before_dl:{mark}DEST%(filename)s"));
    command
        .arg("--print")
        .arg(format!("after_move:{mark}PATH%(filepath)s"));
    command.arg("--progress-template").arg(format!(
        "download:{mark}PROG%(progress.downloaded_bytes)s %(progress.total_bytes,progress.total_bytes_estimate)s %(progress.speed)s"
    ));

    if job.has_ffmpeg {
        let merged = text(options, "media-merge-format")
            .or_else(|| text(options, "youtube-merge-format"))
            .unwrap_or("mp4");
        command.args(["--merge-output-format", merged]);
    }
    let format = ["media-format", "youtube-format", "yt-format"]
        .iter()
        .find_map(|key| options.get(*key))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|format| !format.is_empty());
    if let Some(format) = format {
        command.args(["--format", format]);
    } else if !job.has_ffmpeg {
        command.args(["--format", "best[ext=mp4]/best[ext=webm]/best/b"]);
    }

    let task_limit = options
        .get("max-download-limit")
        .map_or(0, parse_speed_limit);
    let limit = [task_limit, job.global_rate_limit]
        .into_iter()
        .filter(|limit| *limit > 0)
        .min();
    if let Some(limit) = limit {
        command.arg("--limit-rate").arg(limit.to_string());
    }

    let is_untrusted = options
        .get("risuko-rpc-untrusted")
        .and_then(json_bool)
        .unwrap_or(false);
    let out = if is_untrusted && !job.out.trim().is_empty() {
        job.out.replace('%', "%%")
    } else {
        job.out.to_string()
    };
    command
        .arg("-o")
        .arg(output_template(job.dir, &out, std::env::current_dir)?);

    let fragments = options.get("split").and_then(json_u64).unwrap_or(8);
    command
        .arg("--concurrent-fragments")
        .arg(fragments.clamp(1, 16).to_string());

    if let Some(tries) = options.get("max-tries").and_then(json_u64) {
        let retries = match tries {
            0 => "infinite".to_string(),
            tries => (tries - 1).to_string(),
        };
        command.args(["--retries", &retries, "--fragment-retries", &retries]);
    }

    // versions before these exit on the unknown option
    if job.version >= "2023.06.21" {
        // --print would otherwise hide the lines that report a skipped part
        command.arg("--no-quiet");
    }
    if job.version >= "2022.06.22" {
        // without a pause the retries run out within a second of losing the network,
        // and the fragment one is also paid for every fragment the server no longer has
        command.args(["--retry-sleep", "http:linear=1:10"]);
        command.args(["--retry-sleep", "fragment:linear=0.5:2"]);
    }
    Ok((with_url(command, job.url), home))
}

fn expands_to_absolute(path: &str) -> bool {
    Path::new(path).is_absolute()
        || path
            .strip_prefix('~')
            .is_some_and(|rest| rest.chars().next().is_none_or(std::path::is_separator))
}

fn output_template(
    dir: &str,
    out: &str,
    cwd: impl FnOnce() -> std::io::Result<PathBuf>,
) -> Result<String, String> {
    let template = if out.trim().is_empty() {
        DEFAULT_OUTPUT
    } else {
        out
    };
    if expands_to_absolute(template) {
        return Ok(template.to_string());
    }
    let dir = dir.trim();
    let folder = if expands_to_absolute(dir) {
        PathBuf::from(dir)
    } else {
        cwd()
            .map_err(|e| format!("failed to resolve the download folder: {e}"))?
            .join(dir)
    };
    let folder = folder.to_string_lossy().replace('%', "%%");
    Ok(Path::new(&folder)
        .join(template)
        .to_string_lossy()
        .into_owned())
}

#[cfg(test)]
mod tests;
