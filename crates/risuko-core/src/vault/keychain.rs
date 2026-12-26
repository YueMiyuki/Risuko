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
