use super::*;
use futures_util::future::BoxFuture;

pub(super) type Ended = Result<PathBuf, Failure>;

pub(super) trait Runner: Send + Sync {
    fn label(&self) -> &'static str;

    fn run(self: Arc<Self>, job: Job) -> BoxFuture<'static, Ended>;

    fn show(&self, job: &Job, task: &mut DownloadTask) {
        show_numbers(&job.progress, task);
        show_file(job, task);
    }

    fn complete(&self, task: &mut DownloadTask, path: &Path) {
        task.files = single_file(task, path);
    }

    fn fail(&self, _task: &mut DownloadTask, _code: ErrorCode) {}

    fn set_upload_limit(&self, _bytes_per_second: u64) {}
}

struct Worker {
    job: Job,
    runner: Arc<dyn Runner>,
    gone: CancellationToken,
}

#[derive(Clone, Default)]
pub(super) struct Workers(Arc<risuko_util::sync::Mutex<HashMap<String, Worker>>>);

impl Workers {
    pub(super) fn add(&self, job: Job, runner: Arc<dyn Runner>) -> Seat {
        let seat = Seat {
            workers: self.clone(),
            gid: job.gid.clone(),
            gone: CancellationToken::new(),
        };
        let worker = Worker {
            job,
            runner,
            gone: seat.gone.clone(),
        };
        self.0.lock().insert(seat.gid.clone(), worker);
        seat
    }

    pub(super) fn gids(&self) -> HashSet<String> {
        self.0.lock().keys().cloned().collect()
    }

    pub(super) fn show(&self, task: &mut DownloadTask) {
        if let Some(worker) = self.0.lock().get(&task.gid) {
            worker.runner.show(&worker.job, task);
        }
    }

    pub(super) fn set_limits(&self, gid: &str, download: u64, upload: u64) {
        if let Some(worker) = self.0.lock().get(gid) {
            worker.job.throttle.task().set_limit(download);
            worker.runner.set_upload_limit(upload);
        }
    }

    pub(super) fn stop(&self, gid: &str) -> Option<Leaving> {
        self.0.lock().get(gid).map(Leaving::of)
    }

    pub(super) fn stop_all(&self) -> Vec<Leaving> {
        self.0.lock().values().map(Leaving::of).collect()
    }
}

pub(super) struct Seat {
    workers: Workers,
    gid: String,
    gone: CancellationToken,
}

impl Drop for Seat {
    fn drop(&mut self) {
        self.workers.0.lock().remove(&self.gid);
        self.gone.cancel();
    }
}

pub(super) struct Leaving(CancellationToken);

impl Leaving {
    fn of(worker: &Worker) -> Self {
        worker.job.cancel.cancel();
        Self(worker.gone.clone())
    }

    pub(super) async fn within(&self, limit: Duration) -> bool {
        tokio::time::timeout(limit, self.0.cancelled())
            .await
            .is_ok()
    }
}

pub(super) async fn all_leave_within(leaving: &[Leaving], limit: Duration) -> bool {
    let everyone = async {
        for one in leaving {
            one.0.cancelled().await;
        }
    };
    tokio::time::timeout(limit, everyone).await.is_ok()
}

pub(super) fn show_numbers(progress: &Progress, task: &mut DownloadTask) {
    task.total_length = progress.total.load(Ordering::Relaxed);
    task.completed_length = progress.completed.load(Ordering::Relaxed);
    task.download_speed = progress.speed.load(Ordering::Relaxed);
    task.connections = progress.connections.load(Ordering::Relaxed);
}

pub(super) fn show_file(job: &Job, task: &mut DownloadTask) {
    let taken = job.taken_name.lock().clone();
    if let Some(name) = taken.filter(|name| !name.is_empty() && *name != task.out) {
        if task.status == TaskStatus::Active {
            if let Some(file) = task.files.first_mut() {
                file.path = format!("{}/{name}", task.dir);
            }
            task.out = name;
        }
    }
    let Some(file) = task.files.first_mut() else {
        return;
    };
    file.length = task.total_length;
    file.completed_length = task.completed_length;
    if file.path.contains("://") {
        let name = if task.out.is_empty() {
            task.uris
                .first()
                .map(|uri| http::infer_filename_from_uri(uri))
                .unwrap_or_default()
        } else {
            strip_part_suffix(&task.out).to_string()
        };
        if !name.is_empty() {
            file.path = format!("{}/{name}", task.dir);
        }
    }
}

pub(super) fn single_file(task: &DownloadTask, path: &Path) -> Vec<DownloadFile> {
    vec![DownloadFile {
        index: 1,
        path: path.to_string_lossy().to_string(),
        length: task.total_length,
        completed_length: task.total_length,
        selected: true,
        uris: task.uris.iter().cloned().map(FileUri::used).collect(),
    }]
}

pub(super) fn complete_under_new_name(task: &mut DownloadTask, path: &Path) {
    if let Some(name) = path.file_name().and_then(|name| name.to_str()) {
        task.out = name.to_string();
    }
    task.files = single_file(task, path);
}

pub(super) async fn finish(
    tasks: &RevLock,
    events: &EventBroadcaster,
    job: &Job,
    runner: &dyn Runner,
    ended: Ended,
) -> bool {
    let (gid, label) = (&job.gid, runner.label());
    let mut tasks = tasks.write().await;
    let Some(task) = tasks.iter_mut().find(|task| task.gid == *gid) else {
        return false;
    };
    runner.show(job, task);
    task.download_speed = 0;
    task.upload_speed = 0;
    match (ended, task.status) {
        (Ok(path), TaskStatus::Removed) => {
            runner.complete(task, &path);
            let saved = task.files.iter().map(|file| file.completed_length).sum();
            task.completed_length = task.completed_length.max(saved);
            task.completed_before_remove = true;
        }
        // It was announced when it began to share
        (Ok(_), TaskStatus::Active) if task.seeder => {
            task.status = TaskStatus::Complete;
            clear_seeding(task);
        }
        (Ok(path), TaskStatus::Active) => complete(task, runner, events, &path),
        // Stopped just as the file got its name, so there is nothing left to do
        (Ok(path), TaskStatus::Paused | TaskStatus::Waiting | TaskStatus::Scheduled)
            if !task.seeder && task.kind != TaskKind::Ed2k =>
        {
            complete(task, runner, events, &path)
        }
        (Err(failure), TaskStatus::Active)
            if job.cancel.is_cancelled() && failure.message.contains("cancelled") =>
        {
            task.status = TaskStatus::Paused;
            events.send(EngineEvent::DownloadPause { gid: gid.clone() });
        }
        (Err(failure), TaskStatus::Active) => {
            tracing::error!("[{label}] Download failed for {gid}: {}", failure.message);
            let code = failure
                .code
                .unwrap_or_else(|| classify_error(&failure.message, label));
            task.status = TaskStatus::Error;
            task.error_code = Some(code.to_string());
            task.error_message = Some(failure.message);
            runner.fail(task, code);
            events.send(EngineEvent::DownloadError { gid: gid.clone() });
        }
        (_, status) => {
            tracing::debug!("[task:{gid}] {label} worker ended after the task became {status:?}");
        }
    }
    pause_seed_clock(task, crate::engine::util::now_ms());
    matches!(task.status, TaskStatus::Complete | TaskStatus::Error)
}

fn complete(task: &mut DownloadTask, runner: &dyn Runner, events: &EventBroadcaster, path: &Path) {
    tracing::info!(
        "[task:{}] {} download complete: {}",
        task.gid,
        runner.label(),
        path.display()
    );
    task.status = TaskStatus::Complete;
    task.start_at = None;
    runner.complete(task, path);
    events.send(EngineEvent::DownloadComplete {
        gid: task.gid.clone(),
        seeded: false,
    });
}

impl TaskManager {
    pub(super) fn start_worker(&self, task: &mut DownloadTask, options: &EngineOptions) -> bool {
        let job = self.job_for(task, options);
        let Some(runner) = self.runner_for(task, &job, options) else {
            return false;
        };
        task.status = TaskStatus::Active;
        self.launch(job, runner);
        self.send_download_start(&task.gid);
        true
    }

    fn job_for(&self, task: &DownloadTask, options: &EngineOptions) -> Job {
        let mut options = options.merge_task_options(&task.options);
        if matches!(task.kind, TaskKind::Http | TaskKind::Media | TaskKind::M3u8) {
            apply_stored_cookies(&self.cookie_store, &task.uris, &mut options);
        }
        // eD2K and Usenet count what they already have again
        let completed = match task.kind {
            TaskKind::Ed2k if task.seeder => task.total_length,
            TaskKind::Ed2k | TaskKind::Usenet => 0,
            _ => task.completed_length,
        };
        let limit = torrent::task_limit(&options, "max-download-limit");
        Job {
            gid: task.gid.clone(),
            out: task.out.clone(),
            progress: Progress::resuming(task.total_length, completed),
            throttle: Throttle::new(
                self.global_speed_limiter.clone(),
                Arc::new(SpeedLimiter::new(limit)),
            ),
            ..Job::new(task.uris.clone(), &task.dir, options)
        }
    }

    fn runner_for(
        &self,
        task: &mut DownloadTask,
        job: &Job,
        options: &EngineOptions,
    ) -> Option<Arc<dyn Runner>> {
        Some(match task.kind {
            TaskKind::Http => Arc::new(HttpRunner::new(
                job,
                self.http_clients.clone(),
                self.cookie_store.clone(),
            )),
            TaskKind::Ftp => Arc::new(FtpRunner),
            TaskKind::Media => Arc::new(MediaRunner::default()),
            TaskKind::M3u8 => Arc::new(HlsRunner),
            TaskKind::Metalink => {
                apply_select_file(&mut task.files, &task.options);
                Arc::new(MetalinkRunner::new(
                    task,
                    job,
                    self.http_clients.clone(),
                    &self.cookie_store,
                ))
            }
            TaskKind::Usenet => {
                task.usenet_stage = Some("connecting".to_string());
                Arc::new(UsenetRunner::new(
                    task,
                    self.tasks.clone(),
                    self.usenet_connection_capacity.clone(),
                ))
            }
            TaskKind::Ed2k => {
                resume_seed_clock(task, crate::engine::util::now_ms());
                Arc::new(self.ed2k_runner(task, job, options))
            }
            TaskKind::Adc | TaskKind::Gnutella | TaskKind::G2 | TaskKind::Slsk => {
                Arc::new(P2pRunner {
                    kind: task.kind,
                    tasks: self.tasks.clone(),
                    slsk: self.slsk.clone(),
                })
            }
            TaskKind::Torrent => return None,
        })
    }

    pub(super) fn launch(&self, mut job: Job, runner: Arc<dyn Runner>) {
        let seat = self.workers.add(job.clone(), runner.clone());
        let (tasks, events) = (self.tasks.clone(), self.events.clone());
        tokio::spawn(async move {
            job.reserved_parts = reserved_part_paths(&tasks, &job.gid, Some(job.uri())).await;
            let ended = if job.cancel.is_cancelled() {
                Err("cancelled".into())
            } else {
                runner.clone().run(job.clone()).await
            };
            let has_ended = finish(&tasks, &events, &job, &*runner, ended).await;
            drop(seat);
            // A task stopped for an edit or a restart wants its slot back
            if has_ended {
                tasks.signal_slot_freed();
            }
        });
    }
}

#[cfg(test)]
mod tests;
