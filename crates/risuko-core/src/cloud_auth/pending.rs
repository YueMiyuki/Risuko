use std::path::Path;

use base64::Engine as _;
use rand::RngExt;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use super::CloudAuthClient;

const PENDING_LOGIN_TTL_MS: u64 = 15 * 60 * 1000;

// The secret half of a sign-in that the browser or a mail has to finish
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(super) struct PendingLogin {
    secret: String,
    expires_at: u64,
}

impl PendingLogin {
    fn is_live(&self) -> bool {
        self.expires_at > risuko_util::now_ms() && !self.secret.is_empty()
    }
}

pub(super) fn challenge_for(secret: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(secret.as_bytes()))
}

fn random_secret() -> String {
    let bytes: [u8; 32] = rand::rng().random();
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

pub(super) fn load(path: &Path) -> Option<PendingLogin> {
    let raw = std::fs::read_to_string(path).ok()?;
    let pending = serde_json::from_str::<PendingLogin>(&raw)
        .ok()
        .filter(PendingLogin::is_live);
    if pending.is_none() {
        let _ = std::fs::remove_file(path);
    }
    pending
}

fn save(path: &Path, pending: &PendingLogin) {
    let written = serde_json::to_vec(pending)
        .map_err(|e| e.to_string())
        .and_then(|json| {
            // Already owner-only on Unix, and an ACL tool would open a console window on Windows
            risuko_engine::traits::write_file_atomically(path, &json)
        });
    if let Err(e) = written {
        tracing::warn!("Could not keep the pending sign-in: {e}");
    }
}

impl CloudAuthClient {
    pub(super) fn begin_login_challenge(&self) -> String {
        let pending = {
            let mut inner = self.inner();
            let secret = match inner.pending_login.take().filter(PendingLogin::is_live) {
                Some(pending) => pending.secret,
                None => random_secret(),
            };
            let pending = PendingLogin {
                secret,
                expires_at: risuko_util::now_ms() + PENDING_LOGIN_TTL_MS,
            };
            inner.pending_login = Some(pending.clone());
            pending
        };
        if let Some(path) = &self.pending_path {
            save(path, &pending);
        }
        challenge_for(&pending.secret)
    }

    pub(super) fn pending_secret(&self) -> Option<String> {
        let mut inner = self.inner();
        if !inner
            .pending_login
            .as_ref()
            .is_some_and(PendingLogin::is_live)
        {
            inner.pending_login = self.pending_path.as_deref().and_then(load);
        }
        inner.pending_login.as_ref().map(|p| p.secret.clone())
    }

    pub fn has_pending_login(&self) -> bool {
        self.pending_secret().is_some()
    }

    pub(super) fn remove_pending_file(&self) {
        if let Some(path) = &self.pending_path {
            let _ = std::fs::remove_file(path);
        }
    }
}
