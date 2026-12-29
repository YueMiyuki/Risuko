use std::path::Path;

const DEFAULTS: &str = "Default Applications";
const ADDED: &str = "Added Associations";
const REMOVED: &str = "Removed Associations";

fn group_of(line: &str) -> Option<&str> {
    line.trim().strip_prefix('[')?.strip_suffix(']')
}

fn entry_of(line: &str) -> Option<(&str, &str)> {
    let line = line.trim();
    if line.starts_with('#') {
        return None;
    }
    let (key, value) = line.split_once('=')?;
    Some((key.trim(), value.trim()))
}

fn ids_of(value: &str) -> Vec<String> {
    value
        .split(';')
        .map(str::trim)
        .filter(|id| !id.is_empty())
        .map(str::to_string)
        .collect()
}

fn list_of(content: &str, group: &str, key: &str) -> Vec<String> {
    let mut current = "";
    for line in content.lines() {
        if let Some(name) = group_of(line) {
            current = name;
        } else if current == group {
            if let Some((found, value)) = entry_of(line) {
                if found == key {
                    return ids_of(value);
                }
            }
        }
    }
    Vec::new()
}

fn with_list(
    content: &str,
    group: &str,
    key: &str,
    change: impl FnOnce(Vec<String>) -> Vec<String>,
) -> String {
    let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
    let mut current = String::new();
    let mut entry_at = None;
    let mut group_end = None;
    for (index, line) in lines.iter().enumerate() {
        if let Some(name) = group_of(line) {
            current = name.to_string();
            if current == group && group_end.is_none() {
                group_end = Some(index + 1);
            }
        } else if current == group {
            if entry_at.is_none() && entry_of(line).is_some_and(|(found, _)| found == key) {
                entry_at = Some(index);
            }
            if !line.trim().is_empty() {
                group_end = Some(index + 1);
            }
        }
    }
    let existing = entry_at
        .and_then(|index| entry_of(&lines[index]).map(|(_, value)| ids_of(value)))
        .unwrap_or_default();
    let next = change(existing);
    let rendered = (!next.is_empty()).then(|| format!("{key}={};", next.join(";")));
    match (entry_at, rendered) {
        (Some(index), Some(line)) => lines[index] = line,
        (Some(index), None) => {
            lines.remove(index);
        }
        (None, Some(line)) => match group_end {
            Some(index) => lines.insert(index, line),
            None => {
                if lines.last().is_some_and(|last| !last.trim().is_empty()) {
                    lines.push(String::new());
                }
                lines.push(format!("[{group}]"));
                lines.push(line);
            }
        },
        (None, None) => {}
    }
    let mut out = lines.join("\n");
    if !out.is_empty() {
        out.push('\n');
    }
    out
}

fn without(list: Vec<String>, ours: &[String]) -> Vec<String> {
    list.into_iter().filter(|id| !ours.contains(id)).collect()
}

// A file that is there but cannot be read must not be written over
pub fn read(path: &Path) -> Result<String, String> {
    match std::fs::read_to_string(path) {
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        read => read.map_err(|err| format!("{}: {err}", path.display())),
    }
}

pub fn default_of(content: &str, mime: &str) -> Option<String> {
    list_of(content, DEFAULTS, mime).into_iter().next()
}

pub fn claim(content: &str, mime: &str, ours: &[String], preferred: &str) -> String {
    let content = with_list(content, REMOVED, mime, |list| without(list, ours));
    with_list(&content, DEFAULTS, mime, |list| {
        let mut next = vec![preferred.to_string()];
        next.extend(without(list, ours));
        next
    })
}

pub fn release(content: &str, mime: &str, ours: &[String]) -> String {
    let content = with_list(content, DEFAULTS, mime, |list| without(list, ours));
    let content = with_list(&content, ADDED, mime, |list| without(list, ours));
    with_list(&content, REMOVED, mime, |list| {
        let mut next = without(list, ours);
        next.extend(ours.iter().cloned());
        next
    })
}

pub fn hand_over(content: &str, mime: &str, other: &str) -> String {
    with_list(content, DEFAULTS, mime, |list| {
        let mut next = vec![other.to_string()];
        next.extend(list.into_iter().filter(|id| id != other));
        next
    })
}

fn entry_value<'a>(desktop_entry: &'a str, key: &str) -> Option<&'a str> {
    let mut in_entry = false;
    for line in desktop_entry.lines() {
        if let Some(name) = group_of(line) {
            in_entry = name == "Desktop Entry";
        } else if in_entry {
            if let Some((found, value)) = entry_of(line) {
                if found == key {
                    return Some(value);
                }
            }
        }
    }
    None
}

pub fn exec_program(desktop_entry: &str) -> Option<String> {
    let value = entry_value(desktop_entry, "Exec")?;
    let program = match value.strip_prefix('"') {
        Some(quoted) => quoted.split('"').next()?,
        None => value.split_whitespace().next()?,
    };
    Some(program.to_string())
}

pub fn declares(desktop_entry: &str, mime: &str) -> bool {
    entry_value(desktop_entry, "Hidden") != Some("true")
        && entry_value(desktop_entry, "MimeType")
            .is_some_and(|value| value.split(';').any(|listed| listed.trim() == mime))
}

pub fn launches(desktop_entry: &str, exe_name: &str, appimage: Option<&str>) -> bool {
    exec_program(desktop_entry).is_some_and(|program| {
        appimage.is_some_and(|path| path == program) || program.rsplit('/').next() == Some(exe_name)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mimeapps_claim_release_and_handover_round_trip() {
        let ours = vec!["app.risuko.Risuko.desktop".to_string()];
        let claimed = claim("", "x-scheme-handler/magnet", &ours, &ours[0]);
        assert_eq!(
            default_of(&claimed, "x-scheme-handler/magnet").as_deref(),
            Some("app.risuko.Risuko.desktop")
        );
        let released = release(&claimed, "x-scheme-handler/magnet", &ours);
        assert_eq!(default_of(&released, "x-scheme-handler/magnet"), None);
        assert!(released.contains("[Removed Associations]"));
        let handed = hand_over(&released, "x-scheme-handler/magnet", "other.desktop");
        assert_eq!(
            default_of(&handed, "x-scheme-handler/magnet").as_deref(),
            Some("other.desktop")
        );
        let entry = "[Desktop Entry]\nExec=/usr/bin/risuko %U\nMimeType=x-scheme-handler/magnet;\n";
        assert!(declares(entry, "x-scheme-handler/magnet"));
        assert!(launches(entry, "risuko", None));
        assert!(!declares(entry, "x-scheme-handler/ed2k"));
    }

    #[test]
    fn only_a_missing_file_reads_as_empty() {
        let dir = tempfile::tempdir().expect("folder");
        let file = dir.path().join("mimeapps.list");
        assert_eq!(read(&file), Ok(String::new()));
        std::fs::write(&file, b"# caf\xe9\n").expect("write");
        assert!(read(&file).is_err());
    }
}
