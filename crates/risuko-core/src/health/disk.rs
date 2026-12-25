use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use risuko_engine::engine::options::EngineOptions;
use serde_json::{json, Map, Value};
use tokio::task::JoinSet;

use super::{blocking, HealthCheck, HealthFix};
use crate::utils::format::bytes_to_size;

const FOLDER_LIMIT: Duration = Duration::from_secs(5);
const GIB: u64 = 1024 * 1024 * 1024;
const DOWNLOAD_DIR: &str = "download-dir";

fn basic() -> Option<HealthFix> {
    Some(HealthFix::open_pref("basic"))
}

pub(super) async fn checks(options: &EngineOptions, user: &Map<String, Value>) -> Vec<HealthCheck> {
    let dir = options.dir();
    let allocation = options.get_str("file-allocation").unwrap_or("falloc");
    let mut checks = vec![
        download_dir(dir.clone()).await,
        HealthCheck::ok("file-allocation", format!("File allocation: {allocation}")),
    ];

    let mut recent = JoinSet::new();
    for (index, path) in remembered_dirs(user).into_iter().enumerate() {
        if path != dir {
            recent.spawn(async move { (index, recent_dir(index, path).await) });
        }
    }
    let mut problems = recent.join_all().await;
    problems.sort_by_key(|(index, _)| *index);
    checks.extend(problems.into_iter().filter_map(|(_, check)| check));
    checks
}

fn remembered_dirs(user: &Map<String, Value>) -> Vec<String> {
    let mut dirs: Vec<String> = Vec::new();
    for key in ["favorite-directories", "history-directories"] {
        let listed = user.get(key).and_then(Value::as_array);
        for path in listed.into_iter().flatten().filter_map(Value::as_str) {
            if !path.is_empty() && !dirs.iter().any(|seen| seen == path) {
                dirs.push(path.to_string());
            }
        }
    }
    dirs
}

async fn download_dir(dir: String) -> HealthCheck {
    if dir.is_empty() {
        let message = "Download directory is not configured";
        return HealthCheck::fail(DOWNLOAD_DIR, message, basic());
    }
    blocking(FOLDER_LIMIT, move || probe_download_dir(&dir))
        .await
        .unwrap_or_else(|| HealthCheck::unanswered(DOWNLOAD_DIR, "The download folder"))
}

fn probe_download_dir(dir: &str) -> HealthCheck {
    let path = Path::new(dir);
    let problem = if !path.exists() {
        Some("Path does not exist")
    } else if !path.is_dir() {
        Some("Path is not a directory")
    } else if !is_writable(path) {
        Some("Directory is not writable")
    } else {
        None
    };
    if let Some(problem) = problem {
        return HealthCheck::fail(DOWNLOAD_DIR, format!("{problem}: {dir}"), basic());
    }
    let space = risuko_util::available_space(path)
        .ok()
        .zip(risuko_util::total_space(path).ok());
    space_check(dir, space)
}

fn space_check(dir: &str, space: Option<(u64, u64)>) -> HealthCheck {
    let Some((free, total)) = space else {
        let message = format!("{dir} writable (free space unknown)");
        return HealthCheck::ok(DOWNLOAD_DIR, message).with_details(json!({ "path": dir }));
    };
    let percent = if total > 0 {
        free as f64 / total as f64 * 100.0
    } else {
        100.0
    };
    let message = format!(
        "{dir} — {} free of {} ({percent:.1}%)",
        bytes_to_size(free),
        bytes_to_size(total)
    );
    let check = if free < GIB || percent < 5.0 {
        HealthCheck::fail(DOWNLOAD_DIR, message, basic())
    } else if free < 5 * GIB || percent < 10.0 {
        HealthCheck::warn(DOWNLOAD_DIR, message, None)
    } else {
        HealthCheck::ok(DOWNLOAD_DIR, message)
    };
    check.with_details(json!({ "path": dir, "freeBytes": free, "totalBytes": total }))
}

fn is_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(
        ".risuko-health-probe-{}",
        risuko_util::format_uuid_v4(rand::random())
    ));
    let is_written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .and_then(|mut file| file.write_all(b"probe"))
        .is_ok();
    let _ = std::fs::remove_file(&probe);
    is_written
}

// Only looks, so that opening this page does not write into every folder ever used
fn unusable_reason(path: &Path) -> Option<&'static str> {
    let Ok(metadata) = path.metadata() else {
        return Some("no longer exists");
    };
    if !metadata.is_dir() {
        Some("is not a folder")
    } else if cfg!(not(windows)) && metadata.permissions().readonly() {
        // Windows marks ordinary folders read-only to say that they have a custom icon
        Some("is not writable")
    } else {
        None
    }
}

async fn recent_dir(index: usize, path: String) -> Option<HealthCheck> {
    let id = format!("recent-dir-{index}");
    let looked_at = path.clone();
    let reason = blocking(FOLDER_LIMIT, move || unusable_reason(Path::new(&looked_at))).await;
    let problem = match reason {
        Some(reason) => reason?,
        None => "did not answer in time",
    };
    let message = format!("A recent or favourite download folder {problem}: {path}");
    Some(HealthCheck::warn(&id, message, basic()))
}
