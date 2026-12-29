use std::sync::Arc;
use std::time::Duration;

use risuko_engine::engine::options::json_bool;
use serde_json::Map;

use super::{lock, RisukoCore};
use crate::cloud_sync::{SyncMeta, STATS_CATEGORY};
use crate::config_keys::categories_for_key;

pub(super) const PUSH_DELAY: Duration = Duration::from_millis(500);
const RETRY_BASE: Duration = Duration::from_secs(30);
const RETRY_MAX: Duration = Duration::from_secs(10 * 60);

fn retry_delay(attempt: u32) -> Duration {
    let doublings = attempt.saturating_sub(1).min(10);
    RETRY_BASE.saturating_mul(1 << doublings).min(RETRY_MAX)
}

impl RisukoCore {
    pub(in crate::facade) fn is_cloud_sync_auto_pref(&self) -> bool {
        self.config.lock().is_ok_and(|config| {
            let auto = config.get_user_config().get("cloud-sync-auto");
            auto.and_then(json_bool).unwrap_or(false)
        })
    }

    pub fn is_auto_sync_enabled(&self) -> bool {
        self.is_cloud_sync_auto_pref() && self.auth.token().is_some()
    }

    pub(in crate::facade) fn mark_stats_changed_for_sync(self: &Arc<Self>) {
        if !self.is_auto_sync_enabled()
            || !self
                .selected_sync_categories()
                .iter()
                .any(|c| c == STATS_CATEGORY)
        {
            return;
        }
        if let Ok(mut config) = self.config.lock() {
            let mut meta = SyncMeta::read(config.get_user_config());
            meta.timestamps
                .insert(STATS_CATEGORY.to_string(), risuko_util::now_secs());
            let mut patch = Map::new();
            meta.write(&mut patch);
            let _ = config.set_user_config_map(&patch);
        }
        self.queue_auto_sync([STATS_CATEGORY.to_string()]);
    }

    pub(in crate::facade) fn schedule_auto_sync_for_keys(self: &Arc<Self>, keys: &[String]) {
        if !self.is_auto_sync_enabled() {
            return;
        }
        let selected = self.selected_sync_categories();
        let changed = keys.iter().flat_map(|key| categories_for_key(key));
        self.queue_auto_sync(changed.filter(|category| selected.contains(category)));
    }

    pub(super) fn queue_auto_sync(self: &Arc<Self>, categories: impl IntoIterator<Item = String>) {
        let mut categories = categories.into_iter().peekable();
        if categories.peek().is_none() {
            return;
        }
        lock(&self.sync.queue).pending.extend(categories);
        self.schedule_auto_sync_push(PUSH_DELAY);
    }

    // A newer change restarts the wait
    fn schedule_auto_sync_push(self: &Arc<Self>, mut delay: Duration) {
        let mut queue = lock(&self.sync.queue);
        if queue.pending.iter().all(|id| id == STATS_CATEGORY) {
            delay = delay.max(self.sync.server.stats_push_wait() + Duration::from_millis(1));
        }
        let core = Arc::clone(self);
        let timer = self.runtime().spawn(async move {
            tokio::time::sleep(delay).await;
            lock(&core.sync.queue).timer = None;
            core.push_pending().await;
        });
        if let Some(previous) = queue.timer.replace(timer) {
            previous.abort();
        }
    }

    fn push_what_is_still_pending(self: &Arc<Self>) {
        let is_empty = lock(&self.sync.queue).pending.is_empty();
        if !is_empty {
            self.schedule_auto_sync_push(PUSH_DELAY);
        }
    }

    async fn push_pending(self: &Arc<Self>) {
        let _turn = self.sync.turn.lock().await;
        if !self.is_auto_sync_enabled() {
            let mut queue = lock(&self.sync.queue);
            queue.pending.clear();
            queue.attempts = 0;
            return;
        }
        let generation = self.sync.generation();
        let due = {
            let mut queue = lock(&self.sync.queue);
            let mut due = std::mem::take(&mut queue.pending);
            if !self.sync.server.stats_push_wait().is_zero() {
                queue.pending.extend(due.take(STATS_CATEGORY));
            }
            due
        };
        let used_token = self.auth.token();
        let mut failed = Vec::new();
        let mut is_anything_sent = false;
        for category in due {
            if self.sync.check(generation).is_err() {
                return;
            }
            match self.push_category_alone(&category, generation).await {
                Ok(is_sent) => is_anything_sent |= is_sent,
                Err(err) => {
                    tracing::warn!("[sync] auto push {category} failed: {err}");
                    self.reconcile_auth_expiry(used_token.as_deref());
                    if self.auth.token().is_some() {
                        failed.push(category);
                    }
                }
            }
        }
        if self.sync.check(generation).is_err() {
            return;
        }
        if !failed.is_empty() {
            let attempt = {
                let mut queue = lock(&self.sync.queue);
                queue.pending.extend(failed);
                queue.attempts += 1;
                queue.attempts
            };
            self.schedule_auto_sync_push(retry_delay(attempt));
            return;
        }
        lock(&self.sync.queue).attempts = 0;
        self.push_what_is_still_pending();
        if is_anything_sent {
            let _ = self.record_last_sync(risuko_util::now_ms(), generation);
        }
    }
}
