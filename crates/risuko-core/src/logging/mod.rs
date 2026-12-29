mod lines;
mod names;
mod read;
mod writer;

use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

use risuko_engine::config::ConfigManager;
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

pub use lines::{normalize_level, parse_log_line, scan_log_line};
pub use names::{extract_log_date, is_valid_log_filename};
pub use read::{list_log_files, read_log_file, LogEntry, LogFileSummary, LogReadResult};
pub use writer::LogGuard;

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

fn subscribe<W>(filter: Targets, writer: W)
where
    W: for<'a> tracing_subscriber::fmt::MakeWriter<'a> + Send + Sync + 'static,
{
    let layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(writer);
    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(layer)
        .try_init();
}

pub fn init_logging(config: &ConfigManager, default_log_dir: &Path) -> (PathBuf, Option<LogGuard>) {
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

    let started = writer::start(&log_dir).or_else(|_| {
        let fallback = std::env::temp_dir().join("risuko-logs");
        let _ = std::fs::create_dir_all(&fallback);
        writer::start(&fallback).inspect(|_| log_dir = fallback)
    });
    match started {
        Ok((sender, guard)) => {
            subscribe(filter, sender);
            (log_dir, Some(guard))
        }
        Err(_) => {
            subscribe(filter, std::io::stderr);
            (log_dir, None)
        }
    }
}
