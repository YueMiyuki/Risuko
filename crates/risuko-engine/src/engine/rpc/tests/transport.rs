use base64::Engine as _;
use serde_json::{json, Value};

use super::*;
use crate::engine::rpc::is_loopback_host;

pub(super) async fn serve_state(state: &RpcState, secret: &str) -> (RpcServer, u16) {
    let port = {
        let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        l.local_addr().unwrap().port()
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    let mut server = RpcServer::new(
        "127.0.0.1".into(),
        port,
        secret.into(),
        state.manager.clone(),
        state.events.clone(),
        tx,
    );
    server.start().await.unwrap();
    (server, port)
}

pub(super) async fn http(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String) {
    let (status, _, body) = http_with_headers(port, method, path, headers, body).await;
    (status, body)
}

pub(super) async fn http_with_headers(
    port: u16,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &str,
) -> (u16, String, String) {
    use tokio::io::AsyncWriteExt;
    let mut req = format!(
        "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\n",
        body.len()
    );
    if !headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("connection"))
    {
        req.push_str("Connection: close\r\n");
    }
    for (k, v) in headers {
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    req.push_str("\r\n");
    req.push_str(body);
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    stream.write_all(req.as_bytes()).await.unwrap();
    read_http_response(&mut stream).await
}

pub(super) fn get_path(method: &str, params: Value) -> String {
    use base64::engine::general_purpose::STANDARD;
    format!(
        "/jsonrpc?method={method}&id=1&params={}",
        url::form_urlencoded::byte_serialize(STANDARD.encode(params.to_string()).as_bytes())
            .collect::<String>()
    )
}

pub(super) async fn enable_web_origins(state: &RpcState) {
    let mut opts = Map::new();
    opts.insert(ALLOW_ORIGIN_ALL_KEY.into(), json!(true));
    state.manager.change_global_option(opts).await;
}

pub(super) const VERSION_POST: &str =
    r#"{"jsonrpc":"2.0","id":"1","method":"aria2.getVersion","params":[]}"#;

#[tokio::test]
async fn empty_secret_rejects_web_origins_and_mutating_get() {
    let (state, _dir) = make_rpc_state("").await;
    let (mut server, port) = serve_state(&state, "").await;

    let (status, _) = http(
        port,
        "POST",
        "/jsonrpc",
        &[
            ("Origin", "https://evil.example"),
            ("Content-Type", "text/plain"),
        ],
        VERSION_POST,
    )
    .await;
    assert_eq!(status, 403);
    let (status, _) = http(
        port,
        "GET",
        &get_path("aria2.getVersion", json!([])),
        &[("Sec-Fetch-Site", "cross-site")],
        "",
    )
    .await;
    assert_eq!(status, 403);
    let (status, _) = http(
        port,
        "GET",
        "/jsonrpc",
        &[
            ("Origin", "https://evil.example"),
            ("Upgrade", "websocket"),
            ("Connection", "Upgrade"),
            ("Sec-WebSocket-Version", "13"),
            ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
        ],
        "",
    )
    .await;
    assert_eq!(status, 403);

    let (status, body) = http(
        port,
        "POST",
        "/jsonrpc",
        &[("Origin", "risuko://localhost")],
        VERSION_POST,
    )
    .await;
    assert_eq!(status, 200);
    assert!(body.contains("version"), "{body}");
    let (status, body) = http(port, "POST", "/jsonrpc", &[], VERSION_POST).await;
    assert_eq!(status, 200);
    assert!(body.contains("version"), "{body}");

    let (status, body) = http(
        port,
        "GET",
        &get_path("aria2.getVersion", json!([])),
        &[],
        "",
    )
    .await;
    assert_eq!(status, 200);
    assert!(body.contains("version"), "{body}");
    let (status, body) = http(
        port,
        "GET",
        &get_path("aria2.addUri", json!([["http://example.com/a"]])),
        &[],
        "",
    )
    .await;
    assert_eq!(status, 200);
    assert!(body.contains("need an rpc-secret"), "{body}");
    let active = state.manager.tell_active(&[]).await;
    assert_eq!(active.as_array().map(Vec::len), Some(0));
    let waiting = state.manager.tell_waiting(0, 10, &[]).await;
    assert_eq!(waiting.as_array().map(Vec::len), Some(0));

    let path = format!(
        "{}&jsoncallback=cb",
        get_path("aria2.getVersion", json!([]))
    );
    let (_, body) = http(port, "GET", &path, &[], "").await;
    assert!(!body.starts_with("cb("), "{body}");
    server.stop().await;
}

#[tokio::test]
async fn non_loopback_rpc_requires_secret() {
    let (state, _dir) = make_rpc_state("").await;
    enable_web_origins(&state).await;
    let (tx, _rx) = tokio::sync::mpsc::channel(1);
    let mut server = RpcServer::new(
        "0.0.0.0".into(),
        0,
        String::new(),
        state.manager.clone(),
        state.events.clone(),
        tx,
    );
    let err = server.start().await.unwrap_err();
    assert!(err.contains("rpc-secret"), "{err}");
}

#[tokio::test]
async fn stop_closes_idle_keep_alive_connection() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let (state, _dir) = make_rpc_state("").await;
    let (mut server, port) = serve_state(&state, "").await;
    let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
        .await
        .unwrap();
    let req = format!(
        "POST /jsonrpc HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\n\r\n{}",
        VERSION_POST.len(),
        VERSION_POST
    );
    stream.write_all(req.as_bytes()).await.unwrap();
    let (status, _, _) = read_http_response(&mut stream).await;
    assert_eq!(status, 200);
    server.stop().await;
    let mut buf = [0u8; 1];
    let eof = tokio::time::timeout(std::time::Duration::from_secs(2), stream.read(&mut buf))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(eof, 0);
}

pub(super) async fn read_http_response(
    stream: &mut tokio::net::TcpStream,
) -> (u16, String, String) {
    use tokio::io::AsyncReadExt;
    let mut raw = Vec::new();
    let mut buf = [0u8; 512];
    let body_start = loop {
        let n = tokio::time::timeout(std::time::Duration::from_secs(2), stream.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert!(n > 0);
        raw.extend_from_slice(&buf[..n]);
        if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let headers = String::from_utf8_lossy(&raw[..body_start]).into_owned();
    let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
    let content_len: usize = headers
        .lines()
        .find_map(|line| {
            let (k, v) = line.split_once(':')?;
            k.eq_ignore_ascii_case("content-length")
                .then(|| v.trim().parse().ok())
                .flatten()
        })
        .unwrap_or(0);
    while raw.len() < body_start + content_len {
        let n = tokio::time::timeout(std::time::Duration::from_secs(2), stream.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert!(n > 0);
        raw.extend_from_slice(&buf[..n]);
    }
    let body = String::from_utf8_lossy(&raw[body_start..]).into_owned();
    (status, headers, body)
}

#[tokio::test]
async fn secret_keeps_web_origins_but_requires_token() {
    let (state, _dir) = make_rpc_state("s3cret").await;
    enable_web_origins(&state).await;
    let (mut server, port) = serve_state(&state, "s3cret").await;
    let origin = [("Origin", "https://ariang.example")];

    let (status, body) = http(port, "POST", "/jsonrpc", &origin, VERSION_POST).await;
    assert_eq!(status, 200);
    assert!(body.contains("Unauthorized"), "{body}");

    let authed =
        r#"{"jsonrpc":"2.0","id":"1","method":"aria2.getVersion","params":["token:s3cret"]}"#;
    let (status, body) = http(port, "POST", "/jsonrpc", &origin, authed).await;
    assert_eq!(status, 200);
    assert!(body.contains("version"), "{body}");

    let path = format!(
        "{}&jsoncallback=cb",
        get_path("aria2.getVersion", json!(["token:s3cret"]))
    );
    let (status, body) = http(port, "GET", &path, &origin, "").await;
    assert_eq!(status, 200);
    assert!(body.starts_with("cb("), "{body}");
    server.stop().await;
}

#[test]
fn only_this_computer_counts_as_loopback() {
    for host in [
        "127.0.0.1",
        "localhost",
        "LOCALHOST",
        "::1",
        "[::1]",
        "::ffff:127.0.0.1",
    ] {
        assert!(is_loopback_host(host), "{host}");
    }
    for host in ["0.0.0.0", "::", "192.168.1.5", "my-nas.local"] {
        assert!(!is_loopback_host(host), "{host}");
    }
}

#[tokio::test]
async fn stop_frees_the_port_before_it_returns() {
    let (state, _dir) = make_rpc_state("secret").await;
    let (mut server, port) = serve_state(&state, "secret").await;
    server.stop().await;
    std::net::TcpListener::bind(("127.0.0.1", port)).unwrap();
}
