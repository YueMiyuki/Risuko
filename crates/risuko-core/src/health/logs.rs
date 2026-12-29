use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::json;

use super::{look, HealthCheck, HealthFix};
use crate::i18n::I18n;
use crate::logging::{is_valid_log_filename, scan_log_line};
use crate::utils::format::bytes_to_size;

const TAIL_BYTES: u64 = 1024 * 1024;
const LIMIT: Duration = Duration::from_secs(10);

pub(super) async fn checks(log_dir: &Path, t: &I18n) -> Vec<HealthCheck> {
    const ID: &str = "log-dir";
    let words = t.clone();
    let found = look(log_dir, LIMIT, move |dir| inspect(dir, &words)).await;
    found.unwrap_or_else(|| {
        let silent = t.t("health.results.log-folder-silent");
        vec![HealthCheck::warn(ID, silent, None)]
    })
}

fn inspect(dir: &Path, t: &I18n) -> Vec<HealthCheck> {
    const ID: &str = "log-dir";
    let path = dir.to_string_lossy();
    let path = [("path", path.as_ref())];
    if !dir.exists() {
        let message = t.t_args("health.results.log-folder-missing", &path);
        return vec![HealthCheck::warn(ID, message, None)];
    }
    let found = HealthCheck::ok(ID, t.t_args("health.results.log-folder", &path));
    let newest = newest_log(dir).map_or_else(
        || HealthCheck::skipped("log-file", t.t("health.logs-no-files")),
        |path| log_file(&path, t),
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

fn log_file(path: &Path, t: &I18n) -> HealthCheck {
    const ID: &str = "log-file";
    let size = std::fs::metadata(path).map_or(0, |m| m.len());
    let (errors, warnings) = count_levels(path).unwrap_or_default();
    let message = t.t_args(
        "health.results.log-file",
        &[
            (
                "file",
                &path.file_name().unwrap_or_default().to_string_lossy(),
            ),
            ("size", &bytes_to_size(size)),
            ("errors", &errors.to_string()),
            ("warnings", &warnings.to_string()),
        ],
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
