use std::sync::Arc;
use std::time::Duration;

use risuko_engine::engine;
use serde_json::Value;

use super::super::LEGACY_SESSION_FILENAME;
use super::RisukoCore;
use crate::i18n::I18n;
use crate::policies::CoreEvent;
use crate::{slsk_ops, upload_ops, usenet_ops};

impl RisukoCore {
    pub async fn factory_reset(self: &Arc<Self>) -> Result<(), String> {
        let _turn = self.engine_changes.lock().await;
        // A sync on its way must not bring the old settings back
        self.reset_sync_state();
        let usenet_ids = self.usenet_profile_ids();

        if let Err(err) = self.stop_engine().await {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let _ = self.start_engine_locked().await;
            return Err(err);
        }
        {
            let mut cfg = self.config.lock().map_err(|e| e.to_string())?;
            cfg.reset().map_err(|e| e.to_string())?;
        }
        self.remove_engine_files();
        let slsk_password = self.remove_saved_logins(usenet_ids).await;
        self.policies.scripts.forget_answers();
        let _ = self.stats.clear().await;
        self.auth.set_server_url(None);
        self.auth.clear_local();
        self.policies.tell(CoreEvent::AuthChanged);
        if let Ok(mut i18n) = self.i18n.lock() {
            *i18n = I18n::new("auto");
        }
        self.start_engine_locked().await?;
        slsk_password.map_err(|error| {
            format!(
                "Settings were reset, but not the saved Soulseek password: {error}. Restart Risuko"
            )
        })
    }

    fn usenet_profile_ids(&self) -> Vec<String> {
        let Ok(cfg) = self.config.lock() else {
            return Vec::new();
        };
        cfg.get_user_config()
            .get("usenet-profiles")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|profile| profile.get("id")?.as_str())
            .map(str::to_string)
            .collect()
    }

    fn remove_engine_files(&self) {
        let dir = &self.paths.config_dir;
        for name in [
            engine::SESSION_FILENAME,
            LEGACY_SESSION_FILENAME,
            "cookies.json",
            "pending-login.json",
        ] {
            let _ = std::fs::remove_file(dir.join(name));
        }
        let _ = std::fs::remove_file(engine::usenet_credential_fallback_path(dir));
        let _ = std::fs::remove_dir_all(dir.join("usenet-manifests"));
    }

    // Only a Soulseek password that stays behind is worth telling the user about
    async fn remove_saved_logins(&self, usenet_ids: Vec<String>) -> Result<(), String> {
        let config_dir = self.paths.config_dir.clone();
        let vault = self.vault.clone();
        let cleared = tokio::task::spawn_blocking(move || {
            for id in usenet_ids {
                let _ = usenet_ops::remove_credentials(&config_dir, &vault, &id);
            }
            slsk_ops::clear_password(&config_dir, &vault)
        });
        for sink in self.upload_sinks.list_sinks().await {
            let _ = upload_ops::remove_sink(&self.upload_sinks, &self.vault, &sink.id).await;
        }
        cleared
            .await
            .map_err(|error| error.to_string())
            .and_then(|cleared| cleared)
    }
}
