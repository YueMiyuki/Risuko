use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use risuko_engine::config::ConfigManager;
use risuko_engine::engine;
use risuko_engine::engine::options::{json_bool, json_u64, EngineOptions};
use risuko_engine::engine::rpc::ALLOW_ORIGIN_ALL_KEY;
use serde_json::{json, Map, Value};

use super::sync::mark_dirty_keys;
use super::{RisukoCore, AUTO_SYNC_TRACKER_INTERVAL_MS, LEGACY_SESSION_FILENAME};
use crate::cloud_auth::normalize_sync_server_url;
use crate::config_keys::{is_startup_only_key, is_system_key, is_user_key};
use crate::i18n::I18n;
use crate::policies::CoreEvent;
use crate::preferences::{
    merge_tracker_lists, p2p_profile_value, prepare_preference_patch, record_history_directory,
    remove_history_directory, LIVE_TASK_OPTION_KEYS, MAX_HISTORY_DIRECTORIES,
    P2P_RUNTIME_OPTION_KEYS,
};
use crate::settings::{self, Refused, Setting, SettingsSection};
use crate::usenet_ops::{self};
use crate::utils::speed_limit::{effective_global_speed_options, EngineMode};
use crate::{slsk_ops, upload_ops};

impl RisukoCore {
    pub async fn factory_reset(self: &Arc<Self>) -> Result<(), String> {
        let _turn = self.engine_changes.lock().await;
        let usenet_ids: Vec<String> = self
            .config
            .lock()
            .ok()
            .and_then(|cfg| {
                cfg.get_user_config()
                    .get("usenet-profiles")
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|p| p.get("id").and_then(Value::as_str).map(str::to_string))
                            .collect()
                    })
            })
            .unwrap_or_default();

        if let Err(err) = self.stop_engine().await {
            tokio::time::sleep(Duration::from_millis(500)).await;
            let _ = self.start_engine_locked().await;
            return Err(err);
        }
        {
            let mut cfg = self.config.lock().map_err(|e| e.to_string())?;
            cfg.reset().map_err(|e| e.to_string())?;
        }
        let _ = std::fs::remove_file(self.paths.config_dir.join(engine::SESSION_FILENAME));
        let _ = std::fs::remove_file(self.paths.config_dir.join(LEGACY_SESSION_FILENAME));
        let _ = std::fs::remove_dir_all(self.paths.config_dir.join("usenet-manifests"));
        let _ = std::fs::remove_file(self.paths.config_dir.join("cookies.json"));
        let _ = std::fs::remove_file(self.paths.config_dir.join("pending-login.json"));
        let _ = std::fs::remove_file(engine::usenet_credential_fallback_path(
            &self.paths.config_dir,
        ));
        if !usenet_ids.is_empty() {
            let config_dir = self.paths.config_dir.clone();
            let vault = self.vault.clone();
            let _ = tokio::task::spawn_blocking(move || {
                for id in usenet_ids {
                    let _ = usenet_ops::remove_credentials(&config_dir, &vault, &id);
                }
            })
            .await;
        }
        for sink in self.upload_sinks.list_sinks().await {
            let _ = upload_ops::remove_sink(&self.upload_sinks, &self.vault, &sink.id).await;
        }
        let slsk_password = {
            let config_dir = self.paths.config_dir.clone();
            let vault = self.vault.clone();
            tokio::task::spawn_blocking(move || slsk_ops::clear_password(&config_dir, &vault))
                .await
                .map_err(|error| error.to_string())
                .and_then(|cleared| cleared)
        };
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

    pub async fn save_preference(
        self: &Arc<Self>,
        patch: Value,
        skip_sync: bool,
    ) -> Result<bool, String> {
        let prepared = prepare_preference_patch(patch)?;
        let Some(obj) = prepared.as_object() else {
            return Ok(false);
        };

        let mut user_updates = Map::new();
        let mut system_updates = Map::new();
        for (k, v) in obj {
            if is_user_key(k) {
                user_updates.insert(k.clone(), v.clone());
            } else if is_system_key(k) {
                system_updates.insert(k.clone(), v.clone());
            }
        }
        if let Some(proxy) = user_updates.get("proxy").cloned() {
            user_updates.insert(
                "proxy".into(),
                risuko_engine::config::normalize_proxy_config(&proxy),
            );
        }

        // Without this, a save could report success while an engine started from older settings is still coming up
        let _turn = self.engine_changes.lock().await;
        let (
            prev_sys,
            prev_usr,
            needs_restart,
            p2p_changed,
            locale_changed,
            server_url_changed,
            token_changed,
        ) = {
            let mut cfg = self.config.lock().map_err(|e| e.to_string())?;
            let prev_sys = cfg.get_system_config().clone();
            let prev_usr = cfg.get_user_config().clone();
            if user_updates.contains_key("rpc-host") || system_updates.contains_key("rpc-secret") {
                let effective_host = user_updates
                    .get("rpc-host")
                    .or_else(|| prev_usr.get("rpc-host"))
                    .and_then(Value::as_str)
                    .unwrap_or("127.0.0.1");
                let effective_secret = system_updates
                    .get("rpc-secret")
                    .or_else(|| prev_sys.get("rpc-secret"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                if !risuko_engine::engine::rpc::is_loopback_host(effective_host)
                    && effective_secret.trim().is_empty()
                {
                    return Err(
                        "rpc-secret must be non-empty when rpc-host is not a loopback address"
                            .to_string(),
                    );
                }
            }
            let prev_p2p = p2p_profile_value(&prev_sys, &prev_usr);

            let server_url_changed = if user_updates.contains_key("cloud-sync-server-url") {
                let prev_url = normalize_sync_server_url(
                    prev_usr
                        .get("cloud-sync-server-url")
                        .and_then(Value::as_str),
                );
                let next_url = normalize_sync_server_url(
                    user_updates
                        .get("cloud-sync-server-url")
                        .and_then(Value::as_str),
                );
                if prev_url != next_url {
                    user_updates.insert("cloud-sync-token".into(), Value::Null);
                    user_updates.insert("cloud-sync-category-timestamps".into(), json!({}));
                    user_updates.insert("cloud-sync-category-revs".into(), json!({}));
                    user_updates.insert("cloud-sync-dirty-keys".into(), json!({}));
                    user_updates.insert("cloud-sync-last-at".into(), json!(0));
                    Some(next_url)
                } else {
                    None
                }
            } else {
                None
            };

            if !skip_sync {
                mark_dirty_keys(&mut user_updates, &prev_usr, &system_updates);
            }
            if !system_updates.is_empty() {
                cfg.set_system_config_map(&system_updates)?;
            }
            if !user_updates.is_empty() {
                if let Err(e) = cfg.set_user_config_map(&user_updates) {
                    if !system_updates.is_empty() {
                        let _ = cfg.replace_config_maps(&prev_sys, &prev_usr);
                    }
                    return Err(e);
                }
            }
            let needs_restart = system_updates.keys().any(|k| {
                is_startup_only_key(k)
                    && !config_values_equal(prev_sys.get(k), cfg.get_system_config().get(k))
            }) || user_updates.keys().any(|k| {
                is_startup_only_key(k)
                    && !config_values_equal(prev_usr.get(k), cfg.get_user_config().get(k))
            });
            let p2p_changed =
                prev_p2p != p2p_profile_value(cfg.get_system_config(), cfg.get_user_config());
            let locale_changed = user_updates
                .get("locale")
                .and_then(Value::as_str)
                .map(str::to_string);
            let token_changed = user_updates.get("cloud-sync-token").cloned();
            (
                prev_sys,
                prev_usr,
                needs_restart,
                p2p_changed,
                locale_changed,
                server_url_changed,
                token_changed,
            )
        };

        if server_url_changed.is_some() {
            self.reset_sync_state();
            if self.auth.token().is_some() {
                self.auth.logout().await;
            }
        }

        if p2p_changed {
            let reload_cfg =
                ConfigManager::with_dir(self.paths.config_dir.clone()).map_err(|e| e.to_string());
            let reload_res = match reload_cfg {
                Ok(reload_cfg) => engine::reload_p2p_profile(&reload_cfg)
                    .await
                    .map_err(|e| e.to_string()),
                Err(e) => Err(e),
            };
            if let Err(e) = reload_res {
                if let Ok(mut cfg) = self.config.lock() {
                    let _ = cfg.replace_config_maps(&prev_sys, &prev_usr);
                }
                if let Some(mgr) = engine::get_manager().await {
                    let restore_opts = EngineOptions::from_config(&prev_sys, &prev_usr).global;
                    if !restore_opts.is_empty() {
                        mgr.change_global_option(restore_opts).await;
                    }
                }
                return Err(e);
            }
        }

        let mut live_global_updates = system_updates.clone();
        for key in P2P_RUNTIME_OPTION_KEYS {
            live_global_updates.remove(*key);
        }
        for key in [
            "task-routing-rules",
            "file-category-dirs",
            "usenet-profiles",
            "usenet-archive-limits",
            "usenet-cleanup-mode",
            "enable-seeding",
            "keep-seeding",
            "m3u8-output-format",
        ] {
            if let Some(val) = user_updates.get(key) {
                live_global_updates.insert(key.to_string(), val.clone());
            }
        }

        if needs_restart {
            if let Err(e) = self.restart_engine_locked().await {
                if let Ok(mut cfg) = self.config.lock() {
                    let restored = keep_websites_out(prev_sys, cfg.get_system_config());
                    let _ = cfg.replace_config_maps(&restored, &prev_usr);
                }
                let _ = self.restart_engine_locked().await;
                return Err(e);
            }
        } else if !live_global_updates.is_empty() {
            if let Some(mgr) = engine::get_manager().await {
                mgr.change_global_option(live_global_updates).await;
                let mut live_task_opts = Map::new();
                for key in LIVE_TASK_OPTION_KEYS {
                    if let Some(val) = system_updates.get(*key) {
                        live_task_opts.insert((*key).to_string(), val.clone());
                    }
                }
                if !live_task_opts.is_empty() {
                    for gid in mgr.active_gids().await {
                        let _ = mgr.change_option(&gid, live_task_opts.clone()).await;
                    }
                }
            }
        }

        if let Some(locale) = locale_changed {
            if let Ok(mut guard) = self.i18n.lock() {
                *guard = I18n::new(&locale);
            }
        }
        if user_updates.get("auto-retry").and_then(json_bool) == Some(false) {
            self.policies.forget_all_retries();
        }
        let changes_policies = |key: &str| user_updates.contains_key(key);
        if ["auto-retry", "prevent-sleep-while-downloading"]
            .into_iter()
            .any(changes_policies)
        {
            self.policies.refresh();
        }
        let mut emit_auth_changed = false;
        if let Some(url) = server_url_changed {
            self.auth.set_server_url(Some(&url));
            emit_auth_changed = true;
        }
        if let Some(tok) = token_changed {
            self.auth.set_token(tok.as_str().map(str::to_string));
        }
        if emit_auth_changed {
            self.policies.tell(CoreEvent::AuthChanged);
        }
        self.policies.tell(CoreEvent::PreferencesChanged);

        if user_updates.contains_key("engine-mode")
            || system_updates.contains_key("max-overall-download-limit")
            || system_updates.contains_key("max-overall-upload-limit")
            || system_updates.contains_key("bt-upload-rate-limit")
        {
            self.apply_engine_mode().await?;
        }

        if !skip_sync && self.is_auto_sync_enabled() {
            let changed_keys: Vec<String> = user_updates
                .keys()
                .chain(system_updates.keys())
                .cloned()
                .collect();
            self.schedule_auto_sync_for_keys(&changed_keys);
        }

        Ok(needs_restart)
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

    pub async fn record_history_directory(self: &Arc<Self>, dir: &str) -> Result<(), String> {
        let trimmed = dir.trim();
        if trimmed.is_empty() {
            return Ok(());
        }
        let favs = self.string_list_user_pref("favorite-directories");
        if favs.iter().any(|d| d == trimmed) {
            return Ok(());
        }
        let mut hist = self.string_list_user_pref("history-directories");
        let before = hist.clone();
        record_history_directory(&mut hist, trimmed);
        if hist == before {
            return Ok(());
        }
        self.save_preference(json!({ "history-directories": hist }), false)
            .await?;
        Ok(())
    }

    pub async fn remove_history_directory(self: &Arc<Self>, dir: &str) -> Result<(), String> {
        let mut hist = self.string_list_user_pref("history-directories");
        let mut favs = self.string_list_user_pref("favorite-directories");
        remove_history_directory(&mut hist, dir);
        remove_history_directory(&mut favs, dir);
        self.save_preference(
            json!({
                "history-directories": hist,
                "favorite-directories": favs,
            }),
            false,
        )
        .await?;
        Ok(())
    }

    pub async fn toggle_favorite_directory(self: &Arc<Self>, dir: &str) -> Result<bool, String> {
        let trimmed = dir.trim();
        if trimmed.is_empty() {
            return Ok(false);
        }
        let mut hist = self.string_list_user_pref("history-directories");
        let mut favs = self.string_list_user_pref("favorite-directories");
        let added = if let Some(pos) = favs.iter().position(|d| d == trimmed) {
            favs.remove(pos);
            record_history_directory(&mut hist, trimmed);
            false
        } else {
            if favs.len() >= MAX_HISTORY_DIRECTORIES {
                return Ok(false);
            }
            favs.insert(0, trimmed.to_string());
            favs.truncate(MAX_HISTORY_DIRECTORIES);
            remove_history_directory(&mut hist, trimmed);
            true
        };
        self.save_preference(
            json!({
                "history-directories": hist,
                "favorite-directories": favs,
            }),
            false,
        )
        .await?;
        Ok(added)
    }

    fn string_list_user_pref(&self, key: &str) -> Vec<String> {
        self.config
            .lock()
            .ok()
            .and_then(|c| {
                c.get_user_config()
                    .get(key)
                    .and_then(Value::as_array)
                    .map(|arr| {
                        arr.iter()
                            .filter_map(Value::as_str)
                            .map(str::to_string)
                            .collect()
                    })
            })
            .unwrap_or_default()
    }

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
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        self.save_preference(
            json!({
                "bt-tracker": merged,
                "last-sync-tracker-time": now_ms,
            }),
            false,
        )
        .await?;
        Ok(merged)
    }

    pub async fn auto_sync_trackers_if_due(self: &Arc<Self>) -> Result<bool, String> {
        let (enabled, last_ms, sources) = {
            let cfg = self.config.lock().map_err(|e| e.to_string())?;
            let u = cfg.get_user_config();
            let en = u
                .get("auto-sync-tracker")
                .and_then(json_bool)
                .unwrap_or(true);
            let last = u
                .get("last-sync-tracker-time")
                .and_then(json_u64)
                .unwrap_or(0);
            let srcs: Vec<String> = u
                .get("tracker-source")
                .and_then(Value::as_array)
                .map(|arr| {
                    arr.iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            (en, last, srcs)
        };
        if !enabled || sources.is_empty() {
            return Ok(false);
        }
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        if last_ms > 0 && now_ms.saturating_sub(last_ms) < AUTO_SYNC_TRACKER_INTERVAL_MS {
            return Ok(false);
        }
        self.sync_trackers(sources).await?;
        Ok(true)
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
}

// Undoing a failed save must not reopen RPC access the user just closed
fn keep_websites_out(
    mut previous: Map<String, Value>,
    current: &Map<String, Value>,
) -> Map<String, Value> {
    let open = |system: &Map<String, Value>| {
        let secret = system.get("rpc-secret").and_then(Value::as_str);
        let allowed = system.get(ALLOW_ORIGIN_ALL_KEY).and_then(json_bool);
        allowed.unwrap_or(false) && secret.unwrap_or("").is_empty()
    };
    if open(&previous) && !open(current) {
        previous.insert(ALLOW_ORIGIN_ALL_KEY.into(), json!(false));
    }
    previous
}

fn config_values_equal(a: Option<&Value>, b: Option<&Value>) -> bool {
    if a == b {
        return true;
    }
    match (a, b) {
        (None, Some(Value::Object(m))) | (Some(Value::Object(m)), None) if m.is_empty() => true,
        (Some(va), Some(vb)) => {
            let parse_i64 = |v: &Value| {
                v.as_i64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<i64>().ok()))
            };
            if let (Some(na), Some(nb)) = (parse_i64(va), parse_i64(vb)) {
                return na == nb;
            }
            let parse_u64 = |v: &Value| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
            };
            if let (Some(na), Some(nb)) = (parse_u64(va), parse_u64(vb)) {
                return na == nb;
            }
            let parse_bool = |v: &Value| risuko_engine::engine::options::json_bool(v);
            if let (Some(ba), Some(bb)) = (parse_bool(va), parse_bool(vb)) {
                return ba == bb;
            }
            va == vb
        }
        _ => false,
    }
}

#[cfg(test)]
mod tests;
