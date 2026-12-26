use super::*;

pub(in crate::engine::manager) fn wants_file_stamps(
    task: &mut DownloadTask,
    finished: bool,
    attempted: &mut HashSet<String>,
) -> bool {
    if !finished {
        attempted.remove(&task.gid);
        task.bt_file_stamps.clear();
        return false;
    }
    if task.bt_flush_failed_boot.is_some() {
        return false;
    }
    task.bt_file_stamps.is_empty() && attempted.insert(task.gid.clone())
}

pub(in crate::engine::manager) fn remember_failed_flush(
    task: &mut DownloadTask,
    flush_failed: bool,
    boot: Option<&str>,
) -> bool {
    if !flush_failed || task.bt_flush_failed_boot.is_some() {
        return false;
    }
    task.bt_flush_failed_boot = Some(boot.unwrap_or(crate::engine::boot_id::UNKNOWN).to_string());
    task.forget_known_files();
    true
}

pub(in crate::engine::manager) fn takes_late_file_stamps(task: &DownloadTask, gid: &str) -> bool {
    task.gid == gid
        && task.kind == TaskKind::Torrent
        && task.bt_file_stamps.is_empty()
        && task.bt_flush_failed_boot.is_none()
}

pub(in crate::engine::manager) fn takes_resume_record(task: &DownloadTask) -> bool {
    task.kind == TaskKind::Torrent
        && task.bt_file_stamps.is_empty()
        && task.bt_flush_failed_boot.is_none()
        && task.has_initialized_bt_files()
}

pub(in crate::engine::manager) fn forget_failed_flushes_from_earlier_boots(
    tasks: &mut [DownloadTask],
    boot: Option<&str>,
) -> bool {
    let mut changed = false;
    for task in tasks.iter_mut().filter(|t| t.kind == TaskKind::Torrent) {
        if task
            .bt_flush_failed_boot
            .as_deref()
            .is_some_and(|mark| !crate::engine::boot_id::same_boot(mark, boot))
        {
            task.bt_flush_failed_boot = None;
            changed = true;
        }
    }
    changed
}

#[derive(Default)]
struct StoppedTorrent<'a> {
    has_failed_flush: bool,
    resume: Option<TaskResumeRecord>,
    owned_files: &'a [usize],
}

impl StoppedTorrent<'_> {
    fn is_news_for(&self, task: &DownloadTask) -> bool {
        (self.has_failed_flush && task.bt_flush_failed_boot.is_none())
            || (self.resume.is_some() && takes_resume_record(task))
            || task.has_new_initialized_bt_files(self.owned_files)
    }

    fn save_in(&self, task: &mut DownloadTask) {
        remember_failed_flush(
            task,
            self.has_failed_flush,
            crate::engine::boot_id::current(),
        );
        task.record_initialized_bt_files(self.owned_files);
        if let Some(record) = self.resume.as_ref().filter(|_| takes_resume_record(task)) {
            task.bt_resume = Some(record.clone());
        }
    }
}

fn stopped_by_task<'a>(
    stopped: &'a torrent::StoppedTorrents,
    torrent_ids: &'a HashMap<String, usize>,
) -> HashMap<&'a str, StoppedTorrent<'a>> {
    let resume: HashMap<usize, &risuko_bt::ResumeRecord> =
        stopped.resume.iter().map(|(id, r)| (*id, r)).collect();
    let owned: HashMap<usize, &[usize]> = stopped
        .owned_files
        .iter()
        .map(|(id, files)| (*id, files.as_slice()))
        .collect();
    torrent_ids
        .iter()
        .map(|(gid, id)| {
            let torrent = StoppedTorrent {
                has_failed_flush: stopped.flush_failed.contains(id),
                resume: resume.get(id).map(|r| TaskResumeRecord::from_record(r)),
                owned_files: owned.get(id).copied().unwrap_or_default(),
            };
            (gid.as_str(), torrent)
        })
        .collect()
}

impl TaskManager {
    pub(in crate::engine::manager) async fn record_file_stamps(&self, gids: Vec<String>) {
        if gids.is_empty() {
            return;
        }
        let targets: Vec<(String, usize)> = {
            let ids = self.torrent_ids.read().await;
            gids.into_iter()
                .filter_map(|gid| {
                    let tid = *ids.get(&gid)?;
                    Some((gid, tid))
                })
                .collect()
        };
        let Some(te) = self.torrent_engine.read().await.clone() else {
            return;
        };
        let tasks = self.tasks.clone();
        let attempted = self.stamp_attempts.clone();
        tokio::spawn(async move {
            for (gid, tid) in targets {
                let Some(stamps) = te.complete_file_stamps(tid).await else {
                    continue;
                };
                let owned = te
                    .get_torrent_stats(tid)
                    .map(|stats| stats.owned_files)
                    .unwrap_or_default();
                let stored = TaskFileStamp::from_stamps(&stamps);
                if stored.is_empty() {
                    continue;
                }
                let mut tasks = tasks.write().await;
                if !attempted.lock().contains(&gid) {
                    continue;
                }
                if let Some(task) = tasks.iter_mut().find(|t| takes_late_file_stamps(t, &gid)) {
                    task.bt_file_stamps = stored;
                    task.record_initialized_bt_files(&owned);
                    task.bt_files_initialized = true;
                }
            }
        });
    }

    pub(in crate::engine::manager) async fn save_new_flush_marks(&self, marked: bool) {
        if !marked {
            return;
        }
        if let Err(e) = self.save_session().await {
            tracing::error!("Failed to save session after a failed flush: {e}");
        }
    }

    pub(in crate::engine::manager) async fn remember_stopped_torrents(
        &self,
        stopped: torrent::StoppedTorrents,
        torrent_ids: &HashMap<String, usize>,
    ) {
        let by_task = stopped_by_task(&stopped, torrent_ids);
        let is_news = |task: &DownloadTask| {
            task.kind == TaskKind::Torrent
                && by_task
                    .get(task.gid.as_str())
                    .is_some_and(|torrent| torrent.is_news_for(task))
        };
        if !self.tasks.read().await.iter().any(is_news) {
            return;
        }
        for task in self.tasks.write().await.iter_mut() {
            if task.kind != TaskKind::Torrent {
                continue;
            }
            if let Some(torrent) = by_task.get(task.gid.as_str()) {
                torrent.save_in(task);
            }
        }
        if let Err(e) = self.save_session().await {
            tracing::error!("Failed to save session after stopping the torrents: {e}");
        }
    }
}
