use super::*;

impl TaskManager {
    pub(super) const MAX_STOPPED_RESULTS: usize = 1000;

    pub(super) async fn enforce_result_cap(&self) {
        let oldest: HashSet<String> = {
            let tasks = self.tasks.read().await;
            let stopped = || tasks.iter().filter(|t| t.status.is_stopped());
            let excess = stopped().count().saturating_sub(Self::MAX_STOPPED_RESULTS);
            stopped().take(excess).map(|t| t.gid.clone()).collect()
        };
        if !oldest.is_empty() {
            self.drop_results(oldest).await;
        }
    }

    pub async fn purge_download_result(&self) {
        let stopped = self
            .read_tasks(|tasks| {
                let stopped = tasks.iter().filter(|t| t.status.is_stopped());
                stopped.map(|t| t.gid.clone()).collect()
            })
            .await;
        self.drop_results(stopped).await;
    }

    pub async fn remove_download_result(&self, gid: &str) -> Result<(), String> {
        let is_stopped = self.read_task(gid, |task| task.status.is_stopped()).await;
        if is_stopped == Some(true) && self.drop_results(HashSet::from([gid.to_string()])).await {
            return Ok(());
        }
        Err(format!("GID {gid} not found or not stopped"))
    }

    async fn drop_results(&self, mut gids: HashSet<String>) -> bool {
        // In one order, so that two of these cannot wait for each other
        let mut ordered: Vec<&String> = gids.iter().collect();
        ordered.sort_unstable();
        let mut turns = Vec::with_capacity(ordered.len());
        for gid in ordered {
            turns.push(self.task_locks.lock(gid).await);
        }
        // One may have been restarted while this waited for its turn
        let torrents: Vec<String> = {
            let tasks = self.tasks.read().await;
            let stopped = tasks
                .iter()
                .filter(|t| t.status.is_stopped() && gids.contains(&t.gid));
            let (stopped, torrents) = stopped.fold(
                (HashSet::new(), Vec::new()),
                |(mut stopped, mut torrents), task| {
                    if task.kind == TaskKind::Torrent {
                        torrents.push(task.gid.clone());
                    }
                    stopped.insert(task.gid.clone());
                    (stopped, torrents)
                },
            );
            gids = stopped;
            torrents
        };

        self.remove_leftovers(&gids).await;
        for gid in &torrents {
            self.forget_saved_torrent_file(gid).await;
            self.drop_torrent_engine_entry(gid).await;
        }
        let mut tasks = self.tasks.write().await;
        let count = tasks.len();
        tasks.retain(|t| !(t.status.is_stopped() && gids.contains(&t.gid)));
        let has_dropped = tasks.len() < count;
        drop(tasks);
        if has_dropped {
            self.signal_task_list_change();
        }
        has_dropped
    }

    pub(super) async fn remove_leftovers(&self, gids: &HashSet<String>) {
        self.remove_hls_folders(gids).await;
        self.cleanup_ed2k_partials(gids).await;
        self.cleanup_swarm_partials(gids).await;
    }

    async fn remove_hls_folders(&self, gids: &HashSet<String>) {
        let mut folders: HashMap<String, Vec<String>> = HashMap::new();
        for task in self.tasks.read().await.iter() {
            if task.kind == TaskKind::M3u8 && gids.contains(&task.gid) {
                let in_dir = folders.entry(task.dir.clone()).or_default();
                in_dir.push(task.gid.clone());
            }
        }
        if folders.is_empty() {
            return;
        }
        let removal = move || {
            for (dir, gids) in &folders {
                crate::engine::m3u8::remove_folders(Path::new(dir), gids);
            }
        };
        let _ = tokio::task::spawn_blocking(removal).await;
    }

    async fn cleanup_ed2k_partials(&self, gids: &HashSet<String>) {
        let live = self.workers.gids();
        let targets: Vec<_> = {
            let tasks = self.tasks.read().await;
            let dropped = |t: &&DownloadTask| t.kind == TaskKind::Ed2k && gids.contains(&t.gid);
            if !tasks.iter().any(|t| dropped(&t)) {
                return;
            }
            let except: Vec<String> = tasks
                .iter()
                .filter(dropped)
                .map(|t| t.gid.clone())
                .collect();
            let users = ed2k_partial_users(&tasks, &except, &live);
            tasks
                .iter()
                .filter(dropped)
                .filter_map(ed2k_target)
                .map(|(path, link)| {
                    let users = users.get(&path).cloned();
                    (path, link, users)
                })
                .collect()
        };
        let config_dir = self.config_dir.clone();
        let _ = tokio::task::spawn_blocking(move || {
            for (path, link, users) in targets {
                remove_ed2k_leftovers(&config_dir, &path, &link, users.as_ref());
            }
        })
        .await;
    }

    async fn cleanup_swarm_partials(&self, gids: &HashSet<String>) {
        let (targets, kept) = {
            let tasks = self.tasks.read().await;
            let targets: Vec<(String, PathBuf)> = tasks
                .iter()
                .filter(|t| {
                    gids.contains(&t.gid) && t.status != TaskStatus::Complete && t.kind.is_swarm()
                })
                .filter_map(|t| {
                    let uri = t.uris.first()?;
                    Some((t.gid.clone(), legacy_partial_path(uri, &t.dir)?))
                })
                .collect();
            if targets.is_empty() {
                return;
            }
            let kept: HashSet<PathBuf> = tasks
                .iter()
                .filter(|task| {
                    !gids.contains(&task.gid)
                        && !matches!(task.status, TaskStatus::Complete | TaskStatus::Removed)
                })
                .filter_map(partial_in_use)
                .map(|part| crate::engine::part_claim::normalized_path_key(&part))
                .collect();
            (targets, kept)
        };
        for (gid, path) in targets {
            let key = crate::engine::part_claim::normalized_path_key(&path);
            if crate::engine::part_claim::is_part_claimed(&path) || kept.contains(&key) {
                tracing::warn!(
                    "[task:{gid}] keeping {}: another unfinished download owns it",
                    path.display()
                );
                continue;
            }
            if let Err(e) = tokio::fs::remove_file(&path).await {
                if e.kind() != std::io::ErrorKind::NotFound {
                    tracing::warn!("could not delete {}: {e}", path.display());
                }
            }
            let _ =
                tokio::fs::remove_file(crate::engine::gnutella::swarm::map_path_for(&path)).await;
        }
    }
}

fn partial_in_use(task: &DownloadTask) -> Option<PathBuf> {
    let uri = task.uris.first()?;
    match task.kind {
        TaskKind::Http | TaskKind::Metalink if task.completed_length > 0 => {
            Some(http::initial_part_path(&task.dir, &task.out, uri))
        }
        TaskKind::Ftp if task.completed_length > 0 => {
            crate::engine::ftp::initial_part_path(&task.dir, &task.out, uri)
        }
        TaskKind::Ed2k => Some(crate::engine::ed2k::partial::part_path(
            &ed2k_target(task)?.0,
        )),
        kind if kind.is_swarm() => legacy_partial_path(uri, &task.dir),
        _ => None,
    }
}
