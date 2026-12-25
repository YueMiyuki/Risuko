mod browse;
mod credentials;
mod folders;
mod json;
mod search;
mod signin;
mod status;
mod transfer;

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::Duration;

use risuko_slsk::{Session, SharedIndex};
use risuko_util::limiter::RateLimiter;
use risuko_util::sync::Mutex;
use tokio::sync::{Mutex as AsyncMutex, Notify, RwLock};
use tokio_util::sync::CancellationToken;

use super::options::EngineOptions;

pub(crate) use credentials::ensure_file_credential_resolver;
pub use credentials::{
    set_credential_resolver, FileCredentialResolver, SlskCredentialResolver, CREDENTIALS_FILE,
};
pub use folders::{folder_download_plan, single_file_dir};
pub use risuko_slsk::{
    is_slsk_uri, parse_slsk_uri, BrowseStage, RemoteDir, RemoteFile, SlskTarget,
};
pub(crate) use transfer::partial_stem;
pub use transfer::{file_name_for_uri, partial_path_for_uri, size_hint_for_uri};

const SHARE_RETRY: Duration = Duration::from_secs(30);
const SHARE_RETRY_MAX: Duration = Duration::from_secs(600);

pub struct Suspended<'a> {
    _live: tokio::sync::MutexGuard<'a, signin::Live>,
}

pub struct SlskRuntime {
    options: Arc<RwLock<EngineOptions>>,
    searches: Mutex<search::SearchBook>,
    config_dir: PathBuf,
    shares: Arc<SharedIndex>,
    live: AsyncMutex<signin::Live>,
    connect_cancel: Mutex<CancellationToken>,
    phases: Mutex<transfer::PhaseMap>,
    upload_limiter: Arc<RateLimiter>,
    browse_cancels: Mutex<HashMap<(String, u64), CancellationToken>>,
    next_browse_id: AtomicU64,
    closed: CancellationToken,
    share_now: Notify,
    keeping_share: AtomicBool,
    has_fresh_index: AtomicBool,
    share_retry: Duration,
}

impl SlskRuntime {
    pub fn new(
        config_dir: PathBuf,
        upload_limiter: Arc<RateLimiter>,
        options: Arc<RwLock<EngineOptions>>,
    ) -> Arc<Self> {
        Arc::new(Self {
            options,
            searches: Mutex::default(),
            config_dir,
            shares: SharedIndex::new(),
            live: AsyncMutex::default(),
            connect_cancel: Mutex::default(),
            phases: Mutex::default(),
            browse_cancels: Mutex::default(),
            next_browse_id: AtomicU64::new(1 << 62),
            upload_limiter,
            closed: CancellationToken::new(),
            share_now: Notify::new(),
            keeping_share: AtomicBool::new(false),
            has_fresh_index: AtomicBool::new(false),
            share_retry: SHARE_RETRY,
        })
    }

    fn share_roots(&self, options: &EngineOptions) -> Vec<PathBuf> {
        if !options.slsk_enabled() || !options.slsk_share_enabled() {
            return Vec::new();
        }
        let config = self.config_dir.canonicalize().ok();
        let mut roots = Vec::new();
        for dir in options.slsk_share_dirs() {
            let path = PathBuf::from(&dir);
            if let (Some(config), Ok(canonical)) = (&config, path.canonicalize()) {
                if canonical.starts_with(config) || config.starts_with(&canonical) {
                    tracing::warn!(
                        "[slsk] Skipping shared folder {dir}: contains app settings and saved logins"
                    );
                    continue;
                }
            }
            roots.push(path);
        }
        roots
    }

    async fn rescan(&self) {
        // The ticket comes first, so a later one always carries settings at least as new
        let ticket = self.shares.ticket();
        let options = self.options.read().await.clone();
        let roots = self.share_roots(&options);
        let shares = self.shares.clone();
        let counts = tokio::task::spawn_blocking(move || shares.rescan_as(ticket, &roots))
            .await
            .unwrap_or_default();
        if counts.unreadable > 0 {
            tracing::warn!(
                "[slsk] {} shared files or folders could not be read",
                counts.unreadable
            );
        }
    }

    pub async fn apply(self: &Arc<Self>) {
        self.rescan().await;
        let mut live = self.live.lock().await;
        let options = self.options.read().await.clone();
        if !options.slsk_enabled() {
            live.sign_out();
            live.failed = None;
            live.rejected = false;
            return;
        }
        if let Some(session) = live.session.clone() {
            let is_unchanged = credentials::password().await.is_some_and(|password| {
                live.fingerprint == signin::fingerprint(&options, &password)
            });
            if session.is_alive() && is_unchanged {
                session.set_upload_slots(options.slsk_upload_slots());
                session.set_max_queued_per_user(options.slsk_queue_per_user());
                session.set_sharing(options.slsk_share_enabled() && !self.shares.is_empty());
            } else {
                live.sign_out();
            }
        }
        if live.session.is_none() && options.slsk_share_enabled() {
            self.has_fresh_index.store(true, Ordering::SeqCst);
        }
        drop(live);
        self.sign_in_to_share().await;
    }

    pub async fn sign_in_to_share(self: &Arc<Self>) {
        if !self.wants_sharing().await {
            return;
        }
        if !self.keeping_share.swap(true, Ordering::SeqCst) {
            tokio::spawn(self.clone().keep_sharing());
        }
        self.share_now.notify_one();
    }

    async fn wants_sharing(&self) -> bool {
        let options = self.options.read().await;
        options.slsk_enabled() && options.slsk_share_enabled()
    }

    // Shared files are only reachable while signed in, so this does not wait for a search
    async fn keep_sharing(self: Arc<Self>) {
        let mut delay = self.share_retry;
        loop {
            // Only asks wake it while sharing is off
            let is_wanted = self.wants_sharing().await;
            let asked = tokio::select! {
                () = self.closed.cancelled() => return,
                () = self.share_now.notified() => true,
                () = tokio::time::sleep(delay), if is_wanted => false,
            };
            if !self.needs_session(asked).await {
                delay = self.share_retry;
                continue;
            }
            match self.session().await {
                Ok(_) => delay = self.share_retry,
                Err(error) => {
                    tracing::warn!("[slsk] could not sign in to share files: {error}");
                    delay = (delay * 2).min(SHARE_RETRY_MAX);
                }
            }
        }
    }

    async fn needs_session(&self, asked: bool) -> bool {
        if !self.wants_sharing().await {
            return false;
        }
        let live = self.live.lock().await;
        if let Some(session) = &live.session {
            // Signing in again would kick the other client, which would then kick this one
            return !session.is_alive() && !session.signed_in_elsewhere();
        }
        match &live.failed {
            // A rejected login is not repeated until something about it changes
            Some((_, rejected, _)) if live.rejected && !asked => {
                let options = self.options.read().await.clone();
                credentials::password()
                    .await
                    .is_none_or(|password| *rejected != signin::fingerprint(&options, &password))
            }
            _ => true,
        }
    }

    // Ends the session for good, including a sign-in that is still in flight
    pub async fn close(&self) {
        self.closed.cancel();
        self.shutdown().await;
    }

    pub async fn shutdown(&self) {
        drop(self.suspend().await);
    }

    // Nothing signs in while the guard lives, for changes to the route a session would take
    pub async fn suspend(&self) -> Suspended<'_> {
        self.connect_cancel.lock().cancel();
        let mut live = self.live.lock().await;
        live.sign_out();
        Suspended { _live: live }
    }

    pub fn upload_speed(&self) -> u64 {
        let Ok(live) = self.live.try_lock() else {
            return 0;
        };
        live.session
            .as_ref()
            .filter(|session| session.is_alive())
            .map_or(0, Session::upload_speed)
    }

    pub async fn cancel_upload(&self, user: &str, path: &str) -> bool {
        let live = self.live.lock().await;
        live.session
            .as_ref()
            .is_some_and(|session| session.cancel_upload(user, path))
    }
}

#[cfg(test)]
mod tests;
