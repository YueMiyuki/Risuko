use std::sync::Arc;
use std::time::Duration;

use risuko_engine::engine::options::{json_bool, json_u64};
use serde_json::json;

use super::RisukoCore;
use crate::preferences::merge_tracker_lists;

const FIRST_LOOK: Duration = Duration::from_secs(30);
const LOOK_EVERY: Duration = Duration::from_secs(60 * 60);
const UPDATE_EVERY_MS: u64 = 12 * 60 * 60 * 1000;

impl RisukoCore {
    pub async fn sync_trackers(self: &Arc<Self>, urls: Vec<String>) -> Result<String, String> {
        let (user, system) = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            (
                cfg.get_user_config().clone(),
                cfg.get_system_config().clone(),
            )
        };
        let lists = self.tracker_cache.fetch(&user, &system, urls).await?;
        let merged = merge_tracker_lists(&lists);
        if merged.is_empty() {
            return Err("No tracker URLs found in sources".to_string());
        }
        let patch = json!({
            "bt-tracker": merged,
            "last-sync-tracker-time": risuko_util::now_ms(),
        });
        self.save_preference(patch, false).await?;
        Ok(merged)
    }

    pub(crate) fn keep_trackers_fresh(self: &Arc<Self>) {
        let core = Arc::downgrade(self);
        self.runtime().spawn(async move {
            let mut wait = FIRST_LOOK;
            loop {
                tokio::time::sleep(wait).await;
                let Some(core) = core.upgrade() else {
                    return;
                };
                if let Err(err) = core.update_trackers_if_due().await {
                    tracing::warn!("Automatic tracker update failed: {err}");
                }
                wait = LOOK_EVERY;
            }
        });
    }

    async fn update_trackers_if_due(self: &Arc<Self>) -> Result<(), String> {
        let (is_enabled, last_ms) = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            let user = cfg.get_user_config();
            let enabled = user.get("auto-sync-tracker").and_then(json_bool);
            let last = user.get("last-sync-tracker-time").and_then(json_u64);
            (enabled.unwrap_or(true), last.unwrap_or(0))
        };
        let sources = self.string_list_user_pref("tracker-source");
        let is_recent =
            last_ms > 0 && risuko_util::now_ms().saturating_sub(last_ms) < UPDATE_EVERY_MS;
        if !is_enabled || sources.is_empty() || is_recent {
            return Ok(());
        }
        self.sync_trackers(sources).await.map(|_| ())
    }
}
