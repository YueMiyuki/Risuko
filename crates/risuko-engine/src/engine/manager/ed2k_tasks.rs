use super::*;
use crate::engine::ed2k::partial::{final_path, reserve, PathClaim};
use crate::engine::ed2k::types::Ed2kFileLink;
use futures_util::future::BoxFuture;

pub(super) fn ed2k_file_name<'a>(out: &'a str, link: &'a Ed2kFileLink) -> &'a str {
    if out.is_empty() {
        &link.file_name
    } else {
        out
    }
}

pub(super) fn ed2k_target(task: &DownloadTask) -> Option<(PathBuf, Ed2kFileLink)> {
    let link = crate::engine::ed2k::parse_ed2k_link(task.uris.first()?).ok()?;
    let path = final_path(&task.dir, ed2k_file_name(&task.out, &link));
    Some((path, link))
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
    link: &Ed2kFileLink,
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
    link: &Ed2kFileLink,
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
    link: &Ed2kFileLink,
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

pub(super) struct Ed2kRunner {
    is_shared_again: bool,
    tasks: Arc<RevLock>,
    events: EventBroadcaster,
    options: Arc<RwLock<EngineOptions>>,
    kad: Option<Arc<KadService>>,
    kad_udp_port: Option<u16>,
    kad_status: Arc<risuko_util::sync::Mutex<Option<KadLookupStatus>>>,
    uploads: UploadRuntime,
    share: ShareContext,
    config_dir: PathBuf,
}

impl Ed2kRunner {
    async fn share_again(&self, job: &Job, link: &Ed2kFileLink) -> Result<PathBuf, String> {
        let path = final_path(&job.dir, ed2k_file_name(&job.out, link));
        match &self.uploads {
            UploadRuntime::Disabled => return Ok(path),
            UploadRuntime::Failed(reason) => {
                return Err(format!("eD2K sharing is unavailable: {reason}"))
            }
            UploadRuntime::Running(_) => {}
        }
        let _claim = PathClaim::acquire_async(path.clone()).await?;
        let verified = verify_complete_file(
            self.config_dir.clone(),
            path.clone(),
            link.file_hash_bytes,
            link.file_size,
            job.cancel.clone(),
        )
        .await;
        match verified {
            Ok(verified) => self.seed(verified, link, &path, &job.cancel).await,
            Err(error) if job.cancel.is_cancelled() => Err(error),
            Err(error) => Ok(self.not_shared(path, &error)),
        }
    }

    async fn download(&self, job: &Job, link: &Ed2kFileLink) -> Result<PathBuf, String> {
        let options = &job.options;
        let auto_rename = options.get_bool("auto-file-renaming").unwrap_or(true);
        let target = {
            let (dir, link) = (job.dir.clone(), link.clone());
            let name = ed2k_file_name(&job.out, &link).to_string();
            tokio::task::spawn_blocking(move || reserve(&dir, &name, &link, auto_rename))
                .await
                .map_err(|e| format!("Reserve task failed: {e}"))??
        };
        self.record_target(&job.gid, target.path()).await;
        let is_sharing = self.uploads.uploader().is_some();
        let progress = job.progress.clone();
        let done = crate::engine::ed2k::run_ed2k_download_with_proxy(
            link,
            target,
            auto_rename,
            options.ed2k_servers(),
            options.ed2k_port(),
            self.kad_udp_port,
            self.kad.clone(),
            self.kad_status.clone(),
            progress.total,
            progress.completed,
            progress.speed,
            progress.connections,
            job.cancel.clone(),
            options.p2p_proxy_connector()?,
            job.throttle.clone(),
            is_sharing.then(|| self.share.clone()),
        )
        .await?;
        self.record_target(&job.gid, &done.path).await;
        let path = done.path;
        if !is_sharing {
            return Ok(path);
        }
        let remembered = remember_complete_file(
            self.config_dir.clone(),
            path.clone(),
            link.file_hash_bytes,
            done.hashset,
        )
        .await;
        let verified = match remembered {
            Ok(verified) => verified,
            Err(error) => return Ok(self.not_shared(path, &error)),
        };
        if !self.begin_seeding(job, &path).await {
            return Ok(path);
        }
        self.tasks.signal_slot_freed();
        job.progress.speed.store(0, Ordering::Relaxed);
        self.seed(verified, link, &path, &job.cancel).await
    }

    async fn record_target(&self, gid: &str, path: &Path) {
        let Some(name) = path.file_name().map(|n| n.to_string_lossy().into_owned()) else {
            return;
        };
        let mut tasks = self.tasks.write().await;
        if let Some(task) = tasks.iter_mut().find(|t| t.gid == gid && t.out != name) {
            task.out = name;
            refresh_persisted_file_paths(task);
        }
    }

    fn not_shared(&self, path: PathBuf, error: &str) -> PathBuf {
        tracing::warn!("[ed2k] Not sharing {}: {error}", path.display());
        path
    }

    async fn begin_seeding(&self, job: &Job, path: &Path) -> bool {
        let goal = self.options.read().await.seed_goal();
        let mut tasks = self.tasks.write().await;
        let is_running = |task: &&mut DownloadTask| {
            task.gid == job.gid && task.status == TaskStatus::Active && !job.cancel.is_cancelled()
        };
        let Some(task) = tasks.iter_mut().find(is_running) else {
            return false;
        };
        task.upload_length = self.share.stats.uploaded();
        if !should_seed(task, goal) {
            return false;
        }
        start_seeding(task);
        task.completed_length = task.total_length;
        task.files = single_file(task, path);
        tracing::info!(
            "[task:{}] ed2k download complete, sharing {}",
            job.gid,
            path.display()
        );
        self.events.send(EngineEvent::BtDownloadComplete {
            gid: job.gid.clone(),
            seeding: true,
        });
        true
    }

    async fn seed(
        &self,
        verified: VerifiedFile,
        link: &Ed2kFileLink,
        path: &Path,
        cancel: &CancellationToken,
    ) -> Result<PathBuf, String> {
        let file = SharedFile::complete(
            link.file_hash_bytes,
            link.file_name.clone(),
            link.file_size,
            path.to_path_buf(),
            verified.hashset,
        );
        let _handle = self.share.share(file.with_stamp(verified.stamp));
        cancel.cancelled().await;
        Err("cancelled".to_string())
    }
}

impl Runner for Ed2kRunner {
    fn label(&self) -> &'static str {
        "ed2k"
    }

    fn run(self: Arc<Self>, job: Job) -> BoxFuture<'static, Ended> {
        Box::pin(async move {
            let link = crate::engine::ed2k::parse_ed2k_link(job.uri())?;
            Ok(if self.is_shared_again {
                self.share_again(&job, &link).await?
            } else {
                self.download(&job, &link).await?
            })
        })
    }

    fn show(&self, job: &Job, task: &mut DownloadTask) {
        show_numbers(&job.progress, task);
        show_file(job, task);
        task.ed2k_kad = self.kad_status.lock().as_ref().map(ed2k_kad_task_status);
        task.upload_length = self.share.stats.uploaded();
        task.upload_speed = self.share.stats.speed();
        if task.seeder {
            task.connections = self.share.stats.peers();
        }
    }

    fn set_upload_limit(&self, bytes_per_second: u64) {
        self.share.limiter.set_limit(bytes_per_second);
    }
}

impl TaskManager {
    pub(super) fn ed2k_runner(
        &self,
        task: &DownloadTask,
        job: &Job,
        options: &EngineOptions,
    ) -> Ed2kRunner {
        let uploads = self.ed2k_upload.read().clone();
        let kad = self.kad_runtime.read().clone();
        let mut port_mapper = self.ed2k_port_mapper.lock();
        if port_mapper.is_none() {
            *port_mapper = uploads.port_mapper(options, &kad, None);
        }
        let limit = torrent::task_limit(job.options(), "max-upload-limit");
        Ed2kRunner {
            is_shared_again: task.seeder,
            tasks: self.tasks.clone(),
            events: self.events.clone(),
            options: self.options.clone(),
            kad: kad.service(),
            kad_udp_port: kad.udp_port(),
            kad_status: Arc::new(risuko_util::sync::Mutex::new(Some(kad.initial_status()))),
            uploads,
            share: ShareContext {
                registry: self.ed2k_shares.clone(),
                user_hash: self.ed2k_user_hash,
                stats: Arc::new(UploadStats::with_uploaded(task.upload_length)),
                limiter: Arc::new(SpeedLimiter::new(limit)),
            },
            config_dir: self.config_dir.clone(),
        }
    }
}

#[cfg(test)]
mod tests;
