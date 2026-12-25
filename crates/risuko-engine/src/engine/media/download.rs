use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::io::{AsyncBufReadExt, AsyncRead, BufReader};

use super::command::{self, Download};
use super::process::{last_lines, tail, ProcessTree, ERROR_TAIL_BYTES};
use super::{find_ffmpeg, is_http_media_url, yt_dlp_version};
use crate::engine::job::{Job, Progress};

#[derive(Default)]
pub struct MediaReport {
    pub destination: risuko_util::sync::Mutex<String>,
    pub missing_parts: AtomicBool,
}

#[derive(Debug, PartialEq, Eq)]
enum Line<'a> {
    Destination(&'a str),
    Finished(&'a str),
    Progress {
        done: Option<u64>,
        total: Option<u64>,
        speed: Option<u64>,
    },
    SkippedPart,
    Other,
}

fn number(text: Option<&str>) -> Option<u64> {
    text?.parse::<f64>().ok().map(|value| value.max(0.0) as u64)
}

fn is_skipped_part(line: &str) -> bool {
    line.strip_prefix("[download] ")
        .and_then(|rest| rest.strip_suffix(" ..."))
        .and_then(|rest| rest.rsplit_once("Skipping fragment "))
        .is_some_and(|(reason, index)| {
            (reason.is_empty() || reason.ends_with("; "))
                && !index.is_empty()
                && index.bytes().all(|b| b.is_ascii_digit())
        })
}

fn parse<'a>(line: &'a str, mark: &str) -> Line<'a> {
    let line = line.trim();
    let Some(ours) = line.strip_prefix(mark) else {
        return match is_skipped_part(line) {
            true => Line::SkippedPart,
            false => Line::Other,
        };
    };
    if let Some(path) = ours.strip_prefix("DEST").map(str::trim) {
        if !path.is_empty() {
            return Line::Destination(path);
        }
    } else if let Some(path) = ours.strip_prefix("PATH").map(str::trim) {
        if !path.is_empty() {
            return Line::Finished(path);
        }
    } else if let Some(numbers) = ours.strip_prefix("PROG") {
        let mut numbers = numbers.split_ascii_whitespace();
        return Line::Progress {
            done: number(numbers.next()),
            total: number(numbers.next()),
            speed: number(numbers.next()),
        };
    }
    Line::Other
}

// yt-dlp counts video and audio separately, so finished stages are added up
#[derive(Default)]
struct Stages {
    before: u64,
    total: u64,
    done: u64,
}

impl Stages {
    fn show(&mut self, done: u64, total: Option<u64>, progress: &Progress) {
        if done < self.done && self.done > 64 * 1024 {
            self.before += self.total.max(self.done);
        }
        self.done = done;
        if let Some(total) = total {
            self.total = total;
            progress.total.store(self.before + total, Ordering::Relaxed);
        }
        progress
            .completed
            .store(self.before + done, Ordering::Relaxed);
        progress.connections.store(1, Ordering::Relaxed);
    }
}

async fn follow(
    output: Option<impl AsyncRead + Unpin>,
    mark: &str,
    progress: &Progress,
    report: &MediaReport,
) -> Result<Option<PathBuf>, String> {
    let output = output.ok_or("failed to capture yt-dlp output")?;
    let mut lines = BufReader::new(output).split(b'\n');
    let mut stages = Stages::default();
    let mut file = None;
    while let Some(line) = lines
        .next_segment()
        .await
        .map_err(|e| format!("failed reading yt-dlp output: {e}"))?
    {
        match parse(&String::from_utf8_lossy(&line), mark) {
            Line::Destination(path) => {
                file = Some(PathBuf::from(path));
                *report.destination.lock() = path.to_string();
            }
            Line::Finished(path) => file = Some(PathBuf::from(path)),
            Line::Progress { done, total, speed } => {
                if let Some(done) = done {
                    stages.show(done, total, progress);
                }
                if let Some(speed) = speed {
                    progress.speed.store(speed, Ordering::Relaxed);
                }
            }
            Line::SkippedPart => {
                tracing::warn!("yt-dlp left out a part");
                report.missing_parts.store(true, Ordering::Relaxed);
            }
            Line::Other => {}
        }
    }
    Ok(file)
}

pub async fn run_media_download(job: &Job, report: &MediaReport) -> Result<PathBuf, String> {
    let url = job.uri();
    if !is_http_media_url(url) {
        return Err("Media URL must use http or https".to_string());
    }
    let (mut command, home) = command::download(&Download {
        url,
        dir: &job.dir,
        out: &job.out,
        options: job.options(),
        version: yt_dlp_version().await?,
        has_ffmpeg: find_ffmpeg().await.is_some(),
        global_rate_limit: job.throttle.global().limit_bps(),
    })?;
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut tree =
        ProcessTree::spawn(&mut command).map_err(|e| format!("failed to start yt-dlp: {e}"))?;
    let (stdout, stderr) = tree.pipes();

    let mark = home.mark();
    let work = async {
        let (file, errors) = tokio::join!(
            follow(stdout, &mark, &job.progress, report),
            tail(stderr, ERROR_TAIL_BYTES)
        );
        let file = file?;
        let status = tree
            .wait()
            .await
            .map_err(|e| format!("failed waiting for yt-dlp: {e}"))?;
        if status.success() {
            return Ok(file);
        }
        match last_lines(&errors, 5) {
            errors if errors.is_empty() => {
                Err(format!("yt-dlp failed with exit code {:?}", status.code()))
            }
            errors => Err(errors),
        }
    };
    let ended = tokio::select! {
        ended = work => Some(ended),
        () = job.cancel.cancelled() => None,
    };
    let file = match ended {
        Some(Ok(file)) => file,
        Some(Err(error)) => {
            tree.kill().await;
            return Err(error);
        }
        None => {
            tree.kill().await;
            return Err("cancelled".to_string());
        }
    };

    let progress = &job.progress;
    let total = progress.total.load(Ordering::Relaxed);
    if total > 0 {
        progress.completed.store(total, Ordering::Relaxed);
    }
    progress.speed.store(0, Ordering::Relaxed);

    let file = file.or_else(|| (!job.out.trim().is_empty()).then(|| PathBuf::from(&job.out)));
    let dir = Path::new(&job.dir);
    Ok(match file {
        Some(file) if file.is_absolute() || job.dir.trim().is_empty() => file,
        Some(file) => dir.join(file),
        None => dir.to_path_buf(),
    })
}

#[cfg(test)]
mod tests;
