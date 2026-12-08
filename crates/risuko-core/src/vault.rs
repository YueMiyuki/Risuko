use std::sync::{Arc, OnceLock};

use serde_json::Value;

const SERVICE: &str = "risuko-credentials";
const SINK_SERVICE: &str = "risuko-sinks";
const PROBE_ACCOUNT: &str = "__probe__";

#[cfg(any(target_os = "macos", target_os = "ios", target_os = "windows"))]
mod backend {
    use std::sync::{Arc, Once};

    use keyring_core::{Entry, Error};

    fn ensure_default_store() {
        static INIT: Once = Once::new();
        INIT.call_once(|| match build_default_store() {
            Ok(store) => keyring_core::set_default_store(store),
            Err(e) => tracing::warn!("Credential vault: failed to init keystore: {e}"),
        });
    }

    #[cfg(any(target_os = "macos", target_os = "ios"))]
    fn build_default_store() -> Result<Arc<keyring_core::CredentialStore>, Error> {
        apple_native_keyring_store::keychain::Store::new()
            .map(|s| s as Arc<keyring_core::CredentialStore>)
    }

    #[cfg(target_os = "windows")]
    fn build_default_store() -> Result<Arc<keyring_core::CredentialStore>, Error> {
        windows_native_keyring_store::Store::new().map(|s| s as Arc<keyring_core::CredentialStore>)
    }

    pub(super) fn probe(service: &str, account: &str) -> bool {
        ensure_default_store();
        match Entry::new(service, account) {
            Ok(entry) => matches!(entry.get_password(), Ok(_) | Err(Error::NoEntry)),
            Err(_) => false,
        }
    }

    pub(super) fn set_password(service: &str, account: &str, value: &str) -> Result<(), String> {
        ensure_default_store();
        let entry = Entry::new(service, account).map_err(|e| e.to_string())?;
        entry.set_password(value).map_err(|e| e.to_string())
    }

    pub(super) fn get_password(service: &str, account: &str) -> Result<Option<String>, String> {
        ensure_default_store();
        let entry = Entry::new(service, account).map_err(|e| e.to_string())?;
        match entry.get_password() {
            Ok(json) => Ok(Some(json)),
            Err(Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    pub(super) fn delete_password(service: &str, account: &str) -> Result<(), String> {
        ensure_default_store();
        let entry = Entry::new(service, account).map_err(|e| e.to_string())?;
        match entry.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
mod backend {
    use std::sync::OnceLock;

    use futures_lite::future::block_on;

    pub(super) enum Oo7Backend {
        Keyring(oo7::Keyring),
        #[cfg(test)]
        File(oo7::file::UnlockedKeyring),
    }

    impl Oo7Backend {
        async fn unlock_if_needed(kr: &oo7::Keyring) {
            if kr.is_locked().await.unwrap_or(false) {
                let _ = kr.unlock().await;
            }
        }

        pub(super) async fn set_secret(
            &self,
            service: &str,
            account: &str,
            value: &str,
        ) -> Result<(), String> {
            let label = format!("Risuko ({service}/{account})");
            let attrs = [("service", service), ("username", account)];
            let secret = oo7::Secret::text(value);
            match self {
                Self::Keyring(kr) => {
                    Self::unlock_if_needed(kr).await;
                    kr.create_item(&label, &attrs, secret, true)
                        .await
                        .map_err(|e| e.to_string())
                }
                #[cfg(test)]
                Self::File(kr) => kr
                    .create_item(&label, &attrs, secret, true)
                    .await
                    .map(|_| ())
                    .map_err(|e| e.to_string()),
            }
        }

        pub(super) async fn get_secret(
            &self,
            service: &str,
            account: &str,
        ) -> Result<Option<String>, String> {
            let attrs = [("service", service), ("username", account)];
            match self {
                Self::Keyring(kr) => {
                    Self::unlock_if_needed(kr).await;
                    let items = kr.search_items(&attrs).await.map_err(|e| e.to_string())?;
                    match items.as_slice() {
                        [] => Ok(None),
                        [item] => {
                            let secret = item.secret().await.map_err(|e| e.to_string())?;
                            String::from_utf8(secret.as_bytes().to_vec())
                                .map(Some)
                                .map_err(|e| e.to_string())
                        }
                        _ => Err("ambiguous keyring entry".to_string()),
                    }
                }
                #[cfg(test)]
                Self::File(kr) => {
                    let items = kr.search_items(&attrs).await.map_err(|e| e.to_string())?;
                    match items.as_slice() {
                        [] => Ok(None),
                        [oo7::file::Item::Unlocked(item)] => {
                            String::from_utf8(item.secret().as_bytes().to_vec())
                                .map(Some)
                                .map_err(|e| e.to_string())
                        }
                        [oo7::file::Item::Locked(_)] => Err("keyring is locked".to_string()),
                        _ => Err("ambiguous keyring entry".to_string()),
                    }
                }
            }
        }

        pub(super) async fn delete(&self, service: &str, account: &str) -> Result<(), String> {
            let attrs = [("service", service), ("username", account)];
            match self {
                Self::Keyring(kr) => {
                    Self::unlock_if_needed(kr).await;
                    kr.delete(&attrs).await.map_err(|e| e.to_string())
                }
                #[cfg(test)]
                Self::File(kr) => kr.delete(&attrs).await.map_err(|e| e.to_string()),
            }
        }
    }

    fn shared_backend() -> Option<&'static Oo7Backend> {
        static BACKEND: OnceLock<Option<Oo7Backend>> = OnceLock::new();
        BACKEND
            .get_or_init(|| match block_on(oo7::Keyring::new()) {
                Ok(kr) => {
                    block_on(Oo7Backend::unlock_if_needed(&kr));
                    Some(Oo7Backend::Keyring(kr))
                }
                Err(e) => {
                    tracing::warn!("Credential vault: failed to init oo7 keyring: {e}");
                    None
                }
            })
            .as_ref()
    }

    pub(super) fn probe(service: &str, account: &str) -> bool {
        let Some(backend) = shared_backend() else {
            return false;
        };
        block_on(backend.get_secret(service, account)).is_ok()
    }

    pub(super) fn set_password(service: &str, account: &str, value: &str) -> Result<(), String> {
        let backend = shared_backend().ok_or_else(|| "vault not available".to_string())?;
        block_on(backend.set_secret(service, account, value))
    }

    pub(super) fn get_password(service: &str, account: &str) -> Result<Option<String>, String> {
        let backend = shared_backend().ok_or_else(|| "vault not available".to_string())?;
        block_on(backend.get_secret(service, account))
    }

    pub(super) fn delete_password(service: &str, account: &str) -> Result<(), String> {
        let backend = shared_backend().ok_or_else(|| "vault not available".to_string())?;
        block_on(backend.delete(service, account))
    }
}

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

    pub fn warm_up(self: &Arc<Self>) {
        #[cfg(not(target_os = "android"))]
        {
            let vault = self.clone();
            std::thread::spawn(move || {
                vault.enabled();
            });
        }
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
