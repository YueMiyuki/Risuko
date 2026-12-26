use super::*;

// The saved list as the engine takes it on, and whether it is still what the file says
pub(super) fn load_saved_tasks(
    session: &SessionManager,
    config_dir: &Path,
    options: &EngineOptions,
) -> (Vec<DownloadTask>, bool) {
    let (mut tasks, mut is_clean) = session.load_with_clean_flag();
    if options.purge_record_on_start() {
        is_clean &= !purge_stopped(config_dir, &mut tasks);
    }
    is_clean &=
        !forget_failed_flushes_from_earlier_boots(&mut tasks, crate::engine::boot_id::current());
    is_clean &= !give_duplicates_a_new_gid(&mut tasks);
    for task in &mut tasks {
        let has_leftover_articles = task.kind == TaskKind::Usenet
            && task.status == TaskStatus::Complete
            && !task.usenet_articles_dropped();
        if has_leftover_articles {
            task.drop_usenet_articles();
            is_clean = false;
        }
    }
    (tasks, is_clean)
}

// Drops the finished tasks along with what only they needed
fn purge_stopped(config_dir: &Path, tasks: &mut Vec<DownloadTask>) -> bool {
    let (purged, kept): (Vec<_>, Vec<_>) = std::mem::take(tasks)
        .into_iter()
        .partition(|task| task.status.is_stopped());
    *tasks = kept;

    let hash = |task: &DownloadTask| {
        let hash = task.info_hash.as_deref()?.to_ascii_lowercase();
        (task.kind == TaskKind::Torrent).then_some(hash)
    };
    let shared: HashSet<String> = tasks.iter().filter_map(hash).collect();
    for path in purged
        .iter()
        .filter_map(hash)
        .filter(|hash| !shared.contains(hash))
        .filter_map(|hash| saved_torrent_path_in(config_dir, &hash))
    {
        if let Err(e) = std::fs::remove_file(&path) {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!("could not delete {}: {e}", path.display());
            }
        }
    }
    let users = ed2k_partial_users(tasks, &[], &HashSet::new());
    for task in &purged {
        match task.kind {
            TaskKind::M3u8 => crate::engine::m3u8::remove_folders(
                Path::new(&task.dir),
                std::slice::from_ref(&task.gid),
            ),
            TaskKind::Ed2k => {
                if let Some((path, link)) = ed2k_target(task) {
                    remove_ed2k_leftovers(config_dir, &path, &link, users.get(&path));
                }
            }
            _ => {}
        }
    }
    !purged.is_empty()
}

pub(super) fn give_duplicates_a_new_gid(tasks: &mut [DownloadTask]) -> bool {
    let mut seen = HashSet::with_capacity(tasks.len());
    let mut has_renamed = false;
    for task in tasks {
        while !seen.insert(task.gid.clone()) {
            let gid = generate_gid();
            tracing::warn!(
                "Session contained duplicate GID {}; the later task becomes {gid}",
                task.gid
            );
            task.gid = gid;
            has_renamed = true;
        }
    }
    has_renamed
}

impl TaskManager {
    pub async fn save_session(&self) -> Result<(), String> {
        if !self.has_unsaved_session() {
            return Ok(());
        }
        let gate = self.save_gate.clone().lock_owned().await;
        if !self.has_unsaved_session() {
            return Ok(());
        }
        let (rev, data) = {
            let tasks = self.tasks.read().await;
            (self.tasks.rev(), SessionManager::encode(&tasks)?)
        };
        let session = self.session.clone();
        // The write outlives a cancelled caller, so it has to own the gate
        let (_gate, written) = tokio::task::spawn_blocking(move || {
            let written = session.write(&data);
            (gate, written)
        })
        .await
        .map_err(|e| format!("session save task failed: {e}"))?;
        written?;
        self.saved_rev.store(rev, Ordering::Relaxed);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
