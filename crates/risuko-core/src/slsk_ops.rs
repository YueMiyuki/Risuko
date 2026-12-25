use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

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
    path: PathBuf,
}

impl VaultSlskResolver {
    pub fn new(vault: Arc<VaultManager>, config_dir: PathBuf) -> Self {
        Self {
            vault,
            path: fallback_path(&config_dir),
            fallback: FileCredentialResolver::new(config_dir),
        }
    }

    fn password_or(&self, keychain: impl FnOnce() -> Option<String>) -> Option<String> {
        let _stores = lock_stores();
        if let Some(password) = self.fallback.password() {
            return Some(password);
        }
        // A copy that could not be removed must not sign in again
        if is_forgotten(&self.path) {
            return None;
        }
        keychain().filter(|password| !password.is_empty())
    }
}

impl SlskCredentialResolver for VaultSlskResolver {
    fn password(&self) -> Option<String> {
        self.password_or(|| {
            if !self.vault.enabled() {
                return None;
            }
            let value = self.vault.get(VAULT_KEY).ok().flatten()?;
            value
                .get("password")
                .and_then(Value::as_str)
                .filter(|password| !password.is_empty())
                .map(str::to_string)
        })
    }

    fn has_password_hint(&self) -> Option<bool> {
        let _stores = lock_stores();
        if self.fallback.password().is_some() {
            return Some(true);
        }
        if is_forgotten(&self.path) {
            return Some(false);
        }
        Some(is_marked(&self.path, IN_KEYCHAIN) && self.vault.enabled())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasswordStore {
    Keychain,
    File,
}

// Set once a copy sits in the keychain, so forgetting cannot claim more than it removed
const IN_KEYCHAIN: &str = "keychain";
// Set when that copy could not be removed, until a new password is saved
const FORGOTTEN: &str = "forgotten";

// Save, forget, and reads span the keychain and the file, so they must not interleave
static STORES: Mutex<()> = Mutex::new(());

fn lock_stores() -> MutexGuard<'static, ()> {
    STORES.lock().unwrap_or_else(PoisonError::into_inner)
}

fn read_file(path: &Path) -> std::io::Result<Value> {
    let data = std::fs::read_to_string(path)?;
    Ok(serde_json::from_str(&data)?)
}

fn has_mark(value: &Value, mark: &str) -> bool {
    value.get(mark).and_then(Value::as_bool) == Some(true)
}

fn is_marked(path: &Path, mark: &str) -> bool {
    read_file(path).is_ok_and(|value| has_mark(&value, mark))
}

// A file that is there but cannot be understood may have held the mark
fn is_forgotten(path: &Path) -> bool {
    match read_file(path) {
        Ok(value) => !value.is_object() || has_mark(&value, FORGOTTEN),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

// Mirror is_forgotten so a corrupt or unreadable file cannot erase a keychain copy record
fn keychain_holds_a_copy(path: &Path) -> bool {
    match read_file(path) {
        Ok(value) => !value.is_object() || has_mark(&value, IN_KEYCHAIN),
        Err(error) => error.kind() != std::io::ErrorKind::NotFound,
    }
}

fn write_file_unlocked(path: &Path, contents: &Value) -> Result<(), String> {
    risuko_engine::traits::write_file_atomically_with(
        path,
        contents.to_string().as_bytes(),
        set_owner_only_permissions,
    )
}

pub fn save_password(
    config_dir: &Path,
    vault: &VaultManager,
    password: &str,
) -> Result<PasswordStore, String> {
    if password.is_empty() {
        return Err("The Soulseek password cannot be empty".into());
    }
    let _stores = lock_stores();
    let path = fallback_path(config_dir);
    with_fallback_lock(&path, || {
        let had_copy = keychain_holds_a_copy(&path);
        if vault.enabled() {
            // Noted before the keychain write, so a copy never exists without a record of it
            note_keychain_copy_unlocked(&path)?;
            if vault
                .put(VAULT_KEY, &json!({ "password": password }))
                .is_ok()
            {
                write_file_unlocked(&path, &json!({ IN_KEYCHAIN: true }))?;
                return Ok(PasswordStore::Keychain);
            }
        }
        let mut contents = json!({ "password": password });
        if had_copy {
            contents[IN_KEYCHAIN] = true.into();
        }
        write_file_unlocked(&path, &contents)?;
        Ok(PasswordStore::File)
    })
}

fn note_keychain_copy_unlocked(path: &Path) -> Result<(), String> {
    let forgotten = is_forgotten(path);
    let mut contents = read_file(path)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    contents[IN_KEYCHAIN] = true.into();
    if forgotten {
        contents[FORGOTTEN] = true.into();
    }
    write_file_unlocked(path, &contents)
}

fn remove_fallback_unlocked(path: &Path) -> Result<(), String> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    }
}

pub fn clear_password(config_dir: &Path, vault: &VaultManager) -> Result<(), String> {
    let _stores = lock_stores();
    let path = fallback_path(config_dir);
    with_fallback_lock(&path, || {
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
            Ok(()) => remove_fallback_unlocked(&path),
            Err(error) => {
                // Drops any password kept in the file, and remembers the copy still to be removed
                write_file_unlocked(&path, &json!({ IN_KEYCHAIN: true, FORGOTTEN: true }))?;
                Err(error)
            }
        }
    })
}

fn has_password_or(config_dir: &Path, keychain: impl FnOnce() -> bool) -> bool {
    let _stores = lock_stores();
    if FileCredentialResolver::new(config_dir).password().is_some() {
        return true;
    }
    !is_forgotten(&fallback_path(config_dir)) && keychain()
}

pub fn has_password(config_dir: &Path, vault: &VaultManager) -> bool {
    has_password_or(config_dir, || {
        vault.enabled()
            && vault
                .get(VAULT_KEY)
                .ok()
                .flatten()
                .and_then(|value| {
                    value
                        .get("password")
                        .and_then(Value::as_str)
                        .map(|password| !password.is_empty())
                })
                .unwrap_or(false)
    })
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
        note_keychain_copy_unlocked(&path).unwrap();
        assert!(keychain_holds_a_copy(&path));
        assert!(std::fs::read_to_string(&path).unwrap().contains("old"));
    }

    #[test]
    fn a_password_that_could_not_be_removed_is_not_used_until_one_is_saved() {
        let dir = tempfile::tempdir().unwrap();
        let path = fallback_path(dir.path());
        std::fs::write(&path, r#"{"keychain":true}"#).unwrap();
        let disabled = VaultManager::for_test(false);
        let resolver = VaultSlskResolver::new(
            Arc::new(VaultManager::for_test(false)),
            dir.path().to_path_buf(),
        );
        let kept = || Some("kept".to_string());
        assert_eq!(resolver.password_or(kept).as_deref(), Some("kept"));
        assert!(has_password_or(dir.path(), || true));

        assert!(clear_password(dir.path(), &disabled).is_err());
        assert_eq!(resolver.password_or(kept), None);
        assert!(!has_password_or(dir.path(), || true));

        save_password(dir.path(), &disabled, "new").unwrap();
        assert_eq!(resolver.password_or(kept).as_deref(), Some("new"));
        assert!(has_password_or(dir.path(), || false));
        assert!(!is_marked(&path, FORGOTTEN));
    }

    #[test]
    fn a_credentials_file_that_cannot_be_understood_keeps_the_keychain_unused() {
        let dir = tempfile::tempdir().unwrap();
        let path = fallback_path(dir.path());
        let vault = VaultManager::for_test(false);
        let resolver = VaultSlskResolver::new(
            Arc::new(VaultManager::for_test(false)),
            dir.path().to_path_buf(),
        );
        let kept = || Some("kept".to_string());
        assert_eq!(resolver.password_or(kept).as_deref(), Some("kept"));

        for broken in ["", "{\"forgotten\":tr", "[]"] {
            std::fs::write(&path, broken).unwrap();
            assert_eq!(resolver.password_or(kept), None, "{broken:?}");
            assert!(keychain_holds_a_copy(&path), "{broken:?}");
            assert!(
                clear_password(dir.path(), &vault).is_err(),
                "corrupt file must not let clear_password drop the keychain marker: {broken:?}"
            );
            assert_eq!(
                resolver.password_or(kept),
                None,
                "keychain password must stay forgotten after clear on corrupt file: {broken:?}"
            );
        }
        note_keychain_copy_unlocked(&path).unwrap();
        assert_eq!(resolver.password_or(kept), None, "until one is saved");

        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(resolver.password_or(kept), None, "unreadable");
        std::fs::remove_dir(&path).unwrap();

        std::fs::write(&path, "[]").unwrap();
        save_password(dir.path(), &vault, "new").unwrap();
        assert!(
            keychain_holds_a_copy(&path),
            "save over corrupt file preserves keychain copy marker"
        );
        assert_eq!(resolver.password_or(kept).as_deref(), Some("new"));
        assert!(clear_password(dir.path(), &vault).is_err());
        assert_eq!(resolver.password_or(kept), None);
    }

    #[test]
    fn saving_and_forgetting_wait_for_each_other() {
        let dir = tempfile::tempdir().unwrap();
        let held = lock_stores();
        std::thread::scope(|scope| {
            let save = scope.spawn(|| {
                save_password(dir.path(), &VaultManager::for_test(false), "pw").map(|_| ())
            });
            let clear = scope.spawn(|| clear_password(dir.path(), &VaultManager::for_test(false)));
            std::thread::sleep(std::time::Duration::from_millis(100));
            assert!(!save.is_finished() && !clear.is_finished());
            drop(held);
            save.join().unwrap().unwrap();
            clear.join().unwrap().unwrap();
        });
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
