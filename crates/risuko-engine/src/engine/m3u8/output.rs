use std::io::BufReader;
use std::path::{Path, PathBuf};

use tokio_util::sync::CancellationToken;

use crate::engine::media::{self, process};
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
    segments: Vec<PathBuf>,
    dir: &Path,
    name: &str,
    to_mp4: bool,
    cancel: &CancellationToken,
) -> Result<PathBuf, String> {
    let joined = reserve_unique_path(dir, &safe_filename(name, "download"))?;
    if let Err(e) = concatenate(segments, joined.clone(), cancel.clone()).await {
        let _ = tokio::fs::remove_file(&joined).await;
        return Err(e);
    }
    let mut output = joined;
    if to_mp4 {
        match remux(&output, cancel).await {
            Ok(mp4) => {
                let _ = tokio::fs::remove_file(&output).await;
                output = mp4;
            }
            Err(e) if cancel.is_cancelled() => {
                let _ = tokio::fs::remove_file(&output).await;
                return Err(e);
            }
            Err(e) => tracing::warn!("[m3u8] ffmpeg remux failed, keeping .ts output: {e}"),
        }
    }
    // the segments are still on disk, so a paused task keeps no output and joins again on resume
    if let Err(e) = check(cancel) {
        let _ = tokio::fs::remove_file(&output).await;
        return Err(e);
    }
    Ok(output)
}

async fn concatenate(
    segments: Vec<PathBuf>,
    output: PathBuf,
    cancel: CancellationToken,
) -> Result<(), String> {
    let work = move || {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .truncate(true)
            .open(&output)
            .map_err(|e| format!("Failed to create output file: {e}"))?;
        for path in &segments {
            check(&cancel)?;
            let segment = std::fs::File::open(path)
                .map_err(|e| format!("Failed to open segment {}: {e}", path.display()))?;
            let mut segment = BufReader::with_capacity(COPY_BUFFER_BYTES, segment);
            std::io::copy(&mut segment, &mut file)
                .map_err(|e| format!("Failed to write to output: {e}"))?;
        }
        risuko_util::sync_all(&file).map_err(|e| format!("Failed to flush output: {e}"))
    };
    tokio::task::spawn_blocking(work)
        .await
        .map_err(|e| format!("Segment merge task failed: {e}"))?
}

async fn remux(input: &Path, cancel: &CancellationToken) -> Result<PathBuf, String> {
    let ffmpeg = media::find_ffmpeg()
        .await
        .ok_or("ffmpeg is not available in PATH")?;
    let dir = input.parent().ok_or("M3U8 output has no folder")?;
    let name = Path::new(input.file_name().ok_or("M3U8 output has no name")?).with_extension("mp4");
    let output = reserve_unique_path(dir, &name.to_string_lossy())?;

    let mut command = process::hidden_command(ffmpeg);
    command
        .args(["-loglevel", "error", "-i"])
        .arg(input)
        .args(["-c", "copy", "-movflags", "+faststart", "-y"])
        .arg(&output);
    let ran = process::run(command, MAX_FFMPEG_OUTPUT, None, cancel).await;
    let done = match ran {
        Ok(done) if done.status.success() => flush_file(&output)
            .await
            .map_err(|e| format!("the .mp4 could not be flushed: {e}")),
        Ok(done) => Err(format!(
            "ffmpeg remux failed: {}",
            process::last_lines(&done.errors, 5)
        )),
        Err(error) => Err(format!("ffmpeg execution failed: {error:?}")),
    };
    if let Err(e) = done {
        let _ = tokio::fs::remove_file(&output).await;
        return Err(e);
    }
    Ok(output)
}

#[cfg(test)]
mod tests;
