use std::fs::OpenOptions;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};

use risuko_engine::config::ConfigManager;
use risuko_engine::engine::options::EngineOptions;
use risuko_engine::engine::usenet::{
    NntpConnection, UsenetCredentialResolver, UsenetCredentials, UsenetProviderProfile,
};
use serde_json::{json, Map, Value};

use crate::vault::VaultManager;

fn credential_key(profile_id: &str) -> String {
    format!("usenet:{profile_id}")
}

pub struct VaultCredentialResolver {
    vault: Arc<VaultManager>,
    fallback: risuko_engine::engine::FileUsenetCredentialResolver,
}

impl VaultCredentialResolver {
    pub fn with_config_dir(vault: Arc<VaultManager>, config_dir: PathBuf) -> Self {
        Self {
            vault,
            fallback: risuko_engine::engine::FileUsenetCredentialResolver::new(config_dir),
        }
    }
}

impl UsenetCredentialResolver for VaultCredentialResolver {
    fn resolve<'a>(
        &'a self,
        profile_id: &'a str,
    ) -> risuko_engine::engine::usenet::ResolveFuture<'a> {
        Box::pin(async move {
            let fallback = self.fallback.resolve(profile_id).await;
            if let Ok(Some(credentials)) = fallback {
                return Ok(Some(credentials));
            }
            let lookup = {
                let vault = self.vault.clone();
                let key = credential_key(profile_id);
                tokio::task::spawn_blocking(move || vault.enabled().then(|| vault.get(&key))).await
            };
            if let Ok(Some(Ok(Some(value)))) = lookup {
                let username = value
                    .get("username")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                let password = value
                    .get("password")
                    .and_then(Value::as_str)
                    .map(str::to_string);
                return Ok(Some(UsenetCredentials { username, password }));
            }
            fallback
        })
    }
}

static FALLBACK_MUTEX: LazyLock<Mutex<()>> = LazyLock::new(|| Mutex::new(()));

fn load_fallback(path: &Path) -> Result<Map<String, Value>, String> {
    match std::fs::read_to_string(path) {
        Ok(data) => serde_json::from_str(&data).map_err(|e| e.to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Map::new()),
        Err(e) => Err(e.to_string()),
    }
}

pub(crate) fn with_fallback_lock<T>(
    path: &Path,
    op: impl FnOnce() -> Result<T, String>,
) -> Result<T, String> {
    let _guard = FALLBACK_MUTEX
        .lock()
        .map_err(|_| "Credential fallback lock poisoned".to_string())?;
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let lock_path = path.with_file_name(format!(
        ".{}.lock",
        path.file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("credentials")
    ));
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)
        .map_err(|e| e.to_string())?;
    lock_file.lock().map_err(|e| e.to_string())?;
    let res = op();
    let _ = lock_file.unlock();
    res
}

#[cfg(unix)]
pub(crate) fn set_owner_only_permissions(path: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(path, PermissionsExt::from_mode(0o600)).map_err(|e| e.to_string())
}

#[cfg(windows)]
pub(crate) fn set_owner_only_permissions(path: &Path) -> Result<(), String> {
    let username = std::env::var("USERNAME")
        .map_err(|_| "Windows user name is unavailable for credential ACL".to_string())?;
    let status = std::process::Command::new("icacls")
        .arg(path)
        .args(["/inheritance:r", "/grant:r"])
        .arg(format!("{username}:F"))
        .status()
        .map_err(|e| format!("apply credential ACL: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("icacls exited with status {status}"))
    }
}

#[cfg(not(any(unix, windows)))]
pub(crate) fn set_owner_only_permissions(_path: &Path) -> Result<(), String> {
    Ok(())
}

fn save_fallback(path: &Path, profile_id: &str, credentials: &Value) -> Result<(), String> {
    with_fallback_lock(path, || {
        let mut entries = load_fallback(path)?;
        entries.insert(profile_id.to_string(), credentials.clone());
        let data = serde_json::to_string_pretty(&entries).map_err(|e| e.to_string())?;
        risuko_engine::traits::write_file_atomically_with(
            path,
            data.as_bytes(),
            set_owner_only_permissions,
        )
    })
}

fn remove_fallback(path: &Path, profile_id: &str) -> Result<(), String> {
    with_fallback_lock(path, || {
        let mut entries = load_fallback(path)?;
        if entries.remove(profile_id).is_none() && !entries.is_empty() {
            return Ok(());
        }
        if entries.is_empty() {
            match std::fs::remove_file(path) {
                Ok(()) => Ok(()),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
                Err(e) => Err(e.to_string()),
            }
        } else {
            let data = serde_json::to_string_pretty(&entries).map_err(|e| e.to_string())?;
            risuko_engine::traits::write_file_atomically_with(
                path,
                data.as_bytes(),
                set_owner_only_permissions,
            )
        }
    })
}

fn saved_server_matches(
    saved: &[UsenetProviderProfile],
    requested: &UsenetProviderProfile,
) -> bool {
    saved.iter().any(|p| {
        p.id == requested.id
            && p.deleted_at.is_none()
            && p.host.trim().eq_ignore_ascii_case(requested.host.trim())
            && p.port == requested.port
            && p.security_mode == requested.security_mode
    })
}

pub fn save_credentials(
    config_dir: &Path,
    vault: &VaultManager,
    profile_id: &str,
    username: Option<String>,
    password: Option<String>,
) -> Result<(), String> {
    if profile_id.trim().is_empty() {
        return Err("Usenet profile id is required".into());
    }
    let credentials = json!({
        "username": username.filter(|v| !v.is_empty()),
        "password": password.filter(|v| !v.is_empty()),
    });
    let fallback_path = risuko_engine::engine::usenet_credential_fallback_path(config_dir);
    if vault.enabled() {
        remove_fallback(&fallback_path, profile_id)?;
        if vault.put(&credential_key(profile_id), &credentials).is_ok() {
            return Ok(());
        }
    }
    save_fallback(&fallback_path, profile_id, &credentials)
}

pub fn remove_credentials(
    config_dir: &Path,
    vault: &VaultManager,
    profile_id: &str,
) -> Result<(), String> {
    let fallback_path = risuko_engine::engine::usenet_credential_fallback_path(config_dir);
    let vault_err = if vault.enabled() {
        vault.remove(&credential_key(profile_id)).err()
    } else {
        None
    };
    let fb_res = remove_fallback(&fallback_path, profile_id);
    if let Some(err) = vault_err {
        return Err(err);
    }
    fb_res
}

pub fn has_credentials(
    config_dir: &Path,
    vault: &VaultManager,
    profile_id: &str,
) -> Result<bool, String> {
    let in_vault = if vault.enabled() {
        vault.get(&credential_key(profile_id))
    } else {
        Ok(None)
    };
    if matches!(in_vault, Ok(Some(_))) {
        return Ok(true);
    }
    let fallback_path = risuko_engine::engine::usenet_credential_fallback_path(config_dir);
    let is_in_file = load_fallback(&fallback_path)?.contains_key(profile_id);
    // A vault that cannot be read may still hold the login
    in_vault
        .map(|_| is_in_file)
        .or_else(|error| if is_in_file { Ok(true) } else { Err(error) })
}

pub async fn test_profile(
    config: &Mutex<ConfigManager>,
    vault: &Arc<VaultManager>,
    profile: UsenetProviderProfile,
    inline_credentials: Option<UsenetCredentials>,
) -> Result<String, String> {
    let (config_dir, saved, http_proxy) = {
        let cfg = config
            .lock()
            .map_err(|_| "Configuration lock poisoned".to_string())?;
        let saved = risuko_engine::engine::usenet::profiles_from_options(cfg.get_user_config())
            .unwrap_or_default();
        let options = EngineOptions::from_config(cfg.get_system_config(), cfg.get_user_config());
        let server = options.get_str("all-proxy").unwrap_or("").trim();
        let proxy = if server.is_empty() {
            None
        } else {
            let p = risuko_http::Proxy::all(server)
                .map_err(|e| format!("Invalid HTTP profile proxy: {e}"))?;
            let bypass = options.get_str("no-proxy").unwrap_or("");
            Some(
                risuko_http::ProxyConnector::from_proxy(p)
                    .with_no_proxy(risuko_http::NoProxy::parse(bypass)),
            )
        };
        (cfg.config_dir().to_path_buf(), saved, proxy)
    };

    let inline = inline_credentials.and_then(|c| {
        let username = c.username.filter(|s| !s.is_empty());
        let password = c.password.filter(|s| !s.is_empty());
        if username.is_some() || password.is_some() {
            Some(UsenetCredentials { username, password })
        } else {
            None
        }
    });

    let credentials = if inline.is_some() {
        inline
    } else if saved_server_matches(&saved, &profile) {
        VaultCredentialResolver::with_config_dir(vault.clone(), config_dir)
            .resolve(&profile.id)
            .await?
    } else {
        None
    };

    let _lease = match risuko_engine::engine::get_manager().await {
        Some(mgr) => Some(
            mgr.try_acquire_usenet_profile_connection(&profile)?
                .ok_or_else(|| {
                    "The provider's configured connection capacity is currently in use".to_string()
                })?,
        ),
        None => None,
    };

    let mut conn = NntpConnection::connect_with_proxy(&profile, credentials, http_proxy.as_ref())
        .await
        .map_err(|e| e.to_string())?;
    conn.capabilities().await.map_err(|e| e.to_string())?;
    Ok("ok".into())
}
