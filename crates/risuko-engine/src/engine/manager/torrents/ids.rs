use super::*;

pub(crate) async fn owner_of_torrent(
    torrent_ids: &RwLock<HashMap<String, usize>>,
    tasks: &RevLock,
    gid: &str,
    torrent_id: usize,
) -> Option<String> {
    let ids = torrent_ids.read().await;
    let tasks = tasks.read().await;
    let owner = tasks.iter().find(|t| {
        t.gid != gid && t.status != TaskStatus::Removed && ids.get(&t.gid) == Some(&torrent_id)
    });
    owner.map(|t| t.gid.clone())
}

pub(crate) fn torrent_runs_elsewhere(
    tasks: &[DownloadTask],
    torrent_ids: &HashMap<String, usize>,
    updating: &HashSet<String>,
    gid: &str,
    info_hash: &str,
) -> bool {
    tasks.iter().any(|t| {
        t.gid != gid
            && t.kind == TaskKind::Torrent
            && (t.status == TaskStatus::Active
                || torrent_ids.contains_key(&t.gid)
                || is_being_checked(t, updating))
            && has_info_hash(t, info_hash)
    })
}

pub(super) fn has_info_hash(task: &DownloadTask, info_hash: &str) -> bool {
    let own = task.info_hash.as_deref();
    own.is_some_and(|own| own.eq_ignore_ascii_case(info_hash))
}

// A task whose torrent the engine dropped for this one has nothing left to seed
pub(super) async fn remember_torrent_id(
    engine: Option<&TorrentEngine>,
    torrent_ids: &RwLock<HashMap<String, usize>>,
    tasks: &RevLock,
    gid: &str,
    torrent_id: usize,
) {
    let managed: Option<HashSet<usize>> = engine.map(|engine| {
        let torrents = engine.list_managed_torrents().into_iter();
        torrents.map(|(id, _)| id).collect()
    });
    let dropped: Vec<String> = {
        let mut ids = torrent_ids.write().await;
        let mut dropped = Vec::new();
        if let Some(managed) = &managed {
            ids.retain(|owner, id| {
                let keeps = owner == gid || managed.contains(id);
                if !keeps {
                    dropped.push(owner.clone());
                }
                keeps
            });
        }
        ids.insert(gid.to_string(), torrent_id);
        dropped
    };
    if dropped.is_empty() {
        return;
    }
    for task in tasks.write().await.iter_mut() {
        if dropped.contains(&task.gid) && task.status == TaskStatus::Active {
            clear_seeding(task);
            task.status = TaskStatus::Complete;
            task.download_speed = 0;
        }
    }
}

// Gives the task its loaded torrent. False when the task was removed meanwhile
pub(crate) async fn settle_torrent(
    engine: &TorrentEngine,
    torrent_ids: &RwLock<HashMap<String, usize>>,
    tasks: &RevLock,
    gid: &str,
    torrent_id: usize,
) -> bool {
    remember_torrent_id(Some(engine), torrent_ids, tasks, gid, torrent_id).await;
    let status = {
        let tasks = tasks.read().await;
        tasks.iter().find(|t| t.gid == gid).map(|t| t.status)
    };
    match status {
        None | Some(TaskStatus::Removed) => {
            torrent_ids.write().await.remove(gid);
            false
        }
        Some(TaskStatus::Paused) => {
            engine.pause(torrent_id).await.ok();
            true
        }
        // A task that finished or failed in this moment keeps its torrent like any other
        Some(
            TaskStatus::Active
            | TaskStatus::Waiting
            | TaskStatus::Scheduled
            | TaskStatus::Complete
            | TaskStatus::Error,
        ) => true,
    }
}
