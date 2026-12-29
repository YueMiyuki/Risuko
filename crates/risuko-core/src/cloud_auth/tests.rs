use super::pending::challenge_for;
use super::*;

#[test]
fn normalizes_server_url_and_builds_pkce_challenge() {
    assert_eq!(normalize_sync_server_url(None), DEFAULT_SYNC_SERVER_URL);
    assert_eq!(
        normalize_sync_server_url(Some("https://sync.example.com/")),
        "https://sync.example.com"
    );
    let client = CloudAuthClient::new("https://sync.example.com".into(), None);
    let url = client.github_oauth_url();
    assert!(url.starts_with("https://sync.example.com/auth/github?challenge="));
}

#[test]
fn persists_pending_login_across_client_restarts() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("pending-login.json");
    let first =
        CloudAuthClient::with_pending_file("https://sync.example.com".into(), None, file.clone());
    let challenge1 = first.begin_login_challenge();
    assert!(file.exists());

    let second =
        CloudAuthClient::with_pending_file("https://sync.example.com".into(), None, file.clone());
    let secret = second.pending_secret().expect("reloaded secret");
    assert_eq!(challenge_for(&secret), challenge1);
    assert_eq!(second.pending_secret().as_deref(), Some(secret.as_str()));

    second.clear_local();
    assert!(!file.exists());
}

#[test]
fn normalizes_uppercase_scheme_and_matches_token_on_clear() {
    assert_eq!(
        normalize_sync_server_url(Some("HTTPS://Sync.Example.com/")),
        "https://sync.example.com"
    );
    assert_eq!(
        normalize_sync_server_url(Some("HTTP://127.0.0.1:8787/")),
        "http://127.0.0.1:8787"
    );
    assert_eq!(
        normalize_sync_server_url(Some("HTTP://Sync.Example.com/")),
        "https://sync.example.com"
    );

    let client = CloudAuthClient::new("https://sync.example.com".into(), Some("tok-1".into()));
    assert!(!client.clear_local_if_token_matches("tok-other"));
    assert_eq!(client.token().as_deref(), Some("tok-1"));
    assert!(client.clear_local_if_token_matches("tok-1"));
    assert_eq!(client.token(), None);
}
