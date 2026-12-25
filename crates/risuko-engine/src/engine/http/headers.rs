use std::sync::Arc;

use base64::Engine as _;
use risuko_http::header::{HeaderMap, HeaderName, HeaderValue, AUTHORIZATION, COOKIE};
use risuko_http::header::{REFERER, USER_AGENT};
use risuko_http::Client;
use serde_json::{Map, Value};

use crate::engine::netrc::Netrc;
use crate::engine::options::json_bool;
use crate::engine::{cookie_store, netrc};

pub(crate) const COOKIE_HOST_OPTION: &str = "risuko-cookie-host";
pub(crate) const COOKIE_HTTP_OPTION: &str = "risuko-cookie-http";
pub(crate) const COOKIE_MIRRORS_OPTION: &str = "risuko-cookie-mirrors";

fn text<'a>(options: &'a Map<String, Value>, name: &str) -> Option<&'a str> {
    options
        .get(name)
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
}

fn flag(options: &Map<String, Value>, name: &str) -> bool {
    options.get(name).and_then(json_bool).unwrap_or(false)
}

// An empty or unusable value removes the header
fn set(headers: &mut HeaderMap, name: HeaderName, value: &str) {
    match HeaderValue::from_str(value) {
        Ok(value) if !value.is_empty() => {
            headers.insert(name, value);
        }
        _ => {
            headers.remove(name);
        }
    }
}

pub(crate) fn build_headers(options: &Map<String, Value>) -> HeaderMap {
    let mut headers = HeaderMap::new();
    let lines: Vec<&str> = match options.get("header") {
        Some(Value::String(lines)) => lines.split('\n').collect(),
        Some(Value::Array(lines)) => lines.iter().filter_map(Value::as_str).collect(),
        _ => Vec::new(),
    };
    for line in lines {
        let Some((name, value)) = line.trim().split_once(':') else {
            continue;
        };
        if let (Ok(name), Ok(value)) = (
            HeaderName::from_bytes(name.trim().as_bytes()),
            HeaderValue::from_str(value.trim()),
        ) {
            headers.insert(name, value);
        }
    }
    if let Some(referer) = text(options, "referer") {
        if let Ok(value) = HeaderValue::from_str(referer) {
            headers.insert(REFERER, value);
        }
    }
    if let Some(agent) = text(options, "user-agent") {
        if let (false, Ok(value)) = (
            headers.contains_key(USER_AGENT),
            HeaderValue::from_str(agent),
        ) {
            headers.insert(USER_AGENT, value);
        }
    }
    if let Some(cookie) = text(options, "cookie") {
        if let Ok(value) = HeaderValue::from_str(cookie) {
            headers.insert(COOKIE, value);
        }
    }
    headers
}

pub(crate) fn apply_netrc_auth(headers: &mut HeaderMap, uri: &str, options: &Map<String, Value>) {
    apply_netrc_auth_with(headers, uri, options, |path| {
        Netrc::from_path(path).ok().map(Arc::new)
    });
}

// Credentials in the link win over the netrc file
pub(crate) fn apply_netrc_auth_with(
    headers: &mut HeaderMap,
    uri: &str,
    options: &Map<String, Value>,
    load: impl FnOnce(&std::path::Path) -> Option<Arc<Netrc>>,
) {
    if headers.contains_key(AUTHORIZATION)
        || flag(options, "no-netrc")
        || flag(options, "risuko-rpc-untrusted")
    {
        return;
    }
    let Ok(url) = url::Url::parse(uri) else {
        return;
    };
    let decode = |text: &str| {
        percent_encoding::percent_decode_str(text)
            .decode_utf8_lossy()
            .into_owned()
    };
    if !url.username().is_empty() || url.password().is_some() {
        let password = decode(url.password().unwrap_or_default());
        set_basic_auth(headers, &decode(url.username()), &password);
        return;
    }
    let Some(host) = url.host_str().map(str::to_ascii_lowercase) else {
        return;
    };
    let path = text(options, "netrc-path")
        .map(std::path::PathBuf::from)
        .or_else(netrc::default_netrc_path);
    let Some(netrc) = path.and_then(|path| load(&path)) else {
        return;
    };
    let can_use_default = url.scheme().eq_ignore_ascii_case("https");
    let Some(entry) = netrc.lookup_for_scheme(&host, can_use_default) else {
        return;
    };
    let user = entry.login.as_deref().unwrap_or("");
    let password = entry.password.as_deref().unwrap_or("");
    if !user.is_empty() || !password.is_empty() {
        set_basic_auth(headers, user, password);
        tracing::debug!("Applied netrc credentials for {host}");
    }
}

fn set_basic_auth(headers: &mut HeaderMap, user: &str, password: &str) {
    let encoded = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{password}"));
    if let Ok(value) = HeaderValue::from_str(&format!("Basic {encoded}")) {
        headers.insert(AUTHORIZATION, value);
    }
}

fn is_https(uri: &str) -> bool {
    uri.split_once("://")
        .is_some_and(|(scheme, _)| scheme.eq_ignore_ascii_case("https"))
}

fn same_origin(a: &str, b: &str) -> bool {
    match (url::Url::parse(a), url::Url::parse(b)) {
        (Ok(a), Ok(b)) => a.origin() == b.origin() && a.origin().is_tuple(),
        _ => false,
    }
}

pub(super) fn redirect_target<'a>(
    uri: &'a str,
    redirected: Option<&'a str>,
    headers: &HeaderMap,
) -> (&'a str, HeaderMap) {
    let Some(url) = redirected else {
        return (uri, headers.clone());
    };
    if same_origin(uri, url) {
        return (url, headers.clone());
    }
    let harmless = [USER_AGENT, REFERER]
        .into_iter()
        .filter_map(|name| Some((name.clone(), headers.get(&name)?.clone())))
        .collect();
    (url, harmless)
}

pub(crate) fn static_headers_for_uri(
    base: &HeaderMap,
    uri: &str,
    primary: &str,
    options: &Map<String, Value>,
) -> HeaderMap {
    let mut headers = base.clone();
    let shares_auth = flag(options, "send-auth-to-all-mirrors") && is_https(uri);
    if uri != primary && !same_origin(uri, primary) && !shares_auth {
        headers.remove(AUTHORIZATION);
    }
    let own_cookie = options
        .get(COOKIE_MIRRORS_OPTION)
        .and_then(Value::as_object)
        .and_then(|mirrors| mirrors.get(uri))
        .and_then(Value::as_str);
    if let Some(cookie) = own_cookie {
        set(&mut headers, COOKIE, cookie);
        return headers;
    }
    let Some(scope) = options.get(COOKIE_HOST_OPTION).and_then(Value::as_str) else {
        return headers;
    };
    let is_in_scope =
        cookie_store::host_of(uri).is_some_and(|host| cookie_store::host_matches(&host, scope));
    if !is_in_scope {
        headers.remove(COOKIE);
    } else if !is_https(uri) {
        if let Some(plain) = options.get(COOKIE_HTTP_OPTION).and_then(Value::as_str) {
            set(&mut headers, COOKIE, plain);
        }
    }
    headers
}

pub(super) fn headers_for_uri(
    base: &HeaderMap,
    uri: &str,
    primary: &str,
    options: &Map<String, Value>,
) -> HeaderMap {
    let mut headers = static_headers_for_uri(base, uri, primary, options);
    apply_netrc_auth(&mut headers, uri, options);
    headers
}

pub(super) fn has_cookie(client: &Client, headers: &HeaderMap, uri: &str, name: &str) -> bool {
    let from_jar = || {
        url::Url::parse(uri)
            .ok()
            .and_then(|url| client.jar_cookies(&url))
    };
    // A cookie header of the task replaces whatever the jar holds
    headers
        .get(COOKIE)
        .cloned()
        .or_else(from_jar)
        .is_some_and(|cookies| {
            cookies.to_str().is_ok_and(|cookies| {
                cookies
                    .split(';')
                    .filter_map(|pair| pair.split('=').next())
                    .any(|cookie| cookie.trim().eq_ignore_ascii_case(name))
            })
        })
}

#[cfg(test)]
mod tests;
