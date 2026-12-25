use super::*;

fn shell(script: &str) -> Command {
    let mut command = Command::new("sh");
    command.arg("-c").arg(script);
    command
}

async fn run_shell(script: &str, max_stdout: usize, limit: Duration) -> Result<Vec<u8>, RunError> {
    run(
        shell(script),
        max_stdout,
        Some(limit),
        &CancellationToken::new(),
    )
    .await
    .map(|done| done.stdout)
}

#[tokio::test]
async fn too_much_output_and_too_much_time_end_the_command() {
    let started = std::time::Instant::now();
    let minute = Duration::from_secs(60);
    assert!(matches!(
        run_shell("yes", 1024, minute).await,
        Err(RunError::TooMuchOutput)
    ));
    assert!(matches!(
        run_shell("sleep 60", 1024, Duration::from_millis(50)).await,
        Err(RunError::TimedOut)
    ));
    assert_eq!(run_shell("echo hi", 1024, minute).await.unwrap(), b"hi\n");
    assert!(started.elapsed() < Duration::from_secs(20));
}

#[tokio::test]
async fn a_failure_is_told_without_the_warnings_before_it() {
    let failed = shell("exit 1").status().await.unwrap();
    let told = |output: &str| ytdlp_failure(output.as_bytes(), failed);
    let output = "WARNING: older than 90 days\nERROR: [x] 1: Video unavailable\n";
    assert_eq!(told(output), "[x] 1: Video unavailable");
    assert_eq!(told("no such option: --x\n"), "no such option: --x");
    assert!(told("").contains("exit code"));
}

#[tokio::test]
async fn cancelling_ends_the_whole_process_group_before_returning() {
    let dir = tempfile::tempdir().unwrap();
    let pid_file = dir.path().join("pid");
    let script = format!("sleep 60 & echo $! > '{}'; wait", pid_file.display());
    let cancel = CancellationToken::new();
    let pid = async {
        loop {
            match std::fs::read_to_string(&pid_file) {
                Ok(text) if text.ends_with('\n') => break text.trim().to_string(),
                _ => tokio::time::sleep(Duration::from_millis(10)).await,
            }
        }
    };
    let (ended, pid) = tokio::join!(run(shell(&script), 16, None, &cancel), async {
        let pid = pid.await;
        cancel.cancel();
        pid
    });
    assert!(matches!(ended, Err(RunError::Cancelled)));
    // the grandchild is no child of ours, so whoever adopted it reaps it in its own time
    let mut is_alive = true;
    for _ in 0..200 {
        is_alive = std::process::Command::new("kill")
            .args(["-0", &pid])
            .stderr(Stdio::null())
            .status()
            .unwrap()
            .success();
        if !is_alive {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(!is_alive);
}
