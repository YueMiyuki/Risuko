use std::fs::OpenOptions;
use std::io::Write;
use std::path::Path;
use std::time::Duration;

use risuko_engine::engine::options::EngineOptions;
use serde_json::{json, Map, Value};
use tokio::task::JoinSet;

use super::{look, setting_line, HealthCheck, HealthFix};
use crate::i18n::I18n;
use crate::utils::format::bytes_to_size;

const FOLDER_LIMIT: Duration = Duration::from_secs(5);
const GIB: u64 = 1024 * 1024 * 1024;
const DOWNLOAD_DIR: &str = "download-dir";

fn basic() -> Option<HealthFix> {
    Some(HealthFix::open_pref("basic"))
}

pub(super) async fn checks(
    options: &EngineOptions,
    user: &Map<String, Value>,
    t: &I18n,
) -> Vec<HealthCheck> {
    let dir = options.dir();
    let allocation = options.get_str("file-allocation").unwrap_or("falloc");
    let allocation = setting_line("file-allocation", allocation, t);
    let mut checks = vec![
        download_dir(dir.clone(), t).await,
        HealthCheck::ok("file-allocation", allocation),
    ];

    let mut recent = JoinSet::new();
    for (index, path) in remembered_dirs(user).into_iter().enumerate() {
        if path != dir {
            let t = t.clone();
            recent.spawn(async move { (index, recent_dir(index, path, &t).await) });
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

async fn download_dir(dir: String, t: &I18n) -> HealthCheck {
    if dir.is_empty() {
        let message = t.t("health.results.folder-unset");
        return HealthCheck::fail(DOWNLOAD_DIR, message, basic());
    }
    let words = t.clone();
    let probe = move |path: &Path| probe_download_dir(path, &words);
    let found = look(Path::new(&dir), FOLDER_LIMIT, probe).await;
    found.unwrap_or_else(|| {
        let silent = t.t("health.results.folder-silent");
        HealthCheck::warn(DOWNLOAD_DIR, silent, None)
    })
}

fn probe_download_dir(path: &Path, t: &I18n) -> HealthCheck {
    let dir = path.to_string_lossy();
    let problem = if !path.exists() {
        Some("health.results.folder-gone")
    } else if !path.is_dir() {
        Some("health.results.folder-is-file")
    } else if !is_writable(path) {
        Some("health.results.folder-locked")
    } else {
        None
    };
    if let Some(problem) = problem {
        let message = t.t_args(problem, &[("path", &dir)]);
        return HealthCheck::fail(DOWNLOAD_DIR, message, basic());
    }
    let space = risuko_util::available_space(path)
        .ok()
        .zip(risuko_util::total_space(path).ok());
    space_check(&dir, space, t)
}

fn space_check(dir: &str, space: Option<(u64, u64)>, t: &I18n) -> HealthCheck {
    let Some((free, total)) = space else {
        let message = t.t_args("health.results.folder-ok", &[("path", dir)]);
        return HealthCheck::ok(DOWNLOAD_DIR, message).with_details(json!({ "path": dir }));
    };
    let percent = if total > 0 {
        free as f64 / total as f64 * 100.0
    } else {
        100.0
    };
    let (free_size, total_size) = (bytes_to_size(free), bytes_to_size(total));
    let args = [
        ("free", free_size.as_str()),
        ("total", &total_size),
        ("path", dir),
    ];
    let short = || t.t_args("health.results.folder-full", &args);
    let check = if free < GIB || percent < 5.0 {
        HealthCheck::fail(DOWNLOAD_DIR, short(), basic())
    } else if free < 5 * GIB || percent < 10.0 {
        HealthCheck::warn(DOWNLOAD_DIR, short(), None)
    } else {
        HealthCheck::ok(DOWNLOAD_DIR, t.t_args("health.results.folder-space", &args))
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
        return Some("health.results.recent-gone");
    };
    if !metadata.is_dir() {
        Some("health.results.recent-is-file")
    } else if cfg!(not(windows)) && metadata.permissions().readonly() {
        // Windows marks ordinary folders read-only to say that they have a custom icon
        Some("health.results.recent-locked")
    } else {
        None
    }
}

async fn recent_dir(index: usize, path: String, t: &I18n) -> Option<HealthCheck> {
    let id = format!("recent-dir-{index}");
    let problem = match look(Path::new(&path), FOLDER_LIMIT, unusable_reason).await {
        Some(reason) => reason?,
        None => "health.results.recent-silent",
    };
    let message = t.t_args(problem, &[("path", &path)]);
    Some(HealthCheck::warn(&id, message, basic()))
}
