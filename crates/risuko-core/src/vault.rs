use std::sync::{Arc, Once, OnceLock};

use keyring_core::{Entry, Error};
use serde_json::Value;

const SERVICE: &str = "risuko-credentials";
const SINK_SERVICE: &str = "risuko-sinks";
const PROBE_ACCOUNT: &str = "__probe__";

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

#[cfg(all(
    unix,
    not(any(target_os = "macos", target_os = "ios", target_os = "android"))
))]
fn build_default_store() -> Result<Arc<keyring_core::CredentialStore>, Error> {
    #[cfg(target_os = "linux")]
    if is_sandboxed() {
        return portal::PortalSecretStore::open().map(|s| s as Arc<keyring_core::CredentialStore>);
    }
    dbus_secret_service_keyring_store::Store::new().map(|s| s as Arc<keyring_core::CredentialStore>)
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
fn build_default_store() -> Result<Arc<keyring_core::CredentialStore>, Error> {
    Err(Error::NoDefaultStore)
}

#[cfg(target_os = "linux")]
fn is_sandboxed() -> bool {
    std::env::var_os("FLATPAK_ID").is_some()
        || std::path::Path::new("/.flatpak-info").exists()
        || std::env::var_os("SNAP").is_some()
}

#[cfg(target_os = "linux")]
mod portal {
    use std::any::Any;
    use std::collections::HashMap;
    use std::sync::Arc;

    use futures_lite::future::block_on;
    use keyring_core::api::{Credential, CredentialApi, CredentialPersistence, CredentialStoreApi};
    use keyring_core::{Entry, Error, Result};

    #[derive(Debug)]
    enum Backend {
        Keyring(oo7::Keyring),
        #[cfg(test)]
        File(oo7::file::UnlockedKeyring),
    }

    impl Backend {
        async fn set_secret(&self, service: &str, account: &str, secret: &[u8]) -> Result<()> {
            let label = format!("Risuko ({service}/{account})");
            let attrs = [("service", service), ("username", account)];
            let secret = oo7::Secret::blob(secret);
            match self {
                Self::Keyring(kr) => kr
                    .create_item(&label, &attrs, secret, true)
                    .await
                    .map_err(map_oo7_err),
                #[cfg(test)]
                Self::File(kr) => kr
                    .create_item(&label, &attrs, secret, true)
                    .await
                    .map(|_| ())
                    .map_err(map_file_err),
            }
        }

        async fn get_secret(&self, service: &str, account: &str) -> Result<Vec<u8>> {
            let attrs = [("service", service), ("username", account)];
            match self {
                Self::Keyring(kr) => {
                    let items = kr.search_items(&attrs).await.map_err(map_oo7_err)?;
                    match items.as_slice() {
                        [] => Err(Error::NoEntry),
                        [item] => {
                            let secret = item.secret().await.map_err(map_oo7_err)?;
                            Ok(secret.as_bytes().to_vec())
                        }
                        _ => Err(Error::Ambiguous(Vec::new())),
                    }
                }
                #[cfg(test)]
                Self::File(kr) => {
                    let items = kr.search_items(&attrs).await.map_err(map_file_err)?;
                    match items.as_slice() {
                        [] => Err(Error::NoEntry),
                        [oo7::file::Item::Unlocked(item)] => Ok(item.secret().as_bytes().to_vec()),
                        [oo7::file::Item::Locked(_)] => {
                            Err(Error::NoStorageAccess(Box::new(oo7::file::Error::Locked)))
                        }
                        _ => Err(Error::Ambiguous(Vec::new())),
                    }
                }
            }
        }

        async fn count_matches(&self, service: &str, account: &str) -> Result<usize> {
            let attrs = [("service", service), ("username", account)];
            match self {
                Self::Keyring(kr) => kr
                    .search_items(&attrs)
                    .await
                    .map(|v| v.len())
                    .map_err(map_oo7_err),
                #[cfg(test)]
                Self::File(kr) => kr
                    .search_items(&attrs)
                    .await
                    .map(|v| v.len())
                    .map_err(map_file_err),
            }
        }

        async fn delete(&self, service: &str, account: &str) -> Result<()> {
            let count = self.count_matches(service, account).await?;
            if count == 0 {
                return Err(Error::NoEntry);
            }
            let attrs = [("service", service), ("username", account)];
            match self {
                Self::Keyring(kr) => kr.delete(&attrs).await.map_err(map_oo7_err),
                #[cfg(test)]
                Self::File(kr) => kr.delete(&attrs).await.map_err(map_file_err),
            }
        }
    }

    fn map_oo7_err(err: oo7::Error) -> Error {
        Error::PlatformFailure(Box::new(err))
    }

    #[cfg(test)]
    fn map_file_err(err: oo7::file::Error) -> Error {
        Error::PlatformFailure(Box::new(err))
    }

    #[derive(Debug)]
    pub(super) struct PortalSecretStore {
        backend: Arc<Backend>,
    }

    impl PortalSecretStore {
        pub(super) fn open() -> Result<Arc<Self>> {
            let keyring = block_on(oo7::Keyring::new()).map_err(map_oo7_err)?;
            Ok(Arc::new(Self {
                backend: Arc::new(Backend::Keyring(keyring)),
            }))
        }

        #[cfg(test)]
        pub(super) fn from_file(keyring: oo7::file::UnlockedKeyring) -> Arc<Self> {
            Arc::new(Self {
                backend: Arc::new(Backend::File(keyring)),
            })
        }
    }

    impl CredentialStoreApi for PortalSecretStore {
        fn vendor(&self) -> String {
            "risuko-portal-secret".to_string()
        }

        fn id(&self) -> String {
            "oo7-portal".to_string()
        }

        fn build(
            &self,
            service: &str,
            user: &str,
            modifiers: Option<&HashMap<&str, &str>>,
        ) -> Result<Entry> {
            if modifiers.is_some_and(|m| !m.is_empty()) {
                return Err(Error::Invalid(
                    "modifiers".to_string(),
                    "modifiers are not supported".to_string(),
                ));
            }
            let cred = Arc::new(PortalSecretCredential {
                backend: Arc::clone(&self.backend),
                service: service.to_string(),
                account: user.to_string(),
            });
            Ok(Entry::new_with_credential(cred))
        }

        fn as_any(&self) -> &dyn Any {
            self
        }

        fn persistence(&self) -> CredentialPersistence {
            CredentialPersistence::UntilDelete
        }
    }

    #[derive(Debug)]
    struct PortalSecretCredential {
        backend: Arc<Backend>,
        service: String,
        account: String,
    }

    impl CredentialApi for PortalSecretCredential {
        fn set_secret(&self, secret: &[u8]) -> Result<()> {
            block_on(
                self.backend
                    .set_secret(&self.service, &self.account, secret),
            )
        }

        fn get_secret(&self) -> Result<Vec<u8>> {
            block_on(self.backend.get_secret(&self.service, &self.account))
        }

        fn delete_credential(&self) -> Result<()> {
            block_on(self.backend.delete(&self.service, &self.account))
        }

        fn get_credential(&self) -> Result<Option<Arc<Credential>>> {
            match block_on(self.backend.count_matches(&self.service, &self.account))? {
                0 => Err(Error::NoEntry),
                1 => Ok(None),
                _ => Err(Error::Ambiguous(Vec::new())),
            }
        }

        fn get_specifiers(&self) -> Option<(String, String)> {
            Some((self.service.clone(), self.account.clone()))
        }

        fn as_any(&self) -> &dyn Any {
            self
        }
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
        Self {
            enabled: OnceLock::new(),
        }
    }

    pub fn warm_up(self: &Arc<Self>) {
        let vault = self.clone();
        std::thread::spawn(move || {
            vault.enabled();
        });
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
        ensure_default_store();
        let ok = match Entry::new(SERVICE, PROBE_ACCOUNT) {
            Ok(entry) => match entry.get_password() {
                Ok(_) | Err(Error::NoEntry) => true,
                Err(_) => false,
            },
            Err(_) => false,
        };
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
        let entry = Entry::new(service, account).map_err(|e| e.to_string())?;
        entry.set_password(&json).map_err(|e| e.to_string())
    }

    fn get_at(&self, service: &str, account: &str) -> Result<Option<Value>, String> {
        if !self.enabled() {
            return Ok(None);
        }
        let entry = Entry::new(service, account).map_err(|e| e.to_string())?;
        match entry.get_password() {
            Ok(json) => {
                let v: Value = serde_json::from_str(&json).map_err(|e| e.to_string())?;
                Ok(Some(v))
            }
            Err(Error::NoEntry) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    fn remove_at(&self, service: &str, account: &str) -> Result<(), String> {
        if !self.enabled() {
            return Ok(());
        }
        let entry = Entry::new(service, account).map_err(|e| e.to_string())?;
        match entry.delete_credential() {
            Ok(()) | Err(Error::NoEntry) => Ok(()),
            Err(e) => Err(e.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn disabled_vault_behavior() {
        let fresh = VaultManager::new();
        assert_eq!(fresh.enabled_if_ready(), None);
        let m = VaultManager::for_test(false);
        assert_eq!(m.enabled_if_ready(), Some(false));
        assert!(!m.enabled());
        assert!(m.put("id", &json!({"k": "v"})).is_err());
        assert_eq!(m.get("id").unwrap(), None);
        assert!(m.remove("id").is_ok());
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn portal_file_store_round_trip_and_reload() {
        use std::collections::HashMap;

        use futures_lite::future::block_on;
        use keyring_core::CredentialStore;

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("default.keyring");
        let secret = oo7::Secret::blob([0x42u8; 64]);

        let keyring = block_on(oo7::file::UnlockedKeyring::load(&path, secret.clone())).unwrap();
        let store: Arc<CredentialStore> = portal::PortalSecretStore::from_file(keyring);

        let entry = Entry::new_in_store(&store, SERVICE, "profile-1").unwrap();
        assert!(matches!(entry.get_password(), Err(Error::NoEntry)));
        assert!(matches!(entry.delete_credential(), Err(Error::NoEntry)));

        entry.set_password(r#"{"token":"first"}"#).unwrap();
        assert_eq!(entry.get_password().unwrap(), r#"{"token":"first"}"#);

        entry.set_password(r#"{"token":"second"}"#).unwrap();
        assert_eq!(entry.get_password().unwrap(), r#"{"token":"second"}"#);

        let other = Entry::new_in_store(&store, SINK_SERVICE, "profile-1").unwrap();
        assert!(matches!(other.get_password(), Err(Error::NoEntry)));

        let mods = HashMap::from([("target", "custom")]);
        assert!(matches!(
            Entry::new_in_store_with_modifiers(&store, SERVICE, "profile-1", &mods),
            Err(Error::Invalid(_, _))
        ));

        drop(store);

        let reloaded = block_on(oo7::file::UnlockedKeyring::load(&path, secret)).unwrap();
        let store2: Arc<CredentialStore> = portal::PortalSecretStore::from_file(reloaded);
        let entry2 = Entry::new_in_store(&store2, SERVICE, "profile-1").unwrap();
        assert_eq!(entry2.get_password().unwrap(), r#"{"token":"second"}"#);

        entry2.delete_credential().unwrap();
        assert!(matches!(entry2.get_password(), Err(Error::NoEntry)));
    }
}
