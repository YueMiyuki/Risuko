use super::*;
use crate::engine::cookie_store::{CookieEntry, StoredCookie};
use crate::engine::manager::test_support::*;

#[test]
fn a_download_shows_mirror_numbers_only_for_the_mirrors_it_started_with() {
    let uris: Vec<String> = vec!["https://a.test/f".into(), "https://b.test/f".into()];
    let job = Job {
        uris: uris.clone(),
        ..test_job("m2")
    };
    let cookies = CookieStore::new(tempfile::tempdir().unwrap().path());
    let mut runner = HttpRunner::new(&job, Arc::default(), Arc::new(cookies));
    let stats = uris.iter().map(|uri| crate::engine::task::MirrorStat {
        uri: uri.clone(),
        ..Default::default()
    });
    runner.mirrors = http::MirrorTracker::with_stats(stats.collect());

    let mut task = make_task("m2", TaskStatus::Paused);
    task.uris = uris;
    runner.show(&job, &mut task);
    assert_eq!(task.mirror_progress.len(), 2);

    let edited = vec!["https://c.test/f".into(), "https://d.test/f".into()];
    apply_task_patch(&mut task, Some(edited), None, None, &[], None);
    runner.show(&job, &mut task);
    assert!(task.mirror_progress.is_empty());
}

#[test]
fn stored_secure_cookies_are_sent_only_over_https() {
    let dir = tempfile::tempdir().unwrap();
    let store = CookieStore::new(dir.path());
    let cookie = |name: &str, value: &str, secure: bool| StoredCookie {
        name: name.into(),
        value: value.into(),
        secure,
        ..Default::default()
    };
    store
        .upsert(CookieEntry {
            host: "site.example".into(),
            cookies: vec![cookie("s", "1", true), cookie("p", "2", false)],
            ..Default::default()
        })
        .unwrap();
    let header = |uri: &str| {
        let mut merged = Map::new();
        apply_stored_cookies(&store, &[uri.to_string()], &mut merged);
        merged
            .get("cookie")
            .and_then(Value::as_str)
            .map(String::from)
    };

    assert_eq!(
        header("https://site.example/f").as_deref(),
        Some("s=1; p=2")
    );
    assert_eq!(
        header("HTTPS://site.example/f").as_deref(),
        Some("s=1; p=2")
    );
    assert_eq!(header("http://site.example/f").as_deref(), Some("p=2"));

    let http_variant = |uri: &str| {
        let mut merged = Map::new();
        apply_stored_cookies(&store, &[uri.to_string()], &mut merged);
        merged
            .get(crate::engine::http::COOKIE_HTTP_OPTION)
            .and_then(Value::as_str)
            .map(String::from)
    };
    assert_eq!(
        http_variant("https://site.example/f").as_deref(),
        Some("p=2")
    );
    assert_eq!(http_variant("http://site.example/f"), None);
}

#[test]
fn mirror_stored_cookies_are_scoped_independently_per_mirror_uri() {
    let dir = tempfile::tempdir().unwrap();
    let store = CookieStore::new(dir.path());
    store
        .upsert(CookieEntry {
            host: "example.com".into(),
            cookies: vec![
                StoredCookie {
                    name: "host_app".into(),
                    value: "secret".into(),
                    domain: "a.example.com".into(),
                    path: "/app".into(),
                    secure: true,
                    ..Default::default()
                },
                StoredCookie {
                    name: "shared".into(),
                    value: "ok".into(),
                    domain: ".example.com".into(),
                    path: "/".into(),
                    secure: true,
                    ..Default::default()
                },
            ],
            ..Default::default()
        })
        .unwrap();
    store
        .upsert(CookieEntry {
            host: "mirror2.org".into(),
            cookies: vec![StoredCookie {
                name: "m2".into(),
                value: "v2".into(),
                domain: "mirror2.org".into(),
                path: "/".into(),
                secure: false,
                ..Default::default()
            }],
            ..Default::default()
        })
        .unwrap();

    let uris = vec![
        "https://a.example.com/app/file.bin".to_string(),
        "https://a.example.com/other/file.bin".to_string(),
        "https://b.example.com/app/file.bin".to_string(),
        "http://mirror2.org/file.bin".to_string(),
        "https://unrelated.test/file.bin".to_string(),
    ];
    let mut merged = Map::new();
    merged.insert("no-netrc".into(), Value::Bool(true));
    apply_stored_cookies(&store, &uris, &mut merged);

    let base = http::build_headers(&merged);
    let cookie_for = |uri: &str| {
        http::headers_for_uri(&base, uri, &uris[0], &merged)
            .get(risuko_http::header::COOKIE)
            .map(|v| v.to_str().unwrap().to_string())
    };
    assert_eq!(
        cookie_for(&uris[0]).as_deref(),
        Some("host_app=secret; shared=ok")
    );
    assert_eq!(cookie_for(&uris[1]).as_deref(), Some("shared=ok"));
    assert_eq!(cookie_for(&uris[2]).as_deref(), Some("shared=ok"));
    assert_eq!(cookie_for(&uris[3]).as_deref(), Some("m2=v2"));
    assert_eq!(cookie_for(&uris[4]), None);
}
