use std::ffi::OsStr;
use std::io;
use std::process::{ExitStatus, Stdio};
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::{Child, ChildStderr, ChildStdout, Command};
use tokio_util::sync::CancellationToken;

pub(crate) const ERROR_TAIL_BYTES: usize = 16 * 1024;
#[cfg(windows)]
const TASKKILL_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) fn hidden_command(program: impl AsRef<OsStr>) -> Command {
    #[cfg_attr(
        not(windows),
        expect(unused_mut, reason = "only Windows changes the command")
    )]
    let mut command = Command::new(program);
    // only without a console would a child open a window, and one that keeps ours still gets Ctrl+C
    #[cfg(windows)]
    // SAFETY: GetConsoleWindow takes no arguments and only reads process state
    if unsafe { windows_sys::Win32::System::Console::GetConsoleWindow() }.is_null() {
        command.creation_flags(windows_sys::Win32::System::Threading::CREATE_NO_WINDOW);
    }
    command
}

pub(crate) struct ProcessTree(Child);

impl ProcessTree {
    pub fn spawn(command: &mut Command) -> io::Result<Self> {
        command.stdin(Stdio::null()).kill_on_drop(true);
        #[cfg(unix)]
        command.process_group(0);
        command.spawn().map(Self)
    }

    pub fn pipes(&mut self) -> (Option<ChildStdout>, Option<ChildStderr>) {
        (self.0.stdout.take(), self.0.stderr.take())
    }

    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        self.0.wait().await
    }

    pub async fn kill(&mut self) {
        self.kill_group();
        // the tree can only be walked while its parent is still alive
        #[cfg(windows)]
        if let Some(pid) = self.0.id() {
            let mut taskkill = hidden_command("taskkill");
            taskkill.args(["/T", "/F", "/PID"]).arg(pid.to_string());
            taskkill.kill_on_drop(true);
            let _ = tokio::time::timeout(TASKKILL_TIMEOUT, taskkill.output()).await;
        }
        let _ = self.0.kill().await;
    }

    fn kill_group(&self) {
        // no id once the child has been waited for, so a reused one is never signalled
        #[cfg(unix)]
        if let Some(group) = self.0.id().and_then(|id| libc::pid_t::try_from(id).ok()) {
            // SAFETY: killpg only sends a signal
            let _ = unsafe { libc::killpg(group, libc::SIGKILL) };
        }
    }
}

impl Drop for ProcessTree {
    fn drop(&mut self) {
        self.kill_group();
    }
}

pub(crate) async fn tail(reader: Option<impl AsyncRead + Unpin>, limit: usize) -> Vec<u8> {
    let mut kept = Vec::new();
    let Some(mut reader) = reader else {
        return kept;
    };
    let mut chunk = [0u8; 4096];
    while let Ok(read @ 1..) = reader.read(&mut chunk).await {
        kept.extend_from_slice(&chunk[..read]);
        if kept.len() > 2 * limit {
            kept.drain(..kept.len() - limit);
        }
    }
    kept.drain(..kept.len().saturating_sub(limit));
    kept
}

pub(crate) fn last_lines(output: &[u8], count: usize) -> String {
    let text = String::from_utf8_lossy(output);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(count)..].join("\n")
}

// Its warnings come first and say nothing about why it stopped
pub(crate) fn ytdlp_failure(output: &[u8], status: ExitStatus) -> String {
    let text = String::from_utf8_lossy(output);
    let errors: Vec<&str> = text
        .lines()
        .filter_map(|line| line.strip_prefix("ERROR: "))
        .collect();
    match errors.last() {
        Some(error) => (*error).to_string(),
        None if output.is_empty() => format!("yt-dlp failed with exit code {:?}", status.code()),
        None => last_lines(output, 3),
    }
}

#[derive(Debug)]
pub(crate) enum RunError {
    Io(io::Error),
    TimedOut,
    Cancelled,
    TooMuchOutput,
}

pub(crate) struct Finished {
    pub status: ExitStatus,
    pub stdout: Vec<u8>,
    pub errors: Vec<u8>,
}

pub(crate) async fn run(
    mut command: Command,
    max_stdout: usize,
    time_limit: Option<Duration>,
    cancel: &CancellationToken,
) -> Result<Finished, RunError> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut tree = ProcessTree::spawn(&mut command).map_err(RunError::Io)?;
    let (stdout, stderr) = tree.pipes();
    let work = async {
        let read = async {
            let mut bytes = Vec::new();
            if let Some(stdout) = stdout {
                stdout
                    .take(max_stdout as u64 + 1)
                    .read_to_end(&mut bytes)
                    .await
                    .map_err(RunError::Io)?;
            }
            if bytes.len() > max_stdout {
                return Err(RunError::TooMuchOutput);
            }
            Ok(bytes)
        };
        let errors = async { Ok(tail(stderr, ERROR_TAIL_BYTES).await) };
        let (stdout, errors) = tokio::try_join!(read, errors)?;
        let status = tree.wait().await.map_err(RunError::Io)?;
        Ok(Finished {
            status,
            stdout,
            errors,
        })
    };
    let limit = async {
        match time_limit {
            Some(limit) => tokio::time::sleep(limit).await,
            None => std::future::pending().await,
        }
    };
    let ended = tokio::select! {
        ended = work => ended,
        () = limit => Err(RunError::TimedOut),
        () = cancel.cancelled() => Err(RunError::Cancelled),
    };
    if ended.is_err() {
        tree.kill().await;
    }
    ended
}

#[cfg(all(test, unix))]
mod tests;
