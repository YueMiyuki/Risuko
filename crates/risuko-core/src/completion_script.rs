use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use risuko_engine::traits::write_file_atomically;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::time::timeout;

const APPROVALS_FILE: &str = "completion-script-approvals.json";
const MAX_COMMAND_CHARS: usize = 400;
const MAX_ARGS_CHARS: usize = 600;
pub const DEFAULT_TIMEOUT_MS: u64 = 30_000;
pub const MAX_TIMEOUT_MS: u64 = 5 * 60_000;
const MAX_OUTPUT_BYTES: usize = 8 * 1024;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ScriptPair {
    pub command: String,
    pub args: String,
}

impl ScriptPair {
    pub fn new(command: &str, args: &str) -> Self {
        Self {
            command: command.trim().to_string(),
            args: args.to_string(),
        }
    }

    pub fn too_long(&self) -> bool {
        self.command.chars().count() > MAX_COMMAND_CHARS
            || self.args.chars().count() > MAX_ARGS_CHARS
    }

    pub fn visible_summary(&self) -> (String, String) {
        (visible(&self.command), visible(&self.args))
    }
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ScriptRunResult {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u128,
    pub timed_out: bool,
    pub message: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
struct ApprovedEntry {
    command: String,
    args: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sha256: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct ApprovalsFile {
    approved: Vec<ApprovedEntry>,
}

pub struct ApprovalStore {
    file: PathBuf,
    approved: Mutex<HashMap<ScriptPair, Option<String>>>,
    declined: Mutex<HashSet<ScriptPair>>,
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}

#[cfg(windows)]
fn windows_pathext() -> Vec<String> {
    let raw = std::env::var("PATHEXT")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| ".EXE;.CMD;.BAT;.COM;.PS1;.VBS".to_string());
    raw.split(';')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|ext| {
            if ext.starts_with('.') {
                ext.to_string()
            } else {
                format!(".{ext}")
            }
        })
        .collect()
}

#[cfg(windows)]
fn resolve_windows_candidate(base: &Path) -> Option<PathBuf> {
    if is_executable_file(base) {
        return Some(base.to_path_buf());
    }
    let base_os = base.as_os_str();
    for ext in windows_pathext() {
        let mut with_ext = base_os.to_os_string();
        with_ext.push(&ext);
        let path = PathBuf::from(with_ext);
        if is_executable_file(&path) {
            return Some(path);
        }
    }
    None
}

fn resolve_command_path(command: &str) -> Option<PathBuf> {
    let trimmed = command.trim();
    if trimmed.is_empty() {
        return None;
    }
    let candidate = Path::new(trimmed);
    if candidate.is_absolute() || trimmed.contains(['/', '\\']) {
        #[cfg(windows)]
        {
            return resolve_windows_candidate(candidate);
        }
        #[cfg(not(windows))]
        {
            return is_executable_file(candidate).then(|| candidate.to_path_buf());
        }
    }
    #[cfg(windows)]
    {
        if let Ok(cwd) = std::env::current_dir() {
            if let Some(found) = resolve_windows_candidate(&cwd.join(trimmed)) {
                return Some(found);
            }
        }
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        #[cfg(windows)]
        {
            if let Some(found) = resolve_windows_candidate(&dir.join(trimmed)) {
                return Some(found);
            }
        }
        #[cfg(not(windows))]
        {
            let direct = dir.join(trimmed);
            if is_executable_file(&direct) {
                return Some(direct);
            }
        }
    }
    None
}

fn hash_command_executable(command: &str) -> Option<String> {
    let path = resolve_command_path(command)?;
    let mut file = std::fs::File::open(path).ok()?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 8192];
    loop {
        let n = std::io::Read::read(&mut file, &mut buf).ok()?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for b in digest {
        let _ = write!(hex, "{b:02x}");
    }
    Some(hex)
}

impl ApprovalStore {
    pub fn open_in(config_dir: &Path) -> Self {
        let file = config_dir.join(APPROVALS_FILE);
        let approved = load_approvals(&file);
        Self {
            file,
            approved: Mutex::new(approved),
            declined: Mutex::default(),
        }
    }

    pub fn is_approved(&self, pair: &ScriptPair) -> bool {
        let Some(stored_hash) = self.stored_hash(pair) else {
            return false;
        };
        let current_hash = hash_command_executable(&pair.command);
        hashes_match(stored_hash.as_deref(), current_hash.as_deref())
    }

    pub async fn is_approved_async(&self, pair: &ScriptPair) -> bool {
        let Some(stored_hash) = self.stored_hash(pair) else {
            return false;
        };
        let command = pair.command.clone();
        let current_hash = tokio::task::spawn_blocking(move || hash_command_executable(&command))
            .await
            .ok()
            .flatten();
        hashes_match(stored_hash.as_deref(), current_hash.as_deref())
    }

    fn stored_hash(&self, pair: &ScriptPair) -> Option<Option<String>> {
        let guard = self.approved.lock().unwrap_or_else(PoisonError::into_inner);
        guard.get(pair).cloned()
    }

    pub fn is_declined(&self, pair: &ScriptPair) -> bool {
        self.declined
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(pair)
    }

    pub fn approve(&self, pair: &ScriptPair) -> Result<(), String> {
        if pair.too_long() {
            return Err("Completion script exceeds maximum allowed length".to_string());
        }
        let sha256 = hash_command_executable(&pair.command);
        let mut list: Vec<ApprovedEntry> = {
            let mut map = self.approved.lock().unwrap_or_else(PoisonError::into_inner);
            map.insert(pair.clone(), sha256);
            map.iter()
                .map(|(p, h)| ApprovedEntry {
                    command: p.command.clone(),
                    args: p.args.clone(),
                    sha256: h.clone(),
                })
                .collect()
        };
        self.declined
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(pair);
        list.sort();
        let data = serde_json::to_vec_pretty(&ApprovalsFile { approved: list })
            .map_err(|e| format!("Failed to serialize approvals: {e}"))?;
        write_file_atomically(&self.file, &data)
    }

    pub fn decline(&self, pair: &ScriptPair) {
        self.declined
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(pair.clone());
    }

    pub fn clear(&self) {
        self.approved
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        self.declined
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
        let _ = std::fs::remove_file(&self.file);
    }
}

fn hashes_match(stored: Option<&str>, current: Option<&str>) -> bool {
    matches!((stored, current), (Some(expected), Some(actual)) if expected == actual)
}

fn load_approvals(file: &Path) -> HashMap<ScriptPair, Option<String>> {
    let Ok(bytes) = std::fs::read(file) else {
        return HashMap::new();
    };
    serde_json::from_slice::<ApprovalsFile>(&bytes)
        .map(|f| {
            f.approved
                .into_iter()
                .map(|e| {
                    (
                        ScriptPair {
                            command: e.command,
                            args: e.args,
                        },
                        e.sha256,
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

fn visible(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control()
                || matches!(
                    c,
                    '\u{061c}'
                        | '\u{200b}'..='\u{200f}'
                        | '\u{2028}'..='\u{202e}'
                        | '\u{2060}'..='\u{2064}'
                        | '\u{2066}'..='\u{2069}'
                        | '\u{feff}'
                ) =>
            {
                let _ = write!(out, "\\u{{{:04x}}}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out
}

pub fn build_script_args(template: &str, path: &str, hash: &str, status: &str) -> Vec<String> {
    template
        .split_whitespace()
        .map(|tok| {
            tok.replace("{hash}", hash)
                .replace("{status}", status)
                .replace("{path}", path)
        })
        .collect()
}

pub async fn run_script(
    command: &str,
    args_template: &str,
    path: &str,
    hash: &str,
    status: &str,
    timeout_ms: Option<u64>,
) -> ScriptRunResult {
    let start = Instant::now();
    let timeout_ms = timeout_ms
        .unwrap_or(DEFAULT_TIMEOUT_MS)
        .clamp(1_000, MAX_TIMEOUT_MS);
    let args = build_script_args(args_template, path, hash, status);
    let mut cmd = Command::new(command.trim());
    cmd.args(&args)
        .env("RISUKO_PATH", path)
        .env("RISUKO_HASH", hash)
        .env("RISUKO_STATUS", status)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true);

    let mut child = match cmd.spawn() {
        Ok(c) => c,
        Err(e) => {
            return ScriptRunResult {
                success: false,
                exit_code: None,
                stdout: String::new(),
                stderr: String::new(),
                duration_ms: start.elapsed().as_millis(),
                timed_out: false,
                message: Some(format!("spawn failed: {e}")),
            }
        }
    };

    let mut out_pipe = child.stdout.take();
    let mut err_pipe = child.stderr.take();
    let out_buf_shared = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::<u8>::new()));
    let err_buf_shared = std::sync::Arc::new(tokio::sync::Mutex::new(Vec::<u8>::new()));
    let out_buf_task = out_buf_shared.clone();
    let err_buf_task = err_buf_shared.clone();

    let work = async {
        let out_fut = async {
            if let Some(ref mut pipe) = out_pipe {
                let mut chunk = [0u8; 2048];
                loop {
                    match pipe.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let mut guard = out_buf_task.lock().await;
                            let remaining = (MAX_OUTPUT_BYTES + 1).saturating_sub(guard.len());
                            if remaining > 0 {
                                guard.extend_from_slice(&chunk[..n.min(remaining)]);
                            }
                        }
                    }
                }
            }
        };
        let err_fut = async {
            if let Some(ref mut pipe) = err_pipe {
                let mut chunk = [0u8; 2048];
                loop {
                    match pipe.read(&mut chunk).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => {
                            let mut guard = err_buf_task.lock().await;
                            let remaining = (MAX_OUTPUT_BYTES + 1).saturating_sub(guard.len());
                            if remaining > 0 {
                                guard.extend_from_slice(&chunk[..n.min(remaining)]);
                            }
                        }
                    }
                }
            }
        };
        let (_, _, exit) = tokio::join!(out_fut, err_fut, child.wait());
        exit
    };

    match timeout(Duration::from_millis(timeout_ms), work).await {
        Ok(exit) => {
            let exit_code = exit.ok().and_then(|s| s.code());
            let out_buf = out_buf_shared.lock().await;
            let err_buf = err_buf_shared.lock().await;
            ScriptRunResult {
                success: exit_code == Some(0),
                exit_code,
                stdout: format_capped(&out_buf),
                stderr: format_capped(&err_buf),
                duration_ms: start.elapsed().as_millis(),
                timed_out: false,
                message: None,
            }
        }
        Err(_) => {
            let _ = child.kill().await;
            let out_buf = out_buf_shared.lock().await;
            let err_buf = err_buf_shared.lock().await;
            ScriptRunResult {
                success: false,
                exit_code: None,
                stdout: format_capped(&out_buf),
                stderr: format_capped(&err_buf),
                duration_ms: start.elapsed().as_millis(),
                timed_out: true,
                message: Some(format!("script timed out after {timeout_ms}ms")),
            }
        }
    }
}

fn format_capped(buf: &[u8]) -> String {
    if buf.len() > MAX_OUTPUT_BYTES {
        let mut s = String::from_utf8_lossy(&buf[..MAX_OUTPUT_BYTES]).into_owned();
        s.push_str("\n...[truncated]");
        s
    } else {
        String::from_utf8_lossy(buf).into_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn approval_store_persists_pairs() {
        let dir = tempfile::tempdir().unwrap();
        let store = ApprovalStore::open_in(dir.path());
        let exe = std::env::current_exe().unwrap();
        let pair = ScriptPair::new(&exe.to_string_lossy(), "{path}");
        assert!(!store.is_approved(&pair));
        store.approve(&pair).unwrap();
        assert!(store.is_approved(&pair));
        let reloaded = ApprovalStore::open_in(dir.path());
        assert!(reloaded.is_approved(&pair));
    }

    #[tokio::test]
    async fn approval_store_rejects_unresolved_and_non_executable_commands() {
        let dir = tempfile::tempdir().unwrap();
        let store = ApprovalStore::open_in(dir.path());
        let missing = ScriptPair::new("/nonexistent/risuko-missing-script", "{path}");
        store.approve(&missing).unwrap();
        assert!(!store.is_approved(&missing));
        assert!(!store.is_approved_async(&missing).await);

        let script = dir.path().join("hook.sh");
        std::fs::write(&script, "#!/bin/sh\necho ok\n").unwrap();
        let pair = ScriptPair::new(&script.to_string_lossy(), "{path}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644)).unwrap();
            store.approve(&pair).unwrap();
            assert!(!store.is_approved(&pair));
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        store.approve(&pair).unwrap();
        assert!(store.is_approved_async(&pair).await);

        std::fs::write(&script, "#!/bin/sh\necho tampered\n").unwrap();
        assert!(!store.is_approved_async(&pair).await);
    }
}
