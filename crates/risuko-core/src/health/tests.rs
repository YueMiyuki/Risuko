use std::collections::HashMap;

use risuko_engine::engine::options::EngineOptions;
use risuko_engine::engine::rpc::ALLOW_ORIGIN_ALL_KEY;
use serde_json::{json, Map};

use super::*;

#[tokio::test]
async fn redacts_proxy_credentials_from_health_report() {
    let mut sys = Map::new();
    sys.insert(
        "all-proxy".into(),
        json!("http://alice:supersecret@proxy.example:8080"),
    );
    let dir = tempfile::tempdir().unwrap();
    let report = run_health_checks(
        &sys,
        &Map::new(),
        dir.path(),
        Some(&["network".to_string()]),
        false,
        HealthPlatformContext::default(),
    )
    .await;
    let serialized = serde_json::to_string(&report).unwrap();
    assert!(!serialized.contains("supersecret"));
    assert!(!serialized.contains("alice"));
    assert!(serialized.contains("http://proxy.example:8080"));
}

#[test]
fn web_origin_opt_in_warns_only_without_a_secret() {
    let mut options = EngineOptions::from_config(&Map::new(), &Map::new());
    options.set("rpc-allow-origin-all".into(), json!(true));
    for (secret, expected) in [("", HealthStatus::Warn), ("secret", HealthStatus::Ok)] {
        options.set("rpc-secret".into(), json!(secret));
        let checks = app::general(&options, None, true, &I18n::default());
        let rpc = checks.iter().find(|c| c.id == "rpc-secret").unwrap();
        assert_eq!(rpc.status, expected);
    }
}

#[test]
fn web_origin_warning_stays_until_the_open_listener_is_gone() {
    let options = EngineOptions::from_config(&Map::new(), &Map::new());
    for (secret, expected) in [("", HealthStatus::Warn), ("secret", HealthStatus::Ok)] {
        let live = HashMap::from([
            (ALLOW_ORIGIN_ALL_KEY.to_string(), json!(true)),
            ("rpc-secret".to_string(), json!(secret)),
        ]);
        let checks = app::general(&options, Some(&live), true, &I18n::default());
        let rpc = checks.iter().find(|c| c.id == "rpc-secret").unwrap();
        assert_eq!(rpc.status, expected);
    }
}

#[tokio::test]
async fn general_checks_include_app_version_and_loopback_rpc() {
    let _turn = crate::ENGINE_TESTS.lock().await;
    let dir = tempfile::tempdir().unwrap();
    let report = run_health_checks(
        &Map::new(),
        &Map::new(),
        dir.path(),
        Some(&["general".to_string()]),
        false,
        HealthPlatformContext::default(),
    )
    .await;
    let checks = &report.categories[0].checks;
    assert!(checks.iter().any(|c| c.id == "app-version"));
    let rpc = checks.iter().find(|c| c.id == "rpc-secret").unwrap();
    assert_eq!(rpc.status, HealthStatus::Ok);
}
