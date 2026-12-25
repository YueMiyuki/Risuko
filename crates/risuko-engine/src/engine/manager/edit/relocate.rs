use super::*;
use crate::engine::ed2k::partial::final_path;
use crate::engine::part_claim::{is_part_claimed, is_reserved, swarm_partial_path};
use crate::engine::segmented::map_path_for;

// Where a task's data is and what it is named after
pub(super) struct Location {
    pub dir: String,
    pub out: String,
    pub uri: String,
}

impl Location {
    pub(super) fn of(task: &DownloadTask) -> Self {
        Self {
            dir: task.dir.clone(),
            out: task.out.clone(),
            uri: task.uris.first().cloned().unwrap_or_default(),
        }
    }

    fn partial(&self, kind: TaskKind) -> Option<PathBuf> {
        if kind.is_swarm() {
            return swarm_partial_path(&self.uri, &self.dir);
        }
        if kind == TaskKind::Ftp {
            return crate::engine::ftp::initial_part_path(&self.dir, &self.out, &self.uri);
        }
        Some(http::initial_part_path(&self.dir, &self.out, &self.uri))
    }
}

async fn on_disk(
    work: impl FnOnce() -> Result<bool, String> + Send + 'static,
) -> Result<bool, String> {
    let done = tokio::task::spawn_blocking(work).await;
    done.unwrap_or_else(|e| Err(format!("relocate task failed: {e}")))
}

impl TaskManager {
    // Says whether the download goes on from what it already has
    pub(super) async fn relocate_partial(
        &self,
        gid: &str,
        kind: TaskKind,
        from: &Location,
        to: &Location,
    ) -> bool {
        let kept = match kind {
            TaskKind::Ed2k => self.move_ed2k_partial(gid, from, to).await,
            _ => self.move_partial(gid, kind, from, to).await,
        };
        kept.unwrap_or_else(|e| {
            tracing::warn!("[task:{gid}] relocate_partial failed: {e}");
            false
        })
    }

    async fn move_partial(
        &self,
        gid: &str,
        kind: TaskKind,
        from: &Location,
        to: &Location,
    ) -> Result<bool, String> {
        let (Some(source), Some(target)) = (from.partial(kind), to.partial(kind)) else {
            return Ok(false);
        };
        if source == target {
            return Ok(true);
        }
        if !kind.is_swarm() {
            return on_disk(move || http::relocate_partial(&source, &target)).await;
        }
        // Another remote file must not resume from this one's bytes
        let is_same_file = source.file_name() == target.file_name();
        if !is_same_file
            || is_part_claimed(&source)
            || is_reserved(&reserved_part_paths(&self.tasks, gid, None).await, &source)
        {
            return Ok(false);
        }
        on_disk(move || http::move_part(&source, &target, map_path_for)).await
    }

    async fn move_ed2k_partial(
        &self,
        gid: &str,
        from: &Location,
        to: &Location,
    ) -> Result<bool, String> {
        let link = crate::engine::ed2k::parse_ed2k_link(&from.uri)?;
        let new_link = crate::engine::ed2k::parse_ed2k_link(&to.uri)?;
        let source = final_path(&from.dir, ed2k_file_name(&from.out, &link));
        let target = final_path(&to.dir, ed2k_file_name(&to.out, &new_link));
        let live = self.workers.gids();
        let users = {
            let tasks = self.tasks.read().await;
            ed2k_partial_users(&tasks, &[gid.to_string()], &live).remove(&source)
        };
        on_disk(move || relocate_ed2k_partial(&source, &target, &link, users.as_ref())).await
    }
}
