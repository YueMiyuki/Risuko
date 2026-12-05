use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TorrentTrashTargets {
    pub folder: Option<String>,
    pub files: Vec<String>,
}

fn normalize(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut prev_slash = false;
    for ch in path.chars() {
        let mapped = if ch == '\\' { '/' } else { ch };
        if mapped == '/' {
            if !prev_slash {
                out.push('/');
            }
            prev_slash = true;
        } else {
            out.push(mapped);
            prev_slash = false;
        }
    }
    while out.len() > 1 && out.ends_with('/') {
        out.pop();
    }
    out
}

fn is_child_name(name: &str) -> bool {
    !name.trim().is_empty() && name != "." && name != ".." && !name.contains(['/', '\\'])
}

fn climbs(path: &str) -> bool {
    normalize(path).split('/').any(|segment| segment == "..")
}

fn is_inside_base(path: &str, base: &str) -> bool {
    if climbs(path) {
        return false;
    }
    let norm = normalize(path);
    if base.is_empty() {
        return !norm.is_empty();
    }
    if norm == base {
        return false;
    }
    let prefix = if base == "/" {
        "/".to_string()
    } else {
        format!("{base}/")
    };
    norm.starts_with(&prefix)
}

pub fn torrent_trash_targets(
    dir: &str,
    folder_name: &str,
    file_paths: &[String],
) -> TorrentTrashTargets {
    let base = normalize(dir);
    let mut seen = HashSet::new();
    let mut files = Vec::new();
    for path in file_paths {
        let trimmed = path.trim();
        if trimmed.is_empty() || !is_inside_base(trimmed, &base) {
            continue;
        }
        if !seen.insert(trimmed.to_string()) {
            continue;
        }
        files.push(trimmed.to_string());
    }

    let folder = if is_child_name(folder_name) && !base.is_empty() {
        format!("{base}/{folder_name}")
    } else {
        String::new()
    };
    let prefix = format!("{folder}/");
    let all_inside = !folder.is_empty()
        && !files.is_empty()
        && files
            .iter()
            .all(|path| normalize(path).starts_with(&prefix) && !climbs(path));

    TorrentTrashTargets {
        folder: if all_inside { Some(folder) } else { None },
        files,
    }
}

pub fn trash_targets_for_task(task: &Value) -> Vec<String> {
    let dir = task
        .get("dir")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    let base = normalize(dir);
    let mut seen = HashSet::new();
    let mut targets = Vec::new();
    if let Some(arr) = task.get("files").and_then(Value::as_array) {
        for f in arr {
            if f.get("selected").and_then(Value::as_str) == Some("false") {
                continue;
            }
            let Some(raw) = f.get("path").and_then(Value::as_str) else {
                continue;
            };
            let trimmed = raw.trim();
            if trimmed.is_empty() || !is_inside_base(trimmed, &base) {
                continue;
            }
            if seen.insert(trimmed.to_string()) {
                targets.push(trimmed.to_string());
            }
        }
    }
    targets
}

pub fn empty_subdirs_for_task(task: &Value) -> Vec<PathBuf> {
    let dir = task
        .get("dir")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim();
    if dir.is_empty() {
        return Vec::new();
    }
    let base_norm = normalize(dir);
    let mut dirs = BTreeSet::new();
    for target in trash_targets_for_task(task) {
        let mut cur = Path::new(&target).parent();
        while let Some(parent) = cur {
            let norm = normalize(&parent.to_string_lossy());
            if norm.is_empty() || norm == base_norm || !is_inside_base(&norm, &base_norm) {
                break;
            }
            dirs.insert((std::cmp::Reverse(norm.len()), parent.to_path_buf()));
            cur = parent.parent();
        }
    }
    dirs.into_iter().map(|(_, p)| p).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn returns_folder_only_when_all_files_live_inside_subfolder() {
        let t = torrent_trash_targets(
            "/downloads",
            "Album",
            &[
                "/downloads/Album/01.flac".to_string(),
                "/downloads/Album/02.flac".to_string(),
            ],
        );
        assert_eq!(t.folder.as_deref(), Some("/downloads/Album"));
    }

    #[test]
    fn never_trashes_download_root_or_escaping_paths() {
        let t = torrent_trash_targets(
            "/downloads",
            "..",
            &[
                "/downloads".to_string(),
                "/downloads/../etc/passwd".to_string(),
                "/downloads/file.bin".to_string(),
            ],
        );
        assert_eq!(t.folder, None);
        assert_eq!(t.files, vec!["/downloads/file.bin"]);

        let single_escape = json!({
            "dir": "/downloads",
            "files": [{"path": "/downloads/../secret.txt"}]
        });
        assert!(trash_targets_for_task(&single_escape).is_empty());
    }

    #[test]
    fn torrent_trash_returns_individual_files_not_parent_folder() {
        let task = json!({
            "dir": "/downloads",
            "bittorrent": { "info": { "name": "Album" } },
            "files": [
                {"path": "/downloads/Album/disc1/01.flac", "selected": "true"},
                {"path": "/downloads/Album/02.flac", "selected": "true"},
                {"path": "/downloads/Album/03.flac", "selected": "false"}
            ]
        });
        assert_eq!(
            trash_targets_for_task(&task),
            vec![
                "/downloads/Album/disc1/01.flac".to_string(),
                "/downloads/Album/02.flac".to_string(),
            ]
        );
        assert_eq!(
            empty_subdirs_for_task(&task),
            vec![
                PathBuf::from("/downloads/Album/disc1"),
                PathBuf::from("/downloads/Album"),
            ]
        );
    }
}
