use std::path::{Path, PathBuf};
use std::sync::Arc;

use risuko_util::sync::RwLock;
use serde_json::Value;

pub const CREDENTIALS_FILE: &str = "slsk-credentials.json";

pub trait SlskCredentialResolver: Send + Sync {
    fn password(&self) -> Option<String>;

    // Answers whether there is a password without unlocking anything, when that can be told
    fn has_password_hint(&self) -> Option<bool> {
        None
    }
}

pub(super) static RESOLVER: RwLock<Option<Arc<dyn SlskCredentialResolver>>> = RwLock::new(None);

pub fn set_credential_resolver(resolver: Option<Arc<dyn SlskCredentialResolver>>) {
    *RESOLVER.write() = resolver;
}

pub(crate) fn ensure_file_credential_resolver(config_dir: &Path) {
    RESOLVER
        .write()
        .get_or_insert_with(|| Arc::new(FileCredentialResolver::new(config_dir)));
}

fn resolver() -> Option<Arc<dyn SlskCredentialResolver>> {
    RESOLVER.read().clone()
}

pub(super) async fn password() -> Option<String> {
    tokio::task::spawn_blocking(|| {
        resolver()
            .and_then(|resolver| resolver.password())
            .filter(|password| !password.is_empty())
    })
    .await
    .ok()
    .flatten()
}

pub(super) async fn has_password() -> bool {
    tokio::task::spawn_blocking(|| {
        resolver().is_some_and(|resolver| {
            resolver.has_password_hint().unwrap_or_else(|| {
                resolver
                    .password()
                    .is_some_and(|password| !password.is_empty())
            })
        })
    })
    .await
    .unwrap_or(false)
}

pub struct FileCredentialResolver {
    path: PathBuf,
}

impl FileCredentialResolver {
    pub fn new(config_dir: impl AsRef<Path>) -> Self {
        Self {
            path: config_dir.as_ref().join(CREDENTIALS_FILE),
        }
    }
}

impl SlskCredentialResolver for FileCredentialResolver {
    fn password(&self) -> Option<String> {
        let data = std::fs::read_to_string(&self.path).ok()?;
        let value: Value = serde_json::from_str(&data).ok()?;
        value
            .get("password")?
            .as_str()
            .filter(|password| !password.is_empty())
            .map(str::to_string)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn credential_file_resolver_reads_non_empty_password_only() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join(CREDENTIALS_FILE),
            r#"{"password":"pw","other":1}"#,
        )
        .unwrap();
        let resolver = FileCredentialResolver::new(dir.path());
        assert_eq!(resolver.password().as_deref(), Some("pw"));
        std::fs::write(dir.path().join(CREDENTIALS_FILE), r#"{"password":""}"#).unwrap();
        assert_eq!(resolver.password(), None);
        assert_eq!(FileCredentialResolver::new("/missing").password(), None);
    }
}
