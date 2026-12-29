use std::collections::{HashMap, HashSet};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};

use risuko_engine::traits::write_file_atomically;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

const APPROVALS_FILE: &str = "completion-script-approvals.json";
const MAX_COMMAND_CHARS: usize = 400;
const MAX_ARGS_CHARS: usize = 600;

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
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

    pub fn is_usable(&self) -> bool {
        !self.command.is_empty()
            && self.command.chars().count() <= MAX_COMMAND_CHARS
            && self.args.chars().count() <= MAX_ARGS_CHARS
    }

    pub fn visible_summary(&self) -> (String, String) {
        (visible(&self.command), visible(&self.args))
    }
}

#[derive(PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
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

#[derive(Default)]
struct Answers {
    approved: HashMap<ScriptPair, Option<String>>,
    declined: HashSet<ScriptPair>,
}

pub struct ApprovalStore {
    file: PathBuf,
    answers: Mutex<Answers>,
}

fn is_executable_file(path: &Path) -> bool {
    let Ok(meta) = std::fs::metadata(path) else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.is_file() && meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        meta.is_file()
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
        let answers = Answers {
            approved: load_approvals(&file),
            declined: HashSet::new(),
        };
        Self {
            file,
            answers: Mutex::new(answers),
        }
    }

    fn answers(&self) -> MutexGuard<'_, Answers> {
        self.answers.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub async fn is_approved(&self, pair: &ScriptPair) -> bool {
        let approved = self.answers().approved.get(pair).cloned();
        let Some(Some(approved)) = approved.filter(|_| pair.is_usable()) else {
            return false;
        };
        let command = pair.command.clone();
        let hash = tokio::task::spawn_blocking(move || hash_command_executable(&command));
        hash.await.ok().flatten() == Some(approved)
    }

    pub fn is_declined(&self, pair: &ScriptPair) -> bool {
        self.answers().declined.contains(pair)
    }

    pub fn approve(&self, pair: &ScriptPair) -> Result<(), String> {
        if !pair.is_usable() {
            return Err("Completion script is empty or too long".to_string());
        }
        let sha256 = hash_command_executable(&pair.command);
        let mut answers = self.answers();
        answers.declined.remove(pair);
        answers.approved.insert(pair.clone(), sha256);
        let entry = |(pair, sha256): (&ScriptPair, &Option<String>)| ApprovedEntry {
            command: pair.command.clone(),
            args: pair.args.clone(),
            sha256: sha256.clone(),
        };
        let mut approved: Vec<ApprovedEntry> = answers.approved.iter().map(entry).collect();
        approved.sort();
        let data = serde_json::to_vec_pretty(&ApprovalsFile { approved })
            .map_err(|e| format!("Failed to serialize approvals: {e}"))?;
        write_file_atomically(&self.file, &data)
    }

    pub fn decline(&self, pair: &ScriptPair) {
        self.answers().declined.insert(pair.clone());
    }

    pub fn clear(&self) {
        *self.answers() = Answers::default();
        let _ = std::fs::remove_file(&self.file);
    }
}

fn load_approvals(file: &Path) -> HashMap<ScriptPair, Option<String>> {
    let bytes = std::fs::read(file).unwrap_or_default();
    let saved = serde_json::from_slice::<ApprovalsFile>(&bytes);
    let saved = saved.map(|file| file.approved).unwrap_or_default();
    let approved = saved.into_iter().map(|entry| {
        let pair = ScriptPair {
            command: entry.command,
            args: entry.args,
        };
        (pair, entry.sha256)
    });
    approved.collect()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn approval_store_persists_pairs() {
        let dir = tempfile::tempdir().unwrap();
        let store = ApprovalStore::open_in(dir.path());
        let exe = std::env::current_exe().unwrap();
        let pair = ScriptPair::new(&exe.to_string_lossy(), "{path}");
        assert!(!store.is_approved(&pair).await);
        store.approve(&pair).unwrap();
        assert!(store.is_approved(&pair).await);
        let reloaded = ApprovalStore::open_in(dir.path());
        assert!(reloaded.is_approved(&pair).await);
    }

    #[tokio::test]
    async fn approval_store_rejects_unresolved_and_non_executable_commands() {
        let dir = tempfile::tempdir().unwrap();
        let store = ApprovalStore::open_in(dir.path());
        let missing = ScriptPair::new("/nonexistent/risuko-missing-script", "{path}");
        store.approve(&missing).unwrap();
        assert!(!store.is_approved(&missing).await);

        let script = dir.path().join("hook.sh");
        std::fs::write(&script, "#!/bin/sh\necho ok\n").unwrap();
        let pair = ScriptPair::new(&script.to_string_lossy(), "{path}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o644)).unwrap();
            store.approve(&pair).unwrap();
            assert!(!store.is_approved(&pair).await);
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        store.approve(&pair).unwrap();
        assert!(store.is_approved(&pair).await);

        std::fs::write(&script, "#!/bin/sh\necho tampered\n").unwrap();
        assert!(!store.is_approved(&pair).await);
    }
}
