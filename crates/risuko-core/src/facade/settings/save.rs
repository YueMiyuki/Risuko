use std::sync::Arc;

use risuko_engine::config::keys::{scope_of, KeyScope};
use risuko_engine::config::{normalize_proxy_config, ConfigManager};
use risuko_engine::engine;
use risuko_engine::engine::options::{json_bool, EngineOptions};
use risuko_engine::engine::rpc::{is_loopback_host, ALLOW_ORIGIN_ALL_KEY};
use serde_json::{json, Map, Value};

use super::super::running_downloads;
use super::RisukoCore;
use crate::cloud_auth::normalize_sync_server_url;
use crate::cloud_sync::mark_dirty_keys;
use crate::config_keys::is_startup_only_key;
use crate::i18n::I18n;
use crate::policies::CoreEvent;
use crate::preferences::{
    doh_server, p2p_profile_value, prepare_preference_patch, resolve_doh_provider,
    LIVE_TASK_OPTION_KEYS, P2P_RUNTIME_OPTION_KEYS,
};

// User settings the running engine takes over as they are
const LIVE_USER_KEYS: &[&str] = &[
    "task-routing-rules",
    "file-category-dirs",
    "usenet-profiles",
    "usenet-archive-limits",
    "usenet-cleanup-mode",
    "enable-seeding",
    "keep-seeding",
    "m3u8-output-format",
    "media-format",
    "youtube-format",
];

struct Updates {
    user: Map<String, Value>,
    system: Map<String, Value>,
}

impl Updates {
    fn from_patch(patch: &Map<String, Value>) -> Self {
        let mut user = Map::new();
        let mut system = Map::new();
        for (key, value) in patch {
            match scope_of(key) {
                Some(KeyScope::User) => user.insert(key.clone(), value.clone()),
                Some(KeyScope::System) => system.insert(key.clone(), value.clone()),
                None => None,
            };
        }
        if let Some(proxy) = user.get_mut("proxy") {
            *proxy = normalize_proxy_config(proxy);
        }
        Self { user, system }
    }

    fn keys(&self) -> impl Iterator<Item = &String> {
        self.user.keys().chain(self.system.keys())
    }
}

// What storing the updates changed
struct Stored {
    previous_user: Map<String, Value>,
    previous_system: Map<String, Value>,
    needs_restart: bool,
    has_new_p2p_profile: bool,
    new_server_url: Option<String>,
}

impl RisukoCore {
    pub async fn save_preference(
        self: &Arc<Self>,
        patch: Value,
        skip_sync: bool,
    ) -> Result<bool, String> {
        self.apply_preference(patch, skip_sync, None).await
    }

    pub(in crate::facade) async fn save_synced_preference(
        self: &Arc<Self>,
        patch: Value,
        generation: u64,
    ) -> Result<(), String> {
        self.apply_preference(patch, true, Some(generation))
            .await
            .map(drop)
    }

    async fn apply_preference(
        self: &Arc<Self>,
        patch: Value,
        skip_sync: bool,
        sync_generation: Option<u64>,
    ) -> Result<bool, String> {
        let prepared = prepare_preference_patch(patch)?;
        let Some(patch) = prepared.as_object() else {
            return Ok(false);
        };
        let mut updates = Updates::from_patch(patch);

        // Without this, a save could report success while an engine started from older settings is still coming up
        let _turn = self.engine_changes.lock().await;
        if let Some(generation) = sync_generation {
            self.sync.check(generation)?;
        }
        let stored = self.store_updates(&mut updates, skip_sync)?;
        if stored.new_server_url.is_some() {
            self.reset_sync_state();
            if self.auth.token().is_some() {
                self.auth.logout().await;
            }
        }
        self.update_engine(&updates, &stored).await?;
        self.update_app(&updates, stored.new_server_url);

        let changes_speed = updates.user.contains_key("engine-mode")
            || [
                "max-overall-download-limit",
                "max-overall-upload-limit",
                "bt-upload-rate-limit",
            ]
            .iter()
            .any(|key| updates.system.contains_key(*key));
        if changes_speed {
            self.apply_engine_mode().await?;
        }
        if !skip_sync && self.is_auto_sync_enabled() {
            let changed: Vec<String> = updates.keys().cloned().collect();
            self.schedule_auto_sync_for_keys(&changed);
        }
        Ok(stored.needs_restart)
    }

    fn store_updates(&self, updates: &mut Updates, skip_sync: bool) -> Result<Stored, String> {
        let mut cfg = self.config.lock().map_err(|e| e.to_string())?;
        let previous_system = cfg.get_system_config().clone();
        let previous_user = cfg.get_user_config().clone();
        refuse_open_rpc_without_secret(updates, &previous_user, &previous_system)?;
        let previous_p2p = p2p_profile_value(&previous_system, &previous_user);
        let new_server_url = forget_old_server(updates, &previous_user);
        name_dns_server(updates, &previous_user, &previous_system);
        if !skip_sync {
            mark_dirty_keys(&mut updates.user, &previous_user, &updates.system);
        }

        if !updates.system.is_empty() {
            cfg.set_system_config_map(&updates.system)?;
        }
        if !updates.user.is_empty() {
            if let Err(e) = cfg.set_user_config_map(&updates.user) {
                if !updates.system.is_empty() {
                    let _ = cfg.replace_config_maps(&previous_system, &previous_user);
                }
                return Err(e);
            }
        }

        let restarts_for = |changed: &Map<String, Value>,
                            before: &Map<String, Value>,
                            after: &Map<String, Value>| {
            changed.keys().any(|key| {
                is_startup_only_key(key) && !config_values_equal(before.get(key), after.get(key))
            })
        };
        let needs_restart =
            restarts_for(&updates.system, &previous_system, cfg.get_system_config())
                || restarts_for(&updates.user, &previous_user, cfg.get_user_config());
        let has_new_p2p_profile =
            previous_p2p != p2p_profile_value(cfg.get_system_config(), cfg.get_user_config());
        Ok(Stored {
            previous_user,
            previous_system,
            needs_restart,
            has_new_p2p_profile,
            new_server_url,
        })
    }

    // Puts the stored settings back when the engine cannot run with the new ones
    async fn update_engine(
        self: &Arc<Self>,
        updates: &Updates,
        stored: &Stored,
    ) -> Result<(), String> {
        if stored.has_new_p2p_profile {
            self.reload_p2p_profile(stored).await?;
        }
        if stored.needs_restart {
            let running = running_downloads().await;
            if let Err(e) = self.restart_engine_locked(&running).await {
                if let Ok(mut cfg) = self.config.lock() {
                    let restored =
                        keep_websites_out(stored.previous_system.clone(), cfg.get_system_config());
                    let _ = cfg.replace_config_maps(&restored, &stored.previous_user);
                }
                let _ = self.restart_engine_locked(&running).await;
                return Err(e);
            }
            return Ok(());
        }

        let mut live = updates.system.clone();
        for key in P2P_RUNTIME_OPTION_KEYS {
            live.remove(*key);
        }
        for key in LIVE_USER_KEYS {
            if let Some(value) = updates.user.get(*key) {
                live.insert((*key).to_string(), value.clone());
            }
        }
        if live.is_empty() {
            return Ok(());
        }
        let Some(manager) = engine::get_manager().await else {
            return Ok(());
        };
        manager.change_global_option(live).await;
        let for_tasks: Map<String, Value> = LIVE_TASK_OPTION_KEYS
            .iter()
            .filter_map(|key| Some(((*key).to_string(), updates.system.get(*key)?.clone())))
            .collect();
        if !for_tasks.is_empty() {
            for gid in manager.active_gids().await {
                let _ = manager.change_option(&gid, for_tasks.clone()).await;
            }
        }
        Ok(())
    }

    async fn reload_p2p_profile(&self, stored: &Stored) -> Result<(), String> {
        let cfg = ConfigManager::with_dir(self.paths.config_dir.clone()).map_err(|e| e.to_string());
        let reloaded = match cfg {
            Ok(cfg) => engine::reload_p2p_profile(&cfg)
                .await
                .map_err(|e| e.to_string()),
            Err(e) => Err(e),
        };
        let Err(error) = reloaded else {
            return Ok(());
        };
        let (system, user) = (&stored.previous_system, &stored.previous_user);
        if let Ok(mut cfg) = self.config.lock() {
            let _ = cfg.replace_config_maps(system, user);
        }
        if let Some(manager) = engine::get_manager().await {
            let options = EngineOptions::from_config(system, user).global;
            if !options.is_empty() {
                manager.change_global_option(options).await;
            }
        }
        Err(error)
    }

    fn update_app(&self, updates: &Updates, new_server_url: Option<String>) {
        if let Some(locale) = updates.user.get("locale").and_then(Value::as_str) {
            if let Ok(mut i18n) = self.i18n.lock() {
                *i18n = I18n::new(locale);
            }
        }
        if updates.user.get("auto-retry").and_then(json_bool) == Some(false) {
            self.policies.forget_all_retries();
        }
        if ["auto-retry", "prevent-sleep-while-downloading"]
            .iter()
            .any(|key| updates.user.contains_key(*key))
        {
            self.policies.refresh();
        }
        let is_new_server = new_server_url.is_some();
        if let Some(url) = new_server_url {
            self.auth.set_server_url(Some(&url));
        }
        if let Some(token) = updates.user.get("cloud-sync-token") {
            self.auth.set_token(token.as_str().map(str::to_string));
        }
        if is_new_server {
            self.policies.tell(CoreEvent::AuthChanged);
        }
        self.policies.tell(CoreEvent::PreferencesChanged);
    }
}

fn refuse_open_rpc_without_secret(
    updates: &Updates,
    previous_user: &Map<String, Value>,
    previous_system: &Map<String, Value>,
) -> Result<(), String> {
    if !updates.user.contains_key("rpc-host") && !updates.system.contains_key("rpc-secret") {
        return Ok(());
    }
    let host = updates
        .user
        .get("rpc-host")
        .or_else(|| previous_user.get("rpc-host"))
        .and_then(Value::as_str)
        .unwrap_or("127.0.0.1");
    let secret = updates
        .system
        .get("rpc-secret")
        .or_else(|| previous_system.get("rpc-secret"))
        .and_then(Value::as_str)
        .unwrap_or("");
    if !is_loopback_host(host) && secret.trim().is_empty() {
        return Err("rpc-secret must be non-empty when rpc-host is not a loopback address".into());
    }
    Ok(())
}

// Encrypted DNS without an address would quietly ask the plain DNS server
fn name_dns_server(
    updates: &mut Updates,
    previous_user: &Map<String, Value>,
    previous_system: &Map<String, Value>,
) {
    if updates.system.get("doh-enable").and_then(json_bool) != Some(true) {
        return;
    }
    let text = |now: &Map<String, Value>, before: &Map<String, Value>, key: &str| {
        let value = now.get(key).or_else(|| before.get(key));
        let text = value.and_then(Value::as_str).unwrap_or_default();
        text.trim().to_string()
    };
    if text(&updates.system, previous_system, "doh-url").is_empty() {
        let provider = text(&updates.user, previous_user, "doh-provider");
        match resolve_doh_provider(&provider, "") {
            "custom" => {}
            provider => updates.system.extend(doh_server(provider)),
        }
    }
}

// Another server knows nothing of this account, so its sync starts over
fn forget_old_server(updates: &mut Updates, previous_user: &Map<String, Value>) -> Option<String> {
    let url_in = |map: &Map<String, Value>| {
        normalize_sync_server_url(map.get("cloud-sync-server-url").and_then(Value::as_str))
    };
    if !updates.user.contains_key("cloud-sync-server-url") {
        return None;
    }
    let next = url_in(&updates.user);
    if next == url_in(previous_user) {
        return None;
    }
    for (key, empty) in [
        ("cloud-sync-token", Value::Null),
        ("cloud-sync-category-timestamps", json!({})),
        ("cloud-sync-category-revs", json!({})),
        ("cloud-sync-dirty-keys", json!({})),
        ("cloud-sync-last-at", json!(0)),
    ] {
        updates.user.insert(key.into(), empty);
    }
    Some(next)
}

// Undoing a failed save must not reopen RPC access the user just closed
pub(super) fn keep_websites_out(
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

// A number or switch saved as text is the same value
pub(super) fn config_values_equal(a: Option<&Value>, b: Option<&Value>) -> bool {
    if a == b {
        return true;
    }
    match (a, b) {
        (None, Some(Value::Object(m))) | (Some(Value::Object(m)), None) => m.is_empty(),
        (Some(a), Some(b)) => {
            let number = |v: &Value| match v {
                Value::String(s) => s.trim().parse::<i128>().ok(),
                _ => v
                    .as_i64()
                    .map(i128::from)
                    .or_else(|| v.as_u64().map(i128::from)),
            };
            if let (Some(a), Some(b)) = (number(a), number(b)) {
                return a == b;
            }
            if let (Some(a), Some(b)) = (json_bool(a), json_bool(b)) {
                return a == b;
            }
            false
        }
        _ => false,
    }
}
