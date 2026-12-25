use serde_json::{json, Map, Value};

use super::*;
use crate::engine::rpc::redact::SECRET_OPTIONS;
use crate::engine::rpc_paths;

#[tokio::test]
async fn stored_secrets_are_masked_in_get_global_option() {
    let (state, config_dir) = make_rpc_state("secret").await;
    let mut opts = Map::new();
    opts.insert("ftp-passwd".into(), json!("hunter2"));
    opts.insert("sftp-passwd".into(), json!("hunter3"));
    opts.insert("sftp-private-key-passphrase".into(), json!("pp"));
    opts.insert("pbh-rpc-secret".into(), json!("pbh"));
    opts.insert(
        "sftp-private-key".into(),
        json!("-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----"),
    );
    opts.insert("rpc-secret".into(), json!(""));
    state.manager.change_global_option(opts).await;

    let response = call(&state, "aria2.getGlobalOption", vec![]).await;
    let result = response["result"].as_object().unwrap();
    for key in [
        "ftp-passwd",
        "sftp-passwd",
        "sftp-private-key-passphrase",
        "pbh-rpc-secret",
        "sftp-private-key",
    ] {
        assert_eq!(result[key], json!("********"), "{key}: {response}");
    }
    assert_eq!(result["rpc-secret"], json!(""), "{response}");
    let serialized = response.to_string();
    assert!(!serialized.contains("hunter2"), "{serialized}");
    assert!(!serialized.contains("BEGIN OPENSSH"), "{serialized}");
    assert_eq!(
        result["dir"],
        json!(text(&config_dir.path().join("downloads")))
    );
}

#[tokio::test]
async fn a_key_file_path_is_not_masked() {
    let (state, _config_dir) = make_rpc_state("secret").await;
    let mut opts = Map::new();
    opts.insert("sftp-private-key".into(), json!("/home/u/.ssh/id_ed25519"));
    state.manager.change_global_option(opts).await;

    let response = call(&state, "aria2.getGlobalOption", vec![]).await;
    assert_eq!(
        response["result"]["sftp-private-key"],
        json!("/home/u/.ssh/id_ed25519"),
        "{response}"
    );
}

#[tokio::test]
async fn writing_the_mask_back_keeps_the_stored_secret() {
    let (state, _config_dir) = make_rpc_state("secret").await;
    let mut opts = Map::new();
    opts.insert("ftp-passwd".into(), json!("hunter2"));
    state.manager.change_global_option(opts).await;

    let response = call(
        &state,
        "aria2.changeGlobalOption",
        vec![json!({"ftp-passwd": "********", "max-overall-download-limit": "1K"})],
    )
    .await;
    assert_eq!(response["result"], "OK", "{response}");
    let stored = state.manager.get_global_option().await;
    assert_eq!(stored["ftp-passwd"], json!("hunter2"));
    assert_eq!(stored["max-overall-download-limit"], json!("1K"));

    let response = call(
        &state,
        "aria2.changeGlobalOption",
        vec![json!({"ftp-passwd": "new"})],
    )
    .await;
    assert_eq!(response["result"], "OK", "{response}");
    let stored = state.manager.get_global_option().await;
    assert_eq!(stored["ftp-passwd"], json!("new"));
}

#[tokio::test]
async fn a_global_change_over_rpc_leaves_the_provider_list_alone() {
    let (state, _config_dir) = make_rpc_state("secret").await;
    let response = call(
        &state,
        "aria2.changeGlobalOption",
        vec![json!({
            "usenet-profiles": [{"id": "a", "host": "news.example", "port": 563}],
            "max-overall-download-limit": "1K",
        })],
    )
    .await;
    assert_eq!(response["result"], json!("OK"), "{response}");

    let global = state.manager.get_global_option().await;
    let global = global.as_object().unwrap();
    assert!(!global
        .get("usenet-profiles")
        .is_some_and(|value| value.to_string().contains("news.example")));
    assert_eq!(global.get("max-overall-download-limit"), Some(&json!("1K")));
}

#[tokio::test]
async fn per_task_rpc_methods_enforce_network_and_no_secret_guards() {
    let (no_secret, _dir1) = make_rpc_state("").await;
    let call_open = |method: &str, params: Vec<Value>| {
        let req = json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": method,
            "params": params,
        });
        protocol::answer_request(&no_secret, req)
    };

    let proxy_opt = json!({"all-proxy": "http://127.0.0.1:8080", "pause": "true"});
    let ed2k_opt = json!({"ed2k-server": "1.2.3.4:4661", "pause": "true"});
    let open_calls = [
        (
            "aria2.addUri",
            vec![json!(["http://127.0.0.1:1/a.bin"]), proxy_opt.clone()],
        ),
        (
            "risuko.addEd2k",
            vec![
                json!("ed2k://|file|a.bin|1|0123456789ABCDEF0123456789ABCDEF|/"),
                ed2k_opt.clone(),
            ],
        ),
        (
            "risuko.addMedia",
            vec![
                json!("https://www.youtube.com/watch?v=x"),
                proxy_opt.clone(),
            ],
        ),
        (
            "aria2.addTorrent",
            vec![json!("AAAA"), json!([]), proxy_opt.clone()],
        ),
        ("aria2.addMetalink", vec![json!("AAAA"), proxy_opt.clone()]),
        ("risuko.addNzb", vec![json!("AAAA"), proxy_opt.clone()]),
    ];
    for (method, params) in open_calls {
        let resp = call_open(method, params).await.unwrap();
        assert!(refused(&resp), "{method}: {resp}");
    }

    let added = call_open(
        "aria2.addUri",
        vec![
            json!(["http://127.0.0.1:1/base.bin"]),
            json!({"pause": "true"}),
        ],
    )
    .await
    .unwrap();
    let gid = added["result"].as_str().unwrap().to_string();
    for (method, params) in [
        ("aria2.changeOption", vec![json!(gid), proxy_opt.clone()]),
        (
            "risuko.updateTask",
            vec![json!(gid), json!({"options": ed2k_opt})],
        ),
    ] {
        let resp = call_open(method, params).await.unwrap();
        assert!(refused(&resp), "{method}: {resp}");
    }

    let (authed, _dir2) = make_rpc_state("secret").await;
    let bad_ed2k = json!({"ed2k-server": "127.0.0.1:4661", "pause": "true"});
    let resp = call(
        &authed,
        "risuko.addEd2k",
        vec![
            json!("ed2k://|file|a.bin|1|0123456789ABCDEF0123456789ABCDEF|/"),
            bad_ed2k.clone(),
        ],
    )
    .await;
    assert!(refused(&resp), "{resp}");

    for bad_boot in [
        json!("not-an-ip"),
        json!("127.0.0.1"),
        json!("10.0.0.1"),
        json!("169.254.169.254"),
        json!("::1"),
        json!("fe80::1"),
        json!("1.1.1.1, 192.168.1.1"),
        json!(123),
    ] {
        let resp = call(
            &authed,
            "aria2.changeGlobalOption",
            vec![json!({"doh-bootstrap": bad_boot})],
        )
        .await;
        assert!(refused(&resp), "{bad_boot}: {resp}");
    }
    let ok_boot = call(
        &authed,
        "aria2.changeGlobalOption",
        vec![json!({"doh-bootstrap": "1.1.1.1, 2606:4700:4700::1111"})],
    )
    .await;
    assert_eq!(ok_boot["result"], "OK", "{ok_boot}");

    let task_added = add_paused(&authed, json!({})).await;
    let task_gid = task_added["result"].as_str().unwrap().to_string();
    let resp = call(
        &authed,
        "aria2.changeOption",
        vec![json!(task_gid), bad_ed2k.clone()],
    )
    .await;
    assert!(refused(&resp), "{resp}");
    let resp = call(
        &authed,
        "risuko.updateTask",
        vec![json!(task_gid), json!({"options": bad_ed2k})],
    )
    .await;
    assert!(refused(&resp), "{resp}");
}

#[tokio::test]
async fn get_files_and_get_servers_redact_url_credentials() {
    let (state, _dir) = make_rpc_state("secret").await;
    let added = call(
        &state,
        "aria2.addUri",
        vec![
            json!(["https://alice:hunter2@files.example/archive.bin"]),
            json!({"pause": "true"}),
        ],
    )
    .await;
    let gid = added["result"].as_str().unwrap().to_string();

    let files = call(&state, "aria2.getFiles", vec![json!(gid)]).await;
    let files_text = files.to_string();
    assert!(!files_text.contains("hunter2"), "{files_text}");
    assert!(!files_text.contains("alice"), "{files_text}");
    assert_eq!(
        files["result"][0]["uris"][0]["uri"],
        json!("https://files.example/archive.bin")
    );

    let servers = call(&state, "aria2.getServers", vec![json!(gid)]).await;
    let servers_text = servers.to_string();
    assert!(!servers_text.contains("hunter2"), "{servers_text}");
    assert!(!servers_text.contains("alice"), "{servers_text}");
    assert_eq!(
        servers["result"][0]["servers"][0]["uri"],
        json!("https://files.example/archive.bin")
    );
    assert_eq!(
        servers["result"][0]["servers"][0]["currentUri"],
        json!("https://files.example/archive.bin")
    );
}

#[test]
fn system_keys_with_paths_scripts_or_secrets_are_classified_for_rpc() {
    let registry: Value =
        serde_json::from_str(include_str!("../../../../../../src/shared/configKeys.json")).unwrap();
    let system_keys: Vec<&str> = registry["system"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    let sensitive_fragments = [
        "dir", "path", "file", "cookie", "netrc", "script", "key", "passwd", "secret", "login",
        "sink",
    ];
    let audited_non_path_system_keys = [
        "auto-file-renaming",
        "file-allocation",
        "no-netrc",
        "slsk-file-in-parent-folder",
    ];

    for key in system_keys {
        let looks_sensitive = key == "out"
            || sensitive_fragments
                .iter()
                .any(|fragment| key.contains(fragment));
        if !looks_sensitive {
            continue;
        }
        let classified = key == "out"
            || key == rpc_paths::ALLOW_ANY_DIR_KEY
            || rpc_paths::FILE_OPTIONS.contains(&key)
            || rpc_paths::FOLDER_SETTINGS.contains(&key)
            || SECRET_OPTIONS.contains(&key)
            || key.starts_with("slsk-")
            || audited_non_path_system_keys.contains(&key);
        assert!(
            classified,
            "system key `{key}` looks like a local path, script, or secret and must be classified in rpc_paths.rs or rpc/"
        );
    }

    for key in rpc_paths::FILE_OPTIONS {
        let opts = json!({ key: "/tmp/local-secret" });
        assert!(
            rpc_paths::check_file_options(opts.as_object().unwrap()).is_err(),
            "{key}"
        );
        assert!(
            rpc_paths::check_global_options(opts.as_object().unwrap(), false).is_err(),
            "{key}"
        );
    }
    for key in rpc_paths::FOLDER_SETTINGS {
        let opts = json!({ key: "/tmp/outside" });
        assert!(
            rpc_paths::check_global_options(opts.as_object().unwrap(), false).is_err(),
            "{key}"
        );
    }
    let toggle = json!({ rpc_paths::ALLOW_ANY_DIR_KEY: true });
    assert!(rpc_paths::check_global_options(toggle.as_object().unwrap(), true).is_err());
}
