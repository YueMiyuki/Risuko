use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use risuko_engine::engine::stats::DownloadStatsManager;
use risuko_http::{Client, RequestBuilder, Response};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::stats::{push_body, MAX_SETTINGS_BODY_BYTES};
use super::{merge_sync_conflict, sanitize_incoming_category, without_sync_secrets};
use crate::cloud_auth::CloudAuthClient;

const MAX_PUSH_ATTEMPTS: usize = 3;
const STATS_PUSH_BYTES_PER_SEC: u64 = 2048;
const STATS_MIN_UPLINK_BYTES_PER_SEC: u64 = 16 * 1024;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub(crate) struct RemoteSettings {
    pub settings: HashMap<String, Value>,
    pub timestamps: HashMap<String, u64>,
    pub revs: HashMap<String, u64>,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Saved {
    pub updated_at: u64,
    pub rev: u64,
}

enum Put {
    Saved(Saved),
    Conflict { rev: u64, data: Option<Value> },
}

pub(crate) struct CloudSyncHttp {
    http: Client,
    stats_over_limit_logged: AtomicBool,
    next_stats_push: Mutex<Option<Instant>>,
}

impl Default for CloudSyncHttp {
    fn default() -> Self {
        let http = Client::builder()
            .timeout(REQUEST_TIMEOUT)
            .build()
            .expect("http client");
        Self {
            http,
            stats_over_limit_logged: AtomicBool::new(false),
            next_stats_push: Mutex::new(None),
        }
    }
}

async fn send(
    auth: &CloudAuthClient,
    token: &str,
    mut request: RequestBuilder,
) -> Result<Response, String> {
    for (name, value) in CloudAuthClient::headers_for_token(token) {
        request = request.header(name, value);
    }
    let response = request.send().await.map_err(|e| e.to_string())?;
    if matches!(response.status().as_u16(), 401 | 403) {
        auth.clear_local_if_token_matches(token);
        return Err("Authentication expired".to_string());
    }
    Ok(response)
}

async fn put(
    auth: &CloudAuthClient,
    token: &str,
    request: RequestBuilder,
    base_rev: u64,
) -> Result<Put, String> {
    let response = send(auth, token, request).await?;
    let status = response.status();
    let mut body: Value = response.json().await.unwrap_or(Value::Null);
    let rev = body.get("rev").and_then(Value::as_u64);
    if status.as_u16() == 409 {
        let rev = rev.ok_or("Conflict missing rev")?;
        let data = body
            .get_mut("data")
            .map(Value::take)
            .filter(Value::is_object);
        return Ok(Put::Conflict { rev, data });
    }
    if !status.is_success() {
        let error = body.get("error").and_then(Value::as_str);
        return Err(error.unwrap_or("Sync upload failed").to_string());
    }
    let updated_at = body.get("updatedAt").or_else(|| body.get("timestamp"));
    Ok(Put::Saved(Saved {
        updated_at: updated_at
            .and_then(Value::as_u64)
            .unwrap_or_else(risuko_util::now_secs),
        rev: rev.unwrap_or(base_rev + 1),
    }))
}

fn signed_in(auth: &CloudAuthClient) -> Result<String, String> {
    auth.token().ok_or_else(|| "Not signed in".to_string())
}

fn settings_url(auth: &CloudAuthClient) -> String {
    format!("{}/settings", auth.server_url())
}

const CONFLICT_PERSISTED: &str = "Sync conflict persisted after retries";

impl CloudSyncHttp {
    pub(crate) async fn fetch_remote(
        &self,
        auth: &CloudAuthClient,
    ) -> Result<RemoteSettings, String> {
        let token = signed_in(auth)?;
        let response = send(auth, &token, self.http.get(settings_url(auth))).await?;
        let status = response.status();
        if !status.is_success() {
            let status = status.as_u16();
            return Err(format!("GET /settings failed with HTTP {status}"));
        }
        response.json().await.map_err(|e| e.to_string())
    }

    // The second value is what was saved instead, when another device got there first
    pub(crate) async fn push_category(
        &self,
        auth: &CloudAuthClient,
        category_id: &str,
        local: &Map<String, Value>,
        dirty_keys: Option<&[String]>,
        mut base_rev: u64,
    ) -> Result<(Saved, Option<Map<String, Value>>), String> {
        let token = signed_in(auth)?;
        let mut data = without_sync_secrets(category_id, local);
        let mut is_merged = false;
        for _ in 0..MAX_PUSH_ATTEMPTS {
            let request = self.http.put(settings_url(auth)).json(&json!({
                "category": category_id,
                "data": data,
                "baseRev": base_rev,
            }));
            match put(auth, &token, request, base_rev).await? {
                Put::Saved(saved) => return Ok((saved, is_merged.then_some(data))),
                Put::Conflict { rev, data: theirs } => {
                    if let Some(theirs) = theirs.as_ref().and_then(Value::as_object) {
                        let theirs = sanitize_incoming_category(category_id, theirs);
                        data = merge_sync_conflict(category_id, &data, &theirs, dirty_keys);
                        is_merged = true;
                    }
                    base_rev = rev;
                }
            }
        }
        Err(CONFLICT_PERSISTED.to_string())
    }

    pub(crate) async fn purge_retired_category(
        &self,
        auth: &CloudAuthClient,
        category_id: &str,
        base_rev: u64,
    ) -> Result<(), String> {
        let token = signed_in(auth)?;
        let request = self.http.put(settings_url(auth)).json(&json!({
            "category": category_id,
            "data": {},
            "baseRev": base_rev,
        }));
        let status = send(auth, &token, request).await?.status();
        if status.is_success() || matches!(status.as_u16(), 404 | 409) {
            return Ok(());
        }
        let status = status.as_u16();
        Err(format!(
            "Failed to purge retired category {category_id} (HTTP {status})"
        ))
    }

    pub(crate) fn reset_stats_pacing(&self) {
        self.stats_over_limit_logged.store(false, Ordering::Relaxed);
        *self.next_stats_push() = None;
    }

    // Every recorded minute asks for a push of the whole history
    pub(crate) fn stats_push_wait(&self) -> Duration {
        self.next_stats_push().map_or(Duration::ZERO, |next| {
            next.saturating_duration_since(Instant::now())
        })
    }

    fn next_stats_push(&self) -> std::sync::MutexGuard<'_, Option<Instant>> {
        self.next_stats_push
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    // None when the history does not fit in one upload
    pub(crate) async fn push_stats(
        &self,
        auth: &CloudAuthClient,
        stats: &DownloadStatsManager,
        mut base_rev: u64,
    ) -> Result<Option<Saved>, String> {
        let token = signed_in(auth)?;
        for _ in 0..MAX_PUSH_ATTEMPTS {
            let Some(body) = stats.with_store(|store| push_body(store, base_rev)).await? else {
                if !self.stats_over_limit_logged.swap(true, Ordering::Relaxed) {
                    tracing::warn!(
                        "[sync] stats are over the {MAX_SETTINGS_BODY_BYTES} byte upload limit and were not uploaded"
                    );
                }
                return Ok(None);
            };
            let size = body.len() as u64;
            // Set before the request, so a failing server does not get the whole history every minute
            let pause = Duration::from_secs(size / STATS_PUSH_BYTES_PER_SEC);
            *self.next_stats_push() = Some(Instant::now() + pause);
            let upload = Duration::from_secs(size / STATS_MIN_UPLINK_BYTES_PER_SEC);
            let request = self
                .http
                .put(settings_url(auth))
                .timeout(REQUEST_TIMEOUT + upload)
                .header("content-type", "application/json")
                .body(body);
            match put(auth, &token, request, base_rev).await? {
                Put::Saved(saved) => return Ok(Some(saved)),
                Put::Conflict { rev, data } => {
                    if let Some(theirs) = data {
                        stats.merge(theirs).await?;
                    }
                    base_rev = rev;
                }
            }
        }
        Err(CONFLICT_PERSISTED.to_string())
    }
}

#[cfg(test)]
mod tests;
