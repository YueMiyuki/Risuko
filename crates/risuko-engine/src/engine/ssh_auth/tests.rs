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
    assert!(authenticate(&mut session, "me", Some(user), None).await);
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

async fn log_in(server: SlowServer, limit: Duration) -> Result<(), LoginError> {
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
    for (login, opens_channels) in [(Duration::from_secs(86_400), true), (Duration::ZERO, false)] {
        let server = SlowServer {
            login,
            opens_channels,
        };
        assert_eq!(
            log_in(server, Duration::from_secs(60)).await,
            Err(LoginError::TimedOut)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_server_that_never_sends_its_banner_times_out() {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let connect = connect("127.0.0.1", port, None, Some(Duration::from_secs(60)));
    let error = tokio::time::timeout(Duration::from_secs(600), connect);
    let error = error.await.expect("the connect never gave up").err();
    let timed_out = "SSH connect failed: timed out".to_string();
    assert_eq!(error, Some(ConnectError::Lost(timed_out)));
}

#[test]
fn a_rejection_is_final_and_inactivity_outlasts_the_keepalive() {
    let no_common = russh::Error::NoCommonAlgo {
        kind: russh::AlgorithmKind::Key,
        ours: vec!["ssh-ed25519".into()],
        theirs: vec!["ssh-rsa".into()],
    };
    for error in [russh::Error::UnknownKey, no_common] {
        assert!(matches!(connect_error(error), ConnectError::Refused(_)));
    }
    let dropped = connect_error(russh::Error::Disconnect);
    assert!(matches!(dropped, ConnectError::Lost(_)));

    let keepalive = Duration::from_secs(30);
    assert!(inactivity_timeout(None) > keepalive);
    assert!(inactivity_timeout(Some(Duration::from_secs(5))) > keepalive);
    let long = Duration::from_secs(180);
    assert_eq!(inactivity_timeout(Some(long)), long);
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
        let err =
            verify_host_signature_blob(&wire_signature(rejected.as_bytes(), b"sig")).unwrap_err();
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
