use std::collections::HashMap;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::config::{PostUploadAction, SinkConfig, UploadSinkRecord};
use super::queue::{Announcer, Queue};
use super::rules::{select_rule_sink, RuleInput, UploadRule};
use super::sink::Sink;
use crate::engine::util::now_secs;
use crate::traits::{keep_unreadable_copy, EventSink, StorageBackend};

const UPLOAD_STORE_KEY: &str = "upload-sinks";

#[derive(Serialize, Deserialize)]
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

impl Default for UploadStore {
    fn default() -> Self {
        Self {
            sinks: Vec::new(),
            rules: Vec::new(),
            default_sink_id: None,
            max_concurrency: default_concurrency(),
            secret_fallback: HashMap::new(),
        }
    }
}

fn default_concurrency() -> usize {
    2
}

impl UploadStore {
    fn sink(&self, id: &str) -> Option<&UploadSinkRecord> {
        self.sinks.iter().find(|sink| sink.id == id)
    }

    fn require_sink(&self, id: &str) -> Result<&UploadSinkRecord, String> {
        self.sink(id).ok_or_else(|| format!("unknown sink {id}"))
    }
}

pub struct UploadSinkManager {
    store: Mutex<UploadStore>,
    storage: Arc<dyn StorageBackend>,
    pub(super) queue: Mutex<Queue>,
    pub(super) announcer: Arc<Announcer>,
}

impl UploadSinkManager {
    pub fn new(storage: Arc<dyn StorageBackend>, event_sink: Arc<dyn EventSink>) -> Self {
        Self {
            store: Mutex::default(),
            storage,
            queue: Mutex::default(),
            announcer: Announcer::new(event_sink),
        }
    }

    pub fn load(&self) -> Result<(), String> {
        let Some(file) = self.storage.load(UPLOAD_STORE_KEY)? else {
            return Ok(());
        };
        let Some(data) = file.get("data") else {
            return Ok(());
        };
        let mut store = UploadStore::deserialize(data).map_err(|e| {
            keep_unreadable_copy(self.storage.as_ref(), UPLOAD_STORE_KEY, &file);
            format!("Failed to parse upload sinks: {e}")
        })?;
        store.max_concurrency = store.max_concurrency.clamp(1, 16);
        *self.store() = store;
        Ok(())
    }

    fn store(&self) -> MutexGuard<'_, UploadStore> {
        self.store.lock().unwrap_or_else(|e| e.into_inner())
    }

    // The lock is held while writing, so that an older state never lands last
    fn change<R>(
        &self,
        edit: impl FnOnce(&mut UploadStore) -> Result<R, String>,
    ) -> Result<R, String> {
        let mut store = self.store();
        let result = edit(&mut store)?;
        let data = serde_json::to_value(&*store)
            .map_err(|e| format!("Serialize upload sinks failed: {e}"))?;
        self.storage
            .save(UPLOAD_STORE_KEY, &json!({ "data": data }))?;
        Ok(result)
    }

    pub async fn get_sink_secret_fallback(&self, id: &str) -> Option<Value> {
        self.store().secret_fallback.get(id).cloned()
    }

    pub async fn put_sink_secret_fallback(&self, id: &str, secrets: &Value) -> Result<(), String> {
        self.change(|store| {
            store
                .secret_fallback
                .insert(id.to_string(), secrets.clone());
            Ok(())
        })
    }

    pub async fn remove_sink_secret_fallback(&self, id: &str) -> Result<(), String> {
        self.change(|store| {
            store.secret_fallback.remove(id);
            Ok(())
        })
    }

    pub async fn list_sinks(&self) -> Vec<UploadSinkRecord> {
        self.store().sinks.clone()
    }

    pub async fn list_rules(&self) -> Vec<UploadRule> {
        self.store().rules.clone()
    }

    pub async fn default_sink_id(&self) -> Option<String> {
        self.store().default_sink_id.clone()
    }

    pub async fn add_sink(&self, mut record: UploadSinkRecord) -> Result<UploadSinkRecord, String> {
        if record.id.is_empty() {
            record.id = new_id();
        }
        record.created_at = now_secs();
        Sink::new(&record.config)?;
        self.change(|store| {
            if store.sink(&record.id).is_some() {
                return Err(format!("sink id already exists: {}", record.id));
            }
            store.sinks.push(record.clone());
            store
                .default_sink_id
                .get_or_insert_with(|| record.id.clone());
            Ok(record)
        })
    }

    pub async fn update_sink(&self, mut record: UploadSinkRecord) -> Result<(), String> {
        self.change(|store| {
            let slot = store
                .sinks
                .iter_mut()
                .find(|sink| sink.id == record.id)
                .ok_or_else(|| format!("unknown sink {}", record.id))?;
            keep_blank_secrets(&mut record.config, &slot.config);
            Sink::new(&record.config)?;
            *slot = record;
            Ok(())
        })
    }

    pub async fn remove_sink(&self, id: &str) -> Result<(), String> {
        self.change(|store| {
            store.require_sink(id)?;
            store.sinks.retain(|sink| sink.id != id);
            store.rules.retain(|rule| rule.sink_id != id);
            if store.default_sink_id.as_deref() == Some(id) {
                store.default_sink_id = store.sinks.first().map(|sink| sink.id.clone());
            }
            store.secret_fallback.remove(id);
            Ok(())
        })
    }

    pub async fn set_default_sink(&self, id: Option<String>) -> Result<(), String> {
        self.change(|store| {
            if let Some(id) = &id {
                store.require_sink(id)?;
            }
            store.default_sink_id = id;
            Ok(())
        })
    }

    pub async fn add_rule(&self, mut rule: UploadRule) -> Result<UploadRule, String> {
        if rule.id.is_empty() {
            rule.id = new_id();
        }
        self.change(|store| {
            if store.sink(&rule.sink_id).is_none() {
                return Err(format!("rule references unknown sink {}", rule.sink_id));
            }
            if store.rules.iter().any(|other| other.id == rule.id) {
                return Err(format!("duplicate rule id {}", rule.id));
            }
            store.rules.push(rule.clone());
            Ok(rule)
        })
    }

    pub async fn update_rule(&self, rule: UploadRule) -> Result<(), String> {
        self.change(|store| {
            if store.sink(&rule.sink_id).is_none() {
                return Err(format!("rule references unknown sink {}", rule.sink_id));
            }
            let slot = store
                .rules
                .iter_mut()
                .find(|other| other.id == rule.id)
                .ok_or_else(|| format!("unknown rule {}", rule.id))?;
            *slot = rule;
            Ok(())
        })
    }

    pub async fn remove_rule(&self, id: &str) -> Result<(), String> {
        self.change(|store| {
            let before = store.rules.len();
            store.rules.retain(|rule| rule.id != id);
            if store.rules.len() == before {
                return Err(format!("unknown rule {id}"));
            }
            Ok(())
        })
    }

    pub async fn test_sink(&self, id: &str) -> Result<(), String> {
        let config = self.store().require_sink(id)?.config.clone();
        Sink::new(&config)?.test().await
    }

    pub(super) fn max_concurrency(&self) -> usize {
        self.store().max_concurrency
    }

    // The destination a file goes to, as it is to be used for this upload
    pub(super) fn destination_for(
        &self,
        path: &Path,
        size: u64,
        category: Option<&str>,
        task_kind: &str,
        keep_local: bool,
    ) -> Option<UploadSinkRecord> {
        let store = self.store();
        let input = RuleInput {
            file_path: path,
            size,
            category,
            task_kind,
        };
        let id = select_rule_sink(&store.rules, &input).or(store.default_sink_id.as_deref())?;
        let mut sink = store.sink(id)?.clone();
        // A torrent's files go on seeding
        if keep_local || task_kind == "torrent" {
            sink.post_action = PostUploadAction::Keep;
        }
        Some(sink)
    }

    // Edits since the upload was queued apply, and a removed destination is used as it was
    pub(super) fn current_config(&self, queued: &UploadSinkRecord) -> SinkConfig {
        let store = self.store();
        store
            .sink(&queued.id)
            .map_or_else(|| queued.config.clone(), |sink| sink.config.clone())
    }

    pub(super) fn mark_used(&self, id: &str) {
        let now = now_secs();
        let is_news = self
            .store()
            .sink(id)
            .is_some_and(|sink| sink.last_used_at != Some(now));
        if !is_news {
            return;
        }
        let saved = self.change(|store| {
            if let Some(sink) = store.sinks.iter_mut().find(|sink| sink.id == id) {
                sink.last_used_at = Some(now);
            }
            Ok(())
        });
        if let Err(e) = saved {
            tracing::warn!("upload: {e}");
        }
    }
}

fn new_id() -> String {
    risuko_util::format_uuid_v4(rand::random())
}

fn same_host(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

fn same_endpoint(a: &str, b: &str) -> bool {
    let parse = |value: &str| url::Url::parse(value.trim().trim_end_matches('/'));
    matches!((parse(a), parse(b)), (Ok(a), Ok(b)) if a == b)
}

// Whether a password saved for `a` may be sent to `b`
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

fn keep_blank_secrets(new: &mut SinkConfig, old: &SinkConfig) {
    if !same_sink_destination(new, old) {
        return;
    }
    let mut old = old.clone();
    for ((_, new), (_, old)) in new.secrets_mut().into_iter().zip(old.secrets_mut()) {
        if new.is_empty() {
            *new = std::mem::take(old);
        }
    }
}

#[cfg(test)]
mod tests;
