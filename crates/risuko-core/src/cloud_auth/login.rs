use risuko_http::{RequestBuilder, Response};
use serde_json::{json, Value};

use super::{CloudAuthClient, LinkLoginOutcome, ServerAuthConfig, SyncUser, SYNC_CLIENT_VERSION};

// The server's own words for a refusal, when it sent any
async fn reply_or_error(response: Response, fallback: &str) -> Result<Value, String> {
    let is_success = response.status().is_success();
    let data: Value = response.json().await.unwrap_or(Value::Null);
    if is_success {
        return Ok(data);
    }
    Err(data["error"].as_str().unwrap_or(fallback).to_string())
}

fn session_from(data: &Value) -> Result<(String, SyncUser), String> {
    let token = data["token"]
        .as_str()
        .ok_or("Missing auth token in response")?
        .to_string();
    let user = serde_json::from_value(data["user"].clone())
        .map_err(|e| format!("Invalid user payload: {e}"))?;
    Ok((token, user))
}

impl CloudAuthClient {
    fn get(&self, server: &str, path: &str) -> RequestBuilder {
        self.http
            .get(format!("{server}{path}"))
            .header("X-Risuko-Client", SYNC_CLIENT_VERSION)
    }

    fn post(&self, path: &str) -> RequestBuilder {
        self.http
            .post(format!("{}{path}", self.server_url()))
            .header("X-Risuko-Client", SYNC_CLIENT_VERSION)
    }

    fn apply_signed_in(&self, token: String, user: SyncUser) {
        {
            let mut inner = self.inner();
            inner.token = Some(token);
            inner.user = Some(user);
            inner.pending_login = None;
        }
        self.remove_pending_file();
    }

    pub fn github_oauth_url(&self) -> String {
        let challenge = self.begin_login_challenge();
        format!("{}/auth/github?challenge={challenge}", self.server_url())
    }

    pub async fn fetch_server_config(&self) -> Result<ServerAuthConfig, String> {
        let server = self.server_url();
        let response = self
            .get(&server, "/config")
            .send()
            .await
            .map_err(|e| e.to_string())?;
        if !response.status().is_success() {
            return Err(format!("Server config returned HTTP {}", response.status()));
        }
        let data: Value = response.json().await.map_err(|e| e.to_string())?;
        let flag = |value: &Value| value.as_bool().unwrap_or(false);
        let config = ServerAuthConfig {
            email: flag(&data["authMethods"]["email"]),
            github: flag(&data["authMethods"]["github"]),
            login_handoff: flag(&data["loginHandoff"]),
        };
        let mut inner = self.inner();
        if inner.server_url == server {
            inner.server_config = Some(config.clone());
        }
        Ok(config)
    }

    pub async fn request_otp(&self, email: &str, locale: &str) -> Result<bool, String> {
        let challenge = self.begin_login_challenge();
        let response = self
            .post("/auth/magic-link")
            .json(&json!({
                "email": email.trim(),
                "locale": locale,
                "challenge": challenge,
            }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let data = reply_or_error(response, "Failed to send verification code").await?;
        Ok(data["linkOnly"].as_bool().unwrap_or(false))
    }

    pub async fn verify_otp(&self, email: &str, code: &str) -> Result<(String, SyncUser), String> {
        let secret = self.pending_secret();
        let needs_secret = self
            .inner()
            .server_config
            .as_ref()
            .is_some_and(|c| c.login_handoff);
        if needs_secret && secret.is_none() {
            return Err("Login session expired, please request a new code".to_string());
        }
        let response = self
            .post("/auth/verify-otp")
            .json(&json!({
                "email": email.trim(),
                "code": code.trim(),
                "secret": secret,
            }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let data = reply_or_error(response, "Verification failed").await?;
        let (token, user) = session_from(&data)?;
        self.apply_signed_in(token.clone(), user.clone());
        Ok((token, user))
    }

    pub async fn complete_github_login(&self, code: &str) -> (LinkLoginOutcome, Option<String>) {
        let Some(secret) = self.pending_secret() else {
            return (LinkLoginOutcome::Ignored, None);
        };
        match self.exchange(code.trim(), &secret).await {
            Ok((token, user)) => {
                self.apply_signed_in(token.clone(), user);
                (LinkLoginOutcome::SignedIn, Some(token))
            }
            Err(_) => (LinkLoginOutcome::Failed, None),
        }
    }

    async fn exchange(&self, code: &str, secret: &str) -> Result<(String, SyncUser), String> {
        if code.is_empty() {
            return Err("Missing login code".to_string());
        }
        let response = self
            .post("/auth/exchange")
            .json(&json!({ "code": code, "secret": secret }))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let data = reply_or_error(response, "Sign-in failed").await?;
        session_from(&data)
    }

    pub async fn fetch_me(&self) -> Result<Option<SyncUser>, String> {
        let Some(token) = self.token() else {
            return Ok(None);
        };
        let response = self
            .get(&self.server_url(), "/auth/me")
            .header("Authorization", format!("Bearer {token}"))
            .send()
            .await
            .map_err(|e| e.to_string())?;
        let status = response.status().as_u16();
        if status == 401 || status == 403 {
            self.clear_local_if_token_matches(&token);
            return Ok(None);
        }
        if !response.status().is_success() {
            return Err(format!("GET /auth/me failed with HTTP {status}"));
        }
        let user: SyncUser = response.json().await.map_err(|e| e.to_string())?;
        let mut inner = self.inner();
        if inner.token.as_deref() == Some(token.as_str()) {
            inner.user = Some(user.clone());
        }
        Ok(Some(user))
    }

    pub async fn logout(&self) {
        if let Some(token) = self.token() {
            let _ = self
                .post("/auth/logout")
                .header("Authorization", format!("Bearer {token}"))
                .json(&json!({}))
                .send()
                .await;
        }
        self.clear_local();
    }
}
