use super::*;
use serde_json::json;

fn options(value: Value) -> Map<String, Value> {
    value.as_object().unwrap().clone()
}

fn header<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    headers.get(name).and_then(|value| value.to_str().ok())
}

#[test]
fn headers_come_from_text_or_a_list_and_the_options() {
    for header_option in [
        json!("X-One: 1\nUser-Agent: mine\nnonsense"),
        json!(["X-One: 1", "User-Agent: mine", "nonsense"]),
    ] {
        let headers = build_headers(&options(json!({
            "header": header_option,
            "user-agent": "other",
            "referer": "https://from.test/",
            "cookie": "a=1",
        })));
        assert_eq!(header(&headers, "x-one"), Some("1"));
        assert_eq!(header(&headers, "user-agent"), Some("mine"));
        assert_eq!(header(&headers, "referer"), Some("https://from.test/"));
        assert_eq!(header(&headers, "cookie"), Some("a=1"));
        assert_eq!(headers.len(), 4);
    }
}

#[test]
fn scoped_cookies_stay_with_their_host_and_secure_ones_off_plain_http() {
    let options = options(json!({
        "cookie": "s=1; p=2",
        COOKIE_HOST_OPTION: "example.com",
        COOKIE_HTTP_OPTION: "p=2",
    }));
    let base = build_headers(&options);
    let primary = "https://example.com/f";
    let cookie = |uri| {
        static_headers_for_uri(&base, uri, primary, &options)
            .get(COOKIE)
            .map(|value| value.to_str().unwrap().to_string())
    };
    assert_eq!(cookie(primary).as_deref(), Some("s=1; p=2"));
    assert_eq!(
        cookie("https://dl.example.com/f").as_deref(),
        Some("s=1; p=2")
    );
    assert_eq!(cookie("http://example.com/f").as_deref(), Some("p=2"));
    assert_eq!(cookie("https://elsewhere.test/f"), None);
}

#[test]
fn authorization_reaches_only_the_primary_origin_unless_shared() {
    let primary = "https://a.test/f";
    let mut options = options(json!({ "header": "Authorization: Bearer t" }));
    let base = build_headers(&options);
    let auth = |uri, options: &Map<String, Value>| {
        static_headers_for_uri(&base, uri, primary, options).contains_key(AUTHORIZATION)
    };
    assert!(auth("https://a.test:443/other", &options));
    for uri in [
        "https://b.test/f",
        "http://a.test/f",
        "https://a.test:8443/f",
    ] {
        assert!(!auth(uri, &options), "{uri}");
    }
    options.insert("send-auth-to-all-mirrors".into(), json!(true));
    assert!(auth("https://b.test/f", &options));
    assert!(!auth("http://b.test/f", &options));
}

#[test]
fn link_credentials_become_basic_auth_unless_netrc_is_off() {
    let uri = "https://us%40er:p%20w@a.test/f";
    let mut headers = HeaderMap::new();
    apply_netrc_auth(&mut headers, uri, &Map::new());
    let expected = base64::engine::general_purpose::STANDARD.encode("us@er:p w");
    assert_eq!(
        header(&headers, "authorization"),
        Some(&*format!("Basic {expected}"))
    );

    for name in ["no-netrc", "risuko-rpc-untrusted"] {
        let mut headers = HeaderMap::new();
        apply_netrc_auth(&mut headers, uri, &options(json!({ name: true })));
        assert!(headers.is_empty(), "{name}");
    }
}

#[test]
fn a_cookie_header_of_the_task_replaces_the_jar() {
    let jar = Arc::new(risuko_http::Jar::new());
    jar.load_netscape(&b".a.test\tTRUE\t/\tFALSE\t0\tcf_clearance\tx\n"[..])
        .unwrap();
    let client = Client::builder().cookie_provider(jar).build().unwrap();
    let uri = "https://a.test/f";
    assert!(has_cookie(&client, &HeaderMap::new(), uri, "cf_clearance"));

    let mut manual = HeaderMap::new();
    manual.insert(COOKIE, HeaderValue::from_static("other=1"));
    assert!(!has_cookie(&client, &manual, uri, "cf_clearance"));
    manual.insert(COOKIE, HeaderValue::from_static("a=1; CF_Clearance=2"));
    assert!(has_cookie(&client, &manual, uri, "cf_clearance"));
}

#[test]
fn a_redirect_to_another_origin_gets_no_secrets() {
    let headers = build_headers(&options(json!({
        "header": "Authorization: Bearer t\nX-Token: secret",
        "cookie": "a=b",
        "user-agent": "ua",
    })));
    let uri = "https://a.test/f";
    let (url, sent) = redirect_target(uri, Some("https://cdn.test/x?sig=1"), &headers);
    assert_eq!(url, "https://cdn.test/x?sig=1");
    assert_eq!(sent.len(), 1);
    assert_eq!(header(&sent, "user-agent"), Some("ua"));
    for redirected in [None, Some("https://a.test/real")] {
        let (url, sent) = redirect_target(uri, redirected, &headers);
        assert_eq!(url, redirected.unwrap_or(uri));
        assert_eq!(sent.len(), headers.len());
    }
}
