use std::collections::HashSet;

use risuko_engine::engine::manager::TaskManager;
use risuko_engine::engine::task::{DownloadTask, TaskPatch, UpdateTaskOutcome};
use serde_json::{Map, Value};

use super::cleanup::{delete_task_files, plan_file_cleanup, FileCleanup, Reached};
use super::{manager, RisukoCore};
use crate::utils::seeding_rule::SeedingRule;

impl RisukoCore {
    pub async fn pause_tasks(&self, gids: &[String]) -> Result<(), String> {
        let mgr = manager().await?;
        let mut result = Ok(());
        let gids = fitting(&mgr, gids, DownloadTask::can_pause).await;
        for gid in running_last(&gids, &mgr.active_gids().await) {
            self.policies.expect_pause(gid);
            result = result.and(mgr.pause(gid).await);
        }
        self.policies.refresh();
        result
    }

    pub async fn resume_tasks(&self, gids: &[String]) -> Result<(), String> {
        let mgr = manager().await?;
        let mut result = Ok(());
        for gid in fitting(&mgr, gids, DownloadTask::can_resume).await {
            result = result.and(mgr.unpause(&gid).await);
        }
        self.policies.refresh();
        result
    }

    pub async fn pause_all(&self) -> Result<(), String> {
        let mgr = manager().await?;
        self.policies.expect_pause_of_all();
        mgr.pause_all().await;
        self.policies.refresh();
        Ok(())
    }

    pub async fn resume_all(&self) -> Result<(), String> {
        manager().await?.unpause_all().await;
        self.policies.refresh();
        Ok(())
    }

    pub async fn stop_seeding(&self, gid: &str) -> Result<(), String> {
        let mgr = manager().await?;
        self.policies.expect_pause(gid);
        mgr.pause(gid).await?;
        let mut options = Map::new();
        SeedingRule::NoSeed.apply_to_options(&mut options);
        mgr.change_option(gid, options).await?;
        self.policies.forget_seeding(gid);
        self.policies.refresh();
        Ok(())
    }

    pub async fn restart_task(&self, gid: &str) -> Result<(), String> {
        manager().await?.restart_task(gid).await?;
        self.policies.refresh();
        Ok(())
    }

    pub async fn check_task_files(&self, gid: &str) -> Result<(), String> {
        let mgr = manager().await?;
        self.policies
            .recorder
            .count_anew(vec![gid.to_string()])
            .await;
        if let Err(e) = mgr.check_files_again(gid).await {
            self.policies.recorder.cancel_count_anew(gid);
            return Err(e);
        }
        self.policies.cancel_shutdown();
        self.policies.forget_retry(gid);
        self.policies.refresh();
        Ok(())
    }

    // The tasks are gone in any case, and the text says why some of their files are not
    pub async fn remove_tasks(
        &self,
        gids: &[String],
        delete_files: bool,
    ) -> Result<Option<String>, String> {
        let mgr = manager().await?;
        let mut cleanups = Vec::new();
        for gid in running_last(gids, &mgr.active_gids().await) {
            let cleanup = remove_task(&mgr, gid).await;
            cleanups.extend(cleanup.filter(|_| delete_files));
            self.policies.forget_task(gid);
        }
        // After a crash, no task may come back without its files
        let _ = mgr.save_session().await;
        let error = delete_task_files(mgr, gids, cleanups).await;
        self.policies.refresh();
        Ok(error)
    }

    pub async fn clear_finished(&self) -> Result<(), String> {
        let mgr = manager().await?;
        self.policies.forget_all_retries();
        mgr.purge_download_result().await;
        let _ = self.stats.clear().await;
        self.policies.refresh();
        Ok(())
    }

    pub async fn reorder_tasks(
        &self,
        gids: &[String],
        target: &str,
        after: bool,
    ) -> Result<(), String> {
        let stays = |gid: &String| gid == target;
        if gids.is_empty() || gids.iter().any(stays) {
            return Ok(());
        }
        manager().await?.move_tasks(gids, target, after).await?;
        self.policies.refresh();
        Ok(())
    }

    pub async fn schedule_task(&self, gid: &str, start_at: u64) -> Result<(), String> {
        let mgr = manager().await?;
        mgr.set_task_schedule(gid, start_at).await?;
        self.policies.refresh();
        Ok(())
    }

    pub async fn start_task_now(&self, gid: &str) -> Result<(), String> {
        manager().await?.start_task_now(gid).await?;
        self.policies.refresh();
        Ok(())
    }

    pub async fn update_task(
        &self,
        gid: &str,
        patch: TaskPatch,
    ) -> Result<UpdateTaskOutcome, String> {
        let outcome = manager().await?.update_task(gid, patch).await?;
        self.policies.refresh();
        Ok(outcome)
    }

    pub async fn change_task_options(
        &self,
        gid: &str,
        options: Map<String, Value>,
    ) -> Result<(), String> {
        manager().await?.change_option(gid, options).await?;
        self.policies.refresh();
        Ok(())
    }
}

// Of a mixed selection only the tasks it applies to; when there are none, a refusal says why
async fn fitting(
    mgr: &TaskManager,
    gids: &[String],
    fits: fn(&DownloadTask) -> bool,
) -> Vec<String> {
    let choose = |tasks: &[DownloadTask]| {
        let fitting = tasks.iter().filter(|task| fits(task));
        let fitting: HashSet<&str> = fitting.map(|task| task.gid.as_str()).collect();
        let chosen = gids.iter().filter(|gid| fitting.contains(gid.as_str()));
        chosen.cloned().collect::<Vec<_>>()
    };
    let chosen = mgr.read_tasks(choose).await;
    if chosen.is_empty() {
        return gids.to_vec();
    }
    chosen
}

// A slot freed by a running task would start a queued one that is next in the same batch
fn running_last<'a>(gids: &'a [String], active: &HashSet<String>) -> Vec<&'a String> {
    let mut ordered: Vec<&String> = gids.iter().collect();
    ordered.sort_by_key(|gid| active.contains(*gid));
    ordered
}

async fn remove_task(mgr: &TaskManager, gid: &str) -> Option<FileCleanup> {
    let plan = |before: Reached| {
        move |task: &DownloadTask| {
            let cleanup = plan_file_cleanup(task, before);
            (task.status.is_stopped(), Reached::by(task), cleanup)
        }
    };
    let known = mgr.read_task(gid, plan(Reached::default())).await;
    let (is_stopped, reached, mut cleanup) = known?;
    if !is_stopped {
        let _ = mgr.remove(gid).await;
        // Until the download has stopped, its files can still get their final names
        if let Some((_, _, planned)) = mgr.read_task(gid, plan(reached)).await {
            cleanup = planned;
        }
    }
    let _ = mgr.remove_download_result(gid).await;
    Some(cleanup)
}

#[cfg(test)]
mod tests;
