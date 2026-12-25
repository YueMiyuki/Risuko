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

fn is_unc_prefix(path: &str) -> bool {
    let bytes = path.as_bytes();
    bytes.len() >= 3
        && (bytes[0] == b'\\' || bytes[0] == b'/')
        && (bytes[1] == b'\\' || bytes[1] == b'/')
        && bytes[2] != b'\\'
        && bytes[2] != b'/'
}

fn normalize(path: &str) -> String {
    let unc = is_unc_prefix(path);
    let mut out = String::with_capacity(path.len());
    let rest = if unc {
        out.push_str("//");
        &path[2..]
    } else {
        path
    };
    let mut prev_slash = false;
    for ch in rest.chars() {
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
    let min_len = if unc { 2 } else { 1 };
    while out.len() > min_len && out.ends_with('/') {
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

fn is_inside_base_with_case(path: &str, base: &str, case_insensitive: bool) -> bool {
    if climbs(path) {
        return false;
    }
    let norm = normalize(path);
    if base.is_empty() {
        return !norm.is_empty();
    }
    let base_norm = normalize(base);
    let (norm_cmp, base_cmp) = if case_insensitive {
        (norm.to_ascii_lowercase(), base_norm.to_ascii_lowercase())
    } else {
        (norm, base_norm)
    };
    if norm_cmp == base_cmp {
        return false;
    }
    let prefix = if base_cmp == "/" {
        "/".to_string()
    } else {
        format!("{base_cmp}/")
    };
    norm_cmp.starts_with(&prefix)
}

fn is_inside_base(path: &str, base: &str) -> bool {
    is_inside_base_with_case(path, base, cfg!(windows))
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
    let all_inside = !folder.is_empty()
        && !files.is_empty()
        && files.iter().all(|path| is_inside_base(path, &folder));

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
    // Until it finishes, a Soulseek task owns its partial file and not whatever has its final name
    let slsk_finished = task.get("status").and_then(Value::as_str) == Some("complete")
        || task.get("completedBeforeRemove").and_then(Value::as_bool) == Some(true);
    if task.get("kind").and_then(Value::as_str) == Some("slsk") && !slsk_finished {
        return unfinished_slsk_part(task, dir)
            .filter(|part| is_inside_base(part, &base))
            .into_iter()
            .collect();
    }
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

fn unfinished_slsk_part(task: &Value, dir: &str) -> Option<String> {
    let uri = task.pointer("/files/0/uris/0/uri")?.as_str()?;
    let part = risuko_engine::engine::slsk::partial_path_for_uri(uri, dir)?;
    Some(part.to_string_lossy().into_owned())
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
            if norm.is_empty() || !is_inside_base(&norm, &base_norm) {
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

    #[test]
    fn an_unfinished_soulseek_task_never_targets_a_file_with_its_final_name() {
        let mut task = json!({
            "kind": "slsk",
            "status": "paused",
            "dir": "/downloads",
            "files": [{
                "path": "/downloads/song.mp3",
                "uris": [{"uri": "slsk://bob/Music/song.mp3?size=3"}]
            }]
        });
        let targets = trash_targets_for_task(&task);
        assert_eq!(targets.len(), 1);
        assert!(targets[0].contains("song.mp3.") && targets[0].ends_with(".part"));

        task["status"] = json!("complete");
        assert_eq!(trash_targets_for_task(&task), ["/downloads/song.mp3"]);

        task["status"] = json!("active");
        task["completedBeforeRemove"] = json!(true);
        assert_eq!(trash_targets_for_task(&task), ["/downloads/song.mp3"]);
    }

    #[test]
    fn preserves_windows_unc_prefix_and_case_insensitive_base_checks() {
        assert_eq!(
            normalize(r"\\server\share\downloads\file.bin"),
            "//server/share/downloads/file.bin"
        );
        assert_eq!(normalize(r"\\server\share\"), "//server/share");
        assert_eq!(normalize("///downloads///a.bin"), "/downloads/a.bin");

        let unc = torrent_trash_targets(
            r"\\server\share\dl",
            "Album",
            &[r"\\server\share\dl\Album\01.flac".to_string()],
        );
        assert_eq!(unc.folder.as_deref(), Some("//server/share/dl/Album"));
        assert_eq!(unc.files, vec![r"\\server\share\dl\Album\01.flac"]);

        assert!(is_inside_base_with_case(
            r"c:\downloads\Album\track.flac",
            r"C:\Downloads",
            true
        ));
        assert!(!is_inside_base_with_case(
            r"c:\downloads",
            r"C:\Downloads",
            true
        ));
        assert!(!is_inside_base_with_case(
            r"c:\downloads\Album\track.flac",
            r"C:\Downloads",
            false
        ));
    }
}
