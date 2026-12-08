use std::path::PathBuf;
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use base64::Engine as _;
use rand::RngExt;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

pub const DEFAULT_SYNC_SERVER_URL: &str = "https://api.risuko.app";
const SYNC_CLIENT_VERSION: &str = "2";
const PENDING_LOGIN_TTL_MS: u64 = 15 * 60 * 1000;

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

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PendingLogin {
    secret: String,
    expires_at: u64,
}

fn is_loopback_host(url: &risuko_http::Url) -> bool {
    let Some(host) = url.host_str() else {
        return false;
    };
    let lower = host.to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") {
        return true;
    }
    host.trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

pub fn sends_token_unencrypted(raw: &str) -> bool {
    let trimmed = raw.trim();
    let lower = trimmed.to_ascii_lowercase();
    if !lower.starts_with("http://") {
        return false;
    }
    risuko_http::Url::parse(trimmed)
        .ok()
        .is_some_and(|u| u.scheme() == "http" && !is_loopback_host(&u))
}

pub fn normalize_sync_server_url(raw: Option<&str>) -> String {
    let trimmed = raw.unwrap_or_default().trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return DEFAULT_SYNC_SERVER_URL.to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    let candidate = if lower.starts_with("http://") || lower.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let Ok(mut parsed) = risuko_http::Url::parse(&candidate) else {
        return DEFAULT_SYNC_SERVER_URL.to_string();
    };
    if parsed.scheme() == "http" && !is_loopback_host(&parsed) {
        let _ = parsed.set_scheme("https");
    }
    parsed.to_string().trim_end_matches('/').to_string()
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

fn sha256_base64url(input: &str) -> String {
    let digest = Sha256::digest(input.as_bytes());
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(digest)
}

fn random_secret() -> String {
    let bytes: [u8; 32] = rand::rng().random();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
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
        let pending_login = pending_path
            .as_ref()
            .and_then(|path| load_pending_login_file(path));
        Self {
            http,
            pending_path,
            inner: Mutex::new(AuthInner {
                server_url: normalize_sync_server_url(Some(&server_url)),
                token: token.filter(|t| !t.trim().is_empty()),
                user: None,
                server_config: None,
                pending_login,
            }),
        }
    }

    pub fn set_server_url(&self, raw: Option<&str>) {
        let next = normalize_sync_server_url(raw);
        let changed = if let Ok(mut guard) = self.inner.lock() {
            let changed = guard.server_url != next;
            guard.server_url = next;
            guard.server_config = None;
            if changed {
                guard.token = None;
                guard.user = None;
                guard.pending_login = None;
            }
            changed
        } else {
            false
        };
        if changed {
            self.clear_pending_login();
        }
    }

    pub fn set_token(&self, token: Option<String>) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.token = token.filter(|t| !t.trim().is_empty());
            if guard.token.is_none() {
                guard.user = None;
            }
        }
    }

    pub fn has_pending_login(&self) -> bool {
        self.read_valid_pending_secret().is_some()
    }

    pub fn token(&self) -> Option<String> {
        self.inner.lock().ok().and_then(|g| g.token.clone())
    }

    pub fn server_url(&self) -> String {
        self.inner
            .lock()
            .map(|g| g.server_url.clone())
            .unwrap_or_else(|_| DEFAULT_SYNC_SERVER_URL.to_string())
    }

    pub fn snapshot(&self) -> AuthStateSnapshot {
        match self.inner.lock() {
            Ok(g) => AuthStateSnapshot {
                user: g.user.clone(),
                is_logged_in: g.token.is_some(),
                server_url: g.server_url.clone(),
                server_config: g.server_config.clone(),
            },
            Err(_) => AuthStateSnapshot {
                user: None,
                is_logged_in: false,
                server_url: DEFAULT_SYNC_SERVER_URL.to_string(),
                server_config: None,
            },
        }
    }

    pub fn headers_for_token(token: &str) -> Vec<(&'static str, String)> {
        vec![
            ("Authorization", format!("Bearer {token}")),
            ("X-Risuko-Client", SYNC_CLIENT_VERSION.to_string()),
        ]
    }

    pub fn auth_headers(&self) -> Vec<(&'static str, String)> {
        let Some(token) = self.token() else {
            return Vec::new();
        };
        Self::headers_for_token(&token)
    }

    pub fn begin_login_challenge(&self) -> String {
        let (secret, pending) = {
            let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
            let now = now_ms();
            let secret = match guard.pending_login.as_ref() {
                Some(p) if p.expires_at > now => p.secret.clone(),
                _ => random_secret(),
            };
            let pending = PendingLogin {
                secret: secret.clone(),
                expires_at: now + PENDING_LOGIN_TTL_MS,
            };
            guard.pending_login = Some(pending.clone());
            (secret, pending)
        };
        if let Some(ref path) = self.pending_path {
            save_pending_login_file(path, &pending);
        }
        sha256_base64url(&secret)
    }

    fn read_valid_pending_secret(&self) -> Option<String> {
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let now = now_ms();
        if let Some(p) = guard.pending_login.as_ref() {
            if p.expires_at > now {
                return Some(p.secret.clone());
            }
            guard.pending_login = None;
        }
        if let Some(ref path) = self.pending_path {
            if let Some(loaded) = load_pending_login_file(path) {
                let secret = loaded.secret.clone();
                guard.pending_login = Some(loaded);
                return Some(secret);
            }
            let _ = std::fs::remove_file(path);
        }
        None
    }

    fn clear_pending_login(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.pending_login = None;
        }
        if let Some(ref path) = self.pending_path {
            let _ = std::fs::remove_file(path);
        }
    }

    pub fn github_oauth_url(&self) -> String {
        let challenge = self.begin_login_challenge();
        format!("{}/auth/github?challenge={challenge}", self.server_url())
    }

    pub async fn fetch_server_config(&self) -> Result<ServerAuthConfig, String> {
        let url = self.server_url();
        let resp = self
            .http
            .get(format!("{url}/config"))
            .header("X-Risuko-Client", SYNC_CLIENT_VERSION)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !resp.status().is_success() {
            return Err(format!("Server config returned HTTP {}", resp.status()));
        }
        let data: Value = resp.json().await.map_err(|e| e.to_string())?;
        let cfg = ServerAuthConfig {
            email: data
                .get("authMethods")
                .and_then(|a| a.get("email"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            github: data
                .get("authMethods")
                .and_then(|a| a.get("github"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            login_handoff: data
                .get("loginHandoff")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        };
        if let Ok(mut guard) = self.inner.lock() {
            if guard.server_url == url {
                guard.server_config = Some(cfg.clone());
            }
        }
        Ok(cfg)
    }

    pub async fn request_otp(&self, email: &str, locale: &str) -> Result<bool, String> {
        let challenge = self.begin_login_challenge();
        let url = format!("{}/auth/magic-link", self.server_url());
        let resp = self
            .http
            .post(&url)
            .header("X-Risuko-Client", SYNC_CLIENT_VERSION)
            .json(&json!({
                "email": email.trim(),
                "locale": locale,
                "challenge": challenge,
            }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status();
        let data: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(data
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Failed to send verification code")
                .to_string());
        }
        Ok(data
            .get("linkOnly")
            .and_then(Value::as_bool)
            .unwrap_or(false))
    }

    pub async fn verify_otp(&self, email: &str, code: &str) -> Result<(String, SyncUser), String> {
        let secret = self.read_valid_pending_secret();
        let handoff_required = self
            .inner
            .lock()
            .ok()
            .and_then(|g| g.server_config.as_ref().map(|c| c.login_handoff))
            .unwrap_or(false);
        if handoff_required && secret.is_none() {
            return Err("Login session expired, please request a new code".to_string());
        }
        let url = format!("{}/auth/verify-otp", self.server_url());
        let resp = self
            .http
            .post(&url)
            .header("X-Risuko-Client", SYNC_CLIENT_VERSION)
            .json(&json!({
                "email": email.trim(),
                "code": code.trim(),
                "secret": secret,
            }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status();
        let data: Value = resp.json().await.unwrap_or(Value::Null);
        if !status.is_success() {
            return Err(data
                .get("error")
                .and_then(Value::as_str)
                .unwrap_or("Verification failed")
                .to_string());
        }
        let token = data
            .get("token")
            .and_then(Value::as_str)
            .ok_or("Missing auth token in response")?
            .to_string();
        let user: SyncUser =
            serde_json::from_value(data.get("user").cloned().unwrap_or(Value::Null))
                .map_err(|e| format!("Invalid user payload: {e}"))?;
        self.apply_signed_in(token.clone(), user.clone());
        Ok((token, user))
    }

    pub async fn complete_github_login(&self, code: &str) -> (LinkLoginOutcome, Option<String>) {
        let Some(secret) = self.read_valid_pending_secret() else {
            return (LinkLoginOutcome::Ignored, None);
        };
        if code.trim().is_empty() {
            return (LinkLoginOutcome::Failed, None);
        }
        let url = format!("{}/auth/exchange", self.server_url());
        let Ok(resp) = self
            .http
            .post(&url)
            .header("X-Risuko-Client", SYNC_CLIENT_VERSION)
            .json(&json!({ "code": code.trim(), "secret": secret }))
            .send()
            .await
        else {
            return (LinkLoginOutcome::Failed, None);
        };
        if !resp.status().is_success() {
            return (LinkLoginOutcome::Failed, None);
        }
        let Ok(data) = resp.json::<Value>().await else {
            return (LinkLoginOutcome::Failed, None);
        };
        let Some(token) = data
            .get("token")
            .and_then(Value::as_str)
            .map(str::to_string)
        else {
            return (LinkLoginOutcome::Failed, None);
        };
        let Ok(user) =
            serde_json::from_value::<SyncUser>(data.get("user").cloned().unwrap_or(Value::Null))
        else {
            return (LinkLoginOutcome::Failed, None);
        };
        self.apply_signed_in(token.clone(), user);
        (LinkLoginOutcome::SignedIn, Some(token))
    }

    pub async fn fetch_me(&self) -> Result<Option<SyncUser>, String> {
        let Some(token) = self.token() else {
            return Ok(None);
        };
        let url = format!("{}/auth/me", self.server_url());
        let resp = self
            .http
            .get(&url)
            .header("Authorization", format!("Bearer {token}"))
            .header("X-Risuko-Client", SYNC_CLIENT_VERSION)
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = resp.status().as_u16();
        if status == 401 || status == 403 {
            self.clear_local_if_token_matches(&token);
            return Ok(None);
        }
        if !resp.status().is_success() {
            return Err(format!("GET /auth/me failed with HTTP {status}"));
        }
        let user: SyncUser = resp.json().await.map_err(|e| e.to_string())?;
        if let Ok(mut guard) = self.inner.lock() {
            if guard.token.as_deref() == Some(token.as_str()) {
                guard.user = Some(user.clone());
            }
        }
        Ok(Some(user))
    }

    pub async fn logout(&self) {
        if let Some(token) = self.token() {
            let url = format!("{}/auth/logout", self.server_url());
            let _ = self
                .http
                .post(&url)
                .header("Authorization", format!("Bearer {token}"))
                .header("X-Risuko-Client", SYNC_CLIENT_VERSION)
                .json(&json!({}))
                .send()
                .await;
        }
        self.clear_local();
    }

    fn apply_signed_in(&self, token: String, user: SyncUser) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.token = Some(token);
            guard.user = Some(user);
            guard.pending_login = None;
        }
        if let Some(ref path) = self.pending_path {
            let _ = std::fs::remove_file(path);
        }
    }

    pub fn clear_local(&self) {
        if let Ok(mut guard) = self.inner.lock() {
            guard.token = None;
            guard.user = None;
            guard.pending_login = None;
        }
        self.clear_pending_login();
    }

    pub fn clear_local_if_token_matches(&self, token: &str) -> bool {
        let cleared = if let Ok(mut guard) = self.inner.lock() {
            if guard.token.as_deref() == Some(token) {
                guard.token = None;
                guard.user = None;
                guard.pending_login = None;
                true
            } else {
                false
            }
        } else {
            false
        };
        if cleared {
            self.clear_pending_login();
        }
        cleared
    }
}

fn load_pending_login_file(path: &std::path::Path) -> Option<PendingLogin> {
    let raw = std::fs::read_to_string(path).ok()?;
    let pending: PendingLogin = serde_json::from_str(&raw).ok()?;
    if pending.expires_at > now_ms() && !pending.secret.is_empty() {
        Some(pending)
    } else {
        let _ = std::fs::remove_file(path);
        None
    }
}

fn save_pending_login_file(path: &std::path::Path, pending: &PendingLogin) {
    if let Some(parent) = path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }
    if let Ok(json) = serde_json::to_string(pending) {
        if std::fs::write(path, json).is_ok() {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_server_url_and_builds_pkce_challenge() {
        assert_eq!(normalize_sync_server_url(None), DEFAULT_SYNC_SERVER_URL);
        assert_eq!(
            normalize_sync_server_url(Some("https://sync.example.com/")),
            "https://sync.example.com"
        );
        let client = CloudAuthClient::new("https://sync.example.com".into(), None);
        let url = client.github_oauth_url();
        assert!(url.starts_with("https://sync.example.com/auth/github?challenge="));
    }

    #[test]
    fn persists_pending_login_across_client_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("pending-login.json");
        let first = CloudAuthClient::with_pending_file(
            "https://sync.example.com".into(),
            None,
            file.clone(),
        );
        let challenge1 = first.begin_login_challenge();
        assert!(file.exists());

        let second = CloudAuthClient::with_pending_file(
            "https://sync.example.com".into(),
            None,
            file.clone(),
        );
        let secret = second.read_valid_pending_secret().expect("reloaded secret");
        assert_eq!(sha256_base64url(&secret), challenge1);
        assert_eq!(
            second.read_valid_pending_secret().as_deref(),
            Some(secret.as_str())
        );

        second.clear_local();
        assert!(!file.exists());
    }

    #[test]
    fn normalizes_uppercase_scheme_and_matches_token_on_clear() {
        assert_eq!(
            normalize_sync_server_url(Some("HTTPS://Sync.Example.com/")),
            "https://sync.example.com"
        );
        assert_eq!(
            normalize_sync_server_url(Some("HTTP://127.0.0.1:8787/")),
            "http://127.0.0.1:8787"
        );
        assert_eq!(
            normalize_sync_server_url(Some("HTTP://Sync.Example.com/")),
            "https://sync.example.com"
        );

        let client = CloudAuthClient::new("https://sync.example.com".into(), Some("tok-1".into()));
        assert!(!client.clear_local_if_token_matches("tok-other"));
        assert_eq!(client.token().as_deref(), Some("tok-1"));
        assert!(client.clear_local_if_token_matches("tok-1"));
        assert_eq!(client.token(), None);
    }
}
