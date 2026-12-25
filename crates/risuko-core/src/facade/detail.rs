use risuko_engine::engine;
use serde_json::{Map, Value};

use super::{RisukoCore, TaskDetailSnapshot};
use crate::utils::format::build_task_piece_grid;

impl RisukoCore {
    pub async fn task_detail(&self, gid: &str) -> Result<TaskDetailSnapshot, String> {
        self.task_detail_with_scopes(gid, true, true).await
    }

    pub async fn task_detail_with_scopes(
        &self,
        gid: &str,
        include_peers: bool,
        include_options: bool,
    ) -> Result<TaskDetailSnapshot, String> {
        let mgr = engine::get_manager().await.ok_or("Engine not running")?;
        let task = mgr.tell_status_detail(gid).await?;
        let peers = if include_peers {
            mgr.get_peers(gid)
                .await
                .as_array()
                .cloned()
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        let options = if include_options {
            mgr.get_option(gid)
                .await
                .unwrap_or(Value::Object(Map::new()))
        } else {
            Value::Object(Map::new())
        };
        let (download_history, upload_history) = self.policies.get_speed_history(gid);
        let default_split = self
            .config
            .lock()
            .ok()
            .and_then(|c| {
                c.get_system_config().get("split").and_then(|v| {
                    v.as_u64()
                        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
                })
            })
            .filter(|&v| v > 0)
            .unwrap_or(32) as usize;
        let task_split = options
            .get("split")
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
            })
            .filter(|&v| v > 0)
            .map(|v| v as usize)
            .unwrap_or(default_split);
        let piece_grid = build_task_piece_grid(&task, task_split);
        Ok(TaskDetailSnapshot {
            task,
            peers,
            options,
            download_history,
            upload_history,
            piece_grid,
        })
    }
}
