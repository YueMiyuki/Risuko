mod login;
mod pending;
mod url;

use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use url::{normalize_sync_server_url, sends_token_unencrypted, DEFAULT_SYNC_SERVER_URL};

use pending::PendingLogin;

const SYNC_CLIENT_VERSION: &str = "2";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct SyncUser {
    pub id: String,
    pub email: Option<String>,
    pub github_username: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ServerAuthConfig {
    pub email: bool,
    pub github: bool,
    pub login_handoff: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AuthStateSnapshot {
    pub user: Option<SyncUser>,
    pub is_logged_in: bool,
    pub server_url: String,
    pub server_config: Option<ServerAuthConfig>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LinkLoginOutcome {
    SignedIn,
    Failed,
    Ignored,
}

pub struct CloudAuthClient {
    http: risuko_http::Client,
    pending_path: Option<PathBuf>,
    inner: Mutex<AuthInner>,
}

struct AuthInner {
    server_url: String,
    token: Option<String>,
    user: Option<SyncUser>,
    server_config: Option<ServerAuthConfig>,
    pending_login: Option<PendingLogin>,
}

impl AuthInner {
    fn sign_out(&mut self) {
        self.token = None;
        self.user = None;
        self.pending_login = None;
    }
}

fn non_blank(token: Option<String>) -> Option<String> {
    token.filter(|t| !t.trim().is_empty())
}

impl CloudAuthClient {
    pub fn new(server_url: String, token: Option<String>) -> Self {
        Self::build(server_url, token, None)
    }

    pub fn with_pending_file(
        server_url: String,
        token: Option<String>,
        pending_path: PathBuf,
    ) -> Self {
        Self::build(server_url, token, Some(pending_path))
    }

    fn build(server_url: String, token: Option<String>, pending_path: Option<PathBuf>) -> Self {
        let http = risuko_http::Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .expect("http client");
        let pending_login = pending_path.as_deref().and_then(pending::load);
        Self {
            http,
            pending_path,
            inner: Mutex::new(AuthInner {
                server_url: normalize_sync_server_url(Some(&server_url)),
                token: non_blank(token),
                user: None,
                server_config: None,
                pending_login,
            }),
        }
    }

    // Every change to the state is a plain assignment, so a poisoned lock holds sound data
    fn inner(&self) -> MutexGuard<'_, AuthInner> {
        self.inner.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn set_server_url(&self, raw: Option<&str>) {
        let next = normalize_sync_server_url(raw);
        let changed = {
            let mut inner = self.inner();
            let changed = inner.server_url != next;
            inner.server_url = next;
            inner.server_config = None;
            if changed {
                inner.sign_out();
            }
            changed
        };
        if changed {
            self.remove_pending_file();
        }
    }

    pub fn set_token(&self, token: Option<String>) {
        let mut inner = self.inner();
        inner.token = non_blank(token);
        if inner.token.is_none() {
            inner.user = None;
        }
    }

    pub fn token(&self) -> Option<String> {
        self.inner().token.clone()
    }

    pub fn server_url(&self) -> String {
        self.inner().server_url.clone()
    }

    pub fn snapshot(&self) -> AuthStateSnapshot {
        let inner = self.inner();
        AuthStateSnapshot {
            user: inner.user.clone(),
            is_logged_in: inner.token.is_some(),
            server_url: inner.server_url.clone(),
            server_config: inner.server_config.clone(),
        }
    }

    pub fn headers_for_token(token: &str) -> Vec<(&'static str, String)> {
        vec![
            ("Authorization", format!("Bearer {token}")),
            ("X-Risuko-Client", SYNC_CLIENT_VERSION.to_string()),
        ]
    }

    pub fn auth_headers(&self) -> Vec<(&'static str, String)> {
        match self.token() {
            Some(token) => Self::headers_for_token(&token),
            None => Vec::new(),
        }
    }

    pub fn clear_local(&self) {
        self.inner().sign_out();
        self.remove_pending_file();
    }

    pub fn clear_local_if_token_matches(&self, token: &str) -> bool {
        let matches = {
            let mut inner = self.inner();
            let matches = inner.token.as_deref() == Some(token);
            if matches {
                inner.sign_out();
            }
            matches
        };
        if matches {
            self.remove_pending_file();
        }
        matches
    }
}

#[cfg(test)]
mod tests;
