use super::*;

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
