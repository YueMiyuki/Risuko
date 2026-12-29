use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use risuko_slsk::{Session, SessionConfig, SlskError};
use risuko_util::limiter::{RateLimiter, Throttle};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::{credentials, SlskRuntime};
use crate::engine::options::EngineOptions;

const LOGIN_RETRY_DELAY: Duration = Duration::from_secs(30);
const BROWSE_TIMEOUT: Duration = Duration::from_secs(45);
pub(super) const STOPPING: &str = "Soulseek: the engine is stopping";
const INTERRUPTED: &str = "Soulseek: sign-in was interrupted";

#[derive(Default)]
pub(super) struct Live {
    pub session: Option<Session>,
    pub fingerprint: String,
    pub failed: Option<(Instant, String, String)>,
    pub rejected: bool,
}

impl Live {
    pub(super) fn sign_out(&mut self) {
        if let Some(session) = self.session.take() {
            session.shutdown();
        }
    }
}

pub(super) fn fingerprint(options: &EngineOptions, password: &str) -> String {
    let route = |key| options.get_str(key).unwrap_or("").trim().to_string();
    let mut hasher = Sha256::new();
    for field in [
        options.slsk_server(),
        options.slsk_username(),
        options.slsk_port().to_string(),
        options.slsk_enabled().to_string(),
        route("p2p-proxy"),
        route("p2p-no-proxy"),
        password.to_string(),
    ] {
        hasher.update((field.len() as u64).to_le_bytes());
        hasher.update(field.as_bytes());
    }
    hex::encode(hasher.finalize())
}

impl SlskRuntime {
    pub async fn session(&self) -> Result<Session, String> {
        let mut live = self.live.lock().await;
        // `apply` may just have walked the shared folders for this sign-in
        let has_fresh_index = self.has_fresh_index.swap(false, Ordering::SeqCst);
        if self.closed.is_cancelled() {
            return Err(STOPPING.into());
        }
        // Read under the lock: a session must never be built from settings or a password
        // that were replaced or forgotten while this call was waiting
        let options = self.options.read().await.clone();
        if !options.slsk_enabled() {
            return Err("Soulseek is turned off; turn it on in Settings > P2P > Soulseek".into());
        }
        let username = options.slsk_username();
        if username.is_empty() {
            return Err(
                "Enter your Soulseek username and password in Settings > P2P > Soulseek".into(),
            );
        }
        let password = credentials::password().await.ok_or_else(|| {
            "Enter your Soulseek password in Settings > P2P > Soulseek".to_string()
        })?;
        let print = fingerprint(&options, &password);
        if let Some(session) = &live.session {
            if session.is_alive() && live.fingerprint == print {
                return Ok(session.clone());
            }
            live.sign_out();
        }
        if let Some((when, failed_print, message)) = &live.failed {
            if *failed_print == print && when.elapsed() < LOGIN_RETRY_DELAY {
                return Err(message.clone());
            }
        }
        let attempt = CancellationToken::new();
        *self.connect_cancel.lock() = attempt.clone();
        if !has_fresh_index {
            self.unless_stopped(&attempt, self.rescan()).await?;
        }
        let config = SessionConfig {
            username,
            password,
            server: options.slsk_server(),
            listen_port: Some(options.slsk_port()),
            proxy: options.p2p_proxy_connector()?,
            shares: self.shares.clone(),
            upload_slots: options.slsk_upload_slots(),
            max_queued_per_user: options.slsk_queue_per_user(),
            browse_timeout: BROWSE_TIMEOUT,
            upload_throttle: Some(Arc::new(Throttle::new(
                self.upload_limiter.clone(),
                Arc::new(RateLimiter::unlimited()),
            ))),
        };
        match self
            .unless_stopped(&attempt, Session::connect(config))
            .await?
        {
            Ok(session) => {
                live.failed = None;
                live.rejected = false;
                live.fingerprint = print;
                live.session = Some(session.clone());
                Ok(session)
            }
            Err(error) => {
                let message = format!("Soulseek: {error}");
                live.rejected = matches!(error, SlskError::LoginRejected(_));
                live.failed = Some((Instant::now(), print, message.clone()));
                Err(message)
            }
        }
    }

    async fn unless_stopped<T>(
        &self,
        attempt: &CancellationToken,
        work: impl std::future::Future<Output = T>,
    ) -> Result<T, String> {
        tokio::select! {
            biased;
            () = self.closed.cancelled() => Err(STOPPING.into()),
            () = attempt.cancelled() => Err(INTERRUPTED.into()),
            done = work => Ok(done),
        }
    }
}
