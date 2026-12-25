use serde_json::{json, Map};

use super::*;

#[tokio::test]
async fn empty_batch_is_an_invalid_request() {
    let (state, _dir) = make_rpc_state("").await;
    let response = protocol::answer(&state, json!([])).await.unwrap();
    assert_eq!(response["error"]["code"], INVALID_REQUEST);
    let response = protocol::answer(&state, json!(7)).await.unwrap();
    assert_eq!(response["error"]["code"], INVALID_REQUEST);
}

#[tokio::test]
async fn multicall_mixed_nested_auth_standard_shape_keeps_processing() {
    let (state, _config_dir) = make_rpc_state("secret").await;
    let request = json!({
        "jsonrpc": "2.0",
        "id": "1",
        "method": "system.multicall",
        "params": [[
            {
                "methodName": "aria2.getVersion",
                "params": []
            },
            {
                "methodName": "aria2.getVersion",
                "params": ["token:secret"]
            }
        ]]
    });

    let response = protocol::answer_request(&state, request).await.unwrap();
    let results = response.get("result").and_then(|v| v.as_array()).unwrap();

    assert_eq!(results.len(), 2);
    assert_eq!(results[0].get("code").and_then(|v| v.as_i64()), Some(1));
    assert_eq!(
        results[0].get("message").and_then(|v| v.as_str()),
        Some("Unauthorized")
    );

    let success = results[1].as_array().unwrap();
    let version_obj = success.first().and_then(|v| v.as_object()).unwrap();
    assert_eq!(
        version_obj.get("version").and_then(|v| v.as_str()),
        Some(concat!("risuko-engine/", env!("CARGO_PKG_VERSION")))
    );
}

#[tokio::test]
async fn multicall_mixed_nested_auth_legacy_shape_keeps_processing() {
    let (state, _config_dir) = make_rpc_state("secret").await;
    let request = json!({
        "jsonrpc": "2.0",
        "id": "1",
        "method": "system.multicall",
        "params": [
            "token:secret",
            [
                {
                    "methodName": "aria2.getVersion",
                    "params": ["token:wrong"]
                },
                {
                    "methodName": "aria2.getVersion",
                    "params": ["token:secret"]
                }
            ]
        ]
    });

    let response = protocol::answer_request(&state, request).await.unwrap();
    let results = response.get("result").and_then(|v| v.as_array()).unwrap();

    assert_eq!(results.len(), 2);
    assert_eq!(results[0].get("code").and_then(|v| v.as_i64()), Some(1));
    assert_eq!(
        results[0].get("message").and_then(|v| v.as_str()),
        Some("Unauthorized")
    );

    let success = results[1].as_array().unwrap();
    let version_obj = success.first().and_then(|v| v.as_object()).unwrap();
    assert_eq!(
        version_obj.get("version").and_then(|v| v.as_str()),
        Some(concat!("risuko-engine/", env!("CARGO_PKG_VERSION")))
    );
}

#[tokio::test]
async fn get_version_aria2next_reports_product() {
    let (mut state, _config_dir) = make_rpc_state("secret").await;
    state.listener = Listener::PeerBanHelper;
    let request = json!({
        "jsonrpc": "2.0",
        "id": "1",
        "method": "aria2.getVersion",
        "params": ["token:secret"]
    });
    let response = protocol::answer_request(&state, request).await.unwrap();
    let result = response.get("result").and_then(|v| v.as_object()).unwrap();
    assert_eq!(
        result.get("product").and_then(|v| v.as_str()),
        Some("aria2-next")
    );
    assert_eq!(
        result.get("version").and_then(|v| v.as_str()),
        Some("1.37.0")
    );
}

#[tokio::test]
async fn set_bt_peer_blocklist_returns_counters() {
    let (state, _config_dir) = make_rpc_state("secret").await;
    let request = json!({
        "jsonrpc": "2.0",
        "id": "1",
        "method": "aria2.setBtPeerBlocklist",
        "params": ["token:secret", ["1.2.3.4", "10.0.0.0/8"]]
    });
    let response = protocol::answer_request(&state, request).await.unwrap();
    let result = response
        .get("result")
        .unwrap_or_else(|| panic!("expected result, got {response}"));
    assert_eq!(result.get("ruleCount").and_then(|v| v.as_u64()), Some(2));
    assert!(result.get("revision").and_then(|v| v.as_u64()).is_some());
    assert!(result
        .get("disconnectedPeers")
        .and_then(|v| v.as_u64())
        .is_some());
    assert!(result
        .get("removedPeers")
        .and_then(|v| v.as_u64())
        .is_some());
}

#[tokio::test]
async fn set_bt_peer_blocklist_rejects_missing_array() {
    let (state, _config_dir) = make_rpc_state("secret").await;
    let request = json!({
        "jsonrpc": "2.0",
        "id": "1",
        "method": "aria2.setBtPeerBlocklist",
        "params": ["token:secret"]
    });
    let response = protocol::answer_request(&state, request).await.unwrap();
    let error = response.get("error").expect("expected parameter error");
    assert_eq!(
        error.get("code").and_then(|v| v.as_i64()),
        Some(INVALID_PARAMS)
    );
}

#[tokio::test]
async fn add_uri_starts_the_right_kind_of_task() {
    let (state, _config_dir) = make_rpc_state("secret").await;
    let paused = || json!({"pause": "true"});
    let mut gids = Vec::new();
    for (uri, kind) in [
        ("ftp://127.0.0.1:1/f.bin", "ftp"),
        ("sftp://127.0.0.1:1/f.bin", "ftp"),
        ("http://127.0.0.1:1/live/index.m3u8", "m3u8"),
        (
            "ed2k://|file|a.bin|1|0123456789ABCDEF0123456789ABCDEF|/",
            "ed2k",
        ),
    ] {
        let response = call(&state, "aria2.addUri", vec![json!([uri]), paused()]).await;
        let gid = response["result"]
            .as_str()
            .unwrap_or_else(|| panic!("{uri}: {response}"))
            .to_string();
        let status = call(
            &state,
            "aria2.tellStatus",
            vec![json!(gid), json!(["kind", "status"])],
        )
        .await;
        assert_eq!(status["result"]["kind"], json!(kind), "{uri}: {status}");
        assert_eq!(
            status["result"]["status"],
            json!("paused"),
            "{uri}: {status}"
        );
        gids.push(gid);
    }

    let response = call(
        &state,
        "aria2.addUri",
        vec![
            json!(["http://127.0.0.1:1/a.bin", "ftp://127.0.0.1:1/a.bin"]),
            paused(),
        ],
    )
    .await;
    let message = error_message(&response);
    assert!(
        message.contains("mirrors") && message.contains("http or https"),
        "{response}"
    );

    let response = call(
        &state,
        "aria2.addUri",
        vec![
            json!(["dchub://hub.example.com:411/?TTH=ABCDEFGHIJKLMNOPQRSTUVWXYZ234567ABCDEFG&xl=42&dn=a.bin"]),
            paused(),
        ],
    )
    .await;
    assert!(response["error"].is_object(), "{response}");
    assert!(
        error_message(&response).contains("cannot be added over RPC"),
        "{response}"
    );
    assert_eq!(task_count(&state).await, gids.len());

    for gid in gids {
        let response = call(&state, "aria2.remove", vec![json!(gid)]).await;
        assert_eq!(response["result"], json!(gid), "{response}");
    }
}

#[tokio::test]
async fn change_option_and_update_task_stamp_rpc_untrusted() {
    let (state, _dir) = make_rpc_state("secret").await;
    let mut pause = Map::new();
    pause.insert("pause".into(), json!("true"));
    let gid1 = state
        .manager
        .add_http_task(vec!["https://trusted.example/1.bin".into()], pause.clone())
        .await
        .unwrap();
    let gid2 = state
        .manager
        .add_http_task(vec!["https://trusted.example/2.bin".into()], pause)
        .await
        .unwrap();

    let r1 = call(
        &state,
        "aria2.changeOption",
        vec![json!(gid1), json!({"max-download-limit": "10K"})],
    )
    .await;
    assert_eq!(r1["result"], "OK", "{r1}");
    let opts1 = state.manager.get_option(&gid1).await.unwrap();
    assert_eq!(opts1["risuko-rpc-untrusted"], json!(true));

    let r2 = call(
        &state,
        "risuko.updateTask",
        vec![
            json!(gid2),
            json!({"uris": ["https://redirected.example/2.bin"]}),
        ],
    )
    .await;
    assert!(r2.get("result").is_some(), "{r2}");
    let opts2 = state.manager.get_option(&gid2).await.unwrap();
    assert_eq!(opts2["risuko-rpc-untrusted"], json!(true));
}

#[tokio::test]
async fn rpc_change_option_rejects_torrent_layout_mutations_and_tell_status_hides_internal_flags() {
    let (state, dir) = make_rpc_state("secret").await;
    let mut pause = Map::new();
    pause.insert("pause".into(), json!(true));
    let gid = state
        .manager
        .add_magnet_task(&format!("magnet:?xt=urn:btih:{}", "ab".repeat(20)), pause)
        .await
        .unwrap();

    for opts in [
        json!({"dir": dir.path().join("sub").to_string_lossy()}),
        json!({"out": "other.bin"}),
        json!({"bt-create-subfolder": false}),
    ] {
        let resp = call(
            &state,
            "aria2.changeOption",
            vec![json!(&gid), opts.clone()],
        )
        .await;
        assert!(
            resp.get("error").is_some(),
            "expected rejection for {opts}: {resp}"
        );
    }

    let status = call(&state, "aria2.tellStatus", vec![json!(&gid)]).await;
    let result = status.get("result").unwrap();
    assert!(result.get("btFilesInitialized").is_none(), "{result}");
    assert!(result.get("seedInPlace").is_none(), "{result}");
    assert!(result.get("completedBeforeRemove").is_none(), "{result}");
}

// Every method is reachable by other programs, so a new one is added here on purpose
#[tokio::test]
async fn the_listed_methods_are_the_audited_ones() {
    let audited = "addUri addMedia addTorrent addMetalink addNzb addEd2k remove forceRemove \
        pause forcePause pauseAll forcePauseAll unpause unpauseAll tellStatus tellActive \
        tellWaiting tellStopped getGlobalStat changeOption updateTask changeGlobalOption \
        getOption getGlobalOption changePosition getPeers setBtPeerBlocklist getUris getFiles \
        getServers getSessionInfo shutdown forceShutdown saveSession purgeDownloadResult \
        removeDownloadResult getVersion listRoutingRules addRoutingRule updateRoutingRule \
        removeRoutingRule resolveRouting slskStatus slskSearch slskSearchStart slskSearchPoll \
        slskSearchStop slskDownloadFiles slskBrowse addSlsk slskDownloadFolder slskCancelUpload";
    let expected: Vec<String> = audited
        .split_whitespace()
        .flat_map(|name| [format!("aria2.{name}"), format!("risuko.{name}")])
        .chain(
            ["multicall", "listMethods", "listNotifications"].map(|name| format!("system.{name}")),
        )
        .collect();
    let (state, _dir) = make_rpc_state("secret").await;
    let listed = call(&state, "system.listMethods", vec![]).await;
    assert_eq!(listed["result"], json!(expected));
}
