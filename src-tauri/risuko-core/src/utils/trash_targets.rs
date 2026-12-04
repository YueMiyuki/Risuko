use std::collections::HashSet;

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
        if trimmed.is_empty() {
            continue;
        }
        let norm = normalize(trimmed);
        if norm == base || !seen.insert(trimmed.to_string()) {
            continue;
        }
        files.push(trimmed.to_string());
    }

    let folder = if is_child_name(folder_name) {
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
    let files: Vec<String> = task
        .get("files")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|f| f.get("path").and_then(Value::as_str))
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();

    let bt_name = task
        .get("bittorrent")
        .and_then(|bt| bt.get("info"))
        .and_then(|info| info.get("name"))
        .and_then(Value::as_str)
        .unwrap_or_default();

    if files.len() > 1 || !bt_name.is_empty() {
        let targets = torrent_trash_targets(dir, bt_name, &files);
        if let Some(folder) = targets.folder {
            return vec![folder];
        }
        return targets.files;
    }

    let base = normalize(dir);
    files
        .into_iter()
        .filter(|p| !p.trim().is_empty() && normalize(p) != base)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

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
            &["/downloads".to_string(), "/downloads/file.bin".to_string()],
        );
        assert_eq!(t.folder, None);
        assert_eq!(t.files, vec!["/downloads/file.bin"]);
    }
}
