use super::*;

pub(super) fn normalize_select_file(value: &Value) -> Result<Option<String>, String> {
    let selection = match value {
        Value::String(s) => s.clone(),
        Value::Number(n) => n.to_string(),
        Value::Null => String::new(),
        _ => return Ok(None),
    };
    if !selection.trim().is_empty() && torrent::parse_select_file(&selection).is_none() {
        return Err(format!("Invalid select-file value: {selection}"));
    }
    Ok(Some(selection))
}

fn wanted_files(options: &Map<String, Value>, file_count: usize) -> Option<HashSet<usize>> {
    let raw = options
        .get("select-file")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    if raw.is_empty() {
        return None;
    }
    torrent::parse_select_file(raw)
        .and_then(|indices| torrent::selection_within(indices, file_count))
}

pub(in crate::engine::manager) fn apply_select_file(
    files: &mut [DownloadFile],
    options: &Map<String, Value>,
) {
    let wanted = wanted_files(options, files.len());
    for (i, f) in files.iter_mut().enumerate() {
        f.selected = wanted.as_ref().is_none_or(|set| set.contains(&i));
    }
}

pub(in crate::engine::manager) fn selects_unfinished_files(
    files: &[DownloadFile],
    options: &Map<String, Value>,
) -> bool {
    let wanted = wanted_files(options, files.len());
    files
        .iter()
        .enumerate()
        .filter(|(i, _)| wanted.as_ref().is_none_or(|set| set.contains(i)))
        .any(|(_, f)| f.completed_length < f.length)
}
