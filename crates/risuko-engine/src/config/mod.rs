pub mod defaults;
pub mod keys;
mod proxy;

pub(crate) use proxy::parse_proxy;
pub use proxy::{
    normalize_proxy_config, proxy_has_legacy_fields, proxy_http_profile_is_explicit,
    proxy_p2p_profile_is_explicit, proxy_profiles, ProxyHttpProfile, ProxyP2pProfile,
    ProxyProfiles,
};

use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Path, PathBuf};

use crate::engine::options::json_bool;
use crate::traits::{cleanup_stale_atomic_write_files, write_file_atomically};

pub const RPC_SECRET_INIT_KEY: &str = "rpc-secret-initialized";

pub fn generate_rpc_secret() -> String {
    use rand::RngExt;
    let mut rng = rand::rng();
    format!("{:032x}{:032x}", rng.random::<u128>(), rng.random::<u128>())
}

fn is_secret_settled(system: &Map<String, Value>) -> bool {
    system.get(RPC_SECRET_INIT_KEY).and_then(json_bool) == Some(true)
}

// Once only, so that a secret the user cleared stays cleared
fn ensure_rpc_secret(system: &mut Map<String, Value>) -> bool {
    if is_secret_settled(system) {
        return false;
    }
    let has_secret = system
        .get("rpc-secret")
        .and_then(Value::as_str)
        .is_some_and(|secret| !secret.is_empty());
    if !has_secret {
        system.insert("rpc-secret".into(), json!(generate_rpc_secret()));
    }
    system.insert(RPC_SECRET_INIT_KEY.into(), json!(true));
    true
}

pub fn ensure_rpc_secret_on_disk(config_dir: &Path) -> bool {
    let path = config_dir.join("system.json");
    let mut system = match fs::read_to_string(&path) {
        Ok(data) => match serde_json::from_str(&data) {
            Ok(Value::Object(map)) => map,
            _ => return false,
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => defaults::system_defaults(),
        Err(_) => return false,
    };
    if !ensure_rpc_secret(&mut system) {
        return true;
    }
    save_map(&path, &system)
        .inspect_err(|err| tracing::warn!("Failed to persist generated RPC secret: {err}"))
        .is_ok()
}

fn save_map(path: &Path, map: &Map<String, Value>) -> Result<(), String> {
    let data = serde_json::to_string_pretty(map).map_err(|e| e.to_string())?;
    write_file_atomically(path, data.as_bytes())
}

fn with_normalized_proxy(mut user: Map<String, Value>) -> Map<String, Value> {
    if let Some(proxy) = user.get_mut("proxy") {
        *proxy = normalize_proxy_config(proxy);
    }
    user
}

pub struct ConfigManager {
    system_config: Map<String, Value>,
    user_config: Map<String, Value>,
    config_dir: PathBuf,
}

impl ConfigManager {
    pub fn with_dir(config_dir: PathBuf) -> Result<Self, Box<dyn std::error::Error>> {
        fs::create_dir_all(&config_dir)?;
        cleanup_stale_atomic_write_files(&config_dir);
        let system_config =
            load_or_default(&config_dir.join("system.json"), defaults::system_defaults());
        let user_config = load_or_default(&config_dir.join("user.json"), defaults::user_defaults());
        let mut manager = Self {
            system_config,
            user_config,
            config_dir,
        };

        let mut is_system_changed = manager.migrate_proxy();
        is_system_changed |= ensure_rpc_secret(&mut manager.system_config);
        if is_system_changed {
            if let Err(err) = manager.save_system() {
                tracing::warn!("Failed to persist the settings migration: {err}");
            }
        }
        Ok(manager)
    }

    // Returns whether system.json has to be saved
    fn migrate_proxy(&mut self) -> bool {
        let stored = self.user_config.get("proxy").unwrap_or(&Value::Null);
        let is_legacy = proxy_has_legacy_fields(stored);
        let normalized = normalize_proxy_config(stored);
        if *stored != normalized {
            self.user_config.insert("proxy".into(), normalized.clone());
            if let Err(err) = self.save_user() {
                tracing::warn!("Failed to persist proxy profile migration: {err}");
            }
        }
        if is_legacy {
            let (http, _) = parse_proxy(&normalized);
            let [server, bypass] = if http.is_for_downloads() {
                http.route()
            } else {
                ["", ""]
            };
            self.system_config.insert("all-proxy".into(), server.into());
            self.system_config.insert("no-proxy".into(), bypass.into());
        }
        is_legacy
    }

    pub fn config_dir(&self) -> &Path {
        &self.config_dir
    }

    pub fn get_system_config(&self) -> &Map<String, Value> {
        &self.system_config
    }

    pub fn get_user_config(&self) -> &Map<String, Value> {
        &self.user_config
    }

    pub fn get_merged_config(&self) -> Value {
        let mut merged = self.system_config.clone();
        merged.extend(self.user_config.clone());
        merged
            .entry("platform")
            .or_insert_with(|| json!(std::env::consts::OS));
        merged
            .entry("arch")
            .or_insert_with(|| json!(std::env::consts::ARCH));
        Value::Object(merged)
    }

    pub fn set_system_config_map(&mut self, changes: &Map<String, Value>) -> Result<(), String> {
        let previous = self.system_config.clone();
        self.system_config.extend(changes.clone());
        self.save_system()
            .inspect_err(|_| self.system_config = previous)
    }

    pub fn set_user_config_map(&mut self, changes: &Map<String, Value>) -> Result<(), String> {
        let previous = self.user_config.clone();
        self.user_config
            .extend(with_normalized_proxy(changes.clone()));
        self.save_user()
            .inspect_err(|_| self.user_config = previous)
    }

    pub fn remove_user_config_key(&mut self, key: &str) -> Result<Option<Value>, String> {
        let previous = self.user_config.clone();
        let removed = self.user_config.remove(key);
        if removed.is_some() {
            self.save_user()
                .inspect_err(|_| self.user_config = previous)?;
        }
        Ok(removed)
    }

    pub fn replace_config_maps(
        &mut self,
        system: &Map<String, Value>,
        user: &Map<String, Value>,
    ) -> Result<(), String> {
        let mut system = system.clone();
        if is_secret_settled(&self.system_config) {
            system.entry(RPC_SECRET_INIT_KEY).or_insert(json!(true));
        }
        self.replace(system, with_normalized_proxy(user.clone()))
    }

    pub fn reset(&mut self) -> Result<(), String> {
        let mut system = defaults::system_defaults();
        ensure_rpc_secret(&mut system);
        self.replace(system, defaults::user_defaults())
    }

    // Changes both files or neither
    fn replace(
        &mut self,
        system: Map<String, Value>,
        user: Map<String, Value>,
    ) -> Result<(), String> {
        let old_system = std::mem::replace(&mut self.system_config, system);
        let old_user = std::mem::replace(&mut self.user_config, user);
        let saved = self.save_system().and_then(|()| self.save_user());
        if saved.is_err() {
            (self.system_config, self.user_config) = (old_system, old_user);
            let _ = self.save_system();
        }
        saved
    }

    fn save_system(&self) -> Result<(), String> {
        save_map(&self.config_dir.join("system.json"), &self.system_config)
    }

    fn save_user(&self) -> Result<(), String> {
        save_map(&self.config_dir.join("user.json"), &self.user_config)
    }
}

// Settings that cannot be read are kept as .json.bak before the defaults replace them
fn load_or_default(path: &Path, defaults: Map<String, Value>) -> Map<String, Value> {
    let problem = match fs::read_to_string(path) {
        Ok(data) => match serde_json::from_str(&data) {
            Ok(Value::Object(mut map)) => {
                for (key, value) in defaults {
                    map.entry(key).or_insert(value);
                }
                return map;
            }
            _ => "is corrupt".to_string(),
        },
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => return defaults,
        Err(err) => format!("could not be read ({err})"),
    };
    let backup = path.with_extension("json.bak");
    let kept = match fs::rename(path, &backup) {
        Ok(()) => format!("backed up to {}", backup.display()),
        Err(err) => format!("could not be backed up ({err})"),
    };
    tracing::warn!(
        "Config file {} {problem}; {kept}; using defaults",
        path.display()
    );
    defaults
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn config_manager_persists_legacy_proxy_migration() {
        let dir = TempDir::new().unwrap();
        let legacy = json!({
            "proxy": {
                "enable": true,
                "server": "http://proxy.example:8080",
                "bypass": "localhost",
                "scope": ["download"]
            },
            "theme": "dark"
        });
        std::fs::write(
            dir.path().join("user.json"),
            serde_json::to_vec_pretty(&legacy).unwrap(),
        )
        .unwrap();

        let manager = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        assert_eq!(
            manager
                .get_user_config()
                .get("proxy")
                .and_then(|proxy| proxy.get("http"))
                .and_then(|http| http.get("server")),
            Some(&json!("http://proxy.example:8080"))
        );
        let persisted: Value =
            serde_json::from_str(&std::fs::read_to_string(dir.path().join("user.json")).unwrap())
                .unwrap();
        assert!(persisted
            .get("proxy")
            .and_then(|proxy| proxy.get("http"))
            .is_some());
        assert!(persisted
            .get("proxy")
            .and_then(|proxy| proxy.get("enable"))
            .is_none());
    }

    #[test]
    fn user_config_overrides_system_config() {
        let dir = TempDir::new().unwrap();
        let mut mgr = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        mgr.set_system_config_map(&serde_json::from_str(r#"{"shared": "system"}"#).unwrap())
            .unwrap();
        mgr.set_user_config_map(&serde_json::from_str(r#"{"shared": "user"}"#).unwrap())
            .unwrap();

        let merged = mgr.get_merged_config();
        let map = merged.as_object().unwrap();
        assert_eq!(map.get("shared"), Some(&json!("user")));
    }

    #[test]
    fn set_user_config_map_persists() {
        let dir = TempDir::new().unwrap();
        {
            let mut mgr = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
            mgr.set_user_config_map(&serde_json::from_str(r#"{"locale": "zh-CN"}"#).unwrap())
                .unwrap();
        }
        let mgr2 = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        assert_eq!(mgr2.get_user_config().get("locale"), Some(&json!("zh-CN")));
    }

    #[test]
    fn reset_restores_defaults() {
        let dir = TempDir::new().unwrap();
        let mut mgr = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        mgr.set_user_config_map(&serde_json::from_str(r#"{"locale": "custom"}"#).unwrap())
            .unwrap();
        mgr.set_system_config_map(&serde_json::from_str(r#"{"dir": "/tmp"}"#).unwrap())
            .unwrap();
        mgr.reset().unwrap();

        let merged = mgr.get_merged_config();
        let map = merged.as_object().unwrap();
        assert_eq!(map.get("locale"), Some(&json!("auto")));
    }

    #[test]
    fn unreadable_config_is_backed_up_before_defaults_replace_it() {
        let dir = TempDir::new().unwrap();
        let user_path = dir.path().join("user.json");
        fs::write(&user_path, [0xff, 0xfe, b'{', b'}']).unwrap();

        let loaded = load_or_default(&user_path, defaults::user_defaults());
        assert!(loaded.contains_key("theme"));
        assert_eq!(
            fs::read(dir.path().join("user.json.bak")).unwrap(),
            [0xff, 0xfe, b'{', b'}']
        );
        assert!(!user_path.exists());
    }

    #[test]
    fn load_or_default_fills_missing_keys() {
        let dir = TempDir::new().unwrap();
        let user_path = dir.path().join("user.json");
        fs::write(&user_path, r#"{"locale": "fr-FR"}"#).unwrap();

        let mgr = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        let user = mgr.get_user_config();
        assert_eq!(user.get("locale"), Some(&json!("fr-FR")));
        assert!(user.contains_key("theme"));
    }

    #[test]
    fn legacy_aria2_keys_in_saved_system_config_still_load() {
        let dir = TempDir::new().unwrap();
        fs::write(
            dir.path().join("system.json"),
            r#"{"continue": false, "follow-torrent": "mem", "allow-overwrite": true, "bt-enable-lpd": false, "enable-dht": false}"#,
        )
        .unwrap();

        let mgr = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        let sys = mgr.get_system_config();
        assert_eq!(sys.get("continue"), Some(&json!(false)));
        assert_eq!(sys.get("follow-torrent"), Some(&json!("mem")));
        assert_eq!(sys.get("allow-overwrite"), Some(&json!(true)));
        assert_eq!(sys.get("bt-enable-lpd"), Some(&json!(false)));
        assert_eq!(sys.get("enable-dht"), Some(&json!(false)));
        assert_eq!(sys.get("listen-port"), Some(&json!(21301)));
    }

    fn secret_of(mgr: &ConfigManager) -> String {
        mgr.get_system_config()
            .get("rpc-secret")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    }

    #[test]
    fn first_run_generates_and_persists_rpc_secret() {
        let dir = TempDir::new().unwrap();
        let mgr = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        let secret = secret_of(&mgr);
        assert_eq!(secret.len(), 64);
        assert!(secret.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(
            mgr.get_system_config().get(RPC_SECRET_INIT_KEY),
            Some(&json!(true))
        );

        let on_disk: Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("system.json")).unwrap())
                .unwrap();
        assert_eq!(on_disk["rpc-secret"], json!(secret));
        let again = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        assert_eq!(secret_of(&again), secret);
        assert_ne!(generate_rpc_secret(), generate_rpc_secret());
    }

    #[test]
    fn cleared_rpc_secret_is_not_regenerated() {
        let dir = TempDir::new().unwrap();
        let mut mgr = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        let mut patch = Map::new();
        patch.insert("rpc-secret".into(), json!(""));
        mgr.set_system_config_map(&patch).unwrap();

        let again = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        assert_eq!(secret_of(&again), "");

        ensure_rpc_secret_on_disk(dir.path());
        let reread = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        assert_eq!(secret_of(&reread), "");
    }

    #[test]
    fn existing_secret_is_kept_and_marked() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("system.json"), r#"{"rpc-secret": "mine"}"#).unwrap();
        let mgr = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        assert_eq!(secret_of(&mgr), "mine");
        assert_eq!(
            mgr.get_system_config().get(RPC_SECRET_INIT_KEY),
            Some(&json!(true))
        );
    }

    #[test]
    fn upgrade_without_marker_and_empty_secret_gets_one() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("system.json"), r#"{"rpc-secret": ""}"#).unwrap();
        let mgr = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        assert_eq!(secret_of(&mgr).len(), 64);
    }

    #[test]
    fn on_disk_helper_generates_for_config_file_clients() {
        let dir = TempDir::new().unwrap();
        ensure_rpc_secret_on_disk(dir.path());
        let on_disk: Value =
            serde_json::from_str(&fs::read_to_string(dir.path().join("system.json")).unwrap())
                .unwrap();
        let secret = on_disk["rpc-secret"].as_str().unwrap().to_string();
        assert_eq!(secret.len(), 64);
        ensure_rpc_secret_on_disk(dir.path());
        let mgr = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        assert_eq!(secret_of(&mgr), secret);
    }

    #[test]
    fn on_disk_helper_leaves_corrupt_file_alone() {
        let dir = TempDir::new().unwrap();
        fs::write(dir.path().join("system.json"), "{not json").unwrap();
        ensure_rpc_secret_on_disk(dir.path());
        assert_eq!(
            fs::read_to_string(dir.path().join("system.json")).unwrap(),
            "{not json"
        );
    }

    #[test]
    fn import_without_marker_does_not_rearm_generation() {
        let dir = TempDir::new().unwrap();
        let mut mgr = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        let mut system = defaults::system_defaults();
        system.remove(RPC_SECRET_INIT_KEY);
        system.insert("rpc-secret".into(), json!(""));
        mgr.replace_config_maps(&system, &Map::new()).unwrap();
        let again = ConfigManager::with_dir(dir.path().to_path_buf()).unwrap();
        assert_eq!(secret_of(&again), "");
    }
}
