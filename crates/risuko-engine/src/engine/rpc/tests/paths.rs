use serde_json::{json, Map, Value};

use super::*;
use crate::engine::rpc_paths::ALLOW_ANY_DIR_KEY;

#[tokio::test]
async fn adds_with_a_folder_outside_the_download_folders_are_refused() {
    let (state, config_dir) = make_rpc_state("secret").await;
    let outside = text(&config_dir.path().join("elsewhere"));

    let response = add_paused(&state, json!({"dir": outside})).await;
    assert!(refused(&response), "{response}");
    let message = error_message(&response);
    assert!(message.contains(&outside), "{message}");
    assert!(
        message.contains("Let RPC clients use any local path"),
        "{message}"
    );
    assert_eq!(task_count(&state).await, 0);

    for out in [
        "../escape.bin",
        "/tmp/escape.bin",
        "~/escape.bin",
        "sub/name.bin",
    ] {
        let response = add_paused(&state, json!({"out": out})).await;
        assert!(refused(&response), "{out}: {response}");
    }

    let response = call(
        &state,
        "risuko.addMedia",
        vec![
            json!("https://www.youtube.com/watch?v=x"),
            json!({"out": "~/escape.mp4", "pause": "true"}),
        ],
    )
    .await;
    assert!(refused(&response), "{response}");
    assert!(
        error_message(&response).contains("leads outside the save folder"),
        "{response}"
    );

    let options = json!({"dir": outside, "pause": "true"});
    let calls = [
        (
            "aria2.addTorrent",
            vec![json!("AAAA"), json!([]), options.clone()],
        ),
        ("aria2.addMetalink", vec![json!("AAAA"), options.clone()]),
        ("risuko.addNzb", vec![json!("AAAA"), options.clone()]),
        (
            "risuko.addMedia",
            vec![json!("https://www.youtube.com/watch?v=x"), options.clone()],
        ),
        (
            "risuko.addEd2k",
            vec![
                json!("ed2k://|file|a.bin|1|0123456789ABCDEF0123456789ABCDEF|/"),
                options,
            ],
        ),
    ];
    for (method, params) in calls {
        let response = call(&state, method, params).await;
        assert!(refused(&response), "{method}: {response}");
    }
    assert_eq!(task_count(&state).await, 0);
}

#[tokio::test]
async fn adds_inside_the_download_folders_or_without_a_folder_are_accepted() {
    let (state, config_dir) = make_rpc_state("secret").await;
    let inside = text(&config_dir.path().join("downloads").join("sub"));

    let response = add_paused(&state, json!({"dir": inside, "out": "name.bin"})).await;
    assert!(response["result"].is_string(), "{response}");
    let response = add_paused(&state, json!({})).await;
    assert!(response["result"].is_string(), "{response}");

    let videos = config_dir.path().join("videos");
    let mut opts = Map::new();
    opts.insert("file-category-dirs".into(), json!({"video": text(&videos)}));
    state.manager.change_global_option(opts).await;
    let response = add_paused(&state, json!({"dir": text(&videos.join("x"))})).await;
    assert!(response["result"].is_string(), "{response}");
    assert_eq!(task_count(&state).await, 3);
}

#[tokio::test]
async fn with_the_switch_on_any_folder_is_accepted() {
    let (state, config_dir) = make_rpc_state("secret").await;
    allow_any_dir(&state).await;
    let outside = text(&config_dir.path().join("elsewhere"));
    let response = add_paused(&state, json!({"dir": outside})).await;
    assert!(response["result"].is_string(), "{response}");
    assert_eq!(task_count(&state).await, 1);
}

#[tokio::test]
async fn task_edits_refuse_folders_outside_the_download_folders() {
    let (state, config_dir) = make_rpc_state("secret").await;
    let outside = text(&config_dir.path().join("elsewhere"));
    let inside = text(&config_dir.path().join("downloads").join("sub"));
    let added = add_paused(&state, json!({})).await;
    let gid = added["result"].as_str().unwrap().to_string();

    let response = call(
        &state,
        "aria2.changeOption",
        vec![json!(gid), json!({"dir": outside})],
    )
    .await;
    assert!(refused(&response), "{response}");
    let options = state.manager.get_option(&gid).await.unwrap();
    assert_ne!(options.get("dir"), Some(&json!(outside)));

    for patch in [
        json!({"dir": outside}),
        json!({"options": {"dir": outside}}),
        json!({"out": "../x.bin"}),
        json!({"options": {"out": "/tmp/x.bin"}}),
    ] {
        let response = call(&state, "risuko.updateTask", vec![json!(gid), patch.clone()]).await;
        assert!(refused(&response), "{patch}: {response}");
    }

    let response = call(
        &state,
        "aria2.changeOption",
        vec![json!(gid), json!({"dir": inside})],
    )
    .await;
    assert_eq!(response["result"], "OK", "{response}");
}

#[tokio::test]
async fn global_folder_settings_cannot_be_changed_while_restricted() {
    let (state, config_dir) = make_rpc_state("secret").await;
    let outside = text(&config_dir.path().join("elsewhere"));
    let changes = [
        ("dir", json!(outside)),
        ("file-category-dirs", json!({"video": outside})),
        (
            "task-routing-rules",
            json!([{"id": "r", "label": "All", "pattern": "*", "dir": outside}]),
        ),
    ];
    for (key, value) in &changes {
        let response = call(
            &state,
            "aria2.changeGlobalOption",
            vec![json!({ *key: value })],
        )
        .await;
        assert!(refused(&response), "{key}: {response}");
        assert!(error_message(&response).contains(key), "{response}");
    }
    let global = state.manager.get_global_option().await;
    assert_ne!(global["dir"], json!(outside));
    assert!(global.get("file-category-dirs").is_none());
    assert!(global.get("task-routing-rules").is_none());

    let response = call(
        &state,
        "aria2.changeGlobalOption",
        vec![json!({"max-overall-download-limit": "1024"})],
    )
    .await;
    assert_eq!(response["result"], "OK", "{response}");

    allow_any_dir(&state).await;
    let response = call(
        &state,
        "aria2.changeGlobalOption",
        vec![json!({"dir": outside})],
    )
    .await;
    assert_eq!(response["result"], "OK", "{response}");
    assert_eq!(
        state.manager.get_global_option().await["dir"],
        json!(outside)
    );
}

#[tokio::test]
async fn rpc_access_switches_cannot_be_changed_over_rpc() {
    for allowed in [false, true] {
        let (state, _config_dir) = make_rpc_state("secret").await;
        if allowed {
            allow_any_dir(&state).await;
        }
        for key in [ALLOW_ANY_DIR_KEY, ALLOW_ORIGIN_ALL_KEY] {
            for value in [json!(true), json!("true"), json!(false)] {
                let response = call(
                    &state,
                    "aria2.changeGlobalOption",
                    vec![json!({ key: value })],
                )
                .await;
                assert!(refused(&response), "{allowed} {value}: {response}");
                assert!(error_message(&response).contains(key), "{response}");
            }
        }
        let response = call(
            &state,
            "aria2.changeGlobalOption",
            vec![json!({"max-overall-download-limit": "2048", ALLOW_ANY_DIR_KEY: true})],
        )
        .await;
        assert!(refused(&response), "{response}");

        let global = state.manager.get_global_option().await;
        assert_ne!(global["max-overall-download-limit"], "2048");
        let options = crate::engine::options::EngineOptions {
            global: global.as_object().cloned().unwrap(),
        };
        assert_eq!(
            options.get_bool(ALLOW_ANY_DIR_KEY).unwrap_or(false),
            allowed
        );
    }
}

#[tokio::test]
async fn routing_rules_must_stay_inside_the_download_folders() {
    let (state, config_dir) = make_rpc_state("secret").await;
    let outside = text(&config_dir.path().join("elsewhere"));
    let inside = text(&config_dir.path().join("downloads").join("iso"));
    let rule =
        |id: &str, dir: &str| json!({"id": id, "label": "ISO", "pattern": "*.iso", "dir": dir});

    let response = call(&state, "aria2.addRoutingRule", vec![rule("a", &outside)]).await;
    assert!(refused(&response), "{response}");
    assert!(state.manager.list_routing_rules().await.is_empty());

    let response = call(&state, "aria2.addRoutingRule", vec![rule("b", &inside)]).await;
    assert_eq!(response["result"]["dir"], json!(inside), "{response}");
    let response = call(&state, "aria2.updateRoutingRule", vec![rule("b", &outside)]).await;
    assert!(refused(&response), "{response}");
    assert_eq!(state.manager.list_routing_rules().await[0].dir, inside);

    let trusted = config_dir.path().join("trusted");
    state
        .manager
        .add_routing_rule(crate::engine::routing::TaskRoutingRule {
            id: "t".into(),
            label: "Trusted".into(),
            pattern: "*.bin".into(),
            dir: text(&trusted),
            enabled: true,
        })
        .await
        .unwrap();
    let response = call(
        &state,
        "aria2.addRoutingRule",
        vec![rule("c", &text(&trusted.join("deeper")))],
    )
    .await;
    assert!(refused(&response), "{response}");
    let response = add_paused(&state, json!({"dir": text(&trusted.join("x"))})).await;
    assert!(response["result"].is_string(), "{response}");
}

#[tokio::test]
async fn a_rule_with_an_outside_folder_can_be_edited_while_its_folder_stays() {
    fn rule(id: &str, label: &str, dir: &str) -> Value {
        json!({"id": id, "label": label, "pattern": "*.img", "dir": dir})
    }

    let (state, config_dir) = make_rpc_state("secret").await;
    let mine = text(&config_dir.path().join("mine"));
    let other = text(&config_dir.path().join("other"));
    let inside = text(&config_dir.path().join("downloads").join("iso"));
    let stored_rule = |id: &str, dir: &str| crate::engine::routing::TaskRoutingRule {
        id: id.into(),
        label: "Mine".into(),
        pattern: "*.iso".into(),
        dir: dir.into(),
        enabled: true,
    };
    for (id, dir) in [("m", &mine), ("d", &inside), ("d", &mine)] {
        state
            .manager
            .add_routing_rule(stored_rule(id, dir))
            .await
            .unwrap();
    }

    let response = call(
        &state,
        "aria2.updateRoutingRule",
        vec![rule("m", "Images", &mine)],
    )
    .await;
    assert_eq!(response["result"], "OK", "{response}");
    let stored = state.manager.list_routing_rules().await;
    assert_eq!(stored[0].label, "Images");
    assert_eq!(stored[0].pattern, "*.img");
    assert_eq!(stored[0].dir, mine);

    let unlabelled = json!({"id": "m", "pattern": "*.img", "dir": mine});
    let response = call(&state, "aria2.updateRoutingRule", vec![unlabelled]).await;
    assert_eq!(response["result"], "OK", "{response}");
    assert_eq!(state.manager.list_routing_rules().await, stored);

    for (id, dir) in [("m", &other), ("x", &mine), ("x", &other), ("d", &mine)] {
        let response = call(
            &state,
            "aria2.updateRoutingRule",
            vec![rule(id, "Moved", dir)],
        )
        .await;
        assert!(refused(&response), "{id} {dir}: {response}");
        assert_eq!(state.manager.list_routing_rules().await, stored);
    }

    let response = call(
        &state,
        "aria2.addRoutingRule",
        vec![rule("m", "Images", &mine)],
    )
    .await;
    assert!(refused(&response), "{response}");
    assert_eq!(state.manager.list_routing_rules().await, stored);
}

#[tokio::test]
async fn multicall_checks_every_entry() {
    let (state, config_dir) = make_rpc_state("secret").await;
    let outside = text(&config_dir.path().join("elsewhere"));
    let inside = text(&config_dir.path().join("downloads"));
    let request = json!({
        "jsonrpc": "2.0",
        "id": "1",
        "method": "system.multicall",
        "params": [[
            {
                "methodName": "aria2.addUri",
                "params": ["token:secret", ["http://127.0.0.1:1/a.bin"], {"dir": outside, "pause": "true"}]
            },
            {
                "methodName": "aria2.addUri",
                "params": ["token:secret", ["http://127.0.0.1:1/b.bin"], {"dir": inside, "pause": "true"}]
            },
            {
                "methodName": "aria2.changeGlobalOption",
                "params": ["token:secret", { ALLOW_ANY_DIR_KEY: true }]
            }
        ]]
    });
    let response = protocol::answer_request(&state, request).await.unwrap();
    let results = response["result"].as_array().unwrap();
    assert_eq!(results.len(), 3, "{response}");
    assert_eq!(results[0]["code"], INVALID_PARAMS, "{response}");
    assert!(results[1][0].is_string(), "{response}");
    assert_eq!(results[2]["code"], INVALID_PARAMS, "{response}");
    assert_eq!(task_count(&state).await, 1);
}
