use super::*;

pub(crate) fn saved_torrent_path_in(config_dir: &Path, info_hash: &str) -> Option<PathBuf> {
    if info_hash.is_empty() || !info_hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(
        config_dir
            .join("torrents")
            .join(format!("{}.torrent", info_hash.to_ascii_lowercase())),
    )
}

// By hash, the task itself may be gone from the list already
pub(crate) async fn forget_saved_torrent_file_in(
    config_dir: &Path,
    tasks: &RevLock,
    gid: &str,
    info_hash: &str,
) {
    let is_shared = tasks.read().await.iter().any(|t| {
        t.gid != gid
            && t.kind == TaskKind::Torrent
            && t.status != TaskStatus::Removed
            && has_info_hash(t, info_hash)
    });
    if is_shared {
        return;
    }
    if let Some(path) = saved_torrent_path_in(config_dir, info_hash) {
        tokio::fs::remove_file(path).await.ok();
    }
}

pub(crate) async fn persist_torrent_file_in(config_dir: &Path, info_hash: &str, data: &[u8]) {
    let Some(path) = saved_torrent_path_in(config_dir, info_hash) else {
        return;
    };
    if let Some(parent) = path.parent() {
        if let Err(e) = tokio::fs::create_dir_all(parent).await {
            tracing::warn!("could not create {}: {e}", parent.display());
            return;
        }
    }
    let target = path.clone();
    let data = data.to_vec();
    let saved =
        tokio::task::spawn_blocking(move || crate::traits::write_file_atomically(&target, &data))
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
    if let Err(e) = saved {
        tracing::warn!("could not save {}: {e}", path.display());
    }
}

impl TaskManager {
    pub(crate) fn saved_torrent_path(&self, info_hash: &str) -> Option<PathBuf> {
        saved_torrent_path_in(&self.config_dir, info_hash)
    }

    pub(crate) async fn forget_saved_torrent_file(&self, gid: &str) {
        let info_hash = {
            let tasks = self.tasks.read().await;
            let task = tasks
                .iter()
                .find(|t| t.gid == gid && t.kind == TaskKind::Torrent);
            task.and_then(|t| t.info_hash.clone())
        };
        if let Some(info_hash) = info_hash {
            forget_saved_torrent_file_in(&self.config_dir, &self.tasks, gid, &info_hash).await;
        }
    }

    pub(crate) async fn known_metadata_of(
        &self,
        engine: &TorrentEngine,
        info_hash: String,
    ) -> Option<Arc<risuko_bt::TorrentMeta>> {
        let (engine, config_dir) = (engine.clone(), self.config_dir.clone());
        tokio::task::spawn_blocking(move || known_metadata(&engine, &config_dir, &info_hash))
            .await
            .ok()
            .flatten()
    }
}
