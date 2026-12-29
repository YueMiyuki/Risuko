use std::io::{IsTerminal, Write};

use serde_json::Value;

use crate::say;

const MISSING_PARTS: &str = "Some parts are missing: the server did not send them";

pub fn number(value: &Value, key: &str) -> u64 {
    value
        .get(key)
        .and_then(|v| v.as_str().and_then(|s| s.parse().ok()).or(v.as_u64()))
        .unwrap_or(0)
}

pub fn text<'a>(value: &'a Value, key: &str, fallback: &'a str) -> &'a str {
    value.get(key).and_then(Value::as_str).unwrap_or(fallback)
}

pub fn size(bytes: u64) -> String {
    for (unit, name) in [
        (1u64 << 40, "TB"),
        (1 << 30, "GB"),
        (1 << 20, "MB"),
        (1 << 10, "KB"),
    ] {
        if bytes >= unit {
            return format!("{:.1} {name}", bytes as f64 / unit as f64);
        }
    }
    format!("{bytes} B")
}

pub fn speed(bytes_per_sec: u64) -> String {
    if bytes_per_sec == 0 {
        return "-".to_string();
    }
    format!("{}/s", size(bytes_per_sec))
}

pub fn shortened(name: &str, limit: usize) -> String {
    if name.chars().count() <= limit {
        return name.to_string();
    }
    let kept: String = name.chars().take(limit - 3).collect();
    format!("{kept}...")
}

pub fn task_name(task: &Value) -> Option<String> {
    if let Some(name) = task["bittorrent"]["info"]["name"].as_str() {
        return Some(name.to_string());
    }
    let path = task["files"][0]["path"].as_str()?;
    let name = std::path::Path::new(path).file_name()?.to_string_lossy();
    let name = name.strip_suffix(".part").unwrap_or(&name);
    Some(name.to_string()).filter(|name| !name.is_empty())
}

pub fn warn_if_missing_parts(task: &Value, label: &str) {
    if task.get("missingParts").and_then(Value::as_bool) == Some(true) {
        say!("{label}{MISSING_PARTS}");
    }
}

fn percent(completed: u64, total: u64) -> String {
    let done = completed as f64 / total.max(1) as f64 * 100.0;
    format!("{:.1}%", if total > 0 { done } else { 0.0 })
}

pub fn task_table(tasks: &[Value]) {
    const GID: usize = 16;
    let width = GID + 2;
    say!(
        "{:<width$} {:<10} {:<30} {:>9} {:>12} {:>10}",
        "GID",
        "Status",
        "Name",
        "Progress",
        "Speed",
        "Size"
    );
    say!("{}", "-".repeat(width + 75));
    for task in tasks {
        let gid: String = text(task, "gid", "-").chars().take(GID).collect();
        let total = number(task, "totalLength");
        let name = task_name(task).unwrap_or_else(|| "-".into());
        say!(
            "{:<width$} {:<10} {:<30} {:>9} {:>12} {:>10}",
            gid,
            text(task, "status", "-"),
            shortened(&name, 28),
            percent(number(task, "completedLength"), total),
            speed(number(task, "downloadSpeed")),
            size(total),
        );
    }
}

pub fn task_detail(task: &Value) {
    let total = number(task, "totalLength");
    let completed = number(task, "completedLength");
    let name = task_name(task).unwrap_or_else(|| "-".into());
    say!("GID:       {}", text(task, "gid", "-"));
    say!("Name:      {name}");
    say!("Status:    {}", text(task, "status", "-"));
    say!("Size:      {}", size(total));
    say!(
        "Completed: {} ({})",
        size(completed),
        percent(completed, total)
    );
    say!("DL Speed:  {}", speed(number(task, "downloadSpeed")));
    say!("UL Speed:  {}", speed(number(task, "uploadSpeed")));
    let error = text(task, "errorMessage", "");
    if !error.is_empty() {
        say!("Error:     {error}");
    }
    warn_if_missing_parts(task, "Warning:   ");
}

pub struct StatusLine<W> {
    out: W,
    is_terminal: bool,
    width: usize,
}

impl<W: Write + IsTerminal> StatusLine<W> {
    pub fn new(out: W) -> Self {
        let is_terminal = out.is_terminal();
        Self {
            out,
            is_terminal,
            width: 0,
        }
    }

    pub fn show(&mut self, line: &str) {
        if !self.is_terminal {
            return;
        }
        let width = line.chars().count();
        let rest = self.width.saturating_sub(width);
        let _ = write!(self.out, "\r{line}{:rest$}", "");
        let _ = self.out.flush();
        self.width = width;
    }

    pub fn end(&mut self) {
        if self.width > 0 {
            let _ = writeln!(self.out);
            self.width = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_torrent_is_named_after_itself_not_its_first_file() {
        let mut task = json!({"files": [{"path": "/d/Album/cover.jpg.part"}]});
        assert_eq!(task_name(&task).as_deref(), Some("cover.jpg"));
        task["bittorrent"] = json!({"info": {"name": "Album"}});
        assert_eq!(task_name(&task).as_deref(), Some("Album"));
    }
}
