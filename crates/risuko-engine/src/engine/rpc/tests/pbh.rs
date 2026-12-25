use serde_json::{json, Value};

use super::*;
use crate::engine::rpc::pbh::READABLE_OPTIONS;

async fn pbh_state() -> (RpcState, TempDir) {
    let (mut state, config_dir) = make_rpc_state("secret").await;
    state.listener = Listener::PeerBanHelper;
    (state, config_dir)
}

#[tokio::test]
async fn pbh_listener_refuses_methods_outside_its_list() {
    let (state, _config_dir) = pbh_state().await;
    let gid = json!("0000000000000000");
    let calls = [
        ("aria2.addUri", vec![json!(["http://127.0.0.1:1/a"])]),
        ("aria2.shutdown", vec![]),
        (
            "aria2.changeOption",
            vec![gid.clone(), json!({"dir": "/tmp/x"})],
        ),
        ("risuko.remove", vec![gid.clone()]),
        ("aria2.tellStatus", vec![gid.clone()]),
        ("aria2.getOption", vec![gid]),
        ("aria2.saveSession", vec![]),
    ];
    for (method, params) in calls {
        let response = call(&state, method, params).await;
        assert_eq!(
            response["error"]["code"], METHOD_NOT_FOUND,
            "{method}: {response}"
        );
    }
    for method in ["aria2.tellActive", "aria2.tellWaiting"] {
        let response = call(&state, method, vec![]).await;
        assert_eq!(response["result"], json!([]), "{method}: {response}");
    }
}

#[tokio::test]
async fn pbh_listener_refuses_multicall() {
    let (state, _config_dir) = pbh_state().await;
    let request = json!({
        "jsonrpc": "2.0",
        "id": "1",
        "method": "system.multicall",
        "params": [[{
            "methodName": "aria2.addUri",
            "params": ["token:secret", ["http://127.0.0.1:1/a"]]
        }]]
    });
    let response = protocol::answer_request(&state, request).await.unwrap();
    assert_eq!(response["error"]["code"], METHOD_NOT_FOUND, "{response}");
}

#[tokio::test]
async fn pbh_listener_checks_every_batch_item() {
    let (state, _config_dir) = pbh_state().await;
    let batch = json!([
        authed_call("aria2.getVersion", vec![]),
        authed_call("aria2.addUri", vec![json!(["http://127.0.0.1:1/a"])]),
    ]);
    let response = protocol::answer(&state, batch).await.unwrap();
    let items = response.as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert!(items[0].get("result").is_some(), "{response}");
    assert_eq!(items[1]["error"]["code"], METHOD_NOT_FOUND, "{response}");
}

#[tokio::test]
async fn pbh_listener_answers_what_peerbanhelper_calls() {
    let (state, _config_dir) = pbh_state().await;
    let fields = json!(["gid", "status"]);
    let calls = [
        ("aria2.getVersion", vec![]),
        ("aria2.tellActive", vec![fields.clone()]),
        ("aria2.tellWaiting", vec![fields.clone()]),
        ("aria2.tellStopped", vec![fields]),
        ("aria2.getGlobalOption", vec![]),
        ("aria2.getGlobalStat", vec![]),
        ("aria2.setBtPeerBlocklist", vec![json!(["192.0.2.1"])]),
    ];
    for (method, params) in calls {
        let response = call(&state, method, params).await;
        assert!(response.get("result").is_some(), "{method}: {response}");
        assert!(response.get("error").is_none(), "{method}: {response}");
    }
}

#[tokio::test]
async fn pbh_listener_global_options_hide_everything_else() {
    let (mut state, _config_dir) = make_rpc_state("secret").await;
    let changed = call(
        &state,
        "aria2.changeGlobalOption",
        vec![json!({
            "rpc-secret": "topsecret",
            "ftp-passwd": "pw",
            "max-overall-download-limit": "1024"
        })],
    )
    .await;
    assert_eq!(changed["result"], "OK", "{changed}");

    state.listener = Listener::PeerBanHelper;
    let response = call(&state, "aria2.getGlobalOption", vec![]).await;
    let result = response["result"].as_object().unwrap();
    for key in result.keys() {
        assert!(READABLE_OPTIONS.contains(&key.as_str()), "{key}");
    }
    assert!(result.contains_key("max-overall-download-limit"));
    let text = response["result"].to_string();
    assert!(!text.contains("topsecret"), "{text}");
    assert!(!text.contains("ftp-passwd"), "{text}");
}

#[tokio::test]
async fn pbh_listener_limits_writable_options() {
    let (state, _config_dir) = pbh_state().await;

    let response = call(
        &state,
        "aria2.changeGlobalOption",
        vec![json!({
            "max-overall-upload-limit": "2048",
            "max-overall-download-limit": "0"
        })],
    )
    .await;
    assert_eq!(response["result"], "OK", "{response}");

    let response = call(
        &state,
        "aria2.changeGlobalOption",
        vec![json!({"listen-port": 23456})],
    )
    .await;
    assert_eq!(response["result"], "OK", "{response}");

    let response = call(
        &state,
        "aria2.changeGlobalOption",
        vec![json!({"dir": "/tmp/x"})],
    )
    .await;
    assert_eq!(response["error"]["code"], INVALID_PARAMS, "{response}");

    let response = call(
        &state,
        "aria2.changeGlobalOption",
        vec![json!({"max-overall-upload-limit": "1", "rpc-secret": "x"})],
    )
    .await;
    assert!(response.get("error").is_some(), "{response}");

    let global = state.manager.get_global_option().await;
    assert_eq!(global["max-overall-upload-limit"], "2048");
    assert_ne!(global.get("dir"), Some(&json!("/tmp/x")));
    assert!(global.get("rpc-secret").is_none());
}

#[tokio::test]
async fn pbh_listener_lists_only_its_methods() {
    let (state, _config_dir) = pbh_state().await;
    let response = call(&state, "system.listMethods", vec![]).await;
    let methods: Vec<&str> = response["result"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(methods.contains(&"aria2.getPeers"));
    assert!(methods.contains(&"risuko.setBtPeerBlocklist"));
    assert!(!methods.contains(&"aria2.addUri"));
    assert!(!methods.contains(&"system.multicall"));
}

#[tokio::test]
async fn standard_listener_is_unchanged() {
    let (state, _config_dir) = make_rpc_state("secret").await;
    let response = call(&state, "aria2.getGlobalOption", vec![]).await;
    let result = response["result"].as_object().unwrap();
    assert!(result
        .keys()
        .any(|key| !READABLE_OPTIONS.contains(&key.as_str())));
    assert!(result.contains_key("dir"));

    let response = call(&state, "system.listMethods", vec![]).await;
    let methods: Vec<&str> = response["result"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    assert!(methods.contains(&"aria2.addUri"));
}
