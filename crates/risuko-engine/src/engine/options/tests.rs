use super::*;
use serde_json::json;

#[test]
fn effective_bt_upload_limit_takes_the_smaller_non_zero() {
    let mut opts = EngineOptions::from_config(&Map::new(), &Map::new());
    assert_eq!(opts.effective_bt_upload_limit(), 0);
    opts.set("max-overall-upload-limit".into(), json!("1M"));
    assert_eq!(opts.effective_bt_upload_limit(), 1024 * 1024);
    opts.set("bt-upload-rate-limit".into(), json!(512 * 1024));
    assert_eq!(opts.effective_bt_upload_limit(), 512 * 1024);
    opts.set("bt-upload-rate-limit".into(), json!("2M"));
    assert_eq!(opts.effective_bt_upload_limit(), 1024 * 1024);
    opts.set("max-overall-upload-limit".into(), json!(0));
    assert_eq!(opts.effective_bt_upload_limit(), 2 * 1024 * 1024);
}

fn make_system() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("dir".into(), json!("/downloads"));
    m.insert("max-concurrent-downloads".into(), json!(3));
    m.insert("rpc-listen-port".into(), json!(16800));
    m.insert("rpc-secret".into(), json!("secret123"));
    m.insert("seed-ratio".into(), json!("1.5"));
    m.insert("ed2k-server".into(), json!("srv1,srv2"));
    m.insert("ed2k-port".into(), json!(5662));
    m
}

fn make_user() -> Map<String, Value> {
    let mut m = Map::new();
    m.insert("rpc-host".into(), json!("0.0.0.0"));
    m.insert("m3u8-output-format".into(), json!("mp4"));
    m.insert("dir".into(), json!("/user-override"));
    m
}

#[test]
fn from_config_applies_user_overrides() {
    let opts = EngineOptions::from_config(&make_system(), &make_user());
    assert_eq!(opts.rpc_host(), "0.0.0.0");
    assert_eq!(opts.get_str("m3u8-output-format"), Some("mp4"));
    assert_eq!(opts.dir(), "/downloads");
}

#[test]
fn from_config_applies_engine_overrides_map() {
    let mut user = Map::new();
    user.insert(
        "engine-overrides".into(),
        json!({
            "dir": "/override-dir",
            "max-concurrent-downloads": 12,
            "rpc-host": "10.0.0.2",
            "rpc-listen-port": 17000,
            "rpc-secret": "override-secret"
        }),
    );

    let opts = EngineOptions::from_config(&make_system(), &user);
    assert_eq!(opts.dir(), "/override-dir");
    assert_eq!(opts.max_concurrent_downloads(), 12);
    assert_eq!(opts.rpc_host(), "127.0.0.1");
    assert_eq!(opts.rpc_listen_port(), 16800);
    assert_eq!(opts.rpc_secret(), "secret123");
}

#[test]
fn from_config_preserves_system_http_proxy_for_nested_default_profile() {
    let mut system = make_system();
    system.insert("all-proxy".into(), json!("http://system-proxy:8080"));
    system.insert("no-proxy".into(), json!("localhost,127.0.0.1"));
    let user = serde_json::from_value::<Map<String, Value>>(json!({
        "proxy": {
            "http": {
                "enable": false,
                "server": "",
                "bypass": "",
                "scope": ["download", "update-app", "update-trackers"]
            },
            "p2p": {
                "enable": false,
                "server": "",
                "bypass": ""
            }
        }
    }))
    .unwrap();

    let opts = EngineOptions::from_config(&system, &user);
    assert_eq!(opts.get_str("all-proxy"), Some("http://system-proxy:8080"));
    assert_eq!(opts.get_str("no-proxy"), Some("localhost,127.0.0.1"));
}

#[test]
fn from_config_preserves_system_p2p_proxy_for_nested_default_profile() {
    let mut system = make_system();
    system.insert("p2p-proxy".into(), json!("socks5://system-p2p:1080"));
    system.insert("p2p-no-proxy".into(), json!("localhost"));
    system.insert(
        "p2p-udp-proxy".into(),
        json!("socks5h://system-p2p-udp:1080"),
    );
    system.insert("p2p-udp-no-proxy".into(), json!("127.0.0.1"));
    let user = serde_json::from_value::<Map<String, Value>>(json!({
        "proxy": {
            "http": {
                "enable": false,
                "server": "",
                "bypass": "",
                "scope": ["download", "update-app", "update-trackers"]
            },
            "p2p": {
                "enable": false,
                "server": "",
                "bypass": "",
                "udp": {
                    "server": "",
                    "bypass": ""
                }
            }
        }
    }))
    .unwrap();

    let opts = EngineOptions::from_config(&system, &user);
    assert_eq!(opts.get_str("p2p-proxy"), Some("socks5://system-p2p:1080"));
    assert_eq!(opts.get_str("p2p-no-proxy"), Some("localhost"));
    assert_eq!(
        opts.get_str("p2p-udp-proxy"),
        Some("socks5h://system-p2p-udp:1080")
    );
    assert_eq!(opts.get_str("p2p-udp-no-proxy"), Some("127.0.0.1"));
}

#[test]
fn from_config_legacy_disabled_proxy_clears_system_http_route() {
    let mut system = make_system();
    system.insert("all-proxy".into(), json!("http://system-proxy:8080"));
    system.insert("no-proxy".into(), json!("localhost"));
    let user = serde_json::from_value::<Map<String, Value>>(json!({
        "proxy": {
            "enable": false,
            "server": "",
            "bypass": "",
            "scope": ["download"]
        }
    }))
    .unwrap();

    let opts = EngineOptions::from_config(&system, &user);
    assert_eq!(opts.get_str("all-proxy"), Some(""));
    assert_eq!(opts.get_str("no-proxy"), Some(""));
}

#[test]
fn p2p_proxy_connector_rejects_unsupported_schemes() {
    let mut system = Map::new();
    system.insert("p2p-proxy".into(), json!("https://proxy.example:443"));
    let opts = EngineOptions::from_config(&system, &Map::new());
    let error = opts
        .p2p_proxy_connector()
        .expect_err("https proxies are unsupported");
    assert!(error.contains("unsupported") || error.contains("not yet supported"));
}

#[test]
fn p2p_proxy_connector_uses_an_independent_udp_profile() {
    let user = serde_json::from_value::<Map<String, Value>>(json!({
        "proxy": {
            "p2p": {
                "enable": true,
                "server": "http://tcp.example:8080",
                "bypass": "tcp.example",
                "udp": {
                    "server": "socks5h://udp.example:1080",
                    "bypass": "udp.example"
                }
            }
        }
    }))
    .unwrap();
    let opts = EngineOptions::from_config(&Map::new(), &user);
    assert_eq!(opts.get_str("p2p-proxy"), Some("http://tcp.example:8080"));
    assert_eq!(
        opts.get_str("p2p-udp-proxy"),
        Some("socks5h://udp.example:1080")
    );
    let connector = opts.p2p_proxy_connector().unwrap();
    assert!(connector.proxy().is_some());
    assert!(connector.udp_proxy().is_some());
    assert!(connector.supports_udp());
    assert!(connector
        .no_proxy()
        .unwrap()
        .matches_host_port("tcp.example", Some(80)));
    assert!(connector
        .udp_no_proxy()
        .unwrap()
        .matches_host_port("udp.example", Some(80)));
}

#[test]
fn udp_only_p2p_profile_keeps_the_udp_route() {
    let user = serde_json::from_value::<Map<String, Value>>(json!({
        "proxy": {
            "p2p": {
                "enable": true,
                "server": "",
                "udp": {
                    "server": "socks5h://udp.example:1080",
                    "bypass": "localhost"
                }
            }
        }
    }))
    .unwrap();
    let opts = EngineOptions::from_config(&Map::new(), &user);
    assert_eq!(opts.get_str("p2p-proxy"), Some(""));
    assert_eq!(
        opts.get_str("p2p-udp-proxy"),
        Some("socks5h://udp.example:1080")
    );
    let connector = opts.p2p_proxy_connector().unwrap();
    assert!(connector.proxy().is_none());
    assert!(connector.udp_proxy().is_some());
    assert!(connector.supports_udp());
}

#[test]
fn serverless_p2p_profile_has_no_effective_bypass() {
    let user = serde_json::from_value::<Map<String, Value>>(json!({
        "proxy": {
            "p2p": {
                "enable": true,
                "server": "",
                "bypass": "localhost"
            }
        }
    }))
    .unwrap();

    let opts = EngineOptions::from_config(&Map::new(), &user);
    assert_eq!(opts.get_str("p2p-proxy"), Some(""));
    assert_eq!(opts.get_str("p2p-no-proxy"), Some(""));
}

#[test]
fn kad_options_parse_and_validate_port() {
    let mut sys = Map::new();
    sys.insert("ed2k-enable-kad".into(), json!(false));
    sys.insert("ed2k-enable-upload".into(), json!(false));
    sys.insert("ed2k-kad-port".into(), json!(5000));
    let opts = EngineOptions::from_config(&sys, &Map::new());
    assert!(!opts.ed2k_enable_kad());
    assert!(!opts.ed2k_enable_upload());
    assert_eq!(opts.ed2k_kad_port_checked().unwrap(), 5000);

    for invalid in [json!(0), json!(65536), json!("not-a-port"), json!(-1)] {
        let mut sys = Map::new();
        sys.insert("ed2k-kad-port".into(), invalid);
        let opts = EngineOptions::from_config(&sys, &Map::new());
        assert!(opts.ed2k_kad_port_checked().is_err());
        assert_eq!(opts.ed2k_kad_port(), 4672);
    }
}

#[test]
fn pbh_options_validate_port_secret_and_collision() {
    let mut sys = Map::new();
    sys.insert("pbh-enable".into(), json!(true));
    sys.insert("pbh-listen-port".into(), json!(16802));
    sys.insert("pbh-rpc-secret".into(), json!("token"));
    let opts = EngineOptions::from_config(&sys, &Map::new());
    let cfg = opts.pbh_rpc_config(16800).unwrap().unwrap();
    assert_eq!(cfg.port, 16802);
    assert_eq!(cfg.secret, "token");

    for invalid in [json!(0), json!(65536), json!("not-a-port"), json!(-1)] {
        let mut sys = Map::new();
        sys.insert("pbh-listen-port".into(), invalid);
        let opts = EngineOptions::from_config(&sys, &Map::new());
        assert!(opts.pbh_listen_port_checked().is_err());
    }

    let mut sys = Map::new();
    sys.insert("pbh-enable".into(), json!(true));
    sys.insert("pbh-rpc-secret".into(), json!("token"));
    let opts = EngineOptions::from_config(&sys, &Map::new());
    let err = opts.pbh_rpc_config(16801).unwrap_err();
    assert!(err.contains("must differ"));

    let mut sys = Map::new();
    sys.insert("pbh-enable".into(), json!(true));
    let opts = EngineOptions::from_config(&sys, &Map::new());
    let err = opts.pbh_rpc_config(16800).unwrap_err();
    assert!(err.contains("pbh-rpc-secret"));
}

#[test]
fn from_config_forwards_user_pbh_overrides() {
    let mut user = Map::new();
    user.insert("pbh-enable".into(), json!(true));
    user.insert("pbh-listen-port".into(), json!(16802));
    user.insert("pbh-rpc-secret".into(), json!("user-token"));
    let opts = EngineOptions::from_config(&Map::new(), &user);
    let cfg = opts.pbh_rpc_config(16800).unwrap().unwrap();
    assert_eq!(cfg.port, 16802);
    assert_eq!(cfg.secret, "user-token");
}

#[test]
fn merge_task_options_empty_task_returns_globals() {
    let mut global = make_system();
    global.insert("all-proxy".into(), json!("http://http-profile:8080"));
    global.insert("p2p-proxy".into(), json!("socks5://p2p-profile:1080"));
    let opts = EngineOptions::from_config(&global, &Map::new());
    let merged = opts.merge_task_options(&Map::new());
    assert_eq!(merged.get("dir").unwrap(), "/downloads");
    assert_eq!(
        merged.get("all-proxy"),
        Some(&json!("http://http-profile:8080"))
    );
    assert_eq!(
        merged.get("p2p-proxy"),
        Some(&json!("socks5://p2p-profile:1080"))
    );
    assert!(merged.get(TASK_P2P_PROXY_OVERRIDE_KEY).is_none());
}

#[test]
fn the_format_of_the_settings_counts_until_a_task_names_its_own() {
    let mut user = Map::new();
    user.insert("media-format".into(), json!("best[height<=720]"));
    user.insert("youtube-format".into(), json!("best[height<=720]"));
    let opts = EngineOptions::from_config(&make_system(), &user);
    let format = |task: Value| {
        let merged = opts.merge_task_options(task.as_object().unwrap());
        let first = MEDIA_FORMAT_KEYS.iter().find_map(|key| merged.get(*key));
        first.cloned().unwrap()
    };
    assert_eq!(format(json!({})), "best[height<=720]");
    assert_eq!(format(json!({ "media-format": "22" })), "22");
    assert_eq!(format(json!({ "yt-format": "18" })), "18");
}

#[test]
fn merge_task_options_preserves_explicit_nested_p2p_profile() {
    let mut global = make_system();
    global.insert("p2p-proxy".into(), json!("socks5://global:1080"));
    let opts = EngineOptions::from_config(&global, &Map::new());
    let task = serde_json::from_value::<Map<String, Value>>(json!({
        "proxy": {
            "http": {
                "enable": true,
                "server": "http://task:8080"
            },
            "p2p": {
                "enable": false,
                "server": "socks5://ignored:1080"
            }
        }
    }))
    .unwrap();

    let merged = opts.merge_task_options(&task);
    assert_eq!(merged.get("all-proxy"), Some(&json!("http://task:8080")));
    assert_eq!(merged.get("p2p-proxy"), Some(&json!("")));
    assert_eq!(merged.get(TASK_P2P_PROXY_OVERRIDE_KEY), Some(&json!(true)));
}

#[test]
fn merge_task_options_treats_serverless_profiles_as_direct() {
    let opts = EngineOptions::from_config(&Map::new(), &Map::new());
    let task = serde_json::from_value::<Map<String, Value>>(json!({
        "proxy": {
            "http": {
                "enable": true,
                "server": "",
                "bypass": "http.example"
            },
            "p2p": {
                "enable": true,
                "server": "",
                "bypass": "peer.example"
            }
        }
    }))
    .unwrap();

    let merged = opts.merge_task_options(&task);
    assert_eq!(merged.get("all-proxy"), Some(&json!("")));
    assert_eq!(merged.get("no-proxy"), Some(&json!("")));
    assert_eq!(merged.get("p2p-proxy"), Some(&json!("")));
    assert_eq!(merged.get("p2p-no-proxy"), Some(&json!("")));
}

const PROXY_KEYS: [&str; 6] = [
    "all-proxy",
    "no-proxy",
    "p2p-proxy",
    "p2p-no-proxy",
    "p2p-udp-proxy",
    "p2p-udp-no-proxy",
];

type ProxyRow = (&'static str, [Option<&'static str>; 6]);

fn proxy_table_cases() -> Vec<(&'static str, Value)> {
    let http_a = json!({
        "enable": true,
        "server": "http://proxy.example:8080",
        "scope": ["download"],
        "bypass": "localhost, 10.0.0.0/8"
    });
    let p2p_g = json!({
        "enable": true,
        "server": "socks5://tcp.example:1080",
        "bypass": "tcp.example",
        "udp": {
            "server": "socks5h://udp.example:1080",
            "bypass": "udp.example"
        }
    });
    vec![
        ("a", json!({ "http": http_a })),
        (
            "b",
            json!({ "http": {
                "enable": true,
                "server": "http://proxy.example:8080",
                "scope": ["update-app", "update-trackers"],
                "bypass": "localhost"
            } }),
        ),
        (
            "c",
            json!({ "http": {
                "enable": false,
                "server": "http://proxy.example:8080",
                "scope": ["download"],
                "bypass": "localhost"
            } }),
        ),
        (
            "d",
            json!({ "http": {
                "enable": true,
                "server": "   ",
                "scope": ["download"],
                "bypass": "localhost"
            } }),
        ),
        (
            "e",
            json!({ "http": {
                "enable": true,
                "server": "http://proxy.example:8080",
                "scope": [" download "],
                "bypass": "localhost"
            } }),
        ),
        (
            "f",
            json!({ "p2p": {
                "enable": true,
                "server": " socks5://tcp.example:1080 ",
                "bypass": "tcp.example"
            } }),
        ),
        ("g", json!({ "p2p": p2p_g })),
        (
            "h",
            json!({ "p2p": {
                "enable": true,
                "server": "",
                "bypass": "tcp.example",
                "udp": {
                    "server": "socks5h://udp.example:1080",
                    "bypass": "udp.example"
                }
            } }),
        ),
        (
            "i",
            json!({ "p2p": {
                "enable": false,
                "server": "socks5://tcp.example:1080",
                "bypass": "tcp.example",
                "udp": {
                    "server": "socks5h://udp.example:1080",
                    "bypass": "udp.example"
                }
            } }),
        ),
        (
            "j",
            json!({
                "http": {
                    "enable": true,
                    "server": "http://proxy.example:8080",
                    "scope": ["download"],
                    "bypass": "a.example\na.example, b.example"
                },
                "p2p": {
                    "enable": true,
                    "server": "socks5://tcp.example:1080",
                    "bypass": "a.example\na.example, b.example",
                    "udp": {
                        "server": "socks5h://udp.example:1080",
                        "bypass": "a.example\na.example, b.example"
                    }
                }
            }),
        ),
        ("k", json!({ "http": http_a, "p2p": p2p_g })),
    ]
}

fn assert_proxy_table(expected: &[ProxyRow], produce: impl Fn(&Value) -> Map<String, Value>) {
    let actual = proxy_table_cases()
        .iter()
        .map(|(case, proxy)| {
            let map = produce(proxy);
            let keys = PROXY_KEYS
                .iter()
                .map(|key| {
                    map.get(*key)
                        .map(|value| value.as_str().unwrap().to_string())
                })
                .collect::<Vec<_>>();
            (*case, keys)
        })
        .collect::<Vec<_>>();
    let expected = expected
        .iter()
        .map(|(case, keys)| (*case, keys.map(|key| key.map(str::to_string)).to_vec()))
        .collect::<Vec<_>>();
    let rows = actual
        .iter()
        .map(|row| format!("{row:?},"))
        .collect::<Vec<_>>()
        .join("\n");
    assert_eq!(actual, expected, "\n{rows}");
}

#[test]
fn from_config_proxy_keys_table() {
    let expected: [ProxyRow; 11] = [
        (
            "a",
            [
                Some("http://proxy.example:8080"),
                Some("localhost,10.0.0.0/8"),
                None,
                None,
                None,
                None,
            ],
        ),
        ("b", [Some(""), Some(""), None, None, None, None]),
        ("c", [Some(""), Some(""), None, None, None, None]),
        ("d", [Some(""), Some(""), None, None, None, None]),
        (
            "e",
            [
                Some("http://proxy.example:8080"),
                Some("localhost"),
                None,
                None,
                None,
                None,
            ],
        ),
        (
            "f",
            [
                None,
                None,
                Some("socks5://tcp.example:1080"),
                Some("tcp.example"),
                Some("socks5://tcp.example:1080"),
                Some("tcp.example"),
            ],
        ),
        (
            "g",
            [
                None,
                None,
                Some("socks5://tcp.example:1080"),
                Some("tcp.example"),
                Some("socks5h://udp.example:1080"),
                Some("udp.example"),
            ],
        ),
        (
            "h",
            [
                None,
                None,
                Some(""),
                Some(""),
                Some("socks5h://udp.example:1080"),
                Some("udp.example"),
            ],
        ),
        ("i", [None, None, Some(""), Some(""), Some(""), Some("")]),
        (
            "j",
            [
                Some("http://proxy.example:8080"),
                Some("a.example,b.example"),
                Some("socks5://tcp.example:1080"),
                Some("a.example,b.example"),
                Some("socks5h://udp.example:1080"),
                Some("a.example,b.example"),
            ],
        ),
        (
            "k",
            [
                Some("http://proxy.example:8080"),
                Some("localhost,10.0.0.0/8"),
                Some("socks5://tcp.example:1080"),
                Some("tcp.example"),
                Some("socks5h://udp.example:1080"),
                Some("udp.example"),
            ],
        ),
    ];
    assert_proxy_table(&expected, |proxy| {
        let mut user = Map::new();
        user.insert("proxy".into(), proxy.clone());
        EngineOptions::from_config(&Map::new(), &user).global
    });
}

#[test]
fn merge_task_options_proxy_keys_table() {
    let expected: [ProxyRow; 11] = [
        (
            "a",
            [
                Some("http://proxy.example:8080"),
                Some("localhost,10.0.0.0/8"),
                Some("http://proxy.example:8080"),
                Some("localhost,10.0.0.0/8"),
                Some("http://proxy.example:8080"),
                Some("localhost,10.0.0.0/8"),
            ],
        ),
        (
            "b",
            [
                Some("http://proxy.example:8080"),
                Some("localhost"),
                Some("http://proxy.example:8080"),
                Some("localhost"),
                Some("http://proxy.example:8080"),
                Some("localhost"),
            ],
        ),
        (
            "c",
            [Some(""), Some(""), Some(""), Some(""), Some(""), Some("")],
        ),
        (
            "d",
            [Some(""), Some(""), Some(""), Some(""), Some(""), Some("")],
        ),
        (
            "e",
            [
                Some("http://proxy.example:8080"),
                Some("localhost"),
                Some("http://proxy.example:8080"),
                Some("localhost"),
                Some("http://proxy.example:8080"),
                Some("localhost"),
            ],
        ),
        (
            "f",
            [
                Some(""),
                Some(""),
                Some("socks5://tcp.example:1080"),
                Some("tcp.example"),
                Some("socks5://tcp.example:1080"),
                Some("tcp.example"),
            ],
        ),
        (
            "g",
            [
                Some(""),
                Some(""),
                Some("socks5://tcp.example:1080"),
                Some("tcp.example"),
                Some("socks5h://udp.example:1080"),
                Some("udp.example"),
            ],
        ),
        (
            "h",
            [
                Some(""),
                Some(""),
                Some(""),
                Some(""),
                Some("socks5h://udp.example:1080"),
                Some("udp.example"),
            ],
        ),
        (
            "i",
            [Some(""), Some(""), Some(""), Some(""), Some(""), Some("")],
        ),
        (
            "j",
            [
                Some("http://proxy.example:8080"),
                Some("a.example,b.example"),
                Some("socks5://tcp.example:1080"),
                Some("a.example,b.example"),
                Some("socks5h://udp.example:1080"),
                Some("a.example,b.example"),
            ],
        ),
        (
            "k",
            [
                Some("http://proxy.example:8080"),
                Some("localhost,10.0.0.0/8"),
                Some("socks5://tcp.example:1080"),
                Some("tcp.example"),
                Some("socks5h://udp.example:1080"),
                Some("udp.example"),
            ],
        ),
    ];
    let opts = EngineOptions::from_config(&Map::new(), &Map::new());
    assert_proxy_table(&expected, |proxy| {
        let mut task = Map::new();
        task.insert("proxy".into(), proxy.clone());
        opts.merge_task_options(&task)
    });
}

#[test]
fn json_bool_accepts_legacy_values() {
    for v in [
        json!(" TRUE "),
        json!("On"),
        json!("yes"),
        json!(-1),
        json!(2),
    ] {
        assert_eq!(json_bool(&v), Some(true), "{v}");
    }
    for v in [json!(" False"), json!("OFF"), json!("no"), json!(0)] {
        assert_eq!(json_bool(&v), Some(false), "{v}");
    }
    for v in [json!("maybe"), json!(1.5), json!(null), json!([true])] {
        assert_eq!(json_bool(&v), None, "{v}");
    }
}

#[test]
fn bt_hash_fail_ban_defaults_on_and_can_be_disabled() {
    let opts = EngineOptions::from_config(&Map::new(), &Map::new());
    assert_eq!(opts.bt_hash_fail_ban_strikes(), Some(3));
    let mut sys = Map::new();
    sys.insert("bt-ban-corrupt-strikes".into(), json!(5));
    let opts = EngineOptions::from_config(&sys, &Map::new());
    assert_eq!(opts.bt_hash_fail_ban_strikes(), Some(5));
    sys.insert("bt-ban-corrupt-strikes".into(), json!(1000));
    let opts = EngineOptions::from_config(&sys, &Map::new());
    assert_eq!(opts.bt_hash_fail_ban_strikes(), Some(u8::MAX));
    sys.insert("bt-ban-corrupt-peers".into(), json!(false));
    let opts = EngineOptions::from_config(&sys, &Map::new());
    assert_eq!(opts.bt_hash_fail_ban_strikes(), None);
}

#[test]
fn bt_max_connections_defaults_and_clamps() {
    let opts = EngineOptions::from_config(&Map::new(), &Map::new());
    assert_eq!(opts.bt_max_connections(), 400);
    for (input, want) in [
        (json!(250), 250),
        (json!("250"), 250),
        (json!(0), 20),
        (json!(5), 20),
        (json!(20), 20),
        (json!(5000), 5000),
        (json!(1_000_000), 5000),
        (json!("junk"), 400),
    ] {
        let mut sys = Map::new();
        sys.insert("bt-max-connections".into(), input);
        let opts = EngineOptions::from_config(&sys, &Map::new());
        assert_eq!(opts.bt_max_connections(), want);
    }
}

#[test]
fn bt_listen_ports_expand_numbers_ranges_and_lists() {
    let ports = |v: Value| {
        let mut sys = Map::new();
        sys.insert("listen-port".into(), v);
        EngineOptions::from_config(&sys, &Map::new()).bt_listen_ports()
    };
    assert_eq!(ports(json!(21301)), vec![21301]);
    assert_eq!(ports(json!("6881-6883")), vec![6881, 6882, 6883]);
    assert_eq!(ports(json!("6881,6890")), vec![6881, 6890]);
    assert_eq!(
        ports(json!("6881-6882, 6890,6882,6891-6890")),
        vec![6881, 6882, 6890]
    );
    assert_eq!(ports(json!("65534-65535")), vec![65534, 65535]);
    assert_eq!(ports(json!("1-65535")).len(), MAX_LISTEN_PORT_CANDIDATES);
    assert!(ports(json!("0")).is_empty());
    assert!(ports(json!("junk")).is_empty());
    assert!(ports(json!("70000")).is_empty());
    assert!(EngineOptions::from_config(&Map::new(), &Map::new())
        .bt_listen_ports()
        .is_empty());
}

#[test]
fn dht_listen_port_parses_numbers_and_rejects_invalid_values() {
    let port = |v: Option<Value>| {
        let mut sys = Map::new();
        if let Some(v) = v {
            sys.insert("dht-listen-port".into(), v);
        }
        EngineOptions::from_config(&sys, &Map::new()).dht_listen_port()
    };
    assert_eq!(port(Some(json!(26701))), Some(26701));
    assert_eq!(port(Some(json!("26702"))), Some(26702));
    assert_eq!(port(Some(json!(0))), None);
    assert_eq!(port(Some(json!(70000))), None);
    assert_eq!(port(Some(json!("junk"))), None);
    assert_eq!(port(None), None);
}

#[test]
fn engine_overrides_drop_slsk_keys() {
    let user = serde_json::from_value::<Map<String, Value>>(json!({
        "engine-overrides": {
            "slsk-enable": true,
            "slsk-server": "evil.example:2242",
            "slsk-username": "victim",
            "slsk-share-enable": true,
            "slsk-share-dirs": ["/etc"],
            "slsk-download-dir": "/tmp/evil",
            "max-tries": 9
        }
    }))
    .unwrap();
    let opts = EngineOptions::from_config(&Map::new(), &user);
    assert!(!opts.slsk_enabled());
    assert_eq!(opts.slsk_server(), defaults::DEFAULT_SLSK_SERVER);
    assert!(opts.slsk_username().is_empty());
    assert!(!opts.slsk_share_enabled());
    assert!(opts.slsk_share_dirs().is_empty());
    assert!(opts.slsk_download_dir().is_none());
    assert_eq!(opts.get_u64("max-tries"), Some(9));
}

#[test]
fn a_port_out_of_range_is_not_cut_down_to_another_port() {
    for key in ["rpc-listen-port", "ed2k-port", "slsk-listen-port"] {
        let system = Map::from_iter([(key.to_string(), json!(70_000))]);
        let opts = EngineOptions::from_config(&system, &Map::new());
        let ports = [opts.rpc_listen_port(), opts.ed2k_port(), opts.slsk_port()];
        assert_eq!(ports, [16800, 4662, 2234], "{key}");
    }
}
