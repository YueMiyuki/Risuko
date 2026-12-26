use std::sync::Arc;

use serde_json::{Map, Value};

use super::RisukoCore;
use crate::cloud_sync::{
    keep_local_sync_secrets, merge_usenet_category_for_apply, pick_declared_keys,
    sanitize_incoming_category, SyncMeta,
};
use crate::config_keys::all_sync_category_ids;
use crate::policies::CoreEvent;

pub(super) struct LocalCategory {
    pub timestamp: Option<u64>,
    pub rev: Option<u64>,
    pub dirty: Option<Vec<String>>,
    pub data: Map<String, Value>,
}

impl RisukoCore {
    pub(super) fn local_category(&self, category: &str) -> Result<LocalCategory, String> {
        let config = self.config.lock().map_err(|e| e.to_string())?;
        let mut meta = SyncMeta::read(config.get_user_config());
        let settings = config.get_merged_config();
        Ok(LocalCategory {
            timestamp: meta.timestamps.get(category).copied(),
            rev: meta.revs.get(category).copied(),
            dirty: meta.dirty.remove(category),
            data: settings
                .as_object()
                .map(|all| pick_declared_keys(category, all))
                .unwrap_or_default(),
        })
    }

    pub(super) fn persist_category_sync_meta(
        &self,
        category: &str,
        timestamp: Option<u64>,
        rev: Option<u64>,
        synced_dirty: &[String],
        generation: u64,
    ) -> Result<(), String> {
        let mut config = self.config.lock().map_err(|e| e.to_string())?;
        // Asked under the lock, so that a reset cannot slip in before the write
        self.sync.check(generation)?;
        let mut meta = SyncMeta::read(config.get_user_config());
        meta.settle(category, timestamp, rev, synced_dirty);
        let mut patch = Map::new();
        meta.write(&mut patch);
        config.set_user_config_map(&patch)
    }

    pub(super) fn record_last_sync(&self, at_ms: u64, generation: u64) -> Result<(), String> {
        let mut config = self.config.lock().map_err(|e| e.to_string())?;
        self.sync.check(generation)?;
        let patch = Map::from_iter([("cloud-sync-last-at".to_string(), at_ms.into())]);
        config.set_user_config_map(&patch)?;
        self.policies.tell(CoreEvent::PreferencesChanged);
        Ok(())
    }

    // Secrets and device paths never arrive, whatever the server sends
    pub(super) async fn apply_synced_category(
        self: &Arc<Self>,
        category: &str,
        local: &Map<String, Value>,
        incoming: &Map<String, Value>,
        dirty_keys: Option<&[String]>,
        generation: u64,
    ) -> Result<(), String> {
        let mut patch = sanitize_incoming_category(category, incoming);
        if matches!(category, "network" | "engine" | "tracker") {
            patch = keep_local_sync_secrets(category, local, &patch);
        }
        if category == "usenet" {
            patch = merge_usenet_category_for_apply(local, &patch, dirty_keys);
        }
        if patch.is_empty() {
            return Ok(());
        }
        self.save_synced_preference(Value::Object(patch), generation)
            .await
    }

    pub(super) fn selected_sync_categories(&self) -> Vec<String> {
        let known = all_sync_category_ids();
        let Ok(config) = self.config.lock() else {
            return Vec::new();
        };
        let selected = config.get_user_config().get("cloud-sync-categories");
        selected
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter_map(|id| known.iter().find(|known| *known == id).cloned())
            .collect()
    }
}
