use serde_json::json;

use super::*;

const PASTED_KEY: &str =
    "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----";

#[tokio::test]
async fn adds_that_name_a_cookie_or_netrc_file_are_refused() {
    let (state, config_dir) = make_rpc_state("secret").await;
    let file = text(&config_dir.path().join("secrets.txt"));
    for key in ["load-cookies", "netrc-path"] {
        let response = add_paused(&state, json!({ key: file })).await;
        assert!(refused(&response), "{key}: {response}");
        let message = error_message(&response);
        assert!(message.contains(&file), "{message}");
        assert!(message.contains(key), "{message}");
        assert!(
            message.contains("Let RPC clients use any local path"),
            "{message}"
        );
    }
    let response = add_paused(&state, json!({"load-cookies": 7})).await;
    assert!(refused(&response), "{response}");
    let response = call(
        &state,
        "risuko.addMedia",
        vec![
            json!("https://www.youtube.com/watch?v=x"),
            json!({"cookies": file, "pause": "true"}),
        ],
    )
    .await;
    assert!(refused(&response), "{response}");
    assert!(
        error_message(&response).contains("cookies names a file"),
        "{response}"
    );
    assert_eq!(task_count(&state).await, 0);
}

#[tokio::test]
async fn adds_with_an_empty_cookie_file_are_accepted() {
    let (state, _config_dir) = make_rpc_state("secret").await;
    let response = add_paused(&state, json!({"load-cookies": ""})).await;
    assert!(response["result"].is_string(), "{response}");
    assert_eq!(task_count(&state).await, 1);
}

#[tokio::test]
async fn a_saved_login_cannot_be_named_over_rpc() {
    let (state, _config_dir) = make_rpc_state("secret").await;
    let options = json!({"saved-login": "some-destination"});
    let added = add_paused(&state, json!({})).await;
    let gid = added["result"].as_str().unwrap().to_string();
    for allowed_any_dir in [false, true] {
        if allowed_any_dir {
            allow_any_dir(&state).await;
        }
        let response = add_paused(&state, options.clone()).await;
        assert!(refused(&response), "{response}");
        assert!(
            error_message(&response).contains("saved-login can only be set from the app"),
            "{response}"
        );
        let edits = [
            ("aria2.changeOption", vec![json!(gid), options.clone()]),
            (
                "risuko.updateTask",
                vec![json!(gid), json!({ "options": options })],
            ),
            ("aria2.changeGlobalOption", vec![options.clone()]),
        ];
        for (method, params) in edits {
            let response = call(&state, method, params).await;
            assert!(refused(&response), "{method}: {response}");
        }
    }
    assert_eq!(task_count(&state).await, 1);
    let task = state.manager.get_option(&gid).await.unwrap();
    assert!(task.get("saved-login").is_none(), "{task}");
    let global = state.manager.get_global_option().await;
    assert!(global.get("saved-login").is_none(), "{global}");
}

#[tokio::test]
async fn sftp_key_files_need_the_switch() {
    let (state, config_dir) = make_rpc_state("secret").await;
    let key_file = text(&config_dir.path().join("id_ed25519"));
    let options = json!({"sftp-private-key": key_file});

    let response = add_paused(&state, options.clone()).await;
    assert!(refused(&response), "{response}");
    let message = error_message(&response);
    assert!(message.contains(&key_file), "{message}");
    assert!(
        message.contains("sftp-private-key names a file"),
        "{message}"
    );
    assert_eq!(task_count(&state).await, 0);

    let added = add_paused(&state, json!({})).await;
    let gid = added["result"].as_str().unwrap().to_string();
    let edits = [
        ("aria2.changeOption", vec![json!(gid), options.clone()]),
        (
            "risuko.updateTask",
            vec![json!(gid), json!({ "options": options })],
        ),
        ("aria2.changeGlobalOption", vec![options.clone()]),
    ];
    for (method, params) in &edits {
        let response = call(&state, method, params.clone()).await;
        assert!(refused(&response), "{method}: {response}");
    }
    let task = state.manager.get_option(&gid).await.unwrap();
    assert!(task.get("sftp-private-key").is_none(), "{task}");
    let global = state.manager.get_global_option().await;
    assert!(global.get("sftp-private-key").is_none(), "{global}");

    allow_any_dir(&state).await;
    let response = add_paused(&state, options.clone()).await;
    assert!(response["result"].is_string(), "{response}");
    for (method, params) in &edits {
        let response = call(&state, method, params.clone()).await;
        assert!(response.get("error").is_none(), "{method}: {response}");
    }
    assert_eq!(
        state.manager.get_global_option().await["sftp-private-key"],
        json!(key_file)
    );
}

#[tokio::test]
async fn a_pasted_sftp_key_is_accepted_and_never_echoed() {
    let (state, config_dir) = make_rpc_state("secret").await;
    let pasted = json!({"sftp-private-key": PASTED_KEY});

    let added = add_paused(&state, pasted.clone()).await;
    let gid = added["result"].as_str().expect("accepted").to_string();
    let calls = [
        ("aria2.changeOption", vec![json!(gid), pasted.clone()]),
        (
            "risuko.updateTask",
            vec![json!(gid), json!({ "options": pasted })],
        ),
        ("aria2.changeGlobalOption", vec![pasted.clone()]),
    ];
    for (method, params) in calls {
        let response = call(&state, method, params).await;
        assert!(response.get("error").is_none(), "{method}: {response}");
    }

    let outside = text(&config_dir.path().join("elsewhere"));
    let cookies = text(&config_dir.path().join("cookies.txt"));
    for options in [
        json!({"sftp-private-key": PASTED_KEY, "dir": outside}),
        json!({"sftp-private-key": PASTED_KEY, "load-cookies": cookies}),
        json!({"sftp-private-key": [PASTED_KEY]}),
    ] {
        let response = add_paused(&state, options.clone()).await;
        assert!(refused(&response), "{options}: {response}");
        let body = response.to_string();
        assert!(!body.contains("PRIVATE KEY"), "{body}");
        assert!(!body.contains("AAAA"), "{body}");
    }
    assert_eq!(task_count(&state).await, 1);
}

#[tokio::test]
async fn with_the_switch_on_cookie_and_netrc_files_are_accepted() {
    let (state, config_dir) = make_rpc_state("secret").await;
    allow_any_dir(&state).await;
    let cookies = text(&config_dir.path().join("cookies.txt"));
    let netrc = text(&config_dir.path().join("netrc"));
    let response = add_paused(
        &state,
        json!({"load-cookies": cookies, "netrc-path": netrc}),
    )
    .await;
    let gid = response["result"].as_str().expect("accepted").to_string();
    let options = state.manager.get_option(&gid).await.unwrap();
    assert_eq!(options["load-cookies"], json!(cookies));
    assert_eq!(options["netrc-path"], json!(netrc));
}

#[tokio::test]
async fn task_edits_refuse_a_cookie_file() {
    let (state, config_dir) = make_rpc_state("secret").await;
    let file = text(&config_dir.path().join("cookies.txt"));
    let added = add_paused(&state, json!({})).await;
    let gid = added["result"].as_str().unwrap().to_string();

    let response = call(
        &state,
        "aria2.changeOption",
        vec![json!(gid), json!({"load-cookies": file})],
    )
    .await;
    assert!(refused(&response), "{response}");
    let response = call(
        &state,
        "risuko.updateTask",
        vec![json!(gid), json!({"options": {"load-cookies": file}})],
    )
    .await;
    assert!(refused(&response), "{response}");
    let options = state.manager.get_option(&gid).await.unwrap();
    assert!(options.get("load-cookies").is_none(), "{options}");
}

#[tokio::test]
async fn the_global_netrc_file_needs_the_switch() {
    let (state, config_dir) = make_rpc_state("secret").await;
    let file = text(&config_dir.path().join("netrc"));
    let change = || {
        call(
            &state,
            "aria2.changeGlobalOption",
            vec![json!({"netrc-path": file})],
        )
    };

    let response = change().await;
    assert!(refused(&response), "{response}");
    assert!(
        error_message(&response).contains("netrc-path"),
        "{response}"
    );
    let global = state.manager.get_global_option().await;
    assert!(global.get("netrc-path").is_none(), "{global}");

    allow_any_dir(&state).await;
    let response = change().await;
    assert_eq!(response["result"], "OK", "{response}");
    assert_eq!(
        state.manager.get_global_option().await["netrc-path"],
        json!(file)
    );
}

#[tokio::test]
async fn multicall_refuses_an_add_that_names_a_cookie_file() {
    let (state, config_dir) = make_rpc_state("secret").await;
    let file = text(&config_dir.path().join("cookies.txt"));
    let request = json!({
        "jsonrpc": "2.0",
        "id": "1",
        "method": "system.multicall",
        "params": [[
            {
                "methodName": "aria2.addUri",
                "params": ["token:secret", ["http://127.0.0.1:1/a.bin"], {"load-cookies": file, "pause": "true"}]
            },
            {
                "methodName": "aria2.addUri",
                "params": ["token:secret", ["http://127.0.0.1:1/b.bin"], {"pause": "true"}]
            }
        ]]
    });
    let response = protocol::answer_request(&state, request).await.unwrap();
    let results = response["result"].as_array().unwrap();
    assert_eq!(results.len(), 2, "{response}");
    assert_eq!(results[0]["code"], INVALID_PARAMS, "{response}");
    assert!(results[1][0].is_string(), "{response}");
    assert_eq!(task_count(&state).await, 1);
}
