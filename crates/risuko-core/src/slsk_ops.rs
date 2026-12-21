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

pub fn save_password(
    config_dir: &Path,
    vault: &VaultManager,
    password: &str,
) -> Result<(), String> {
    if password.is_empty() {
        return Err("The Soulseek password cannot be empty".into());
    }
    let credentials = json!({ "password": password });
    let path = fallback_path(config_dir);
    if vault.enabled() && vault.put(VAULT_KEY, &credentials).is_ok() {
        return remove_fallback(&path);
    }
    with_fallback_lock(&path, || {
        risuko_engine::traits::write_file_atomically_with(
            &path,
            credentials.to_string().as_bytes(),
            set_owner_only_permissions,
        )
    })
}

fn remove_fallback(path: &Path) -> Result<(), String> {
    with_fallback_lock(path, || match std::fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.to_string()),
    })
}

pub fn clear_password(config_dir: &Path, vault: &VaultManager) -> Result<(), String> {
    remove_fallback(&fallback_path(config_dir))?;
    if vault.enabled() {
        vault.remove(VAULT_KEY)?;
    }
    Ok(())
}

pub fn has_password(config_dir: &Path, vault: &VaultManager) -> bool {
    if FileCredentialResolver::new(config_dir).password().is_some() {
        return true;
    }
    vault.enabled() && matches!(vault.get(VAULT_KEY), Ok(Some(_)))
}
