use std::borrow::Cow;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use russh::keys::{Algorithm, EcdsaCurve, HashAlg, PrivateKey, PrivateKeyWithHashAlg};
use russh::{cipher, client, Preferred};

use super::ftp::is_pasted_private_key;

const RSA_HASH_TIMEOUT: Duration = Duration::from_secs(5);
const MIN_LOGIN_TIMEOUT: Duration = Duration::from_secs(60);

const AES_FIRST: &[cipher::Name] = &[
    cipher::AES_256_GCM,
    cipher::CHACHA20_POLY1305,
    cipher::AES_256_CTR,
    cipher::AES_192_CTR,
    cipher::AES_128_CTR,
];

fn has_aes_instructions() -> bool {
    #[cfg(target_arch = "x86_64")]
    {
        std::arch::is_x86_feature_detected!("aes")
            && std::arch::is_x86_feature_detected!("pclmulqdq")
    }
    #[cfg(target_arch = "aarch64")]
    {
        std::arch::is_aarch64_feature_detected!("aes")
    }
    #[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
    {
        false
    }
}

// ssh-rsa signs with SHA-1, which OpenSSH refuses since 8.8
const HOST_KEYS: &[Algorithm] = &[
    Algorithm::Ed25519,
    Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP256,
    },
    Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP384,
    },
    Algorithm::Ecdsa {
        curve: EcdsaCurve::NistP521,
    },
    Algorithm::Rsa {
        hash: Some(HashAlg::Sha512),
    },
    Algorithm::Rsa {
        hash: Some(HashAlg::Sha256),
    },
];

const ALLOWED_HOST_SIGNATURES: &[&str] = &[
    "ssh-ed25519",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "rsa-sha2-512",
    "rsa-sha2-256",
    "sk-ssh-ed25519@openssh.com",
    "sk-ecdsa-sha2-nistp256@openssh.com",
    "ssh-ed25519-cert-v01@openssh.com",
    "ecdsa-sha2-nistp256-cert-v01@openssh.com",
    "ecdsa-sha2-nistp384-cert-v01@openssh.com",
    "ecdsa-sha2-nistp521-cert-v01@openssh.com",
    "sk-ssh-ed25519-cert-v01@openssh.com",
    "sk-ecdsa-sha2-nistp256-cert-v01@openssh.com",
];

fn signature_algorithm(blob: &[u8]) -> Result<&str, String> {
    let len_bytes: [u8; 4] = blob
        .get(..4)
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| "SSH host verification failed: truncated host key signature".to_string())?;
    let len = u32::from_be_bytes(len_bytes) as usize;
    let alg_bytes = blob
        .get(4..)
        .and_then(|rest| rest.get(..len))
        .ok_or_else(|| "SSH host verification failed: truncated host key signature".to_string())?;
    let alg = std::str::from_utf8(alg_bytes).map_err(|_| {
        "SSH host verification failed: invalid host key signature algorithm".to_string()
    })?;
    if alg.is_empty() || !alg.is_ascii() {
        return Err(
            "SSH host verification failed: invalid host key signature algorithm".to_string(),
        );
    }
    Ok(alg)
}

pub(crate) fn verify_host_signature_blob(blob: &[u8]) -> Result<(), String> {
    let alg = signature_algorithm(blob)?;
    if !ALLOWED_HOST_SIGNATURES.contains(&alg) {
        return Err(format!(
            "SSH host verification failed: weak or unsupported host key signature algorithm '{alg}'"
        ));
    }
    Ok(())
}

pub fn verify_kex_host_signature<H: client::Handler>(
    session: &client::Handle<H>,
) -> Result<(), String> {
    let Some(binding) = session.agent_session_binding() else {
        return Err("SSH host verification failed: missing KEX session binding".to_string());
    };
    verify_host_signature_blob(binding.signature())
}

pub(crate) fn preferred_algorithms() -> Preferred {
    let preferred = Preferred {
        key: Cow::Borrowed(HOST_KEYS),
        ..Preferred::DEFAULT
    };
    if has_aes_instructions() {
        Preferred {
            cipher: Cow::Borrowed(AES_FIRST),
            ..preferred
        }
    } else {
        preferred
    }
}

pub(crate) async fn authenticate<H: client::Handler>(
    session: &mut client::Handle<H>,
    user: &str,
    key: Option<PrivateKey>,
    password: Option<&str>,
) -> Result<bool, String> {
    if let Some(key) = key {
        // Without a hash russh signs with SHA-1, and some servers take SHA-256 without saying so
        let hash_alg = if key.algorithm().is_rsa() {
            tokio::time::timeout(RSA_HASH_TIMEOUT, session.best_supported_rsa_hash())
                .await
                .ok()
                .and_then(|r| r.ok())
                .flatten()
                .flatten()
                .or(Some(HashAlg::Sha256))
        } else {
            None
        };
        let key_with_alg = PrivateKeyWithHashAlg::new(Arc::new(key), hash_alg);
        match session.authenticate_publickey(user, key_with_alg).await {
            Ok(auth) if auth.success() => {
                tracing::info!("SSH key authentication successful");
                return Ok(true);
            }
            Ok(_) => tracing::warn!("SSH key authentication rejected by server"),
            Err(e) => tracing::warn!("SSH key authentication error: {e}"),
        }
    }

    if let Some(pass) = password {
        match session.authenticate_password(user, pass).await {
            Ok(auth) if auth.success() => {
                tracing::info!("SSH password authentication successful");
                return Ok(true);
            }
            Ok(_) => tracing::warn!("SSH password authentication rejected"),
            Err(e) => tracing::warn!("SSH password authentication error: {e}"),
        }
    }
    Ok(false)
}

pub(crate) async fn load_private_key(
    source: &str,
    passphrase: Option<&str>,
) -> Result<PrivateKey, String> {
    let pem = if is_pasted_private_key(source) {
        source.to_string()
    } else {
        let in_home = source
            .strip_prefix("~/")
            .or_else(|| source.strip_prefix("~\\"));
        let path = match (in_home, dirs::home_dir()) {
            (Some(rest), Some(home)) => home.join(rest),
            _ => PathBuf::from(source),
        };
        tokio::fs::read_to_string(&path)
            .await
            .map_err(|e| format!("Failed to read SSH key file '{}': {e}", path.display()))?
    };
    let passphrase = passphrase.map(str::to_string);
    let decoded = tokio::task::spawn_blocking(move || {
        russh::keys::decode_secret_key(&pem, passphrase.as_deref()).map_err(|e| e.to_string())
    });
    decoded
        .await
        .map_err(|e| e.to_string())
        .and_then(|key| key)
        .map_err(|e| format!("Failed to decode SSH key: {e}"))
}

#[derive(Debug, PartialEq, Eq, thiserror::Error)]
pub(crate) enum LoginError {
    #[error("SSH connect failed: login timed out")]
    TimedOut,
    #[error("{0}")]
    Refused(String),
}

pub(crate) async fn open_sftp_channel<H: client::Handler>(
    session: &mut client::Handle<H>,
    user: &str,
    key: Option<PrivateKey>,
    password: Option<&str>,
    limit: Option<Duration>,
) -> Result<russh::Channel<client::Msg>, LoginError> {
    let login = async {
        if !authenticate(session, user, key, password)
            .await
            .map_err(LoginError::Refused)?
        {
            let refused = "SSH authentication failed: no valid credentials";
            return Err(LoginError::Refused(refused.to_string()));
        }
        let channel = session
            .channel_open_session()
            .await
            .map_err(|e| LoginError::Refused(format!("SSH channel open failed: {e}")))?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|e| LoginError::Refused(format!("SFTP subsystem request failed: {e}")))?;
        Ok(channel)
    };
    match limit {
        // A login can take far longer than a transfer step, so a short limit must not cut it off
        Some(limit) => tokio::time::timeout(limit.max(MIN_LOGIN_TIMEOUT), login)
            .await
            .map_err(|_| LoginError::TimedOut)?,
        None => login.await,
    }
}

#[cfg(test)]
mod tests;
