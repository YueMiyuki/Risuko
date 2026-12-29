use std::path::Path;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, Instant};

use risuko_util::limiter::RateLimiter;
use serde_json::{json, Value};
use tokio::sync::RwLock;

use super::credentials::{SlskCredentialResolver, RESOLVER};
use super::signin::fingerprint;
use super::SlskRuntime;
use crate::engine::options::EngineOptions;

static RESOLVER_TEST_LOCK: LazyLock<tokio::sync::Mutex<()>> =
    LazyLock::new(|| tokio::sync::Mutex::new(()));

struct ResolverGuard {
    prev: Option<Arc<dyn SlskCredentialResolver>>,
}

impl ResolverGuard {
    fn install(next: Option<Arc<dyn SlskCredentialResolver>>) -> Self {
        let mut guard = RESOLVER.write();
        let prev = std::mem::replace(&mut *guard, next);
        Self { prev }
    }
}

impl Drop for ResolverGuard {
    fn drop(&mut self) {
        *RESOLVER.write() = self.prev.take();
    }
}

fn options_with(pairs: &[(&str, Value)]) -> EngineOptions {
    EngineOptions {
        global: pairs
            .iter()
            .map(|(key, value)| (key.to_string(), value.clone()))
            .collect(),
    }
}

#[test]
fn fingerprint_reflects_proxy_credential_changes() {
    let a = options_with(&[("p2p-proxy", json!("socks5://user:pass1@127.0.0.1:1080"))]);
    let b = options_with(&[("p2p-proxy", json!("socks5://user:pass2@127.0.0.1:1080"))]);
    assert_ne!(fingerprint(&a, "pw"), fingerprint(&b, "pw"));
}

struct FixedPassword;

impl SlskCredentialResolver for FixedPassword {
    fn password(&self) -> Option<String> {
        Some("pw".into())
    }
}

// A server that accepts and never answers, so a sign-in stays in flight
async fn silent_server(dir: &Path) -> (tokio::net::TcpListener, Arc<SlskRuntime>, ResolverGuard) {
    let guard = ResolverGuard::install(Some(Arc::new(FixedPassword)));
    let server = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = server.local_addr().unwrap().to_string();
    let options = options_with(&[
        ("slsk-enable", json!(true)),
        ("slsk-share-enable", json!(true)),
        ("slsk-username", json!("someone")),
        ("slsk-server", json!(address)),
    ]);
    let runtime = SlskRuntime::new(
        dir.to_path_buf(),
        Arc::new(RateLimiter::unlimited()),
        Arc::new(RwLock::new(options)),
    );
    (server, runtime, guard)
}

#[tokio::test]
async fn sharing_signs_in_again_when_no_session_is_left() {
    let _lock = RESOLVER_TEST_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (server, runtime, _guard) = silent_server(dir.path()).await;
    runtime.apply().await;
    tokio::time::timeout(Duration::from_secs(5), server.accept())
        .await
        .expect("no sign-in was attempted")
        .unwrap();
    runtime.close().await;
}

// Answers the login and sends the given messages; dropping the stream ends the connection
async fn accept_login(server: &tokio::net::TcpListener, then: &[u32]) -> tokio::net::TcpStream {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (mut stream, _) = tokio::time::timeout(Duration::from_secs(5), server.accept())
        .await
        .expect("no sign-in was attempted")
        .unwrap();
    let mut length = [0u8; 4];
    stream.read_exact(&mut length).await.unwrap();
    let mut login = vec![0u8; u32::from_le_bytes(length) as usize];
    stream.read_exact(&mut login).await.unwrap();
    let mut reply = Vec::new();
    for word in [13u32, 1] {
        reply.extend_from_slice(&word.to_le_bytes());
    }
    reply.push(1);
    reply.extend_from_slice(&[0; 8]);
    for code in then {
        reply.extend_from_slice(&4u32.to_le_bytes());
        reply.extend_from_slice(&code.to_le_bytes());
    }
    stream.write_all(&reply).await.unwrap();
    stream
}

async fn retrying_server(dir: &Path) -> (tokio::net::TcpListener, Arc<SlskRuntime>, ResolverGuard) {
    let (server, mut runtime, guard) = silent_server(dir).await;
    Arc::get_mut(&mut runtime).unwrap().share_retry = Duration::from_millis(100);
    (server, runtime, guard)
}

#[tokio::test]
async fn sharing_comes_back_after_the_connection_is_lost() {
    let _lock = RESOLVER_TEST_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (server, runtime, _guard) = retrying_server(dir.path()).await;
    runtime.sign_in_to_share().await;
    drop(accept_login(&server, &[]).await);
    let _second = accept_login(&server, &[]).await;
    runtime.close().await;
}

#[tokio::test]
async fn sharing_stays_off_after_signing_in_from_another_location() {
    let _lock = RESOLVER_TEST_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (server, runtime, _guard) = retrying_server(dir.path()).await;
    runtime.sign_in_to_share().await;
    let _connection = accept_login(&server, &[41]).await;
    assert!(
        tokio::time::timeout(Duration::from_millis(600), server.accept())
            .await
            .is_err()
    );
    runtime.close().await;
}

#[tokio::test]
async fn closing_abandons_a_sign_in_that_is_still_waiting() {
    let _lock = RESOLVER_TEST_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (server, runtime, _guard) = silent_server(dir.path()).await;
    let signing_in = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.session().await.map(drop) }
    });
    let _connection = server.accept().await.unwrap();
    tokio::time::timeout(Duration::from_secs(2), runtime.close())
        .await
        .expect("closing waited for the sign-in");
    let error = signing_in.await.unwrap().unwrap_err();
    assert!(error.contains("stopping"), "{error}");
    assert!(runtime.session().await.is_err());
    assert!(runtime.live.lock().await.session.is_none());
}

#[tokio::test]
async fn suspending_interrupts_an_in_flight_sign_in() {
    let _lock = RESOLVER_TEST_LOCK.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let (server, runtime, _guard) = silent_server(dir.path()).await;
    let signing_in = tokio::spawn({
        let runtime = runtime.clone();
        async move { runtime.session().await.map(drop) }
    });
    let _connection = server.accept().await.unwrap();
    let route = tokio::time::timeout(Duration::from_secs(2), runtime.suspend())
        .await
        .expect("suspend waited for the sign-in");
    drop(route);
    let error = signing_in.await.unwrap().unwrap_err();
    assert!(error.contains("interrupted"), "{error}");
    assert!(runtime.live.lock().await.failed.is_none());
    runtime.close().await;
}

#[tokio::test]
async fn nothing_signs_in_while_the_route_is_being_replaced() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime(dir.path());
    let route = runtime.suspend().await;
    let mut signing_in = Box::pin(runtime.session());
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut signing_in)
            .await
            .is_err()
    );
    drop(route);
    assert!(signing_in.await.is_err(), "turned off in this test");
}

#[tokio::test]
async fn a_browse_cancelled_before_it_starts_never_runs() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime(dir.path());
    runtime.cancel_browse("bob", 1);
    assert_eq!(
        runtime.browse_dirs("bob", 1).await.unwrap_err(),
        "cancelled"
    );
    assert_ne!(
        runtime.browse_dirs("bob", 2).await.unwrap_err(),
        "cancelled"
    );
    assert!(runtime.browse_cancels.lock().is_empty());
}

#[tokio::test]
async fn a_delayed_older_browse_stays_cancelled_after_a_newer_one() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime(dir.path());
    runtime.cancel_browse("bob", 1);
    let _ = runtime.browse_dirs("bob", 2).await;
    assert_eq!(
        runtime.browse_dirs("bob", 1).await.unwrap_err(),
        "cancelled"
    );
}

#[tokio::test]
async fn disabled_status_never_surfaces_a_stale_error() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime(dir.path());
    runtime.live.lock().await.failed = Some((Instant::now(), "fp".into(), "old error".into()));
    let status = runtime
        .status(&options_with(&[("slsk-enable", json!(false))]))
        .await;
    assert_eq!(status["state"], "disabled");
    assert!(status.get("error").is_none());
}

#[tokio::test]
async fn unknown_searches_are_reported_not_invented() {
    let dir = tempfile::tempdir().unwrap();
    let runtime = runtime(dir.path());
    assert!(runtime.poll_search(42, 0).is_err());
    assert!(!runtime.stop_search(42, true));
}

fn runtime(dir: &Path) -> Arc<SlskRuntime> {
    SlskRuntime::new(
        dir.to_path_buf(),
        Arc::new(RateLimiter::unlimited()),
        Arc::new(RwLock::new(options_with(&[]))),
    )
}
