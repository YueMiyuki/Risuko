use serde_json::Map;
use tokio::net::TcpListener;

use super::*;
use crate::engine::ftp::parse_ftp_uri;

#[tokio::test(start_paused = true)]
async fn a_server_that_never_sends_its_banner_times_out() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let uri = parse_ftp_uri(&format!("sftp://127.0.0.1:{port}/file.bin")).unwrap();
    let options = Map::new();
    let server = Server::new(&uri, &options).await.unwrap();
    let connect = tokio::time::timeout(Duration::from_secs(600), handshake(&server));
    let error = connect.await.expect("the connect never gave up").err();
    assert_eq!(
        error,
        Some(Error::Transient("SSH connect failed: timed out".into()))
    );
}

#[test]
fn a_rejection_is_final_and_inactivity_outlasts_the_keepalive() {
    let no_common = russh::Error::NoCommonAlgo {
        kind: russh::AlgorithmKind::Key,
        ours: vec!["ssh-ed25519".into()],
        theirs: vec!["ssh-rsa".into()],
    };
    for error in [russh::Error::UnknownKey, no_common] {
        assert!(matches!(connect_error(error), Error::Fatal(_)));
    }
    let dropped = connect_error(russh::Error::Disconnect);
    assert!(matches!(dropped, Error::Transient(_)));

    let keepalive = Duration::from_secs(30);
    assert!(inactivity_timeout(None) > keepalive);
    assert!(inactivity_timeout(Some(Duration::from_secs(5))) > keepalive);
    let long = Duration::from_secs(180);
    assert_eq!(inactivity_timeout(Some(long)), long);
}

#[tokio::test]
async fn a_key_that_cannot_be_read_is_only_passed_over_for_a_password() {
    let uri = parse_ftp_uri("sftp://me@h/f").unwrap();
    let options = Map::new();
    let mut server = Server::new(&uri, &options).await.unwrap();
    server.private_key = Some("/no/such/key".into());
    let error = key_for(&server).await.err();
    assert!(
        matches!(&error, Some(Error::Fatal(m)) if m.starts_with("Failed to read SSH key")),
        "{error:?}"
    );
    server.password = Some("secret".into());
    let (key, key_error) = key_for(&server).await.unwrap();
    assert!(key.is_none() && key_error.is_some());
}
