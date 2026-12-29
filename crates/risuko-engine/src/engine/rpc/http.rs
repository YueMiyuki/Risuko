use std::collections::HashMap;

use base64::engine::general_purpose::{STANDARD, URL_SAFE};
use base64::Engine as _;
use bytes::Bytes;
use http::{header, HeaderMap, HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use serde::Serialize;
use serde_json::{json, Value};

use super::protocol::{self, Answer, Envelope, RpcError};
use super::{socket, Connection, Listener, RpcState};

const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;

pub(super) type HttpResponse = Response<Full<Bytes>>;

pub(super) fn text_response(status: StatusCode, body: impl Into<Bytes>) -> HttpResponse {
    let mut response = Response::new(Full::new(body.into()));
    *response.status_mut() = status;
    response
}

pub(super) async fn handle(
    mut state: RpcState,
    connection: &Connection,
    request: Request<Incoming>,
) -> HttpResponse {
    let headers = request.headers();
    if let Some(host) = headers.get(header::HOST) {
        if !host
            .to_str()
            .is_ok_and(|h| host_header_allowed(h, &state.bind_host))
        {
            return text_response(StatusCode::FORBIDDEN, "Forbidden: invalid Host header");
        }
    }
    if state.secret.is_empty() && !connection.is_loopback {
        return text_response(
            StatusCode::FORBIDDEN,
            "Forbidden: RPC requires a loopback connection or a secret",
        );
    }
    let origin = headers.get(header::ORIGIN);
    state.from_website = state.secret.is_empty()
        && !origin
            .and_then(|v| v.to_str().ok())
            .is_some_and(is_local_app_origin)
        && is_browser_request_blocked(headers);
    let is_blocked = state.from_website && !state.allow_origin_all;
    let cors = Cors {
        has_secret: !state.secret.is_empty(),
        origin: origin.filter(|_| !is_blocked).cloned(),
    };

    let mut response = if request.method() == Method::OPTIONS {
        preflight(headers)
    } else if is_blocked {
        tracing::warn!("Rejected cross-origin browser request to the RPC server without a secret");
        text_response(
            StatusCode::FORBIDDEN,
            "Forbidden: cross-origin requests need an rpc-secret",
        )
    } else {
        route(state, connection, request).await
    };
    cors.apply(&mut response);
    response
}

struct Cors {
    has_secret: bool,
    origin: Option<HeaderValue>,
}

impl Cors {
    fn apply(self, response: &mut HttpResponse) {
        let headers = response.headers_mut();
        let allow = if self.has_secret {
            Some(HeaderValue::from_static("*"))
        } else {
            self.origin
        };
        if let Some(allow) = allow {
            headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, allow);
        }
        if !self.has_secret {
            headers.insert(header::VARY, HeaderValue::from_static("origin"));
        }
    }
}

fn preflight(request: &HeaderMap) -> HttpResponse {
    let asked = request
        .get(header::ACCESS_CONTROL_REQUEST_HEADERS)
        .cloned()
        .unwrap_or_else(|| HeaderValue::from_static("*"));
    let mut response = text_response(StatusCode::OK, Bytes::new());
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        HeaderValue::from_static("GET, POST, OPTIONS"),
    );
    headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, asked);
    headers.insert(
        header::ACCESS_CONTROL_MAX_AGE,
        HeaderValue::from_static("1728000"),
    );
    response
}

async fn route(
    state: RpcState,
    connection: &Connection,
    request: Request<Incoming>,
) -> HttpResponse {
    let is_root_served = state.listener == Listener::PeerBanHelper;
    match request.uri().path() {
        "/jsonrpc" => match *request.method() {
            Method::POST => post(state, request).await,
            Method::GET if socket::is_upgrade(request.headers()) => {
                socket::upgrade(state, connection, request)
            }
            Method::GET => get(state, request.uri().query().unwrap_or("")).await,
            _ => text_response(StatusCode::METHOD_NOT_ALLOWED, ""),
        },
        "/" if is_root_served => match *request.method() {
            Method::POST => post(state, request).await,
            _ => text_response(StatusCode::METHOD_NOT_ALLOWED, ""),
        },
        _ => text_response(StatusCode::NOT_FOUND, ""),
    }
}

async fn post(state: RpcState, request: Request<Incoming>) -> HttpResponse {
    let Ok(body) = Limited::new(request.into_body(), MAX_BODY_BYTES)
        .collect()
        .await
    else {
        return text_response(
            StatusCode::PAYLOAD_TOO_LARGE,
            "Request body exceeds maximum allowed size",
        );
    };
    let parsed = serde_json::from_slice::<Value>(&body.to_bytes());
    match protocol::answer(&state, parsed).await {
        Some(answer) => json_response(&answer),
        None => text_response(StatusCode::NO_CONTENT, ""),
    }
}

async fn get(state: RpcState, query: &str) -> HttpResponse {
    let mut query: HashMap<String, String> = url::form_urlencoded::parse(query.as_bytes())
        .into_owned()
        .collect();
    // Anything a page can load as a script or image must not change state without a secret
    let is_read_only_only = state.secret.is_empty();
    let callback = query.remove("jsoncallback").filter(|_| !is_read_only_only);
    let method = query.remove("method").unwrap_or_default();
    let id = query.remove("id").map_or(Value::Null, Value::String);
    let params = query
        .get("params")
        .map_or_else(|| json!([]), |encoded| decode_params(encoded));

    let answer_one = |request: Value| async {
        if is_read_only_only && !protocol::is_read_only(&request) {
            let id = request.get("id").cloned().unwrap_or(Value::Null);
            let refusal = RpcError::failed("State-changing methods over GET need an rpc-secret");
            return Some(Envelope::refused(id, refusal));
        }
        protocol::answer_request(&state, request).await
    };

    let answer = match params {
        Value::Array(batch) if method.is_empty() && id.is_null() => {
            if batch.is_empty() {
                return json_response(&Envelope::invalid_request(Value::Null));
            }
            let mut answers = Vec::with_capacity(batch.len());
            for request in batch {
                answers.extend(answer_one(request).await);
            }
            Answer::Batch(answers)
        }
        params => {
            let request = json!({ "jsonrpc": "2.0", "method": method, "params": params, "id": id });
            match answer_one(request).await {
                Some(answer) => Answer::One(answer),
                None => return text_response(StatusCode::NO_CONTENT, ""),
            }
        }
    };
    jsonp_response(&answer, callback)
}

fn decode_params(encoded: &str) -> Value {
    STANDARD
        .decode(encoded)
        .or_else(|_| URL_SAFE.decode(encoded))
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_else(|| json!([]))
}

fn typed_response(content_type: &'static str, body: impl Into<Bytes>) -> HttpResponse {
    let mut response = text_response(StatusCode::OK, body);
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    response
}

fn json_response(body: &impl Serialize) -> HttpResponse {
    typed_response("application/json-rpc", protocol::to_text(body))
}

fn jsonp_response(body: &Answer, callback: Option<String>) -> HttpResponse {
    let callback: String = callback
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '.')
        .collect();
    if callback.is_empty() {
        return json_response(body);
    }
    let body = protocol::to_text(body);
    typed_response("text/javascript", format!("{callback}({body});"))
}

fn is_local_app_origin(origin: &str) -> bool {
    let Ok(url) = url::Url::parse(origin) else {
        return false;
    };
    if url.host().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || !matches!(url.path(), "" | "/")
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return false;
    }
    match url.scheme() {
        "http" | "https" => url.host_str() == Some("tauri.localhost"),
        "chrome-extension"
        | "moz-extension"
        | "safari-web-extension"
        | "safari-extension"
        | "extension"
        | "ms-browser-extension"
        | "tauri"
        | "risuko"
        | "app" => true,
        _ => false,
    }
}

fn is_browser_request_blocked(headers: &HeaderMap) -> bool {
    if let Some(origin) = headers.get(header::ORIGIN) {
        return !origin.to_str().is_ok_and(is_origin_allowed_without_secret);
    }
    headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("cross-site"))
}

fn is_origin_allowed_without_secret(origin: &str) -> bool {
    let Some((scheme, rest)) = origin.trim().split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return scheme.eq_ignore_ascii_case("risuko");
    }
    let host = host_name(rest.split('/').next().unwrap_or(""));
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

// Refusing other names stops a website from reaching the server by rebinding its DNS
fn host_header_allowed(host_header: &str, bind_host: &str) -> bool {
    let name = host_name(host_header);
    if name.is_empty()
        || name.eq_ignore_ascii_case("localhost")
        || name.parse::<std::net::IpAddr>().is_ok()
    {
        return true;
    }
    let bound = host_name(bind_host);
    !bound.is_empty() && name.eq_ignore_ascii_case(bound)
}

fn host_name(host: &str) -> &str {
    let host = host.trim();
    if let Some(rest) = host.strip_prefix('[') {
        return rest.split(']').next().unwrap_or("");
    }
    host.rsplit_once(':').map_or(host, |(name, _)| name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_guard_allows_local_names_and_refuses_rebound_ones() {
        for (host, bind) in [
            ("localhost:6800", "127.0.0.1"),
            ("127.0.0.1", "127.0.0.1"),
            ("[::1]:6800", "127.0.0.1"),
            ("192.168.1.5:6800", "0.0.0.0"),
            ("", "127.0.0.1"),
            ("my-nas.local:6800", "my-nas.local"),
            ("MY-NAS.LOCAL", "my-nas.local"),
        ] {
            assert!(host_header_allowed(host, bind), "{host} on {bind}");
        }
        for (host, bind) in [
            ("evil.com", "127.0.0.1"),
            ("evil.com:6800", "127.0.0.1"),
            ("attacker.example.org", "0.0.0.0"),
            ("other.local", "my-nas.local"),
        ] {
            assert!(!host_header_allowed(host, bind), "{host} on {bind}");
        }
    }

    #[test]
    fn only_local_origins_pass_without_a_secret() {
        for origin in [
            "http://localhost:3000",
            "https://127.0.0.1",
            "http://[::1]:80",
            "risuko://app",
        ] {
            assert!(is_origin_allowed_without_secret(origin), "{origin}");
        }
        for origin in ["null", "https://evil.example", "file://", "localhost"] {
            assert!(!is_origin_allowed_without_secret(origin), "{origin}");
        }
        assert!(is_local_app_origin("chrome-extension://abc"));
        assert!(is_local_app_origin("https://tauri.localhost"));
        for origin in [
            "https://evil.example",
            "http://tauri.localhost.evil.example",
            "null",
        ] {
            assert!(!is_local_app_origin(origin), "{origin}");
        }
    }

    #[test]
    fn a_page_of_another_site_is_blocked_with_or_without_an_origin() {
        let headers = |name: &'static str, value: &'static str| {
            HeaderMap::from_iter([(
                header::HeaderName::from_static(name),
                HeaderValue::from_static(value),
            )])
        };
        assert!(is_browser_request_blocked(&headers(
            "origin",
            "https://evil.example"
        )));
        assert!(!is_browser_request_blocked(&headers(
            "origin",
            "http://localhost:1"
        )));
        assert!(is_browser_request_blocked(&headers(
            "sec-fetch-site",
            "cross-site"
        )));
        assert!(!is_browser_request_blocked(&headers(
            "sec-fetch-site",
            "same-origin"
        )));
        assert!(!is_browser_request_blocked(&HeaderMap::new()));
    }

    #[test]
    fn get_params_are_base64_in_either_alphabet() {
        let text = r#"["token:a+b/c==",{"k":">>>"}]"#;
        let expected: Value = serde_json::from_str(text).unwrap();
        assert_eq!(decode_params(&STANDARD.encode(text)), expected);
        assert_eq!(decode_params(&URL_SAFE.encode(text)), expected);
        assert_eq!(decode_params("!!!not-base64!!!"), json!([]));
    }
}
