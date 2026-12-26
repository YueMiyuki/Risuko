use risuko_engine::config::defaults;
use risuko_engine::engine::events::EventBroadcaster;
use risuko_engine::engine::manager::TaskManager;
use risuko_engine::engine::options::EngineOptions;
use risuko_engine::engine::routing::RoutingDecision;

use super::*;
use crate::test_support::start_server;

#[tokio::test]
async fn a_chosen_folder_switches_routing_off_for_the_own_engine() {
    let temp = tempfile::TempDir::new().unwrap();
    let folder = |name: &str| temp.path().join(name).to_string_lossy().into_owned();
    let (default_dir, chosen) = (folder("dl"), folder("chosen"));
    let (category_dir, rule_dir) = (folder("videos"), folder("isos"));

    let mut system = defaults::system_defaults();
    system.insert("dir".into(), json!(default_dir));
    system.insert("bt-enable-upnp".into(), json!(false));
    system.insert("bt-enable-lsd".into(), json!(false));
    let mut user = Map::new();
    user.insert("file-category-dirs".into(), json!({"video": category_dir}));
    user.insert(
        "task-routing-rules".into(),
        json!([{"id": "iso", "label": "ISO", "pattern": "*.iso", "dir": rule_dir}]),
    );
    let options = EngineOptions::from_config(&system, &user);
    let manager = TaskManager::new(temp.path(), options, EventBroadcaster::default())
        .await
        .unwrap();
    assert_eq!(manager.preview_routing("disk.iso.part").await.dir, rule_dir);
    assert_eq!(manager.preview_routing("film.mkv").await.dir, category_dir);

    manager
        .change_global_option(own_engine_options(&chosen))
        .await;

    for name in ["disk.iso", "film.mkv"] {
        assert_eq!(
            manager.preview_routing(name).await,
            RoutingDecision {
                tag: None,
                dir: chosen.clone()
            }
        );
    }
}

#[test]
fn a_relative_dir_is_sent_as_an_absolute_one() {
    let here = std::env::current_dir().unwrap();
    assert_eq!(PathBuf::from(absolute_dir("saved")), here.join("saved"));
    assert!(Path::new(&absolute_dir("../saved")).is_absolute());

    let absolute = std::env::temp_dir().join("a").join(".").join("b");
    let absolute = absolute.to_str().unwrap();
    assert_eq!(absolute_dir(absolute), absolute);
    assert_eq!(absolute_dir(""), "");
}

#[tokio::test]
async fn a_typed_secret_still_reaches_an_engine_started_for_the_command() {
    let temp = tempfile::TempDir::new().unwrap();
    let config = json!({
        "dir": temp.path(),
        "bt-enable-upnp": false,
        "bt-enable-lsd": false,
        "enable-dht": false,
        "ed2k-enable-kad": false,
    });
    std::fs::write(temp.path().join("system.json"), config.to_string()).unwrap();
    let host = EngineHost {
        config_dir: temp.path().to_path_buf(),
        needs_download_dir: false,
    };
    let rpc_port = {
        let free = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        free.local_addr().unwrap().port()
    };
    let rpc = RpcArgs {
        rpc_port,
        rpc_secret: Some("typed".into()),
    };

    let (client, engine) = host.connect_or_start(&rpc, None).await.unwrap();

    client.call("risuko.getVersion", vec![]).await.unwrap();
    engine.unwrap().stop().await;
}

#[tokio::test]
async fn a_wrong_secret_is_explained() {
    let (mut server, rpc_port, dir) = start_server("right").await;
    let host = EngineHost {
        config_dir: dir.path().to_path_buf(),
        needs_download_dir: false,
    };
    let rpc = RpcArgs {
        rpc_port,
        rpc_secret: Some("wrong".into()),
    };

    let error = host.connect(&rpc).await.err().unwrap().to_string();

    assert!(error.contains("rejected the RPC secret"), "{error}");
    server.stop().await;
}
