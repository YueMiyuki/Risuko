use super::*;
use futures_util::future::BoxFuture;
use futures_util::StreamExt as _;

struct FileFailure {
    name: String,
    label: &'static str,
    error: String,
}

struct MetalinkFile {
    index: usize,
    job: Job,
    chunks: Vec<Arc<AtomicU64>>,
    saved: OnceLock<PathBuf>,
}

impl MetalinkFile {
    async fn download(&self, clients: &http::ClientCache) -> Option<FileFailure> {
        let is_file_transfer = file_transfer_mirror(&self.job.uris).is_some();
        let ended = if is_file_transfer {
            crate::engine::ftp::run_ftp_download(&self.job).await
        } else {
            let mirrors = http::MirrorTracker::default();
            http::run_http_download(&self.job, &self.chunks, &mirrors, clients).await
        };
        match ended {
            Ok(path) => {
                let _ = self.saved.set(path);
                None
            }
            Err(error) => Some(FileFailure {
                name: self.job.out.clone(),
                label: if is_file_transfer { "ftp" } else { "http" },
                error,
            }),
        }
    }

    fn show(&self, files: &mut [DownloadFile]) {
        let Some(file) = files.get_mut(self.index) else {
            return;
        };
        let total = self.job.progress.total.load(Ordering::Relaxed);
        let completed = self.job.progress.completed.load(Ordering::Relaxed);
        if let Some(path) = self.saved.get() {
            file.path = path.to_string_lossy().into_owned();
            if let Some(length) = [total, completed].into_iter().find(|&bytes| bytes > 0) {
                file.length = length;
            }
            file.completed_length = file.length;
            return;
        }
        if let Some(name) = self.job.taken_name.lock().as_ref() {
            let path = Path::new(&file.path).with_file_name(name);
            file.path = path.to_string_lossy().into_owned();
        }
        if total > 0 {
            file.length = total;
        }
        // With all its bytes it would count as finished, but it may still fail its checksum or its rename
        let last = file.length.checked_sub(1);
        file.completed_length = completed.min(last.unwrap_or(completed));
    }
}

pub(super) struct MetalinkRunner {
    files: Vec<MetalinkFile>,
    clients: Arc<http::ClientCache>,
}

impl MetalinkRunner {
    pub(super) fn new(
        task: &DownloadTask,
        job: &Job,
        clients: Arc<http::ClientCache>,
        cookies: &CookieStore,
    ) -> Self {
        let checksums = metalink_checksums(&task.options);
        let wanted = task.files.iter().enumerate();
        let files = wanted
            .filter(|(_, file)| file.selected && !file.has_all_bytes())
            .map(|(index, file)| {
                let checksum = checksums.get(index).filter(|sum| !sum.is_empty());
                let job = job_for_file(job, file, checksum, cookies);
                MetalinkFile {
                    index,
                    chunks: chunk_counters(&job.options),
                    job,
                    saved: OnceLock::new(),
                }
            })
            .collect();
        Self { files, clients }
    }

    fn has_every_selected_file(&self, task: &DownloadTask) -> bool {
        let is_saved = |index| {
            let mut files = self.files.iter();
            files.any(|file| file.index == index && file.saved.get().is_some())
        };
        let mut selected = task.files.iter().enumerate();
        let mut has_any = false;
        let has_all = selected
            .by_ref()
            .filter(|(_, file)| file.selected)
            .all(|(index, file)| {
                has_any = true;
                is_saved(index) || file.has_all_bytes()
            });
        has_any && has_all
    }
}

impl Runner for MetalinkRunner {
    fn label(&self) -> &'static str {
        "metalink"
    }

    fn run(self: Arc<Self>, job: Job) -> BoxFuture<'static, Ended> {
        Box::pin(async move {
            let files = self.files.iter();
            let downloads: Vec<_> = files.map(|file| file.download(&self.clients)).collect();
            let ended: Vec<Option<FileFailure>> = futures_util::stream::iter(downloads)
                .buffer_unordered(metalink_file_concurrency(job.options()))
                .collect()
                .await;
            let mut failures: Vec<FileFailure> = ended.into_iter().flatten().collect();
            if failures.is_empty() {
                return Ok(PathBuf::from(&job.dir));
            }
            failures.retain(|failure| !failure.error.contains("cancelled"));
            let Some(first) = failures.first() else {
                return Err("cancelled".into());
            };
            let names: Vec<&str> = failures.iter().map(|f| f.name.as_str()).collect();
            Err(Failure {
                message: format!(
                    "{} file(s) failed: {} — {}",
                    failures.len(),
                    names.join(", "),
                    first.error
                ),
                // The names in the message may hold any word the classes look for
                code: Some(classify_error(&first.error, first.label)),
            })
        })
    }

    fn show(&self, _job: &Job, task: &mut DownloadTask) {
        task.download_speed = 0;
        task.connections = 0;
        for file in &self.files {
            file.show(&mut task.files);
            task.download_speed += file.job.progress.speed.load(Ordering::Relaxed);
            task.connections += file.job.progress.connections.load(Ordering::Relaxed);
        }
        metalink_rollup_totals(task);
    }

    fn complete(&self, task: &mut DownloadTask, _path: &Path) {
        // Another file may have been selected in the meantime
        if task.status == TaskStatus::Complete && !self.has_every_selected_file(task) {
            task.status = TaskStatus::Paused;
        }
    }

    fn fail(&self, task: &mut DownloadTask, _code: ErrorCode) {
        task.status = TaskStatus::Paused;
    }
}

fn job_for_file(
    task_job: &Job,
    file: &DownloadFile,
    checksum: Option<&String>,
    cookies: &CookieStore,
) -> Job {
    let uris: Vec<String> = file.uris.iter().map(|uri| uri.uri.clone()).collect();
    let path = Path::new(&file.path);
    let out = path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let dir = safe_metalink_subdir(Path::new(&task_job.dir), path)
        .map(|dir| dir.to_string_lossy().into_owned())
        .unwrap_or_else(|| task_job.dir.clone());
    let mut options = task_job.options().clone();
    apply_stored_cookies(cookies, &uris, &mut options);
    options.insert("out".to_string(), out.clone().into());
    if let Some(checksum) = checksum {
        options.insert("checksum".to_string(), checksum.clone().into());
    }
    Job {
        gid: task_job.gid.clone(),
        out,
        progress: Progress::resuming(file.length, file.completed_length),
        cancel: task_job.cancel.child_token(),
        throttle: task_job.throttle.clone(),
        ..Job::new(uris, &dir, options)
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
        if f.selected {
            total += f.length;
            completed += f.completed_length;
        }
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

#[cfg(test)]
mod tests;
