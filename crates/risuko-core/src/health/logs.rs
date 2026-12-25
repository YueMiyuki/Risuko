use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;

use super::{blocking, HealthCheck, HealthFix};
use crate::logging::{is_valid_log_filename, scan_log_line};
use crate::utils::format::bytes_to_size;

const TAIL_BYTES: u64 = 1024 * 1024;
const LIMIT: Duration = Duration::from_secs(10);

pub(super) async fn checks(log_dir: &Path) -> Vec<HealthCheck> {
    let dir = log_dir.to_path_buf();
    blocking(LIMIT, move || inspect(&dir))
        .await
        .unwrap_or_else(|| vec![HealthCheck::unanswered("log-dir", "The log folder")])
}

fn inspect(dir: &Path) -> Vec<HealthCheck> {
    if !dir.exists() {
        let message = format!("Log directory missing: {}", dir.display());
        return vec![HealthCheck::warn("log-dir", message, None)];
    }
    let found = HealthCheck::ok("log-dir", format!("Log directory: {}", dir.display()));
    let newest = newest_log(dir).map_or_else(
        || HealthCheck::skipped("log-file", "No log files yet"),
        |path| log_file(&path),
    );
    vec![found, newest]
}

fn newest_log(dir: &Path) -> Option<PathBuf> {
    std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .filter(|entry| {
            is_valid_log_filename(&entry.file_name().to_string_lossy())
                && entry.file_type().is_ok_and(|kind| kind.is_file())
        })
        .filter_map(|entry| Some((entry.metadata().ok()?.modified().ok()?, entry.path())))
        .max()
        .map(|(_, path)| path)
}

// Errors and warnings in the last part of the file
fn count_levels(path: &Path) -> std::io::Result<(usize, usize)> {
    let mut file = std::fs::File::open(path)?;
    let start = file.metadata()?.len().saturating_sub(TAIL_BYTES);
    file.seek(SeekFrom::Start(start))?;
    let mut tail = Vec::new();
    file.take(TAIL_BYTES).read_to_end(&mut tail)?;
    let (mut errors, mut warnings) = (0, 0);
    for line in String::from_utf8_lossy(&tail).lines() {
        match scan_log_line(line).1 {
            "error" => errors += 1,
            "warn" => warnings += 1,
            _ => {}
        }
    }
    Ok((errors, warnings))
}

fn log_file(path: &Path) -> HealthCheck {
    const ID: &str = "log-file";
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    let (errors, warnings) = count_levels(path).unwrap_or_default();
    let message = format!(
        "{} — {} (errors: {errors}, warnings: {warnings})",
        path.file_name().unwrap_or_default().to_string_lossy(),
        bytes_to_size(size)
    );
    let check = if errors > 0 || warnings > 5 {
        HealthCheck::warn(ID, message, Some(HealthFix::open_log_dir()))
    } else {
        HealthCheck::ok(ID, message)
    };
    check.with_details(json!({
        "path": path.to_string_lossy(),
        "sizeBytes": size,
        "errorCount": errors,
        "warnCount": warnings,
    }))
}
