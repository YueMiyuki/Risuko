use super::*;
use crate::engine::manager::test_support::*;
use base64::Engine as _;

#[test]
fn parse_cf_host_extracts_host_from_marker() {
    assert_eq!(
        parse_cf_host("[cloudflare-challenge] host=www.spigotmc.org status=403").as_deref(),
        Some("www.spigotmc.org")
    );
}

#[test]
fn parse_cf_host_returns_none_when_absent() {
    assert!(parse_cf_host("HTTP error: 403").is_none());
}

#[test]
fn m3u8_name_strips_extension() {
    assert_eq!(
        infer_m3u8_output_name("http://example.com/video.m3u8"),
        "video.ts"
    );
}

#[test]
fn m3u_name_strips_extension() {
    assert_eq!(
        infer_m3u8_output_name("http://example.com/video.m3u"),
        "video.ts"
    );
}

#[test]
fn m3u8_name_ignores_query_string() {
    assert_eq!(
        infer_m3u8_output_name("http://example.com/video.m3u8?token=abc"),
        "video.ts"
    );
}

#[test]
fn m3u8_name_no_extension() {
    assert_eq!(
        infer_m3u8_output_name("http://example.com/video"),
        "video.ts"
    );
}

#[test]
fn m3u8_name_empty_segment() {
    assert_eq!(infer_m3u8_output_name("http://example.com/"), "download.ts");
}

#[test]
fn m3u8_name_bare_name() {
    assert_eq!(infer_m3u8_output_name("download"), "download.ts");
}

#[test]
fn looks_like_url_protocols() {
    assert!(looks_like_url("http://example.com"));
    assert!(looks_like_url("https://example.com"));
    assert!(looks_like_url("ftp://files.example.com"));
    assert!(looks_like_url("ed2k://|file|test|100|hash|/"));
}

#[test]
fn looks_like_url_paths() {
    assert!(!looks_like_url("/path/to/file"));
    assert!(!looks_like_url("file.txt"));
    assert!(!looks_like_url(""));
}

#[test]
fn only_a_folder_that_differs_from_the_default_counts_as_picked() {
    let with_dir = |dir: &str| {
        let mut options = Map::new();
        options.insert("dir".into(), Value::String(dir.into()));
        options
    };
    assert!(picks_own_dir(&with_dir("/media/films"), "/dl"));
    assert!(!picks_own_dir(&with_dir("/dl"), "/dl"));
    assert!(!picks_own_dir(&with_dir("/dl/"), "/dl"));
    assert!(!picks_own_dir(&with_dir("  "), "/dl"));
    assert!(!picks_own_dir(&Map::new(), "/dl"));
}

#[tokio::test]
async fn a_picked_folder_wins_over_routing_rules_but_keeps_the_tag() {
    let (mgr, dir) = make_test_manager_with_engine().await;
    let default_dir = dir.path().join("default").to_string_lossy().into_owned();
    let routed_dir = dir.path().join("routed").to_string_lossy().into_owned();
    let picked_dir = dir.path().join("picked").to_string_lossy().into_owned();
    {
        let mut options = mgr.options.write().await;
        options
            .global
            .insert("dir".into(), Value::String(default_dir.clone()));
        options.global.insert(
            "task-routing-rules".into(),
            serde_json::json!([
                { "pattern": "*.mkv" },
                { "label": "Films", "pattern": "*.mkv", "dir": routed_dir },
            ]),
        );
    }
    let with_dir = |dir: &str| {
        let mut options = Map::new();
        options.insert("dir".into(), Value::String(dir.into()));
        options
    };

    let picked = mgr
        .resolve_routing_for_task(&with_dir(&picked_dir), "film.mkv")
        .await;
    assert_eq!(picked, (picked_dir, Some("Films".to_string())));
    let untouched = mgr
        .resolve_routing_for_task(&with_dir(&default_dir), "film.mkv")
        .await;
    assert_eq!(untouched.0, routed_dir);
    for name in ["film.mkv", "film.mkv.part"] {
        let unset = mgr.resolve_routing_for_task(&Map::new(), name).await;
        assert_eq!(unset.0, routed_dir, "{name}");
    }
}

#[tokio::test]
async fn add_http_task_decodes_raw_thunder_magnet() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let encoded = base64::engine::general_purpose::STANDARD
        .encode("AAmagnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&amp;dn=ExampleZZ");
    let mut options = Map::new();
    options.insert("pause".to_string(), Value::Bool(true));

    let gid = mgr
        .add_http_task(vec![format!("THUNDER://{encoded}")], options)
        .await
        .expect("raw Thunder magnet should create a task");

    let tasks = mgr.tasks.read().await;
    let task = tasks.iter().find(|task| task.gid == gid).unwrap();
    assert_eq!(task.kind, TaskKind::Torrent);
    assert_eq!(
        task.info_hash.as_deref(),
        Some("cab507494d02ebb1178b38f2e9d7be299c86b862")
    );
    assert_eq!(task.bt_name.as_deref(), Some("Example"));
    assert_eq!(
        task.uris,
        vec!["magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862&dn=Example".to_string()]
    );
}

#[tokio::test]
async fn add_http_task_decodes_raw_thunder_http_uri() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let encoded = base64::engine::general_purpose::STANDARD
        .encode("AAhttps://example.com/downloads/example.binZZ");
    let mut options = Map::new();
    options.insert("pause".to_string(), Value::Bool(true));

    let gid = mgr
        .add_http_task(vec![format!("THUNDER://{encoded}")], options)
        .await
        .expect("raw Thunder HTTP URI should create a task");

    let tasks = mgr.tasks.read().await;
    let task = tasks.iter().find(|task| task.gid == gid).unwrap();
    assert_eq!(task.kind, TaskKind::Http);
    assert_eq!(
        task.uris,
        vec!["https://example.com/downloads/example.bin".to_string()]
    );
}

#[tokio::test]
async fn add_http_task_rejects_unsupported_thunder_uri_payload() {
    let (mgr, _dir) = make_test_manager_with_engine().await;
    let encoded = base64::engine::general_purpose::STANDARD.encode("AAfile:///tmp/exampleZZ");

    let error = mgr
        .add_http_task(vec![format!("thunder://{encoded}")], Map::new())
        .await
        .expect_err("Thunder payloads must be magnet or HTTP(S) URIs");

    assert_eq!(error, "Unsupported Thunder URI payload");
    assert!(mgr.tasks.read().await.is_empty());
}

#[tokio::test]
async fn add_http_task_rejects_invalid_thunder_uri() {
    let (mgr, _dir) = make_test_manager_with_engine().await;

    let error = mgr
        .add_http_task(vec!["thunder://not%base64".to_string()], Map::new())
        .await
        .expect_err("invalid Thunder URIs must not create tasks");

    assert_eq!(error, "Invalid Thunder URI");
    assert!(mgr.tasks.read().await.is_empty());
}

#[test]
fn links_are_classified_in_the_same_order_as_the_app() {
    let none = Map::new();
    let mut forced = Map::new();
    forced.insert("force-ytdlp".into(), Value::String("true".into()));
    let cases = [
        (
            "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567",
            &none,
            UriKind::Magnet,
        ),
        ("https://example.com/live/index.m3u8", &none, UriKind::M3u8),
        (
            "ed2k://|file|a.bin|1|0123456789ABCDEF0123456789ABCDEF|/",
            &none,
            UriKind::Ed2k,
        ),
        ("ftp://example.com/f.bin", &none, UriKind::Ftp),
        ("sftp://example.com/f.bin", &none, UriKind::Ftp),
        ("  ftp://example.com/f.bin\n", &none, UriKind::Ftp),
        ("https://www.youtube.com/watch?v=x", &none, UriKind::Media),
        ("https://example.com/f.bin", &forced, UriKind::Media),
        ("https://example.com/live/index.m3u8", &forced, UriKind::M3u8),
        ("ftp://example.com/f.bin", &forced, UriKind::Ftp),
        ("https://example.com/f.bin", &none, UriKind::Http),
        (
            "thunder://QUFodHRwOi8vZXhhbXBsZS5jb20vZi5iaW5aWg==",
            &none,
            UriKind::Http,
        ),
        (
            "dchub://hub.example.com:411/?TTH=ABCDEFGHIJKLMNOPQRSTUVWXYZ234567ABCDEFG&xl=42&dn=a.bin",
            &none,
            UriKind::LegacyP2p(TaskKind::Adc),
        ),
        (
            "gnutella://h:6346/?urn=urn:sha1:ABCDEF&dn=bar.bin&xl=10",
            &none,
            UriKind::LegacyP2p(TaskKind::Gnutella),
        ),
        (
            "g2://h:6346/sha1/ABCDEF?xl=10&dn=foo.bin",
            &none,
            UriKind::LegacyP2p(TaskKind::G2),
        ),
        (
            "g2://h:6346/sha1/ABCDEF?xl=10&dn=foo.bin",
            &forced,
            UriKind::Media,
        ),
    ];
    for (uri, options, kind) in cases {
        assert_eq!(uri_kind(uri, options), kind, "{uri:?}");
    }
}

#[cfg(not(target_os = "android"))]
#[tokio::test]
async fn add_media_task_creates_a_task_where_media_downloads_are_supported() {
    let mgr = make_test_manager(Vec::new());
    let mut options = Map::new();
    options.insert("pause".to_string(), Value::String("true".to_string()));
    let gid = mgr
        .add_media_task("https://www.youtube.com/watch?v=x", options)
        .await
        .unwrap();
    let status = mgr
        .tasks
        .read()
        .await
        .iter()
        .find(|t| t.gid == gid)
        .map(|t| t.status);
    assert_eq!(status, Some(TaskStatus::Paused));
}

#[tokio::test]
async fn add_http_task_rejects_non_http_scheme() {
    let mgr = make_test_manager(Vec::new());
    let error = mgr
        .add_http_task(
            vec!["gopher://example.com/x?token=abc".to_string()],
            Map::new(),
        )
        .await
        .expect_err("non-HTTP schemes must not become HTTP tasks");
    assert!(error.contains("Unsupported URI scheme"), "{error}");
    assert!(!error.contains("token=abc"), "{error}");
    assert!(mgr.tasks.read().await.is_empty());
}

#[tokio::test]
async fn add_http_task_honours_pause_option() {
    let mgr = make_test_manager(Vec::new());
    let mut options = Map::new();
    options.insert("pause".to_string(), Value::String("true".to_string()));
    let gid = mgr
        .add_http_task(vec!["http://example.com/file.bin".to_string()], options)
        .await
        .unwrap();
    let status = mgr
        .tasks
        .read()
        .await
        .iter()
        .find(|t| t.gid == gid)
        .map(|t| t.status);
    assert_eq!(status, Some(TaskStatus::Paused));
}

#[tokio::test]
async fn nzb_total_leaves_out_unrequested_recovery_volumes() {
    let file = |name: &str, id: &str, bytes: u64| {
        format!(
            r#"<file poster="p" date="1" subject="&quot;{name}&quot; yEnc (1/1)"><groups><group>a.b</group></groups><segments><segment bytes="{bytes}" number="1">{id}</segment></segments></file>"#
        )
    };
    let nzb = format!(
        r#"<?xml version="1.0"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb">{}{}{}</nzb>"#,
        file("data.bin", "d@t", 1000),
        file("data.par2", "i@t", 50),
        file("data.vol00+02.par2", "v@t", 400),
    );
    let mgr = make_test_manager(Vec::new());
    let mut options = Map::new();
    options.insert("pause".into(), Value::String("true".into()));

    let gid = mgr.add_nzb_task(nzb.into_bytes(), options).await.unwrap();

    let tasks = mgr.tasks.read().await;
    let task = tasks.iter().find(|t| t.gid == gid).unwrap();
    assert_eq!(task.total_length, 1050);
    assert_eq!(task.files.len(), 3);
}
