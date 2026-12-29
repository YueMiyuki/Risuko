use super::*;
use crate::facade::test_support::core_open_to_websites;
use crate::paths::AppPaths;
use crate::ENGINE_TESTS;
use risuko_engine::config::ConfigManager;
use risuko_engine::engine::options::EngineOptions;
use risuko_engine::engine::rpc::ALLOW_ORIGIN_ALL_KEY;
use serde_json::Map;
use std::sync::atomic::{AtomicBool, Ordering};

#[tokio::test]
async fn seeding_switches_preserve_saved_limits_across_restarts() {
    use risuko_engine::engine::options::SeedGoal;

    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(tmp.path().to_path_buf());
    let core = RisukoCore::boot_with_paths(paths.clone(), false).unwrap();
    let saved_goal = || {
        let cfg = ConfigManager::with_dir(paths.config_dir.clone()).unwrap();
        EngineOptions::from_config(cfg.get_system_config(), cfg.get_user_config()).seed_goal()
    };
    assert_eq!(saved_goal(), SeedGoal::Off);
    for (patch, expected) in [
        (
            json!({ "enable-seeding": true }),
            SeedGoal::Limited {
                ratio: 1.0,
                minutes: 0,
            },
        ),
        (
            json!({ "keep-seeding": true, "seed-ratio": 2.5, "seed-time": 45 }),
            SeedGoal::Forever,
        ),
        (json!({ "enable-seeding": false }), SeedGoal::Off),
        (json!({ "enable-seeding": true }), SeedGoal::Forever),
        (
            json!({ "keep-seeding": false }),
            SeedGoal::Limited {
                ratio: 2.5,
                minutes: 45,
            },
        ),
    ] {
        core.save_preference(patch, true).await.unwrap();
        assert_eq!(saved_goal(), expected);
    }
}

#[tokio::test]
async fn encrypted_dns_is_never_switched_on_without_an_address() {
    let _engine = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(tmp.path().to_path_buf());
    let core = RisukoCore::boot_with_paths(paths, false).unwrap();
    let google = json!({ "doh-provider": "google", "doh-url": "", "doh-enable": true });
    core.save_preference(google, true).await.unwrap();
    let saved = core.get_config().unwrap();
    assert_eq!(saved["doh-url"], "https://dns.google/dns-query");
}

#[tokio::test]
async fn an_unchanged_directory_history_writes_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let paths = AppPaths::with_root(tmp.path().to_path_buf());
    let user = paths.config_dir.join("user.json");
    let core = RisukoCore::boot_with_paths(paths, false).unwrap();
    core.record_history_directory("/srv/a").await.unwrap();

    let mut marked = std::fs::read(&user).unwrap();
    marked.push(b'\n');
    std::fs::write(&user, &marked).unwrap();
    core.record_history_directory("/srv/a").await.unwrap();
    assert_eq!(std::fs::read(&user).unwrap(), marked);

    core.record_history_directory("/srv/b").await.unwrap();
    assert_eq!(
        core.string_list_user_pref("history-directories")[..2],
        ["/srv/b", "/srv/a"]
    );
}

#[tokio::test]
async fn save_preference_requires_secret_for_non_loopback_rpc_host() {
    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let core =
        RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let free_port = listener.local_addr().unwrap().port();
    drop(listener);
    {
        let mut cfg = core.config.lock().unwrap();
        let mut sys = Map::new();
        sys.insert("rpc-listen-port".into(), json!(free_port));
        cfg.set_system_config_map(&sys).unwrap();
    }
    core.save_preference(json!({ "rpc-secret": "" }), true)
        .await
        .unwrap();
    let err = core
        .save_preference(json!({ "rpc-host": "0.0.0.0" }), true)
        .await
        .unwrap_err();
    assert!(err.contains("rpc-secret"), "{err}");
    assert_eq!(core.get_config().unwrap()["rpc-host"], json!("127.0.0.1"));

    core.save_preference(
        json!({ "rpc-host": "0.0.0.0", "rpc-secret": "lan-secret" }),
        true,
    )
    .await
    .unwrap();
    assert_eq!(core.get_config().unwrap()["rpc-host"], json!("0.0.0.0"));

    let err = core
        .save_preference(json!({ "rpc-secret": "" }), true)
        .await
        .unwrap_err();
    assert!(err.contains("rpc-secret"), "{err}");
    assert_eq!(
        core.get_config().unwrap()["rpc-secret"],
        json!("lan-secret")
    );
    let _ = core.stop_engine().await;
}

#[tokio::test]
async fn a_repeated_save_waits_for_the_restart_it_depends_on() {
    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (core, _) = core_open_to_websites(&tmp).await;

    let closed = json!({ "rpc-allow-origin-all": false });
    let restarted = AtomicBool::new(false);
    tokio::join!(
        async {
            assert!(core.save_preference(closed.clone(), true).await.unwrap());
            restarted.store(true, Ordering::SeqCst);
        },
        async {
            assert!(!core.save_preference(closed.clone(), true).await.unwrap());
            assert!(restarted.load(Ordering::SeqCst));
        }
    );
    let _ = core.stop_engine().await;
}

#[tokio::test]
async fn a_save_during_an_engine_start_still_closes_website_access() {
    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (core, _) = core_open_to_websites(&tmp).await;
    core.stop_engine().await.unwrap();

    let closed = json!({ "rpc-allow-origin-all": false });
    let (started, saved) = tokio::join!(core.start_engine(), core.save_preference(closed, true));
    started.unwrap();
    assert!(saved.unwrap());

    let live = engine::startup_snapshot().unwrap();
    assert_eq!(live[ALLOW_ORIGIN_ALL_KEY], json!(false));
    let _ = core.stop_engine().await;
}

#[tokio::test]
async fn a_failed_restart_does_not_reopen_website_access() {
    let _turn = ENGINE_TESTS.lock().await;
    let tmp = tempfile::tempdir().unwrap();
    let (core, free_port) = core_open_to_websites(&tmp).await;

    let taken = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let taken_port = taken.local_addr().unwrap().port();
    let closed = json!({ "rpc-allow-origin-all": false, "rpc-listen-port": taken_port });
    core.save_preference(closed, true).await.unwrap_err();

    let cfg = core.get_config().unwrap();
    assert_eq!(cfg["rpc-listen-port"], json!(free_port));
    assert_eq!(cfg["rpc-allow-origin-all"], json!(false));
    let _ = core.stop_engine().await;
}

#[tokio::test]
async fn history_and_favorite_directories_stay_disjoint_and_removable() {
    let tmp = tempfile::tempdir().unwrap();
    let core =
        RisukoCore::boot_with_paths(AppPaths::with_root(tmp.path().to_path_buf()), false).unwrap();
    core.record_history_directory("/tmp/dir-a").await.unwrap();
    core.record_history_directory("/tmp/dir-b").await.unwrap();
    assert!(core.toggle_favorite_directory("/tmp/dir-a").await.unwrap());
    let cfg = core.get_config().unwrap();
    assert_eq!(cfg["favorite-directories"], json!(["/tmp/dir-a"]));
    assert_eq!(cfg["history-directories"], json!(["/tmp/dir-b"]));

    core.record_history_directory("/tmp/dir-a").await.unwrap();
    let cfg = core.get_config().unwrap();
    assert_eq!(cfg["history-directories"], json!(["/tmp/dir-b"]));

    core.remove_history_directory("/tmp/dir-a").await.unwrap();
    let cfg = core.get_config().unwrap();
    assert_eq!(cfg["favorite-directories"], json!([]));

    assert!(core.toggle_favorite_directory("/tmp/dir-b").await.unwrap());
    assert!(!core.toggle_favorite_directory("/tmp/dir-b").await.unwrap());
    let cfg = core.get_config().unwrap();
    assert_eq!(cfg["favorite-directories"], json!([]));
    assert_eq!(cfg["history-directories"], json!(["/tmp/dir-b"]));
}
