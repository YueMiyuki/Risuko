use crate::engine::http::{sync_directory, PART_SUFFIX};
use crate::engine::util::is_cross_device_error;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex as StdMutex};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{watch, Mutex, RwLock, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::traits::{EventSink, StorageBackend};

use super::ftp::FtpSink;
use super::rules::{select_rule_sink, RuleInput, UploadRule};
use super::s3::S3Sink;
use super::sftp::SftpSink;
use super::sink::{
    validate_remote_relative, BoxedSink, PostUploadAction, SinkConfig, UploadControl, UploadFile,
    UploadProgress, UploadSinkRecord,
};
use super::webdav::WebdavSink;

const UPLOAD_STORE_KEY: &str = "upload-sinks";

const MAX_TERMINAL_JOBS: usize = 200;

const MAX_UPLOAD_ATTEMPTS: u32 = 3;

use crate::engine::util::now_secs;

#[derive(Default, Serialize, Deserialize)]
struct UploadStore {
    #[serde(default)]
    sinks: Vec<UploadSinkRecord>,
    #[serde(default)]
    rules: Vec<UploadRule>,
    #[serde(default)]
    default_sink_id: Option<String>,
    #[serde(default = "default_concurrency")]
    max_concurrency: usize,
    #[serde(default)]
    secret_fallback: HashMap<String, Value>,
}

fn default_concurrency() -> usize {
    2
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum JobStatus {
    Queued,
    Active,
    Complete,
    Failed,
    Cancelled,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct UploadJob {
    pub id: String,
    pub gid: String,
    pub sink_id: String,
    pub local_path: PathBuf,
    pub remote_relative: String,
    pub size: u64,
    pub uploaded: u64,
    pub status: JobStatus,
    pub error: Option<String>,
    pub created_at: u64,
    pub started_at: Option<u64>,
    pub finished_at: Option<u64>,
}

pub struct UploadSinkManager {
    store: Arc<RwLock<UploadStore>>,
    storage: Arc<dyn StorageBackend>,
    event_sink: Arc<dyn EventSink>,
    jobs: Arc<Mutex<HashMap<String, UploadJob>>>,
    active: Arc<Mutex<HashMap<String, watch::Receiver<UploadProgress>>>>,
    cancels: Arc<Mutex<HashMap<String, CancellationToken>>>,
    semaphore: Arc<RwLock<Arc<Semaphore>>>,
    sink_runtimes: StdMutex<HashMap<String, BoxedSink>>,
}

impl UploadSinkManager {
    pub fn new(storage: Arc<dyn StorageBackend>, event_sink: Arc<dyn EventSink>) -> Self {
        Self {
            store: Arc::new(RwLock::new(UploadStore {
                max_concurrency: default_concurrency(),
                ..Default::default()
            })),
            storage,
            event_sink,
            jobs: Arc::new(Mutex::new(HashMap::new())),
            active: Arc::new(Mutex::new(HashMap::new())),
            cancels: Arc::new(Mutex::new(HashMap::new())),
            semaphore: Arc::new(RwLock::new(Arc::new(Semaphore::new(default_concurrency())))),
            sink_runtimes: StdMutex::new(HashMap::new()),
        }
    }

    pub fn load(&self) -> Result<(), String> {
        if let Some(val) = self.storage.load(UPLOAD_STORE_KEY)? {
            if let Some(data_val) = val.get("data").cloned() {
                let data: UploadStore = serde_json::from_value(data_val).map_err(|e| {
                    crate::traits::keep_unreadable_copy(
                        self.storage.as_ref(),
                        UPLOAD_STORE_KEY,
                        &val,
                    );
                    format!("Failed to parse upload sinks: {e}")
                })?;
                let new_concurrency = data.max_concurrency.clamp(1, 16);
                let mut s = self.store.blocking_write();
                *s = data;
                s.max_concurrency = new_concurrency;
                drop(s);
                let mut sem = self.semaphore.blocking_write();
                *sem = Arc::new(Semaphore::new(new_concurrency));
            }
        }
        Ok(())
    }

    pub async fn save(&self) -> Result<(), String> {
        let data = {
            let s = self.store.read().await;
            serde_json::to_value(&*s).map_err(|e| format!("Serialize upload sinks failed: {e}"))?
        };
        let wrapper = serde_json::json!({ "data": data });
        self.storage.save(UPLOAD_STORE_KEY, &wrapper)?;
        Ok(())
    }

    pub async fn get_sink_secret_fallback(&self, id: &str) -> Option<Value> {
        let s = self.store.read().await;
        s.secret_fallback.get(id).cloned()
    }

    pub async fn put_sink_secret_fallback(&self, id: &str, secrets: &Value) -> Result<(), String> {
        let mut s = self.store.write().await;
        s.secret_fallback.insert(id.to_string(), secrets.clone());
        drop(s);
        self.save().await
    }

    pub async fn remove_sink_secret_fallback(&self, id: &str) -> Result<(), String> {
        let mut s = self.store.write().await;
        s.secret_fallback.remove(id);
        drop(s);
        self.save().await
    }

    pub async fn list_sinks(&self) -> Vec<UploadSinkRecord> {
        self.store.read().await.sinks.clone()
    }

    pub async fn list_rules(&self) -> Vec<UploadRule> {
        self.store.read().await.rules.clone()
    }

    pub async fn default_sink_id(&self) -> Option<String> {
        self.store.read().await.default_sink_id.clone()
    }

    pub async fn list_jobs(&self) -> Vec<UploadJob> {
        let mut jobs: Vec<UploadJob> = self.jobs.lock().await.values().cloned().collect();
        let active = self.active.lock().await;
        for job in jobs.iter_mut() {
            if let Some(a) = active.get(&job.id) {
                job.uploaded = a.borrow().uploaded;
            }
        }
        jobs.sort_by_key(|j| std::cmp::Reverse(j.created_at));
        jobs
    }

    pub async fn has_pending_jobs(&self) -> bool {
        self.jobs
            .lock()
            .await
            .values()
            .any(|j| matches!(j.status, JobStatus::Queued | JobStatus::Active))
    }

    pub async fn add_sink(&self, mut record: UploadSinkRecord) -> Result<UploadSinkRecord, String> {
        if record.id.is_empty() {
            record.id = risuko_util::format_uuid_v4(rand::random());
        }
        record.created_at = now_secs();
        let _ = build_sink_runtime(&record.config)?;

        let mut s = self.store.write().await;
        if s.sinks.iter().any(|x| x.id == record.id) {
            return Err(format!("sink id already exists: {}", record.id));
        }
        s.sinks.push(record.clone());
        if s.default_sink_id.is_none() {
            s.default_sink_id = Some(record.id.clone());
        }
        drop(s);
        self.save().await?;
        Ok(record)
    }

    pub async fn update_sink(&self, mut record: UploadSinkRecord) -> Result<(), String> {
        let mut s = self.store.write().await;
        let slot = s
            .sinks
            .iter_mut()
            .find(|x| x.id == record.id)
            .ok_or_else(|| format!("unknown sink {}", record.id))?;
        merge_secrets(&mut record.config, &slot.config);
        let _ = build_sink_runtime(&record.config)?;
        *slot = record;
        self.invalidate_sink_runtime(&slot.id.clone());
        drop(s);
        self.save().await
    }

    pub async fn remove_sink(&self, id: &str) -> Result<(), String> {
        let mut s = self.store.write().await;
        let before = s.sinks.len();
        s.sinks.retain(|x| x.id != id);
        if s.sinks.len() == before {
            return Err(format!("unknown sink {id}"));
        }
        s.rules.retain(|r| r.sink_id != id);
        if s.default_sink_id.as_deref() == Some(id) {
            s.default_sink_id = s.sinks.first().map(|x| x.id.clone());
        }
        s.secret_fallback.remove(id);
        self.invalidate_sink_runtime(id);
        drop(s);
        self.save().await
    }

    pub async fn set_default_sink(&self, id: Option<String>) -> Result<(), String> {
        let mut s = self.store.write().await;
        if let Some(ref new_id) = id {
            if !s.sinks.iter().any(|x| &x.id == new_id) {
                return Err(format!("unknown sink {new_id}"));
            }
        }
        s.default_sink_id = id;
        drop(s);
        self.save().await
    }

    pub async fn add_rule(&self, mut rule: UploadRule) -> Result<UploadRule, String> {
        if rule.id.is_empty() {
            rule.id = risuko_util::format_uuid_v4(rand::random());
        }
        let mut s = self.store.write().await;
        if !s.sinks.iter().any(|x| x.id == rule.sink_id) {
            return Err(format!("rule references unknown sink {}", rule.sink_id));
        }
        if s.rules.iter().any(|r| r.id == rule.id) {
            return Err(format!("duplicate rule id {}", rule.id));
        }
        s.rules.push(rule.clone());
        drop(s);
        self.save().await?;
        Ok(rule)
    }

    pub async fn remove_rule(&self, id: &str) -> Result<(), String> {
        let mut s = self.store.write().await;
        let before = s.rules.len();
        s.rules.retain(|r| r.id != id);
        if s.rules.len() == before {
            return Err(format!("unknown rule {id}"));
        }
        drop(s);
        self.save().await
    }

    pub async fn update_rule(&self, rule: UploadRule) -> Result<(), String> {
        let mut s = self.store.write().await;
        if !s.sinks.iter().any(|x| x.id == rule.sink_id) {
            return Err(format!("rule references unknown sink {}", rule.sink_id));
        }
        let slot = s
            .rules
            .iter_mut()
            .find(|r| r.id == rule.id)
            .ok_or_else(|| format!("unknown rule {}", rule.id))?;
        *slot = rule;
        drop(s);
        self.save().await
    }

    pub async fn test_sink(&self, id: &str) -> Result<(), String> {
        let cfg = {
            let s = self.store.read().await;
            s.sinks
                .iter()
                .find(|x| x.id == id)
                .map(|x| x.config.clone())
                .ok_or_else(|| format!("unknown sink {id}"))?
        };
        let runtime = build_sink_runtime(&cfg)?;
        runtime.test().await
    }

    pub async fn cancel_job(&self, id: &str) -> Result<(), String> {
        let cancels = self.cancels.lock().await;
        let token = cancels
            .get(id)
            .ok_or_else(|| format!("job {id} not found"))?
            .clone();
        drop(cancels);
        token.cancel();
        Ok(())
    }

    pub async fn clear_history(&self) {
        let mut jobs = self.jobs.lock().await;
        jobs.retain(|_, j| matches!(j.status, JobStatus::Queued | JobStatus::Active));
    }

    pub async fn enqueue_for_file(
        self: &Arc<Self>,
        gid: &str,
        local_path: PathBuf,
        remote_relative: String,
        category: Option<String>,
        task_kind: &str,
        override_sink_id: Option<String>,
        keep_local: bool,
    ) {
        let remote_relative = match validate_remote_relative(&remote_relative) {
            Ok(safe) => safe,
            Err(e) => {
                tracing::warn!("upload: skipping {}: {e}", local_path.display());
                return;
            }
        };
        let size = match tokio::fs::metadata(&local_path).await {
            Ok(meta) if meta.is_file() => meta.len(),
            Ok(_) => {
                tracing::warn!("upload: skipping {}: not a file", local_path.display());
                return;
            }
            Err(e) => {
                tracing::warn!("upload: skipping {}: {e}", local_path.display());
                return;
            }
        };
        let chosen_sink = self
            .pick_sink(
                &local_path,
                size,
                category.as_deref(),
                task_kind,
                override_sink_id,
            )
            .await;

        let Some(sink_id) = chosen_sink else {
            return;
        };

        let mut sink_record = {
            let s = self.store.read().await;
            match s.sinks.iter().find(|x| x.id == sink_id).cloned() {
                Some(r) => r,
                None => {
                    tracing::warn!("upload: sink {sink_id} disappeared before enqueue");
                    return;
                }
            }
        };
        if (task_kind == "torrent" || keep_local)
            && sink_record.post_action != PostUploadAction::Keep
        {
            tracing::info!("upload: keeping local files of {gid} despite post-action");
            sink_record.post_action = PostUploadAction::Keep;
        }

        let job_id = risuko_util::format_uuid_v4(rand::random());
        let job = UploadJob {
            id: job_id.clone(),
            gid: gid.to_string(),
            sink_id: sink_id.clone(),
            local_path: local_path.clone(),
            remote_relative: remote_relative.clone(),
            size,
            uploaded: 0,
            status: JobStatus::Queued,
            error: None,
            created_at: now_secs(),
            started_at: None,
            finished_at: None,
        };

        {
            let mut jobs = self.jobs.lock().await;
            jobs.insert(job_id.clone(), job.clone());
            prune_terminal_jobs(&mut jobs, MAX_TERMINAL_JOBS);
        }
        let cancel = CancellationToken::new();
        self.cancels
            .lock()
            .await
            .insert(job_id.clone(), cancel.clone());
        self.emit_event("engine:upload-queued", &job);

        let this = self.clone();
        tokio::spawn(async move {
            this.run_job(
                job_id,
                sink_record,
                local_path,
                remote_relative,
                size,
                cancel,
            )
            .await;
        });
    }

    async fn pick_sink(
        &self,
        local_path: &Path,
        size: u64,
        category: Option<&str>,
        task_kind: &str,
        override_sink_id: Option<String>,
    ) -> Option<String> {
        let s = self.store.read().await;

        if let Some(id) = override_sink_id {
            return if s.sinks.iter().any(|x| x.id == id) {
                Some(id)
            } else {
                None
            };
        }

        let input = RuleInput {
            file_path: local_path,
            size,
            category,
            task_kind,
        };
        if let Some(sink_id) = select_rule_sink(&s.rules, &input) {
            return Some(sink_id.to_string());
        }

        s.default_sink_id.clone()
    }

    fn invalidate_sink_runtime(&self, id: &str) {
        if let Ok(mut cache) = self.sink_runtimes.lock() {
            cache.remove(id);
        }
    }

    async fn sink_runtime_for(&self, record: &UploadSinkRecord) -> Result<BoxedSink, String> {
        let s = self.store.read().await;
        let Some(current) = s.sinks.iter().find(|x| x.id == record.id) else {
            return build_sink_runtime(&record.config);
        };
        if let Ok(cache) = self.sink_runtimes.lock() {
            if let Some(rt) = cache.get(&record.id) {
                return Ok(rt.clone());
            }
        }
        let rt = build_sink_runtime(&current.config)?;
        if let Ok(mut cache) = self.sink_runtimes.lock() {
            cache.insert(record.id.clone(), rt.clone());
        }
        Ok(rt)
    }

    async fn run_job(
        self: Arc<Self>,
        job_id: String,
        sink_record: UploadSinkRecord,
        local_path: PathBuf,
        remote_relative: String,
        size: u64,
        cancel: CancellationToken,
    ) {
        let permit = loop {
            let sem = self.semaphore.read().await.clone();
            tokio::select! {
                res = sem.clone().acquire_owned() => match res {
                    Ok(p) => break p,
                    Err(_) => {
                        if Arc::ptr_eq(&sem, &*self.semaphore.read().await) {
                            self.cancels.lock().await.remove(&job_id);
                            self.fail_job(&job_id, "engine shutdown").await;
                            return;
                        }
                        continue;
                    }
                },
                _ = cancel.cancelled() => {
                    self.cancels.lock().await.remove(&job_id);
                    self.cancel_job_state(&job_id).await;
                    return;
                }
            }
        };

        if cancel.is_cancelled() {
            drop(permit);
            self.cancels.lock().await.remove(&job_id);
            self.cancel_job_state(&job_id).await;
            return;
        }

        let (tx, rx) = watch::channel(UploadProgress {
            uploaded: 0,
            total: size,
        });
        self.active.lock().await.insert(job_id.clone(), rx);

        // Drop the `jobs` guard before emitting so the event sink can't re-enter the manager
        let snapshot = {
            let mut jobs = self.jobs.lock().await;
            jobs.get_mut(&job_id).map(|j| {
                j.status = JobStatus::Active;
                j.started_at = Some(now_secs());
                j.clone()
            })
        };
        if let Some(snap) = snapshot {
            self.emit_event("engine:upload-start", &snap);
        }

        let sink_runtime = match self.sink_runtime_for(&sink_record).await {
            Ok(r) => r,
            Err(e) => {
                drop(permit);
                self.cleanup_active(&job_id).await;
                self.fail_job(&job_id, &format!("sink init failed: {e}"))
                    .await;
                return;
            }
        };

        let file = UploadFile {
            local_path: local_path.clone(),
            remote_relative,
            size,
        };
        let ctl = UploadControl {
            cancel: cancel.clone(),
            progress: tx,
        };

        let mut attempt = 1;
        let result = loop {
            let res = sink_runtime.upload(&file, &ctl).await;
            match res {
                Err(e)
                    if attempt < MAX_UPLOAD_ATTEMPTS && !cancel.is_cancelled() && e.retryable =>
                {
                    tracing::warn!("upload {job_id}: attempt {attempt} failed ({e}), retrying");
                    ctl.report(0, size);
                    tokio::select! {
                        _ = cancel.cancelled() => {}
                        _ = tokio::time::sleep(upload_retry_delay(attempt)) => {}
                    }
                    attempt += 1;
                }
                other => break other,
            }
        };
        drop(permit);
        self.cleanup_active(&job_id).await;

        if cancel.is_cancelled() {
            self.cancel_job_state(&job_id).await;
            return;
        }

        match result {
            Ok(_remote_url) => {
                if let Err(e) = run_post_action(
                    &local_path,
                    &file.remote_relative,
                    sink_record.post_action,
                    sink_record.move_target.as_deref(),
                )
                .await
                {
                    tracing::warn!("upload {job_id}: post-action failed: {e}");
                }
                self.complete_job(&job_id).await;
                self.touch_sink_used(&sink_record.id).await;
            }
            Err(e) => {
                self.fail_job(&job_id, &e.message).await;
            }
        }
    }

    async fn cleanup_active(&self, job_id: &str) {
        self.active.lock().await.remove(job_id);
        self.cancels.lock().await.remove(job_id);
    }

    async fn complete_job(&self, job_id: &str) {
        let mut jobs = self.jobs.lock().await;
        if let Some(j) = jobs.get_mut(job_id) {
            j.status = JobStatus::Complete;
            j.uploaded = j.size;
            j.finished_at = Some(now_secs());
            let snapshot = j.clone();
            drop(jobs);
            self.emit_event("engine:upload-complete", &snapshot);
        }
    }

    async fn fail_job(&self, job_id: &str, error: &str) {
        let mut jobs = self.jobs.lock().await;
        if let Some(j) = jobs.get_mut(job_id) {
            j.status = JobStatus::Failed;
            j.error = Some(error.to_string());
            j.finished_at = Some(now_secs());
            let snapshot = j.clone();
            drop(jobs);
            self.emit_event("engine:upload-error", &snapshot);
        }
    }

    async fn cancel_job_state(&self, job_id: &str) {
        let mut jobs = self.jobs.lock().await;
        if let Some(j) = jobs.get_mut(job_id) {
            j.status = JobStatus::Cancelled;
            j.finished_at = Some(now_secs());
            let snapshot = j.clone();
            drop(jobs);
            self.emit_event("engine:upload-cancelled", &snapshot);
        }
    }

    async fn touch_sink_used(&self, sink_id: &str) {
        let now = now_secs();
        let changed = {
            let mut s = self.store.write().await;
            match s.sinks.iter_mut().find(|x| x.id == sink_id) {
                Some(sink) if sink.last_used_at != Some(now) => {
                    sink.last_used_at = Some(now);
                    true
                }
                _ => false,
            }
        };
        if changed {
            let _ = self.save().await;
        }
    }

    fn emit_event(&self, name: &str, job: &UploadJob) {
        match serde_json::to_value(job) {
            Ok(v) => self.event_sink.emit(name, v),
            Err(e) => tracing::warn!("upload event serialize failed: {e}"),
        }
    }
}

fn prune_terminal_jobs(jobs: &mut HashMap<String, UploadJob>, max_terminal: usize) {
    let mut terminal: Vec<(u64, String)> = jobs
        .values()
        .filter(|j| {
            matches!(
                j.status,
                JobStatus::Complete | JobStatus::Failed | JobStatus::Cancelled
            )
        })
        .map(|j| (j.created_at, j.id.clone()))
        .collect();
    if terminal.len() <= max_terminal {
        return;
    }
    terminal.sort_by_key(|(created_at, _)| *created_at);
    let to_remove = terminal.len() - max_terminal;
    for (_, id) in terminal.into_iter().take(to_remove) {
        jobs.remove(&id);
    }
}

pub fn build_sink_runtime(cfg: &SinkConfig) -> Result<BoxedSink, String> {
    match cfg {
        SinkConfig::Webdav(c) => Ok(Arc::new(WebdavSink::new(c.clone())?)),
        SinkConfig::S3(c) => Ok(Arc::new(S3Sink::new(c.clone())?)),
        SinkConfig::Sftp(c) => Ok(Arc::new(SftpSink::new(c.clone())?)),
        SinkConfig::Ftp(c) => Ok(Arc::new(FtpSink::new(c.clone())?)),
    }
}

fn move_destination(target: &Path, remote_relative: &str, path: &Path) -> Option<PathBuf> {
    let mut dst = target.to_path_buf();
    let mut any = false;
    for comp in Path::new(remote_relative).components() {
        if let std::path::Component::Normal(part) = comp {
            dst.push(part);
            any = true;
        }
    }
    if !any {
        dst.push(path.file_name()?);
    }
    Some(dst)
}

const STAGE_SUFFIX_BYTES: usize = 1 + 16 + PART_SUFFIX.len();
const MAX_STAGE_STEM_BYTES: usize = 255 - STAGE_SUFFIX_BYTES;

fn reserve_destination(path: &Path) -> Result<PathBuf, String> {
    let try_create = |candidate: &Path| {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(candidate)
    };
    match try_create(path) {
        Ok(_) => return Ok(path.to_path_buf()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(format!("reserve {}: {e}", path.display())),
    }
    let stem = path.file_stem().and_then(|v| v.to_str()).unwrap_or("file");
    let ext = path.extension().and_then(|v| v.to_str());
    for index in 1..10_000u32 {
        let name = match ext {
            Some(ext) => format!("{stem} ({index}).{ext}"),
            None => format!("{stem} ({index})"),
        };
        let candidate = path.with_file_name(name);
        match try_create(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("reserve {}: {e}", candidate.display())),
        }
    }
    for _ in 0..16 {
        let candidate = path.with_file_name(format!(
            "{stem}.{}",
            risuko_util::format_uuid_v4_simple(rand::random())
        ));
        match try_create(&candidate) {
            Ok(_) => return Ok(candidate),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(format!("reserve {}: {e}", candidate.display())),
        }
    }
    Err(format!("reserve {}: too many collisions", path.display()))
}

fn create_staging_file(dst: &Path) -> Result<(PathBuf, std::fs::File), String> {
    let parent = dst
        .parent()
        .ok_or_else(|| format!("destination {} has no parent directory", dst.display()))?;
    let name = dst.file_name().unwrap_or_default().to_string_lossy();
    let base = risuko_util::truncate_filename(&name, MAX_STAGE_STEM_BYTES);
    for _ in 0..16 {
        let candidate = parent.join(format!(
            "{base}.{:016x}{PART_SUFFIX}",
            rand::random::<u64>()
        ));
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(e) => {
                return Err(format!(
                    "Failed to create staging file {}: {e}",
                    candidate.display()
                ));
            }
        }
    }
    Err(format!(
        "Failed to create staging file in {}: too many collisions",
        parent.display()
    ))
}

fn remove_file_clearing_readonly(path: &Path) {
    if std::fs::remove_file(path).is_err() {
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            if let Ok(meta) = std::fs::metadata(path) {
                let mode = meta.permissions().mode();
                if mode & 0o200 == 0 {
                    let _ = std::fs::set_permissions(
                        path,
                        std::fs::Permissions::from_mode(mode | 0o200),
                    );
                    let _ = std::fs::remove_file(path);
                }
            }
        }
        #[cfg(not(unix))]
        {
            if let Ok(meta) = std::fs::metadata(path) {
                let mut perms = meta.permissions();
                if perms.readonly() {
                    #[expect(
                        clippy::permissions_set_readonly_false,
                        reason = "non-Unix only; clears Windows read-only attribute before unlink"
                    )]
                    perms.set_readonly(false);
                    let _ = std::fs::set_permissions(path, perms);
                    let _ = std::fs::remove_file(path);
                }
            }
        }
    }
}

fn copy_to_other_drive_sync(path: &Path, dst: &Path) -> Result<(), String> {
    let mut src =
        std::fs::File::open(path).map_err(|e| format!("Failed to open {}: {e}", path.display()))?;
    let src_perms = src.metadata().ok().map(|m| m.permissions());
    let (part, mut stage) = create_staging_file(dst)?;
    let staged = (|| -> Result<(), String> {
        std::io::copy(&mut src, &mut stage).map_err(|e| {
            format!(
                "Failed to copy file {} -> {}: {e}",
                path.display(),
                part.display()
            )
        })?;
        risuko_util::sync_data(&stage)
            .map_err(|e| format!("Failed to sync {}: {e}", part.display()))?;
        drop(stage);
        if let Some(perms) = src_perms {
            let _ = std::fs::set_permissions(&part, perms);
        }
        Ok(())
    })();
    if let Err(e) = staged {
        remove_file_clearing_readonly(&part);
        return Err(e);
    }

    let reserved = match reserve_destination(dst) {
        Ok(reserved) => reserved,
        Err(e) => {
            remove_file_clearing_readonly(&part);
            return Err(e);
        }
    };
    if let Err(e) = std::fs::rename(&part, &reserved) {
        let _ = std::fs::remove_file(&reserved);
        remove_file_clearing_readonly(&part);
        return Err(format!(
            "rename {} -> {}: {e}",
            part.display(),
            reserved.display()
        ));
    }
    // The original goes next, so the new name has to survive a power cut
    if let Some(Err(e)) = reserved.parent().map(sync_directory) {
        tracing::debug!("[upload] {e}");
    }
    Ok(())
}

// A copy that a quit cuts short must not look like the finished file
async fn copy_to_other_drive(path: &Path, dst: PathBuf) -> Result<(), String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || copy_to_other_drive_sync(&path, &dst))
        .await
        .unwrap_or_else(|e| Err(e.to_string()))
}

fn upload_retry_delay(attempt: u32) -> std::time::Duration {
    std::time::Duration::from_secs(2u64.saturating_mul(u64::from(attempt)).min(30))
}

async fn run_post_action(
    path: &Path,
    remote_relative: &str,
    action: PostUploadAction,
    move_target: Option<&Path>,
) -> Result<(), String> {
    match action {
        PostUploadAction::Keep => Ok(()),
        PostUploadAction::Trash => tokio::fs::remove_file(path)
            .await
            .map_err(|e| format!("remove {}: {e}", path.display())),
        PostUploadAction::Move => {
            let target = match move_target {
                Some(t) => t,
                None => return Err("move post-action requires move_target".into()),
            };
            tokio::fs::create_dir_all(target)
                .await
                .map_err(|e| format!("mkdir {}: {e}", target.display()))?;
            let dst = move_destination(target, remote_relative, path)
                .ok_or_else(|| "source has no file name".to_string())?;
            if let Some(parent) = dst.parent() {
                tokio::fs::create_dir_all(parent)
                    .await
                    .map_err(|e| format!("mkdir {}: {e}", parent.display()))?;
            }
            let reserved = tokio::task::spawn_blocking({
                let dst = dst.clone();
                move || reserve_destination(&dst)
            })
            .await
            .map_err(|e| e.to_string())??;
            if let Err(e) = tokio::fs::rename(path, &reserved).await {
                let _ = tokio::fs::remove_file(&reserved).await;
                if !is_cross_device_error(&e) {
                    return Err(format!(
                        "rename {} -> {}: {e}",
                        path.display(),
                        reserved.display()
                    ));
                }
                copy_to_other_drive(path, dst).await?;
                tokio::fs::remove_file(path)
                    .await
                    .map_err(|e| format!("cleanup {}: {e}", path.display()))?;
            }
            Ok(())
        }
    }
}

fn same_host(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

fn same_endpoint(a: &str, b: &str) -> bool {
    let parse = |value: &str| url::Url::parse(value.trim().trim_end_matches('/'));
    match (parse(a), parse(b)) {
        (Ok(a), Ok(b)) => a == b,
        _ => false,
    }
}

pub fn same_sink_destination(a: &SinkConfig, b: &SinkConfig) -> bool {
    match (a, b) {
        (SinkConfig::Webdav(a), SinkConfig::Webdav(b)) => same_endpoint(&a.endpoint, &b.endpoint),
        (SinkConfig::S3(a), SinkConfig::S3(b)) => {
            same_endpoint(&a.endpoint, &b.endpoint) && a.bucket.trim() == b.bucket.trim()
        }
        (SinkConfig::Sftp(a), SinkConfig::Sftp(b)) => {
            same_host(&a.host, &b.host) && a.port == b.port
        }
        (SinkConfig::Ftp(a), SinkConfig::Ftp(b)) => {
            same_host(&a.host, &b.host) && a.port == b.port && a.secure == b.secure
        }
        _ => false,
    }
}

fn merge_secrets(new: &mut SinkConfig, old: &SinkConfig) {
    if !same_sink_destination(new, old) {
        return;
    }
    match (new, old) {
        (SinkConfig::Webdav(n), SinkConfig::Webdav(o)) if n.password.is_empty() => {
            n.password = o.password.clone();
        }
        (SinkConfig::S3(n), SinkConfig::S3(o)) if n.secret_access_key.is_empty() => {
            n.secret_access_key = o.secret_access_key.clone();
        }
        (SinkConfig::Sftp(n), SinkConfig::Sftp(o)) => {
            if n.password.is_empty() {
                n.password = o.password.clone();
            }
            if n.private_key.is_empty() {
                n.private_key = o.private_key.clone();
            }
        }
        (SinkConfig::Ftp(n), SinkConfig::Ftp(o)) if n.password.is_empty() => {
            n.password = o.password.clone();
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::upload::sink::{
        FtpConfig, S3Config, SftpConfig, SinkConfig, UploadError, UploadSink, WebdavConfig,
    };
    use crate::traits::{FileStorage, NoopEventSink};
    use std::collections::VecDeque;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;
    use tempfile::TempDir;

    struct UploadTestCtx {
        _dir: TempDir,
        mgr: UploadSinkManager,
    }

    fn test_manager() -> UploadTestCtx {
        let dir = TempDir::new().unwrap();
        let storage: Arc<dyn crate::traits::StorageBackend> =
            Arc::new(FileStorage::new(dir.path().to_path_buf()));
        let event_sink: Arc<dyn crate::traits::EventSink> = Arc::new(NoopEventSink);
        let mgr = UploadSinkManager::new(storage, event_sink);
        UploadTestCtx { _dir: dir, mgr }
    }

    fn sftp_config() -> SinkConfig {
        SinkConfig::Sftp(SftpConfig {
            host: "sftp.example.com".into(),
            port: 22,
            username: "u".into(),
            password: "p".into(),
            private_key: String::new(),
            base_path: "/uploads".into(),
        })
    }

    fn ftp_config() -> SinkConfig {
        SinkConfig::Ftp(FtpConfig {
            host: "ftp.example.com".into(),
            port: 21,
            username: "u".into(),
            password: "p".into(),
            base_path: "/uploads".into(),
            secure: false,
            insecure: false,
        })
    }

    #[test]
    fn add_sink_generates_id_and_created_at() {
        let ctx = test_manager();
        let mgr = &ctx.mgr;
        let record = UploadSinkRecord {
            id: String::new(),
            label: "Test".into(),
            config: sftp_config(),
            post_action: PostUploadAction::Keep,
            move_target: None,
            created_at: 0,
            last_used_at: None,
        };
        let rt = tokio::runtime::Runtime::new().unwrap();
        let created = rt.block_on(mgr.add_sink(record)).unwrap();
        assert!(!created.id.is_empty());
        assert!(created.created_at > 0);
    }

    #[test]
    fn add_sink_sets_default_when_first() {
        let ctx = test_manager();
        let mgr = &ctx.mgr;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let created = rt
            .block_on(mgr.add_sink(UploadSinkRecord {
                id: String::new(),
                label: "First".into(),
                config: sftp_config(),
                post_action: PostUploadAction::Keep,
                move_target: None,
                created_at: 0,
                last_used_at: None,
            }))
            .unwrap();
        let default_id = rt.block_on(mgr.default_sink_id());
        assert_eq!(default_id, Some(created.id));
    }

    #[test]
    fn add_sink_rejects_duplicate_id() {
        let ctx = test_manager();
        let mgr = &ctx.mgr;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let created = rt
            .block_on(mgr.add_sink(UploadSinkRecord {
                id: String::new(),
                label: "First".into(),
                config: sftp_config(),
                post_action: PostUploadAction::Keep,
                move_target: None,
                created_at: 0,
                last_used_at: None,
            }))
            .unwrap();
        let duplicate = rt.block_on(mgr.add_sink(UploadSinkRecord {
            id: created.id.clone(),
            label: "Duplicate".into(),
            config: ftp_config(),
            post_action: PostUploadAction::Keep,
            move_target: None,
            created_at: 0,
            last_used_at: None,
        }));
        assert!(duplicate.is_err());
    }

    #[test]
    fn list_sinks_returns_added() {
        let ctx = test_manager();
        let mgr = &ctx.mgr;
        let rt = tokio::runtime::Runtime::new().unwrap();
        rt.block_on(mgr.add_sink(UploadSinkRecord {
            id: String::new(),
            label: "A".into(),
            config: sftp_config(),
            post_action: PostUploadAction::Keep,
            move_target: None,
            created_at: 0,
            last_used_at: None,
        }))
        .unwrap();
        let sinks = rt.block_on(mgr.list_sinks());
        assert_eq!(sinks.len(), 1);
        assert_eq!(sinks[0].label, "A");
    }

    #[test]
    fn update_sink_modifies_label() {
        let ctx = test_manager();
        let mgr = &ctx.mgr;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let created = rt
            .block_on(mgr.add_sink(UploadSinkRecord {
                id: String::new(),
                label: "Old".into(),
                config: sftp_config(),
                post_action: PostUploadAction::Keep,
                move_target: None,
                created_at: 0,
                last_used_at: None,
            }))
            .unwrap();
        let mut updated = created.clone();
        updated.label = "New".into();
        rt.block_on(mgr.update_sink(updated)).unwrap();
        let sinks = rt.block_on(mgr.list_sinks());
        assert_eq!(sinks[0].label, "New");
    }

    #[test]
    fn update_sink_inherits_secrets_when_empty() {
        let ctx = test_manager();
        let mgr = &ctx.mgr;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let created = rt
            .block_on(mgr.add_sink(UploadSinkRecord {
                id: String::new(),
                label: "A".into(),
                config: sftp_config(),
                post_action: PostUploadAction::Keep,
                move_target: None,
                created_at: 0,
                last_used_at: None,
            }))
            .unwrap();
        let mut updated = created.clone();
        if let SinkConfig::Sftp(ref mut c) = updated.config {
            c.password.clear();
            c.private_key.clear();
        }
        rt.block_on(mgr.update_sink(updated)).unwrap();
        let sinks = rt.block_on(mgr.list_sinks());
        if let SinkConfig::Sftp(ref c) = sinks[0].config {
            assert_eq!(c.password, "p");
        } else {
            panic!("expected sftp");
        }
    }

    fn webdav_config(endpoint: &str) -> SinkConfig {
        SinkConfig::Webdav(WebdavConfig {
            endpoint: endpoint.into(),
            base_path: "/risuko".into(),
            username: "u".into(),
            password: "p".into(),
            insecure: false,
        })
    }

    fn s3_config(endpoint: &str, bucket: &str) -> SinkConfig {
        SinkConfig::S3(S3Config {
            endpoint: endpoint.into(),
            region: "us-east-1".into(),
            bucket: bucket.into(),
            access_key_id: "a".into(),
            secret_access_key: "s".into(),
            prefix: "uploads/".into(),
            force_path_style: true,
        })
    }

    fn edited(config: &SinkConfig, change: impl FnOnce(&mut SinkConfig)) -> SinkConfig {
        let mut config = config.clone();
        change(&mut config);
        config
    }

    fn add_record(
        rt: &tokio::runtime::Runtime,
        mgr: &UploadSinkManager,
        config: SinkConfig,
    ) -> UploadSinkRecord {
        rt.block_on(mgr.add_sink(UploadSinkRecord {
            id: String::new(),
            label: "A".into(),
            config,
            post_action: PostUploadAction::Keep,
            move_target: None,
            created_at: 0,
            last_used_at: None,
        }))
        .unwrap()
    }

    #[test]
    fn a_changed_folder_or_label_keeps_the_destination() {
        let webdav = webdav_config("https://dav.example.com/remote");
        let s3 = s3_config("https://s3.example.com", "bucket");
        let sftp = sftp_config();
        let ftp = ftp_config();

        let cases = [
            (
                webdav.clone(),
                edited(&webdav, |c| {
                    if let SinkConfig::Webdav(c) = c {
                        c.base_path = "/elsewhere".into();
                        c.username = "other".into();
                        c.insecure = true;
                    }
                }),
            ),
            (
                s3.clone(),
                edited(&s3, |c| {
                    if let SinkConfig::S3(c) = c {
                        c.prefix = "other/".into();
                        c.region = "eu-west-1".into();
                        c.force_path_style = false;
                    }
                }),
            ),
            (
                sftp.clone(),
                edited(&sftp, |c| {
                    if let SinkConfig::Sftp(c) = c {
                        c.base_path = "/elsewhere".into();
                        c.host = "SFTP.Example.com".into();
                    }
                }),
            ),
            (
                ftp.clone(),
                edited(&ftp, |c| {
                    if let SinkConfig::Ftp(c) = c {
                        c.base_path = "/elsewhere".into();
                        c.host = " FTP.example.COM ".into();
                    }
                }),
            ),
        ];
        for (old, new) in cases {
            assert!(same_sink_destination(&old, &new), "{new:?}");
        }
    }

    #[test]
    fn a_changed_server_is_another_destination() {
        let webdav = webdav_config("https://dav.example.com/remote");
        let s3 = s3_config("https://s3.example.com", "bucket");
        let sftp = sftp_config();
        let ftp = ftp_config();

        let cases = [
            (
                webdav.clone(),
                webdav_config("https://dav.attacker.example/remote"),
            ),
            (
                webdav.clone(),
                webdav_config("http://dav.example.com/remote"),
            ),
            (
                webdav.clone(),
                webdav_config("https://dav.example.com:8443/remote"),
            ),
            (
                webdav.clone(),
                webdav_config("https://dav.example.com/other"),
            ),
            (
                s3.clone(),
                s3_config("https://s3.attacker.example", "bucket"),
            ),
            (s3.clone(), s3_config("https://s3.example.com", "other")),
            (
                sftp.clone(),
                edited(&sftp, |c| {
                    if let SinkConfig::Sftp(c) = c {
                        c.host = "sftp.attacker.example".into();
                    }
                }),
            ),
            (
                sftp.clone(),
                edited(&sftp, |c| {
                    if let SinkConfig::Sftp(c) = c {
                        c.port = 2222;
                    }
                }),
            ),
            (
                ftp.clone(),
                edited(&ftp, |c| {
                    if let SinkConfig::Ftp(c) = c {
                        c.host = "ftp.attacker.example".into();
                    }
                }),
            ),
            (
                ftp.clone(),
                edited(&ftp, |c| {
                    if let SinkConfig::Ftp(c) = c {
                        c.port = 2121;
                    }
                }),
            ),
            (
                edited(&ftp, |c| {
                    if let SinkConfig::Ftp(c) = c {
                        c.secure = true;
                    }
                }),
                ftp.clone(),
            ),
            (sftp.clone(), ftp.clone()),
        ];
        for (old, new) in cases {
            assert!(!same_sink_destination(&old, &new), "{new:?}");
        }
    }

    #[test]
    fn endpoint_urls_are_compared_as_urls() {
        assert!(same_sink_destination(
            &webdav_config("https://dav.example.com/remote"),
            &webdav_config("https://DAV.example.com:443/remote/"),
        ));
        assert!(same_sink_destination(
            &s3_config("https://s3.example.com/", "bucket"),
            &s3_config(" https://s3.example.com ", " bucket "),
        ));
        assert!(!same_sink_destination(
            &webdav_config("not a url"),
            &webdav_config("not a url"),
        ));
    }

    #[test]
    fn update_sink_drops_the_stored_secret_when_the_server_changes() {
        let ctx = test_manager();
        let mgr = &ctx.mgr;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut updated = add_record(&rt, mgr, ftp_config());
        if let SinkConfig::Ftp(ref mut c) = updated.config {
            c.host = "ftp.attacker.example".into();
            c.password.clear();
        }
        rt.block_on(mgr.update_sink(updated)).unwrap();
        let sinks = rt.block_on(mgr.list_sinks());
        match &sinks[0].config {
            SinkConfig::Ftp(c) => {
                assert_eq!(c.host, "ftp.attacker.example");
                assert_eq!(c.password, "");
            }
            _ => panic!("expected ftp"),
        }
    }

    #[test]
    fn update_sink_keeps_the_stored_secret_when_only_the_folder_and_label_change() {
        let ctx = test_manager();
        let mgr = &ctx.mgr;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut updated = add_record(&rt, mgr, ftp_config());
        updated.label = "B".into();
        if let SinkConfig::Ftp(ref mut c) = updated.config {
            c.base_path = "/elsewhere".into();
            c.password.clear();
        }
        rt.block_on(mgr.update_sink(updated)).unwrap();
        let sinks = rt.block_on(mgr.list_sinks());
        assert_eq!(sinks[0].label, "B");
        match &sinks[0].config {
            SinkConfig::Ftp(c) => {
                assert_eq!(c.base_path, "/elsewhere");
                assert_eq!(c.password, "p");
            }
            _ => panic!("expected ftp"),
        }
    }

    #[test]
    fn update_sink_refuses_a_new_server_without_credentials() {
        let ctx = test_manager();
        let mgr = &ctx.mgr;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let mut updated = add_record(&rt, mgr, sftp_config());
        if let SinkConfig::Sftp(ref mut c) = updated.config {
            c.port = 2222;
            c.password.clear();
            c.private_key.clear();
        }
        let error = rt.block_on(mgr.update_sink(updated)).unwrap_err();
        assert!(error.contains("password or a private key"), "{error}");
        let sinks = rt.block_on(mgr.list_sinks());
        match &sinks[0].config {
            SinkConfig::Sftp(c) => {
                assert_eq!(c.port, 22);
                assert_eq!(c.password, "p");
            }
            _ => panic!("expected sftp"),
        }
    }

    #[test]
    fn remove_sink_deletes_and_updates_default() {
        let ctx = test_manager();
        let mgr = &ctx.mgr;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let a = rt
            .block_on(mgr.add_sink(UploadSinkRecord {
                id: String::new(),
                label: "A".into(),
                config: sftp_config(),
                post_action: PostUploadAction::Keep,
                move_target: None,
                created_at: 0,
                last_used_at: None,
            }))
            .unwrap();
        let b = rt
            .block_on(mgr.add_sink(UploadSinkRecord {
                id: String::new(),
                label: "B".into(),
                config: ftp_config(),
                post_action: PostUploadAction::Keep,
                move_target: None,
                created_at: 0,
                last_used_at: None,
            }))
            .unwrap();
        assert_eq!(rt.block_on(mgr.default_sink_id()), Some(a.id.clone()));
        rt.block_on(mgr.remove_sink(&a.id)).unwrap();
        let sinks = rt.block_on(mgr.list_sinks());
        assert_eq!(sinks.len(), 1);
        assert_eq!(sinks[0].id, b.id);
        assert_eq!(rt.block_on(mgr.default_sink_id()), Some(b.id.clone()));
    }

    #[test]
    fn remove_sink_clears_default_when_last() {
        let ctx = test_manager();
        let mgr = &ctx.mgr;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let a = rt
            .block_on(mgr.add_sink(UploadSinkRecord {
                id: String::new(),
                label: "A".into(),
                config: sftp_config(),
                post_action: PostUploadAction::Keep,
                move_target: None,
                created_at: 0,
                last_used_at: None,
            }))
            .unwrap();
        rt.block_on(mgr.remove_sink(&a.id)).unwrap();
        assert_eq!(rt.block_on(mgr.default_sink_id()), None);
    }

    #[test]
    fn set_default_sink_validates() {
        let ctx = test_manager();
        let mgr = &ctx.mgr;
        let rt = tokio::runtime::Runtime::new().unwrap();
        let err = rt.block_on(mgr.set_default_sink(Some("nonexistent".into())));
        assert!(err.is_err());
    }

    #[test]
    fn load_and_save_round_trip() {
        let dir = TempDir::new().unwrap();
        let storage: Arc<dyn crate::traits::StorageBackend> =
            Arc::new(FileStorage::new(dir.path().to_path_buf()));
        let event_sink: Arc<dyn crate::traits::EventSink> = Arc::new(NoopEventSink);
        let mgr = UploadSinkManager::new(storage.clone(), event_sink.clone());
        let rt = tokio::runtime::Runtime::new().unwrap();
        let created = rt
            .block_on(mgr.add_sink(UploadSinkRecord {
                id: String::new(),
                label: "Persisted".into(),
                config: sftp_config(),
                post_action: PostUploadAction::Move,
                move_target: Some("/done".into()),
                created_at: 0,
                last_used_at: None,
            }))
            .unwrap();
        let mgr2 = UploadSinkManager::new(storage, event_sink);
        mgr2.load().unwrap();
        let sinks = rt.block_on(mgr2.list_sinks());
        assert_eq!(sinks.len(), 1);
        assert_eq!(sinks[0].label, "Persisted");
        assert_eq!(sinks[0].post_action, PostUploadAction::Move);
        assert_eq!(rt.block_on(mgr2.default_sink_id()), Some(created.id));
    }

    #[test]
    fn unreadable_data_is_kept_when_load_fails() {
        let dir = TempDir::new().unwrap();
        let storage: Arc<dyn crate::traits::StorageBackend> =
            Arc::new(FileStorage::new(dir.path().to_path_buf()));
        let event_sink: Arc<dyn crate::traits::EventSink> = Arc::new(NoopEventSink);
        let stored = serde_json::json!({"data": {"sinks": 5}});
        storage.save(UPLOAD_STORE_KEY, &stored).unwrap();

        assert!(UploadSinkManager::new(storage, event_sink).load().is_err());

        let prefix = format!("{UPLOAD_STORE_KEY}.unreadable-");
        let backups: Vec<_> = std::fs::read_dir(dir.path())
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with(&prefix))
            })
            .collect();
        assert_eq!(backups.len(), 1);
        let kept: Value = serde_json::from_slice(&std::fs::read(&backups[0]).unwrap()).unwrap();
        assert_eq!(kept, stored);
    }

    #[test]
    fn build_sink_runtime_webdav_ok() {
        let cfg = SinkConfig::Webdav(WebdavConfig {
            endpoint: "https://dav.example.com".into(),
            base_path: String::new(),
            username: String::new(),
            password: String::new(),
            insecure: false,
        });
        assert!(build_sink_runtime(&cfg).is_ok());
    }

    #[test]
    fn build_sink_runtime_webdav_invalid_endpoint() {
        let cfg = SinkConfig::Webdav(WebdavConfig {
            endpoint: String::new(),
            base_path: String::new(),
            username: String::new(),
            password: String::new(),
            insecure: false,
        });
        assert!(build_sink_runtime(&cfg).is_err());
    }

    #[test]
    fn build_sink_runtime_s3_ok() {
        let cfg = SinkConfig::S3(S3Config {
            endpoint: "https://s3.amazonaws.com".into(),
            region: "us-east-1".into(),
            bucket: "b".into(),
            access_key_id: "AKIA".into(),
            secret_access_key: "secret".into(),
            prefix: String::new(),
            force_path_style: false,
        });
        assert!(build_sink_runtime(&cfg).is_ok());
    }

    #[test]
    fn build_sink_runtime_s3_invalid_bucket() {
        let cfg = SinkConfig::S3(S3Config {
            endpoint: "https://s3.amazonaws.com".into(),
            region: "us-east-1".into(),
            bucket: String::new(),
            access_key_id: "AKIA".into(),
            secret_access_key: "secret".into(),
            prefix: String::new(),
            force_path_style: false,
        });
        assert!(build_sink_runtime(&cfg).is_err());
    }

    #[test]
    fn build_sink_runtime_sftp_ok() {
        let cfg = SinkConfig::Sftp(SftpConfig {
            host: "h".into(),
            port: 22,
            username: "u".into(),
            password: "p".into(),
            private_key: String::new(),
            base_path: String::new(),
        });
        assert!(build_sink_runtime(&cfg).is_ok());
    }

    #[test]
    fn build_sink_runtime_sftp_no_credentials() {
        let cfg = SinkConfig::Sftp(SftpConfig {
            host: "h".into(),
            port: 22,
            username: "u".into(),
            password: String::new(),
            private_key: String::new(),
            base_path: String::new(),
        });
        assert!(build_sink_runtime(&cfg).is_err());
    }

    #[test]
    fn build_sink_runtime_ftp_ok() {
        let cfg = SinkConfig::Ftp(FtpConfig {
            host: "ftp.example.com".into(),
            port: 21,
            username: String::new(),
            password: String::new(),
            base_path: String::new(),
            secure: false,
            insecure: false,
        });
        assert!(build_sink_runtime(&cfg).is_ok());
    }

    #[test]
    fn build_sink_runtime_ftp_empty_host() {
        let cfg = SinkConfig::Ftp(FtpConfig {
            host: String::new(),
            port: 21,
            username: String::new(),
            password: String::new(),
            base_path: String::new(),
            secure: false,
            insecure: false,
        });
        assert!(build_sink_runtime(&cfg).is_err());
    }

    #[test]
    fn move_destination_preserves_subtree() {
        let t = Path::new("/dst");
        let src = Path::new("/src/a/ep01.mkv");
        assert_eq!(
            move_destination(t, "S01/ep01.mkv", src),
            Some(PathBuf::from("/dst/S01/ep01.mkv"))
        );
        assert_eq!(
            move_destination(t, "../../etc/x", src),
            Some(PathBuf::from("/dst/etc/x"))
        );
        assert_eq!(
            move_destination(t, "", src),
            Some(PathBuf::from("/dst/ep01.mkv"))
        );
    }

    #[tokio::test]
    async fn post_action_move_never_overwrites() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("out");
        let src_a = dir.path().join("a.txt");
        let src_b = dir.path().join("b.txt");
        std::fs::write(&src_a, "A").unwrap();
        std::fs::write(&src_b, "B").unwrap();
        run_post_action(
            &src_a,
            "CD1/readme.txt",
            PostUploadAction::Move,
            Some(&target),
        )
        .await
        .unwrap();
        run_post_action(
            &src_b,
            "CD1/readme.txt",
            PostUploadAction::Move,
            Some(&target),
        )
        .await
        .unwrap();
        assert_eq!(
            std::fs::read_to_string(target.join("CD1/readme.txt")).unwrap(),
            "A"
        );
        assert_eq!(
            std::fs::read_to_string(target.join("CD1/readme (1).txt")).unwrap(),
            "B"
        );
    }

    #[tokio::test]
    async fn a_copy_to_another_drive_gets_its_name_when_it_is_complete() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("out");
        std::fs::create_dir(&target).unwrap();
        for (name, text) in [
            ("a.txt", "new"),
            ("out/a.txt", "old"),
            ("out/a.txt.part", "p"),
        ] {
            std::fs::write(dir.path().join(name), text).unwrap();
        }
        let names = || {
            let mut names: Vec<_> = std::fs::read_dir(&target)
                .unwrap()
                .map(|entry| entry.unwrap().file_name().into_string().unwrap())
                .collect();
            names.sort();
            names
        };

        let missing = dir.path().join("missing.txt");
        copy_to_other_drive(&missing, target.join("b.txt"))
            .await
            .unwrap_err();
        assert_eq!(names(), ["a.txt", "a.txt.part"]);

        copy_to_other_drive(&dir.path().join("a.txt"), target.join("a.txt"))
            .await
            .unwrap();
        assert_eq!(names(), ["a (1).txt", "a.txt", "a.txt.part"]);
        let text = |name: &str| std::fs::read_to_string(target.join(name)).unwrap();
        assert_eq!(text("a (1).txt"), "new");
        assert_eq!(
            (text("a.txt"), text("a.txt.part")),
            ("old".into(), "p".into())
        );

        let long = format!("{}.txt", "n".repeat(251));
        let source = dir.path().join(&long);
        std::fs::write(&source, "long").unwrap();
        let writable = std::fs::metadata(&source).unwrap().permissions();
        let mut read_only = writable.clone();
        read_only.set_readonly(true);
        std::fs::set_permissions(&source, read_only).unwrap();
        copy_to_other_drive(&source, target.join(&long))
            .await
            .unwrap();
        assert_eq!(text(&long), "long");
        for file in [source, target.join(&long)] {
            std::fs::set_permissions(file, writable.clone()).unwrap();
        }
    }

    enum Reply {
        Done,
        DoneAfterCancel,
        Transient,
        Fatal,
        Hang,
    }

    struct ScriptedSink {
        script: StdMutex<VecDeque<Reply>>,
        calls: AtomicUsize,
    }

    impl ScriptedSink {
        fn calls(&self) -> usize {
            self.calls.load(Ordering::SeqCst)
        }
    }

    impl UploadSink for ScriptedSink {
        fn upload<'a>(
            &'a self,
            file: &'a UploadFile,
            ctl: &'a UploadControl,
        ) -> crate::engine::upload::sink::UploadFuture<'a> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                let reply = self.script.lock().unwrap().pop_front();
                match reply {
                    Some(Reply::Done) => Ok(format!("scripted://{}", file.remote_relative)),
                    Some(Reply::DoneAfterCancel) => {
                        ctl.cancel.cancel();
                        Ok(format!("scripted://{}", file.remote_relative))
                    }
                    Some(Reply::Transient) => Err(UploadError::transient("connection reset")),
                    Some(Reply::Fatal) => Err(UploadError::fatal("permission denied")),
                    Some(Reply::Hang) => {
                        ctl.cancel.cancelled().await;
                        Err(UploadError::fatal("cancelled"))
                    }
                    None => Err(UploadError::fatal("unscripted upload")),
                }
            })
        }

        fn test<'a>(&'a self) -> crate::engine::upload::sink::TestFuture<'a> {
            Box::pin(async { Ok(()) })
        }
    }

    struct JobHarness {
        dir: TempDir,
        mgr: Arc<UploadSinkManager>,
        sink: Arc<ScriptedSink>,
        sink_id: String,
    }

    impl JobHarness {
        async fn new(post_action: PostUploadAction, script: Vec<Reply>) -> Self {
            let UploadTestCtx { _dir: dir, mgr } = test_manager();
            let mgr = Arc::new(mgr);
            let record = mgr
                .add_sink(UploadSinkRecord {
                    id: String::new(),
                    label: "Scripted".into(),
                    config: ftp_config(),
                    post_action,
                    move_target: Some(dir.path().join("moved")),
                    created_at: 0,
                    last_used_at: None,
                })
                .await
                .unwrap();
            let sink = Arc::new(ScriptedSink {
                script: StdMutex::new(script.into()),
                calls: AtomicUsize::new(0),
            });
            let runtime: BoxedSink = sink.clone();
            mgr.sink_runtimes
                .lock()
                .unwrap()
                .insert(record.id.clone(), runtime);
            Self {
                dir,
                mgr,
                sink,
                sink_id: record.id,
            }
        }

        async fn limit_to_one(&self) {
            self.mgr.store.write().await.max_concurrency = 1;
            *self.mgr.semaphore.write().await = Arc::new(Semaphore::new(1));
        }

        fn local(&self, name: &str) -> PathBuf {
            self.dir.path().join(name)
        }

        async fn enqueue(&self, name: &str) -> String {
            let path = self.local(name);
            std::fs::write(&path, b"payload").unwrap();
            self.mgr
                .enqueue_for_file(
                    name,
                    path,
                    format!("show/{name}"),
                    None,
                    "http",
                    Some(self.sink_id.clone()),
                    false,
                )
                .await;
            self.mgr
                .list_jobs()
                .await
                .into_iter()
                .find(|j| j.gid == name)
                .expect("job was not queued")
                .id
        }

        async fn job(&self, id: &str) -> UploadJob {
            self.mgr
                .list_jobs()
                .await
                .into_iter()
                .find(|j| j.id == id)
                .expect("job disappeared")
        }

        async fn finished(&self, id: &str) -> UploadJob {
            tokio::time::timeout(Duration::from_secs(600), async {
                loop {
                    let job = self.job(id).await;
                    if !matches!(job.status, JobStatus::Queued | JobStatus::Active) {
                        return job;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("job never finished")
        }

        async fn wait_for_calls(&self, n: usize) {
            tokio::time::timeout(Duration::from_secs(600), async {
                while self.sink.calls() < n {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("sink was never called");
        }

        async fn free_permits(&self) -> usize {
            self.mgr.semaphore.read().await.available_permits()
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_transient_error_is_retried_until_the_upload_succeeds() {
        let h = JobHarness::new(PostUploadAction::Keep, vec![Reply::Transient, Reply::Done]).await;
        let id = h.enqueue("ep01.mkv").await;

        let job = h.finished(&id).await;
        assert_eq!(job.status, JobStatus::Complete);
        assert_eq!(job.error, None);
        assert_eq!(job.uploaded, job.size);
        assert_eq!(h.sink.calls(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn transient_errors_fail_the_job_after_the_last_attempt() {
        let h = JobHarness::new(
            PostUploadAction::Trash,
            (0..MAX_UPLOAD_ATTEMPTS).map(|_| Reply::Transient).collect(),
        )
        .await;
        let started = tokio::time::Instant::now();
        let id = h.enqueue("ep01.mkv").await;

        let job = h.finished(&id).await;
        assert_eq!(job.status, JobStatus::Failed);
        assert_eq!(job.error.as_deref(), Some("connection reset"));
        assert_eq!(h.sink.calls(), MAX_UPLOAD_ATTEMPTS as usize);
        let waited: Duration = (1..MAX_UPLOAD_ATTEMPTS).map(upload_retry_delay).sum();
        assert!(started.elapsed() >= waited);
        assert!(h.local("ep01.mkv").exists());
    }

    #[tokio::test(start_paused = true)]
    async fn a_fatal_error_fails_the_job_without_a_retry() {
        let h = JobHarness::new(PostUploadAction::Trash, vec![Reply::Fatal, Reply::Done]).await;
        let id = h.enqueue("ep01.mkv").await;

        let job = h.finished(&id).await;
        assert_eq!(job.status, JobStatus::Failed);
        assert_eq!(job.error.as_deref(), Some("permission denied"));
        assert_eq!(h.sink.calls(), 1);
        assert!(h.local("ep01.mkv").exists());
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_a_running_upload_frees_its_permit() {
        let h = JobHarness::new(PostUploadAction::Trash, vec![Reply::Hang, Reply::Done]).await;
        h.limit_to_one().await;
        let first = h.enqueue("ep01.mkv").await;
        h.wait_for_calls(1).await;
        assert_eq!(h.job(&first).await.status, JobStatus::Active);
        assert_eq!(h.free_permits().await, 0);

        h.mgr.cancel_job(&first).await.unwrap();
        assert_eq!(h.finished(&first).await.status, JobStatus::Cancelled);
        assert_eq!(h.free_permits().await, 1);
        assert!(h.local("ep01.mkv").exists());

        let second = h.enqueue("ep02.mkv").await;
        assert_eq!(h.finished(&second).await.status, JobStatus::Complete);
        assert_eq!(h.sink.calls(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_a_job_that_waits_for_a_permit_never_calls_the_sink() {
        let h = JobHarness::new(PostUploadAction::Trash, vec![Reply::Hang]).await;
        h.limit_to_one().await;
        let first = h.enqueue("ep01.mkv").await;
        h.wait_for_calls(1).await;

        let second = h.enqueue("ep02.mkv").await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(h.job(&second).await.status, JobStatus::Queued);

        h.mgr.cancel_job(&second).await.unwrap();
        assert_eq!(h.finished(&second).await.status, JobStatus::Cancelled);
        assert_eq!(h.sink.calls(), 1);
        assert!(h.local("ep02.mkv").exists());
        assert_eq!(h.job(&first).await.status, JobStatus::Active);

        h.mgr.cancel_job(&first).await.unwrap();
        assert_eq!(h.finished(&first).await.status, JobStatus::Cancelled);
        assert_eq!(h.free_permits().await, 1);
    }

    #[tokio::test(start_paused = true)]
    async fn trash_post_action_deletes_the_file_only_after_a_successful_upload() {
        let h = JobHarness::new(PostUploadAction::Trash, vec![Reply::Fatal, Reply::Done]).await;
        let failed = h.enqueue("ep01.mkv").await;
        assert_eq!(h.finished(&failed).await.status, JobStatus::Failed);
        assert!(h.local("ep01.mkv").exists());

        let done = h.enqueue("ep02.mkv").await;
        assert_eq!(h.finished(&done).await.status, JobStatus::Complete);
        assert!(!h.local("ep02.mkv").exists());
    }

    #[tokio::test(start_paused = true)]
    async fn move_post_action_moves_the_file_only_after_a_successful_upload() {
        let h = JobHarness::new(PostUploadAction::Move, vec![Reply::Fatal, Reply::Done]).await;
        let failed = h.enqueue("ep01.mkv").await;
        assert_eq!(h.finished(&failed).await.status, JobStatus::Failed);
        assert!(h.local("ep01.mkv").exists());
        assert!(!h.local("moved/show/ep01.mkv").exists());

        let done = h.enqueue("ep02.mkv").await;
        assert_eq!(h.finished(&done).await.status, JobStatus::Complete);
        assert!(!h.local("ep02.mkv").exists());
        assert_eq!(
            std::fs::read(h.local("moved/show/ep02.mkv")).unwrap(),
            b"payload"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_as_upload_finishes_skips_post_action_and_marks_cancelled() {
        for action in [PostUploadAction::Trash, PostUploadAction::Move] {
            let h = JobHarness::new(action, vec![Reply::DoneAfterCancel]).await;
            let id = h.enqueue("ep01.mkv").await;
            let job = h.finished(&id).await;
            assert_eq!(job.status, JobStatus::Cancelled);
            assert!(h.local("ep01.mkv").exists());
            assert!(!h.local("moved/show/ep01.mkv").exists());
        }
    }

    #[tokio::test]
    async fn concurrent_cross_drive_copies_to_same_name_keep_every_file() {
        let dir = TempDir::new().unwrap();
        let target = dir.path().join("out");
        std::fs::create_dir(&target).unwrap();

        let count = 8usize;
        let mut tasks = Vec::new();
        for i in 0..count {
            let src = dir.path().join(format!("src_{i}.txt"));
            std::fs::write(&src, format!("payload-{i}")).unwrap();
            let dst = target.join("shared.txt");
            tasks.push(tokio::spawn(
                async move { copy_to_other_drive(&src, dst).await },
            ));
        }
        for task in tasks {
            task.await.unwrap().unwrap();
        }

        let mut contents = Vec::new();
        for entry in std::fs::read_dir(&target).unwrap() {
            let entry = entry.unwrap();
            let name = entry.file_name().into_string().unwrap();
            assert!(!name.ends_with(PART_SUFFIX), "leftover staging file {name}");
            contents.push(std::fs::read_to_string(entry.path()).unwrap());
        }
        contents.sort();
        let expected: Vec<String> = (0..count).map(|i| format!("payload-{i}")).collect();
        assert_eq!(contents, expected);
    }

    #[test]
    fn remove_file_clearing_readonly_deletes_readonly_file() {
        let dir = TempDir::new().unwrap();
        let file = dir.path().join("readonly.part");
        std::fs::write(&file, b"data").unwrap();
        let mut perms = std::fs::metadata(&file).unwrap().permissions();
        perms.set_readonly(true);
        std::fs::set_permissions(&file, perms).unwrap();

        remove_file_clearing_readonly(&file);
        assert!(!file.exists());
    }
}
