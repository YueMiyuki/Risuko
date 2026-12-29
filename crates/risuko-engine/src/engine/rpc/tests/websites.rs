use serde_json::{json, Value};

use super::transport::*;
use super::*;

#[tokio::test]
async fn loopback_web_origins_opt_in_allows_preflight_and_add_uri() {
    let (state, _dir) = make_rpc_state("").await;
    enable_web_origins(&state).await;
    let (mut server, port) = serve_state(&state, "").await;
    let origin = ("Origin", "https://ariang.example");
    let cross_site = ("Sec-Fetch-Site", "cross-site");
    let (status, headers, _) = http_with_headers(
        port,
        "OPTIONS",
        "/jsonrpc",
        &[
            origin,
            cross_site,
            ("Access-Control-Request-Method", "POST"),
            ("Access-Control-Request-Headers", "content-type"),
        ],
        "",
    )
    .await;
    assert_eq!(status, 200);
    let cors = "access-control-allow-origin: https://ariang.example";
    assert!(headers.to_ascii_lowercase().contains(cors), "{headers}");
    assert!(headers
        .to_ascii_lowercase()
        .contains("access-control-allow-headers: content-type"));

    let add = json!({
        "jsonrpc": "2.0", "id": 1, "method": "aria2.addUri",
        "params": [["https://example.org/file.bin"], {"pause": "true"}]
    });
    let (status, headers, body) = http_with_headers(
        port,
        "POST",
        "/jsonrpc",
        &[origin, cross_site, ("Content-Type", "application/json")],
        &add.to_string(),
    )
    .await;
    assert_eq!(status, 200);
    assert!(headers.to_ascii_lowercase().contains(cors), "{headers}");
    let response: Value = serde_json::from_str(&body).unwrap();
    let gid = response["result"].as_str().unwrap();
    let task = state.manager.tell_status(gid, &[]).await.unwrap();
    assert_eq!(task["status"], "paused");

    let path = get_path("aria2.addUri", add["params"].clone());
    let (_, body) = http(port, "GET", &path, &[cross_site], "").await;
    assert!(body.contains("need an rpc-secret"), "{body}");
    server.stop().await;
}

#[tokio::test]
async fn opted_in_websites_cannot_stop_the_engine_or_change_shared_rules() {
    let (state, _dir) = make_rpc_state("").await;
    enable_web_origins(&state).await;
    let (mut server, port) = serve_state(&state, "").await;
    let site = ("Origin", "https://ariang.example");
    let post = |headers: Vec<(&'static str, &'static str)>, method: &str, params: Value| {
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
        async move {
            let (status, text) = http(port, "POST", "/jsonrpc", &headers, &body.to_string()).await;
            assert_eq!(status, 200);
            serde_json::from_str::<Value>(&text).unwrap()
        }
    };

    for method in [
        "aria2.shutdown",
        "aria2.forceShutdown",
        "risuko.shutdown",
        "aria2.setBtPeerBlocklist",
        "risuko.addRoutingRule",
        "risuko.updateRoutingRule",
        "risuko.removeRoutingRule",
    ] {
        let response = post(vec![site], method, json!([[]])).await;
        assert!(
            error_message(&response).contains("rpc-secret"),
            "{response}"
        );
        let nested = json!([[{ "methodName": method, "params": [[]] }]]);
        let response = post(vec![site], "system.multicall", nested).await;
        let message = response["result"][0]["message"].as_str().unwrap_or("");
        assert!(message.contains("rpc-secret"), "{response}");
    }

    let limit = json!([{ "max-overall-download-limit": "2048" }]);
    let response = post(vec![site], "aria2.changeGlobalOption", limit).await;
    assert_eq!(response["result"], "OK");
    let response = post(vec![], "aria2.setBtPeerBlocklist", json!([[]])).await;
    assert!(response.get("error").is_none(), "{response}");

    let any_dir = json!({ "rpc-allow-any-dir": true });
    let any_dir = any_dir.as_object().unwrap().clone();
    state.manager.change_global_option(any_dir).await;
    let rules = json!([{ "task-routing-rules": [] }]);
    let response = post(vec![site], "aria2.changeGlobalOption", rules.clone()).await;
    assert!(
        error_message(&response).contains("task-routing-rules"),
        "{response}"
    );
    let response = post(vec![], "aria2.changeGlobalOption", rules).await;
    assert_eq!(response["result"], "OK");
    server.stop().await;
}

#[tokio::test]
async fn opted_in_websites_never_inherit_the_any_path_setting() {
    let (state, dir) = make_rpc_state("").await;
    enable_web_origins(&state).await;
    let any_dir = json!({ "rpc-allow-any-dir": true });
    let any_dir = any_dir.as_object().unwrap().clone();
    state.manager.change_global_option(any_dir).await;
    let (mut server, port) = serve_state(&state, "").await;
    let site = ("Origin", "https://ariang.example");
    let elsewhere = dir.path().join("elsewhere").to_string_lossy().to_string();
    let add = |headers: Vec<(&'static str, &'static str)>, options: Value| {
        let params = json!([["http://127.0.0.1:9/file.bin"], options]);
        let body = json!({ "jsonrpc": "2.0", "id": 1, "method": "aria2.addUri", "params": params });
        async move {
            let (_, text) = http(port, "POST", "/jsonrpc", &headers, &body.to_string()).await;
            serde_json::from_str::<Value>(&text).unwrap()
        }
    };
    let untrusted = |response: Value| {
        let manager = state.manager.clone();
        async move {
            let gid = response["result"].as_str().unwrap().to_string();
            let options = manager.get_option(&gid).await.unwrap();
            options.get("risuko-rpc-untrusted").is_some()
        }
    };

    let outside = json!({ "dir": elsewhere, "pause": "true" });
    let response = add(vec![site], outside.clone()).await;
    assert!(error_message(&response).contains("outside"), "{response}");
    let cookies = json!({ "load-cookies": elsewhere, "pause": "true" });
    let response = add(vec![site], cookies).await;
    assert!(
        error_message(&response).contains("load-cookies"),
        "{response}"
    );

    let response = add(vec![site], json!({ "pause": "true" })).await;
    assert!(untrusted(response).await);
    let response = add(vec![], outside).await;
    assert!(!untrusted(response).await);
    server.stop().await;
}

#[tokio::test]
async fn loopback_web_origins_opt_in_allows_websocket_and_null_origin() {
    let (state, _dir) = make_rpc_state("").await;
    enable_web_origins(&state).await;
    let (mut server, port) = serve_state(&state, "").await;
    let (status, headers, _) = http_with_headers(
        port,
        "POST",
        "/jsonrpc",
        &[("Origin", "null")],
        VERSION_POST,
    )
    .await;
    assert_eq!(status, 200);
    assert!(headers
        .to_ascii_lowercase()
        .contains("access-control-allow-origin: null"));
    let (status, _) = http(
        port,
        "GET",
        "/jsonrpc",
        &[
            ("Origin", "https://ariang.example"),
            ("Upgrade", "websocket"),
            ("Connection", "Upgrade"),
            ("Sec-WebSocket-Version", "13"),
            ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
        ],
        "",
    )
    .await;
    assert_eq!(status, 101);
    server.stop().await;
}
