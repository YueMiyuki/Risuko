use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};

use tokio_util::sync::CancellationToken;

use super::{join, Staged};
use crate::engine::media;
use crate::engine::media::process::{self, RunError};
use crate::engine::util::{flush_file, reserve_unique_path, safe_filename};

const COPY_BUFFER_BYTES: usize = 2 * 1024 * 1024;
const MAX_FFMPEG_OUTPUT: usize = 64 * 1024;

pub(crate) fn default_name(uri: &str) -> String {
    let path = uri.split(['?', '#']).next().unwrap_or(uri);
    let name = path.rsplit('/').next().unwrap_or_default();
    let stem = name
        .strip_suffix(".m3u8")
        .or_else(|| name.strip_suffix(".m3u"))
        .unwrap_or(name);
    if name.is_empty() {
        "download.ts".to_string()
    } else {
        format!("{stem}.ts")
    }
}

fn check(cancel: &CancellationToken) -> Result<(), String> {
    match cancel.is_cancelled() {
        true => Err("cancelled".to_string()),
        false => Ok(()),
    }
}

pub(super) async fn assemble(
    staged: &Staged,
    dir: &Path,
    to_mp4: bool,
    cancel: &CancellationToken,
) -> Result<PathBuf, String> {
    let name = PathBuf::from(safe_filename(&staged.name, "download"));
    let mp4 = name.with_extension("mp4");
    // the segments go to a file of their own, or the .mp4 would have to be called .1.mp4
    let ts = match to_mp4 && name == mp4 {
        true => name.with_extension("ts"),
        false => name,
    };
    let join = async |output: &Path| join_segments(staged, output, cancel).await;
    let joined = made(dir, &ts.to_string_lossy(), join).await?;
    let output = if to_mp4 {
        let convert = async |output: &Path| convert_to_mp4(&joined, output, cancel).await;
        match made(dir, &mp4.to_string_lossy(), convert).await {
            Ok(mp4) => {
                let _ = tokio::fs::remove_file(&joined).await;
                mp4
            }
            Err(e) => {
                if !cancel.is_cancelled() {
                    tracing::warn!("[m3u8] No .mp4 could be made, keeping .ts output: {e}");
                }
                joined
            }
        }
    } else {
        joined
    };
    // the segments are still on disk, so a paused task keeps no output and joins again on resume
    if let Err(e) = check(cancel) {
        let _ = tokio::fs::remove_file(&output).await;
        return Err(e);
    }
    Ok(output)
}

// Takes a free name and gives it back when nothing whole could be put there
async fn made(
    dir: &Path,
    name: &str,
    fill: impl AsyncFnOnce(&Path) -> Result<(), String>,
) -> Result<PathBuf, String> {
    let output = reserve_unique_path(dir, name)?;
    let filled = match fill(&output).await {
        Ok(()) => flush_file(&output)
            .await
            .map_err(|e| format!("Failed to flush output: {e}")),
        Err(e) => Err(e),
    };
    if let Err(e) = filled {
        let _ = tokio::fs::remove_file(&output).await;
        return Err(e);
    }
    Ok(output)
}

async fn join_segments(
    staged: &Staged,
    output: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let (video, audio) = (staged.video.clone(), staged.audio.clone());
    let (output, cancel) = (output.to_path_buf(), cancel.clone());
    let work = move || {
        let output =
            File::create(&output).map_err(|e| format!("Failed to create output file: {e}"))?;
        if audio.is_empty() {
            return concatenate(&video, output, &cancel);
        }
        let failed = |e| format!("Failed to join picture and sound: {e}");
        match join::first_picture(&video).map_err(failed)? {
            Some(start) => join::tracks(&video, &audio, start, output, &cancel).map_err(failed)?,
            None => concatenate(&audio, output, &cancel)?,
        }
        check(&cancel)
    };
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| format!("Segment merge task failed: {e}"))?
}

fn concatenate(
    segments: &[PathBuf],
    mut output: File,
    cancel: &CancellationToken,
) -> Result<(), String> {
    for path in segments {
        check(cancel)?;
        let segment = File::open(path)
            .map_err(|e| format!("Failed to open segment {}: {e}", path.display()))?;
        let mut segment = BufReader::with_capacity(COPY_BUFFER_BYTES, segment);
        std::io::copy(&mut segment, &mut output)
            .map_err(|e| format!("Failed to write to output: {e}"))?;
    }
    Ok(())
}

async fn convert_to_mp4(
    input: &Path,
    output: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let program = media::find_ffmpeg()
        .await
        .ok_or("ffmpeg is not available in PATH")?;
    let mut command = process::hidden_command(program);
    command.args(["-loglevel", "error", "-i"]).arg(input);
    command.args(["-c", "copy", "-movflags", "+faststart", "-f", "mp4", "-y"]);
    command.arg(output);
    match process::run(command, MAX_FFMPEG_OUTPUT, None, cancel).await {
        Ok(done) if done.status.success() => Ok(()),
        Ok(done) => Err(format!(
            "ffmpeg failed: {}",
            process::last_lines(&done.errors, 5)
        )),
        Err(RunError::Cancelled) => Err("cancelled".to_string()),
        Err(error) => Err(format!("ffmpeg could not run: {error:?}")),
    }
}

#[cfg(test)]
mod tests;
