use super::*;

// What an edit asks for, after it was read and cleaned
#[derive(Clone, Default)]
pub(in crate::engine::manager) struct Changes {
    pub uris: Option<Vec<String>>,
    pub dir: Option<String>,
    pub out: Option<String>,
    pub trackers: Vec<String>,
    pub options: Option<Map<String, Value>>,
}

#[derive(Default)]
pub(in crate::engine::manager) struct Applied {
    pub path_changed: bool,
    pub uris_changed: bool,
    pub primary_uri_changed: bool,
    pub options_need_restart: bool,
    pub added_trackers: Vec<String>,
}

const RESTART_OPTION_KEYS: &[&str] = &[
    "split",
    "max-download-limit",
    "header",
    "all-proxy",
    "proxy",
    "no-proxy",
    "user-agent",
    "referer",
    "cookie",
    "max-connection-per-server",
    "min-split-size",
    "checksum",
    "ftp-user",
    "ftp-passwd",
    "sftp-private-key",
    "sftp-private-key-passphrase",
    crate::engine::saved_login::OPTION,
];

impl Changes {
    pub(super) fn parse(patch: TaskPatch) -> Result<Self, String> {
        let trackers = patch.trackers.unwrap_or_default();
        let has_trackers = trackers.iter().any(|s| !s.trim().is_empty());
        let has_options = patch.options.as_ref().is_some_and(|o| !o.is_empty());
        let has_links = patch.uris.is_some() || patch.dir.is_some() || patch.out.is_some();
        if !has_links && !has_trackers && !has_options {
            return Err("No changes in patch".to_string());
        }
        for key in patch.options.iter().flat_map(Map::keys) {
            if crate::config::keys::is_startup_only(key) {
                return Err(format!(
                    "Option '{key}' can only be changed by restarting the engine"
                ));
            }
        }
        let uris = patch.uris.map(clean_uris).transpose()?;
        let dir = patch.dir.map(|d| d.trim().to_string());
        if dir.as_deref() == Some("") {
            return Err("dir must not be empty".to_string());
        }
        // Cleaned once the task's kind says which names it may take
        let out = patch.out.map(|o| o.trim().to_string());
        if out.as_deref() == Some("") {
            return Err("out must not be empty".to_string());
        }
        Ok(Self {
            uris,
            dir,
            out,
            trackers: risuko_bt::torrent::split_tracker_lists(trackers),
            options: patch.options,
        })
    }
}

fn clean_uris(uris: Vec<String>) -> Result<Vec<String>, String> {
    if uris.iter().any(|u| u.trim().contains(['\r', '\n'])) {
        return Err("URIs must not contain line breaks".to_string());
    }
    let cleaned: Vec<String> = uris
        .iter()
        .map(|u| u.trim().to_string())
        .filter(|u| !u.is_empty())
        .collect();
    if cleaned.is_empty() {
        return Err("uris must contain at least one non-empty URL".to_string());
    }
    decode_thunder_http_uris(cleaned)
}

pub(in crate::engine::manager) fn refresh_persisted_file_paths(task: &mut DownloadTask) {
    let file_count = task.files.len();
    let task_dir = task.dir.clone();
    let task_out = task.out.clone();
    let has_finished_files = matches!(task.kind, TaskKind::Metalink | TaskKind::Usenet);
    for file in &mut task.files {
        // Nobody moves it, and another file may already have its name in the new folder
        if has_finished_files && file.has_all_bytes() {
            continue;
        }
        let current_name = Path::new(&file.path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let from_path = current_name
            .strip_suffix(".part")
            .unwrap_or(current_name.as_str());
        let display_out = if file_count == 1 && !task_out.is_empty() {
            task_out.strip_suffix(".part").unwrap_or(task_out.as_str())
        } else {
            from_path
        };
        if display_out.is_empty() {
            continue;
        }
        file.path = format!("{task_dir}/{display_out}");
    }
}

impl Changes {
    pub(super) fn apply_to(self, task: &mut DownloadTask) -> Applied {
        apply_task_patch(
            task,
            self.uris,
            self.dir,
            self.out,
            &self.trackers,
            self.options,
        )
    }
}

pub(in crate::engine::manager) fn apply_task_patch(
    task: &mut DownloadTask,
    uris: Option<Vec<String>>,
    dir: Option<String>,
    out: Option<String>,
    trackers: &[String],
    options: Option<Map<String, Value>>,
) -> Applied {
    let mut applied = Applied::default();
    if let Some(uris) = uris.filter(|uris| *uris != task.uris) {
        applied.uris_changed = true;
        applied.primary_uri_changed = uris.first() != task.uris.first();
        set_uris(task, uris);
    }

    applied.path_changed |= set_path(task, dir, out);
    if applied.path_changed {
        refresh_persisted_file_paths(task);
        task.options
            .insert("dir".into(), Value::String(task.dir.clone()));
        if !task.out.is_empty() {
            task.options
                .insert("out".into(), Value::String(task.out.clone()));
        }
    }

    if let Some(options) = options {
        set_options(task, options, &mut applied);
    }
    if applied.path_changed || applied.primary_uri_changed {
        task.missing_parts = false;
    }
    applied.added_trackers = add_trackers(task, trackers);
    applied
}

fn set_uris(task: &mut DownloadTask, uris: Vec<String>) {
    task.uris = uris;
    task.mirror_progress.clear();
    let links = FileUri::list(&task.uris);
    if let Some(file) = task.files.first_mut() {
        file.uris = links;
    } else if !links.is_empty() {
        task.files.push(DownloadFile {
            uris: links,
            ..DownloadFile::only(task.final_path_or_link(), 0, &[])
        });
    }
}

fn set_path(task: &mut DownloadTask, dir: Option<String>, out: Option<String>) -> bool {
    let mut has_changed = false;
    if let Some(dir) = dir.filter(|dir| *dir != task.dir) {
        task.dir = dir;
        has_changed = true;
    }
    if let Some(out) = out.filter(|out| *out != task.out) {
        task.out = out;
        has_changed = true;
    }
    has_changed
}

fn set_options(task: &mut DownloadTask, mut options: Map<String, Value>, applied: &mut Applied) {
    if matches!(task.kind, TaskKind::Ed2k | TaskKind::Torrent) {
        normalize_seed_limits(&mut options, Some(&task.options));
    }
    let mut has_moved = false;
    for (key, value) in options {
        let is_restart_key = RESTART_OPTION_KEYS.contains(&key.as_str());
        if value.is_null() {
            applied.options_need_restart |= task.options.remove(&key).is_some() && is_restart_key;
            continue;
        }
        applied.options_need_restart |= is_restart_key && task.options.get(&key) != Some(&value);
        let text = value.as_str().map(str::trim).filter(|s| !s.is_empty());
        match (key.as_str(), text) {
            ("dir", Some(dir)) => has_moved |= set_path(task, Some(dir.to_string()), None),
            ("out", Some(out)) => {
                let out = Some(http::sanitize_filename(out)).filter(|out| !out.is_empty());
                has_moved |= set_path(task, None, out);
            }
            _ => {}
        }
        task.options.insert(key, value);
    }
    if has_moved {
        applied.path_changed = true;
        refresh_persisted_file_paths(task);
    }
}

fn add_trackers(task: &mut DownloadTask, trackers: &[String]) -> Vec<String> {
    if trackers.is_empty() {
        return Vec::new();
    }
    let mut known: HashSet<String> = task.bt_announce_list.iter().flatten().cloned().collect();
    if let Some(raw) = task.options.get("bt-tracker").and_then(Value::as_str) {
        known.extend(risuko_bt::torrent::split_tracker_list(raw).map(str::to_string));
    }
    let added: Vec<String> = trackers
        .iter()
        .filter(|url| known.insert((*url).clone()))
        .cloned()
        .collect();
    if !added.is_empty() {
        task.bt_announce_list.push(added.clone());
        task.options.insert(
            "bt-tracker".into(),
            Value::String(unique_tracker_urls(&task.bt_announce_list).join("\n")),
        );
    }
    added
}
