use std::sync::{Arc, OnceLock};

use serde_json::Value;

const SERVICE: &str = "risuko-credentials";
const SINK_SERVICE: &str = "risuko-sinks";
const PROBE_ACCOUNT: &str = "__probe__";

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
#[path = "keychain.rs"]
mod backend;

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
#[path = "secret_service.rs"]
mod backend;

#[cfg(not(any(
    target_os = "macos",
    target_os = "ios",
    target_os = "windows",
    all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ),
)))]
mod backend {
    pub(super) fn probe(_service: &str, _account: &str) -> bool {
        false
    }

    pub(super) fn set_password(_service: &str, _account: &str, _value: &str) -> Result<(), String> {
        Err("vault not available".to_string())
    }

    pub(super) fn get_password(_service: &str, _account: &str) -> Result<Option<String>, String> {
        Ok(None)
    }

    pub(super) fn delete_password(_service: &str, _account: &str) -> Result<(), String> {
        Ok(())
    }
}

pub struct VaultManager {
    enabled: OnceLock<bool>,
}

impl Default for VaultManager {
    fn default() -> Self {
        Self::new()
    }
}

impl VaultManager {
    pub fn new() -> Self {
        #[cfg(target_os = "android")]
        {
            Self {
                enabled: OnceLock::from(false),
            }
        }
        #[cfg(not(target_os = "android"))]
        {
            Self {
                enabled: OnceLock::new(),
            }
        }
    }

    // The first question opens the keychain, for which the system may ask the user
    pub async fn ask_enabled(self: &Arc<Self>) -> bool {
        let vault = self.clone();
        let asked = tokio::task::spawn_blocking(move || vault.enabled());
        asked.await.unwrap_or(false)
    }

    pub fn enabled(&self) -> bool {
        *self.enabled.get_or_init(Self::probe)
    }

    pub fn enabled_if_ready(&self) -> Option<bool> {
        self.enabled.get().copied()
    }

    #[cfg(test)]
    pub(crate) fn for_test(enabled: bool) -> Self {
        Self {
            enabled: OnceLock::from(enabled),
        }
    }

    fn probe() -> bool {
        let ok = backend::probe(SERVICE, PROBE_ACCOUNT);
        if ok {
            tracing::info!("Credential vault: OS keychain available");
        } else {
            tracing::warn!("Credential vault: OS keychain unavailable, falling back to plaintext");
        }
        ok
    }

    pub fn put(&self, id: &str, secrets: &Value) -> Result<(), String> {
        self.put_at(SERVICE, id, secrets)
    }

    pub fn get(&self, id: &str) -> Result<Option<Value>, String> {
        self.get_at(SERVICE, id)
    }

    pub fn remove(&self, id: &str) -> Result<(), String> {
        self.remove_at(SERVICE, id)
    }

    pub fn put_sink(&self, id: &str, secrets: &Value) -> Result<(), String> {
        self.put_at(SINK_SERVICE, id, secrets)
    }

    pub fn get_sink(&self, id: &str) -> Result<Option<Value>, String> {
        self.get_at(SINK_SERVICE, id)
    }

    pub fn remove_sink(&self, id: &str) -> Result<(), String> {
        self.remove_at(SINK_SERVICE, id)
    }

    pub fn retire_legacy_saved_credentials(&self, ids: &[String]) -> Vec<String> {
        let mut pending: Vec<String> = ids
            .iter()
            .map(|id| id.trim())
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .collect();
        if !self.enabled() || pending.is_empty() {
            return pending;
        }
        while let Some(id) = pending.first() {
            if let Err(err) = self.remove_at(SERVICE, id) {
                tracing::warn!("Could not remove retired keychain entry, will retry: {err}");
                break;
            }
            pending.remove(0);
        }
        pending
    }

    fn put_at(&self, service: &str, account: &str, secrets: &Value) -> Result<(), String> {
        if !self.enabled() {
            return Err("vault not available".to_string());
        }
        let json = serde_json::to_string(secrets).map_err(|e| e.to_string())?;
        backend::set_password(service, account, &json)
    }

    fn get_at(&self, service: &str, account: &str) -> Result<Option<Value>, String> {
        if !self.enabled() {
            return Ok(None);
        }
        match backend::get_password(service, account)? {
            Some(json) => {
                let v: Value = serde_json::from_str(&json).map_err(|e| e.to_string())?;
                Ok(Some(v))
            }
            None => Ok(None),
        }
    }

    fn remove_at(&self, service: &str, account: &str) -> Result<(), String> {
        if !self.enabled() {
            return Ok(());
        }
        backend::delete_password(service, account)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn disabled_vault_behavior() {
        #[cfg(not(target_os = "android"))]
        {
            let fresh = VaultManager::new();
            assert_eq!(fresh.enabled_if_ready(), None);
        }
        let m = VaultManager::for_test(false);
        assert_eq!(m.enabled_if_ready(), Some(false));
        assert!(!m.enabled());
        assert!(m.put("id", &json!({"k": "v"})).is_err());
        assert_eq!(m.get("id").unwrap(), None);
        assert!(m.remove("id").is_ok());
    }

    #[cfg(all(
        unix,
        not(any(target_os = "macos", target_os = "ios", target_os = "android"))
    ))]
    #[test]
    fn portal_file_store_round_trip_and_reload() {
        use futures_lite::future::block_on;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("default.keyring");
        let secret = oo7::Secret::blob([0x42u8; 64]);

        let keyring = block_on(oo7::file::UnlockedKeyring::load(&path, secret.clone())).unwrap();
        let store = backend::Oo7Backend::File(keyring);

        assert_eq!(
            block_on(store.get_secret(SERVICE, "profile-1")).unwrap(),
            None
        );

        block_on(store.set_secret(SERVICE, "profile-1", r#"{"token":"first"}"#)).unwrap();
        assert_eq!(
            block_on(store.get_secret(SERVICE, "profile-1"))
                .unwrap()
                .as_deref(),
            Some(r#"{"token":"first"}"#)
        );

        block_on(store.set_secret(SERVICE, "profile-1", r#"{"token":"second"}"#)).unwrap();
        assert_eq!(
            block_on(store.get_secret(SERVICE, "profile-1"))
                .unwrap()
                .as_deref(),
            Some(r#"{"token":"second"}"#)
        );

        assert_eq!(
            block_on(store.get_secret(SINK_SERVICE, "profile-1")).unwrap(),
            None
        );

        drop(store);

        let reloaded = block_on(oo7::file::UnlockedKeyring::load(&path, secret)).unwrap();
        let store2 = backend::Oo7Backend::File(reloaded);
        assert_eq!(
            block_on(store2.get_secret(SERVICE, "profile-1"))
                .unwrap()
                .as_deref(),
            Some(r#"{"token":"second"}"#)
        );

        block_on(store2.delete(SERVICE, "profile-1")).unwrap();
        assert_eq!(
            block_on(store2.get_secret(SERVICE, "profile-1")).unwrap(),
            None
        );
    }
}
