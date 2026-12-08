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
const RETENTION_LOG_FILES: usize = 14;
const LOG_CHANNEL_CAPACITY: usize = 1024;
const MAX_LOG_READ_BYTES: u64 = 2 * 1024 * 1024;
const MAX_LOG_READ_LINES: usize = 5_000;

enum LogMsg {
    Write(Vec<u8>),
    Shutdown,
}

pub struct LogGuard {
    tx: Option<std::sync::mpsc::SyncSender<LogMsg>>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(LogMsg::Shutdown);
        }
        if let Some(handle) = self.worker.take() {
            let _ = handle.join();
        }
    }
}

#[derive(Clone)]
struct NonBlockingMakeWriter {
    tx: std::sync::mpsc::SyncSender<LogMsg>,
}

struct EventWriter {
    tx: std::sync::mpsc::SyncSender<LogMsg>,
    buf: Vec<u8>,
}

impl std::io::Write for EventWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.buf.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for EventWriter {
    fn drop(&mut self) {
        if !self.buf.is_empty() {
            let payload = std::mem::take(&mut self.buf);
            let _ = self.tx.try_send(LogMsg::Write(payload));
        }
    }
}

impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for NonBlockingMakeWriter {
    type Writer = EventWriter;

    fn make_writer(&'a self) -> Self::Writer {
        EventWriter {
            tx: self.tx.clone(),
            buf: Vec::with_capacity(256),
        }
    }
}

fn current_utc_date() -> String {
    chrono::Utc::now().format("%Y-%m-%d").to_string()
}

fn open_daily_log_file(dir: &Path, date: &str) -> std::io::Result<File> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(format!("risuko.{date}.log")))
}

fn prune_old_daily_logs(dir: &Path, keep: usize) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut dated: Vec<(String, PathBuf)> = entries
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            let rest = name.strip_prefix("risuko.")?.strip_suffix(".log")?;
            is_iso_date(rest).then(|| (rest.to_string(), entry.path()))
        })
        .collect();
    if dated.len() <= keep {
        return;
    }
    dated.sort_by(|a, b| a.0.cmp(&b.0));
    let remove_count = dated.len() - keep;
    for (_, path) in dated.into_iter().take(remove_count) {
        let _ = std::fs::remove_file(path);
    }
}

fn start_rolling_logger(dir: &Path) -> std::io::Result<(NonBlockingMakeWriter, LogGuard)> {
    use std::io::Write as _;

    let mut current_date = current_utc_date();
    let mut file = open_daily_log_file(dir, &current_date)?;
    prune_old_daily_logs(dir, RETENTION_LOG_FILES);
    let dir_owned = dir.to_path_buf();
    let (tx, rx) = std::sync::mpsc::sync_channel::<LogMsg>(LOG_CHANNEL_CAPACITY);
    let worker = std::thread::Builder::new()
        .name("risuko-log-writer".into())
        .spawn(move || {
            for msg in rx {
                match msg {
                    LogMsg::Write(bytes) => {
                        let today = current_utc_date();
                        if today != current_date {
                            if let Ok(next_file) = open_daily_log_file(&dir_owned, &today) {
                                let _ = file.flush();
                                file = next_file;
                                current_date = today;
                                prune_old_daily_logs(&dir_owned, RETENTION_LOG_FILES);
                            }
                        }
                        let _ = file.write_all(&bytes);
                    }
                    LogMsg::Shutdown => {
                        let _ = file.flush();
                        break;
                    }
                }
            }
            let _ = file.flush();
        })?;
    let writer = NonBlockingMakeWriter { tx: tx.clone() };
    let guard = LogGuard {
        tx: Some(tx),
        worker: Some(worker),
    };
    Ok((writer, guard))
}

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
    let trimmed = level.trim();
    match trimmed {
        "verbose" => "debug",
        "silly" => "trace",
        "error" | "warn" | "info" | "debug" | "trace" => trimmed,
        other if other.contains('=') || other.contains(',') => other,
        _ => "warn",
    }
}

pub fn init_logging(config: &ConfigManager, default_log_dir: &Path) -> (PathBuf, Option<LogGuard>) {
    use tracing_subscriber::filter::{LevelFilter, Targets};
    use tracing_subscriber::layer::SubscriberExt;
    use tracing_subscriber::util::SubscriberInitExt;

    let mut log_dir = resolve_log_dir(config, default_log_dir);
    let _ = std::fs::create_dir_all(&log_dir);
    let level = config
        .get_user_config()
        .get("log-level")
        .and_then(|v| v.as_str())
        .map(log_filter)
        .unwrap_or("warn");
    let spec = std::env::var("RUST_LOG").unwrap_or_else(|_| level.to_string());
    let filter: Targets = spec
        .parse()
        .unwrap_or_else(|_| Targets::new().with_default(LevelFilter::WARN));

    let logger = start_rolling_logger(&log_dir).or_else(|_| {
        let fallback_dir = std::env::temp_dir().join("risuko-logs");
        let _ = std::fs::create_dir_all(&fallback_dir);
        let built = start_rolling_logger(&fallback_dir);
        if built.is_ok() {
            log_dir = fallback_dir;
        }
        built
    });

    match logger {
        Ok((non_blocking, guard)) => {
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
        Err(_) => {
            let _ = tracing_subscriber::registry()
                .with(filter)
                .with(
                    tracing_subscriber::fmt::layer()
                        .with_ansi(false)
                        .with_writer(std::io::stderr),
                )
                .try_init();
            (log_dir, None)
        }
    }
}

pub fn extract_log_date(name: &str) -> Option<&str> {
    if name.is_empty() || name.contains(['/', '\\', '\0']) || name.contains("..") {
        return None;
    }
    if let Some(rest) = name.strip_prefix("risuko.") {
        if let Some(date) = rest.strip_suffix(".log") {
            if is_iso_date(date) {
                return Some(date);
            }
        }
        if let Some(date) = rest.strip_prefix("log.") {
            if is_iso_date(date) {
                return Some(date);
            }
        }
    }
    None
}

pub fn is_valid_log_filename(name: &str) -> bool {
    extract_log_date(name).is_some() || name == "risuko.log"
}

fn is_iso_date(s: &str) -> bool {
    let b = s.as_bytes();
    if b.len() != 10
        || b[4] != b'-'
        || b[7] != b'-'
        || !b
            .iter()
            .enumerate()
            .all(|(i, c)| i == 4 || i == 7 || c.is_ascii_digit())
    {
        return false;
    }
    let Ok(year) = s[0..4].parse::<i32>() else {
        return false;
    };
    let Ok(month) = s[5..7].parse::<u32>() else {
        return false;
    };
    let Ok(day) = s[8..10].parse::<u32>() else {
        return false;
    };
    (1970..=9999).contains(&year) && chrono::NaiveDate::from_ymd_opt(year, month, day).is_some()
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
    let root = match std::fs::canonicalize(log_dir) {
        Ok(p) => p,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.to_string()),
    };
    let read_dir = match std::fs::read_dir(&root) {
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
        if !meta.file_type().is_file() || meta.file_type().is_symlink() {
            continue;
        }
        let Ok(canon) = std::fs::canonicalize(entry.path()) else {
            continue;
        };
        if canon.parent() != Some(root.as_path()) {
            continue;
        }
        let modified_ms = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_millis() as u64)
            .unwrap_or(0);
        let date = extract_log_date(&name).unwrap_or_default().to_string();
        out.push(LogFileSummary {
            name,
            date,
            size: meta.len(),
            modified_ms,
        });
    }
    out.sort_by(|a, b| {
        b.date
            .cmp(&a.date)
            .then_with(|| b.modified_ms.cmp(&a.modified_ms))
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
    if let (Ok(canon_root), Ok(canon_file)) =
        (std::fs::canonicalize(log_dir), std::fs::canonicalize(&path))
    {
        if canon_file.parent() != Some(canon_root.as_path()) {
            return Err("Log path escapes log directory".to_string());
        }
    }
    let mut file = open_log_nofollow(&path)?;
    let total_size = file.metadata().map_err(|e| e.to_string())?.len();
    let mut truncated = false;
    let mut starts_mid_line = false;
    if total_size > MAX_LOG_READ_BYTES {
        let start_offset = total_size - MAX_LOG_READ_BYTES;
        if start_offset > 0 {
            let mut prev = [0u8; 1];
            file.seek(SeekFrom::Start(start_offset - 1))
                .map_err(|e| e.to_string())?;
            if file.read_exact(&mut prev).is_ok() {
                starts_mid_line = prev[0] != b'\n';
            }
        }
        file.seek(SeekFrom::Start(start_offset))
            .map_err(|e| e.to_string())?;
        truncated = true;
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).map_err(|e| e.to_string())?;
    let bytes_read = buf.len() as u64;
    let ends_with_newline = buf.last() == Some(&b'\n');
    let text = String::from_utf8_lossy(&buf);

    let level_filter: Option<HashSet<String>> = levels.and_then(|list| {
        let set: HashSet<String> = list
            .iter()
            .filter_map(|s| {
                let trimmed = s.trim();
                if trimmed.eq_ignore_ascii_case("all") {
                    None
                } else {
                    normalize_level(trimmed).map(str::to_string)
                }
            })
            .collect();
        if set.is_empty() {
            None
        } else {
            Some(set)
        }
    });
    let query_lower = query
        .map(|q| q.trim().to_lowercase())
        .filter(|q| !q.is_empty());

    let mut lines: Vec<&str> = if buf.is_empty() {
        Vec::new()
    } else {
        text.split('\n')
            .map(|line| line.strip_suffix('\r').unwrap_or(line))
            .collect()
    };
    if starts_mid_line && !lines.is_empty() {
        lines.remove(0);
    }
    if ends_with_newline && !lines.is_empty() {
        lines.pop();
    }
    let total_lines = lines.len();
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
            if !raw.to_lowercase().contains(q) && !message.to_lowercase().contains(q) {
                continue;
            }
        }
        entries.push(LogEntry {
            line: idx + 1,
            timestamp,
            level,
            message,
            raw: raw.to_string(),
        });
    }
    let returned_lines = entries.len();

    Ok(LogReadResult {
        name: name.to_string(),
        total_size,
        bytes_read,
        total_lines,
        returned_lines,
        truncated,
        entries,
    })
}

pub fn normalize_level(value: &str) -> Option<&'static str> {
    let value = value
        .trim()
        .trim_matches(|c: char| !c.is_ascii_alphabetic());
    const LEVELS: [(&str, &str); 8] = [
        ("trace", "trace"),
        ("debug", "debug"),
        ("info", "info"),
        ("warn", "warn"),
        ("warning", "warn"),
        ("error", "error"),
        ("err", "error"),
        ("unknown", "unknown"),
    ];
    LEVELS
        .iter()
        .find(|(name, _)| value.eq_ignore_ascii_case(name))
        .map(|(_, level)| *level)
}

pub fn scan_log_line(raw: &str) -> (Option<&str>, &'static str, Option<usize>) {
    let mut timestamp = None;
    let mut level = "unknown";
    let mut level_end = None;
    let mut tokens = raw.split_whitespace();
    let first = tokens.next();
    if first.is_some_and(|value| {
        value.len() >= 10
            && value.as_bytes().get(4) == Some(&b'-')
            && value.as_bytes().get(7) == Some(&b'-')
    }) {
        timestamp = first;
    }

    let level_token = if timestamp.is_some() {
        tokens.next()
    } else {
        first
    };
    if let Some(token) = level_token {
        if let Some(parsed) = normalize_level(token) {
            level = parsed;
            let start = token.as_ptr() as usize - raw.as_ptr() as usize;
            level_end = Some(start + token.len());
        }
    }
    (timestamp, level, level_end)
}

pub fn parse_log_line(raw: &str) -> (Option<String>, String, String) {
    let (timestamp, level, level_end) = scan_log_line(raw);
    let message = level_end
        .and_then(|end| raw.get(end..))
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .unwrap_or(raw)
        .to_string();
    (timestamp.map(str::to_string), level.to_string(), message)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_daily_log_names() {
        assert!(is_valid_log_filename("risuko.2026-12-04.log"));
        assert!(is_valid_log_filename("risuko.log.2026-12-04"));
        assert!(is_valid_log_filename("risuko.log"));
        assert!(!is_valid_log_filename("risuko.2026-99-99.log"));
        assert!(!is_valid_log_filename("risuko.2026-02-29.log"));
        assert!(is_valid_log_filename("risuko.2024-02-29.log"));
        assert!(!is_valid_log_filename("../risuko.2026-12-04.log"));
        assert!(!is_valid_log_filename("other.log"));
    }

    #[test]
    fn parses_tracing_subscriber_double_spaced_lines_and_unknown() {
        let (ts, lvl, msg) =
            parse_log_line("2026-12-07T10:00:00.123Z  INFO risuko: no error found");
        assert_eq!(ts.as_deref(), Some("2026-12-07T10:00:00.123Z"));
        assert_eq!(lvl, "info");
        assert_eq!(msg, "risuko: no error found");

        let (ts2, lvl2, msg2) = parse_log_line("2026-12-07T10:00:01Z  WARN retrying");
        assert_eq!(ts2.as_deref(), Some("2026-12-07T10:00:01Z"));
        assert_eq!(lvl2, "warn");
        assert_eq!(msg2, "retrying");

        let (ts3, lvl3, msg3) = parse_log_line("plain continuation line with error word");
        assert_eq!(ts3, None);
        assert_eq!(lvl3, "unknown");
        assert_eq!(msg3, "plain continuation line with error word");
    }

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
    fn rolling_logger_writes_flushes_and_prunes_old_files() {
        use std::io::Write as _;
        use tracing_subscriber::fmt::MakeWriter as _;

        let dir = tempfile::tempdir().unwrap();
        for day in 1..=16u32 {
            let name = format!("risuko.2020-01-{day:02}.log");
            std::fs::write(dir.path().join(name), "old\n").unwrap();
        }

        let (make_writer, guard) = start_rolling_logger(dir.path()).unwrap();
        {
            let mut w = make_writer.make_writer();
            w.write_all(b"2026-12-08T10:00:00Z  INFO hello\n").unwrap();
        }
        drop(guard);

        let today = current_utc_date();
        let today_path = dir.path().join(format!("risuko.{today}.log"));
        let contents = std::fs::read_to_string(&today_path).unwrap();
        assert!(contents.contains("hello"));
        let files = list_log_files(dir.path()).unwrap();
        assert_eq!(files.len(), RETENTION_LOG_FILES);
        assert!(!dir.path().join("risuko.2020-01-01.log").exists());
        assert!(!dir.path().join("risuko.2020-01-02.log").exists());
        assert!(!dir.path().join("risuko.2020-01-03.log").exists());
    }
}
