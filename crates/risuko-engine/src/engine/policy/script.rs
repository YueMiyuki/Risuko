use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};
use tokio::io::{AsyncRead, AsyncReadExt};

use super::{number, text};
use crate::engine::options::json_bool;
use crate::engine::task::DownloadTask;

const DEFAULT_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_OUTPUT_BYTES: usize = 8 * 1024;
const PIPE_GRACE: Duration = Duration::from_millis(200);

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptRules {
    pub enabled: bool,
    pub command: String,
    pub args: String,
    pub timeout: Duration,
}

impl Default for ScriptRules {
    fn default() -> Self {
        Self {
            enabled: false,
            command: String::new(),
            args: String::new(),
            timeout: DEFAULT_TIMEOUT,
        }
    }
}

impl ScriptRules {
    pub fn from_config(user: &Map<String, Value>) -> Self {
        let mut rules = Self::default();
        rules.change(user, "completion-script");
        rules.enabled = user.get("completion-script-enabled").and_then(json_bool) == Some(true);
        rules
    }

    pub fn with_task_options(mut self, options: &Map<String, Value>) -> Self {
        self.change(options, "risuko-completion-script");
        self
    }

    fn change(&mut self, settings: &Map<String, Value>, prefix: &str) {
        let key = |name: &str| format!("{prefix}-{name}");
        let command = text(settings, &key("command")).unwrap_or_default().trim();
        if !command.is_empty() {
            self.command = command.to_string();
            self.enabled = true;
        }
        if let Some(enabled) = settings.get(&key("enabled")).and_then(json_bool) {
            self.enabled = enabled;
        }
        if let Some(args) = text(settings, &key("args")) {
            self.args = args.to_string();
        }
        if let Some(ms) = number(settings, &key("timeout-ms")).filter(|ms| *ms >= 1.0) {
            self.timeout = Duration::from_millis(ms.clamp(1_000.0, 300_000.0) as u64);
        }
    }

    pub fn is_configured(&self) -> bool {
        self.enabled && !self.command.is_empty()
    }

    // No shell in between: the command gets the arguments exactly as they are filled in
    pub async fn run(&self, subject: &ScriptSubject) -> ScriptOutcome {
        let start = Instant::now();
        let mut command = tokio::process::Command::new(&self.command);
        command
            .args(subject.fill_in(&self.args))
            .env("RISUKO_PATH", &subject.path)
            .env("RISUKO_HASH", &subject.hash)
            .env("RISUKO_STATUS", subject.outcome)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        let mut child = match command.spawn() {
            Ok(child) => child,
            Err(e) => return ScriptOutcome::refused(format!("spawn failed: {e}")),
        };
        let mut tree = ProcessTree(child.id());
        let (out, err) = (child.stdout.take(), child.stderr.take());
        let (mut stdout, mut stderr) = (CappedOutput::default(), CappedOutput::default());
        let waited = {
            let drain = async { tokio::join!(stdout.drain(out), stderr.drain(err)) };
            tokio::pin!(drain);
            let mut is_drained = false;
            let waited = tokio::time::timeout(self.timeout, async {
                loop {
                    tokio::select! {
                        status = child.wait() => break status,
                        _ = &mut drain, if !is_drained => is_drained = true,
                    }
                }
            })
            .await;
            if waited.is_err() {
                tree.kill();
                let _ = child.kill().await;
            } else {
                tree.release();
            }
            // What the script left running may hold the pipes open for good
            if !is_drained {
                let _ = tokio::time::timeout(PIPE_GRACE, drain).await;
            }
            waited
        };
        let timed_out = waited.is_err();
        let (status, message) = match waited {
            Ok(Ok(status)) => (Some(status), None),
            Ok(Err(e)) => (None, Some(format!("wait failed: {e}"))),
            Err(_) => {
                let limit = self.timeout.as_millis();
                (None, Some(format!("script timed out after {limit}ms")))
            }
        };
        ScriptOutcome {
            success: status.is_some_and(|status| status.success()),
            exit_code: status.and_then(|status| status.code()),
            timed_out,
            message,
            stdout: stdout.into_string(),
            stderr: stderr.into_string(),
            duration_ms: start.elapsed().as_millis(),
        }
    }
}

// The script and whatever it started, killed when it overruns or the run is given up
struct ProcessTree(Option<u32>);

impl ProcessTree {
    fn release(&mut self) {
        self.0 = None;
    }

    fn kill(&mut self) {
        let Some(pid) = self.0.take() else {
            return;
        };
        #[cfg(unix)]
        if let Ok(group) = libc::pid_t::try_from(pid) {
            // SAFETY: kill takes plain numbers, a negative one names the group the script leads
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let _ = std::process::Command::new("taskkill")
                .args(["/T", "/F", "/PID", &pid.to_string()])
                .creation_flags(CREATE_NO_WINDOW)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
        }
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        self.kill();
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScriptSubject {
    pub path: String,
    pub hash: String,
    pub outcome: &'static str,
}

impl ScriptSubject {
    pub fn new(task: &DownloadTask, outcome: &'static str) -> Self {
        Self {
            path: task.script_path(),
            hash: task.info_hash.clone().unwrap_or_default(),
            outcome,
        }
    }

    fn fill_in(&self, template: &str) -> Vec<String> {
        let fill = |token: &str| {
            token
                .replace("{hash}", &self.hash)
                .replace("{status}", self.outcome)
                .replace("{path}", &self.path)
        };
        template.split_whitespace().map(fill).collect()
    }
}

#[derive(Debug, Clone, Default)]
pub struct ScriptOutcome {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub timed_out: bool,
    pub message: Option<String>,
    pub stdout: String,
    pub stderr: String,
    pub duration_ms: u128,
}

impl ScriptOutcome {
    pub fn refused(message: String) -> Self {
        Self {
            message: Some(message),
            ..Default::default()
        }
    }

    pub fn log(&self, path: &str) {
        let Self {
            exit_code,
            timed_out,
            message,
            stdout,
            stderr,
            duration_ms,
            ..
        } = self;
        if self.success {
            tracing::info!("[completion-script] ok dur={duration_ms}ms path={path}");
        } else {
            tracing::warn!(
                "[completion-script] failed exit={exit_code:?} timed_out={timed_out} dur={duration_ms}ms msg={message:?} stderr={stderr}"
            );
        }
        if !stdout.is_empty() {
            tracing::debug!("[completion-script] stdout={stdout}");
        }
    }
}

#[derive(Default)]
struct CappedOutput {
    buf: Vec<u8>,
    truncated: bool,
}

impl CappedOutput {
    async fn drain<R: AsyncRead + Unpin>(&mut self, pipe: Option<R>) {
        let Some(mut pipe) = pipe else {
            return;
        };
        let mut chunk = [0u8; 4096];
        while let Ok(read) = pipe.read(&mut chunk).await {
            if read == 0 {
                break;
            }
            self.push(&chunk[..read]);
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        let room = MAX_OUTPUT_BYTES.saturating_sub(self.buf.len());
        let take = bytes.len().min(room);
        self.buf.extend_from_slice(&bytes[..take]);
        self.truncated |= take < bytes.len();
    }

    fn into_string(self) -> String {
        let mut text = String::from_utf8_lossy(&self.buf).into_owned();
        if self.truncated {
            text.push_str("\n...[truncated]");
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::defaults;
    use serde_json::json;

    fn rules(user: Value) -> ScriptRules {
        ScriptRules::from_config(user.as_object().unwrap())
    }

    #[test]
    fn settings_accept_text_and_limit_the_timeout() {
        let default = ScriptRules::from_config(&defaults::user_defaults());
        assert!(!default.is_configured());
        assert_eq!(default.timeout, DEFAULT_TIMEOUT);

        let script = rules(json!({
            "completion-script-enabled": "true",
            "completion-script-command": "  /usr/local/bin/notify  ",
            "completion-script-args": "--out={path} {status}",
            "completion-script-timeout-ms": "500",
        }));
        assert!(script.is_configured());
        assert_eq!(script.command, "/usr/local/bin/notify");
        assert_eq!(script.args, "--out={path} {status}");
        assert_eq!(script.timeout, Duration::from_secs(1));

        let blank = rules(json!({
            "completion-script-enabled": true,
            "completion-script-command": "   ",
            "completion-script-timeout-ms": 900000,
        }));
        assert!(!blank.is_configured());
        assert_eq!(blank.timeout, Duration::from_secs(300));
        assert!(!rules(json!({ "completion-script-command": "/bin/echo" })).is_configured());
    }

    #[test]
    fn a_task_can_bring_its_own_script_or_turn_it_off() {
        let general = rules(json!({ "completion-script-timeout-ms": 60000 }));
        let with = |options: Value| {
            let rules = general.clone();
            rules.with_task_options(options.as_object().unwrap())
        };
        let own = with(json!({
            "risuko-completion-script-command": "/usr/local/bin/hook",
            "risuko-completion-script-args": "{path}",
            "risuko-completion-script-timeout-ms": 0,
        }));
        assert!(own.is_configured());
        assert_eq!((own.args.as_str(), own.timeout.as_secs()), ("{path}", 60));
        let off = with(json!({
            "risuko-completion-script-enabled": false,
            "risuko-completion-script-command": "/usr/local/bin/hook",
        }));
        assert!(!off.is_configured());
    }

    #[test]
    fn placeholders_are_filled_in_inside_each_argument() {
        let subject = ScriptSubject {
            path: "/dl/a b.iso".into(),
            hash: "abc".into(),
            outcome: "complete",
        };
        assert_eq!(
            subject.fill_in("--out={path}  {hash}\t{status} plain"),
            ["--out=/dl/a b.iso", "abc", "complete", "plain"]
        );
        assert!(subject.fill_in("   ").is_empty());
    }

    #[test]
    fn captured_output_keeps_only_the_cap() {
        let mut output = CappedOutput::default();
        output.push(&[b'a'; MAX_OUTPUT_BYTES - 1]);
        output.push(b"bc");
        output.push(b"d");
        let kept = "a".repeat(MAX_OUTPUT_BYTES - 1);
        assert_eq!(output.into_string(), format!("{kept}b\n...[truncated]"));
    }

    #[cfg(unix)]
    async fn run(script: &str, timeout: Duration) -> ScriptOutcome {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("script.sh");
        std::fs::write(&file, script).unwrap();
        let rules = ScriptRules {
            command: "/bin/sh".into(),
            args: file.to_string_lossy().into_owned(),
            timeout,
            ..Default::default()
        };
        let subject = ScriptSubject {
            path: dir.path().to_string_lossy().into_owned(),
            hash: String::new(),
            outcome: "complete",
        };
        rules.run(&subject).await
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_run_reports_its_output_and_exit_code() {
        let limit = Duration::from_secs(5);
        let done = run("echo \"$RISUKO_STATUS\"; exit 0", limit).await;
        assert!(done.success && !done.timed_out, "{done:?}");
        assert_eq!(done.stdout, "complete\n");

        let failed = run("echo broken >&2; exit 3", limit).await;
        assert!(!failed.success && !failed.timed_out);
        assert_eq!(
            (failed.exit_code, failed.stderr.as_str()),
            (Some(3), "broken\n")
        );

        let missing = ScriptRules {
            command: "/nonexistent/risuko-missing-program".into(),
            ..Default::default()
        };
        let subject = ScriptSubject {
            path: String::new(),
            hash: String::new(),
            outcome: "error",
        };
        let missing = missing.run(&subject).await;
        assert!(!missing.success && missing.exit_code.is_none());
        assert!(missing.message.unwrap().starts_with("spawn failed"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_script_that_outlives_its_timeout_is_killed() {
        let dir = tempfile::tempdir().unwrap();
        let marker = dir.path().join("late");
        let script = format!("(sleep 2; touch '{}') & wait", marker.display());
        let outcome = run(&script, Duration::from_secs(1)).await;
        assert!(!outcome.success && outcome.timed_out);
        assert!(outcome.duration_ms < 1900, "{outcome:?}");
        tokio::time::sleep(Duration::from_millis(2500)).await;
        assert!(!marker.exists());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_program_left_running_does_not_count_against_the_script() {
        let outcome = run("echo started; sleep 3 & exit 0", Duration::from_secs(2)).await;
        assert!(outcome.success && !outcome.timed_out, "{outcome:?}");
        assert_eq!(outcome.stdout, "started\n");
        assert!(outcome.duration_ms < 1900, "{outcome:?}");
    }
}
