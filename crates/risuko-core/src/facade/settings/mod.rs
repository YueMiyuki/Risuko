mod folders;
mod reset;
mod save;
mod trackers;

use std::sync::Arc;

use risuko_engine::engine;
use serde_json::{json, Value};

use super::RisukoCore;
use crate::settings::{self, Refused, Setting, SettingsSection};
use crate::utils::speed_limit::{effective_global_speed_options, EngineMode};

impl RisukoCore {
    pub fn get_config(&self) -> Result<Value, String> {
        let cfg = self.config.lock().map_err(|e| e.to_string())?;
        let mut merged = cfg.get_merged_config();
        if let Some(map) = merged.as_object_mut() {
            map.insert(
                "app-log-path".into(),
                Value::String(self.log_dir.to_string_lossy().into_owned()),
            );
            map.insert(
                "vault-enabled".into(),
                Value::Bool(self.vault.enabled_if_ready().unwrap_or(false)),
            );
        }
        Ok(merged)
    }

    pub async fn apply_engine_mode(&self) -> Result<EngineMode, String> {
        let (mode, sys) = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            (
                EngineMode::from_config(cfg.get_user_config()),
                cfg.get_system_config().clone(),
            )
        };
        if let Some(mgr) = engine::get_manager().await {
            mgr.change_global_option(effective_global_speed_options(mode, &sys))
                .await;
        }
        Ok(mode)
    }

    pub async fn toggle_engine_mode(self: &Arc<Self>) -> Result<EngineMode, String> {
        let next = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            EngineMode::from_config(cfg.get_user_config()).toggled()
        };
        self.save_preference(json!({ "engine-mode": next.as_str() }), false)
            .await?;
        Ok(next)
    }

    pub fn settings(&self) -> Result<Vec<SettingsSection>, String> {
        Ok(settings::sections(&self.get_config()?))
    }

    pub fn search_settings(&self, query: &str) -> Vec<&'static str> {
        let hits = settings::search(query, &self.i18n());
        hits.into_iter().map(|setting| setting.key).collect()
    }

    pub async fn change_setting(self: &Arc<Self>, key: &str, text: &str) -> Result<(), String> {
        let setting = Setting::find(key).ok_or_else(|| format!("unknown setting {key}"))?;
        match setting.parse(text) {
            Ok(value) => {
                let patch = Value::Object(setting.patch(value));
                self.save_preference(patch, false).await.map(|_| ())
            }
            Err(Refused::Unreadable) => Ok(()),
            Err(Refused::Problem(key)) => Err(self.i18n().t(key)),
        }
    }

    fn string_list_user_pref(&self, key: &str) -> Vec<String> {
        let Ok(cfg) = self.config.lock() else {
            return Vec::new();
        };
        cfg.get_user_config()
            .get(key)
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect()
    }
}

#[cfg(test)]
mod tests;
