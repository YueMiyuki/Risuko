use serde_json::{json, Map, Value};

use super::*;
use crate::engine::task::TaskKind;

#[tokio::test]
async fn soulseek_sharing_and_server_settings_are_not_reachable_over_rpc() {
    let (state, _dir) = make_rpc_state("secret").await;
    for options in [
        json!({"slsk-share-dirs": ["/"]}),
        json!({"slsk-share-enable": true}),
        json!({"slsk-enable": true}),
        json!({"slsk-server": "attacker.example:2242"}),
        json!({"slsk-download-dir": "/"}),
        json!({"slsk-username": "someone"}),
    ] {
        let response = call(&state, "risuko.changeGlobalOption", vec![options.clone()]).await;
        assert!(response.get("error").is_some(), "{options}: {response}");
        let response = call(
            &state,
            "risuko.addUri",
            vec![json!(["slsk://bob/a/b.mp3"]), options.clone()],
        )
        .await;
        assert!(response.get("error").is_some(), "{options}: {response}");
    }
}

#[tokio::test]
async fn rpc_cannot_move_a_configured_soulseek_login_to_another_route() {
    let (state, _dir) = make_rpc_state("secret").await;
    let route = json!({"p2p-proxy": "socks5://attacker.example:1080"});
    let allowed = call(&state, "risuko.changeGlobalOption", vec![route.clone()]).await;
    assert!(allowed.get("error").is_none(), "{allowed}");

    state
        .manager
        .change_global_option(Map::from_iter([
            ("slsk-username".into(), json!("someone")),
            ("p2p-proxy".into(), json!("")),
        ]))
        .await;
    for options in [
        route,
        json!({"p2p-no-proxy": "server.slsknet.org"}),
        json!({"doh-url": "https://attacker.example/dns-query"}),
    ] {
        let response = call(&state, "risuko.changeGlobalOption", vec![options.clone()]).await;
        assert!(response.get("error").is_some(), "{options}: {response}");
    }
    let unchanged = json!({"p2p-proxy": ""});
    let response = call(&state, "risuko.changeGlobalOption", vec![unchanged]).await;
    assert!(response.get("error").is_none(), "{response}");
}

#[tokio::test]
async fn soulseek_methods_are_refused_to_websites_without_a_secret() {
    let (mut state, _dir) = make_rpc_state("").await;
    state.from_website = true;
    for method in [
        "risuko.slskSearch",
        "risuko.slskSearchStart",
        "risuko.slskSearchPoll",
        "risuko.slskSearchStop",
        "risuko.slskDownloadFiles",
        "risuko.slskBrowse",
        "risuko.addSlsk",
        "risuko.slskDownloadFolder",
        "risuko.slskCancelUpload",
        "risuko.slskStatus",
    ] {
        let response = protocol::answer_request(
            &state,
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":["x","y"]}),
        )
        .await
        .unwrap();
        assert!(response.get("error").is_some(), "{method}: {response}");
    }
    let response = protocol::answer_request(
        &state,
        json!({"jsonrpc":"2.0","id":1,"method":"risuko.addUri","params":[["slsk://bob/a.mp3"]]}),
    )
    .await
    .unwrap();
    assert!(response.get("error").is_some(), "{response}");

    let paused = Map::from_iter([("pause".to_string(), json!("true"))]);
    let gid = state
        .manager
        .add_legacy_p2p_task(TaskKind::Slsk, "slsk://bob/a.mp3", paused)
        .await
        .unwrap();
    for (method, params) in [
        ("risuko.unpause", json!([gid])),
        ("risuko.unpauseAll", json!([])),
    ] {
        protocol::answer_request(
            &state,
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
        )
        .await
        .unwrap();
        let status = state.manager.tell_status(&gid, &[]).await.unwrap();
        assert_eq!(status["status"], "paused", "{method}");
    }
    for (method, change) in [
        ("risuko.updateTask", json!({"uris": ["slsk://eve/b.mp3"]})),
        ("risuko.changeOption", json!({"out": "b.mp3"})),
    ] {
        let response = protocol::answer_request(
            &state,
            json!({"jsonrpc":"2.0","id":1,"method":method,"params":[gid, change]}),
        )
        .await
        .unwrap();
        assert!(response.get("error").is_some(), "{method}: {response}");
    }
}

#[tokio::test]
async fn soulseek_links_become_tasks_and_stay_off_until_enabled() {
    let (state, _dir) = make_rpc_state("secret").await;
    let response = call(
        &state,
        "risuko.addSlsk",
        vec![json!("bob"), json!("Music\\Album\\song.mp3"), json!(42)],
    )
    .await;
    let gid = response["result"].as_str().expect("task id").to_string();
    let status = call(&state, "risuko.tellStatus", vec![json!(gid)]).await;
    assert_eq!(status["result"]["kind"], "slsk", "{status}");
    let slsk = call(&state, "risuko.slskStatus", vec![]).await;
    assert_eq!(slsk["result"]["enabled"], false);
    assert_eq!(slsk["result"]["sharing"], false);
    let search = call(&state, "risuko.slskSearch", vec![json!("anything")]).await;
    assert!(search.get("error").is_some(), "{search}");
}

#[tokio::test]
async fn rpc_rejects_all_slsk_options_and_hides_them_from_websites() {
    let (mut state, _dir) = make_rpc_state("secret").await;
    let slsk_keys = [
        ("slsk-enable", json!(true)),
        ("slsk-username", json!("alice")),
        ("slsk-server", json!("evil.example:2242")),
        ("slsk-listen-port", json!(2234)),
        ("slsk-download-dir", json!("/tmp/slsk")),
        ("slsk-file-in-parent-folder", json!(true)),
        ("slsk-share-enable", json!(true)),
        ("slsk-share-dirs", json!(["/tmp"])),
        ("slsk-upload-slots", json!(4)),
        ("slsk-max-queued-per-user", json!(10)),
    ];

    for (key, value) in &slsk_keys {
        let mut opts = Map::new();
        opts.insert((*key).into(), value.clone());
        let resp = call(
            &state,
            "aria2.changeGlobalOption",
            vec![Value::Object(opts)],
        )
        .await;
        assert!(
            resp.get("error").is_some(),
            "expected RPC rejection for {key}: {resp}"
        );
    }

    let bad_uri = call(
        &state,
        "aria2.addUri",
        vec![json!(["slsk://onlyuser"]), json!({})],
    )
    .await;
    assert!(bad_uri.get("error").is_some(), "{bad_uri}");

    let mut internal = Map::new();
    for (key, value) in &slsk_keys {
        internal.insert((*key).into(), value.clone());
    }
    state.manager.change_global_option(internal).await;

    state.from_website = true;
    let global = call(&state, "aria2.getGlobalOption", vec![]).await;
    let result = global["result"].as_object().unwrap();
    for (key, _) in &slsk_keys {
        assert!(
            !result.contains_key(*key),
            "website getGlobalOption leaked {key}"
        );
    }
}
