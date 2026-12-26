use std::io::BufReader;
use std::path::{Path, PathBuf};

use tokio_util::sync::CancellationToken;

use super::Staged;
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
    let name = safe_filename(&staged.name, "download");
    let mp4_name = Path::new(&name).with_extension("mp4");
    let mp4_name = mp4_name.to_string_lossy();
    let output = if staged.audio.is_empty() {
        let join = async |output: &Path| concatenate(&staged.video, output, cancel).await;
        let joined = made(dir, &name, join).await?;
        let convert = async |output: &Path| ffmpeg(&[&joined], output, true, cancel).await;
        match to_mp4 {
            true => match made(dir, &mp4_name, convert).await {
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
            },
            false => joined,
        }
    } else {
        let name = if to_mp4 { &mp4_name } else { name.as_str() };
        let join = async |output: &Path| join_tracks(staged, output, to_mp4, cancel).await;
        made(dir, name, join).await?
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

// ffmpeg reads one file per track, and these lie next to the segments until it is done
async fn join_tracks(
    staged: &Staged,
    output: &Path,
    to_mp4: bool,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let [video, audio] = ["video", "audio"].map(|track| staged.folder.join(track));
    let work = async {
        concatenate(&staged.video, &video, cancel).await?;
        concatenate(&staged.audio, &audio, cancel).await?;
        ffmpeg(&[&video, &audio], output, to_mp4, cancel).await
    };
    let done = work.await;
    for track in [&video, &audio] {
        let _ = tokio::fs::remove_file(track).await;
    }
    done
}

async fn concatenate(
    segments: &[PathBuf],
    output: &Path,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let (segments, output, cancel) = (segments.to_vec(), output.to_path_buf(), cancel.clone());
    let work = move || {
        let mut file = std::fs::File::create(&output)
            .map_err(|e| format!("Failed to create output file: {e}"))?;
        for path in &segments {
            check(&cancel)?;
            let segment = std::fs::File::open(path)
                .map_err(|e| format!("Failed to open segment {}: {e}", path.display()))?;
            let mut segment = BufReader::with_capacity(COPY_BUFFER_BYTES, segment);
            std::io::copy(&mut segment, &mut file)
                .map_err(|e| format!("Failed to write to output: {e}"))?;
        }
        Ok(())
    };
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| format!("Segment merge task failed: {e}"))?
}

async fn ffmpeg(
    inputs: &[&Path],
    output: &Path,
    to_mp4: bool,
    cancel: &CancellationToken,
) -> Result<(), String> {
    let program = media::find_ffmpeg()
        .await
        .ok_or("ffmpeg is not available in PATH")?;
    let mut command = process::hidden_command(program);
    command.args(["-loglevel", "error"]);
    for input in inputs {
        command.arg("-i").arg(input);
    }
    if inputs.len() > 1 {
        command.args(["-map", "0:v?", "-map", "1:a"]);
    }
    command.args(["-c", "copy"]);
    if to_mp4 {
        command.args(["-movflags", "+faststart", "-f", "mp4"]);
    } else {
        command.args(["-f", "mpegts"]);
    }
    command.arg("-y").arg(output);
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
