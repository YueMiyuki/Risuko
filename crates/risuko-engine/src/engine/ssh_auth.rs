use std::borrow::Cow;
use std::sync::Arc;
use std::time::Duration;

use russh::keys::{Algorithm, EcdsaCurve, HashAlg, PrivateKey, PrivateKeyWithHashAlg};
use russh::{cipher, client, Preferred};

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

pub(crate) async fn open_sftp_channel<H: client::Handler>(
    session: &mut client::Handle<H>,
    user: &str,
    key: Option<PrivateKey>,
    password: Option<&str>,
    limit: Option<Duration>,
) -> Result<russh::Channel<client::Msg>, String> {
    let login = async {
        if !authenticate(session, user, key, password).await? {
            return Err("SSH authentication failed: no valid credentials".to_string());
        }
        let channel = session
            .channel_open_session()
            .await
            .map_err(|e| format!("SSH channel open failed: {e}"))?;
        channel
            .request_subsystem(true, "sftp")
            .await
            .map_err(|e| format!("SFTP subsystem request failed: {e}"))?;
        Ok(channel)
    };
    match limit {
        // A login can take far longer than a transfer step, so a short limit must not cut it off
        Some(limit) => tokio::time::timeout(limit.max(MIN_LOGIN_TIMEOUT), login)
            .await
            .map_err(|_| "SSH connect failed: login timed out".to_string())?,
        None => login.await,
    }
}

#[cfg(test)]
mod tests {
    use russh::keys::{decode_secret_key, PublicKey, PublicKeyOrCertificate};
    use russh::server::{self, Auth, VerifiedPublicKey};

    use super::*;

    const RSA_OPENSSH: &str = "\
b3BlbnNzaC1rZXktdjEAAAAABG5vbmUAAAAEbm9uZQAAAAAAAAABAAAAlwAAAAdzc2gtcn
NhAAAAAwEAAQAAAIEAmwcXmeqp5E8zM8wBD5iNdEqfn8Fk/MOG7J7RsJyhbGJhcDWnBOHx
cS5l49Jy/EbnIIN70QCtzZZC0dk9byxdaPwnwucEWy8U6geG/3IZpwuXntUEOryT33dqPR
E2l+5sCtwrrcmI17Kf1HmiJy1osLfAN0MzHQHens1aXr6UuokAAAIASQGgl0kBoJcAAAAH
c3NoLXJzYQAAAIEAmwcXmeqp5E8zM8wBD5iNdEqfn8Fk/MOG7J7RsJyhbGJhcDWnBOHxcS
5l49Jy/EbnIIN70QCtzZZC0dk9byxdaPwnwucEWy8U6geG/3IZpwuXntUEOryT33dqPRE2
l+5sCtwrrcmI17Kf1HmiJy1osLfAN0MzHQHens1aXr6UuokAAAADAQABAAAAgBkqopMy/B
d7H/XFpVpxymzZfGZDz/AUkb+x3JqOIspkgirkGtP5Fefov1Ono1D+9aBal+wK7ywTu48z
c/yrOBKFO3R1Bcm2wrM21/fosnW+Cu7DbSdTCnvI9uIxDTbm8CWd2VB/Ofk1EAWZdxGf/U
2o7V6q8WPR0+GBJJpJIXgBAAAAQHGG3P6P0c+jARw3dJg/2mNijxH3iNic7IBWtcjVxuKe
mTBow/znpgboBqhopG2Xia9UG8i3jV1OUHJisLaGTLwAAABBAM6YkBFVGCE1c/UnkBEaB7
yu2bX6hd7QVilBaHXKZKYoilfUMM9l3RFs7xnmZtzAG5rVYRoIdoAFRvFFWnoIoYkAAABB
AMAZnPA+XhAmG+u/i9pP9MQNisLhgRRLOn15Y0ArEIIoGwu+GyZ/FFn+HHcU+PTi3r0HJM
oL54TEi5fi+wjCEQEAAAAEdGVzdAECAwQFBgc=";

    const RSA_PKCS1: &str = "\
MIICWwIBAAKBgQCbBxeZ6qnkTzMzzAEPmI10Sp+fwWT8w4bsntGwnKFsYmFwNacE
4fFxLmXj0nL8Rucgg3vRAK3NlkLR2T1vLF1o/CfC5wRbLxTqB4b/chmnC5ee1QQ6
vJPfd2o9ETaX7mwK3CutyYjXsp/UeaInLWiwt8A3QzMdAd6ezVpevpS6iQIDAQAB
AoGAGSqikzL8F3sf9cWlWnHKbNl8ZkPP8BSRv7Hcmo4iymSCKuQa0/kV5+i/U6ej
UP71oFqX7ArvLBO7jzNz/Ks4EoU7dHUFybbCszbX9+iydb4K7sNtJ1MKe8j24jEN
NubwJZ3ZUH85+TUQBZl3EZ/9TajtXqrxY9HT4YEkmkkheAECQQDOmJARVRghNXP1
J5ARGge8rtm1+oXe0FYpQWh1ymSmKIpX1DDPZd0RbO8Z5mbcwBua1WEaCHaABUbx
RVp6CKGJAkEAwBmc8D5eECYb67+L2k/0xA2KwuGBFEs6fXljQCsQgigbC74bJn8U
Wf4cdxT49OLevQckygvnhMSLl+L7CMIRAQJAe4pzrEmscj9apiEQX4mnUsdkXRQA
daszutvoMXfkFBBuGfNDdOI+/iqcGGrU2/DtEPvEYyLoacm+EI0ee5cpsQJADQXv
gM4JnHio7euXdJ51DpGIdbvJ/3E2Lul61A/XV6uWYc5qksqMu6khjuUqF5gF17TT
RqtV78dPW2W09RwLAQJAcYbc/o/Rz6MBHDd0mD/aY2KPEfeI2JzsgFa1yNXG4p6Z
MGjD/OemBugGqGikbZeJr1QbyLeNXU5QcmKwtoZMvA==";

    fn test_key(label: &str, body: &str) -> PrivateKey {
        let pem = format!("-----BEGIN {label}-----\n{body}\n-----END {label}-----\n");
        decode_secret_key(&pem, None).unwrap()
    }

    struct OnlyKey(PublicKey);

    impl server::Handler for OnlyKey {
        type Error = russh::Error;

        async fn auth_publickey(
            &mut self,
            _: &str,
            key: VerifiedPublicKey<'_>,
        ) -> Result<Auth, russh::Error> {
            let sha2 = matches!(key.algorithm, Algorithm::Rsa { hash: Some(_) });
            let known = key.public_key.key_data() == self.0.key_data();
            Ok(if sha2 && known {
                Auth::Accept
            } else {
                Auth::reject()
            })
        }
    }

    struct RsaHost;

    impl client::Handler for RsaHost {
        type Error = russh::Error;

        async fn check_server_key(
            &mut self,
            key: &PublicKeyOrCertificate,
        ) -> Result<bool, russh::Error> {
            Ok(key.public_key().algorithm().is_rsa())
        }
    }

    #[tokio::test]
    async fn an_rsa_key_signs_in_to_a_server_that_only_has_an_rsa_key() {
        let host = test_key("OPENSSH PRIVATE KEY", RSA_OPENSSH);
        let user = test_key("RSA PRIVATE KEY", RSA_PKCS1);
        let (near, far) = tokio::io::duplex(64 * 1024);
        let allowed = OnlyKey(user.public_key().clone());
        let config = Arc::new(server::Config {
            keys: vec![host],
            ..Default::default()
        });
        tokio::spawn(async move { server::run_stream(config, far, allowed).await?.await });
        let config = Arc::new(client::Config {
            preferred: preferred_algorithms(),
            ..Default::default()
        });
        let mut session = client::connect_stream(config, near, RsaHost).await.unwrap();
        assert_eq!(
            authenticate(&mut session, "me", Some(user), None).await,
            Ok(true)
        );
    }

    struct SlowServer {
        login: Duration,
        opens_channels: bool,
    }

    impl server::Handler for SlowServer {
        type Error = russh::Error;

        async fn auth_password(&mut self, _: &str, _: &str) -> Result<Auth, russh::Error> {
            tokio::time::sleep(self.login).await;
            Ok(Auth::Accept)
        }

        async fn channel_open_session(
            &mut self,
            _: russh::Channel<server::Msg>,
            reply: server::ChannelOpenHandle,
            _: &mut server::Session,
        ) -> Result<(), russh::Error> {
            if !self.opens_channels {
                std::future::pending::<()>().await;
            }
            reply.accept().await;
            Ok(())
        }
    }

    async fn log_in(server: SlowServer, limit: Duration) -> Result<(), String> {
        let host = test_key("OPENSSH PRIVATE KEY", RSA_OPENSSH);
        let (near, far) = tokio::io::duplex(64 * 1024);
        let config = Arc::new(server::Config {
            keys: vec![host],
            ..Default::default()
        });
        tokio::spawn(async move { server::run_stream(config, far, server).await?.await });
        let config = Arc::new(client::Config {
            preferred: preferred_algorithms(),
            ..Default::default()
        });
        let mut session = client::connect_stream(config, near, RsaHost).await.unwrap();
        let login = open_sftp_channel(&mut session, "me", None, Some("secret"), Some(limit));
        tokio::time::timeout(Duration::from_secs(300), login)
            .await
            .expect("the login never gave up")
            .map(drop)
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_goes_silent_during_the_login_times_out() {
        for (login, opens_channels) in
            [(Duration::from_secs(86_400), true), (Duration::ZERO, false)]
        {
            let server = SlowServer {
                login,
                opens_channels,
            };
            assert_eq!(
                log_in(server, Duration::from_secs(60)).await,
                Err("SSH connect failed: login timed out".to_string())
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_login_outlasts_a_short_timeout() {
        let server = SlowServer {
            login: Duration::from_secs(30),
            opens_channels: true,
        };
        assert_eq!(log_in(server, Duration::from_secs(5)).await, Ok(()));
    }

    #[tokio::test]
    async fn a_server_that_only_signs_with_sha1_is_refused() {
        let host = test_key("OPENSSH PRIVATE KEY", RSA_OPENSSH);
        let (near, far) = tokio::io::duplex(64 * 1024);
        let nobody = OnlyKey(host.public_key().clone());
        let config = Arc::new(server::Config {
            keys: vec![host],
            preferred: Preferred {
                key: Cow::Owned(vec![Algorithm::Rsa { hash: None }]),
                ..Preferred::DEFAULT
            },
            ..Default::default()
        });
        tokio::spawn(async move { server::run_stream(config, far, nobody).await?.await });
        let config = Arc::new(client::Config {
            preferred: preferred_algorithms(),
            ..Default::default()
        });
        assert!(client::connect_stream(config, near, RsaHost).await.is_err());
    }

    #[test]
    fn only_sha1_signatures_are_left_out() {
        let all = Preferred::DEFAULT.key;
        let (sha1, rest): (Vec<_>, Vec<_>) = all
            .iter()
            .cloned()
            .partition(|alg| *alg == Algorithm::Rsa { hash: None });
        assert_eq!(sha1.len(), 1);
        assert_eq!(preferred_algorithms().key.as_ref(), rest);
    }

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

    fn wire_signature(alg: &[u8], payload: &[u8]) -> Vec<u8> {
        let mut blob = Vec::with_capacity(8 + alg.len() + payload.len());
        blob.extend_from_slice(&(alg.len() as u32).to_be_bytes());
        blob.extend_from_slice(alg);
        blob.extend_from_slice(&(payload.len() as u32).to_be_bytes());
        blob.extend_from_slice(payload);
        blob
    }

    #[test]
    fn host_signature_blob_parser_rejects_sha1_and_truncated_blobs() {
        for alg in [
            "rsa-sha2-256",
            "rsa-sha2-512",
            "ssh-ed25519",
            "ecdsa-sha2-nistp256",
            "ecdsa-sha2-nistp384",
            "ecdsa-sha2-nistp521",
            "sk-ssh-ed25519@openssh.com",
            "sk-ecdsa-sha2-nistp256@openssh.com",
        ] {
            assert_eq!(
                verify_host_signature_blob(&wire_signature(alg.as_bytes(), b"sig")),
                Ok(()),
                "{alg}"
            );
        }

        for rejected in ["ssh-rsa", "ssh-rsa-cert-v01@openssh.com", "ssh-dss", ""] {
            let err = verify_host_signature_blob(&wire_signature(rejected.as_bytes(), b"sig"))
                .unwrap_err();
            assert!(err.starts_with("SSH host verification failed:"), "{err}");
        }

        for truncated in [
            &b""[..],
            &b"\x00\x00"[..],
            &b"\x00\x00\x00\x07ssh-rs"[..],
            &b"\xff\xff\xff\xffabc"[..],
            &b"\x00\x00\x00\x02\xff\xfe"[..],
        ] {
            let err = verify_host_signature_blob(truncated).unwrap_err();
            assert!(err.starts_with("SSH host verification failed:"), "{err}");
        }
    }

    #[tokio::test]
    async fn kex_host_signature_verification_accepts_rsa_sha2_session() {
        let host = test_key("OPENSSH PRIVATE KEY", RSA_OPENSSH);
        let (near, far) = tokio::io::duplex(64 * 1024);
        let nobody = OnlyKey(host.public_key().clone());
        let config = Arc::new(server::Config {
            keys: vec![host],
            ..Default::default()
        });
        tokio::spawn(async move { server::run_stream(config, far, nobody).await?.await });
        let config = Arc::new(client::Config {
            preferred: preferred_algorithms(),
            ..Default::default()
        });
        let session = client::connect_stream(config, near, RsaHost).await.unwrap();
        assert_eq!(verify_kex_host_signature(&session), Ok(()));
    }
}
