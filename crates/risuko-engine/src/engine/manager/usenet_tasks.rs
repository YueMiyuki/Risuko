use super::*;

fn finish_usenet_success(task: &mut DownloadTask, warning: Option<&'static str>) {
    task.usenet_repair_failure = None;
    task.usenet_warning = warning.map(str::to_string);
}

pub(super) fn complete_usenet_task(
    task: &mut DownloadTask,
    path: &Path,
    warning: Option<&'static str>,
    output_paths: &HashMap<usize, PathBuf>,
) -> u64 {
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
                Some(DownloadFile {
                    index: (index + 1).to_string(),
                    path: path.to_string_lossy().to_string(),
                    length: file
                        .segments
                        .iter()
                        .map(|segment| segment.bytes)
                        .sum::<u64>()
                        .to_string(),
                    completed_length: file
                        .segments
                        .iter()
                        .map(|segment| segment.bytes)
                        .sum::<u64>()
                        .to_string(),
                    selected: "true".to_string(),
                    uris: Vec::new(),
                })
            })
            .collect();
    }
    task.drop_usenet_articles();
    if task.files.is_empty() {
        path.metadata().map(|metadata| metadata.len()).unwrap_or(0)
    } else {
        task.files
            .iter()
            .filter_map(|file| file.completed_length.parse::<u64>().ok())
            .sum()
    }
}

fn finish_usenet_failure(
    task: &mut DownloadTask,
    error: &str,
    repair_failure: Option<UsenetRepairFailure>,
) -> crate::engine::error_code::ErrorCode {
    task.usenet_stage = Some("error".to_string());
    task.usenet_repair_failure = repair_failure;
    task.usenet_warning = None;
    classify_error(error, "usenet")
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
            let number = (index + 1).to_string();
            if let Some(file) = task.files.iter_mut().find(|file| file.index == number) {
                file.path = path.to_string_lossy().into_owned();
                file.completed_length = if is_finished {
                    file.length.clone()
                } else {
                    "0".to_string()
                };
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

impl TaskManager {
    pub(super) fn spawn_usenet_download(
        &self,
        task: &DownloadTask,
        merged_options: Map<String, Value>,
    ) {
        let gid = task.gid.clone();
        let task_snapshot = DownloadTask {
            gid: task.gid.clone(),
            dir: task.dir.clone(),
            usenet: task.usenet.clone(),
            ..Default::default()
        };
        let tasks = self.tasks.clone();
        let active = self.active_downloads.clone();
        let events = self.events.clone();
        let connection_capacity = self.usenet_connection_capacity.clone();
        let throttle = risuko_bt::limiter::Throttle::new(
            self.global_speed_limiter.clone(),
            self.task_download_limiter(
                &gid,
                super::torrent::task_limit(&merged_options, "max-download-limit"),
            ),
        );
        let output_paths = Arc::new(risuko_util::sync::Mutex::new(
            HashMap::<usize, PathBuf>::new(),
        ));
        let output_paths_for_worker = output_paths.clone();
        let usenet_warning = Arc::new(risuko_util::sync::Mutex::new(None::<&'static str>));
        let usenet_warning_for_worker = usenet_warning.clone();
        let counters = Counters::new(task.total_length, 0);
        let (worker_epoch, starting) =
            self.publish_starting_worker(&gid, counters.cancel_token.clone());
        tokio::spawn(async move {
            register_active_download(
                &active,
                &starting,
                gid.clone(),
                counters.to_active_plain(worker_epoch),
            )
            .await;
            if finish_if_startup_aborted(
                &tasks,
                &active,
                &events,
                &gid,
                worker_epoch,
                "usenet",
                &counters,
            )
            .await
            {
                return;
            }
            let received = Arc::new(AtomicU64::new(0));
            let speed_task = http::spawn_speed_tracker(
                received.clone(),
                counters.speed.clone(),
                counters.cancel_token.clone(),
            );
            let (event_tx, mut event_rx) = tokio::sync::mpsc::unbounded_channel();
            let event_writer = tokio::spawn({
                let tasks = tasks.clone();
                let gid = gid.clone();
                async move {
                    while let Some(event) = event_rx.recv().await {
                        let mut tasks = tasks.write().await;
                        if let Some(task) = tasks.iter_mut().find(|task| task.gid == gid) {
                            apply_usenet_event(task, event);
                        }
                    }
                }
            });
            let result =
                crate::engine::usenet_worker::run_usenet_download_with_resolver_and_capacity(
                    &task_snapshot,
                    &merged_options,
                    counters.completed.clone(),
                    counters.total.clone(),
                    received,
                    counters.cancel_token.clone(),
                    crate::engine::usenet_credential_resolver().await,
                    connection_capacity,
                    throttle,
                    Some(event_tx),
                )
                .await;
            let _ = event_writer.await;
            speed_task.abort();
            counters.speed.store(0, Ordering::Relaxed);
            let repair_failure = result
                .as_ref()
                .err()
                .and_then(|error| error.repair_failure().cloned());
            let result = result
                .map(|output| {
                    *output_paths_for_worker.lock() = output.outputs.into_iter().collect();
                    *usenet_warning_for_worker.lock() = output.warning;
                    output.path
                })
                .map_err(|error| error.to_string());
            finish_task(
                &tasks,
                &active,
                &events,
                &gid,
                worker_epoch,
                "usenet",
                &counters,
                result,
                |_| {},
                |task, path| {
                    let warning = *usenet_warning.lock();
                    let output_paths = output_paths.lock().clone();
                    complete_usenet_task(task, path, warning, &output_paths)
                },
                |task, error| finish_usenet_failure(task, error, repair_failure),
            )
            .await;
        });
    }
}

#[cfg(test)]
mod tests;
