use super::*;

pub(super) fn parse_duration_secs_option(v: Option<&Value>, default: u64) -> std::time::Duration {
    let secs = v
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        })
        .unwrap_or(default);
    std::time::Duration::from_secs(secs)
}

#[derive(Default)]
pub struct ClientCache(
    risuko_util::sync::Mutex<std::collections::HashMap<[Option<String>; 4], Client>>,
);

impl ClientCache {
    pub(crate) fn range_client(&self, options: &Map<String, Value>) -> Result<Client, String> {
        let key = ["user-agent", "connect-timeout", "all-proxy", "no-proxy"]
            .map(|name| options.get(name).map(Value::to_string));
        let mut clients = self.0.lock();
        if let Some(client) = clients.get(&key) {
            return Ok(client.clone());
        }
        let client = build_client(options, false, true, None)?;
        if clients.len() >= MAX_SHARED_CLIENTS {
            clients.clear();
        }
        clients.insert(key, client.clone());
        Ok(client)
    }

    pub(crate) fn clear(&self) {
        self.0.lock().clear();
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.0.lock().len()
    }
}

pub(super) fn build_client(
    options: &Map<String, Value>,
    decompress: bool,
    http1_only: bool,
    cookie_jar: Option<std::sync::Arc<risuko_http::Jar>>,
) -> Result<Client, String> {
    let ua = options
        .get("user-agent")
        .and_then(|v| v.as_str())
        .unwrap_or("Mozilla/5.0");

    let connect_timeout =
        parse_duration_secs_option(options.get("connect-timeout"), DEFAULT_CONNECT_TIMEOUT_SECS);

    let mut builder = Client::builder()
        .user_agent(ua)
        .redirect(risuko_http::redirect::Policy::limited(10))
        .connect_timeout(connect_timeout)
        .tcp_nodelay(true)
        .http1_only(http1_only)
        .tcp_keepalive(std::time::Duration::from_secs(60))
        .pool_idle_timeout(std::time::Duration::from_secs(
            // Shared between tasks, so a connection the network dropped must not linger
            if http1_only && cookie_jar.is_none() {
                5
            } else {
                90
            },
        ))
        .pool_max_idle_per_host(64);

    if decompress {
        builder = builder.gzip(true).deflate(true);
    }

    if let Some(proxy_url) = options
        .get("all-proxy")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let proxy = risuko_http::Proxy::all(proxy_url)
            .map_err(|e| format!("Invalid configured proxy: {e}"))?;
        builder = builder.proxy(proxy);
    }

    if let Some(no_proxy) = options
        .get("no-proxy")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let matcher = risuko_http::NoProxy::parse(no_proxy);
        if !matcher.is_empty() {
            builder = builder.no_proxy(matcher);
        }
    }

    if let Some(jar) = cookie_jar {
        builder = builder.cookie_provider(jar);
    }

    builder
        .build()
        .map_err(|e| format!("Failed to build HTTP client: {e}"))
}

pub(crate) fn load_cookie_jar(
    options: &Map<String, Value>,
) -> Option<std::sync::Arc<risuko_http::Jar>> {
    let cookies_path = options
        .get("load-cookies")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())?;
    let f = match std::fs::File::open(cookies_path) {
        Ok(f) => f,
        Err(e) => {
            tracing::warn!("Failed to open cookie file {cookies_path}: {e}");
            return None;
        }
    };
    let jar = std::sync::Arc::new(risuko_http::Jar::new());
    match jar.load_netscape(f) {
        Ok(n) => {
            tracing::info!("Loaded {n} cookies from {cookies_path}");
            Some(jar)
        }
        Err(e) => {
            tracing::warn!("Failed to parse cookie file {cookies_path}: {e}");
            None
        }
    }
}

pub(crate) fn build_headers(options: &Map<String, Value>) -> HeaderMap {
    let mut headers = HeaderMap::new();

    if let Some(header_val) = options.get("header") {
        let lines: Vec<&str> = if let Some(s) = header_val.as_str() {
            s.split('\n').collect()
        } else if let Some(arr) = header_val.as_array() {
            arr.iter().filter_map(|v| v.as_str()).collect()
        } else {
            Vec::new()
        };
        for h in lines {
            let trimmed = h.trim();
            if let Some(colon) = trimmed.find(':') {
                let name = trimmed[..colon].trim();
                let value = trimmed[colon + 1..].trim();
                if let (Ok(n), Ok(v)) = (
                    HeaderName::from_bytes(name.as_bytes()),
                    HeaderValue::from_str(value),
                ) {
                    headers.insert(n, v);
                }
            }
        }
    }

    if let Some(referer) = options
        .get("referer")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        if let Ok(v) = HeaderValue::from_str(referer) {
            headers.insert(risuko_http::header::REFERER, v);
        }
    }

    if !headers.contains_key(risuko_http::header::USER_AGENT) {
        if let Some(user_agent) = options
            .get("user-agent")
            .and_then(|v| v.as_str())
            .filter(|s| !s.is_empty())
        {
            if let Ok(v) = HeaderValue::from_str(user_agent) {
                headers.insert(risuko_http::header::USER_AGENT, v);
            }
        }
    }

    if let Some(cookie) = options
        .get("cookie")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
    {
        if let Ok(v) = HeaderValue::from_str(cookie) {
            headers.insert(risuko_http::header::COOKIE, v);
        }
    }

    headers
}

pub(crate) fn apply_netrc_auth(headers: &mut HeaderMap, uri: &str, options: &Map<String, Value>) {
    apply_netrc_auth_with(headers, uri, options, |path| {
        super::netrc::Netrc::from_path(path).ok().map(Arc::new)
    });
}

pub(crate) fn apply_netrc_auth_with<F>(
    headers: &mut HeaderMap,
    uri: &str,
    options: &Map<String, Value>,
    load_netrc: F,
) where
    F: FnOnce(&std::path::Path) -> Option<Arc<super::netrc::Netrc>>,
{
    if headers.contains_key(risuko_http::header::AUTHORIZATION) {
        return;
    }
    if options.get("no-netrc").and_then(json_bool).unwrap_or(false)
        || options
            .get("risuko-rpc-untrusted")
            .and_then(json_bool)
            .unwrap_or(false)
    {
        return;
    }
    let parsed = match url::Url::parse(uri) {
        Ok(u) => u,
        Err(_) => return,
    };
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let user = percent_encoding::percent_decode_str(parsed.username()).decode_utf8_lossy();
        let pass = percent_encoding::percent_decode_str(parsed.password().unwrap_or_default())
            .decode_utf8_lossy();
        insert_basic_auth(headers, &user, &pass);
        return;
    }
    let host = match parsed.host_str() {
        Some(h) => h.to_ascii_lowercase(),
        None => return,
    };
    let path = options
        .get("netrc-path")
        .and_then(|v| v.as_str())
        .filter(|s| !s.is_empty())
        .map(std::path::PathBuf::from)
        .or_else(super::netrc::default_netrc_path);
    let Some(path) = path else { return };
    let Some(netrc) = load_netrc(&path) else {
        return;
    };
    let allow_default = parsed.scheme().eq_ignore_ascii_case("https");
    let Some(entry) = netrc.lookup_for_scheme(&host, allow_default) else {
        return;
    };
    let user = entry.login.as_deref().unwrap_or("");
    let pass = entry.password.as_deref().unwrap_or("");
    if user.is_empty() && pass.is_empty() {
        return;
    }
    if insert_basic_auth(headers, user, pass) {
        tracing::debug!("Applied netrc credentials for {host}");
    }
}

fn insert_basic_auth(headers: &mut HeaderMap, user: &str, pass: &str) -> bool {
    use base64::Engine as _;
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
    match HeaderValue::from_str(&format!("Basic {encoded}")) {
        Ok(value) => {
            headers.insert(risuko_http::header::AUTHORIZATION, value);
            true
        }
        Err(_) => false,
    }
}

pub(super) fn build_mirror_headers(
    all_uris: &[String],
    base_headers: &HeaderMap,
    options: &Map<String, Value>,
) -> Vec<HeaderMap> {
    all_uris
        .iter()
        .map(|u| headers_for_uri(base_headers, u, primary_uri(all_uris, u), options))
        .collect()
}

pub(crate) const COOKIE_HOST_OPTION: &str = "risuko-cookie-host";
pub(crate) const COOKIE_HTTP_OPTION: &str = "risuko-cookie-http";
pub(crate) const COOKIE_MIRRORS_OPTION: &str = "risuko-cookie-mirrors";

pub(super) fn primary_uri<'a>(all_uris: &'a [String], fallback: &'a str) -> &'a str {
    all_uris.first().map_or(fallback, String::as_str)
}

fn is_https_uri(uri: &str) -> bool {
    uri.split_once("://")
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"))
}

pub(in crate::engine) fn static_headers_for_uri(
    base_headers: &HeaderMap,
    uri: &str,
    primary: &str,
    options: &Map<String, Value>,
) -> HeaderMap {
    let mut headers = base_headers.clone();
    let shared_auth = options
        .get("send-auth-to-all-mirrors")
        .and_then(json_bool)
        .unwrap_or(false);
    if uri != primary && !same_origin(uri, primary) && !(shared_auth && is_https_uri(uri)) {
        headers.remove(risuko_http::header::AUTHORIZATION);
    }
    if let Some(mirrors) = options
        .get(COOKIE_MIRRORS_OPTION)
        .and_then(Value::as_object)
    {
        if let Some(cookie_str) = mirrors.get(uri).and_then(Value::as_str) {
            match HeaderValue::from_str(cookie_str) {
                Ok(value) if !cookie_str.is_empty() => {
                    headers.insert(risuko_http::header::COOKIE, value);
                }
                _ => {
                    headers.remove(risuko_http::header::COOKIE);
                }
            }
            return headers;
        }
    }
    if let Some(scope) = options.get(COOKIE_HOST_OPTION).and_then(Value::as_str) {
        let in_scope = super::cookie_store::host_of(uri)
            .is_some_and(|host| super::cookie_store::host_matches(&host, scope));
        if !in_scope {
            headers.remove(risuko_http::header::COOKIE);
        } else if !is_https_uri(uri) {
            if let Some(plain) = options.get(COOKIE_HTTP_OPTION).and_then(Value::as_str) {
                match HeaderValue::from_str(plain) {
                    Ok(value) if !plain.is_empty() => {
                        headers.insert(risuko_http::header::COOKIE, value);
                    }
                    _ => {
                        headers.remove(risuko_http::header::COOKIE);
                    }
                }
            }
        }
    }
    headers
}

pub(in crate::engine) fn headers_for_uri(
    base_headers: &HeaderMap,
    uri: &str,
    primary: &str,
    options: &Map<String, Value>,
) -> HeaderMap {
    let mut headers = static_headers_for_uri(base_headers, uri, primary, options);
    apply_netrc_auth(&mut headers, uri, options);
    headers
}

pub const CLOUDFLARE_MARKER: &str = "[cloudflare-challenge]";

pub(super) fn looks_like_cloudflare_block(headers: &HeaderMap, status: u16) -> bool {
    if !matches!(status, 403 | 429 | 503) {
        return false;
    }
    let header_str = |name: &str| -> Option<String> {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.to_ascii_lowercase())
    };

    if headers.get("cf-ray").is_some() {
        return true;
    }
    if let Some(server) = header_str("server") {
        if server.contains("cloudflare") {
            return true;
        }
    }
    if let Some(mitigated) = header_str("cf-mitigated") {
        if mitigated.contains("challenge") {
            return true;
        }
    }
    false
}

fn headers_have_cookie_name(headers: &HeaderMap, name: &str) -> bool {
    headers
        .get(risuko_http::header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|raw| cookie_header_has_name(raw, name))
}

fn cookie_header_has_name(raw: &str, name: &str) -> bool {
    raw.split(';')
        .filter_map(|kv| kv.split('=').next())
        .map(str::trim)
        .any(|cookie_name| cookie_name.eq_ignore_ascii_case(name))
}

pub(super) fn effective_cookies_have_name(
    client: &Client,
    headers: &HeaderMap,
    uri: &str,
    name: &str,
) -> bool {
    if headers.contains_key(risuko_http::header::COOKIE) {
        return headers_have_cookie_name(headers, name);
    }
    url::Url::parse(uri)
        .ok()
        .and_then(|u| client.jar_cookies(&u))
        .and_then(|v| v.to_str().ok().map(|raw| cookie_header_has_name(raw, name)))
        .unwrap_or(false)
}

pub(super) fn log_cloudflare_diagnostic(
    client: &Client,
    req_headers: &HeaderMap,
    resp_headers: &HeaderMap,
    uri: &str,
) {
    use risuko_http::header::{COOKIE, USER_AGENT};

    let sanitized_uri = match url::Url::parse(uri) {
        Ok(mut u) => {
            u.set_query(None);
            u.set_fragment(None);
            let _ = u.set_username("");
            let _ = u.set_password(None);
            u.to_string()
        }
        Err(_) => {
            let mut s = uri;
            if let Some(pos) = s.find('?') {
                s = &s[..pos];
            }
            if let Some(pos) = s.find('#') {
                s = &s[..pos];
            }
            s.to_string()
        }
    };

    let manual_cookie = req_headers
        .get(COOKIE)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    let effective_cookie = manual_cookie.or_else(|| {
        url::Url::parse(uri)
            .ok()
            .and_then(|u| client.jar_cookies(&u))
            .and_then(|v| v.to_str().ok().map(str::to_owned))
    });

    let (cookie_names, cookie_len, has_cf_clearance) = match effective_cookie {
        Some(raw) => {
            let names: Vec<&str> = raw
                .split(';')
                .filter_map(|kv| kv.split('=').next())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .collect();
            let has_clearance = names.iter().any(|n| n.eq_ignore_ascii_case("cf_clearance"));
            (names.join(","), raw.len(), has_clearance)
        }
        None => ("<none>".to_string(), 0, false),
    };

    let sent_ua = req_headers
        .get(USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("<client-level>");

    let resp_str = |name: &str| -> String {
        resp_headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .unwrap_or("<absent>")
            .to_string()
    };

    tracing::warn!(
        "cloudflare-diagnostic uri={sanitized_uri} \
         sent[cf_clearance={has_cf_clearance} cookie_names={cookie_names} \
         cookie_len={cookie_len} req_ua={sent_ua}] \
         resp[cf-ray={} cf-mitigated={} cf-cache-status={} server={}]",
        resp_str("cf-ray"),
        resp_str("cf-mitigated"),
        resp_str("cf-cache-status"),
        resp_str("server"),
    );
}

pub(super) fn cloudflare_error(uri: &str, status: u16) -> String {
    let host = url::Url::parse(uri)
        .ok()
        .and_then(|u| u.host_str().map(|s| s.to_string()))
        .unwrap_or_else(|| "unknown".to_string());
    format!("{CLOUDFLARE_MARKER} host={host} status={status}")
}

pub(super) fn loggable_headers(headers: &HeaderMap) -> String {
    headers
        .iter()
        .filter_map(|(name, value)| {
            let name_str = name.as_str();
            if matches!(
                name_str.to_lowercase().as_str(),
                "authorization" | "set-cookie" | "cookie" | "proxy-authorization"
            ) {
                None
            } else {
                Some(format!("{}: {:?}", name_str, value))
            }
        })
        .collect::<Vec<_>>()
        .join(", ")
}

pub(super) fn same_origin(a: &str, b: &str) -> bool {
    match (url::Url::parse(a), url::Url::parse(b)) {
        (Ok(a), Ok(b)) => {
            a.scheme() == b.scheme()
                && a.host_str().map(str::to_ascii_lowercase)
                    == b.host_str().map(str::to_ascii_lowercase)
                && a.port_or_known_default() == b.port_or_known_default()
        }
        _ => false,
    }
}

pub(super) fn cross_origin_headers(headers: &HeaderMap) -> HeaderMap {
    let mut out = HeaderMap::new();
    for name in [
        risuko_http::header::USER_AGENT,
        risuko_http::header::REFERER,
    ] {
        if let Some(v) = headers.get(&name) {
            out.insert(name, v.clone());
        }
    }
    out
}

pub(super) fn parse_size_option(value: Option<&Value>) -> Option<u64> {
    let v = value?;
    if let Some(n) = v.as_u64() {
        return Some(n);
    }
    let s = v.as_str()?.trim();
    if s.is_empty() {
        return None;
    }
    let (num, mult): (&str, u64) = match s.as_bytes().last() {
        Some(b'K') | Some(b'k') => (&s[..s.len() - 1], 1024),
        Some(b'M') | Some(b'm') => (&s[..s.len() - 1], 1024 * 1024),
        Some(b'G') | Some(b'g') => (&s[..s.len() - 1], 1024 * 1024 * 1024),
        _ => (s, 1),
    };
    num.trim().parse::<u64>().ok()?.checked_mul(mult)
}

#[cfg(test)]
mod tests;
