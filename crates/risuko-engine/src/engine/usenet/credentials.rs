use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use serde_json::Value;
use tokio::sync::RwLock;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UsenetCredentials {
    pub username: Option<String>,
    pub password: Option<String>,
}

pub type ResolveFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Option<UsenetCredentials>, String>> + Send + 'a>>;

pub trait UsenetCredentialResolver: Send + Sync {
    fn resolve<'a>(&'a self, profile_id: &'a str) -> ResolveFuture<'a>;
}

static RESOLVER: RwLock<Option<Arc<dyn UsenetCredentialResolver>>> = RwLock::const_new(None);

pub async fn set_usenet_credential_resolver(resolver: Arc<dyn UsenetCredentialResolver>) {
    *RESOLVER.write().await = Some(resolver);
}

pub(crate) async fn set_file_usenet_credential_resolver(config_dir: impl Into<PathBuf>) {
    set_usenet_credential_resolver(Arc::new(FileUsenetCredentialResolver::new(config_dir))).await;
}

// Leaves the vault resolver of an application in place
pub(crate) async fn ensure_file_usenet_credential_resolver(config_dir: impl Into<PathBuf>) {
    RESOLVER
        .write()
        .await
        .get_or_insert_with(|| Arc::new(FileUsenetCredentialResolver::new(config_dir)));
}

pub async fn usenet_credential_resolver() -> Arc<dyn UsenetCredentialResolver> {
    RESOLVER
        .read()
        .await
        .clone()
        .unwrap_or_else(|| Arc::new(NoCredentials))
}

pub fn usenet_credential_fallback_path(config_dir: &Path) -> PathBuf {
    config_dir.join("usenet-credentials.json")
}

pub(super) struct NoCredentials;

impl UsenetCredentialResolver for NoCredentials {
    fn resolve<'a>(&'a self, _profile_id: &'a str) -> ResolveFuture<'a> {
        Box::pin(async { Ok(None) })
    }
}

pub struct FileUsenetCredentialResolver {
    path: PathBuf,
}

impl FileUsenetCredentialResolver {
    pub fn new(config_dir: impl Into<PathBuf>) -> Self {
        Self {
            path: usenet_credential_fallback_path(&config_dir.into()),
        }
    }
}

impl UsenetCredentialResolver for FileUsenetCredentialResolver {
    fn resolve<'a>(&'a self, profile_id: &'a str) -> ResolveFuture<'a> {
        Box::pin(async move {
            let text = match tokio::fs::read_to_string(&self.path).await {
                Ok(text) => text,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(format!("Failed to read Usenet credentials: {error}")),
            };
            let root: Value = serde_json::from_str(&text)
                .map_err(|error| format!("Failed to parse Usenet credentials: {error}"))?;
            let field = |key: &str| {
                root.get(profile_id)?
                    .get(key)?
                    .as_str()
                    .filter(|value| !value.is_empty())
                    .map(str::to_string)
            };
            let (username, password) = (field("username"), field("password"));
            Ok((username.is_some() || password.is_some())
                .then_some(UsenetCredentials { username, password }))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn file_resolver_reads_durable_credentials() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            usenet_credential_fallback_path(dir.path()),
            br#"{"primary":{"username":"alice","password":"secret"}}"#,
        )
        .unwrap();

        let resolver = FileUsenetCredentialResolver::new(dir.path());
        let credentials = resolver.resolve("primary").await.unwrap().unwrap();
        assert_eq!(credentials.username.as_deref(), Some("alice"));
        assert_eq!(credentials.password.as_deref(), Some("secret"));
        assert!(resolver.resolve("missing").await.unwrap().is_none());
    }
}
