use super::*;

pub(super) fn ed2k_file_name<'a>(
    out: &'a str,
    link: &'a crate::engine::ed2k::types::Ed2kFileLink,
) -> &'a str {
    if out.is_empty() {
        &link.file_name
    } else {
        out
    }
}

pub(super) fn ed2k_target(
    task: &DownloadTask,
) -> Option<(PathBuf, crate::engine::ed2k::types::Ed2kFileLink)> {
    let link = crate::engine::ed2k::parse_ed2k_link(task.uris.first()?).ok()?;
    let path =
        crate::engine::ed2k::partial::final_path(&task.dir, ed2k_file_name(&task.out, &link));
    Some((path, link))
}

async fn record_ed2k_target(tasks: &Arc<RevLock>, gid: &str, path: &Path) {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
        return;
    };
    let mut tasks = tasks.write().await;
    if let Some(task) = tasks.iter_mut().find(|t| t.gid == gid && t.out != name) {
        task.out = name;
        refresh_persisted_file_paths(task);
    }
}

pub(super) fn ed2k_partial_users(
    tasks: &[DownloadTask],
    except: &[String],
    live: &HashSet<String>,
) -> HashMap<PathBuf, HashSet<[u8; 16]>> {
    let mut users: HashMap<PathBuf, HashSet<[u8; 16]>> = HashMap::new();
    for (path, link) in tasks
        .iter()
        .filter(|t| {
            t.kind == TaskKind::Ed2k
                && !t.seeder
                && (live.contains(&t.gid)
                    || (!matches!(t.status, TaskStatus::Complete | TaskStatus::Removed)
                        && !except.contains(&t.gid)))
        })
        .filter_map(ed2k_target)
    {
        users.entry(path).or_default().insert(link.file_hash_bytes);
    }
    users
}

fn ed2k_partial_is_ours(
    path: &Path,
    link: &crate::engine::ed2k::types::Ed2kFileLink,
    users: Option<&HashSet<[u8; 16]>>,
) -> bool {
    let met = crate::engine::ed2k::partial::met_path(path);
    if crate::engine::ed2k::partial::load_met(&met, link).is_some() {
        users.is_none_or(|hashes| !hashes.contains(&link.file_hash_bytes))
    } else {
        !met.exists() && users.is_none()
    }
}

pub(super) fn remove_ed2k_leftovers(
    config_dir: &Path,
    path: &Path,
    link: &crate::engine::ed2k::types::Ed2kFileLink,
    users: Option<&HashSet<[u8; 16]>>,
) {
    crate::engine::ed2k::share::remove_known(config_dir, &link.file_hash_bytes);
    if ed2k_partial_is_ours(path, link, users) {
        crate::engine::ed2k::partial::remove_partial_files(path);
    }
}

pub(super) fn relocate_ed2k_partial(
    from: &Path,
    to: &Path,
    link: &crate::engine::ed2k::types::Ed2kFileLink,
    users: Option<&HashSet<[u8; 16]>>,
) -> Result<bool, String> {
    use crate::engine::ed2k::partial::{met_path, part_path, PathClaim};
    let (old_part, new_part) = (part_path(from), part_path(to));
    let (old_met, new_met) = (met_path(from), met_path(to));
    if !old_part.exists() {
        return Ok(false);
    }
    if from == to {
        return Ok(ed2k_partial_is_ours(from, link, users));
    }
    let Ok(_from_claim) = PathClaim::acquire(from) else {
        return Ok(false);
    };
    let _to_claim = PathClaim::acquire(to)?;
    if !old_part.exists() || !ed2k_partial_is_ours(from, link, users) {
        return Ok(false);
    }
    if new_part.exists() || new_met.exists() {
        return Err(format!(
            "Cannot relocate partial: destination already exists ({})",
            new_part.display()
        ));
    }
    if let Some(parent) = new_part.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| format!("Failed to create destination dir {}: {e}", parent.display()))?;
    }
    http::relocate_file_pair(&old_part, &new_part, &old_met, &new_met)?;
    Ok(true)
}

pub(super) fn ed2k_kad_task_status(status: &KadLookupStatus) -> Ed2kKadTaskStatus {
    let state = match status.state {
        KadState::Disabled => "disabled",
        KadState::Bootstrapping => "bootstrapping",
        KadState::Searching => "searching",
        KadState::Ready => "complete",
        KadState::Timeout => "timeout",
        KadState::Error => "error",
        KadState::Stopped => "disabled",
    };
    Ed2kKadTaskStatus {
        state: state.to_string(),
        queried_nodes: status.queried_nodes.min(u32::MAX as usize) as u32,
        discovered_sources: status.discovered_sources.min(u32::MAX as usize) as u32,
        error: status.error.clone(),
    }
}

async fn seed_ed2k(
    verified: Result<VerifiedFile, String>,
    share: &ShareContext,
    link: &crate::engine::ed2k::types::Ed2kFileLink,
    path: &Path,
    cancel: &CancellationToken,
) -> Result<PathBuf, String> {
    let verified = match verified {
        Ok(verified) => verified,
        Err(error) if cancel.is_cancelled() => return Err(error),
        Err(error) => {
            tracing::warn!("[ed2k] Not sharing {}: {error}", path.display());
            return Ok(path.to_path_buf());
        }
    };
    let _handle = share.share(
        SharedFile::complete(
            link.file_hash_bytes,
            link.file_name.clone(),
            link.file_size,
            path.to_path_buf(),
            verified.hashset,
        )
        .with_stamp(verified.stamp),
    );
    cancel.cancelled().await;
    Err("cancelled".to_string())
}

async fn begin_ed2k_seeding(
    tasks: &Arc<RevLock>,
    active: &Arc<RwLock<HashMap<String, ActiveDownload>>>,
    options: &Arc<RwLock<EngineOptions>>,
    events: &EventBroadcaster,
    gid: &str,
    worker_epoch: u64,
    path: &Path,
) -> bool {
    let uploaded = {
        let active = active.read().await;
        let Some(ad) = active.get(gid).filter(|ad| ad.epoch == worker_epoch) else {
            return false;
        };
        ad.ed2k_upload.as_ref().map(|upload| upload.uploaded())
    };
    let global = options.read().await.seed_goal();
    let mut tasks = tasks.write().await;
    let Some(task) = tasks
        .iter_mut()
        .find(|t| t.gid == gid && t.status == TaskStatus::Active)
    else {
        return false;
    };
    if let Some(uploaded) = uploaded {
        task.upload_length = uploaded;
    }
    if !should_seed(task, global) {
        return false;
    }
    start_seeding(task);
    task.completed_length = task.total_length;
    task.files = single_file(task, path, task.total_length);
    tracing::info!(
        "[task:{gid}] ed2k download complete, sharing {}",
        path.display()
    );
    events.send(EngineEvent::BtDownloadComplete {
        gid: gid.to_string(),
        seeding: true,
    });
    true
}

impl TaskManager {
    pub(super) fn spawn_ed2k_download(&self, task: &DownloadTask) {
        let gid = task.gid.clone();
        let uri = task.uris.first().cloned().unwrap_or_default();
        let dir = task.dir.clone();
        let out = task.out.clone();
        let task_options = task.options.clone();
        let seeding = task.seeder;
        let events = self.events.clone();
        let tasks = self.tasks.clone();
        let active = self.active_downloads.clone();
        let options = self.options.clone();
        let kad_service = self.kad_service();
        let kad_udp_port = self.kad_udp_port();
        let global_limiter = self.global_speed_limiter.clone();
        let task_limiters = self.task_limiters.clone();
        let task_upload_limiters = self.task_upload_limiters.clone();
        let shares = self.ed2k_shares.clone();
        let user_hash = self.ed2k_user_hash;
        let upload_runtime = self.ed2k_upload.read().clone();
        let uploads_enabled = upload_runtime.uploader().is_some();
        let ed2k_port_mapper = self.ed2k_port_mapper.clone();
        let kad_runtime = self.kad_runtime.clone();
        let config_dir = self.config_dir.clone();
        let upload_stats = Arc::new(UploadStats::with_uploaded(task.upload_length));
        let kad_status = Arc::new(risuko_util::sync::Mutex::new(Some(
            self.kad_initial_task_status(),
        )));

        let counters = Counters::new(task.total_length, 0);
        if seeding {
            counters
                .completed
                .store(task.total_length, Ordering::Relaxed);
        }
        let (worker_epoch, starting) =
            self.publish_starting_worker(&gid, counters.cancel_token.clone());
        tokio::spawn(async move {
            if uploads_enabled && ed2k_port_mapper.lock().is_none() {
                let opts = options.read().await;
                let kad = kad_runtime.read().clone();
                let mut guard = ed2k_port_mapper.lock();
                if guard.is_none() {
                    *guard = upload_runtime.port_mapper(&opts, &kad, None);
                }
            }
            let mut active_download = counters.to_active_plain(worker_epoch);
            active_download.kad_status = kad_status.clone();
            active_download.ed2k_upload = Some(upload_stats.clone());
            register_active_download(&active, &starting, gid.clone(), active_download).await;

            let still_active = tasks
                .read()
                .await
                .iter()
                .any(|task| task.gid == gid && task.status == TaskStatus::Active);
            if !still_active {
                counters.cancel_token.cancel();
                finish_task(
                    &tasks,
                    &active,
                    &events,
                    &gid,
                    worker_epoch,
                    "ed2k",
                    &counters,
                    Err("cancelled during P2P proxy reload".to_string()),
                    |_| {},
                    |task, _| task.total_length,
                    |_, e| classify_error(e, "ed2k"),
                )
                .await;
                return;
            }

            let file_link = crate::engine::ed2k::parse_ed2k_link(&uri);
            let effective_options = {
                let options = options.read().await;
                EngineOptions {
                    global: options.merge_task_options(&task_options),
                }
            };
            let share = ShareContext {
                registry: shares,
                user_hash,
                stats: upload_stats,
                limiter: register_task_limiter(
                    &task_upload_limiters,
                    &gid,
                    super::torrent::task_limit(&effective_options.global, "max-upload-limit"),
                ),
            };

            let c = counters.clone();
            let result = match file_link {
                Ok(link) if seeding => {
                    let path =
                        crate::engine::ed2k::partial::final_path(&dir, ed2k_file_name(&out, &link));
                    match upload_runtime {
                        UploadRuntime::Running(_) => {
                            async {
                                let _claim =
                                    crate::engine::ed2k::partial::PathClaim::acquire_async(
                                        path.clone(),
                                    )
                                    .await?;
                                let verified = verify_complete_file(
                                    config_dir,
                                    path.clone(),
                                    link.file_hash_bytes,
                                    link.file_size,
                                    c.cancel_token.clone(),
                                )
                                .await;
                                seed_ed2k(verified, &share, &link, &path, &c.cancel_token).await
                            }
                            .await
                        }
                        UploadRuntime::Disabled => Ok(path),
                        UploadRuntime::Failed(reason) => {
                            Err(format!("eD2K sharing is unavailable: {reason}"))
                        }
                    }
                }
                Ok(link) => {
                    async {
                        let p2p_proxy = effective_options.p2p_proxy_connector()?;
                        let throttle = risuko_bt::limiter::Throttle::new(
                            global_limiter,
                            register_task_limiter(
                                &task_limiters,
                                &gid,
                                super::torrent::task_limit(
                                    &effective_options.global,
                                    "max-download-limit",
                                ),
                            ),
                        );
                        let auto_rename = effective_options
                            .get_bool("auto-file-renaming")
                            .unwrap_or(true);
                        let target = {
                            let (dir, name, link) = (
                                dir.clone(),
                                ed2k_file_name(&out, &link).to_string(),
                                link.clone(),
                            );
                            tokio::task::spawn_blocking(move || {
                                crate::engine::ed2k::partial::reserve(
                                    &dir,
                                    &name,
                                    &link,
                                    auto_rename,
                                )
                            })
                            .await
                            .map_err(|e| format!("Reserve task failed: {e}"))??
                        };
                        record_ed2k_target(&tasks, &gid, target.path()).await;
                        let downloaded = crate::engine::ed2k::run_ed2k_download_with_proxy(
                            &link,
                            target,
                            auto_rename,
                            effective_options.ed2k_servers(),
                            effective_options.ed2k_port(),
                            kad_udp_port,
                            kad_service,
                            kad_status,
                            c.total,
                            c.completed,
                            c.speed,
                            c.connections,
                            c.cancel_token.clone(),
                            p2p_proxy,
                            throttle,
                            uploads_enabled.then(|| share.clone()),
                        )
                        .await;
                        if let Ok(done) = &downloaded {
                            record_ed2k_target(&tasks, &gid, &done.path).await;
                        }
                        let crate::engine::ed2k::download::Ed2kCompleted {
                            path,
                            hashset,
                            claim: _claim,
                        } = match downloaded {
                            Ok(done) if uploads_enabled => done,
                            other => return other.map(|done| done.path),
                        };
                        let verified = match remember_complete_file(
                            config_dir,
                            path.clone(),
                            link.file_hash_bytes,
                            hashset,
                        )
                        .await
                        {
                            Ok(verified) => verified,
                            Err(error) => {
                                tracing::warn!("[ed2k] Not sharing {}: {error}", path.display());
                                return Ok(path);
                            }
                        };
                        if !begin_ed2k_seeding(
                            &tasks,
                            &active,
                            &options,
                            &events,
                            &gid,
                            worker_epoch,
                            &path,
                        )
                        .await
                        {
                            return Ok(path);
                        }
                        tasks.signal_slot_freed();
                        counters.speed.store(0, Ordering::Relaxed);
                        seed_ed2k(Ok(verified), &share, &link, &path, &c.cancel_token).await
                    }
                    .await
                }
                Err(e) => Err(e),
            };
            let ok = result.is_ok();

            finish_task(
                &tasks,
                &active,
                &events,
                &gid,
                worker_epoch,
                "ed2k",
                &counters,
                result,
                |task| {
                    if ok && task.seeder && task.status == TaskStatus::Active {
                        task.status = TaskStatus::Complete;
                        clear_seeding(task);
                    }
                },
                |task, _| task.total_length,
                |_, e| classify_error(e, "ed2k"),
            )
            .await;
        });
    }

    fn kad_initial_task_status(&self) -> KadLookupStatus {
        let runtime = self.kad_runtime.read().clone();
        match &runtime {
            KadRuntime::Running(_) => KadLookupStatus::default(),
            KadRuntime::Disabled { .. } => KadLookupStatus {
                state: KadState::Disabled,
                ..KadLookupStatus::default()
            },
            KadRuntime::Failed { error, .. } => KadLookupStatus {
                state: KadState::Error,
                error: Some(error.clone()),
                ..KadLookupStatus::default()
            },
        }
    }
}

#[cfg(test)]
mod tests;
