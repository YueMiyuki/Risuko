use super::*;
use crate::engine::part_claim::{is_part_claimed, is_reserved};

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

    fn partial_name(&self, kind: TaskKind) -> String {
        // A Soulseek partial is named after the remote file, so only a folder change moves it
        if kind == TaskKind::Slsk {
            crate::engine::slsk::partial_stem(&self.uri)
        } else if self.out.is_empty() {
            http::sanitize_filename(&http::infer_filename_from_uri(&self.uri))
        } else {
            self.out.clone()
        }
    }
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
        let from_name = from.partial_name(kind);
        let to_name = to.partial_name(kind);
        if from_name.is_empty() || to_name.is_empty() {
            return false;
        }
        if kind == TaskKind::Slsk
            && !self
                .owns_slsk_partial(gid, from, &from_name, &to_name)
                .await
        {
            return false;
        }
        let ed2k = match kind {
            TaskKind::Ed2k => self.ed2k_move_source(gid, from).await,
            _ => None,
        };
        let is_elsewhere = from.dir != to.dir || from_name != to_name;
        let (from_dir, to_dir) = (from.dir.clone(), to.dir.clone());
        let moved = tokio::task::spawn_blocking(move || match ed2k {
            Some((link, source, users)) => {
                let target = crate::engine::ed2k::partial::final_path(&to_dir, &to_name);
                relocate_ed2k_partial(&source, &target, &link, users.as_ref())
            }
            None => http::relocate_partial(&from_dir, &from_name, &to_dir, &to_name),
        })
        .await
        .unwrap_or_else(|e| Err(format!("relocate task failed: {e}")));
        match moved {
            Ok(has_moved) => has_moved || !is_elsewhere,
            Err(e) => {
                tracing::warn!("[task:{gid}] relocate_partial failed: {e}");
                false
            }
        }
    }

    // Another remote file must not resume from this one's bytes
    async fn owns_slsk_partial(
        &self,
        gid: &str,
        from: &Location,
        from_name: &str,
        to_name: &str,
    ) -> bool {
        if from_name != to_name {
            return false;
        }
        let Some(part) = crate::engine::slsk::partial_path_for_uri(&from.uri, &from.dir) else {
            return true;
        };
        !is_part_claimed(&part)
            && !is_reserved(&reserved_part_paths(&self.tasks, gid, None).await, &part)
    }

    async fn ed2k_move_source(&self, gid: &str, from: &Location) -> Option<Ed2kSource> {
        let link = crate::engine::ed2k::parse_ed2k_link(&from.uri).ok()?;
        let name = ed2k_file_name(&from.out, &link);
        let source = crate::engine::ed2k::partial::final_path(&from.dir, name);
        let live = self.workers.gids();
        let tasks = self.tasks.read().await;
        let users = ed2k_partial_users(&tasks, &[gid.to_string()], &live).remove(&source);
        Some((link, source, users))
    }
}

type Ed2kSource = (
    crate::engine::ed2k::types::Ed2kFileLink,
    PathBuf,
    Option<HashSet<[u8; 16]>>,
);
