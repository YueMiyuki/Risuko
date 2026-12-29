use std::collections::HashSet;

use risuko_engine::engine::task::TaskPatch;
use serde_json::{Map, Value};

use crate::ui::dialogs::task_options::Values;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Draft {
    // The primary link first, then the mirrors
    pub uris: Vec<String>,
    pub name: String,
    pub dir: String,
    // Before the edit the trackers of the task, after it what was typed
    pub trackers: Vec<String>,
    // The select-file option, absent while the task has no files to choose
    pub select: Option<String>,
    pub values: Values,
}

pub fn tracker_lines(text: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let lines = text.split(['\r', '\n', ',']).map(str::trim);
    lines
        .filter(|line| !line.is_empty() && seen.insert(line.to_ascii_lowercase()))
        .map(str::to_string)
        .collect()
}

pub fn is_new_link(uris: &[String], link: &str) -> bool {
    !link.is_empty() && !uris.iter().any(|known| known.eq_ignore_ascii_case(link))
}

pub fn patch(before: &Draft, after: &Draft) -> TaskPatch {
    let changed = |before: &String, after: &String| (before != after).then(|| after.clone());
    let trackers: Vec<String> = after
        .trackers
        .iter()
        .filter(|typed| is_new_link(&before.trackers, typed))
        .cloned()
        .collect();
    let mut options = Map::new();
    after.values.changes(&before.values, &mut options);
    if let Some(select) = after
        .select
        .as_ref()
        .filter(|_| after.select != before.select)
    {
        options.insert("select-file".into(), Value::String(select.clone()));
    }
    TaskPatch {
        uris: (before.uris != after.uris).then(|| after.uris.clone()),
        dir: changed(&before.dir, &after.dir),
        out: changed(&before.name, &after.name),
        trackers: (!trackers.is_empty()).then_some(trackers),
        options: (!options.is_empty()).then_some(options),
    }
}

pub fn is_empty(patch: &TaskPatch) -> bool {
    patch.uris.is_none()
        && patch.dir.is_none()
        && patch.out.is_none()
        && patch.trackers.is_none()
        && patch.options.is_none()
}

// Trackers, the chosen files and the seeding rule are taken over by a running task
pub fn restarts(patch: &TaskPatch) -> bool {
    let is_live = |key: &String| {
        matches!(
            key.as_str(),
            "select-file" | "keep-seeding" | "seed-ratio" | "seed-time"
        )
    };
    let options = patch.options.iter().flatten();
    patch.uris.is_some()
        || patch.dir.is_some()
        || patch.out.is_some()
        || options.into_iter().any(|(key, _)| !is_live(key))
}
