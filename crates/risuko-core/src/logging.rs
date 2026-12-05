use std::collections::HashSet;
use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

use risuko_engine::config::ConfigManager;
use serde::Serialize;

const MAX_LOG_FILES: usize = 60;
const MAX_LOG_READ_BYTES: u64 = 2 * 1024 * 1024;
const MAX_LOG_READ_LINES: usize = 5_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogFileSummary {
    pub name: String,
    pub size: u64,
    pub modified_ms: u64,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogEntry {
    pub line: usize,
    pub timestamp: Option<String>,
    pub level: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogReadResult {
    pub name: String,
    pub total_size: u64,
    pub truncated: bool,
    pub entries: Vec<LogEntry>,
}

pub fn resolve_log_dir(config: &ConfigManager, default_log_dir: &Path) -> PathBuf {
    let override_value = config
        .get_user_config()
        .get("log-dir-override")
        .and_then(|v| v.as_str())
        .map(|s| s.trim().to_string())
        .unwrap_or_default();
    if override_value.is_empty() {
        return default_log_dir.to_path_buf();
    }
    let candidate = PathBuf::from(&override_value);
    if !candidate.is_absolute() {
        return default_log_dir.to_path_buf();
    }
    if std::fs::create_dir_all(&candidate).is_err() {
        return default_log_dir.to_path_buf();
    }
    let probe = candidate.join(".risuko-log-write-test");
    if OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(false)
        .open(&probe)
        .is_err()
    {
        return default_log_dir.to_path_buf();
    }
    let _ = std::fs::remove_file(probe);
    candidate
}

pub fn log_filter(level: &str) -> &str {
    match level {
        "verbose" => "debug",
        "silly" => "trace",
        "error" | "warn" | "info" | "debug" | "trace" => level,
        _ => "warn",
    }
}

pub fn init_logging(
    config: &ConfigManager,
    default_log_dir: &Path,
) -> (PathBuf, Option<tracing_appender::non_blocking::WorkerGuard>) {
    let log_dir = resolve_log_dir(config, default_log_dir);
    let _ = std::fs::create_dir_all(&log_dir);
    let level = config
        .get_user_config()
        .get("log-level")
        .and_then(|v| v.as_str())
        .map(log_filter)
        .unwrap_or("warn");

    let appender = tracing_appender::rolling::RollingFileAppender::builder()
        .rotation(tracing_appender::rolling::Rotation::DAILY)
        .filename_prefix("risuko")
        .filename_suffix("log")
        .max_log_files(14)
        .build(&log_dir);

    match appender {
        Ok(file_appender) => {
            use tracing_subscriber::filter::{LevelFilter, Targets};
            use tracing_subscriber::layer::SubscriberExt;
            use tracing_subscriber::util::SubscriberInitExt;

            let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);
            let spec = std::env::var("RUST_LOG").unwrap_or_else(|_| level.to_string());
            let filter: Targets = spec
                .parse()
                .unwrap_or_else(|_| Targets::new().with_default(LevelFilter::WARN));
            let _ = tracing_subscriber::registry()
                .with(filter)
                .with(
                    tracing_subscriber::fmt::layer()
                        .with_ansi(false)
                        .with_writer(non_blocking),
                )
                .try_init();
            (log_dir, Some(guard))
        }
        Err(_) => (log_dir, None),
    }
}

pub fn is_valid_log_filename(name: &str) -> bool {
    if name.is_empty() || name.contains(['/', '\\', '\0']) || name.contains("..") {
        return false;
    }
    if let Some(rest) = name.strip_prefix("risuko.") {
        if let Some(date) = rest.strip_suffix(".log") {
            return is_iso_date(date);
        }
        if let Some(date) = rest.strip_prefix("log.") {
            return is_iso_date(date);
        }
    }
    name == "risuko.log"
}

fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 10
        && b[4] == b'-'
        && b[7] == b'-'
        && b.iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
}

fn open_log_nofollow(path: &Path) -> Result<File, String> {
    let mut opts = OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        opts.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("Failed to open log file: {e}"))?;
    let meta = file.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() {
        return Err("Log target is not a regular file".to_string());
    }
    #[cfg(windows)]
    {
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err("Log target is a reparse point".to_string());
        }
    }
    Ok(file)
}

pub fn list_log_files(log_dir: &Path) -> Result<Vec<LogFileSummary>, String> {
    let read_dir = match std::fs::read_dir(log_dir) {
        Ok(rd) => rd,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let mut out = Vec::new();
    for entry in read_dir.flatten() {
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if !is_valid_log_filename(&name) {
            continue;
        }
        let Ok(meta) = std::fs::symlink_metadata(entry.path()) else {
            continue;
        };
        if !meta.file_type().is_file() {
            continue;
        }
        let modified_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        out.push(LogFileSummary {
            name,
            size: meta.len(),
            modified_ms,
        });
    }
    out.sort_by(|a, b| {
        b.modified_ms
            .cmp(&a.modified_ms)
            .then_with(|| b.name.cmp(&a.name))
    });
    out.truncate(MAX_LOG_FILES);
    Ok(out)
}

pub fn read_log_file(
    log_dir: &Path,
    name: &str,
    levels: Option<&[String]>,
    query: Option<&str>,
) -> Result<LogReadResult, String> {
    if !is_valid_log_filename(name) {
        return Err("Invalid log filename".to_string());
    }
    let path = log_dir.join(name);
    let mut file = open_log_nofollow(&path)?;
    let total_size = file.metadata().map_err(|e| e.to_string())?.len();
    let mut truncated = false;
    if total_size > MAX_LOG_READ_BYTES {
        file.seek(SeekFrom::Start(total_size - MAX_LOG_READ_BYTES))
            .map_err(|e| e.to_string())?;
        truncated = true;
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&buf);

    let level_filter: Option<HashSet<String>> = levels.and_then(|list| {
        let set: HashSet<String> = list
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty() && s != "all")
            .collect();
        if set.is_empty() {
            None
        } else {
            Some(set)
        }
    });
    let query_lower = query
        .map(|q| q.trim().to_ascii_lowercase())
        .filter(|q| !q.is_empty());

    let mut lines: Vec<&str> = text.lines().collect();
    if truncated && !lines.is_empty() {
        lines.remove(0);
    }
    if lines.len() > MAX_LOG_READ_LINES {
        let drop = lines.len() - MAX_LOG_READ_LINES;
        lines.drain(..drop);
        truncated = true;
    }

    let mut entries = Vec::new();
    for (idx, raw) in lines.into_iter().enumerate() {
        let (timestamp, level, message) = parse_log_line(raw);
        if let Some(ref allowed) = level_filter {
            if !allowed.contains(&level) {
                continue;
            }
        }
        if let Some(ref q) = query_lower {
            if !raw.to_ascii_lowercase().contains(q) {
                continue;
            }
        }
        entries.push(LogEntry {
            line: idx + 1,
            timestamp,
            level,
            message,
        });
    }

    Ok(LogReadResult {
        name: name.to_string(),
        total_size,
        truncated,
        entries,
    })
}

fn parse_log_line(raw: &str) -> (Option<String>, String, String) {
    let trimmed = raw.trim_start();
    let mut parts = trimmed.splitn(3, ' ');
    let first = parts.next().unwrap_or_default();
    let second = parts.next().unwrap_or_default();
    let rest = parts.next().unwrap_or_default();
    let second_lower = second.trim().to_ascii_lowercase();
    if first.len() >= 19
        && first.as_bytes().get(4) == Some(&b'-')
        && matches!(
            second_lower.as_str(),
            "error" | "warn" | "info" | "debug" | "trace"
        )
    {
        return (
            Some(first.to_string()),
            second_lower,
            rest.trim_start().to_string(),
        );
    }
    let lower = trimmed.to_ascii_lowercase();
    let level = if lower.contains(" error ") || lower.starts_with("error") {
        "error"
    } else if lower.contains(" warn ") || lower.starts_with("warn") {
        "warn"
    } else if lower.contains(" debug ") || lower.starts_with("debug") {
        "debug"
    } else if lower.contains(" trace ") || lower.starts_with("trace") {
        "trace"
    } else {
        "info"
    };
    (None, level.to_string(), raw.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_daily_log_names() {
        assert!(is_valid_log_filename("risuko.2026-12-04.log"));
        assert!(is_valid_log_filename("risuko.log.2026-12-04"));
        assert!(is_valid_log_filename("risuko.log"));
        assert!(!is_valid_log_filename("../risuko.2026-12-04.log"));
        assert!(!is_valid_log_filename("other.log"));
    }

    #[test]
    fn lists_and_reads_filtered_log_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("risuko.2026-12-04.log");
        std::fs::write(
            &path,
            "2026-12-04T10:00:00Z INFO engine started\n2026-12-04T10:01:00Z ERROR disk full\n",
        )
        .unwrap();
        let files = list_log_files(dir.path()).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "risuko.2026-12-04.log");

        let only_errors = read_log_file(
            dir.path(),
            "risuko.2026-12-04.log",
            Some(&["error".to_string()]),
            Some("disk"),
        )
        .unwrap();
        assert_eq!(only_errors.entries.len(), 1);
        assert_eq!(only_errors.entries[0].level, "error");
        assert_eq!(only_errors.entries[0].message, "disk full");
    }
}
