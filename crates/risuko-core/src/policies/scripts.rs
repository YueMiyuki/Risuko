use std::collections::HashMap;
use std::path::Path;
use std::sync::{Mutex, PoisonError};

use risuko_engine::engine::policy::{ScriptOutcome, ScriptRules, ScriptSubject};
use risuko_engine::engine::task::{DownloadTask, TaskStatus};

use super::approvals::{ApprovalStore, ScriptPair};

pub(super) struct ScriptRun {
    gid: String,
    rules: ScriptRules,
    subject: ScriptSubject,
}

impl ScriptRun {
    pub(super) fn after(
        task: &DownloadTask,
        outcome: &'static str,
        rules: ScriptRules,
    ) -> Option<Self> {
        let is_still_true = match task.status {
            TaskStatus::Complete => outcome == "complete",
            TaskStatus::Active => outcome == "complete" && task.seeder,
            TaskStatus::Error | TaskStatus::Paused => outcome == "error",
            _ => false,
        };
        let rules = rules.with_task_options(&task.options);
        let runs_here = !cfg!(target_os = "android") && is_still_true && rules.is_configured();
        runs_here.then(|| Self {
            gid: task.gid.clone(),
            subject: ScriptSubject::new(task, outcome),
            rules,
        })
    }

    fn pair(&self) -> ScriptPair {
        ScriptPair::new(&self.rules.command, &self.rules.args)
    }

    async fn run(self) {
        self.rules.run(&self.subject).await.log(&self.subject.path);
    }
}

pub struct Scripts {
    approvals: ApprovalStore,
    waiting: Mutex<HashMap<ScriptPair, Vec<ScriptRun>>>,
}

impl Scripts {
    pub(super) fn new(config_dir: &Path) -> Self {
        Self {
            approvals: ApprovalStore::open_in(config_dir),
            waiting: Mutex::default(),
        }
    }

    // Hands back a script that waits for the user
    pub(super) async fn start(&self, run: ScriptRun) -> Option<ScriptPair> {
        let pair = run.pair();
        if !pair.is_usable() || self.approvals.is_declined(&pair) {
            return None;
        }
        if self.approvals.is_approved(&pair).await {
            run.run().await;
            return None;
        }
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        let runs = waiting.entry(pair.clone()).or_default();
        let is_same = |known: &ScriptRun| {
            known.gid == run.gid && known.subject.outcome == run.subject.outcome
        };
        if !runs.iter().any(is_same) {
            runs.push(run);
        }
        Some(pair)
    }

    fn take_waiting(&self, pair: &ScriptPair) -> Vec<ScriptRun> {
        let mut waiting = self.waiting.lock().unwrap_or_else(PoisonError::into_inner);
        waiting.remove(pair).unwrap_or_default()
    }

    pub async fn is_approved(&self, pair: &ScriptPair) -> bool {
        self.approvals.is_approved(pair).await
    }

    pub fn approve(&self, pair: &ScriptPair) -> Result<(), String> {
        self.approvals.approve(pair)
    }

    pub async fn approve_and_run(&self, pair: &ScriptPair) -> Result<(), String> {
        self.approvals.approve(pair)?;
        for run in self.take_waiting(pair) {
            run.run().await;
        }
        Ok(())
    }

    pub fn decline(&self, pair: &ScriptPair) {
        self.approvals.decline(pair);
        self.take_waiting(pair);
    }

    pub fn forget_answers(&self) {
        self.approvals.clear();
    }

    pub async fn test(&self, rules: &ScriptRules) -> ScriptOutcome {
        let pair = ScriptPair::new(&rules.command, &rules.args);
        if !self.approvals.is_approved(&pair).await {
            return ScriptOutcome::refused("Completion script is not approved".to_string());
        }
        let subject = ScriptSubject {
            path: "/tmp/risuko-test-file".to_string(),
            hash: "0".repeat(40),
            outcome: "complete",
        };
        rules.run(&subject).await
    }
}
