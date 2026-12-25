use super::*;

#[test]
fn loggable_headers_leave_out_credentials() {
    let mut map = HeaderMap::new();
    map.insert(
        "set-cookie",
        HeaderValue::from_static("sid=cookie-secret-1"),
    );
    map.insert(
        "Authorization",
        HeaderValue::from_static("Bearer token-secret-2"),
    );
    map.insert("cookie", HeaderValue::from_static("jar=cookie-secret-3"));
    map.insert(
        "proxy-authorization",
        HeaderValue::from_static("Basic proxy-secret-4"),
    );
    map.insert("content-type", HeaderValue::from_static("text/html"));
    let text = loggable_headers(&map);
    assert!(text.contains("content-type"), "{text}");
    for secret in [
        "cookie-secret-1",
        "token-secret-2",
        "cookie-secret-3",
        "proxy-secret-4",
    ] {
        assert!(!text.contains(secret), "{text}");
    }
}

#[test]
fn scoped_cookies_are_not_sent_to_other_hosts() {
    let mut base = HeaderMap::new();
    base.insert(
        risuko_http::header::COOKIE,
        HeaderValue::from_static("sid=1"),
    );
    let mut options = Map::new();
    options.insert("no-netrc".into(), Value::Bool(true));
    let has_cookie = |uri: &str, options: &Map<String, Value>| {
        headers_for_uri(&base, uri, uri, options).contains_key(risuko_http::header::COOKIE)
    };
    assert!(has_cookie("https://mirror.test/f", &options));

    options.insert(
        COOKIE_HOST_OPTION.into(),
        Value::String("example.com".into()),
    );
    assert!(has_cookie("https://example.com/f", &options));
    assert!(has_cookie("https://dl.example.com/f", &options));
    assert!(!has_cookie("https://example.com.evil.test/f", &options));
    assert!(!has_cookie("https://mirror.test/f", &options));
}

#[test]
fn secure_cookies_stay_off_plain_http_mirrors() {
    let mut base = HeaderMap::new();
    base.insert(
        risuko_http::header::COOKIE,
        HeaderValue::from_static("s=1; p=2"),
    );
    let mut options = Map::new();
    options.insert("no-netrc".into(), Value::Bool(true));
    options.insert(
        COOKIE_HOST_OPTION.into(),
        Value::String("example.com".into()),
    );
    options.insert(COOKIE_HTTP_OPTION.into(), Value::String("p=2".into()));
    let primary = "https://example.com/f";
    let cookie = |uri: &str, options: &Map<String, Value>| {
        headers_for_uri(&base, uri, primary, options)
            .get(risuko_http::header::COOKIE)
            .map(|v| v.to_str().unwrap().to_string())
    };
    assert_eq!(cookie(primary, &options).as_deref(), Some("s=1; p=2"));
    assert_eq!(
        cookie("HTTP://dl.example.com/f", &options).as_deref(),
        Some("p=2")
    );
    assert_eq!(cookie("http://mirror.test/f", &options), None);

    options.insert(COOKIE_HTTP_OPTION.into(), Value::String(String::new()));
    assert_eq!(cookie("http://example.com/f", &options), None);
}

#[test]
fn authorization_reaches_only_mirrors_on_the_primary_origin() {
    let base = h(&[("authorization", "Bearer t"), ("user-agent", "ua")]);
    let mut options = Map::new();
    options.insert("no-netrc".into(), Value::Bool(true));
    let primary = "https://a.test/f";
    let has_auth = |uri: &str| {
        headers_for_uri(&base, uri, primary, &options)
            .contains_key(risuko_http::header::AUTHORIZATION)
    };
    assert!(has_auth(primary));
    assert!(has_auth("https://A.test:443/other/f"));
    assert!(!has_auth("https://b.test/f"));
    assert!(!has_auth("http://a.test/f"));
    assert!(!has_auth("https://a.test:8443/f"));

    let all = vec![primary.to_string(), "https://b.test/f".to_string()];
    let per_mirror = build_mirror_headers(&all, &base, &options);
    assert!(per_mirror[0].contains_key(risuko_http::header::AUTHORIZATION));
    assert!(!per_mirror[1].contains_key(risuko_http::header::AUTHORIZATION));
    assert_eq!(per_mirror[1].get("user-agent").unwrap(), "ua");

    let with_creds = headers_for_uri(&base, "https://u:p@b.test/f", primary, &Map::new());
    assert_eq!(
        with_creds.get(risuko_http::header::AUTHORIZATION).unwrap(),
        "Basic dTpw"
    );
}

#[test]
fn shared_authorization_reaches_only_https_mirrors() {
    let base = h(&[("authorization", "Bearer t")]);
    let mut options = Map::new();
    options.insert("no-netrc".into(), Value::Bool(true));
    options.insert("send-auth-to-all-mirrors".into(), Value::Bool(true));
    let auth = |uri: &str, primary: &str| {
        headers_for_uri(&base, uri, primary, &options)
            .get(risuko_http::header::AUTHORIZATION)
            .map(|v| v.to_str().unwrap().to_string())
    };
    let primary = "https://a.test/f";
    for uri in ["https://b.test/f", "HTTPS://c.test/f"] {
        assert_eq!(auth(uri, primary).as_deref(), Some("Bearer t"));
    }
    for uri in ["http://a.test/f", "http://b.test/f", "HTTP://c.test/f"] {
        assert_eq!(auth(uri, primary), None);
    }
    assert_eq!(
        auth("http://a.test/g", "http://a.test/f").as_deref(),
        Some("Bearer t")
    );
}

#[test]
fn url_credentials_become_basic_auth() {
    let mut headers = HeaderMap::new();
    apply_netrc_auth(
        &mut headers,
        "https://us%40er:p%3Ass@example.com/file",
        &Map::new(),
    );
    assert_eq!(
        headers.get(risuko_http::header::AUTHORIZATION).unwrap(),
        "Basic dXNAZXI6cDpzcw=="
    );
}

#[test]
fn build_headers_parses_header_array() {
    let mut options = Map::new();
    options.insert(
        "header".to_string(),
        Value::Array(vec![
            Value::String("User-Agent: pan.baidu.com".to_string()),
            Value::String("Referer: https://pan.baidu.com/disk/home".to_string()),
            Value::String("Cookie: BDUSS=deadbeef".to_string()),
        ]),
    );
    let headers = build_headers(&options);
    assert_eq!(
        headers.get(risuko_http::header::USER_AGENT).unwrap(),
        "pan.baidu.com"
    );
    assert_eq!(
        headers.get(risuko_http::header::REFERER).unwrap(),
        "https://pan.baidu.com/disk/home"
    );
    assert_eq!(
        headers.get(risuko_http::header::COOKIE).unwrap(),
        "BDUSS=deadbeef"
    );
}

#[test]
fn build_headers_parses_header_string() {
    let mut options = Map::new();
    options.insert(
        "header".to_string(),
        Value::String("User-Agent: pan.baidu.com\nReferer: https://pan.baidu.com/".to_string()),
    );
    let headers = build_headers(&options);
    assert_eq!(
        headers.get(risuko_http::header::USER_AGENT).unwrap(),
        "pan.baidu.com"
    );
    assert_eq!(
        headers.get(risuko_http::header::REFERER).unwrap(),
        "https://pan.baidu.com/"
    );
}

#[test]
fn build_headers_adds_user_agent_option_unless_header_sets_one() {
    let mut options = Map::new();
    options.insert("user-agent".to_string(), Value::String("ua-option".into()));
    let headers = build_headers(&options);
    assert_eq!(
        headers.get(risuko_http::header::USER_AGENT).unwrap(),
        "ua-option"
    );

    options.insert(
        "header".to_string(),
        Value::String("User-Agent: ua-header".into()),
    );
    let headers = build_headers(&options);
    assert_eq!(
        headers.get(risuko_http::header::USER_AGENT).unwrap(),
        "ua-header"
    );
}

#[test]
fn headers_have_cookie_name_matches_case_insensitively() {
    let headers = h(&[("cookie", "a=1; cf_clearance=abc; xf_session=def")]);

    assert!(headers_have_cookie_name(&headers, "CF_CLEARANCE"));
    assert!(headers_have_cookie_name(&headers, "xf_session"));
    assert!(!headers_have_cookie_name(&headers, "missing"));
}

#[test]
fn effective_cookies_have_name_checks_client_jar() {
    let url = url::Url::parse("https://example.com/file.bin").unwrap();
    let jar = Arc::new(risuko_http::Jar::new());
    let header =
        risuko_http::HeaderValue::from_static("cf_clearance=abc; Path=/; Domain=example.com");
    jar.set_cookies(&mut std::iter::once(&header), &url);
    let client = Client::builder().cookie_provider(jar).build().unwrap();

    assert!(effective_cookies_have_name(
        &client,
        &HeaderMap::new(),
        url.as_str(),
        "cf_clearance",
    ));
}

#[test]
fn effective_cookies_have_name_treats_manual_cookie_as_authoritative() {
    let url = url::Url::parse("https://example.com/file.bin").unwrap();
    let jar = Arc::new(risuko_http::Jar::new());
    let header =
        risuko_http::HeaderValue::from_static("cf_clearance=abc; Path=/; Domain=example.com");
    jar.set_cookies(&mut std::iter::once(&header), &url);
    let client = Client::builder().cookie_provider(jar).build().unwrap();
    let headers = h(&[("cookie", "session=manual")]);

    assert!(!effective_cookies_have_name(
        &client,
        &headers,
        url.as_str(),
        "cf_clearance",
    ));
}

#[test]
fn cloudflare_detection_cf_ray_403() {
    let headers = h(&[("cf-ray", "abc-IAD"), ("server", "cloudflare")]);
    assert!(looks_like_cloudflare_block(&headers, 403));
}

#[test]
fn cloudflare_detection_503_challenge() {
    let headers = h(&[("server", "cloudflare"), ("cf-mitigated", "challenge")]);
    assert!(looks_like_cloudflare_block(&headers, 503));
}

#[test]
fn cloudflare_detection_429_with_cf_ray() {
    let headers = h(&[("cf-ray", "xyz-LHR")]);
    assert!(looks_like_cloudflare_block(&headers, 429));
}

#[test]
fn cloudflare_detection_skipped_on_2xx() {
    let headers = h(&[("server", "cloudflare"), ("cf-ray", "abc")]);
    assert!(!looks_like_cloudflare_block(&headers, 200));
}

#[test]
fn cloudflare_detection_skipped_on_plain_403() {
    let headers = h(&[("server", "nginx")]);
    assert!(!looks_like_cloudflare_block(&headers, 403));
}

#[test]
fn cloudflare_error_includes_marker_and_host() {
    let msg = cloudflare_error("https://dl.example.com/file.zip", 403);
    assert!(msg.starts_with(CLOUDFLARE_MARKER));
    assert!(msg.contains("host=dl.example.com"));
    assert!(msg.contains("status=403"));
}

#[test]
fn same_origin_compares_scheme_host_port() {
    assert!(same_origin("https://a.test/x", "https://A.test:443/y"));
    assert!(!same_origin("https://a.test/x", "http://a.test/x"));
    assert!(!same_origin("https://a.test/x", "https://b.test/x"));
    assert!(!same_origin("https://a.test:8443/x", "https://a.test/x"));
}
