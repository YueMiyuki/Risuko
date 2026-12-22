use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use russh::keys::{PrivateKey, PrivateKeyWithHashAlg};
use russh::{cipher, client, Preferred};

use super::ssh_known_hosts::TofuHandler;

const RSA_HASH_TIMEOUT: Duration = Duration::from_secs(5);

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

pub(crate) fn preferred_algorithms() -> Preferred {
    if has_aes_instructions() {
        Preferred {
            cipher: Cow::Borrowed(AES_FIRST),
            ..Preferred::DEFAULT
        }
    } else {
        Preferred::DEFAULT
    }
}

pub(crate) async fn authenticate(
    session: &mut client::Handle<TofuHandler>,
    user: &str,
    key: Option<PrivateKey>,
    password: Option<&str>,
) -> Result<bool, String> {
    if let Some(key) = key {
        // RSA keys need rsa-sha2-* since OpenSSH 8.8 rejects ssh-rsa (SHA-1)
        let hash_alg = if key.algorithm().is_rsa() {
            tokio::time::timeout(RSA_HASH_TIMEOUT, session.best_supported_rsa_hash())
                .await
                .ok()
                .and_then(|r| r.ok())
                .flatten()
                .flatten()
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn aes_leads_only_with_aes_instructions_and_no_cipher_is_dropped() {
        let offered = preferred_algorithms().cipher;
        let first = if has_aes_instructions() {
            cipher::AES_256_GCM
        } else {
            cipher::CHACHA20_POLY1305
        };
        assert_eq!(offered[0], first);
        assert_eq!(offered.len(), Preferred::DEFAULT.cipher.len());
        assert!(Preferred::DEFAULT
            .cipher
            .iter()
            .all(|name| offered.contains(name)));
    }
}
