use super::*;

type Stats = HashMap<String, (usize, torrent::TorrentStats)>;

#[derive(Clone, Copy)]
struct Tick {
    seed_goal: SeedGoal,
    // A resume during this tick makes its snapshot of the engine stale
    is_stale: bool,
}

#[derive(Default)]
struct Effects {
    halted: Vec<String>,
    write_halted: Vec<String>,
    to_stamp: Vec<String>,
    has_flush_mark: bool,
}

impl TaskManager {
    pub(super) async fn sync_torrents(&self, gids: Vec<String>, seed_goal: SeedGoal) {
        let mut effects = Effects::default();
        if !gids.is_empty() {
            let resume_seq = self.torrent_resume_seq.load(Ordering::SeqCst);
            let stats = self.torrent_stats(gids).await;
            let mut tasks = self.tasks.write().await;
            let tick = Tick {
                seed_goal,
                is_stale: self.torrent_resume_seq.load(Ordering::SeqCst) != resume_seq,
            };
            for task in tasks.iter_mut() {
                let is_running =
                    task.kind == TaskKind::Torrent && task.status == TaskStatus::Active;
                match stats.get(&task.gid).filter(|_| is_running) {
                    Some((id, stats)) => {
                        self.sync_torrent(task, *id, stats, tick, &mut effects);
                    }
                    None => {
                        task.swarm_seeders = None;
                        task.swarm_leechers = None;
                    }
                }
            }
        }
        self.pause_halted(&effects).await;
        self.save_new_flush_marks(effects.has_flush_mark).await;
        self.record_file_stamps(effects.to_stamp).await;
    }

    async fn torrent_stats(&self, gids: Vec<String>) -> Stats {
        let Some(engine) = self.torrent_engine.read().await.clone() else {
            return Stats::new();
        };
        let ids = self.torrent_ids.read().await;
        gids.into_iter()
            .filter_map(|gid| {
                let id = *ids.get(&gid)?;
                engine.get_torrent_stats(id).map(|stats| (gid, (id, stats)))
            })
            .collect()
    }

    fn sync_torrent(
        &self,
        task: &mut DownloadTask,
        id: usize,
        stats: &torrent::TorrentStats,
        tick: Tick,
        effects: &mut Effects,
    ) {
        task.total_length = stats.total_bytes;
        task.completed_length = stats.downloaded_bytes;
        task.upload_length = self.torrent_upload_total(task, id, stats.uploaded_bytes);
        task.download_speed = stats.download_speed;
        task.upload_speed = stats.upload_speed;
        task.connections = stats.num_peers;
        task.num_seeders = stats.num_seeders;
        task.swarm_seeders = stats.swarm_seeders;
        task.swarm_leechers = stats.swarm_leechers;
        sync_torrent_metadata(task, stats);

        let is_scanned =
            stats.error.is_none() && (stats.is_finished || stats.file_scan == FileScan::Done);
        let before_check = self.take_finished_check(task, stats, tick, is_scanned, effects);

        // Without this record the torrent takes its own files for foreign ones after a crash
        if task.record_initialized_bt_files(&stats.owned_files) {
            self.request_save();
        }
        if is_scanned || (stats.error.is_none() && stats.downloaded_bytes > 0) {
            task.bt_files_initialized = true;
        }
        self.surface_torrent_error(task, stats, tick, effects);
        effects.has_flush_mark |=
            remember_failed_flush(task, stats.flush_failed, crate::engine::boot_id::current());
        if wants_file_stamps(task, stats.is_finished, &mut self.stamp_attempts.lock()) {
            effects.to_stamp.push(task.gid.clone());
        }

        if tick.is_stale || !stats.is_finished || task.status != TaskStatus::Active {
            return;
        }
        if !task.seeder {
            self.finish_torrent(task, before_check, tick.seed_goal, effects);
        } else if finish_seeding_if_due(task, tick.seed_goal, &self.events) {
            effects.halted.push(task.gid.clone());
        }
    }

    // What the task was before its files were checked, once the check has ended
    fn take_finished_check(
        &self,
        task: &mut DownloadTask,
        stats: &torrent::TorrentStats,
        tick: Tick,
        is_scanned: bool,
        effects: &mut Effects,
    ) -> Option<BeforeCheck> {
        if tick.is_stale {
            return None;
        }
        task.verified_length =
            verified_length(task, stats.file_scan, stats.total_bytes, stats.is_finished);
        let before = task.bt_recheck.take_if(|_| is_scanned)?;
        self.signal_task_list_change();
        if !stats.is_finished {
            go_on_after_check(task, before, &self.events);
            if task.status == TaskStatus::Paused {
                effects.halted.push(task.gid.clone());
            }
        }
        Some(before)
    }

    fn surface_torrent_error(
        &self,
        task: &mut DownloadTask,
        stats: &torrent::TorrentStats,
        tick: Tick,
        effects: &mut Effects,
    ) {
        let Some(error) = stats.error.as_ref() else {
            return;
        };
        if !surfaces_torrent_error(task, stats.is_finished, tick.is_stale, stats.storage_error) {
            return;
        }
        effects.write_halted.push(task.gid.clone());
        task.status = TaskStatus::Error;
        task.error_code = Some(classify_error(error, "torrent").to_string());
        task.error_message = Some(error.clone());
        task.download_speed = 0;
        clear_seeding(task);
        self.events.send(EngineEvent::DownloadError {
            gid: task.gid.clone(),
        });
    }

    // Every piece is there, so the task starts to seed or is done
    fn finish_torrent(
        &self,
        task: &mut DownloadTask,
        before_check: Option<BeforeCheck>,
        seed_goal: SeedGoal,
        effects: &mut Effects,
    ) {
        let was_finished = before_check.is_some_and(BeforeCheck::was_finished);
        let was = |status| before_check.is_some_and(|before| before.status == status);
        let is_newly_downloaded = !seeds_in_place(&task.options) && !was_finished;
        let gid = task.gid.clone();
        if !was(TaskStatus::Complete) && should_seed(task, seed_goal) {
            start_seeding(task);
            if was(TaskStatus::Paused) {
                pause_after_check(task);
                effects.halted.push(gid.clone());
            }
            if is_newly_downloaded {
                self.events.send(EngineEvent::BtDownloadComplete {
                    gid: gid.clone(),
                    seeding: true,
                });
            }
        } else {
            task.status = TaskStatus::Complete;
            task.download_speed = 0;
            task.upload_speed = 0;
            effects.halted.push(gid.clone());
            if is_newly_downloaded {
                self.events.send(EngineEvent::BtDownloadComplete {
                    gid: gid.clone(),
                    seeding: false,
                });
                self.events.send(EngineEvent::DownloadComplete {
                    gid: gid.clone(),
                    seeded: false,
                });
            }
        }
        if was_finished {
            self.events.send(EngineEvent::BtFilesChecked {
                gid,
                missing: 0,
                paused: task.status == TaskStatus::Paused,
            });
        }
    }

    async fn pause_halted(&self, effects: &Effects) {
        if effects.halted.is_empty() && effects.write_halted.is_empty() {
            return;
        }
        let Some(engine) = self.torrent_engine.read().await.clone() else {
            return;
        };
        let ids = self.torrent_ids.read().await;
        let of = |gids: &[String]| {
            gids.iter()
                .filter_map(|gid| ids.get(gid).copied())
                .collect()
        };
        let halted: Vec<usize> = of(&effects.halted);
        let write_halted: Vec<usize> = of(&effects.write_halted);
        for id in halted {
            let engine = engine.clone();
            tokio::spawn(async move {
                engine.pause(id).await.ok();
            });
        }
        for id in write_halted {
            let engine = engine.clone();
            tokio::spawn(async move {
                engine.pause_if_halted(id).await.ok();
            });
        }
    }
}
