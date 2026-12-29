mod auto;
mod local;
mod pass;

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use risuko_engine::config::ConfigManager;
use serde_json::{json, Map, Value};

use super::RisukoCore;
use crate::cloud_auth::{AuthStateSnapshot, LinkLoginOutcome, ServerAuthConfig, SyncUser};
use crate::cloud_sync::CloudSyncHttp;
use crate::policies::{CoreEvent, Policies};

#[derive(Default)]
pub(super) struct SyncState {
    server: CloudSyncHttp,
    // Moves on sign-out, a new server and a reset, so that work already under way stops
    generation: AtomicU64,
    manual: tokio::sync::Mutex<()>,
    // Held while anything is being exchanged with the server
    turn: tokio::sync::Mutex<()>,
    queue: Mutex<AutoQueue>,
    once: Mutex<OncePerSession>,
}

#[derive(Default)]
struct AutoQueue {
    pending: BTreeSet<String>,
    timer: Option<tokio::task::JoinHandle<()>>,
    attempts: u32,
}

#[derive(Default)]
struct OncePerSession {
    scrubbed_revs: HashMap<String, u64>,
    purged_retired: HashSet<String>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl SyncState {
    pub(super) fn generation(&self) -> u64 {
        self.generation.load(Ordering::SeqCst)
    }

    pub(super) fn check(&self, generation: u64) -> Result<(), String> {
        if self.generation() == generation {
            Ok(())
        } else {
            Err("Sync was reset".to_string())
        }
    }
}

impl RisukoCore {
    pub fn auth_snapshot(&self) -> AuthStateSnapshot {
        self.auth.snapshot()
    }

    pub async fn fetch_server_config(&self) -> Result<ServerAuthConfig, String> {
        self.auth.fetch_server_config().await
    }

    pub async fn request_otp(&self, email: &str) -> Result<bool, String> {
        let locale = self.i18n().locale().to_string();
        self.auth.request_otp(email, &locale).await
    }

    pub async fn verify_otp(self: &Arc<Self>, email: &str, code: &str) -> Result<SyncUser, String> {
        let (token, user) = self.auth.verify_otp(email, code).await?;
        self.save_preference(json!({ "cloud-sync-token": token }), true)
            .await?;
        self.policies.tell(CoreEvent::AuthChanged);
        Ok(user)
    }

    pub fn github_oauth_url(&self) -> String {
        self.auth.github_oauth_url()
    }

    pub async fn complete_github_login(self: &Arc<Self>, code: &str) -> LinkLoginOutcome {
        let (outcome, token) = self.auth.complete_github_login(code).await;
        if let Some(token) = token {
            let _ = self
                .save_preference(json!({ "cloud-sync-token": token }), true)
                .await;
            self.policies.tell(CoreEvent::AuthChanged);
        }
        outcome
    }

    pub async fn logout(self: &Arc<Self>) -> Result<(), String> {
        self.reset_sync_state();
        self.auth.logout().await;
        self.save_preference(
            json!({
                "cloud-sync-token": Value::Null,
                "cloud-sync-category-timestamps": {},
                "cloud-sync-category-revs": {},
                "cloud-sync-dirty-keys": {},
                "cloud-sync-last-at": 0,
            }),
            true,
        )
        .await?;
        self.policies.tell(CoreEvent::AuthChanged);
        Ok(())
    }

    pub(super) fn reset_sync_state(&self) {
        self.sync.generation.fetch_add(1, Ordering::SeqCst);
        self.sync.server.reset_stats_pacing();
        let queue = std::mem::take(&mut *lock(&self.sync.queue));
        if let Some(timer) = queue.timer {
            timer.abort();
        }
        *lock(&self.sync.once) = OncePerSession::default();
    }

    fn reconcile_auth_expiry(&self, used_token: Option<&str>) {
        if let Some(token) = used_token {
            if self.auth.token().is_none() {
                clear_persisted_token_if_matches(&self.config, &self.policies, token);
            }
        }
    }
}

pub(super) fn clear_persisted_token_if_matches(
    config: &Mutex<ConfigManager>,
    policies: &Policies,
    expected_token: &str,
) {
    if let Ok(mut config) = config.lock() {
        let stored = config.get_user_config().get("cloud-sync-token");
        if stored.and_then(Value::as_str) == Some(expected_token) {
            let patch = Map::from_iter([("cloud-sync-token".to_string(), Value::Null)]);
            let _ = config.set_user_config_map(&patch);
        }
    }
    policies.tell(CoreEvent::AuthChanged);
}

#[cfg(test)]
mod tests;
