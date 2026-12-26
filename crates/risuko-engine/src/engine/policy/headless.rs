use std::collections::HashSet;
use std::path::Path;
use std::sync::Arc;

use tokio::sync::broadcast::error::{RecvError, TryRecvError};
use tokio::sync::broadcast::Receiver;
use tokio::task::{JoinHandle, JoinSet};
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::{RetryQueue, RetryRules, ScriptRules, ScriptSubject};
use crate::config::defaults;
use crate::engine::events::{EngineEvent, EventBroadcaster};
use crate::engine::manager::TaskManager;
use crate::standalone::load_config;

fn script_outcome(event: &EngineEvent, already_ran: bool) -> Option<&'static str> {
    match event {
        EngineEvent::DownloadError { .. } => Some("error"),
        EngineEvent::BtDownloadComplete { seeding: true, .. }
        | EngineEvent::DownloadComplete { seeded: false, .. }
            if !already_ran =>
        {
            Some("complete")
        }
        _ => None,
    }
}

pub(crate) struct PolicyTask {
    stop: CancellationToken,
    handle: JoinHandle<()>,
}

impl PolicyTask {
    pub(crate) async fn stop(self) {
        self.stop.cancel();
        if let Err(e) = self.handle.await {
            tracing::error!("headless policy task failed: {e}");
        }
    }
}

pub(crate) fn spawn(
    manager: Arc<TaskManager>,
    events: &EventBroadcaster,
    config_dir: &Path,
) -> PolicyTask {
    let user = load_config(&config_dir.join("user.json"), defaults::user_defaults());
    let retry = RetryRules::from_config(&user);
    let script = ScriptRules::from_config(&user);
    tracing::info!(
        "headless policies: auto-retry is {}",
        if retry.enabled { "on" } else { "off" }
    );
    if script.is_configured() {
        tracing::info!(
            "headless policies: completion script runs {}",
            Path::new(&script.command)
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
        );
    } else {
        tracing::info!("headless policies: no completion script configured");
    }
    let receiver = events.subscribe();
    let stop = CancellationToken::new();
    let policy = Policy {
        manager,
        retry,
        script,
        retries: RetryQueue::default(),
        resumes: JoinSet::new(),
        script_ran: HashSet::new(),
        scripts: JoinSet::new(),
    };
    let handle = tokio::spawn(policy.run(receiver, stop.clone()));
    PolicyTask { stop, handle }
}

struct Policy {
    manager: Arc<TaskManager>,
    retry: RetryRules,
    script: ScriptRules,
    retries: RetryQueue,
    // Each names the task it could not resume
    resumes: JoinSet<Option<String>>,
    script_ran: HashSet<String>,
    scripts: JoinSet<()>,
}

async fn sleep_until_due(due: Option<Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due).await,
        None => std::future::pending().await,
    }
}

impl Policy {
    async fn run(mut self, mut events: Receiver<EngineEvent>, stop: CancellationToken) {
        loop {
            let next_retry = self.retries.next_due();
            tokio::select! {
                biased;
                _ = stop.cancelled() => break,
                received = events.recv() => match received {
                    Ok(event) => self.handle(event).await,
                    Err(RecvError::Lagged(missed)) => {
                        tracing::warn!("headless policies lagged by {missed} events");
                    }
                    Err(RecvError::Closed) => break,
                },
                _ = sleep_until_due(next_retry) => self.resume_failed(),
                Some(resumed) = self.resumes.join_next(), if !self.resumes.is_empty() => {
                    if let Ok(Some(gid)) = resumed {
                        self.retries.forget(&gid);
                    }
                }
                Some(_) = self.scripts.join_next(), if !self.scripts.is_empty() => {}
            }
        }
        loop {
            match events.try_recv() {
                Ok(event) => self.handle(event).await,
                Err(TryRecvError::Lagged(missed)) => {
                    tracing::warn!("headless policies lagged by {missed} events");
                }
                Err(TryRecvError::Empty | TryRecvError::Closed) => break,
            }
        }
        self.retries.clear();
        while self.scripts.join_next().await.is_some() {}
    }

    async fn handle(&mut self, event: EngineEvent) {
        let gid = event.gid();
        let outcome = script_outcome(&event, self.script_ran.contains(gid))
            .filter(|_| self.script.is_configured());
        let is_error = matches!(event, EngineEvent::DownloadError { .. });
        match &event {
            EngineEvent::DownloadStart { .. } => self.retries.started(gid),
            EngineEvent::DownloadStop { .. } | EngineEvent::DownloadComplete { .. } => {
                self.retries.forget(gid);
                self.script_ran.remove(gid);
            }
            EngineEvent::BtDownloadComplete { seeding, .. } => {
                self.retries.forget(gid);
                if *seeding && self.script.is_configured() {
                    self.script_ran.insert(gid.to_string());
                }
            }
            EngineEvent::BtFilesChecked {
                missing, paused, ..
            } => {
                if *missing > 0 {
                    self.script_ran.remove(gid);
                    if !*paused {
                        self.retries.forget(gid);
                    }
                }
            }
            EngineEvent::DownloadPause { .. } | EngineEvent::DownloadError { .. } => {}
        }
        if outcome.is_none() && !(is_error && self.retry.enabled) {
            return;
        }
        let read = self.manager.read_task(gid, |task| {
            let subject = outcome.map(|outcome| ScriptSubject::new(task, outcome));
            (subject, task.error_code.clone())
        });
        let Some((subject, error_code)) = read.await else {
            tracing::debug!("headless policies: {gid} is gone");
            return;
        };
        if let Some(subject) = subject {
            let script = self.script.clone();
            self.scripts
                .spawn(async move { script.run(&subject).await.log(&subject.path) });
        }
        if is_error {
            self.retries.plan(gid, &self.retry, error_code.as_deref());
        }
    }

    fn resume_failed(&mut self) {
        for gid in self.retries.take_due() {
            let manager = self.manager.clone();
            self.resumes
                .spawn(async move { (!manager.retry(&gid).await).then_some(gid) });
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::options::EngineOptions;
    use crate::engine::session::SessionManager;
    use crate::engine::task::TaskStatus;
    use crate::engine::task::{DownloadTask, TaskKind};
    use serde_json::{json, Map, Value};
    use std::path::PathBuf;
    use std::time::Duration;

    #[test]
    fn scripts_run_once_per_finished_download_and_on_every_error() {
        let bt = |seeding| EngineEvent::BtDownloadComplete {
            gid: "g".into(),
            seeding,
        };
        let done = |seeded| EngineEvent::DownloadComplete {
            gid: "g".into(),
            seeded,
        };
        let error = EngineEvent::DownloadError { gid: "g".into() };

        assert_eq!(script_outcome(&bt(true), false), Some("complete"));
        assert_eq!(script_outcome(&bt(true), true), None);
        assert_eq!(script_outcome(&bt(false), false), None);
        assert_eq!(script_outcome(&done(false), false), Some("complete"));
        assert_eq!(script_outcome(&done(false), true), None);
        assert_eq!(script_outcome(&done(true), false), None);
        assert_eq!(script_outcome(&error, false), Some("error"));
        assert_eq!(script_outcome(&error, true), Some("error"));
        assert_eq!(
            script_outcome(&EngineEvent::DownloadStart { gid: "g".into() }, false),
            None
        );
    }

    struct Harness {
        _dir: tempfile::TempDir,
        root: PathBuf,
        manager: Arc<TaskManager>,
        events: EventBroadcaster,
    }

    impl Harness {
        async fn new(task: DownloadTask) -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().to_path_buf();
            SessionManager::new(&root).save(&[task]).unwrap();
            let mut system = Map::new();
            system.insert(
                "dir".into(),
                json!(root.join("downloads").to_string_lossy()),
            );
            for key in [
                "bt-enable-upnp",
                "bt-enable-lsd",
                "ed2k-enable-kad",
                "ed2k-enable-upload",
            ] {
                system.insert(key.into(), json!(false));
            }
            let options = EngineOptions::from_config(&system, &Map::new());
            let events = EventBroadcaster::default();
            let manager = Arc::new(
                TaskManager::new(&root, options, events.clone())
                    .await
                    .unwrap(),
            );
            manager.shutdown().await;
            Self {
                _dir: dir,
                root,
                manager,
                events,
            }
        }

        fn write_user(&self, user: Value) {
            std::fs::write(self.root.join("user.json"), user.to_string()).unwrap();
        }

        fn spawn(&self) -> PolicyTask {
            spawn(self.manager.clone(), &self.events, &self.root)
        }

        async fn status_within(&self, gid: &str, wait: Duration) -> TaskStatus {
            let deadline = Instant::now() + wait;
            loop {
                let status = self.manager.read_task(gid, |task| task.status).await;
                let status = status.unwrap();
                if status != TaskStatus::Error || Instant::now() >= deadline {
                    return status;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        }

        #[cfg(unix)]
        fn record_script_runs(&self, delay_secs: u32) -> PathBuf {
            let script = self.root.join("record.sh");
            let marker = self.root.join("runs.txt");
            std::fs::write(
                &script,
                format!(
                    "sleep {delay_secs}\nprintf '%s %s\\n' \"$RISUKO_STATUS\" \"$1\" >> '{}'\n",
                    marker.display()
                ),
            )
            .unwrap();
            self.write_user(json!({
                "completion-script-enabled": true,
                "completion-script-command": "/bin/sh",
                "completion-script-args": format!("{} {{path}}", script.display()),
            }));
            marker
        }
    }

    fn failed_task(gid: &str, code: &str) -> DownloadTask {
        DownloadTask {
            gid: gid.into(),
            status: TaskStatus::Error,
            kind: TaskKind::Http,
            uris: vec!["http://127.0.0.1:9/file.bin".into()],
            dir: "/srv/downloads".into(),
            error_code: Some(code.into()),
            error_message: Some("connection refused".into()),
            ..Default::default()
        }
    }

    #[cfg(unix)]
    fn finished_task(gid: &str) -> DownloadTask {
        DownloadTask {
            gid: gid.into(),
            status: TaskStatus::Complete,
            kind: TaskKind::Http,
            uris: vec!["http://127.0.0.1:9/done.iso".into()],
            dir: "/srv/downloads".into(),
            files: vec![crate::engine::task::DownloadFile {
                index: 1,
                path: "/srv/downloads/done.iso.part".into(),
                length: 4,
                completed_length: 4,
                selected: true,
                uris: Vec::new(),
            }],
            ..Default::default()
        }
    }

    #[tokio::test]
    async fn a_failed_task_is_resumed_after_the_interval() {
        let harness = Harness::new(failed_task("f", "2")).await;
        harness.write_user(json!({"auto-retry": true, "auto-retry-interval": 1}));
        let policy = harness.spawn();

        harness
            .events
            .send(EngineEvent::DownloadError { gid: "f".into() });

        assert_eq!(
            harness.status_within("f", Duration::from_secs(5)).await,
            TaskStatus::Waiting
        );
        policy.stop().await;
    }

    #[tokio::test]
    async fn a_permanent_error_is_not_retried() {
        let harness = Harness::new(failed_task("p", "401")).await;
        harness.write_user(json!({"auto-retry": "true", "auto-retry-interval": "1"}));
        let policy = harness.spawn();

        harness
            .events
            .send(EngineEvent::DownloadError { gid: "p".into() });

        assert_eq!(
            harness
                .status_within("p", Duration::from_millis(2500))
                .await,
            TaskStatus::Error
        );
        policy.stop().await;
    }

    #[tokio::test]
    async fn settings_written_after_start_have_no_effect() {
        let harness = Harness::new(failed_task("r", "2")).await;
        harness.write_user(json!({"auto-retry": false, "auto-retry-interval": 1}));
        let policy = harness.spawn();
        harness.write_user(json!({"auto-retry": true, "auto-retry-interval": 1}));

        harness
            .events
            .send(EngineEvent::DownloadError { gid: "r".into() });

        assert_eq!(
            harness
                .status_within("r", Duration::from_millis(2500))
                .await,
            TaskStatus::Error
        );
        policy.stop().await;
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_completion_just_before_stop_still_runs_its_script() {
        let harness = Harness::new(finished_task("d")).await;
        let runs = harness.record_script_runs(1);
        let policy = harness.spawn();

        harness.events.send(EngineEvent::DownloadComplete {
            gid: "d".into(),
            seeded: false,
        });
        tokio::time::timeout(Duration::from_secs(10), policy.stop())
            .await
            .expect("stop waits only for the running script");

        assert_eq!(
            std::fs::read_to_string(&runs).ok().as_deref(),
            Some("complete /srv/downloads/done.iso\n")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_repeated_bt_completion_runs_the_script_once() {
        let harness = Harness::new(finished_task("s")).await;
        let runs = harness.record_script_runs(0);
        let policy = harness.spawn();

        for _ in 0..2 {
            harness.events.send(EngineEvent::BtDownloadComplete {
                gid: "s".into(),
                seeding: true,
            });
        }
        harness.events.send(EngineEvent::DownloadComplete {
            gid: "s".into(),
            seeded: true,
        });
        tokio::time::timeout(Duration::from_secs(10), policy.stop())
            .await
            .expect("stop waits only for the running script");

        assert_eq!(
            std::fs::read_to_string(&runs).ok().as_deref(),
            Some("complete /srv/downloads/done.iso\n")
        );
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn bt_files_checked_with_missing_bytes_resets_script_and_retry_state() {
        let harness = Harness::new(finished_task("s")).await;
        let runs = harness.record_script_runs(0);
        let manager = harness.manager.clone();
        let mut policy = Policy {
            manager,
            retry: RetryRules::from_config(&Map::from_iter([("auto-retry".into(), json!(true))])),
            script: ScriptRules {
                enabled: true,
                command: "/bin/sh".into(),
                args: format!("{} {{path}}", harness.root.join("record.sh").display()),
                ..Default::default()
            },
            script_ran: HashSet::new(),
            retries: RetryQueue::default(),
            resumes: JoinSet::new(),
            scripts: JoinSet::new(),
        };

        policy
            .handle(EngineEvent::BtDownloadComplete {
                gid: "s".into(),
                seeding: true,
            })
            .await;
        assert!(policy.script_ran.contains("s"));

        assert!(policy.retries.plan("s", &policy.retry, None));
        policy
            .handle(EngineEvent::BtFilesChecked {
                gid: "s".into(),
                missing: 0,
                paused: false,
            })
            .await;
        assert!(policy.script_ran.contains("s"));
        assert_eq!(policy.retries.pending(), 1);

        policy
            .handle(EngineEvent::BtFilesChecked {
                gid: "s".into(),
                missing: 4096,
                paused: true,
            })
            .await;
        assert!(!policy.script_ran.contains("s"));
        assert_eq!(policy.retries.pending(), 1);

        policy.script_ran.insert("s".into());
        policy
            .handle(EngineEvent::BtFilesChecked {
                gid: "s".into(),
                missing: 4096,
                paused: false,
            })
            .await;
        assert!(!policy.script_ran.contains("s"));
        assert_eq!(policy.retries.pending(), 0);

        policy
            .handle(EngineEvent::BtDownloadComplete {
                gid: "s".into(),
                seeding: true,
            })
            .await;
        while policy.scripts.join_next().await.is_some() {}

        assert_eq!(
            std::fs::read_to_string(&runs).ok().as_deref(),
            Some("complete /srv/downloads/done.iso\ncomplete /srv/downloads/done.iso\n")
        );
    }
}
