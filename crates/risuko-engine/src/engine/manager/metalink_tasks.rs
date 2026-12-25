use super::*;

type MetalinkFileResult = (
    usize,
    String,
    Result<std::path::PathBuf, String>,
    &'static str,
);

fn metalink_mirror_label(uris: &[String]) -> &'static str {
    if file_transfer_mirror(uris).is_some() {
        "ftp"
    } else {
        "http"
    }
}

#[derive(Clone)]
pub(super) struct MetalinkWorkerFile {
    index: usize,
    pub(super) counters: Counters,
    adopted: Arc<risuko_util::sync::Mutex<Option<String>>>,
    finished: Arc<OnceLock<PathBuf>>,
}

impl MetalinkWorkerFile {
    fn new(index: usize, counters: Counters) -> Self {
        Self {
            index,
            counters,
            adopted: Arc::default(),
            finished: Arc::default(),
        }
    }

    pub(super) fn write_progress(&self, files: &mut [DownloadFile]) {
        let Some(file) = files.get_mut(self.index) else {
            return;
        };
        let total = self.counters.total.load(Ordering::Relaxed);
        let completed = self.counters.completed.load(Ordering::Relaxed);
        if let Some(path) = self.finished.get() {
            file.path = path.to_string_lossy().into_owned();
            if let Some(length) = [total, completed].into_iter().find(|&bytes| bytes > 0) {
                file.length = length.to_string();
            }
            file.completed_length = file.length.clone();
            return;
        }
        if let Some(name) = self.adopted.lock().as_ref() {
            let path = Path::new(&file.path).with_file_name(name);
            file.path = path.to_string_lossy().into_owned();
        }
        if total > 0 {
            file.length = total.to_string();
        }
        // With all its bytes it would count as finished, but it may still fail its checksum or its rename
        let last = file.length.parse::<u64>().unwrap_or(0).checked_sub(1);
        file.completed_length = completed.min(last.unwrap_or(completed)).to_string();
    }
}

fn metalink_all_selected_done(task: &DownloadTask, results: &[MetalinkFileResult]) -> bool {
    let finished: HashSet<usize> = results
        .iter()
        .filter(|(_, _, r, _)| r.is_ok())
        .map(|(idx, _, _, _)| *idx)
        .collect();
    let mut selected = task
        .files
        .iter()
        .enumerate()
        .filter(|(_, f)| f.selected != "false");
    let mut any = false;
    let all = selected.all(|(i, f)| {
        any = true;
        finished.contains(&i) || f.has_all_bytes()
    });
    any && all
}

async fn metalink_finish(
    tasks: &Arc<RevLock>,
    active: &Arc<RwLock<HashMap<String, ActiveDownload>>>,
    events: &EventBroadcaster,
    gid: &str,
    worker_epoch: u64,
    files: &[MetalinkWorkerFile],
    results: Vec<MetalinkFileResult>,
) {
    // snapshot before taking tasks.write to keep the active -> tasks lock order
    let is_current = active.read().await.get(gid).map(|ad| ad.epoch) == Some(worker_epoch);
    let mut ended = false;
    let mut tasks_guard = tasks.write().await;
    if let Some(task) = tasks_guard
        .iter_mut()
        .find(|t| t.gid == gid)
        .filter(|_| is_current)
    {
        for file in files {
            file.write_progress(&mut task.files);
        }
        metalink_rollup_totals(task);

        if task.status == TaskStatus::Removed {
            let any_error = results.iter().any(|(_, _, r, _)| r.is_err());
            if !any_error && metalink_all_selected_done(task, &results) {
                task.completed_before_remove = true;
            }
        } else if task.status == TaskStatus::Active {
            let failures: Vec<(&str, &String, &'static str)> = results
                .iter()
                .filter_map(|(_, name, r, label)| match r {
                    Err(e) if !e.contains("cancelled") => Some((name.as_str(), e, *label)),
                    _ => None,
                })
                .collect();
            task.download_speed = 0;
            let all_done = metalink_all_selected_done(task, &results);
            ended = all_done || !failures.is_empty();
            if failures.is_empty() && all_done {
                task.status = TaskStatus::Complete;
                events.send(EngineEvent::DownloadComplete {
                    gid: gid.to_string(),
                    seeded: false,
                });
            } else if failures.is_empty() {
                task.status = TaskStatus::Paused;
            } else {
                let names: Vec<&str> = failures.iter().map(|(n, _, _)| *n).collect();
                let first_err = failures[0].1.clone();
                let first_label = failures[0].2;
                task.status = TaskStatus::Paused;
                task.error_code = Some(classify_error(&first_err, first_label).to_string());
                task.error_message = Some(format!(
                    "{} file(s) failed: {} — {}",
                    failures.len(),
                    names.join(", "),
                    first_err
                ));
                events.send(EngineEvent::DownloadError {
                    gid: gid.to_string(),
                });
            }
        }
    }
    drop(tasks_guard);

    let mut active_guard = active.write().await;
    if active_guard.get(gid).map(|ad| ad.epoch) == Some(worker_epoch) {
        active_guard.remove(gid);
    }
    drop(active_guard);
    if ended {
        tasks.signal_slot_freed();
    }
}

fn safe_metalink_subdir(base_dir: &Path, file_path: &Path) -> Option<PathBuf> {
    let parent = file_path.parent()?;
    let rel = parent.strip_prefix(base_dir).ok()?;
    if rel.as_os_str().is_empty() {
        return Some(base_dir.to_path_buf());
    }
    let mut cur = base_dir.to_path_buf();
    for comp in rel.components() {
        match comp {
            std::path::Component::Normal(part) => {
                cur.push(part);
                if let Ok(meta) = std::fs::symlink_metadata(&cur) {
                    if meta.file_type().is_symlink() {
                        return None;
                    }
                }
            }
            std::path::Component::CurDir => {}
            _ => return None,
        }
    }
    let _ = std::fs::create_dir_all(&cur);
    Some(cur)
}

fn metalink_file_concurrency(options: &Map<String, Value>) -> usize {
    options
        .get("max-concurrent-downloads")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
        })
        .unwrap_or(5)
        .clamp(1, 64) as usize
}

pub(super) fn metalink_rollup_totals(task: &mut DownloadTask) {
    let mut total = 0u64;
    let mut completed = 0u64;
    for f in task.files.iter() {
        if f.selected == "false" {
            continue;
        }
        total += f.length.parse::<u64>().unwrap_or(0);
        completed += f.completed_length.parse::<u64>().unwrap_or(0);
    }
    task.total_length = total;
    task.completed_length = completed;
}

fn metalink_checksums(options: &Map<String, Value>) -> Vec<String> {
    options
        .get("metalink-checksums")
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .map(|v| v.as_str().unwrap_or("").to_string())
                .collect()
        })
        .unwrap_or_default()
}

impl TaskManager {
    pub(super) fn spawn_metalink_download(
        &self,
        task: &DownloadTask,
        merged_options: Map<String, Value>,
    ) {
        let gid = task.gid.clone();
        let dir = task.dir.clone();
        let events = self.events.clone();
        let tasks = self.tasks.clone();
        let active = self.active_downloads.clone();
        let global_limiter = self.global_speed_limiter.clone();

        let split: u32 = merged_options
            .get("split")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse().ok()))
            })
            .unwrap_or(1)
            .max(1) as u32;
        let per_task_limit = merged_options
            .get("max-download-limit")
            .map(parse_speed_limit)
            .unwrap_or(0);
        let task_speed_limiter = self.task_download_limiter(&gid, per_task_limit);

        let file_concurrency = metalink_file_concurrency(&merged_options);
        let checksums = metalink_checksums(&task.options);
        let parent = CancellationToken::new();

        struct Spec {
            dir: String,
            out: String,
            uris: Vec<String>,
            checksum: Option<String>,
            file: MetalinkWorkerFile,
            chunk: Vec<Arc<AtomicU64>>,
        }
        let mut specs: Vec<Spec> = Vec::new();
        let base_dir_path = Path::new(&dir);
        for (i, f) in task.files.iter().enumerate() {
            if f.selected == "false" || f.has_all_bytes() {
                continue;
            }
            let len: u64 = f.length.parse().unwrap_or(0);
            let done: u64 = f.completed_length.parse().unwrap_or(0);
            let file_uris: Vec<String> = f.uris.iter().map(|u| u.uri.clone()).collect();
            let fpath = Path::new(&f.path);
            let out = fpath
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default();
            let spec_dir = safe_metalink_subdir(base_dir_path, fpath)
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_else(|| dir.clone());
            let mut counters = Counters::resuming(len, done, split);
            counters.cancel_token = parent.child_token();
            let chunk: Vec<Arc<AtomicU64>> =
                (0..split).map(|_| Arc::new(AtomicU64::new(0))).collect();
            specs.push(Spec {
                dir: spec_dir,
                uris: file_uris,
                out,
                checksum: checksums.get(i).filter(|cs| !cs.is_empty()).cloned(),
                file: MetalinkWorkerFile::new(i, counters),
                chunk,
            });
        }
        let files: Vec<MetalinkWorkerFile> = specs.iter().map(|spec| spec.file.clone()).collect();

        let merged_options = Arc::new(merged_options);
        let cookie_store = self.cookie_store.clone();
        let http_clients = self.http_clients.clone();
        let agg = Counters::new(0, 0);
        let (worker_epoch, starting) = self.publish_starting_worker(&gid, parent.clone());
        tokio::spawn(async move {
            let mut ad = agg.to_active_plain(worker_epoch);
            ad.cancel_token = parent.clone();
            ad.metalink_files = files.clone();
            register_active_download(&active, &starting, gid.clone(), ad).await;

            if worker_startup_aborted(&tasks, &gid, &parent).await {
                metalink_finish(
                    &tasks,
                    &active,
                    &events,
                    &gid,
                    worker_epoch,
                    &files,
                    Vec::new(),
                )
                .await;
                return;
            }

            let futs = specs.into_iter().map(|spec| {
                let gl = global_limiter.clone();
                let tl = task_speed_limiter.clone();
                let base_options = merged_options.clone();
                let cookie_store = cookie_store.clone();
                let http_clients = http_clients.clone();
                async move {
                    let mut options = (*base_options).clone();
                    Self::apply_stored_cookies_from(&cookie_store, &spec.uris, &mut options);
                    options.insert("out".to_string(), Value::String(spec.out.clone()));
                    if let Some(cs) = spec.checksum {
                        options.insert("checksum".to_string(), Value::String(cs));
                    }
                    let MetalinkWorkerFile {
                        index,
                        counters: c,
                        adopted,
                        finished,
                    } = spec.file;
                    let label = metalink_mirror_label(&spec.uris);
                    let r = match file_transfer_mirror(&spec.uris) {
                        Some(uri) => {
                            crate::engine::ftp::run_ftp_download(
                                uri,
                                &spec.dir,
                                &spec.out,
                                &options,
                                c.total,
                                c.completed,
                                c.speed,
                                c.connections,
                                c.cancel_token,
                                gl,
                                tl,
                                adopted,
                            )
                            .await
                        }
                        None => {
                            http::run_http_download_tracked(
                                &spec.uris,
                                &spec.dir,
                                &spec.out,
                                &options,
                                c.total,
                                c.completed,
                                c.speed,
                                c.connections,
                                c.cancel_token,
                                gl,
                                tl,
                                spec.chunk,
                                adopted,
                                &http::MirrorTracker::default(),
                                &http_clients,
                            )
                            .await
                        }
                    };
                    if let Ok(path) = &r {
                        let _ = finished.set(path.clone());
                    }
                    (index, spec.out, r, label)
                }
            });
            use futures_util::StreamExt;
            let results: Vec<_> = futures_util::stream::iter(futs)
                .buffer_unordered(file_concurrency)
                .collect()
                .await;

            metalink_finish(
                &tasks,
                &active,
                &events,
                &gid,
                worker_epoch,
                &files,
                results,
            )
            .await;
        });
    }
}

#[cfg(test)]
mod tests;
