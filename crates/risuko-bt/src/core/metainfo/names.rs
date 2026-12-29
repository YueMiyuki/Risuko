use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

use risuko_util::{is_invisible_format_char, is_windows_device_name, truncate_filename};

use super::TorrentMetaInfo;

// The longest name a file system takes: UTF-16 units on Windows and Apple, bytes elsewhere
const MAX_NAME: usize = 255;

pub(crate) fn is_parts_dir_name(s: &str) -> bool {
    s.trim_end_matches(['.', ' '])
        .eq_ignore_ascii_case(crate::storage::PARTS_DIR)
}

pub(crate) fn is_safe_component(s: &str) -> bool {
    if s.is_empty()
        || s == "."
        || s == ".."
        || s.contains(['/', '\\', '\0'])
        || is_parts_dir_name(s)
    {
        return false;
    }
    let b = s.as_bytes();
    !(cfg!(windows) && b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':')
}

fn name_length(name: &str) -> usize {
    if cfg!(any(windows, target_vendor = "apple")) {
        name.encode_utf16().count()
    } else {
        name.len()
    }
}

fn trim_windows_tail(name: &mut String) {
    name.truncate(name.trim_end_matches(['.', ' ']).len());
    if name.is_empty() {
        name.push('_');
    }
}

// The legacy form is what earlier versions wrote, so a file they made is still found
fn sanitize_windows(s: &str, is_legacy: bool) -> String {
    let mut out: String = s
        .chars()
        .map(|c| {
            if c.is_control()
                || (!is_legacy && is_invisible_format_char(c))
                || matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*')
            {
                '_'
            } else {
                c
            }
        })
        .collect();
    trim_windows_tail(&mut out);
    // A leading space makes an ordinary file of it, earlier versions also let "CON .txt" be
    let is_spaced = |stem: &str| stem.ends_with(char::is_whitespace);
    if !out.starts_with(char::is_whitespace)
        && is_windows_device_name(&out)
        && !(is_legacy && out.split('.').next().is_some_and(is_spaced))
    {
        out.insert(0, '_');
    }
    out
}

pub fn sanitize_windows_component(s: &str) -> String {
    sanitize_windows(s, false)
}

// The name a torrent component gets on disk
pub fn fs_component(s: &str) -> Cow<'_, str> {
    let clean = if cfg!(windows) {
        Cow::Owned(sanitize_windows_component(s))
    } else if s.chars().any(is_invisible_format_char) {
        Cow::Owned(s.replace(is_invisible_format_char, "_"))
    } else {
        Cow::Borrowed(s)
    };
    if name_length(&clean) <= MAX_NAME {
        return clean;
    }
    // Bytes are never fewer than UTF-16 units, so this fits either way of counting
    let mut short = truncate_filename(&clean, MAX_NAME);
    if cfg!(windows) {
        trim_windows_tail(&mut short);
    }
    Cow::Owned(short)
}

pub fn legacy_fs_component(s: &str) -> Cow<'_, str> {
    if cfg!(windows) {
        Cow::Owned(sanitize_windows(s, true))
    } else {
        Cow::Borrowed(s)
    }
}

pub(super) fn storage_ignores_case() -> bool {
    cfg!(any(windows, target_os = "macos", target_os = "android"))
}

pub(super) fn disk_path_key(path: &[String]) -> String {
    let joined = path
        .iter()
        .map(|c| fs_component(c))
        .collect::<Vec<_>>()
        .join("/");
    if storage_ignores_case() {
        joined.to_lowercase()
    } else {
        joined
    }
}

// `name (n).ext`, with the stem cut so that the number survives the length limit
pub(super) fn numbered_name(name: &str, n: usize) -> String {
    let dot = name.rfind('.').filter(|&dot| dot > 0);
    let (stem, ext) = name.split_at(dot.unwrap_or(name.len()));
    let numbered = format!("{stem} ({n}){ext}");
    if name_length(&numbered) <= MAX_NAME {
        return numbered;
    }
    // What follows a dot far from the end is no extension to keep
    let (stem, ext) = if ext.len() <= 32 {
        (stem, ext)
    } else {
        (name, "")
    };
    let tail = format!(" ({n}){ext}");
    let stem = truncate_filename(stem, MAX_NAME.saturating_sub(tail.len()));
    format!("{stem}{tail}")
}

// Numbers later paths that would land on the same file or folder on disk
pub fn dedupe_paths(paths: &mut [Vec<String>], skip: &[bool]) {
    let is_skipped: Vec<bool> = (0..paths.len())
        .map(|i| skip.get(i).copied().unwrap_or(false) || paths[i].is_empty())
        .collect();
    let counted = || (0..paths.len()).filter(|&i| !is_skipped[i]);
    let mut taken: HashSet<String> = counted().map(|i| disk_path_key(&paths[i])).collect();
    let folders: HashSet<String> = counted()
        .flat_map(|i| (1..paths[i].len()).map(move |depth| (i, depth)))
        .map(|(i, depth)| disk_path_key(&paths[i][..depth]))
        .collect();
    let mut seen: HashSet<String> = HashSet::with_capacity(taken.len());
    let mut next_suffix: HashMap<String, usize> = HashMap::new();
    for (path, _) in paths
        .iter_mut()
        .zip(&is_skipped)
        .filter(|(_, skip)| !**skip)
    {
        let key = disk_path_key(path);
        if !seen.contains(&key) && !folders.contains(&key) {
            seen.insert(key);
            continue;
        }
        let Some(last) = path.last().cloned() else {
            continue;
        };
        let next = next_suffix.entry(key).or_insert(1);
        loop {
            let mut candidate = path.clone();
            if let Some(slot) = candidate.last_mut() {
                *slot = numbered_name(&last, *next);
            }
            *next += 1;
            let candidate_key = disk_path_key(&candidate);
            if !folders.contains(&candidate_key) && taken.insert(candidate_key.clone()) {
                seen.insert(candidate_key);
                *path = candidate;
                break;
            }
        }
    }
}

pub(super) fn dedupe_file_list(files: &mut [TorrentMetaInfo]) {
    let skip: Vec<bool> = files.iter().map(|f| f.padding).collect();
    let mut paths: Vec<Vec<String>> = files
        .iter_mut()
        .map(|f| std::mem::take(&mut f.path))
        .collect();
    dedupe_paths(&mut paths, &skip);
    for (file, path) in files.iter_mut().zip(paths) {
        file.path = path;
    }
}
