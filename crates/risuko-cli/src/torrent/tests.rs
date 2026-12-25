use risuko_engine::standalone::StandaloneConfig;

use super::*;

fn created_torrent(dir: &std::path::Path, name: &str) -> CreatedTorrent {
    let file = dir.join(name);
    std::fs::write(&file, name.repeat(9_000)).unwrap();
    let stop = AtomicBool::new(false);
    let options = Default::default();
    risuko_bt::create::create_torrent(&file, &options, |_, _| {}, &stop).unwrap()
}

async fn quiet_engine(dir: &std::path::Path, extra: Value) -> (StandaloneEngine, u16) {
    let mut config = json!({
        "dir": dir,
        "bt-enable-upnp": false,
        "bt-enable-lsd": false,
        "enable-dht": false,
        "ed2k-enable-kad": false,
        "ed2k-enable-upload": false,
    });
    for (key, value) in extra.as_object().unwrap() {
        config[key] = value.clone();
    }
    std::fs::write(dir.join("system.json"), config.to_string()).unwrap();
    let port = {
        let free = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        free.local_addr().unwrap().port()
    };
    let engine = StandaloneEngine::start(StandaloneConfig {
        config_dir: dir.to_path_buf(),
        rpc_port: Some(port),
        enable_rpc: true,
        require_download_dir: false,
        headless_policies: false,
    })
    .await
    .unwrap();
    (engine, port)
}

#[tokio::test]
async fn our_own_engine_seeds_a_created_torrent_and_a_running_one_says_it_will_not() {
    let temp = tempfile::TempDir::new().unwrap();
    let (engine, port) = quiet_engine(temp.path(), json!({})).await;
    let client = RpcClient::new("127.0.0.1", port, engine.rpc_secret.clone());

    let ours = created_torrent(temp.path(), "ours.bin");
    let gid = seed_in_own_engine(&engine, &ours).await.unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        let status = client
            .call("risuko.tellStatus", vec![json!(gid)])
            .await
            .unwrap();
        if status["seeder"] == "true" {
            assert_eq!(status["completedLength"], ours.total_length.to_string());
            break;
        }
        assert!(Instant::now() < deadline, "never seeded: {status}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }

    let theirs = created_torrent(temp.path(), "theirs.bin");
    let refusal = seed_over_rpc(&client, &theirs).await;
    let refusal = refusal.unwrap_err().to_string();
    assert!(
        refusal.contains("create the torrent in the app"),
        "{refusal}"
    );
    seed_in_own_engine(&engine, &theirs)
        .await
        .expect("the refused task must not be in the way");
    engine.stop().await;
}

#[tokio::test]
async fn a_torrent_that_cannot_be_seeded_is_reported() {
    let temp = tempfile::TempDir::new().unwrap();
    let (engine, _) = quiet_engine(temp.path(), json!({"p2p-proxy": "nonsense://nowhere"})).await;
    let created = created_torrent(temp.path(), "ours.bin");
    let error = seed_in_own_engine(&engine, &created).await.unwrap_err();
    assert!(error.contains("Torrent engine"), "{error}");
    assert_eq!(engine.manager.tell_stopped(0, 9, &[]).await, json!([]));
    assert!(temp.path().join("ours.bin").is_file());
    engine.stop().await;
}

#[test]
fn piece_sizes_accept_binary_suffixes() {
    assert_eq!(parse_piece_size("16384").unwrap(), 16_384);
    assert_eq!(parse_piece_size("256kib").unwrap(), 256 * 1024);
    assert_eq!(parse_piece_size(" 4 MiB ").unwrap(), 4 * 1024 * 1024);
    assert_eq!(parse_piece_size("1mb").unwrap(), 1024 * 1024);
    for bad in ["", "K", "abc", "-1M", "99999999M"] {
        assert!(parse_piece_size(bad).is_err(), "{bad}");
    }
}
