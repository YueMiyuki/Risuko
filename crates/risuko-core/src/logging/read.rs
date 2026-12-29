use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom};
use std::path::Path;
use std::time::UNIX_EPOCH;

#[cfg(unix)]
use std::os::unix::fs::OpenOptionsExt;
#[cfg(windows)]
use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
#[cfg(windows)]
use windows_sys::Win32::Storage::FileSystem::{
    FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_OPEN_REPARSE_POINT,
};

use serde::Serialize;

use super::lines::{normalize_level, parse_log_line};
use super::names::{extract_log_date, is_valid_log_filename};

const MAX_LISTED_FILES: usize = 60;
const MAX_READ_BYTES: u64 = 2 * 1024 * 1024;
const MAX_READ_LINES: usize = 5_000;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogFileSummary {
    pub name: String,
    pub date: String,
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
    pub raw: String,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LogReadResult {
    pub name: String,
    pub total_size: u64,
    pub bytes_read: u64,
    pub total_lines: usize,
    pub returned_lines: usize,
    pub truncated: bool,
    pub entries: Vec<LogEntry>,
}

// A link in the log folder is neither listed nor followed
pub fn list_log_files(log_dir: &Path) -> Result<Vec<LogFileSummary>, String> {
    let entries = match std::fs::read_dir(log_dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let mut files: Vec<LogFileSummary> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let metadata = entry.metadata().ok()?;
            if !is_valid_log_filename(&name) || !metadata.is_file() {
                return None;
            }
            let modified = metadata.modified().ok();
            let since_epoch = modified.and_then(|t| t.duration_since(UNIX_EPOCH).ok());
            Some(LogFileSummary {
                date: extract_log_date(&name).unwrap_or_default().to_string(),
                name,
                size: metadata.len(),
                modified_ms: since_epoch.map_or(0, |d| d.as_millis() as u64),
            })
        })
        .collect();
    files.sort_by(|a, b| (&b.date, b.modified_ms, &b.name).cmp(&(&a.date, a.modified_ms, &a.name)));
    files.truncate(MAX_LISTED_FILES);
    Ok(files)
}

fn open_without_following(path: &Path) -> Result<File, String> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    let file = options
        .open(path)
        .map_err(|e| format!("Failed to open log file: {e}"))?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("Log target is not a regular file".to_string());
    }
    #[cfg(windows)]
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err("Log target is a reparse point".to_string());
    }
    Ok(file)
}

struct Tail {
    bytes: Vec<u8>,
    total_size: u64,
    is_cut: bool,
    starts_mid_line: bool,
}

fn read_tail(mut file: File) -> std::io::Result<Tail> {
    let total_size = file.metadata()?.len();
    let start = total_size.saturating_sub(MAX_READ_BYTES);
    let mut starts_mid_line = false;
    if start > 0 {
        let mut before = [0u8; 1];
        file.seek(SeekFrom::Start(start - 1))?;
        file.read_exact(&mut before)?;
        starts_mid_line = before[0] != b'\n';
    }
    let mut bytes = Vec::new();
    file.take(MAX_READ_BYTES).read_to_end(&mut bytes)?;
    Ok(Tail {
        bytes,
        total_size,
        is_cut: start > 0,
        starts_mid_line,
    })
}

fn wanted_levels(levels: Option<&[String]>) -> Vec<&'static str> {
    let named = levels.unwrap_or_default().iter();
    named.filter_map(|level| normalize_level(level)).collect()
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
    let file = open_without_following(&log_dir.join(name))?;
    let tail = read_tail(file).map_err(|e| e.to_string())?;
    let text = String::from_utf8_lossy(&tail.bytes);

    let mut lines: Vec<&str> = text.lines().collect();
    if tail.starts_mid_line && !lines.is_empty() {
        lines.remove(0);
    }
    let total_lines = lines.len();
    let skipped = total_lines.saturating_sub(MAX_READ_LINES);

    let levels = wanted_levels(levels);
    let query = query.map(|q| q.trim().to_lowercase()).unwrap_or_default();
    let entries: Vec<LogEntry> = lines[skipped..]
        .iter()
        .enumerate()
        .filter_map(|(index, raw)| {
            let (timestamp, level, message) = parse_log_line(raw);
            let is_wanted = (levels.is_empty() || levels.contains(&level.as_str()))
                && (query.is_empty() || raw.to_lowercase().contains(&query));
            is_wanted.then(|| LogEntry {
                line: index + 1,
                timestamp,
                level,
                message,
                raw: raw.to_string(),
            })
        })
        .collect();

    Ok(LogReadResult {
        name: name.to_string(),
        total_size: tail.total_size,
        bytes_read: tail.bytes.len() as u64,
        total_lines,
        returned_lines: entries.len(),
        truncated: tail.is_cut || skipped > 0,
        entries,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_and_reads_filtered_log_entries() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("risuko.2026-12-04.log");
        std::fs::write(
            &path,
            "2026-12-04T10:00:00Z  INFO engine started with no error\n2026-12-04T10:01:00Z ERROR disk full\n",
        )
        .unwrap();
        let files = list_log_files(dir.path()).unwrap();
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].name, "risuko.2026-12-04.log");
        assert_eq!(files[0].date, "2026-12-04");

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

    #[test]
    fn a_large_file_is_read_from_its_end_in_whole_lines() {
        let dir = tempfile::tempdir().unwrap();
        let line = format!("2026-12-04T10:00:00Z  INFO {}\n", "x".repeat(1000));
        let count = MAX_READ_BYTES as usize / line.len() + 10;
        std::fs::write(dir.path().join("risuko.log"), line.repeat(count)).unwrap();

        let read = read_log_file(dir.path(), "risuko.log", None, None).unwrap();

        assert!(read.truncated);
        assert_eq!(read.total_lines, MAX_READ_BYTES as usize / line.len());
        assert_eq!(read.entries[0].raw, line.trim_end());
    }
}
