use super::*;
use futures_util::future::BoxFuture;

fn finish_usenet_success(task: &mut DownloadTask, warning: Option<&'static str>) {
    task.usenet_repair_failure = None;
    task.usenet_warning = warning.map(str::to_string);
}

pub(super) fn complete_usenet_task(
    task: &mut DownloadTask,
    warning: Option<&'static str>,
    output_paths: &HashMap<usize, PathBuf>,
) {
    finish_usenet_success(task, warning);
    if let Some(metadata) = task.usenet.as_ref() {
        task.usenet_stage = Some("complete".to_string());
        task.files = metadata
            .files
            .iter()
            .enumerate()
            .filter_map(|(index, file)| {
                let path = output_paths.get(&index).cloned()?;
                if !path.exists() {
                    return None;
                }
                let length = file.segments.iter().map(|segment| segment.bytes).sum();
                Some(DownloadFile {
                    index: index + 1,
                    path: path.to_string_lossy().to_string(),
                    length,
                    completed_length: length,
                    selected: true,
                    uris: Vec::new(),
                })
            })
            .collect();
    }
    task.drop_usenet_articles();
}

fn apply_usenet_event(task: &mut DownloadTask, event: UsenetEvent) {
    match event {
        UsenetEvent::Stage(stage) => {
            if task.status == TaskStatus::Active
                && should_update_usenet_stage(task.usenet_stage.as_deref(), stage)
            {
                task.usenet_stage = Some(stage.to_string());
            }
        }
        UsenetEvent::Output {
            index,
            path,
            is_finished,
        } => {
            if let Some(file) = task.files.iter_mut().find(|file| file.index == index + 1) {
                file.path = path.to_string_lossy().into_owned();
                file.completed_length = if is_finished { file.length } else { 0 };
            }
        }
    }
}

fn usenet_stage_rank(stage: &str) -> u8 {
    match stage {
        "connecting" => 0,
        "fetching" => 1,
        "assembling" => 2,
        "repairing" | "verifying" => 3,
        "complete" => 4,
        "error" => 5,
        unknown => {
            tracing::warn!(stage = unknown, "unrecognised Usenet progress stage");
            0
        }
    }
}

fn should_update_usenet_stage(current: Option<&str>, next: &str) -> bool {
    current
        .map(|current| usenet_stage_rank(next) >= usenet_stage_rank(current))
        .unwrap_or(true)
}

#[derive(Default)]
struct UsenetResult {
    outputs: HashMap<usize, PathBuf>,
    warning: Option<&'static str>,
    repair_failure: Option<UsenetRepairFailure>,
}

pub(super) struct UsenetRunner {
    data: Option<UsenetTaskData>,
    tasks: Arc<RevLock>,
    capacity: Arc<ProviderConnectionCapacityRegistry>,
    result: risuko_util::sync::Mutex<UsenetResult>,
}

impl UsenetRunner {
    pub(super) fn new(
        task: &DownloadTask,
        tasks: Arc<RevLock>,
        capacity: Arc<ProviderConnectionCapacityRegistry>,
    ) -> Self {
        Self {
            data: task.usenet.clone(),
            tasks,
            capacity,
            result: risuko_util::sync::Mutex::default(),
        }
    }

    async fn write_events(
        &self,
        gid: &str,
        mut events: tokio::sync::mpsc::UnboundedReceiver<UsenetEvent>,
    ) {
        while let Some(event) = events.recv().await {
            let mut tasks = self.tasks.write().await;
            if let Some(task) = tasks.iter_mut().find(|task| task.gid == gid) {
                apply_usenet_event(task, event);
            }
        }
    }
}

impl Runner for UsenetRunner {
    fn label(&self) -> &'static str {
        "usenet"
    }

    fn run(self: Arc<Self>, job: Job) -> BoxFuture<'static, Ended> {
        Box::pin(async move {
            let data = self
                .data
                .as_ref()
                .ok_or("Usenet task has no manifest metadata")?;
            let received = Arc::new(AtomicU64::new(0));
            let speed = http::spawn_speed_tracker(
                received.clone(),
                job.progress.speed.clone(),
                job.cancel.clone(),
            );
            let (events, incoming) = tokio::sync::mpsc::unbounded_channel();
            let download = crate::engine::usenet_worker::run_usenet_download(
                &job,
                data,
                received,
                crate::engine::usenet_credential_resolver().await,
                self.capacity.clone(),
                Some(events),
            );
            let (ended, ()) = tokio::join!(download, self.write_events(&job.gid, incoming));
            speed.abort();
            job.progress.speed.store(0, Ordering::Relaxed);
            let mut result = self.result.lock();
            match ended {
                Ok(output) => {
                    result.outputs = output.outputs.into_iter().collect();
                    result.warning = output.warning;
                    Ok(output.path)
                }
                Err(error) => {
                    result.repair_failure = error.repair_failure().cloned();
                    Err(error.to_string().into())
                }
            }
        })
    }

    fn show(&self, job: &Job, task: &mut DownloadTask) {
        show_numbers(&job.progress, task);
    }

    fn complete(&self, task: &mut DownloadTask, _path: &Path) {
        let result = self.result.lock();
        complete_usenet_task(task, result.warning, &result.outputs);
    }

    fn fail(&self, task: &mut DownloadTask, _code: ErrorCode) {
        task.usenet_stage = Some("error".to_string());
        task.usenet_repair_failure = self.result.lock().repair_failure.take();
        task.usenet_warning = None;
    }
}

#[cfg(test)]
mod tests;
