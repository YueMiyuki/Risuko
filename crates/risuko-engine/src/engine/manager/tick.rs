use super::*;

impl TaskManager {
    pub async fn update_progress(&self) {
        self.enforce_result_cap().await;

        let needs_sync = {
            let tasks_ro = self.tasks.read().await;
            let any_work = tasks_ro.iter().any(|t| {
                matches!(
                    t.status,
                    TaskStatus::Active | TaskStatus::Waiting | TaskStatus::Scheduled
                )
            });
            if !any_work {
                return;
            }
            tasks_ro
                .iter()
                .any(|t| t.status == TaskStatus::Active || t.seeding_since > 0)
        };

        if needs_sync {
            let (global_seed_goal, bt_create_subfolder_default) = {
                let opts = self.options.read().await;
                (
                    opts.seed_goal(),
                    opts.get_bool("bt-create-subfolder").unwrap_or(true),
                )
            };

            let active_torrent_gids = {
                let active = self.active_downloads.read().await;
                let mut tasks = self.tasks.write().await;
                let mut active_torrent_gids = Vec::new();
                let now = crate::engine::util::now_ms();

                for task in tasks.iter_mut() {
                    checkpoint_seed_clock(task, now);
                    if task.status != TaskStatus::Active {
                        continue;
                    }
                    if task.kind == TaskKind::Torrent {
                        active_torrent_gids.push(task.gid.clone());
                    }
                    if let Some(ad) = active.get(&task.gid) {
                        if task.kind == TaskKind::Metalink {
                            for file in &ad.metalink_files {
                                file.write_progress(&mut task.files);
                            }
                            task.download_speed = ad
                                .metalink_files
                                .iter()
                                .map(|file| file.counters.speed.load(Ordering::Relaxed))
                                .sum();
                            task.connections = ad
                                .metalink_files
                                .iter()
                                .map(|file| file.counters.connections.load(Ordering::Relaxed))
                                .sum();
                            metalink_rollup_totals(task);
                            continue;
                        }
                        task.total_length = ad.total.load(Ordering::Relaxed);
                        task.completed_length = ad.completed.load(Ordering::Relaxed);
                        task.download_speed = ad.speed.load(Ordering::Relaxed);
                        task.connections = ad.connections.load(Ordering::Relaxed);
                        if task.kind == TaskKind::Ed2k {
                            task.ed2k_kad = ad.kad_status.lock().as_ref().map(ed2k_kad_task_status);
                            if let Some(upload) = &ad.ed2k_upload {
                                task.upload_length = upload.uploaded();
                                task.upload_speed = upload.speed();
                                if task.seeder {
                                    task.connections = upload.peers();
                                    if !should_seed(task, global_seed_goal) {
                                        finish_seeding(task, &self.events);
                                        ad.cancel_token.cancel();
                                        continue;
                                    }
                                }
                            }
                        }

                        if let Some(name) = ad.adopted_filename.lock().clone() {
                            if !name.is_empty() && task.out != name {
                                task.out = name.clone();
                                if let Some(f) = task.files.first_mut() {
                                    f.path = format!("{}/{}", task.dir, name);
                                }
                            }
                        }

                        let conns = ad.connections.load(Ordering::Relaxed);
                        if !ad.chunk_completed.is_empty() && task.total_length > 0 && conns > 1 {
                            task.chunk_progress =
                                chunk_progress(&ad.chunk_completed, task.total_length);
                        } else {
                            task.chunk_progress.clear();
                        }
                        if let Some(tracker) = &ad.mirrors {
                            task.mirror_progress = mirror_progress(task, tracker);
                        }

                        if let Some(f) = task
                            .files
                            .first_mut()
                            .filter(|_| task.kind != TaskKind::Usenet)
                        {
                            f.length = task.total_length.to_string();
                            f.completed_length = task.completed_length.to_string();
                            if looks_like_url(&f.path) {
                                let filename = if !task.out.is_empty() {
                                    task.out.clone()
                                } else if let Some(uri) = task.uris.first() {
                                    let name = http::infer_filename_from_uri(uri);
                                    format!("{name}.part")
                                } else {
                                    String::new()
                                };
                                if !filename.is_empty() {
                                    let display =
                                        filename.strip_suffix(".part").unwrap_or(&filename);
                                    f.path = format!("{}/{}", task.dir, display);
                                }
                            }
                        }
                    }
                }

                active_torrent_gids
            };

            let resume_seq = self.torrent_resume_seq.load(Ordering::SeqCst);
            let has_active_torrents = !active_torrent_gids.is_empty();
            let torrent_stats_by_gid: HashMap<String, (usize, torrent::TorrentStats)> =
                if !has_active_torrents {
                    HashMap::new()
                } else {
                    let te = self.torrent_engine.read().await.clone();
                    if let Some(ref te) = te {
                        let tid_guard = self.torrent_ids.read().await;
                        active_torrent_gids
                            .into_iter()
                            .filter_map(|gid| {
                                let tid = *tid_guard.get(&gid)?;
                                te.get_torrent_stats(tid).map(|stats| (gid, (tid, stats)))
                            })
                            .collect()
                    } else {
                        HashMap::new()
                    }
                };

            let mut halted = Vec::new();
            let mut write_halted = Vec::new();
            let mut to_stamp = Vec::new();
            let mut flush_marked = false;
            if has_active_torrents {
                let mut tasks = self.tasks.write().await;
                let resumed_since_snapshot =
                    self.torrent_resume_seq.load(Ordering::SeqCst) != resume_seq;
                for task in tasks.iter_mut() {
                    if task.kind != TaskKind::Torrent || task.status != TaskStatus::Active {
                        if !task.peers.is_empty() {
                            task.peers = Vec::new();
                        }
                        task.bt_peers_key = None;
                        task.swarm_seeders = None;
                        task.swarm_leechers = None;
                        continue;
                    }
                    if let Some((tid, stats)) = torrent_stats_by_gid.get(&task.gid) {
                        task.total_length = stats.total_bytes;
                        task.completed_length = stats.downloaded_bytes;
                        task.upload_length =
                            self.torrent_upload_total(task, *tid, stats.uploaded_bytes);
                        task.download_speed = stats.download_speed;
                        task.upload_speed = stats.upload_speed;
                        task.connections = stats.num_peers;
                        task.num_seeders = stats.num_seeders;
                        task.swarm_seeders = stats.swarm_seeders;
                        task.swarm_leechers = stats.swarm_leechers;

                        let num_pieces = stats
                            .metadata
                            .as_ref()
                            .map(|m| m.num_pieces)
                            .unwrap_or(task.num_pieces);
                        let peers_key = (stats.peers_seq, num_pieces);
                        if task.bt_peers_key != Some(peers_key) {
                            sync_peer_infos(&mut task.peers, &stats.peers, num_pieces);
                            task.bt_peers_key = Some(peers_key);
                        }

                        sync_torrent_metadata(task, stats, bt_create_subfolder_default);
                        let is_scanned = stats.error.is_none()
                            && (stats.is_finished || stats.file_scan == FileScan::Done);
                        let mut before_check = None;
                        if !resumed_since_snapshot {
                            task.verified_length = verified_length(task, stats);
                            if is_scanned {
                                before_check = task.bt_recheck.take();
                            }
                        }
                        if before_check.is_some() {
                            self.signal_task_list_change();
                        }
                        if let Some(before) = before_check.filter(|_| !stats.is_finished) {
                            go_on_after_check(task, before, &self.events);
                            if task.status == TaskStatus::Paused {
                                halted.push(task.gid.clone());
                            }
                        }

                        task.record_initialized_bt_files(&stats.owned_files);
                        if is_scanned || (stats.error.is_none() && stats.downloaded_bytes > 0) {
                            task.bt_files_initialized = true;
                        }
                        if let Some(error) = stats.error.as_ref() {
                            if surfaces_torrent_error(
                                task,
                                stats.is_finished,
                                resumed_since_snapshot,
                                stats.storage_error,
                            ) {
                                write_halted.push(task.gid.clone());
                                task.status = TaskStatus::Error;
                                task.error_code =
                                    Some(classify_error(error, "torrent").to_string());
                                task.error_message = Some(error.clone());
                                task.download_speed = 0;
                                clear_seeding(task);
                                self.events.send(EngineEvent::DownloadError {
                                    gid: task.gid.clone(),
                                });
                            }
                        }

                        flush_marked |= remember_failed_flush(
                            task,
                            stats.flush_failed,
                            crate::engine::boot_id::current(),
                        );
                        if wants_file_stamps(
                            task,
                            stats.is_finished,
                            &mut self.stamp_attempts.lock(),
                        ) {
                            to_stamp.push(task.gid.clone());
                        }

                        if resumed_since_snapshot
                            || !stats.is_finished
                            || task.status != TaskStatus::Active
                        {
                            continue;
                        }
                        if task.seeder {
                            if finish_seeding_if_due(task, global_seed_goal, &self.events) {
                                halted.push(task.gid.clone());
                            }
                        } else {
                            let was_finished = before_check.is_some_and(BeforeCheck::was_finished);
                            let was = |status| before_check.is_some_and(|b| b.status == status);
                            let downloaded = !seeds_in_place(&task.options) && !was_finished;
                            if !was(TaskStatus::Complete) && should_seed(task, global_seed_goal) {
                                start_seeding(task);
                                if was(TaskStatus::Paused) {
                                    pause_after_check(task);
                                    halted.push(task.gid.clone());
                                }
                                if downloaded {
                                    self.events.send(EngineEvent::BtDownloadComplete {
                                        gid: task.gid.clone(),
                                        seeding: true,
                                    });
                                }
                            } else {
                                task.status = TaskStatus::Complete;
                                task.download_speed = 0;
                                task.upload_speed = 0;
                                halted.push(task.gid.clone());
                                if downloaded {
                                    self.events.send(EngineEvent::BtDownloadComplete {
                                        gid: task.gid.clone(),
                                        seeding: false,
                                    });
                                    self.events.send(EngineEvent::DownloadComplete {
                                        gid: task.gid.clone(),
                                        seeded: false,
                                    });
                                }
                            }
                            if was_finished {
                                self.events.send(EngineEvent::BtFilesChecked {
                                    gid: task.gid.clone(),
                                    missing: 0,
                                    paused: task.status == TaskStatus::Paused,
                                });
                            }
                        }
                    } else {
                        task.swarm_seeders = None;
                        task.swarm_leechers = None;
                    }
                }
            }
            if !halted.is_empty() || !write_halted.is_empty() {
                let te = self.torrent_engine.read().await.clone();
                let (tids, halted_tids) = {
                    let tid_guard = self.torrent_ids.read().await;
                    let lookup = |gids: &[String]| -> Vec<usize> {
                        gids.iter()
                            .filter_map(|gid| tid_guard.get(gid).copied())
                            .collect()
                    };
                    (lookup(&halted), lookup(&write_halted))
                };
                if let Some(te) = te {
                    for tid in tids {
                        let te = te.clone();
                        tokio::spawn(async move {
                            te.pause(tid).await.ok();
                        });
                    }
                    for tid in halted_tids {
                        let te = te.clone();
                        tokio::spawn(async move {
                            te.pause_if_halted(tid).await.ok();
                        });
                    }
                }
            }
            self.save_new_flush_marks(flush_marked).await;
            self.record_file_stamps(to_stamp).await;
        }
        self.ensure_active_magnet_resolvers().await;
        self.check_scheduled_tasks().await;
        self.reconcile_active_set().await;
    }

    pub(crate) fn has_unsaved_session(&self) -> bool {
        self.saved_rev.load(Ordering::Relaxed) != self.tasks.rev()
    }

    pub(crate) async fn has_progress_work(&self) -> bool {
        let tasks = self.tasks.read().await;
        let mut stopped = 0usize;
        for t in tasks.iter() {
            if matches!(t.status, TaskStatus::Active | TaskStatus::Waiting)
                || (t.status == TaskStatus::Scheduled && !t.schedule_missed)
            {
                return true;
            }
            if t.status.is_stopped() {
                stopped += 1;
                if stopped > Self::MAX_STOPPED_RESULTS {
                    return true;
                }
            }
        }
        false
    }

    pub(crate) async fn wait_for_save_request(&self) {
        self.save_requested.notified().await;
    }
}

#[cfg(test)]
mod tests;
