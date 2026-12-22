use std::path::{Path, PathBuf};
use std::sync::Arc;

use risuko_engine::engine::slsk::{
    FileCredentialResolver, SlskCredentialResolver, CREDENTIALS_FILE,
};
use serde_json::{json, Value};

use crate::usenet_ops::{set_owner_only_permissions, with_fallback_lock};
use crate::vault::VaultManager;

const VAULT_KEY: &str = "slsk:account";

pub fn describe(uri: &str) -> Option<(String, String)> {
    risuko_engine::engine::slsk::parse_slsk_uri(uri)
        .ok()
        .map(|target| (target.username, target.path))
}

pub fn link(user: &str, path: &str, size: Option<u64>) -> String {
    risuko_engine::engine::slsk::SlskTarget {
        username: user.to_string(),
        path: path.to_string(),
        size,
    }
    .to_uri()
}

fn fallback_path(config_dir: &Path) -> PathBuf {
    config_dir.join(CREDENTIALS_FILE)
}

pub struct VaultSlskResolver {
    vault: Arc<VaultManager>,
    fallback: FileCredentialResolver,
}

impl VaultSlskResolver {
    pub fn new(vault: Arc<VaultManager>, config_dir: PathBuf) -> Self {
        Self {
            vault,
            fallback: FileCredentialResolver::new(config_dir),
        }
    }
}

impl SlskCredentialResolver for VaultSlskResolver {
    fn password(&self) -> Option<String> {
        if let Some(password) = self.fallback.password() {
            return Some(password);
        }
        if !self.vault.enabled() {
            return None;
        }
        let value = self.vault.get(VAULT_KEY).ok().flatten()?;
        value
            .get("password")
            .and_then(Value::as_str)
            .map(str::to_string)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordStore {
    Keychain,
    File,
}

// Set once a copy sits in the keychain, so forgetting cannot claim more than it removed
const IN_KEYCHAIN: &str = "keychain";

fn keychain_holds_a_copy(path: &Path) -> bool {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|data| serde_json::from_str::<Value>(&data).ok())
        .is_some_and(|value| value.get(IN_KEYCHAIN).and_then(Value::as_bool) == Some(true))
}

fn write_file(path: &Path, contents: &Value) -> Result<(), String> {
    with_fallback_lock(path, || {
        risuko_engine::traits::write_file_atomically_with(
            path,
            contents.to_string().as_bytes(),
            set_owner_only_permissions,
        )
    })
}

pub fn save_password(
    config_dir: &Path,
    vault: &VaultManager,
    password: &str,
) -> Result<PasswordStore, String> {
    if password.is_empty() {
        return Err("The Soulseek password cannot be empty".into());
    }
    let path = fallback_path(config_dir);
    let had_copy = keychain_holds_a_copy(&path);
    if vault.enabled() {
        // Noted before the keychain write, so a copy never exists without a record of it
        note_keychain_copy(&path)?;
        if vault
            .put(VAULT_KEY, &json!({ "password": password }))
            .is_ok()
        {
            write_file(&path, &json!({ IN_KEYCHAIN: true }))?;
            return Ok(PasswordStore::Keychain);
        }
    }
    let mut contents = json!({ "password": password });
    if had_copy {
        contents[IN_KEYCHAIN] = true.into();
    }
    write_file(&path, &contents)?;
    Ok(PasswordStore::File)
}

fn note_keychain_copy(path: &Path) -> Result<(), String> {
    let mut contents = std::fs::read_to_string(path)
        .ok()
        .and_then(|data| serde_json::from_str::<Value>(&data).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    contents[IN_KEYCHAIN] = true.into();
    write_file(path, &contents)
}

fn remove_fallback(path: &Path) -> Result<(), String> {
    with_fallback_lock(path, || match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    })
}

pub fn clear_password(config_dir: &Path, vault: &VaultManager) -> Result<(), String> {
    let path = fallback_path(config_dir);
    let keychain = if vault.enabled() {
        vault.remove(VAULT_KEY)
    } else if keychain_holds_a_copy(&path) {
        Err(
            "The system keychain is unavailable, so the password saved there was not removed"
                .into(),
        )
    } else {
        Ok(())
    };
    match keychain {
        Ok(()) => remove_fallback(&path),
        Err(error) => {
            // Drops any password kept in the file, and remembers the copy still to be removed
            write_file(&path, &json!({ IN_KEYCHAIN: true }))?;
            Err(error)
        }
    }
}

pub fn has_password(config_dir: &Path, vault: &VaultManager) -> bool {
    if FileCredentialResolver::new(config_dir).password().is_some() {
        return true;
    }
    vault.enabled() && matches!(vault.get(VAULT_KEY), Ok(Some(_)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_keychain_the_password_is_reported_as_stored_in_a_file() {
        let dir = tempfile::tempdir().unwrap();
        let vault = VaultManager::for_test(false);
        assert_eq!(
            save_password(dir.path(), &vault, "pw").unwrap(),
            PasswordStore::File
        );
        assert!(has_password(dir.path(), &vault));
        clear_password(dir.path(), &vault).unwrap();
        assert!(!has_password(dir.path(), &vault));
    }

    #[test]
    fn noting_a_keychain_copy_keeps_the_password_already_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = fallback_path(dir.path());
        std::fs::write(&path, r#"{"password":"old"}"#).unwrap();
        note_keychain_copy(&path).unwrap();
        assert!(keychain_holds_a_copy(&path));
        assert!(std::fs::read_to_string(&path).unwrap().contains("old"));
    }

    #[test]
    fn forgetting_does_not_claim_to_remove_an_unreachable_keychain_copy() {
        let dir = tempfile::tempdir().unwrap();
        let path = fallback_path(dir.path());
        std::fs::write(&path, r#"{"keychain":true,"password":"pw"}"#).unwrap();
        let vault = VaultManager::for_test(false);
        assert!(clear_password(dir.path(), &vault).is_err());
        assert!(!has_password(dir.path(), &vault));
        assert!(!std::fs::read_to_string(&path).unwrap().contains("pw"));
        assert!(clear_password(dir.path(), &vault).is_err(), "still there");
    }
}
