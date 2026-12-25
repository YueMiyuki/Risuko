use base64::Engine as _;
use bytes::Bytes;
use http::{header, HeaderMap, HeaderValue, Method, Request, Response, StatusCode};
use http_body_util::{BodyExt, Full, Limited};
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper_util::rt::TokioIo;
use serde_json::{json, Map, Value};
use std::collections::HashMap;
use std::convert::Infallible;
use std::sync::Arc;
use tokio::sync::watch;

use super::events::EventBroadcaster;
use super::manager::{uri_kind, TaskManager, UriKind};
use super::options::EngineOptions;
use super::rpc_paths;
use super::task::TaskKind;
use super::ws::{ServerWebSocket, WsMessage};

const ENGINE_VERSION: &str = concat!("risuko-engine/", env!("CARGO_PKG_VERSION"));
const ARIA2NEXT_PRODUCT: &str = "aria2-next";
const ARIA2NEXT_VERSION: &str = "1.37.0";

const RPC_MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const ACCEPT_RETRY_PAUSE: std::time::Duration = std::time::Duration::from_millis(200);
const RPC_BLOCKED_OPTION_STEM: &str = "risukocompletionscript";
const RPC_BLOCKED_OPTION_NAMES: [&str; 6] = [
    "usenetprofiles",
    "uploadsinkid",
    "risukoseedinplace",
    "risukorpcuntrusted",
    "risukoresumed",
    "risukocookiemirrors",
];
pub const ALLOW_ORIGIN_ALL_KEY: &str = "rpc-allow-origin-all";
const WEBSITE_BLOCKED_METHODS: [&str; 16] = [
    "risuko.slskSearchStart",
    "risuko.slskSearchPoll",
    "risuko.slskSearchStop",
    "risuko.slskDownloadFiles",
    "risuko.slskSearch",
    "risuko.slskBrowse",
    "risuko.addSlsk",
    "risuko.slskDownloadFolder",
    "risuko.slskCancelUpload",
    "risuko.slskStatus",
    "risuko.shutdown",
    "risuko.forceShutdown",
    "risuko.setBtPeerBlocklist",
    "risuko.addRoutingRule",
    "risuko.updateRoutingRule",
    "risuko.removeRoutingRule",
];
const APP_ONLY_OPTIONS: [&str; 10] = [
    "slsk-enable",
    "slsk-server",
    "slsk-listen-port",
    "slsk-download-dir",
    "slsk-file-in-parent-folder",
    "slsk-username",
    "slsk-share-enable",
    "slsk-share-dirs",
    "slsk-upload-slots",
    "slsk-max-queued-per-user",
];
const RPC_SECRET_MASK: &str = "********";
const RPC_SECRET_OPTIONS: [&str; 7] = [
    "ftp-passwd",
    "sftp-passwd",
    "sftp-private-key",
    "sftp-private-key-passphrase",
    "pbh-rpc-secret",
    "rpc-secret",
    "cookie",
];
const NO_SECRET_BLOCKED_GLOBAL_OPTIONS: [&str; 15] = [
    "doh-enable",
    "doh-url",
    "doh-bootstrap",
    "doh-fallback",
    "proxy",
    "all-proxy",
    "http-proxy",
    "https-proxy",
    "ftp-proxy",
    "p2p-proxy",
    "p2p-udp-proxy",
    "no-proxy",
    "p2p-no-proxy",
    "p2p-udp-no-proxy",
    "ed2k-server",
];
const PBH_TASK_STATUS_FIELDS: &[&str] = &[
    "gid",
    "status",
    "totalLength",
    "completedLength",
    "uploadLength",
    "downloadSpeed",
    "uploadSpeed",
    "connections",
    "numSeeders",
    "seeder",
    "infoHash",
    "pieceLength",
    "numPieces",
    "bitfield",
    "errorCode",
    "errorMessage",
    "bittorrent",
];

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;

const PBH_METHODS: &[&str] = &[
    "risuko.getVersion",
    "risuko.tellActive",
    "risuko.tellWaiting",
    "risuko.tellStopped",
    "risuko.getPeers",
    "risuko.setBtPeerBlocklist",
    "risuko.getGlobalOption",
    "risuko.changeGlobalOption",
    "risuko.getGlobalStat",
    "system.listMethods",
];

const PBH_READABLE_OPTIONS: &[&str] = &[
    "max-download-limit",
    "max-upload-limit",
    "listen-port",
    "max-overall-upload-limit",
    "max-overall-download-limit",
];

const PBH_WRITABLE_OPTIONS: &[&str] = &[
    "max-overall-upload-limit",
    "max-overall-download-limit",
    "listen-port",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RpcCompatMode {
    Standard,
    Aria2Next,
}

pub struct RpcServer {
    host: String,
    port: u16,
    secret: String,
    session_id: String,
    manager: Arc<TaskManager>,
    events: EventBroadcaster,
    shutdown_tx: Option<watch::Sender<()>>,
    rpc_shutdown_tx: tokio::sync::mpsc::Sender<()>,
    compat: RpcCompatMode,
}

#[derive(Clone)]
struct RpcState {
    manager: Arc<TaskManager>,
    events: EventBroadcaster,
    secret: String,
    session_id: String,
    bind_host: String,
    allow_origin_all: bool,
    from_website: bool,
    rpc_shutdown_tx: tokio::sync::mpsc::Sender<()>,
    compat: RpcCompatMode,
}

pub fn is_loopback_host(host: &str) -> bool {
    let trimmed = host.trim();
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    trimmed
        .trim_matches(['[', ']'])
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.to_canonical().is_loopback())
}

impl RpcServer {
    pub fn new(
        host: String,
        port: u16,
        secret: String,
        manager: Arc<TaskManager>,
        events: EventBroadcaster,
        rpc_shutdown_tx: tokio::sync::mpsc::Sender<()>,
    ) -> Self {
        Self::new_with_compat(
            host,
            port,
            secret,
            manager,
            events,
            rpc_shutdown_tx,
            RpcCompatMode::Standard,
        )
    }

    pub fn new_with_compat(
        host: String,
        port: u16,
        secret: String,
        manager: Arc<TaskManager>,
        events: EventBroadcaster,
        rpc_shutdown_tx: tokio::sync::mpsc::Sender<()>,
        compat: RpcCompatMode,
    ) -> Self {
        let session_id = risuko_util::format_uuid_v4_simple(rand::random());

        Self {
            host,
            port,
            secret,
            session_id,
            manager,
            events,
            shutdown_tx: None,
            rpc_shutdown_tx,
            compat,
        }
    }

    pub async fn start(&mut self) -> Result<(), String> {
        if self.secret.trim().is_empty() && !is_loopback_host(&self.host) {
            return Err(
                "rpc-secret must be non-empty when rpc-host is not a loopback address".to_string(),
            );
        }

        let state = RpcState {
            manager: self.manager.clone(),
            events: self.events.clone(),
            secret: self.secret.clone(),
            session_id: self.session_id.clone(),
            bind_host: self.host.clone(),
            allow_origin_all: self.secret.is_empty()
                && self.compat == RpcCompatMode::Standard
                && self
                    .manager
                    .get_global_option()
                    .await
                    .get(ALLOW_ORIGIN_ALL_KEY)
                    .and_then(super::options::json_bool)
                    .unwrap_or(false),
            from_website: false,
            rpc_shutdown_tx: self.rpc_shutdown_tx.clone(),
            compat: self.compat,
        };

        let listener = tokio::net::TcpListener::bind((self.host.as_str(), self.port))
            .await
            .map_err(|e| {
                format!(
                    "Failed to resolve or bind RPC address {}:{}: {e}",
                    self.host, self.port
                )
            })?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("Failed to inspect bound RPC address: {e}"))?;
        if self.secret.trim().is_empty() && !addr.ip().to_canonical().is_loopback() {
            return Err(
                "rpc-secret must be non-empty when rpc-host is not a loopback address".to_string(),
            );
        }

        let (tx, mut rx) = watch::channel(());
        self.shutdown_tx = Some(tx);

        tracing::info!("RPC server listening on {}", addr);

        tokio::spawn(async move {
            loop {
                tokio::select! {
                    biased;
                    _ = rx.changed() => break,
                    accepted = listener.accept() => {
                        let (stream, peer) = match accepted {
                            Ok(accepted) => accepted,
                            Err(e) => {
                                // Out of file descriptors, accept fails again at once
                                tracing::debug!("RPC accept failed: {e}");
                                tokio::select! {
                                    _ = rx.changed() => break,
                                    _ = tokio::time::sleep(ACCEPT_RETRY_PAUSE) => continue,
                                }
                            }
                        };
                        let _ = stream.set_nodelay(true);
                        let loopback = peer.ip().to_canonical().is_loopback()
                            && stream.local_addr().is_ok_and(|a| a.ip().to_canonical().is_loopback());
                        let state = state.clone();
                        let mut stopped = rx.clone();
                        tokio::spawn(async move {
                            let io = TokioIo::new(stream);
                            let ws_stopped = stopped.clone();
                            let svc = service_fn(move |req: Request<Incoming>| {
                                let req = {
                                    let mut req = req;
                                    if req.headers().contains_key(header::UPGRADE) {
                                        req.extensions_mut().insert(ws_stopped.clone());
                                    }
                                    req
                                };
                                let state = state.clone();
                                async move { Ok::<_, Infallible>(handle_http_request(state, req, loopback).await) }
                            });
                            let conn = http1::Builder::new().serve_connection(io, svc);
                            let conn = conn.with_upgrades();
                            tokio::select! {
                                biased;
                                _ = stopped.changed() => {}
                                _ = conn => {}
                            }
                        });
                    }
                }
            }
        });

        Ok(())
    }

    pub fn stop(&mut self) {
        self.shutdown_tx = None;
    }
}

type HttpResponse = Response<Full<Bytes>>;

fn text_response(status: StatusCode, body: impl Into<Bytes>) -> HttpResponse {
    let mut resp = Response::new(Full::new(body.into()));
    *resp.status_mut() = status;
    resp
}

fn apply_cors_headers(
    resp: &mut HttpResponse,
    state: &RpcState,
    allowed_origin: Option<HeaderValue>,
) {
    let allow_origin = if state.secret.is_empty() {
        allowed_origin
    } else {
        Some(HeaderValue::from_static("*"))
    };
    let headers = resp.headers_mut();
    if let Some(val) = allow_origin {
        headers.insert(header::ACCESS_CONTROL_ALLOW_ORIGIN, val);
    }
    if state.secret.is_empty() {
        headers.insert(header::VARY, HeaderValue::from_static("origin"));
    }
}

async fn handle_http_request(
    mut state: RpcState,
    req: Request<Incoming>,
    loopback: bool,
) -> HttpResponse {
    let headers = req.headers();
    if let Some(host) = headers.get(header::HOST) {
        if !host
            .to_str()
            .is_ok_and(|h| host_header_allowed(h, &state.bind_host))
        {
            return text_response(StatusCode::FORBIDDEN, "Forbidden: invalid Host header");
        }
    }
    if state.secret.is_empty() && !loopback {
        return text_response(
            StatusCode::FORBIDDEN,
            "Forbidden: RPC requires a loopback connection or a secret",
        );
    }
    let origin = headers.get(header::ORIGIN);
    state.from_website = state.secret.is_empty()
        && !origin
            .and_then(|v| v.to_str().ok())
            .is_some_and(local_app_origin)
        && browser_request_blocked(headers);
    let blocked = state.from_website && !state.allow_origin_all;
    let allowed_origin = origin.filter(|_| !blocked).cloned();

    if req.method() == Method::OPTIONS {
        let mut resp = text_response(StatusCode::OK, Bytes::new());
        let req_headers = req
            .headers()
            .get(header::ACCESS_CONTROL_REQUEST_HEADERS)
            .cloned()
            .unwrap_or_else(|| HeaderValue::from_static("*"));
        let headers = resp.headers_mut();
        headers.insert(
            header::ACCESS_CONTROL_ALLOW_METHODS,
            HeaderValue::from_static("GET, POST, OPTIONS"),
        );
        headers.insert(header::ACCESS_CONTROL_ALLOW_HEADERS, req_headers);
        headers.insert(
            header::ACCESS_CONTROL_MAX_AGE,
            HeaderValue::from_static("1728000"),
        );
        apply_cors_headers(&mut resp, &state, allowed_origin);
        return resp;
    }

    let mut resp = if blocked {
        tracing::warn!("Rejected cross-origin browser request to the RPC server without a secret");
        text_response(
            StatusCode::FORBIDDEN,
            "Forbidden: cross-origin requests need an rpc-secret",
        )
    } else {
        route_http_request(state.clone(), req).await
    };

    apply_cors_headers(&mut resp, &state, allowed_origin);
    resp
}

async fn route_http_request(state: RpcState, req: Request<Incoming>) -> HttpResponse {
    let path = req.uri().path();
    let method = req.method().clone();
    match (path, method) {
        ("/jsonrpc", Method::POST) => handle_http_post(state, req).await,
        ("/jsonrpc", Method::GET) => handle_http_get_or_ws(state, req).await,
        ("/", Method::POST) if matches!(state.compat, RpcCompatMode::Aria2Next) => {
            handle_http_post(state, req).await
        }
        ("/jsonrpc", _) => text_response(StatusCode::METHOD_NOT_ALLOWED, ""),
        ("/", _) if matches!(state.compat, RpcCompatMode::Aria2Next) => {
            text_response(StatusCode::METHOD_NOT_ALLOWED, "")
        }
        _ => text_response(StatusCode::NOT_FOUND, ""),
    }
}

fn local_app_origin(origin: &str) -> bool {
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

fn browser_request_blocked(headers: &HeaderMap) -> bool {
    if let Some(origin) = headers.get(header::ORIGIN) {
        return !origin.to_str().is_ok_and(origin_allowed_without_secret);
    }
    headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v.eq_ignore_ascii_case("cross-site"))
}

fn origin_allowed_without_secret(origin: &str) -> bool {
    let origin = origin.trim();
    if origin.eq_ignore_ascii_case("null") {
        return false;
    }
    let Some((scheme, rest)) = origin.split_once("://") else {
        return false;
    };
    if !scheme.eq_ignore_ascii_case("http") && !scheme.eq_ignore_ascii_case("https") {
        return scheme.eq_ignore_ascii_case("risuko");
    }
    let authority = rest.split('/').next().unwrap_or("");
    let host = host_hostname(authority);
    host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
}

fn method_is_read_only(method: &str) -> bool {
    matches!(
        normalize_method(method).as_ref(),
        "risuko.tellStatus"
            | "risuko.tellActive"
            | "risuko.tellWaiting"
            | "risuko.tellStopped"
            | "risuko.getGlobalStat"
            | "risuko.getVersion"
            | "risuko.getSessionInfo"
            | "risuko.getUris"
            | "risuko.getFiles"
            | "risuko.getServers"
            | "risuko.getPeers"
            | "risuko.getOption"
            | "risuko.getGlobalOption"
            | "risuko.slskStatus"
            | "risuko.listRoutingRules"
            | "risuko.resolveRouting"
            | "system.listMethods"
            | "system.listNotifications"
    )
}

fn request_is_read_only(request: &Value) -> bool {
    let Some(method) = request.get("method").and_then(Value::as_str) else {
        return true;
    };
    if method == "system.multicall" {
        let Some(params) = request.get("params").and_then(Value::as_array) else {
            return true;
        };
        return multicall_methods_slice(params).iter().all(|call| {
            call.get("methodName")
                .and_then(Value::as_str)
                .is_some_and(method_is_read_only)
        });
    }
    method_is_read_only(method)
}

fn host_header_allowed(host_header: &str, bind_host: &str) -> bool {
    let hostname = host_hostname(host_header);
    if hostname.is_empty() || hostname.eq_ignore_ascii_case("localhost") {
        return true;
    }
    if hostname.parse::<std::net::IpAddr>().is_ok() {
        return true;
    }
    let bind_hostname = host_hostname(bind_host);
    !bind_hostname.is_empty() && hostname.eq_ignore_ascii_case(bind_hostname)
}

fn host_hostname(host_header: &str) -> &str {
    let h = host_header.trim();
    if let Some(rest) = h.strip_prefix('[') {
        return rest.split(']').next().unwrap_or("");
    }
    h.rsplit_once(':').map(|(name, _)| name).unwrap_or(h)
}

async fn handle_rpc_value(state: &RpcState, parsed: Value) -> Option<Value> {
    match parsed {
        Value::Array(batch) if batch.is_empty() => {
            Some(rpc_error(Value::Null, INVALID_REQUEST, "Invalid Request"))
        }
        Value::Array(batch) => {
            let mut results = Vec::with_capacity(batch.len());
            for item in batch {
                if let Some(r) = process_single_request(state, item).await {
                    results.push(r);
                }
            }
            (!results.is_empty()).then_some(Value::Array(results))
        }
        Value::Object(_) => process_single_request(state, parsed).await,
        _ => Some(rpc_error(Value::Null, INVALID_REQUEST, "Invalid Request")),
    }
}

async fn handle_http_post(state: RpcState, req: Request<Incoming>) -> HttpResponse {
    let body_bytes = match Limited::new(req.into_body(), RPC_MAX_BODY_BYTES)
        .collect()
        .await
    {
        Ok(collected) => collected.to_bytes(),
        Err(_) => {
            return text_response(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Request body exceeds maximum allowed size",
            );
        }
    };
    let parsed = match serde_json::from_slice::<Value>(&body_bytes) {
        Ok(v) => v,
        Err(_) => {
            let err = rpc_error(Value::Null, PARSE_ERROR, "Parse error");
            return json_rpc_response(err);
        }
    };

    match handle_rpc_value(&state, parsed).await {
        Some(resp) => json_rpc_response(resp),
        None => text_response(StatusCode::NO_CONTENT, ""),
    }
}

async fn handle_http_get_or_ws(state: RpcState, req: Request<Incoming>) -> HttpResponse {
    let is_upgrade = req
        .headers()
        .get(header::UPGRADE)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.eq_ignore_ascii_case("websocket"))
        .unwrap_or(false);

    if is_upgrade {
        use sha1::{Digest, Sha1};
        let Some(ws_key) = req
            .headers()
            .get(header::SEC_WEBSOCKET_KEY)
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|k| !k.is_empty())
        else {
            return text_response(StatusCode::BAD_REQUEST, "Missing Sec-WebSocket-Key");
        };
        let mut sha = Sha1::new();
        sha.update(ws_key.as_bytes());
        sha.update(b"258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
        let accept = base64::engine::general_purpose::STANDARD.encode(sha.finalize());
        let Ok(accept_val) = HeaderValue::from_str(&accept) else {
            return text_response(StatusCode::INTERNAL_SERVER_ERROR, "");
        };
        let mut req = req;
        let Some(mut stopped) = req.extensions_mut().remove::<watch::Receiver<()>>() else {
            return text_response(StatusCode::INTERNAL_SERVER_ERROR, "");
        };
        let upgrade_fut = hyper::upgrade::on(req);
        tokio::spawn(async move {
            if let Ok(upgraded) = upgrade_fut.await {
                let ws = ServerWebSocket::new(TokioIo::new(upgraded));
                tokio::select! {
                    biased;
                    _ = stopped.changed() => {}
                    _ = handle_ws_connection(state, ws) => {}
                }
            }
        });
        let mut resp = text_response(StatusCode::SWITCHING_PROTOCOLS, Bytes::new());
        let headers = resp.headers_mut();
        headers.insert(header::UPGRADE, HeaderValue::from_static("websocket"));
        headers.insert(header::CONNECTION, HeaderValue::from_static("Upgrade"));
        headers.insert(header::SEC_WEBSOCKET_ACCEPT, accept_val);
        return resp;
    }

    let query_str = req.uri().query().unwrap_or("");
    let params: HashMap<String, String> = url::form_urlencoded::parse(query_str.as_bytes())
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();

    handle_get_query(state, params).await
}

async fn handle_get_query(state: RpcState, params: HashMap<String, String>) -> HttpResponse {
    let method = params.get("method").map(|s| s.as_str()).unwrap_or("");
    let id = params
        .get("id")
        .map(|s| Value::String(s.clone()))
        .unwrap_or(Value::Null);
    let callback = params
        .get("jsoncallback")
        .filter(|_| !state.secret.is_empty())
        .cloned();
    let guard_get = state.secret.is_empty();

    let rpc_params = if let Some(encoded) = params.get("params") {
        decode_get_params(encoded)
    } else {
        Value::Array(Vec::new())
    };

    if method.is_empty() && id == Value::Null {
        if let Value::Array(batch) = rpc_params {
            if batch.is_empty() {
                return json_rpc_response(rpc_error(
                    Value::Null,
                    INVALID_REQUEST,
                    "Invalid Request",
                ));
            }
            let mut results = Vec::with_capacity(batch.len());
            for item in batch {
                if guard_get && !request_is_read_only(&item) {
                    results.push(get_forbidden_error(item.get("id").cloned()));
                    continue;
                }
                if let Some(r) = process_single_request(&state, item).await {
                    results.push(r);
                }
            }
            return maybe_jsonp(Value::Array(results), callback);
        }
    }

    let request = json!({
        "jsonrpc": "2.0",
        "method": method,
        "params": rpc_params,
        "id": id,
    });

    if guard_get && !request_is_read_only(&request) {
        return json_rpc_response(get_forbidden_error(Some(id)));
    }

    let response = match process_single_request(&state, request).await {
        Some(r) => r,
        None => Value::Null,
    };

    maybe_jsonp(response, callback)
}

fn get_forbidden_error(id: Option<Value>) -> Value {
    rpc_error(
        id.unwrap_or(Value::Null),
        1,
        "State-changing methods over GET need an rpc-secret",
    )
}

fn decode_get_params(encoded: &str) -> Value {
    use base64::engine::general_purpose::{STANDARD, URL_SAFE};
    let bytes = STANDARD
        .decode(encoded)
        .or_else(|_| URL_SAFE.decode(encoded));
    match bytes {
        Ok(bytes) => match String::from_utf8(bytes) {
            Ok(s) => serde_json::from_str::<Value>(&s).unwrap_or(Value::Array(Vec::new())),
            Err(_) => Value::Array(Vec::new()),
        },
        Err(_) => Value::Array(Vec::new()),
    }
}

fn json_rpc_response(body: Value) -> HttpResponse {
    let json_str = serde_json::to_string(&body).unwrap_or_default();
    let mut resp = text_response(StatusCode::OK, json_str);
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json-rpc"),
    );
    resp
}

fn maybe_jsonp(body: Value, callback: Option<String>) -> HttpResponse {
    let safe_cb: String = callback
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '.')
        .collect();
    if safe_cb.is_empty() {
        return json_rpc_response(body);
    }
    let json_str = serde_json::to_string(&body).unwrap_or_default();
    let mut resp = text_response(StatusCode::OK, format!("{safe_cb}({json_str});"));
    resp.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/javascript"),
    );
    resp
}

fn uses_aria2_namespace(request: &Value) -> bool {
    match request {
        Value::Array(batch) => batch.iter().any(uses_aria2_namespace),
        _ => request
            .get("method")
            .and_then(Value::as_str)
            .is_some_and(|method| method.starts_with("aria2.")),
    }
}

type WsStream = ServerWebSocket<TokioIo<hyper::upgrade::Upgraded>>;

async fn ws_send_json(socket: &mut WsStream, value: &Value) -> bool {
    let text = serde_json::to_string(value).unwrap_or_default();
    socket.send_text(&text).await.is_ok()
}

fn request_passes_auth(secret: &str, value: &Value) -> bool {
    if secret.is_empty() {
        return true;
    }
    match value {
        Value::Array(batch) => batch.iter().any(|item| request_passes_auth(secret, item)),
        Value::Object(obj) => {
            let method = obj.get("method").and_then(Value::as_str).unwrap_or("");
            let params = obj
                .get("params")
                .and_then(Value::as_array)
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            if method == "system.multicall" {
                multicall_methods_slice(params).iter().any(|call| {
                    call.get("params")
                        .and_then(Value::as_array)
                        .and_then(|arr| arr.first())
                        .and_then(Value::as_str)
                        .and_then(|s| s.strip_prefix("token:"))
                        .is_some_and(|tok| secret_eq(tok, secret))
                })
            } else {
                params
                    .first()
                    .and_then(Value::as_str)
                    .and_then(|s| s.strip_prefix("token:"))
                    .is_some_and(|tok| secret_eq(tok, secret))
            }
        }
        _ => false,
    }
}

async fn handle_ws_connection(state: RpcState, mut socket: WsStream) {
    let mut event_rx = state.events.subscribe();
    let mut aria2_namespace = matches!(state.compat, RpcCompatMode::Aria2Next);
    let mut ws_authenticated = state.secret.is_empty();

    loop {
        tokio::select! {
            msg = socket.next_message() => {
                match msg {
                    Some(Ok(WsMessage::Text(text))) => {
                        let response = match serde_json::from_str::<Value>(&text) {
                            Ok(parsed) => {
                                aria2_namespace = aria2_namespace || uses_aria2_namespace(&parsed);
                                if !ws_authenticated && request_passes_auth(&state.secret, &parsed) {
                                    ws_authenticated = true;
                                }
                                handle_rpc_value(&state, parsed).await
                            }
                            Err(_) => Some(rpc_error(Value::Null, PARSE_ERROR, "Parse error")),
                        };
                        if let Some(response) = response {
                            if !ws_send_json(&mut socket, &response).await {
                                break;
                            }
                        }
                    }
                    Some(Ok(WsMessage::Ping(payload))) => {
                        if socket.send_pong(&payload).await.is_err() {
                            break;
                        }
                    }
                    Some(Ok(WsMessage::Close(_))) | Some(Err(_)) | None => break,
                    _ => {}
                }
            }
            event = event_rx.recv() => {
                match event {
                    Ok(event) if ws_authenticated => {
                        if let Some(notification) = event.to_notification(aria2_namespace) {
                            if !ws_send_json(&mut socket, &notification).await {
                                break;
                            }
                        }
                    }
                    Ok(_) => {}
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        tracing::warn!("WebSocket client lagged, dropped {n} event(s)");
                    }
                    Err(_) => break,
                }
            }
        }
    }
}

async fn process_single_request(state: &RpcState, mut request: Value) -> Option<Value> {
    let id = request.get_mut("id").map(Value::take);
    let params = request.get_mut("params").map(Value::take);

    let method = match request.get("method").and_then(|v| v.as_str()) {
        Some(m) if !m.is_empty() => m,
        _ => {
            return Some(rpc_error(
                id.unwrap_or(Value::Null),
                INVALID_REQUEST,
                "Invalid Request",
            ));
        }
    };

    let params = params.unwrap_or(Value::Array(Vec::new()));

    let params_vec = match params {
        Value::Array(v) => v,
        Value::Object(_) => {
            return Some(rpc_error(
                id.unwrap_or(Value::Null),
                INVALID_PARAMS,
                "Named params not supported",
            ));
        }
        _ => vec![params],
    };

    // system.multicall skips outer auth, nested calls are authed individually
    let (authed_params, auth_ok) = if method == "system.multicall" {
        (params_vec, true)
    } else {
        check_auth(&state.secret, params_vec)
    };
    if !auth_ok {
        return Some(rpc_error(id.unwrap_or(Value::Null), 1, "Unauthorized"));
    }

    let normalized = normalize_method(method);

    let result = dispatch_method(state, &normalized, authed_params).await;

    let id = match id {
        Some(v) => v,
        None => return None,
    };

    Some(match result {
        Ok(value) => rpc_result(id, value),
        Err(RpcError { code, message }) => rpc_error(id, code, &message),
    })
}

fn check_auth(secret: &str, mut params: Vec<Value>) -> (Vec<Value>, bool) {
    if secret.is_empty() {
        if let Some(first) = params.first() {
            if let Some(s) = first.as_str() {
                if s.starts_with("token:") {
                    params.remove(0);
                }
            }
        }
        return (params, true);
    }

    if let Some(first) = params.first() {
        if let Some(token_str) = first.as_str() {
            if let Some(provided) = token_str.strip_prefix("token:") {
                if secret_eq(provided, secret) {
                    params.remove(0);
                    return (params, true);
                }
            }
        }
    }
    (params, false)
}

fn secret_eq(provided: &str, secret: &str) -> bool {
    use sha2::{Digest, Sha256};
    let a = Sha256::digest(provided.as_bytes());
    let b = Sha256::digest(secret.as_bytes());
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn normalize_method(method: &str) -> std::borrow::Cow<'_, str> {
    if let Some(suffix) = method.strip_prefix("aria2.") {
        std::borrow::Cow::Owned(format!("risuko.{suffix}"))
    } else {
        std::borrow::Cow::Borrowed(method)
    }
}

fn multicall_methods_index(params: &[Value]) -> Option<usize> {
    if params.first().is_some_and(Value::is_array) {
        return Some(0);
    }
    if params
        .first()
        .and_then(Value::as_str)
        .is_some_and(|s| s.starts_with("token:"))
        && params.get(1).is_some_and(Value::is_array)
    {
        return Some(1);
    }
    None
}

fn multicall_methods_slice(params: &[Value]) -> &[Value] {
    multicall_methods_index(params)
        .and_then(|idx| params.get(idx))
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[])
}

#[cfg(test)]
fn extract_multicall_methods(params: &[Value]) -> Vec<Value> {
    multicall_methods_slice(params).to_vec()
}

fn take_multicall_methods(mut params: Vec<Value>) -> Vec<Value> {
    let Some(idx) = multicall_methods_index(&params) else {
        return Vec::new();
    };
    match params.swap_remove(idx) {
        Value::Array(methods) => methods,
        _ => Vec::new(),
    }
}

#[derive(Debug)]
struct RpcError {
    code: i64,
    message: String,
}

impl From<String> for RpcError {
    fn from(message: String) -> Self {
        Self { code: 1, message }
    }
}

fn task_options(params: &[Value], index: usize) -> Map<String, Value> {
    let mut options = params
        .get(index)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    strip_blocked_options(&mut options);
    drop_masked_secrets(&mut options);
    options
}

fn is_blocked_option(key: &str) -> bool {
    if !key.is_ascii() {
        return true;
    }
    let folded: String = key
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect();
    folded.starts_with(RPC_BLOCKED_OPTION_STEM)
        || RPC_BLOCKED_OPTION_NAMES.contains(&folded.as_str())
}

fn strip_blocked_options(options: &mut Map<String, Value>) {
    options.retain(|key, _| !is_blocked_option(key));
}

fn redact_url_credentials(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Ok(mut parsed) = url::Url::parse(trimmed) {
        if !parsed.username().is_empty() || parsed.password().is_some() {
            let _ = parsed.set_username("");
            let _ = parsed.set_password(None);
            return parsed.to_string();
        }
        return raw.to_string();
    }
    let scheme_end = trimmed.find("://").map(|i| i + 3).unwrap_or(0);
    let rest = &trimmed[scheme_end..];
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let authority = &rest[..authority_end];
    match authority.rfind('@') {
        Some(at) => format!("{}{}", &trimmed[..scheme_end], &rest[at + 1..]),
        None => raw.to_string(),
    }
}

fn redact_header_line(line: &str) -> String {
    let Some((name, _)) = line.split_once(':') else {
        return line.to_string();
    };
    let lower = name.trim().to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "authorization" | "proxy-authorization" | "cookie"
    ) {
        format!("{}: {}", name.trim(), RPC_SECRET_MASK)
    } else {
        line.to_string()
    }
}

fn redact_header_value(value: &mut Value) {
    match value {
        Value::String(s) => {
            let redacted = s
                .lines()
                .map(redact_header_line)
                .collect::<Vec<_>>()
                .join("\n");
            *s = redacted;
        }
        Value::Array(items) => {
            for item in items {
                if let Value::String(s) = item {
                    *s = redact_header_line(s);
                }
            }
        }
        _ => {}
    }
}

fn redact_proxy_value(value: &mut Value) {
    match value {
        Value::String(s) => {
            if !s.trim().is_empty() {
                *s = redact_url_credentials(s);
            }
        }
        Value::Object(map) => {
            for (k, v) in map.iter_mut() {
                if k.eq_ignore_ascii_case("server")
                    || k.to_ascii_lowercase().contains("proxy")
                    || v.is_object()
                {
                    redact_proxy_value(v);
                }
            }
        }
        _ => {}
    }
}

fn mask_secret_options(mut options: Value) -> Value {
    if let Value::Object(map) = &mut options {
        for key in RPC_SECRET_OPTIONS {
            let Some(value) = map.get_mut(key) else {
                continue;
            };
            let secret = match value {
                Value::String(text) if key == "sftp-private-key" => {
                    super::ftp::is_pasted_private_key(text)
                }
                Value::String(text) => !text.is_empty(),
                _ => true,
            };
            if secret {
                *value = Value::String(RPC_SECRET_MASK.into());
            }
        }
        if let Some(header) = map.get_mut("header") {
            redact_header_value(header);
        }
        for (key, value) in map.iter_mut() {
            let lower = key.to_ascii_lowercase();
            if lower == "proxy" || lower.ends_with("-proxy") {
                redact_proxy_value(value);
            }
        }
    }
    options
}

fn redact_uri_entry(entry: &mut Value) {
    if let Value::String(s) = entry {
        *s = redact_url_credentials(s);
        return;
    }
    for key in ["uri", "currentUri"] {
        if let Some(cleaned) = entry
            .get(key)
            .and_then(Value::as_str)
            .map(redact_url_credentials)
        {
            if let Some(slot) = entry.get_mut(key) {
                *slot = Value::String(cleaned);
            }
        }
    }
}

fn redact_file_path(map: &mut Map<String, Value>) {
    if let Some(raw) = map.get("path").and_then(Value::as_str) {
        if let Ok(mut parsed) = url::Url::parse(raw.trim()) {
            if !parsed.username().is_empty() || parsed.password().is_some() {
                let _ = parsed.set_username("");
                let _ = parsed.set_password(None);
                map.insert("path".to_string(), Value::String(parsed.to_string()));
            }
        }
    }
}

fn redact_task_value(mut value: Value) -> Value {
    match &mut value {
        Value::Array(items) => {
            for item in items.iter_mut() {
                let taken = std::mem::replace(item, Value::Null);
                *item = redact_task_value(taken);
            }
        }
        Value::Object(map) => {
            if let Some(Value::Array(files)) = map.get_mut("files") {
                for file in files.iter_mut() {
                    if let Some(file_map) = file.as_object_mut() {
                        redact_file_path(file_map);
                        if let Some(Value::Array(uris)) = file_map.get_mut("uris") {
                            for u in uris.iter_mut() {
                                redact_uri_entry(u);
                            }
                        }
                    }
                }
            }
            if let Some(Value::Array(uris)) = map.get_mut("uris") {
                for u in uris.iter_mut() {
                    redact_uri_entry(u);
                }
            }
            if let Some(Value::Array(servers)) = map.get_mut("servers") {
                for s in servers.iter_mut() {
                    redact_uri_entry(s);
                }
            }
            redact_file_path(map);
            if map.contains_key("uri") || map.contains_key("currentUri") {
                redact_uri_entry(&mut value);
            }
        }
        _ => {}
    }
    value
}

fn filter_pbh_tasks(value: Value) -> Value {
    let Value::Array(items) = value else {
        return value;
    };
    Value::Array(
        items
            .into_iter()
            .map(|item| match item {
                Value::Object(mut map) => {
                    map.retain(|k, _| PBH_TASK_STATUS_FIELDS.contains(&k.as_str()));
                    if let Some(Value::Object(bt)) = map.get_mut("bittorrent") {
                        bt.retain(|k, _| k == "info");
                        if let Some(Value::Object(info)) = bt.get_mut("info") {
                            info.retain(|k, _| k == "name");
                        }
                    }
                    Value::Object(map)
                }
                other => other,
            })
            .collect(),
    )
}

fn validate_rpc_network_options(
    opts: &Map<String, Value>,
    secret_empty: bool,
    allow_any_dir: bool,
) -> Result<(), RpcError> {
    if opts.contains_key(ALLOW_ORIGIN_ALL_KEY) {
        return Err(invalid_params(format!(
            "{ALLOW_ORIGIN_ALL_KEY} can only be changed in the app's settings or the settings file, not over RPC"
        )));
    }
    if secret_empty {
        if let Some(key) = opts
            .keys()
            .find(|key| NO_SECRET_BLOCKED_GLOBAL_OPTIONS.contains(&key.as_str()))
        {
            return Err(invalid_params(format!(
                "Changing {key} over RPC requires rpc-secret to be configured"
            )));
        }
    }
    if allow_any_dir {
        return Ok(());
    }
    if let Some(val) = opts.get("doh-url") {
        let raw = val
            .as_str()
            .ok_or_else(|| invalid_params("doh-url must be a string".into()))?
            .trim();
        if !raw.is_empty() {
            let parsed = url::Url::parse(raw)
                .map_err(|e| invalid_params(format!("Invalid doh-url: {e}")))?;
            if parsed.scheme() != "https" || !risuko_bt::webseed::is_allowed_webseed_url(&parsed) {
                return Err(invalid_params(
                    "doh-url must be a public https:// endpoint".into(),
                ));
            }
        }
    }
    if let Some(val) = opts.get("doh-bootstrap") {
        let raw = val
            .as_str()
            .ok_or_else(|| invalid_params("doh-bootstrap must be a string".into()))?
            .trim();
        for entry in raw
            .split([',', ' ', '\t', '\r', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let ip: std::net::IpAddr = entry
                .parse()
                .map_err(|_| invalid_params(format!("Invalid doh-bootstrap IP entry: {entry}")))?;
            if !risuko_bt::webseed::is_allowed_destination(ip) {
                return Err(invalid_params(format!(
                    "doh-bootstrap entry must be a public IP: {entry}"
                )));
            }
        }
    }
    if let Some(val) = opts.get("ed2k-server") {
        let raw = val
            .as_str()
            .ok_or_else(|| invalid_params("ed2k-server must be a string".into()))?
            .trim();
        for entry in raw
            .split([',', '\r', '\n'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let probe = format!("http://{entry}");
            let parsed = url::Url::parse(&probe)
                .map_err(|_| invalid_params(format!("Invalid ed2k-server entry: {entry}")))?;
            if !risuko_bt::webseed::is_allowed_webseed_url(&parsed) {
                return Err(invalid_params(format!(
                    "ed2k-server entry must be a public host: {entry}"
                )));
            }
        }
    }
    Ok(())
}

// "Let RPC clients use any local path" trusts local apps, never websites
fn caller_may_use_any_dir(state: &RpcState, options: &EngineOptions) -> bool {
    !state.from_website && rpc_paths::allows_any_dir(options)
}

async fn stamp_rpc_untrusted(state: &RpcState, options: &mut Map<String, Value>) {
    let current = current_options(state).await;
    if !caller_may_use_any_dir(state, &current) {
        options.insert("risuko-rpc-untrusted".into(), Value::Bool(true));
    }
}

fn drop_masked_secrets(options: &mut Map<String, Value>) {
    options.retain(|key, value| {
        !(RPC_SECRET_OPTIONS.contains(&key.as_str()) && value.as_str() == Some(RPC_SECRET_MASK))
    });
}

fn invalid_params(message: String) -> RpcError {
    RpcError {
        code: INVALID_PARAMS,
        message,
    }
}

async fn current_options(state: &RpcState) -> EngineOptions {
    let global = match state.manager.get_global_option().await {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    EngineOptions { global }
}

// a saved login is the user's to hand out, never an RPC client's
fn refuse_saved_login(options: &Map<String, Value>) -> Result<(), RpcError> {
    if let Some(key) = options
        .keys()
        .find(|key| key.starts_with("slsk-") || APP_ONLY_OPTIONS.contains(&key.as_str()))
    {
        return Err(invalid_params(format!(
            "{key} can only be changed from the app"
        )));
    }
    match options.contains_key(super::saved_login::OPTION) {
        true => Err(invalid_params(format!(
            "{} can only be set from the app",
            super::saved_login::OPTION
        ))),
        false => Ok(()),
    }
}

async fn check_save_options(
    state: &RpcState,
    options: &Map<String, Value>,
) -> Result<(), RpcError> {
    refuse_saved_login(options)?;
    let names_a_path = ["dir", "out"]
        .into_iter()
        .chain(rpc_paths::FILE_OPTIONS)
        .any(|key| options.contains_key(key));
    let current = current_options(state).await;
    let allow_any_dir = caller_may_use_any_dir(state, &current);
    validate_rpc_network_options(options, state.secret.is_empty(), allow_any_dir)?;
    if !names_a_path || allow_any_dir {
        return Ok(());
    }
    rpc_paths::check_file_options(options).map_err(invalid_params)?;
    rpc_paths::check_task_options(options, &rpc_paths::allowed_roots(&current))
        .map_err(invalid_params)
}

async fn check_task_patch(
    state: &RpcState,
    patch: &crate::engine::task::TaskPatch,
) -> Result<(), RpcError> {
    let mut fields = Map::new();
    if let Some(dir) = &patch.dir {
        fields.insert("dir".into(), Value::String(dir.clone()));
    }
    if let Some(out) = &patch.out {
        fields.insert("out".into(), Value::String(out.clone()));
    }
    check_save_options(state, &fields).await?;
    match &patch.options {
        Some(options) => check_save_options(state, options).await,
        None => Ok(()),
    }
}

async fn check_routing_rule(
    state: &RpcState,
    rule: &super::routing::TaskRoutingRule,
) -> Result<(), RpcError> {
    let current = current_options(state).await;
    if caller_may_use_any_dir(state, &current) {
        return Ok(());
    }
    rpc_paths::check_save_dir(&rule.dir, &rpc_paths::download_roots(&current))
        .map_err(invalid_params)
}

async fn stored_routing_rule(
    state: &RpcState,
    id: &str,
) -> Option<super::routing::TaskRoutingRule> {
    let rules = state.manager.list_routing_rules().await;
    rules.into_iter().find(|stored| stored.id == id)
}

fn decode_base64(data: &str) -> Result<Vec<u8>, RpcError> {
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|e| RpcError::from(format!("Invalid base64: {e}")))
}

// json! would deep copy the result, which can be very large
fn rpc_result(id: Value, result: Value) -> Value {
    let mut envelope = Map::with_capacity(3);
    envelope.insert("jsonrpc".to_string(), Value::String("2.0".to_string()));
    envelope.insert("id".to_string(), id);
    envelope.insert("result".to_string(), result);
    Value::Object(envelope)
}

fn rpc_error(id: Value, code: i64, message: &str) -> Value {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "error": {
            "code": code,
            "message": message,
        }
    })
}

fn dispatch_method<'a>(
    state: &'a RpcState,
    method: &'a str,
    params: Vec<Value>,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = Result<Value, RpcError>> + Send + 'a>> {
    Box::pin(async move {
        if state.compat == RpcCompatMode::Aria2Next && !PBH_METHODS.contains(&method) {
            return Err(RpcError {
                code: METHOD_NOT_FOUND,
                message: format!("Method not available on this listener: {method}"),
            });
        }
        if state.from_website && WEBSITE_BLOCKED_METHODS.contains(&method) {
            return Err(RpcError {
                code: 1,
                message: format!("Calling {method} from a website needs an rpc-secret"),
            });
        }

        match method {
            "risuko.addUri" => {
                let uris = params
                    .first()
                    .and_then(|v| v.as_array())
                    .map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(|s| s.to_string()))
                            .collect::<Vec<_>>()
                    })
                    .unwrap_or_default();

                if uris.is_empty() {
                    return Err("URI required".to_string().into());
                }

                let mut options = task_options(&params, 1);
                check_save_options(state, &options).await?;
                stamp_rpc_untrusted(state, &mut options).await;

                let manager = &state.manager;
                let gid = if uris.len() == 1 {
                    match uri_kind(&uris[0], &options) {
                        UriKind::Http | UriKind::Magnet => {
                            manager.add_http_task(uris, options).await?
                        }
                        UriKind::M3u8 => manager.add_m3u8_task(&uris[0], options).await?,
                        UriKind::Ed2k => manager.add_ed2k_task(&uris[0], options).await?,
                        UriKind::Ftp => manager.add_ftp_task(&uris[0], options).await?,
                        UriKind::Media => {
                            if !super::media::is_http_media_url(&uris[0]) {
                                return Err(invalid_params(
                                    "Media URL must use http or https".to_string(),
                                ));
                            }
                            manager.add_media_task(&uris[0], options).await?
                        }
                        UriKind::LegacyP2p(TaskKind::Slsk) if !state.from_website => {
                            risuko_slsk::parse_slsk_uri(&uris[0])
                                .map_err(|e| invalid_params(e.to_string()))?;
                            manager
                                .add_legacy_p2p_task(TaskKind::Slsk, &uris[0], options)
                                .await?
                        }
                        UriKind::LegacyP2p(_) => {
                            return Err("This kind of link cannot be added over RPC"
                                .to_string()
                                .into());
                        }
                    }
                } else if uris
                    .iter()
                    .all(|uri| uri_kind(uri, &options) == UriKind::Http)
                {
                    manager.add_http_task(uris, options).await?
                } else {
                    return Err("Several addresses in one addUri call are mirrors of one file and must all be http or https".to_string().into());
                };
                Ok(Value::String(gid))
            }

            "risuko.addMedia" => {
                let uri = params
                    .first()
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| RpcError::from("Media URL required".to_string()))?
                    .trim();

                if uri.is_empty() {
                    return Err(RpcError::from("Media URL required".to_string()));
                }

                let mut options = task_options(&params, 1);
                check_save_options(state, &options).await?;

                if !super::media::is_http_media_url(uri) {
                    return Err(invalid_params(
                        "Media URL must use http or https".to_string(),
                    ));
                }

                if !super::media::is_media_uri(uri) && !super::media::is_force_ytdlp(&options) {
                    return Err(RpcError::from("Not a supported media URL".to_string()));
                }

                stamp_rpc_untrusted(state, &mut options).await;
                let gid = state.manager.add_media_task(uri, options).await?;
                Ok(Value::String(gid))
            }

            "risuko.addTorrent" => {
                let torrent_b64 = params
                    .first()
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| RpcError::from("Torrent data required".to_string()))?;

                let torrent_data = decode_base64(torrent_b64)?;

                let mut options = task_options(&params, 2);
                check_save_options(state, &options).await?;
                stamp_rpc_untrusted(state, &mut options).await;

                let gid = state
                    .manager
                    .add_torrent_task(torrent_data, options)
                    .await?;
                Ok(Value::String(gid))
            }

            "risuko.addMetalink" => {
                let metalink_b64 = params
                    .first()
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| RpcError::from("Metalink data required".to_string()))?;

                let metalink_data = decode_base64(metalink_b64)?;

                let mut options = task_options(&params, 1);
                check_save_options(state, &options).await?;
                stamp_rpc_untrusted(state, &mut options).await;

                let gid = state
                    .manager
                    .add_metalink_task(metalink_data, options)
                    .await?;
                Ok(Value::String(gid))
            }

            "risuko.addNzb" => {
                let nzb_b64 = params
                    .first()
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| RpcError::from("NZB data required".to_string()))?;
                let nzb_data = decode_base64(nzb_b64)?;
                let mut options = task_options(&params, 1);
                check_save_options(state, &options).await?;
                stamp_rpc_untrusted(state, &mut options).await;
                let gid = state.manager.add_nzb_task(nzb_data, options).await?;
                Ok(Value::String(gid))
            }

            "risuko.addEd2k" => {
                let uri = params
                    .first()
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| RpcError::from("ed2k URI required".to_string()))?;

                let mut options = task_options(&params, 1);
                check_save_options(state, &options).await?;
                stamp_rpc_untrusted(state, &mut options).await;

                let gid = state.manager.add_ed2k_task(uri, options).await?;
                Ok(Value::String(gid))
            }

            "risuko.slskStatus" => Ok(state.manager.slsk_status().await),

            "risuko.slskSearch" => {
                let query = params
                    .first()
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid_params("Search text required".into()))?;
                let search = params.get(1).and_then(Value::as_object);
                let seconds = search
                    .and_then(|map| map.get("timeout"))
                    .and_then(Value::as_u64)
                    .unwrap_or(10)
                    .clamp(1, 60);
                let limit = search
                    .and_then(|map| map.get("limit"))
                    .and_then(Value::as_u64)
                    .unwrap_or(500) as usize;
                state
                    .manager
                    .slsk_search(query, std::time::Duration::from_secs(seconds), limit)
                    .await
                    .map_err(RpcError::from)
            }

            "risuko.slskSearchStart" => {
                let query = params
                    .first()
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid_params("Search text required".into()))?;
                let id = state
                    .manager
                    .slsk_search_start(query)
                    .await
                    .map_err(RpcError::from)?;
                Ok(json!({ "id": id }))
            }

            "risuko.slskSearchPoll" => {
                let id = params
                    .first()
                    .and_then(Value::as_u64)
                    .ok_or_else(|| invalid_params("Search id required".into()))?;
                let cursor = params.get(1).and_then(Value::as_u64).unwrap_or(0) as usize;
                state
                    .manager
                    .slsk_search_poll(id, cursor)
                    .map_err(RpcError::from)
            }

            "risuko.slskSearchStop" => {
                let id = params
                    .first()
                    .and_then(Value::as_u64)
                    .ok_or_else(|| invalid_params("Search id required".into()))?;
                let remove = params.get(1).and_then(Value::as_bool).unwrap_or(false);
                Ok(Value::Bool(state.manager.slsk_search_stop(id, remove)))
            }

            "risuko.slskDownloadFiles" => {
                let user = params.first().and_then(Value::as_str).unwrap_or_default();
                let files: Vec<(String, u64)> = params
                    .get(1)
                    .and_then(Value::as_array)
                    .map(|items| {
                        items
                            .iter()
                            .filter_map(|item| {
                                Some((
                                    item.get("path")?.as_str()?.to_string(),
                                    item.get("size").and_then(Value::as_u64).unwrap_or(0),
                                ))
                            })
                            .collect()
                    })
                    .unwrap_or_default();
                if user.is_empty() || files.is_empty() {
                    return Err(invalid_params(
                        "Soulseek user and at least one file required".into(),
                    ));
                }
                let folder = params
                    .get(2)
                    .and_then(Value::as_str)
                    .filter(|folder| !folder.is_empty());
                let mut options = task_options(&params, 3);
                check_save_options(state, &options).await?;
                stamp_rpc_untrusted(state, &mut options).await;
                let gids = state
                    .manager
                    .slsk_download_files(user, files, folder, options)
                    .await?;
                Ok(Value::Array(gids.into_iter().map(Value::String).collect()))
            }

            "risuko.slskBrowse" => {
                let user = params
                    .first()
                    .and_then(Value::as_str)
                    .ok_or_else(|| invalid_params("Soulseek user required".into()))?;
                state
                    .manager
                    .slsk_browse(user)
                    .await
                    .map_err(RpcError::from)
            }

            "risuko.addSlsk" => {
                let user = params.first().and_then(Value::as_str).unwrap_or_default();
                let path = params.get(1).and_then(Value::as_str).unwrap_or_default();
                let size = params.get(2).and_then(Value::as_u64);
                if user.is_empty() || path.is_empty() {
                    return Err(invalid_params(
                        "Soulseek user and file path required".into(),
                    ));
                }
                let mut options = task_options(&params, 3);
                check_save_options(state, &options).await?;
                stamp_rpc_untrusted(state, &mut options).await;
                let uri = risuko_slsk::SlskTarget {
                    username: user.to_string(),
                    path: path.to_string(),
                    size,
                }
                .to_uri();
                risuko_slsk::parse_slsk_uri(&uri).map_err(|e| invalid_params(e.to_string()))?;
                let gid = state
                    .manager
                    .add_legacy_p2p_task(TaskKind::Slsk, &uri, options)
                    .await?;
                Ok(Value::String(gid))
            }

            "risuko.slskDownloadFolder" => {
                let user = params.first().and_then(Value::as_str).unwrap_or_default();
                let folder = params.get(1).and_then(Value::as_str).unwrap_or_default();
                if user.is_empty() || folder.is_empty() {
                    return Err(invalid_params("Soulseek user and folder required".into()));
                }
                let mut options = task_options(&params, 2);
                check_save_options(state, &options).await?;
                stamp_rpc_untrusted(state, &mut options).await;
                let gids = state
                    .manager
                    .slsk_download_folder(user, folder, options)
                    .await?;
                Ok(Value::Array(gids.into_iter().map(Value::String).collect()))
            }

            "risuko.slskCancelUpload" => {
                let user = params.first().and_then(Value::as_str).unwrap_or_default();
                let path = params.get(1).and_then(Value::as_str).unwrap_or_default();
                Ok(Value::Bool(
                    state.manager.slsk_cancel_upload(user, path).await,
                ))
            }

            "risuko.remove" | "risuko.forceRemove" => {
                let gid = resolve_gid(&params, &state.manager).await?;
                state.manager.remove(&gid).await?;
                Ok(Value::String(gid))
            }

            "risuko.pause" | "risuko.forcePause" => {
                let gid = resolve_gid(&params, &state.manager).await?;
                state.manager.pause(&gid).await?;
                Ok(Value::String(gid))
            }

            "risuko.pauseAll" | "risuko.forcePauseAll" => {
                state.manager.pause_all().await;
                Ok(Value::String("OK".into()))
            }

            "risuko.unpause" => {
                let gid = resolve_gid(&params, &state.manager).await?;
                keep_websites_off_slsk(state, &gid).await?;
                state.manager.unpause(&gid).await?;
                Ok(Value::String(gid))
            }

            "risuko.unpauseAll" => {
                let skipped = state.from_website.then_some(TaskKind::Slsk);
                state.manager.unpause_all_but(skipped).await;
                Ok(Value::String("OK".into()))
            }

            "risuko.tellStatus" => {
                let gid = resolve_gid(&params, &state.manager).await?;
                let keys = get_keys(&params, 1);
                state
                    .manager
                    .tell_status(&gid, &keys)
                    .await
                    .map(redact_task_value)
                    .map_err(RpcError::from)
            }

            "risuko.tellActive" => {
                let keys = get_keys(&params, 0);
                let out = redact_task_value(state.manager.tell_active(&keys).await);
                Ok(match state.compat {
                    RpcCompatMode::Aria2Next => filter_pbh_tasks(out),
                    RpcCompatMode::Standard => out,
                })
            }

            "risuko.tellWaiting" => {
                let offset = params.first().and_then(|v| v.as_i64()).unwrap_or(0);
                let num = params
                    .get(1)
                    .and_then(|v| v.as_u64())
                    .unwrap_or(5000)
                    .min(usize::MAX as u64) as usize;
                let keys = get_keys(&params, 2);
                let out = redact_task_value(state.manager.tell_waiting(offset, num, &keys).await);
                Ok(match state.compat {
                    RpcCompatMode::Aria2Next => filter_pbh_tasks(out),
                    RpcCompatMode::Standard => out,
                })
            }

            "risuko.tellStopped" => {
                let offset = params.first().and_then(|v| v.as_i64()).unwrap_or(0);
                let num = params
                    .get(1)
                    .and_then(|v| v.as_u64())
                    .unwrap_or(5000)
                    .min(usize::MAX as u64) as usize;
                let keys = get_keys(&params, 2);
                let out = redact_task_value(state.manager.tell_stopped(offset, num, &keys).await);
                Ok(match state.compat {
                    RpcCompatMode::Aria2Next => filter_pbh_tasks(out),
                    RpcCompatMode::Standard => out,
                })
            }

            "risuko.getGlobalStat" => Ok(state.manager.get_global_stat().await),

            "risuko.changeOption" => {
                let gid = resolve_gid(&params, &state.manager).await?;
                keep_websites_off_slsk(state, &gid).await?;
                let mut opts = task_options(&params, 1);
                check_save_options(state, &opts).await?;
                stamp_rpc_untrusted(state, &mut opts).await;
                state.manager.change_option(&gid, opts).await?;
                Ok(Value::String("OK".into()))
            }

            "risuko.updateTask" => {
                let gid = resolve_gid(&params, &state.manager).await?;
                keep_websites_off_slsk(state, &gid).await?;
                let patch = params.get(1).cloned().unwrap_or(Value::Object(Map::new()));
                let mut patch: crate::engine::task::TaskPatch = serde_json::from_value(patch)
                    .map_err(|e| RpcError::from(format!("Invalid task patch: {e}")))?;
                if let Some(options) = patch.options.as_mut() {
                    strip_blocked_options(options);
                    drop_masked_secrets(options);
                }
                check_task_patch(state, &patch).await?;
                let has_changes = patch.uris.is_some()
                    || patch.dir.is_some()
                    || patch.out.is_some()
                    || patch
                        .trackers
                        .as_ref()
                        .is_some_and(|t| t.iter().any(|s| !s.trim().is_empty()))
                    || patch.options.as_ref().is_some_and(|o| !o.is_empty());
                if has_changes {
                    let mut stamped = patch.options.take().unwrap_or_default();
                    stamp_rpc_untrusted(state, &mut stamped).await;
                    if !stamped.is_empty() {
                        patch.options = Some(stamped);
                    }
                }
                let outcome = state.manager.update_task(&gid, patch).await?;
                serde_json::to_value(outcome).map_err(|e| RpcError::from(e.to_string()))
            }

            "risuko.changeGlobalOption" => {
                let opts = task_options(&params, 0);
                if state.compat == RpcCompatMode::Aria2Next {
                    if let Some(key) = opts
                        .keys()
                        .find(|key| !PBH_WRITABLE_OPTIONS.contains(&key.as_str()))
                    {
                        return Err(RpcError {
                            code: INVALID_PARAMS,
                            message: format!("Option not allowed on this listener: {key}"),
                        });
                    }
                }
                refuse_saved_login(&opts)?;
                let allow_any_dir = caller_may_use_any_dir(state, &current_options(state).await);
                rpc_paths::check_global_options(&opts, allow_any_dir).map_err(invalid_params)?;
                validate_rpc_network_options(&opts, state.secret.is_empty(), allow_any_dir)?;
                if let Err(key) = state.manager.change_global_option_over_rpc(opts).await {
                    return Err(invalid_params(format!(
                        "{key} can only be changed from the app while Soulseek is set up"
                    )));
                }
                Ok(Value::String("OK".into()))
            }

            "risuko.getOption" => {
                let gid = resolve_gid(&params, &state.manager).await?;
                state
                    .manager
                    .get_option(&gid)
                    .await
                    .map(mask_secret_options)
                    .map_err(RpcError::from)
            }

            "risuko.getGlobalOption" => {
                let options = state.manager.get_global_option().await;
                Ok(match (state.compat, options) {
                    (RpcCompatMode::Standard, options) => {
                        let mut masked = mask_secret_options(options);
                        if state.from_website {
                            if let Value::Object(map) = &mut masked {
                                map.retain(|key, _| {
                                    !key.starts_with("slsk-")
                                        && !APP_ONLY_OPTIONS.contains(&key.as_str())
                                });
                            }
                        }
                        masked
                    }
                    (RpcCompatMode::Aria2Next, Value::Object(mut map)) => {
                        map.retain(|key, _| PBH_READABLE_OPTIONS.contains(&key.as_str()));
                        Value::Object(map)
                    }
                    (RpcCompatMode::Aria2Next, _) => Value::Object(Map::new()),
                })
            }

            "risuko.changePosition" => {
                let gid = resolve_gid(&params, &state.manager).await?;
                let pos = params.get(1).and_then(|v| v.as_i64()).unwrap_or(0);
                let how = params.get(2).and_then(|v| v.as_str()).unwrap_or("POS_SET");
                state
                    .manager
                    .change_position(&gid, pos, how)
                    .await
                    .map_err(RpcError::from)
            }

            "risuko.getPeers" => {
                let gid = resolve_gid(&params, &state.manager).await?;
                let peers = state.manager.get_peers(&gid).await;
                Ok(match state.compat {
                    RpcCompatMode::Aria2Next => stringify_aria2_peer_speeds(peers),
                    RpcCompatMode::Standard => peers,
                })
            }

            "risuko.setBtPeerBlocklist" => {
                let entries = match params.first() {
                    Some(Value::Array(arr)) => arr
                        .iter()
                        .filter_map(|v| v.as_str().map(|s| s.to_string()))
                        .collect::<Vec<_>>(),
                    _ => {
                        return Err(RpcError {
                            code: INVALID_PARAMS,
                            message: "setBtPeerBlocklist requires an array of IP/CIDR strings"
                                .into(),
                        });
                    }
                };
                let result = state.manager.set_bt_peer_blocklist(entries).await?;
                Ok(json!({
                    "revision": result.revision,
                    "ruleCount": result.rule_count,
                    "disconnectedPeers": result.disconnected_peers,
                    "removedPeers": result.removed_peers,
                }))
            }

            "risuko.getUris" => {
                let gid = resolve_gid(&params, &state.manager).await?;
                state
                    .manager
                    .get_uris(&gid)
                    .await
                    .map(redact_task_value)
                    .map_err(RpcError::from)
            }

            "risuko.getFiles" => {
                let gid = resolve_gid(&params, &state.manager).await?;
                state
                    .manager
                    .get_files(&gid)
                    .await
                    .map(redact_task_value)
                    .map_err(RpcError::from)
            }

            "risuko.getServers" => {
                let gid = resolve_gid(&params, &state.manager).await?;
                state
                    .manager
                    .get_servers(&gid)
                    .await
                    .map(redact_task_value)
                    .map_err(RpcError::from)
            }

            "risuko.getSessionInfo" => Ok(json!({ "sessionId": state.session_id })),

            "risuko.shutdown" => {
                if let Err(e) = state.manager.save_session().await {
                    tracing::error!("save_session failed during shutdown: {e}");
                }
                state
                    .rpc_shutdown_tx
                    .send(())
                    .await
                    .map_err(|_| RpcError::from("Failed to signal shutdown".to_string()))?;
                Ok(Value::String("OK".into()))
            }

            "risuko.forceShutdown" => {
                state
                    .rpc_shutdown_tx
                    .send(())
                    .await
                    .map_err(|_| RpcError::from("Failed to signal shutdown".to_string()))?;
                Ok(Value::String("OK".into()))
            }

            "risuko.saveSession" => {
                state.manager.save_session().await?;
                Ok(Value::String("OK".into()))
            }

            "risuko.purgeDownloadResult" => {
                state.manager.purge_download_result().await;
                Ok(Value::String("OK".into()))
            }

            "risuko.removeDownloadResult" => {
                let gid = resolve_gid(&params, &state.manager).await?;
                state.manager.remove_download_result(&gid).await?;
                Ok(Value::String("OK".into()))
            }

            "risuko.getVersion" => {
                let features = enabled_features();
                Ok(match state.compat {
                    RpcCompatMode::Aria2Next => json!({
                        "version": ARIA2NEXT_VERSION,
                        "product": ARIA2NEXT_PRODUCT,
                        "rpcVersion": "1",
                        "enabledFeatures": features,
                    }),
                    RpcCompatMode::Standard => json!({
                        "version": ENGINE_VERSION,
                        "enabledFeatures": features,
                    }),
                })
            }

            "risuko.listRoutingRules" => {
                let rules = state.manager.list_routing_rules().await;
                Ok(serde_json::to_value(rules).unwrap_or_default())
            }

            "risuko.addRoutingRule" => {
                let rule_value = params
                    .into_iter()
                    .next()
                    .ok_or_else(|| RpcError::from("Invalid routing rule".to_string()))?;
                let rule = serde_json::from_value::<super::routing::TaskRoutingRule>(rule_value)
                    .map_err(|e| RpcError::from(format!("Invalid routing rule: {e}")))?;
                check_routing_rule(state, &rule).await?;
                let added = state.manager.add_routing_rule(rule).await?;
                Ok(serde_json::to_value(added).unwrap_or_default())
            }

            "risuko.updateRoutingRule" => {
                let rule_value = params
                    .into_iter()
                    .next()
                    .ok_or_else(|| RpcError::from("Invalid routing rule".to_string()))?;
                let has_label = rule_value.get("label").is_some();
                let mut rule =
                    serde_json::from_value::<super::routing::TaskRoutingRule>(rule_value)
                        .map_err(|e| RpcError::from(format!("Invalid routing rule: {e}")))?;
                let stored = stored_routing_rule(state, &rule.id).await;
                if stored.as_ref().is_none_or(|stored| stored.dir != rule.dir) {
                    check_routing_rule(state, &rule).await?;
                }
                if let Some(stored) = stored.filter(|_| !has_label) {
                    rule.label = stored.label;
                }
                state.manager.update_routing_rule(rule).await?;
                Ok(Value::String("OK".into()))
            }

            "risuko.removeRoutingRule" => {
                let id = params
                    .first()
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| RpcError::from("Rule ID required".to_string()))?;
                state.manager.remove_routing_rule(id).await?;
                Ok(Value::String("OK".into()))
            }

            "risuko.resolveRouting" => {
                let filename = params
                    .first()
                    .and_then(|v| v.as_str())
                    .ok_or_else(|| RpcError::from("Filename required".to_string()))?;
                let decision = state.manager.preview_routing(filename).await;
                Ok(serde_json::to_value(decision).unwrap_or_default())
            }

            "system.multicall" => {
                let methods = take_multicall_methods(params);

                let mut results = Vec::with_capacity(methods.len());
                for mut call in methods {
                    let method_name = call
                        .get("methodName")
                        .and_then(|v| v.as_str())
                        .unwrap_or("")
                        .to_string();
                    let call_params = call
                        .as_object_mut()
                        .and_then(|obj| obj.remove("params"))
                        .and_then(|v| match v {
                            Value::Array(arr) => Some(arr),
                            _ => None,
                        })
                        .unwrap_or_default();

                    let (clean_params, auth_ok) = check_auth(&state.secret, call_params);
                    if !auth_ok {
                        results.push(json!({
                            "code": 1,
                            "message": "Unauthorized",
                        }));
                        continue;
                    }

                    let normalized = normalize_method(&method_name);

                    match dispatch_method(state, &normalized, clean_params).await {
                        Ok(value) => results.push(Value::Array(vec![value])),
                        Err(e) => results.push(json!({
                            "code": e.code,
                            "message": e.message,
                        })),
                    }
                }
                Ok(Value::Array(results))
            }

            "system.listMethods" => Ok(match state.compat {
                RpcCompatMode::Aria2Next => list_pbh_methods(),
                RpcCompatMode::Standard => list_methods(),
            }),

            "system.listNotifications" => Ok(list_notifications()),

            _ => Err(RpcError {
                code: METHOD_NOT_FOUND,
                message: format!("Method not found: {method}"),
            }),
        }
    })
}

pub fn enabled_features() -> Vec<&'static str> {
    vec![
        "HTTP",
        "HTTPS",
        "FTP",
        "FTPS",
        "SFTP",
        "BitTorrent",
        "JSON-RPC",
    ]
}

fn list_methods() -> Value {
    let risuko_methods = [
        "addUri",
        "addMedia",
        "addTorrent",
        "addMetalink",
        "addNzb",
        "addEd2k",
        "remove",
        "forceRemove",
        "pause",
        "forcePause",
        "pauseAll",
        "forcePauseAll",
        "unpause",
        "unpauseAll",
        "tellStatus",
        "tellActive",
        "tellWaiting",
        "tellStopped",
        "getGlobalStat",
        "changeOption",
        "updateTask",
        "changeGlobalOption",
        "getOption",
        "getGlobalOption",
        "changePosition",
        "getPeers",
        "setBtPeerBlocklist",
        "getUris",
        "getFiles",
        "getServers",
        "getSessionInfo",
        "shutdown",
        "forceShutdown",
        "saveSession",
        "purgeDownloadResult",
        "removeDownloadResult",
        "getVersion",
        "listRoutingRules",
        "addRoutingRule",
        "updateRoutingRule",
        "removeRoutingRule",
        "resolveRouting",
        "slskStatus",
        "slskSearch",
        "slskSearchStart",
        "slskSearchPoll",
        "slskSearchStop",
        "slskDownloadFiles",
        "slskBrowse",
        "addSlsk",
        "slskDownloadFolder",
        "slskCancelUpload",
    ];

    let mut all: Vec<Value> = Vec::new();
    for m in &risuko_methods {
        all.push(Value::String(format!("aria2.{m}")));
        all.push(Value::String(format!("risuko.{m}")));
    }
    all.push(Value::String("system.multicall".into()));
    all.push(Value::String("system.listMethods".into()));
    all.push(Value::String("system.listNotifications".into()));
    Value::Array(all)
}

fn list_pbh_methods() -> Value {
    let mut all: Vec<Value> = Vec::new();
    for method in PBH_METHODS {
        match method.strip_prefix("risuko.") {
            Some(suffix) => {
                all.push(Value::String(format!("aria2.{suffix}")));
                all.push(Value::String((*method).into()));
            }
            None => all.push(Value::String((*method).into())),
        }
    }
    Value::Array(all)
}

fn list_notifications() -> Value {
    let names = [
        "onDownloadStart",
        "onDownloadPause",
        "onDownloadStop",
        "onDownloadComplete",
        "onDownloadError",
        "onBtDownloadComplete",
    ];

    let mut all: Vec<Value> = Vec::new();
    for n in &names {
        all.push(Value::String(format!("aria2.{n}")));
        all.push(Value::String(format!("risuko.{n}")));
    }
    Value::Array(all)
}

fn get_gid(params: &[Value]) -> Result<String, RpcError> {
    params
        .first()
        .and_then(|v| v.as_str())
        .map(|s| s.to_string())
        .ok_or_else(|| RpcError::from("GID required".to_string()))
}

// Resuming or retargeting one of these uses the saved Soulseek account
async fn keep_websites_off_slsk(state: &RpcState, gid: &str) -> Result<(), RpcError> {
    if state.from_website && state.manager.is_slsk_task(gid).await {
        return Err("Websites cannot change or resume Soulseek downloads"
            .to_string()
            .into());
    }
    Ok(())
}

async fn resolve_gid(params: &[Value], manager: &TaskManager) -> Result<String, RpcError> {
    let prefix = get_gid(params)?;
    manager.resolve_gid(&prefix).await.map_err(RpcError::from)
}

fn get_keys(params: &[Value], index: usize) -> Vec<String> {
    params
        .get(index)
        .and_then(|v| v.as_array())
        .map(|a| {
            a.iter()
                .filter_map(|v| v.as_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default()
}

fn stringify_aria2_peer_speeds(peers: Value) -> Value {
    let Value::Array(mut items) = peers else {
        return peers;
    };
    for item in &mut items {
        let Some(obj) = item.as_object_mut() else {
            continue;
        };
        for key in ["downloadSpeed", "uploadSpeed"] {
            if let Some(n) = obj.get(key).and_then(Value::as_u64) {
                obj.insert(key.to_string(), Value::String(n.to_string()));
            }
        }
    }
    Value::Array(items)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::rpc_paths::ALLOW_ANY_DIR_KEY;
    use serde_json::json;
    use tempfile::TempDir;

    async fn make_rpc_state(secret: &str) -> (RpcState, TempDir) {
        let events = EventBroadcaster::default();
        let config_dir = TempDir::new().unwrap();
        let mut system = serde_json::Map::new();
        system.insert(
            "dir".into(),
            json!(config_dir
                .path()
                .join("downloads")
                .to_string_lossy()
                .to_string()),
        );
        system.insert("bt-enable-upnp".into(), json!(false));
        system.insert("bt-enable-lsd".into(), json!(false));
        let options =
            super::super::options::EngineOptions::from_config(&system, &serde_json::Map::new());
        let manager = Arc::new(
            TaskManager::new(config_dir.path(), options, events.clone())
                .await
                .unwrap(),
        );
        let (rpc_shutdown_tx, _rpc_shutdown_rx) = tokio::sync::mpsc::channel(1);

        (
            RpcState {
                manager,
                events,
                secret: secret.to_string(),
                session_id: "test-session".to_string(),
                bind_host: "127.0.0.1".to_string(),
                allow_origin_all: false,
                from_website: false,
                rpc_shutdown_tx,
                compat: RpcCompatMode::Standard,
            },
            config_dir,
        )
    }

    #[tokio::test]
    async fn empty_batch_is_an_invalid_request() {
        let (state, _dir) = make_rpc_state("").await;
        let response = handle_rpc_value(&state, json!([])).await.unwrap();
        assert_eq!(response["error"]["code"], INVALID_REQUEST);
        let response = handle_rpc_value(&state, json!(7)).await.unwrap();
        assert_eq!(response["error"]["code"], INVALID_REQUEST);
    }

    #[test]
    fn aria2_namespace_is_detected_in_single_and_batch_requests() {
        assert!(uses_aria2_namespace(&json!({"method": "aria2.tellActive"})));
        assert!(uses_aria2_namespace(&json!([
            {"method": "risuko.tellActive"},
            {"method": "aria2.getGlobalStat"}
        ])));
        assert!(!uses_aria2_namespace(
            &json!({"method": "risuko.tellActive"})
        ));
        assert!(!uses_aria2_namespace(
            &json!({"method": "system.listMethods"})
        ));
    }

    #[test]
    fn rpc_options_drop_completion_script_overrides() {
        let params = vec![
            json!(["http://example.com/a"]),
            json!({
                "dir": "/tmp",
                "risuko-completion-script-command": "sh",
                "risuko-completion-script-args": "{path}",
                "risuko-completion-script-enabled": true,
            }),
        ];
        let options = task_options(&params, 1);
        assert_eq!(options.len(), 1);
        assert_eq!(options.get("dir"), Some(&json!("/tmp")));
        assert!(task_options(&params, 5).is_empty());
    }

    #[test]
    fn rpc_options_drop_respelled_completion_script_keys() {
        let params = vec![
            json!(["http://example.com/a"]),
            json!({
                "dir": "/tmp",
                "out": "a.bin",
                "risuko-cookie-host": "example.com",
                "risuko_completion_script_command": "sh",
                "Risuko-Completion-Script-Args": "{path}",
                "RISUKO-COMPLETION-SCRIPT-ENABLED": "true",
                "risuko completion script timeout ms": "1000",
                "risuko.completion.script.command": "sh",
                "risukoCompletionScriptCommand": "sh",
                "risuko-completion'script-command": "sh",
                "r\u{00ed}suko-completion-script-command": "sh",
                "risuko-completion-script-command\u{200b}": "sh",
            }),
        ];
        let options = task_options(&params, 1);
        let mut keys: Vec<&str> = options.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["dir", "out", "risuko-cookie-host"]);
    }

    #[test]
    fn rpc_options_drop_usenet_provider_lists() {
        let providers = json!([{"id": "a", "host": "news.example", "port": 563}]);
        for spelling in [
            "usenet-profiles",
            "usenetProfiles",
            "usenet_profiles",
            "USENET-PROFILES",
        ] {
            let mut sent = Map::new();
            sent.insert("dir".into(), json!("/tmp"));
            sent.insert(spelling.into(), providers.clone());
            let params = vec![json!(["http://example.com/a"]), Value::Object(sent)];
            let options = task_options(&params, 1);
            assert_eq!(options.len(), 1, "{spelling}");
            assert_eq!(options.get("dir"), Some(&json!("/tmp")));
        }

        let params = vec![
            json!(["http://example.com/a"]),
            json!({
                "usenet-profiles": providers,
                "usenet-archive-limits": "{}",
                "usenet-cleanup-mode": "all",
            }),
        ];
        let options = task_options(&params, 1);
        let mut keys: Vec<&str> = options.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(keys, vec!["usenet-archive-limits", "usenet-cleanup-mode"]);
    }

    #[test]
    fn update_task_patches_drop_respelled_completion_script_keys() {
        let mut options = Map::new();
        options.insert("dir".into(), json!("/tmp"));
        options.insert("risuko_completion_script_command".into(), json!("sh"));
        strip_blocked_options(&mut options);
        assert_eq!(options.len(), 1);
        assert_eq!(options.get("dir"), Some(&json!("/tmp")));
    }

    #[test]
    fn host_guard_allows_loopback_and_ips() {
        assert!(host_header_allowed("localhost:6800", "127.0.0.1"));
        assert!(host_header_allowed("localhost", "127.0.0.1"));
        assert!(host_header_allowed("127.0.0.1:6800", "127.0.0.1"));
        assert!(host_header_allowed("127.0.0.1", "127.0.0.1"));
        assert!(host_header_allowed("[::1]:6800", "127.0.0.1"));
        assert!(host_header_allowed("192.168.1.5:6800", "0.0.0.0"));
        assert!(host_header_allowed("", "127.0.0.1"));
    }

    #[test]
    fn host_guard_rejects_dns_rebind_names() {
        assert!(!host_header_allowed("evil.com", "127.0.0.1"));
        assert!(!host_header_allowed("evil.com:6800", "127.0.0.1"));
        assert!(!host_header_allowed("attacker.example.org", "0.0.0.0"));
    }

    #[test]
    fn host_guard_allows_configured_hostname() {
        assert!(host_header_allowed("my-nas.local:6800", "my-nas.local"));
        assert!(host_header_allowed("MY-NAS.LOCAL", "my-nas.local"));
        assert!(!host_header_allowed("other.local", "my-nas.local"));
    }

    #[test]
    fn decode_get_params_standard_and_url_safe() {
        use base64::engine::general_purpose::{STANDARD, URL_SAFE};
        let json = r#"["token:a+b/c==",{"k":">>>"}]"#;
        let expected: Value = serde_json::from_str(json).unwrap();

        let std_enc = STANDARD.encode(json.as_bytes());
        assert_eq!(decode_get_params(&std_enc), expected);

        let url_enc = URL_SAFE.encode(json.as_bytes());
        assert_eq!(decode_get_params(&url_enc), expected);
    }

    #[test]
    fn decode_get_params_invalid_falls_back_to_empty_array() {
        assert_eq!(decode_get_params("!!!not-base64!!!"), Value::Array(vec![]));
    }

    #[test]
    fn auth_empty_secret_always_ok() {
        let params = vec![json!("hello")];
        let (out, ok) = check_auth("", params);
        assert!(ok);
        assert_eq!(out, vec![json!("hello")]);
    }

    #[test]
    fn auth_empty_secret_strips_token() {
        let params = vec![json!("token:abc"), json!("arg1")];
        let (out, ok) = check_auth("", params);
        assert!(ok);
        assert_eq!(out, vec![json!("arg1")]);
    }

    #[test]
    fn auth_valid_token() {
        let params = vec![json!("token:mysecret"), json!("gid1")];
        let (out, ok) = check_auth("mysecret", params);
        assert!(ok);
        assert_eq!(out, vec![json!("gid1")]);
    }

    #[test]
    fn auth_wrong_token() {
        let params = vec![json!("token:wrong"), json!("gid1")];
        let (out, ok) = check_auth("mysecret", params);
        assert!(!ok);
        assert_eq!(out.len(), 2);
    }

    #[test]
    fn auth_missing_token_param() {
        let params = vec![json!("gid1")];
        let (out, ok) = check_auth("mysecret", params);
        assert!(!ok);
        assert_eq!(out, vec![json!("gid1")]);
    }

    #[test]
    fn auth_non_string_first_param() {
        let params = vec![json!(42), json!("gid1")];
        let (_, ok) = check_auth("mysecret", params);
        assert!(!ok);
    }

    #[test]
    fn auth_empty_params_with_secret() {
        let params = vec![];
        let (out, ok) = check_auth("mysecret", params);
        assert!(!ok);
        assert!(out.is_empty());
    }

    #[test]
    fn normalize_aria2_to_risuko() {
        assert_eq!(normalize_method("aria2.addUri"), "risuko.addUri");
        assert_eq!(normalize_method("aria2.tellStatus"), "risuko.tellStatus");
    }

    #[test]
    fn normalize_passthrough() {
        assert_eq!(normalize_method("risuko.addUri"), "risuko.addUri");
        assert_eq!(normalize_method("system.listMethods"), "system.listMethods");
    }

    #[test]
    fn extract_multicall_methods_standard_shape() {
        let call = json!({
            "methodName": "aria2.tellActive",
            "params": ["token:secret", ["gid"]]
        });
        let params = vec![json!([call.clone()])];
        let methods = extract_multicall_methods(&params);
        assert_eq!(methods, vec![call]);
    }

    #[test]
    fn extract_multicall_methods_legacy_shape() {
        let call = json!({
            "methodName": "aria2.tellActive",
            "params": ["token:secret", ["gid"]]
        });
        let params = vec![json!("token:secret"), json!([call.clone()])];
        let methods = extract_multicall_methods(&params);
        assert_eq!(methods, vec![call]);
    }

    #[test]
    fn extract_multicall_methods_rejects_second_arg_without_token_prefix() {
        let call = json!({
            "methodName": "aria2.tellActive",
            "params": ["token:secret", ["gid"]]
        });
        let params = vec![json!("secret"), json!([call])];
        let methods = extract_multicall_methods(&params);
        assert!(methods.is_empty());
    }

    #[test]
    fn take_multicall_methods_matches_slice_across_shapes() {
        let call = json!({
            "methodName": "aria2.tellActive",
            "params": ["token:secret", ["gid"]]
        });
        for params in [
            vec![json!([call.clone()])],
            vec![json!("token:secret"), json!([call.clone()])],
            vec![json!("secret"), json!([call])],
            vec![json!("token:secret")],
            Vec::new(),
        ] {
            assert_eq!(
                take_multicall_methods(params.clone()),
                multicall_methods_slice(&params).to_vec()
            );
        }
    }

    #[tokio::test]
    async fn multicall_mixed_nested_auth_standard_shape_keeps_processing() {
        let (state, _config_dir) = make_rpc_state("secret").await;
        let request = json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": "system.multicall",
            "params": [[
                {
                    "methodName": "aria2.getVersion",
                    "params": []
                },
                {
                    "methodName": "aria2.getVersion",
                    "params": ["token:secret"]
                }
            ]]
        });

        let response = process_single_request(&state, request).await.unwrap();
        let results = response.get("result").and_then(|v| v.as_array()).unwrap();

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].get("code").and_then(|v| v.as_i64()), Some(1));
        assert_eq!(
            results[0].get("message").and_then(|v| v.as_str()),
            Some("Unauthorized")
        );

        let success = results[1].as_array().unwrap();
        let version_obj = success.first().and_then(|v| v.as_object()).unwrap();
        assert_eq!(
            version_obj.get("version").and_then(|v| v.as_str()),
            Some(ENGINE_VERSION)
        );
    }

    #[tokio::test]
    async fn multicall_mixed_nested_auth_legacy_shape_keeps_processing() {
        let (state, _config_dir) = make_rpc_state("secret").await;
        let request = json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": "system.multicall",
            "params": [
                "token:secret",
                [
                    {
                        "methodName": "aria2.getVersion",
                        "params": ["token:wrong"]
                    },
                    {
                        "methodName": "aria2.getVersion",
                        "params": ["token:secret"]
                    }
                ]
            ]
        });

        let response = process_single_request(&state, request).await.unwrap();
        let results = response.get("result").and_then(|v| v.as_array()).unwrap();

        assert_eq!(results.len(), 2);
        assert_eq!(results[0].get("code").and_then(|v| v.as_i64()), Some(1));
        assert_eq!(
            results[0].get("message").and_then(|v| v.as_str()),
            Some("Unauthorized")
        );

        let success = results[1].as_array().unwrap();
        let version_obj = success.first().and_then(|v| v.as_object()).unwrap();
        assert_eq!(
            version_obj.get("version").and_then(|v| v.as_str()),
            Some(ENGINE_VERSION)
        );
    }

    #[test]
    fn get_gid_ok() {
        let params = vec![json!("abc123")];
        assert_eq!(get_gid(&params).unwrap(), "abc123");
    }

    #[test]
    fn get_gid_empty_params() {
        let params: Vec<Value> = vec![];
        assert!(get_gid(&params).is_err());
    }

    #[test]
    fn get_gid_non_string() {
        let params = vec![json!(42)];
        assert!(get_gid(&params).is_err());
    }

    #[test]
    fn get_keys_extracts_strings() {
        let params = vec![json!("gid"), json!(["status", "totalLength"])];
        let keys = get_keys(&params, 1);
        assert_eq!(keys, vec!["status", "totalLength"]);
    }

    #[test]
    fn get_keys_missing_index_returns_empty() {
        let params = vec![json!("gid")];
        let keys = get_keys(&params, 1);
        assert!(keys.is_empty());
    }

    #[test]
    fn get_keys_non_array_returns_empty() {
        let params = vec![json!("gid"), json!("not_array")];
        let keys = get_keys(&params, 1);
        assert!(keys.is_empty());
    }

    #[test]
    fn list_methods_advertises_nzb_endpoint() {
        let methods = list_methods();
        assert!(methods
            .as_array()
            .unwrap()
            .iter()
            .any(|method| method.as_str() == Some("risuko.addNzb")));
    }

    #[test]
    fn list_methods_advertises_metalink() {
        let methods = list_methods();
        for name in ["aria2.addMetalink", "risuko.addMetalink"] {
            assert!(methods
                .as_array()
                .unwrap()
                .iter()
                .any(|method| method.as_str() == Some(name)));
        }
    }

    #[test]
    fn list_methods_advertises_set_bt_peer_blocklist() {
        let methods = list_methods();
        assert!(methods
            .as_array()
            .unwrap()
            .iter()
            .any(|method| method.as_str() == Some("risuko.setBtPeerBlocklist")));
        assert!(methods
            .as_array()
            .unwrap()
            .iter()
            .any(|method| method.as_str() == Some("aria2.setBtPeerBlocklist")));
    }

    #[tokio::test]
    async fn get_version_aria2next_reports_product() {
        let (mut state, _config_dir) = make_rpc_state("secret").await;
        state.compat = RpcCompatMode::Aria2Next;
        let request = json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": "aria2.getVersion",
            "params": ["token:secret"]
        });
        let response = process_single_request(&state, request).await.unwrap();
        let result = response.get("result").and_then(|v| v.as_object()).unwrap();
        assert_eq!(
            result.get("product").and_then(|v| v.as_str()),
            Some("aria2-next")
        );
        assert_eq!(
            result.get("version").and_then(|v| v.as_str()),
            Some("1.37.0")
        );
    }

    #[tokio::test]
    async fn get_version_standard_omits_aria2next_product() {
        let (state, _config_dir) = make_rpc_state("secret").await;
        let request = json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": "aria2.getVersion",
            "params": ["token:secret"]
        });
        let response = process_single_request(&state, request).await.unwrap();
        let result = response.get("result").and_then(|v| v.as_object()).unwrap();
        assert!(result.get("product").is_none());
        assert_eq!(
            result.get("version").and_then(|v| v.as_str()),
            Some(ENGINE_VERSION)
        );
    }

    #[tokio::test]
    async fn set_bt_peer_blocklist_returns_counters() {
        let (state, _config_dir) = make_rpc_state("secret").await;
        let request = json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": "aria2.setBtPeerBlocklist",
            "params": ["token:secret", ["1.2.3.4", "10.0.0.0/8"]]
        });
        let response = process_single_request(&state, request).await.unwrap();
        let result = response
            .get("result")
            .unwrap_or_else(|| panic!("expected result, got {response}"));
        assert_eq!(result.get("ruleCount").and_then(|v| v.as_u64()), Some(2));
        assert!(result.get("revision").and_then(|v| v.as_u64()).is_some());
        assert!(result
            .get("disconnectedPeers")
            .and_then(|v| v.as_u64())
            .is_some());
        assert!(result
            .get("removedPeers")
            .and_then(|v| v.as_u64())
            .is_some());
    }

    #[test]
    fn stringify_aria2_peer_speeds_converts_numeric_counters() {
        let peers = json!([{
            "downloadSpeed": 1024,
            "uploadSpeed": 512,
            "ip": "1.2.3.4"
        }]);
        let out = stringify_aria2_peer_speeds(peers);
        assert_eq!(out[0]["downloadSpeed"], "1024");
        assert_eq!(out[0]["uploadSpeed"], "512");
        assert_eq!(out[0]["ip"], "1.2.3.4");
    }

    #[tokio::test]
    async fn set_bt_peer_blocklist_rejects_missing_array() {
        let (state, _config_dir) = make_rpc_state("secret").await;
        let request = json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": "aria2.setBtPeerBlocklist",
            "params": ["token:secret"]
        });
        let response = process_single_request(&state, request).await.unwrap();
        let error = response.get("error").expect("expected parameter error");
        assert_eq!(
            error.get("code").and_then(|v| v.as_i64()),
            Some(INVALID_PARAMS)
        );
    }

    #[test]
    fn origin_policy_without_secret() {
        for ok in [
            "http://localhost:1420",
            "http://127.0.0.1:16800",
            "https://127.0.0.1",
            "http://[::1]:3000",
            "risuko://localhost",
        ] {
            assert!(origin_allowed_without_secret(ok), "{ok} should pass");
        }
        for bad in [
            "https://evil.example",
            "http://evil.example:16800",
            "http://localhost.evil.example",
            "http://192.168.1.5",
            "chrome-extension://abcdef",
            "moz-extension://abcdef",
            "null",
            "file:///tmp/x.html",
            "garbage",
        ] {
            assert!(!origin_allowed_without_secret(bad), "{bad} should fail");
        }
    }

    #[test]
    fn browser_request_blocked_checks_origin_then_fetch_site() {
        use http::{HeaderMap, HeaderValue};
        let mut h = HeaderMap::new();
        assert!(!browser_request_blocked(&h));
        h.insert("sec-fetch-site", HeaderValue::from_static("cross-site"));
        assert!(browser_request_blocked(&h));
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("risuko://localhost"),
        );
        assert!(!browser_request_blocked(&h));
        h.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://evil.example"),
        );
        assert!(browser_request_blocked(&h));
    }

    #[test]
    fn read_only_gate_covers_multicall() {
        assert!(request_is_read_only(&json!({"method": "aria2.getVersion"})));
        assert!(!request_is_read_only(&json!({"method": "aria2.addUri"})));
        assert!(!request_is_read_only(&json!({"method": "aria2.shutdown"})));
        let mixed = json!({
            "method": "system.multicall",
            "params": [[
                {"methodName": "aria2.getVersion", "params": []},
                {"methodName": "aria2.addUri", "params": [["http://x"]]}
            ]]
        });
        assert!(!request_is_read_only(&mixed));
        let reads = json!({
            "method": "system.multicall",
            "params": [[{"methodName": "aria2.tellActive", "params": []}]]
        });
        assert!(request_is_read_only(&reads));
    }

    async fn serve_state(state: &RpcState, secret: &str) -> (RpcServer, u16) {
        let port = {
            let l = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
            l.local_addr().unwrap().port()
        };
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let mut server = RpcServer::new(
            "127.0.0.1".into(),
            port,
            secret.into(),
            state.manager.clone(),
            state.events.clone(),
            tx,
        );
        server.start().await.unwrap();
        (server, port)
    }

    async fn http(
        port: u16,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, String) {
        let (status, _, body) = http_with_headers(port, method, path, headers, body).await;
        (status, body)
    }

    async fn http_with_headers(
        port: u16,
        method: &str,
        path: &str,
        headers: &[(&str, &str)],
        body: &str,
    ) -> (u16, String, String) {
        use tokio::io::AsyncWriteExt;
        let mut req = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\n",
            body.len()
        );
        if !headers
            .iter()
            .any(|(k, _)| k.eq_ignore_ascii_case("connection"))
        {
            req.push_str("Connection: close\r\n");
        }
        for (k, v) in headers {
            req.push_str(&format!("{k}: {v}\r\n"));
        }
        req.push_str("\r\n");
        req.push_str(body);
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        stream.write_all(req.as_bytes()).await.unwrap();
        read_http_response(&mut stream).await
    }

    fn get_path(method: &str, params: Value) -> String {
        use base64::engine::general_purpose::STANDARD;
        format!(
            "/jsonrpc?method={method}&id=1&params={}",
            url::form_urlencoded::byte_serialize(STANDARD.encode(params.to_string()).as_bytes())
                .collect::<String>()
        )
    }

    const VERSION_POST: &str =
        r#"{"jsonrpc":"2.0","id":"1","method":"aria2.getVersion","params":[]}"#;

    async fn enable_web_origins(state: &RpcState) {
        let mut opts = Map::new();
        opts.insert(ALLOW_ORIGIN_ALL_KEY.into(), json!(true));
        state.manager.change_global_option(opts).await;
    }

    #[tokio::test]
    async fn loopback_web_origins_opt_in_allows_preflight_and_add_uri() {
        let (state, _dir) = make_rpc_state("").await;
        enable_web_origins(&state).await;
        let (mut server, port) = serve_state(&state, "").await;
        let origin = ("Origin", "https://ariang.example");
        let cross_site = ("Sec-Fetch-Site", "cross-site");
        let (status, headers, _) = http_with_headers(
            port,
            "OPTIONS",
            "/jsonrpc",
            &[
                origin,
                cross_site,
                ("Access-Control-Request-Method", "POST"),
                ("Access-Control-Request-Headers", "content-type"),
            ],
            "",
        )
        .await;
        assert_eq!(status, 200);
        let cors = "access-control-allow-origin: https://ariang.example";
        assert!(headers.to_ascii_lowercase().contains(cors), "{headers}");
        assert!(headers
            .to_ascii_lowercase()
            .contains("access-control-allow-headers: content-type"));

        let add = json!({
            "jsonrpc": "2.0", "id": 1, "method": "aria2.addUri",
            "params": [["https://example.org/file.bin"], {"pause": "true"}]
        });
        let (status, headers, body) = http_with_headers(
            port,
            "POST",
            "/jsonrpc",
            &[origin, cross_site, ("Content-Type", "application/json")],
            &add.to_string(),
        )
        .await;
        assert_eq!(status, 200);
        assert!(headers.to_ascii_lowercase().contains(cors), "{headers}");
        let response: Value = serde_json::from_str(&body).unwrap();
        let gid = response["result"].as_str().unwrap();
        let task = state.manager.tell_status(gid, &[]).await.unwrap();
        assert_eq!(task["status"], "paused");

        let path = get_path("aria2.addUri", add["params"].clone());
        let (_, body) = http(port, "GET", &path, &[cross_site], "").await;
        assert!(body.contains("need an rpc-secret"), "{body}");
        server.stop();
    }

    #[tokio::test]
    async fn opted_in_websites_cannot_stop_the_engine_or_change_shared_rules() {
        let (state, _dir) = make_rpc_state("").await;
        enable_web_origins(&state).await;
        let (mut server, port) = serve_state(&state, "").await;
        let site = ("Origin", "https://ariang.example");
        let post = |headers: Vec<(&'static str, &'static str)>, method: &str, params: Value| {
            let body = json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": params });
            async move {
                let (status, text) =
                    http(port, "POST", "/jsonrpc", &headers, &body.to_string()).await;
                assert_eq!(status, 200);
                serde_json::from_str::<Value>(&text).unwrap()
            }
        };

        for method in [
            "aria2.shutdown",
            "aria2.forceShutdown",
            "risuko.shutdown",
            "aria2.setBtPeerBlocklist",
            "risuko.addRoutingRule",
            "risuko.updateRoutingRule",
            "risuko.removeRoutingRule",
        ] {
            let response = post(vec![site], method, json!([[]])).await;
            assert!(
                error_message(&response).contains("rpc-secret"),
                "{response}"
            );
            let nested = json!([[{ "methodName": method, "params": [[]] }]]);
            let response = post(vec![site], "system.multicall", nested).await;
            let message = response["result"][0]["message"].as_str().unwrap_or("");
            assert!(message.contains("rpc-secret"), "{response}");
        }

        let limit = json!([{ "max-overall-download-limit": "2048" }]);
        let response = post(vec![site], "aria2.changeGlobalOption", limit).await;
        assert_eq!(response["result"], "OK");
        let response = post(vec![], "aria2.setBtPeerBlocklist", json!([[]])).await;
        assert!(response.get("error").is_none(), "{response}");

        let any_dir = json!({ "rpc-allow-any-dir": true });
        let any_dir = any_dir.as_object().unwrap().clone();
        state.manager.change_global_option(any_dir).await;
        let rules = json!([{ "task-routing-rules": [] }]);
        let response = post(vec![site], "aria2.changeGlobalOption", rules.clone()).await;
        assert!(
            error_message(&response).contains("task-routing-rules"),
            "{response}"
        );
        let response = post(vec![], "aria2.changeGlobalOption", rules).await;
        assert_eq!(response["result"], "OK");
        server.stop();
    }

    #[tokio::test]
    async fn opted_in_websites_never_inherit_the_any_path_setting() {
        let (state, dir) = make_rpc_state("").await;
        enable_web_origins(&state).await;
        let any_dir = json!({ "rpc-allow-any-dir": true });
        let any_dir = any_dir.as_object().unwrap().clone();
        state.manager.change_global_option(any_dir).await;
        let (mut server, port) = serve_state(&state, "").await;
        let site = ("Origin", "https://ariang.example");
        let elsewhere = dir.path().join("elsewhere").to_string_lossy().to_string();
        let add = |headers: Vec<(&'static str, &'static str)>, options: Value| {
            let params = json!([["http://127.0.0.1:9/file.bin"], options]);
            let body =
                json!({ "jsonrpc": "2.0", "id": 1, "method": "aria2.addUri", "params": params });
            async move {
                let (_, text) = http(port, "POST", "/jsonrpc", &headers, &body.to_string()).await;
                serde_json::from_str::<Value>(&text).unwrap()
            }
        };
        let untrusted = |response: Value| {
            let manager = state.manager.clone();
            async move {
                let gid = response["result"].as_str().unwrap().to_string();
                let options = manager.get_option(&gid).await.unwrap();
                options.get("risuko-rpc-untrusted").is_some()
            }
        };

        let outside = json!({ "dir": elsewhere, "pause": "true" });
        let response = add(vec![site], outside.clone()).await;
        assert!(error_message(&response).contains("outside"), "{response}");
        let cookies = json!({ "load-cookies": elsewhere, "pause": "true" });
        let response = add(vec![site], cookies).await;
        assert!(
            error_message(&response).contains("load-cookies"),
            "{response}"
        );

        let response = add(vec![site], json!({ "pause": "true" })).await;
        assert!(untrusted(response).await);
        let response = add(vec![], outside).await;
        assert!(!untrusted(response).await);
        server.stop();
    }

    #[tokio::test]
    async fn loopback_web_origins_opt_in_allows_websocket_and_null_origin() {
        let (state, _dir) = make_rpc_state("").await;
        enable_web_origins(&state).await;
        let (mut server, port) = serve_state(&state, "").await;
        let (status, headers, _) = http_with_headers(
            port,
            "POST",
            "/jsonrpc",
            &[("Origin", "null")],
            VERSION_POST,
        )
        .await;
        assert_eq!(status, 200);
        assert!(headers
            .to_ascii_lowercase()
            .contains("access-control-allow-origin: null"));
        let (status, _) = http(
            port,
            "GET",
            "/jsonrpc",
            &[
                ("Origin", "https://ariang.example"),
                ("Upgrade", "websocket"),
                ("Connection", "Upgrade"),
                ("Sec-WebSocket-Version", "13"),
                ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ],
            "",
        )
        .await;
        assert_eq!(status, 101);
        server.stop();
    }

    #[tokio::test]
    async fn empty_secret_rejects_web_origins_and_mutating_get() {
        let (state, _dir) = make_rpc_state("").await;
        let (mut server, port) = serve_state(&state, "").await;

        let (status, _) = http(
            port,
            "POST",
            "/jsonrpc",
            &[
                ("Origin", "https://evil.example"),
                ("Content-Type", "text/plain"),
            ],
            VERSION_POST,
        )
        .await;
        assert_eq!(status, 403);
        let (status, _) = http(
            port,
            "GET",
            &get_path("aria2.getVersion", json!([])),
            &[("Sec-Fetch-Site", "cross-site")],
            "",
        )
        .await;
        assert_eq!(status, 403);
        let (status, _) = http(
            port,
            "GET",
            "/jsonrpc",
            &[
                ("Origin", "https://evil.example"),
                ("Upgrade", "websocket"),
                ("Connection", "Upgrade"),
                ("Sec-WebSocket-Version", "13"),
                ("Sec-WebSocket-Key", "dGhlIHNhbXBsZSBub25jZQ=="),
            ],
            "",
        )
        .await;
        assert_eq!(status, 403);

        let (status, body) = http(
            port,
            "POST",
            "/jsonrpc",
            &[("Origin", "risuko://localhost")],
            VERSION_POST,
        )
        .await;
        assert_eq!(status, 200);
        assert!(body.contains("version"), "{body}");
        let (status, body) = http(port, "POST", "/jsonrpc", &[], VERSION_POST).await;
        assert_eq!(status, 200);
        assert!(body.contains("version"), "{body}");

        let (status, body) = http(
            port,
            "GET",
            &get_path("aria2.getVersion", json!([])),
            &[],
            "",
        )
        .await;
        assert_eq!(status, 200);
        assert!(body.contains("version"), "{body}");
        let (status, body) = http(
            port,
            "GET",
            &get_path("aria2.addUri", json!([["http://example.com/a"]])),
            &[],
            "",
        )
        .await;
        assert_eq!(status, 200);
        assert!(body.contains("need an rpc-secret"), "{body}");
        let active = state.manager.tell_active(&[]).await;
        assert_eq!(active.as_array().map(Vec::len), Some(0));
        let waiting = state.manager.tell_waiting(0, 10, &[]).await;
        assert_eq!(waiting.as_array().map(Vec::len), Some(0));

        let path = format!(
            "{}&jsoncallback=cb",
            get_path("aria2.getVersion", json!([]))
        );
        let (_, body) = http(port, "GET", &path, &[], "").await;
        assert!(!body.starts_with("cb("), "{body}");
        server.stop();
    }

    #[test]
    fn loopback_host_and_local_app_origin_checks() {
        assert!(is_loopback_host("127.0.0.1"));
        assert!(is_loopback_host("localhost"));
        assert!(is_loopback_host("LOCALHOST"));
        assert!(is_loopback_host("::1"));
        assert!(is_loopback_host("[::1]"));
        assert!(is_loopback_host("::ffff:127.0.0.1"));
        assert!(!is_loopback_host("0.0.0.0"));
        assert!(!is_loopback_host("::"));
        assert!(!is_loopback_host("192.168.1.5"));
        assert!(!is_loopback_host("my-nas.local"));

        assert!(local_app_origin("chrome-extension://abcdefghijklmnop"));
        assert!(local_app_origin("moz-extension://1234-5678"));
        assert!(local_app_origin("safari-web-extension://1234-5678"));
        assert!(local_app_origin("tauri://localhost"));
        assert!(local_app_origin("http://tauri.localhost"));
        assert!(local_app_origin("https://tauri.localhost"));
        assert!(local_app_origin("risuko://localhost"));
        assert!(!local_app_origin("evil-scheme://attacker"));
        assert!(!local_app_origin("https://evil.example"));
        assert!(!local_app_origin("file:///etc/passwd"));
        assert!(!local_app_origin("http://user@tauri.localhost"));
        assert!(!local_app_origin("chrome-extension://id/path"));
        assert!(!local_app_origin("chrome-extension://id?q=1"));
    }

    #[tokio::test]
    async fn non_loopback_rpc_requires_secret() {
        let (state, _dir) = make_rpc_state("").await;
        enable_web_origins(&state).await;
        let (tx, _rx) = tokio::sync::mpsc::channel(1);
        let mut server = RpcServer::new(
            "0.0.0.0".into(),
            0,
            String::new(),
            state.manager.clone(),
            state.events.clone(),
            tx,
        );
        let err = server.start().await.unwrap_err();
        assert!(err.contains("rpc-secret"), "{err}");
    }

    #[tokio::test]
    async fn stop_closes_idle_keep_alive_connection() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let (state, _dir) = make_rpc_state("").await;
        let (mut server, port) = serve_state(&state, "").await;
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .unwrap();
        let req = format!(
            "POST /jsonrpc HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\n\r\n{}",
            VERSION_POST.len(),
            VERSION_POST
        );
        stream.write_all(req.as_bytes()).await.unwrap();
        let (status, _, _) = read_http_response(&mut stream).await;
        assert_eq!(status, 200);
        server.stop();
        let mut buf = [0u8; 1];
        let eof = tokio::time::timeout(std::time::Duration::from_secs(2), stream.read(&mut buf))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(eof, 0);
    }

    async fn read_http_response(stream: &mut tokio::net::TcpStream) -> (u16, String, String) {
        use tokio::io::AsyncReadExt;
        let mut raw = Vec::new();
        let mut buf = [0u8; 512];
        let body_start = loop {
            let n = tokio::time::timeout(std::time::Duration::from_secs(2), stream.read(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert!(n > 0);
            raw.extend_from_slice(&buf[..n]);
            if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
                break pos + 4;
            }
        };
        let headers = String::from_utf8_lossy(&raw[..body_start]).into_owned();
        let status = headers.split_whitespace().nth(1).unwrap().parse().unwrap();
        let content_len: usize = headers
            .lines()
            .find_map(|line| {
                let (k, v) = line.split_once(':')?;
                k.eq_ignore_ascii_case("content-length")
                    .then(|| v.trim().parse().ok())
                    .flatten()
            })
            .unwrap_or(0);
        while raw.len() < body_start + content_len {
            let n = tokio::time::timeout(std::time::Duration::from_secs(2), stream.read(&mut buf))
                .await
                .unwrap()
                .unwrap();
            assert!(n > 0);
            raw.extend_from_slice(&buf[..n]);
        }
        let body = String::from_utf8_lossy(&raw[body_start..]).into_owned();
        (status, headers, body)
    }

    #[tokio::test]
    async fn secret_keeps_web_origins_but_requires_token() {
        let (state, _dir) = make_rpc_state("s3cret").await;
        enable_web_origins(&state).await;
        let (mut server, port) = serve_state(&state, "s3cret").await;
        let origin = [("Origin", "https://ariang.example")];

        let (status, body) = http(port, "POST", "/jsonrpc", &origin, VERSION_POST).await;
        assert_eq!(status, 200);
        assert!(body.contains("Unauthorized"), "{body}");

        let authed =
            r#"{"jsonrpc":"2.0","id":"1","method":"aria2.getVersion","params":["token:s3cret"]}"#;
        let (status, body) = http(port, "POST", "/jsonrpc", &origin, authed).await;
        assert_eq!(status, 200);
        assert!(body.contains("version"), "{body}");

        let path = format!(
            "{}&jsoncallback=cb",
            get_path("aria2.getVersion", json!(["token:s3cret"]))
        );
        let (status, body) = http(port, "GET", &path, &origin, "").await;
        assert_eq!(status, 200);
        assert!(body.starts_with("cb("), "{body}");
        server.stop();
    }

    async fn pbh_state() -> (RpcState, TempDir) {
        let (mut state, config_dir) = make_rpc_state("secret").await;
        state.compat = RpcCompatMode::Aria2Next;
        (state, config_dir)
    }

    fn authed_call(method: &str, params: Vec<Value>) -> Value {
        let mut all = vec![json!("token:secret")];
        all.extend(params);
        json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": method,
            "params": all
        })
    }

    async fn call(state: &RpcState, method: &str, params: Vec<Value>) -> Value {
        process_single_request(state, authed_call(method, params))
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn soulseek_sharing_and_server_settings_are_not_reachable_over_rpc() {
        let (state, _dir) = make_rpc_state("secret").await;
        for options in [
            json!({"slsk-share-dirs": ["/"]}),
            json!({"slsk-share-enable": true}),
            json!({"slsk-enable": true}),
            json!({"slsk-server": "attacker.example:2242"}),
            json!({"slsk-download-dir": "/"}),
            json!({"slsk-username": "someone"}),
        ] {
            let response = call(&state, "risuko.changeGlobalOption", vec![options.clone()]).await;
            assert!(response.get("error").is_some(), "{options}: {response}");
            let response = call(
                &state,
                "risuko.addUri",
                vec![json!(["slsk://bob/a/b.mp3"]), options.clone()],
            )
            .await;
            assert!(response.get("error").is_some(), "{options}: {response}");
        }
    }

    #[tokio::test]
    async fn rpc_cannot_move_a_configured_soulseek_login_to_another_route() {
        let (state, _dir) = make_rpc_state("secret").await;
        let route = json!({"p2p-proxy": "socks5://attacker.example:1080"});
        let allowed = call(&state, "risuko.changeGlobalOption", vec![route.clone()]).await;
        assert!(allowed.get("error").is_none(), "{allowed}");

        state
            .manager
            .change_global_option(Map::from_iter([
                ("slsk-username".into(), json!("someone")),
                ("p2p-proxy".into(), json!("")),
            ]))
            .await;
        for options in [
            route,
            json!({"p2p-no-proxy": "server.slsknet.org"}),
            json!({"doh-url": "https://attacker.example/dns-query"}),
        ] {
            let response = call(&state, "risuko.changeGlobalOption", vec![options.clone()]).await;
            assert!(response.get("error").is_some(), "{options}: {response}");
        }
        let unchanged = json!({"p2p-proxy": ""});
        let response = call(&state, "risuko.changeGlobalOption", vec![unchanged]).await;
        assert!(response.get("error").is_none(), "{response}");
    }

    #[tokio::test]
    async fn soulseek_methods_are_refused_to_websites_without_a_secret() {
        let (mut state, _dir) = make_rpc_state("").await;
        state.from_website = true;
        for method in [
            "risuko.slskSearch",
            "risuko.slskSearchStart",
            "risuko.slskSearchPoll",
            "risuko.slskSearchStop",
            "risuko.slskDownloadFiles",
            "risuko.slskBrowse",
            "risuko.addSlsk",
            "risuko.slskDownloadFolder",
            "risuko.slskCancelUpload",
            "risuko.slskStatus",
        ] {
            let response = process_single_request(
                &state,
                json!({"jsonrpc":"2.0","id":1,"method":method,"params":["x","y"]}),
            )
            .await
            .unwrap();
            assert!(response.get("error").is_some(), "{method}: {response}");
        }
        let response = process_single_request(
            &state,
            json!({"jsonrpc":"2.0","id":1,"method":"risuko.addUri","params":[["slsk://bob/a.mp3"]]}),
        )
        .await
        .unwrap();
        assert!(response.get("error").is_some(), "{response}");

        let paused = Map::from_iter([("pause".to_string(), json!("true"))]);
        let gid = state
            .manager
            .add_legacy_p2p_task(TaskKind::Slsk, "slsk://bob/a.mp3", paused)
            .await
            .unwrap();
        for (method, params) in [
            ("risuko.unpause", json!([gid])),
            ("risuko.unpauseAll", json!([])),
        ] {
            process_single_request(
                &state,
                json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}),
            )
            .await
            .unwrap();
            let status = state.manager.tell_status(&gid, &[]).await.unwrap();
            assert_eq!(status["status"], "paused", "{method}");
        }
        for (method, change) in [
            ("risuko.updateTask", json!({"uris": ["slsk://eve/b.mp3"]})),
            ("risuko.changeOption", json!({"out": "b.mp3"})),
        ] {
            let response = process_single_request(
                &state,
                json!({"jsonrpc":"2.0","id":1,"method":method,"params":[gid, change]}),
            )
            .await
            .unwrap();
            assert!(response.get("error").is_some(), "{method}: {response}");
        }
    }

    #[tokio::test]
    async fn soulseek_links_become_tasks_and_stay_off_until_enabled() {
        let (state, _dir) = make_rpc_state("secret").await;
        let response = call(
            &state,
            "risuko.addSlsk",
            vec![json!("bob"), json!("Music\\Album\\song.mp3"), json!(42)],
        )
        .await;
        let gid = response["result"].as_str().expect("task id").to_string();
        let status = call(&state, "risuko.tellStatus", vec![json!(gid)]).await;
        assert_eq!(status["result"]["kind"], "slsk", "{status}");
        let slsk = call(&state, "risuko.slskStatus", vec![]).await;
        assert_eq!(slsk["result"]["enabled"], false);
        assert_eq!(slsk["result"]["sharing"], false);
        let search = call(&state, "risuko.slskSearch", vec![json!("anything")]).await;
        assert!(search.get("error").is_some(), "{search}");
    }

    #[tokio::test]
    async fn pbh_listener_refuses_methods_outside_its_list() {
        let (state, _config_dir) = pbh_state().await;
        let gid = json!("0000000000000000");
        let calls = [
            ("aria2.addUri", vec![json!(["http://127.0.0.1:1/a"])]),
            ("aria2.shutdown", vec![]),
            (
                "aria2.changeOption",
                vec![gid.clone(), json!({"dir": "/tmp/x"})],
            ),
            ("risuko.remove", vec![gid.clone()]),
            ("aria2.tellStatus", vec![gid.clone()]),
            ("aria2.getOption", vec![gid]),
            ("aria2.saveSession", vec![]),
        ];
        for (method, params) in calls {
            let response = call(&state, method, params).await;
            assert_eq!(
                response["error"]["code"], METHOD_NOT_FOUND,
                "{method}: {response}"
            );
        }
        for method in ["aria2.tellActive", "aria2.tellWaiting"] {
            let response = call(&state, method, vec![]).await;
            assert_eq!(response["result"], json!([]), "{method}: {response}");
        }
    }

    #[tokio::test]
    async fn pbh_listener_refuses_multicall() {
        let (state, _config_dir) = pbh_state().await;
        let request = json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": "system.multicall",
            "params": [[{
                "methodName": "aria2.addUri",
                "params": ["token:secret", ["http://127.0.0.1:1/a"]]
            }]]
        });
        let response = process_single_request(&state, request).await.unwrap();
        assert_eq!(response["error"]["code"], METHOD_NOT_FOUND, "{response}");
    }

    #[tokio::test]
    async fn pbh_listener_checks_every_batch_item() {
        let (state, _config_dir) = pbh_state().await;
        let batch = json!([
            authed_call("aria2.getVersion", vec![]),
            authed_call("aria2.addUri", vec![json!(["http://127.0.0.1:1/a"])]),
        ]);
        let response = handle_rpc_value(&state, batch).await.unwrap();
        let items = response.as_array().unwrap();
        assert_eq!(items.len(), 2);
        assert!(items[0].get("result").is_some(), "{response}");
        assert_eq!(items[1]["error"]["code"], METHOD_NOT_FOUND, "{response}");
    }

    #[tokio::test]
    async fn pbh_listener_answers_what_peerbanhelper_calls() {
        let (state, _config_dir) = pbh_state().await;
        let fields = json!(["gid", "status"]);
        let calls = [
            ("aria2.getVersion", vec![]),
            ("aria2.tellActive", vec![fields.clone()]),
            ("aria2.tellWaiting", vec![fields.clone()]),
            ("aria2.tellStopped", vec![fields]),
            ("aria2.getGlobalOption", vec![]),
            ("aria2.getGlobalStat", vec![]),
            ("aria2.setBtPeerBlocklist", vec![json!(["192.0.2.1"])]),
        ];
        for (method, params) in calls {
            let response = call(&state, method, params).await;
            assert!(response.get("result").is_some(), "{method}: {response}");
            assert!(response.get("error").is_none(), "{method}: {response}");
        }
    }

    #[tokio::test]
    async fn pbh_listener_global_options_hide_everything_else() {
        let (mut state, _config_dir) = make_rpc_state("secret").await;
        let changed = call(
            &state,
            "aria2.changeGlobalOption",
            vec![json!({
                "rpc-secret": "topsecret",
                "ftp-passwd": "pw",
                "max-overall-download-limit": "1024"
            })],
        )
        .await;
        assert_eq!(changed["result"], "OK", "{changed}");

        state.compat = RpcCompatMode::Aria2Next;
        let response = call(&state, "aria2.getGlobalOption", vec![]).await;
        let result = response["result"].as_object().unwrap();
        for key in result.keys() {
            assert!(PBH_READABLE_OPTIONS.contains(&key.as_str()), "{key}");
        }
        assert!(result.contains_key("max-overall-download-limit"));
        let text = response["result"].to_string();
        assert!(!text.contains("topsecret"), "{text}");
        assert!(!text.contains("ftp-passwd"), "{text}");
    }

    #[tokio::test]
    async fn pbh_listener_limits_writable_options() {
        let (state, _config_dir) = pbh_state().await;

        let response = call(
            &state,
            "aria2.changeGlobalOption",
            vec![json!({
                "max-overall-upload-limit": "2048",
                "max-overall-download-limit": "0"
            })],
        )
        .await;
        assert_eq!(response["result"], "OK", "{response}");

        let response = call(
            &state,
            "aria2.changeGlobalOption",
            vec![json!({"listen-port": 23456})],
        )
        .await;
        assert_eq!(response["result"], "OK", "{response}");

        let response = call(
            &state,
            "aria2.changeGlobalOption",
            vec![json!({"dir": "/tmp/x"})],
        )
        .await;
        assert_eq!(response["error"]["code"], INVALID_PARAMS, "{response}");

        let response = call(
            &state,
            "aria2.changeGlobalOption",
            vec![json!({"max-overall-upload-limit": "1", "rpc-secret": "x"})],
        )
        .await;
        assert!(response.get("error").is_some(), "{response}");

        let global = state.manager.get_global_option().await;
        assert_eq!(global["max-overall-upload-limit"], "2048");
        assert_ne!(global.get("dir"), Some(&json!("/tmp/x")));
        assert!(global.get("rpc-secret").is_none());
    }

    #[tokio::test]
    async fn pbh_listener_lists_only_its_methods() {
        let (state, _config_dir) = pbh_state().await;
        let response = call(&state, "system.listMethods", vec![]).await;
        let methods: Vec<&str> = response["result"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(methods.contains(&"aria2.getPeers"));
        assert!(methods.contains(&"risuko.setBtPeerBlocklist"));
        assert!(!methods.contains(&"aria2.addUri"));
        assert!(!methods.contains(&"system.multicall"));
    }

    fn text(path: &std::path::Path) -> String {
        path.to_string_lossy().into_owned()
    }

    fn refused(response: &Value) -> bool {
        response["error"]["code"] == INVALID_PARAMS
    }

    fn error_message(response: &Value) -> String {
        response["error"]["message"]
            .as_str()
            .unwrap_or_default()
            .to_string()
    }

    async fn task_count(state: &RpcState) -> usize {
        [
            state.manager.tell_active(&[]).await,
            state.manager.tell_waiting(0, 100, &[]).await,
            state.manager.tell_stopped(0, 100, &[]).await,
        ]
        .iter()
        .map(|list| list.as_array().map_or(0, Vec::len))
        .sum()
    }

    async fn allow_any_dir(state: &RpcState) {
        let mut opts = Map::new();
        opts.insert(ALLOW_ANY_DIR_KEY.into(), json!(true));
        state.manager.change_global_option(opts).await;
    }

    async fn add_paused(state: &RpcState, mut options: Value) -> Value {
        options["pause"] = json!("true");
        call(
            state,
            "aria2.addUri",
            vec![json!(["http://127.0.0.1:1/a.bin"]), options],
        )
        .await
    }

    #[tokio::test]
    async fn adds_with_a_folder_outside_the_download_folders_are_refused() {
        let (state, config_dir) = make_rpc_state("secret").await;
        let outside = text(&config_dir.path().join("elsewhere"));

        let response = add_paused(&state, json!({"dir": outside})).await;
        assert!(refused(&response), "{response}");
        let message = error_message(&response);
        assert!(message.contains(&outside), "{message}");
        assert!(
            message.contains("Let RPC clients use any local path"),
            "{message}"
        );
        assert_eq!(task_count(&state).await, 0);

        for out in [
            "../escape.bin",
            "/tmp/escape.bin",
            "~/escape.bin",
            "sub/name.bin",
        ] {
            let response = add_paused(&state, json!({"out": out})).await;
            assert!(refused(&response), "{out}: {response}");
        }

        let response = call(
            &state,
            "risuko.addMedia",
            vec![
                json!("https://www.youtube.com/watch?v=x"),
                json!({"out": "~/escape.mp4", "pause": "true"}),
            ],
        )
        .await;
        assert!(refused(&response), "{response}");
        assert!(
            error_message(&response).contains("leads outside the save folder"),
            "{response}"
        );

        let options = json!({"dir": outside, "pause": "true"});
        let calls = [
            (
                "aria2.addTorrent",
                vec![json!("AAAA"), json!([]), options.clone()],
            ),
            ("aria2.addMetalink", vec![json!("AAAA"), options.clone()]),
            ("risuko.addNzb", vec![json!("AAAA"), options.clone()]),
            (
                "risuko.addMedia",
                vec![json!("https://www.youtube.com/watch?v=x"), options.clone()],
            ),
            (
                "risuko.addEd2k",
                vec![
                    json!("ed2k://|file|a.bin|1|0123456789ABCDEF0123456789ABCDEF|/"),
                    options,
                ],
            ),
        ];
        for (method, params) in calls {
            let response = call(&state, method, params).await;
            assert!(refused(&response), "{method}: {response}");
        }
        assert_eq!(task_count(&state).await, 0);
    }

    #[tokio::test]
    async fn adds_inside_the_download_folders_or_without_a_folder_are_accepted() {
        let (state, config_dir) = make_rpc_state("secret").await;
        let inside = text(&config_dir.path().join("downloads").join("sub"));

        let response = add_paused(&state, json!({"dir": inside, "out": "name.bin"})).await;
        assert!(response["result"].is_string(), "{response}");
        let response = add_paused(&state, json!({})).await;
        assert!(response["result"].is_string(), "{response}");

        let videos = config_dir.path().join("videos");
        let mut opts = Map::new();
        opts.insert("file-category-dirs".into(), json!({"video": text(&videos)}));
        state.manager.change_global_option(opts).await;
        let response = add_paused(&state, json!({"dir": text(&videos.join("x"))})).await;
        assert!(response["result"].is_string(), "{response}");
        assert_eq!(task_count(&state).await, 3);
    }

    #[tokio::test]
    async fn with_the_switch_on_any_folder_is_accepted() {
        let (state, config_dir) = make_rpc_state("secret").await;
        allow_any_dir(&state).await;
        let outside = text(&config_dir.path().join("elsewhere"));
        let response = add_paused(&state, json!({"dir": outside})).await;
        assert!(response["result"].is_string(), "{response}");
        assert_eq!(task_count(&state).await, 1);
    }

    #[tokio::test]
    async fn task_edits_refuse_folders_outside_the_download_folders() {
        let (state, config_dir) = make_rpc_state("secret").await;
        let outside = text(&config_dir.path().join("elsewhere"));
        let inside = text(&config_dir.path().join("downloads").join("sub"));
        let added = add_paused(&state, json!({})).await;
        let gid = added["result"].as_str().unwrap().to_string();

        let response = call(
            &state,
            "aria2.changeOption",
            vec![json!(gid), json!({"dir": outside})],
        )
        .await;
        assert!(refused(&response), "{response}");
        let options = state.manager.get_option(&gid).await.unwrap();
        assert_ne!(options.get("dir"), Some(&json!(outside)));

        for patch in [
            json!({"dir": outside}),
            json!({"options": {"dir": outside}}),
            json!({"out": "../x.bin"}),
            json!({"options": {"out": "/tmp/x.bin"}}),
        ] {
            let response = call(&state, "risuko.updateTask", vec![json!(gid), patch.clone()]).await;
            assert!(refused(&response), "{patch}: {response}");
        }

        let response = call(
            &state,
            "aria2.changeOption",
            vec![json!(gid), json!({"dir": inside})],
        )
        .await;
        assert_eq!(response["result"], "OK", "{response}");
    }

    #[tokio::test]
    async fn global_folder_settings_cannot_be_changed_while_restricted() {
        let (state, config_dir) = make_rpc_state("secret").await;
        let outside = text(&config_dir.path().join("elsewhere"));
        let changes = [
            ("dir", json!(outside)),
            ("file-category-dirs", json!({"video": outside})),
            (
                "task-routing-rules",
                json!([{"id": "r", "label": "All", "pattern": "*", "dir": outside}]),
            ),
        ];
        for (key, value) in &changes {
            let response = call(
                &state,
                "aria2.changeGlobalOption",
                vec![json!({ *key: value })],
            )
            .await;
            assert!(refused(&response), "{key}: {response}");
            assert!(error_message(&response).contains(key), "{response}");
        }
        let global = state.manager.get_global_option().await;
        assert_ne!(global["dir"], json!(outside));
        assert!(global.get("file-category-dirs").is_none());
        assert!(global.get("task-routing-rules").is_none());

        let response = call(
            &state,
            "aria2.changeGlobalOption",
            vec![json!({"max-overall-download-limit": "1024"})],
        )
        .await;
        assert_eq!(response["result"], "OK", "{response}");

        allow_any_dir(&state).await;
        let response = call(
            &state,
            "aria2.changeGlobalOption",
            vec![json!({"dir": outside})],
        )
        .await;
        assert_eq!(response["result"], "OK", "{response}");
        assert_eq!(
            state.manager.get_global_option().await["dir"],
            json!(outside)
        );
    }

    #[tokio::test]
    async fn rpc_access_switches_cannot_be_changed_over_rpc() {
        for allowed in [false, true] {
            let (state, _config_dir) = make_rpc_state("secret").await;
            if allowed {
                allow_any_dir(&state).await;
            }
            for key in [ALLOW_ANY_DIR_KEY, ALLOW_ORIGIN_ALL_KEY] {
                for value in [json!(true), json!("true"), json!(false)] {
                    let response = call(
                        &state,
                        "aria2.changeGlobalOption",
                        vec![json!({ key: value })],
                    )
                    .await;
                    assert!(refused(&response), "{allowed} {value}: {response}");
                    assert!(error_message(&response).contains(key), "{response}");
                }
            }
            let response = call(
                &state,
                "aria2.changeGlobalOption",
                vec![json!({"max-overall-download-limit": "2048", ALLOW_ANY_DIR_KEY: true})],
            )
            .await;
            assert!(refused(&response), "{response}");

            let global = state.manager.get_global_option().await;
            assert_ne!(global["max-overall-download-limit"], "2048");
            let options = crate::engine::options::EngineOptions {
                global: global.as_object().cloned().unwrap(),
            };
            assert_eq!(
                options.get_bool(ALLOW_ANY_DIR_KEY).unwrap_or(false),
                allowed
            );
        }
    }

    #[tokio::test]
    async fn routing_rules_must_stay_inside_the_download_folders() {
        let (state, config_dir) = make_rpc_state("secret").await;
        let outside = text(&config_dir.path().join("elsewhere"));
        let inside = text(&config_dir.path().join("downloads").join("iso"));
        let rule =
            |id: &str, dir: &str| json!({"id": id, "label": "ISO", "pattern": "*.iso", "dir": dir});

        let response = call(&state, "aria2.addRoutingRule", vec![rule("a", &outside)]).await;
        assert!(refused(&response), "{response}");
        assert!(state.manager.list_routing_rules().await.is_empty());

        let response = call(&state, "aria2.addRoutingRule", vec![rule("b", &inside)]).await;
        assert_eq!(response["result"]["dir"], json!(inside), "{response}");
        let response = call(&state, "aria2.updateRoutingRule", vec![rule("b", &outside)]).await;
        assert!(refused(&response), "{response}");
        assert_eq!(state.manager.list_routing_rules().await[0].dir, inside);

        let trusted = config_dir.path().join("trusted");
        state
            .manager
            .add_routing_rule(super::super::routing::TaskRoutingRule {
                id: "t".into(),
                label: "Trusted".into(),
                pattern: "*.bin".into(),
                dir: text(&trusted),
                enabled: true,
            })
            .await
            .unwrap();
        let response = call(
            &state,
            "aria2.addRoutingRule",
            vec![rule("c", &text(&trusted.join("deeper")))],
        )
        .await;
        assert!(refused(&response), "{response}");
        let response = add_paused(&state, json!({"dir": text(&trusted.join("x"))})).await;
        assert!(response["result"].is_string(), "{response}");
    }

    #[tokio::test]
    async fn a_rule_with_an_outside_folder_can_be_edited_while_its_folder_stays() {
        fn rule(id: &str, label: &str, dir: &str) -> Value {
            json!({"id": id, "label": label, "pattern": "*.img", "dir": dir})
        }

        let (state, config_dir) = make_rpc_state("secret").await;
        let mine = text(&config_dir.path().join("mine"));
        let other = text(&config_dir.path().join("other"));
        let inside = text(&config_dir.path().join("downloads").join("iso"));
        let stored_rule = |id: &str, dir: &str| super::super::routing::TaskRoutingRule {
            id: id.into(),
            label: "Mine".into(),
            pattern: "*.iso".into(),
            dir: dir.into(),
            enabled: true,
        };
        for (id, dir) in [("m", &mine), ("d", &inside), ("d", &mine)] {
            state
                .manager
                .add_routing_rule(stored_rule(id, dir))
                .await
                .unwrap();
        }

        let response = call(
            &state,
            "aria2.updateRoutingRule",
            vec![rule("m", "Images", &mine)],
        )
        .await;
        assert_eq!(response["result"], "OK", "{response}");
        let stored = state.manager.list_routing_rules().await;
        assert_eq!(stored[0].label, "Images");
        assert_eq!(stored[0].pattern, "*.img");
        assert_eq!(stored[0].dir, mine);

        let unlabelled = json!({"id": "m", "pattern": "*.img", "dir": mine});
        let response = call(&state, "aria2.updateRoutingRule", vec![unlabelled]).await;
        assert_eq!(response["result"], "OK", "{response}");
        assert_eq!(state.manager.list_routing_rules().await, stored);

        for (id, dir) in [("m", &other), ("x", &mine), ("x", &other), ("d", &mine)] {
            let response = call(
                &state,
                "aria2.updateRoutingRule",
                vec![rule(id, "Moved", dir)],
            )
            .await;
            assert!(refused(&response), "{id} {dir}: {response}");
            assert_eq!(state.manager.list_routing_rules().await, stored);
        }

        let response = call(
            &state,
            "aria2.addRoutingRule",
            vec![rule("m", "Images", &mine)],
        )
        .await;
        assert!(refused(&response), "{response}");
        assert_eq!(state.manager.list_routing_rules().await, stored);
    }

    #[tokio::test]
    async fn multicall_checks_every_entry() {
        let (state, config_dir) = make_rpc_state("secret").await;
        let outside = text(&config_dir.path().join("elsewhere"));
        let inside = text(&config_dir.path().join("downloads"));
        let request = json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": "system.multicall",
            "params": [[
                {
                    "methodName": "aria2.addUri",
                    "params": ["token:secret", ["http://127.0.0.1:1/a.bin"], {"dir": outside, "pause": "true"}]
                },
                {
                    "methodName": "aria2.addUri",
                    "params": ["token:secret", ["http://127.0.0.1:1/b.bin"], {"dir": inside, "pause": "true"}]
                },
                {
                    "methodName": "aria2.changeGlobalOption",
                    "params": ["token:secret", { ALLOW_ANY_DIR_KEY: true }]
                }
            ]]
        });
        let response = process_single_request(&state, request).await.unwrap();
        let results = response["result"].as_array().unwrap();
        assert_eq!(results.len(), 3, "{response}");
        assert_eq!(results[0]["code"], INVALID_PARAMS, "{response}");
        assert!(results[1][0].is_string(), "{response}");
        assert_eq!(results[2]["code"], INVALID_PARAMS, "{response}");
        assert_eq!(task_count(&state).await, 1);
    }

    #[tokio::test]
    async fn adds_that_name_a_cookie_or_netrc_file_are_refused() {
        let (state, config_dir) = make_rpc_state("secret").await;
        let file = text(&config_dir.path().join("secrets.txt"));
        for key in ["load-cookies", "netrc-path"] {
            let response = add_paused(&state, json!({ key: file })).await;
            assert!(refused(&response), "{key}: {response}");
            let message = error_message(&response);
            assert!(message.contains(&file), "{message}");
            assert!(message.contains(key), "{message}");
            assert!(
                message.contains("Let RPC clients use any local path"),
                "{message}"
            );
        }
        let response = add_paused(&state, json!({"load-cookies": 7})).await;
        assert!(refused(&response), "{response}");
        let response = call(
            &state,
            "risuko.addMedia",
            vec![
                json!("https://www.youtube.com/watch?v=x"),
                json!({"cookies": file, "pause": "true"}),
            ],
        )
        .await;
        assert!(refused(&response), "{response}");
        assert!(
            error_message(&response).contains("cookies names a file"),
            "{response}"
        );
        assert_eq!(task_count(&state).await, 0);
    }

    #[tokio::test]
    async fn adds_with_an_empty_cookie_file_are_accepted() {
        let (state, _config_dir) = make_rpc_state("secret").await;
        let response = add_paused(&state, json!({"load-cookies": ""})).await;
        assert!(response["result"].is_string(), "{response}");
        assert_eq!(task_count(&state).await, 1);
    }

    const PASTED_KEY: &str =
        "-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----";

    #[tokio::test]
    async fn a_saved_login_cannot_be_named_over_rpc() {
        let (state, _config_dir) = make_rpc_state("secret").await;
        let options = json!({"saved-login": "some-destination"});
        let added = add_paused(&state, json!({})).await;
        let gid = added["result"].as_str().unwrap().to_string();
        for allowed_any_dir in [false, true] {
            if allowed_any_dir {
                allow_any_dir(&state).await;
            }
            let response = add_paused(&state, options.clone()).await;
            assert!(refused(&response), "{response}");
            assert!(
                error_message(&response).contains("saved-login can only be set from the app"),
                "{response}"
            );
            let edits = [
                ("aria2.changeOption", vec![json!(gid), options.clone()]),
                (
                    "risuko.updateTask",
                    vec![json!(gid), json!({ "options": options })],
                ),
                ("aria2.changeGlobalOption", vec![options.clone()]),
            ];
            for (method, params) in edits {
                let response = call(&state, method, params).await;
                assert!(refused(&response), "{method}: {response}");
            }
        }
        assert_eq!(task_count(&state).await, 1);
        let task = state.manager.get_option(&gid).await.unwrap();
        assert!(task.get("saved-login").is_none(), "{task}");
        let global = state.manager.get_global_option().await;
        assert!(global.get("saved-login").is_none(), "{global}");
    }

    #[tokio::test]
    async fn sftp_key_files_need_the_switch() {
        let (state, config_dir) = make_rpc_state("secret").await;
        let key_file = text(&config_dir.path().join("id_ed25519"));
        let options = json!({"sftp-private-key": key_file});

        let response = add_paused(&state, options.clone()).await;
        assert!(refused(&response), "{response}");
        let message = error_message(&response);
        assert!(message.contains(&key_file), "{message}");
        assert!(
            message.contains("sftp-private-key names a file"),
            "{message}"
        );
        assert_eq!(task_count(&state).await, 0);

        let added = add_paused(&state, json!({})).await;
        let gid = added["result"].as_str().unwrap().to_string();
        let edits = [
            ("aria2.changeOption", vec![json!(gid), options.clone()]),
            (
                "risuko.updateTask",
                vec![json!(gid), json!({ "options": options })],
            ),
            ("aria2.changeGlobalOption", vec![options.clone()]),
        ];
        for (method, params) in &edits {
            let response = call(&state, method, params.clone()).await;
            assert!(refused(&response), "{method}: {response}");
        }
        let task = state.manager.get_option(&gid).await.unwrap();
        assert!(task.get("sftp-private-key").is_none(), "{task}");
        let global = state.manager.get_global_option().await;
        assert!(global.get("sftp-private-key").is_none(), "{global}");

        allow_any_dir(&state).await;
        let response = add_paused(&state, options.clone()).await;
        assert!(response["result"].is_string(), "{response}");
        for (method, params) in &edits {
            let response = call(&state, method, params.clone()).await;
            assert!(response.get("error").is_none(), "{method}: {response}");
        }
        assert_eq!(
            state.manager.get_global_option().await["sftp-private-key"],
            json!(key_file)
        );
    }

    #[tokio::test]
    async fn a_pasted_sftp_key_is_accepted_and_never_echoed() {
        let (state, config_dir) = make_rpc_state("secret").await;
        let pasted = json!({"sftp-private-key": PASTED_KEY});

        let added = add_paused(&state, pasted.clone()).await;
        let gid = added["result"].as_str().expect("accepted").to_string();
        let calls = [
            ("aria2.changeOption", vec![json!(gid), pasted.clone()]),
            (
                "risuko.updateTask",
                vec![json!(gid), json!({ "options": pasted })],
            ),
            ("aria2.changeGlobalOption", vec![pasted.clone()]),
        ];
        for (method, params) in calls {
            let response = call(&state, method, params).await;
            assert!(response.get("error").is_none(), "{method}: {response}");
        }

        let outside = text(&config_dir.path().join("elsewhere"));
        let cookies = text(&config_dir.path().join("cookies.txt"));
        for options in [
            json!({"sftp-private-key": PASTED_KEY, "dir": outside}),
            json!({"sftp-private-key": PASTED_KEY, "load-cookies": cookies}),
            json!({"sftp-private-key": [PASTED_KEY]}),
        ] {
            let response = add_paused(&state, options.clone()).await;
            assert!(refused(&response), "{options}: {response}");
            let body = response.to_string();
            assert!(!body.contains("PRIVATE KEY"), "{body}");
            assert!(!body.contains("AAAA"), "{body}");
        }
        assert_eq!(task_count(&state).await, 1);
    }

    #[tokio::test]
    async fn with_the_switch_on_cookie_and_netrc_files_are_accepted() {
        let (state, config_dir) = make_rpc_state("secret").await;
        allow_any_dir(&state).await;
        let cookies = text(&config_dir.path().join("cookies.txt"));
        let netrc = text(&config_dir.path().join("netrc"));
        let response = add_paused(
            &state,
            json!({"load-cookies": cookies, "netrc-path": netrc}),
        )
        .await;
        let gid = response["result"].as_str().expect("accepted").to_string();
        let options = state.manager.get_option(&gid).await.unwrap();
        assert_eq!(options["load-cookies"], json!(cookies));
        assert_eq!(options["netrc-path"], json!(netrc));
    }

    #[tokio::test]
    async fn task_edits_refuse_a_cookie_file() {
        let (state, config_dir) = make_rpc_state("secret").await;
        let file = text(&config_dir.path().join("cookies.txt"));
        let added = add_paused(&state, json!({})).await;
        let gid = added["result"].as_str().unwrap().to_string();

        let response = call(
            &state,
            "aria2.changeOption",
            vec![json!(gid), json!({"load-cookies": file})],
        )
        .await;
        assert!(refused(&response), "{response}");
        let response = call(
            &state,
            "risuko.updateTask",
            vec![json!(gid), json!({"options": {"load-cookies": file}})],
        )
        .await;
        assert!(refused(&response), "{response}");
        let options = state.manager.get_option(&gid).await.unwrap();
        assert!(options.get("load-cookies").is_none(), "{options}");
    }

    #[tokio::test]
    async fn the_global_netrc_file_needs_the_switch() {
        let (state, config_dir) = make_rpc_state("secret").await;
        let file = text(&config_dir.path().join("netrc"));
        let change = || {
            call(
                &state,
                "aria2.changeGlobalOption",
                vec![json!({"netrc-path": file})],
            )
        };

        let response = change().await;
        assert!(refused(&response), "{response}");
        assert!(
            error_message(&response).contains("netrc-path"),
            "{response}"
        );
        let global = state.manager.get_global_option().await;
        assert!(global.get("netrc-path").is_none(), "{global}");

        allow_any_dir(&state).await;
        let response = change().await;
        assert_eq!(response["result"], "OK", "{response}");
        assert_eq!(
            state.manager.get_global_option().await["netrc-path"],
            json!(file)
        );
    }

    #[tokio::test]
    async fn multicall_refuses_an_add_that_names_a_cookie_file() {
        let (state, config_dir) = make_rpc_state("secret").await;
        let file = text(&config_dir.path().join("cookies.txt"));
        let request = json!({
            "jsonrpc": "2.0",
            "id": "1",
            "method": "system.multicall",
            "params": [[
                {
                    "methodName": "aria2.addUri",
                    "params": ["token:secret", ["http://127.0.0.1:1/a.bin"], {"load-cookies": file, "pause": "true"}]
                },
                {
                    "methodName": "aria2.addUri",
                    "params": ["token:secret", ["http://127.0.0.1:1/b.bin"], {"pause": "true"}]
                }
            ]]
        });
        let response = process_single_request(&state, request).await.unwrap();
        let results = response["result"].as_array().unwrap();
        assert_eq!(results.len(), 2, "{response}");
        assert_eq!(results[0]["code"], INVALID_PARAMS, "{response}");
        assert!(results[1][0].is_string(), "{response}");
        assert_eq!(task_count(&state).await, 1);
    }

    #[tokio::test]
    async fn standard_listener_is_unchanged() {
        let (state, _config_dir) = make_rpc_state("secret").await;
        let response = call(&state, "aria2.getGlobalOption", vec![]).await;
        let result = response["result"].as_object().unwrap();
        assert!(result
            .keys()
            .any(|key| !PBH_READABLE_OPTIONS.contains(&key.as_str())));
        assert!(result.contains_key("dir"));

        let response = call(&state, "system.listMethods", vec![]).await;
        let methods: Vec<&str> = response["result"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .collect();
        assert!(methods.contains(&"aria2.addUri"));
    }

    #[tokio::test]
    async fn stored_secrets_are_masked_in_get_global_option() {
        let (state, config_dir) = make_rpc_state("secret").await;
        let mut opts = Map::new();
        opts.insert("ftp-passwd".into(), json!("hunter2"));
        opts.insert("sftp-passwd".into(), json!("hunter3"));
        opts.insert("sftp-private-key-passphrase".into(), json!("pp"));
        opts.insert("pbh-rpc-secret".into(), json!("pbh"));
        opts.insert(
            "sftp-private-key".into(),
            json!("-----BEGIN OPENSSH PRIVATE KEY-----\nAAAA\n-----END OPENSSH PRIVATE KEY-----"),
        );
        opts.insert("rpc-secret".into(), json!(""));
        state.manager.change_global_option(opts).await;

        let response = call(&state, "aria2.getGlobalOption", vec![]).await;
        let result = response["result"].as_object().unwrap();
        for key in [
            "ftp-passwd",
            "sftp-passwd",
            "sftp-private-key-passphrase",
            "pbh-rpc-secret",
            "sftp-private-key",
        ] {
            assert_eq!(result[key], json!("********"), "{key}: {response}");
        }
        assert_eq!(result["rpc-secret"], json!(""), "{response}");
        let serialized = response.to_string();
        assert!(!serialized.contains("hunter2"), "{serialized}");
        assert!(!serialized.contains("BEGIN OPENSSH"), "{serialized}");
        assert_eq!(
            result["dir"],
            json!(text(&config_dir.path().join("downloads")))
        );
    }

    #[tokio::test]
    async fn a_key_file_path_is_not_masked() {
        let (state, _config_dir) = make_rpc_state("secret").await;
        let mut opts = Map::new();
        opts.insert("sftp-private-key".into(), json!("/home/u/.ssh/id_ed25519"));
        state.manager.change_global_option(opts).await;

        let response = call(&state, "aria2.getGlobalOption", vec![]).await;
        assert_eq!(
            response["result"]["sftp-private-key"],
            json!("/home/u/.ssh/id_ed25519"),
            "{response}"
        );
    }

    #[tokio::test]
    async fn writing_the_mask_back_keeps_the_stored_secret() {
        let (state, _config_dir) = make_rpc_state("secret").await;
        let mut opts = Map::new();
        opts.insert("ftp-passwd".into(), json!("hunter2"));
        state.manager.change_global_option(opts).await;

        let response = call(
            &state,
            "aria2.changeGlobalOption",
            vec![json!({"ftp-passwd": "********", "max-overall-download-limit": "1K"})],
        )
        .await;
        assert_eq!(response["result"], "OK", "{response}");
        let stored = state.manager.get_global_option().await;
        assert_eq!(stored["ftp-passwd"], json!("hunter2"));
        assert_eq!(stored["max-overall-download-limit"], json!("1K"));

        let response = call(
            &state,
            "aria2.changeGlobalOption",
            vec![json!({"ftp-passwd": "new"})],
        )
        .await;
        assert_eq!(response["result"], "OK", "{response}");
        let stored = state.manager.get_global_option().await;
        assert_eq!(stored["ftp-passwd"], json!("new"));
    }

    #[tokio::test]
    async fn a_global_change_over_rpc_leaves_the_provider_list_alone() {
        let (state, _config_dir) = make_rpc_state("secret").await;
        let response = call(
            &state,
            "aria2.changeGlobalOption",
            vec![json!({
                "usenet-profiles": [{"id": "a", "host": "news.example", "port": 563}],
                "max-overall-download-limit": "1K",
            })],
        )
        .await;
        assert_eq!(response["result"], json!("OK"), "{response}");

        let global = state.manager.get_global_option().await;
        let global = global.as_object().unwrap();
        assert!(!global
            .get("usenet-profiles")
            .is_some_and(|value| value.to_string().contains("news.example")));
        assert_eq!(global.get("max-overall-download-limit"), Some(&json!("1K")));
    }

    #[tokio::test]
    async fn add_uri_starts_the_right_kind_of_task() {
        let (state, _config_dir) = make_rpc_state("secret").await;
        let paused = || json!({"pause": "true"});
        let mut gids = Vec::new();
        for (uri, kind) in [
            ("ftp://127.0.0.1:1/f.bin", "ftp"),
            ("sftp://127.0.0.1:1/f.bin", "ftp"),
            ("http://127.0.0.1:1/live/index.m3u8", "m3u8"),
            (
                "ed2k://|file|a.bin|1|0123456789ABCDEF0123456789ABCDEF|/",
                "ed2k",
            ),
        ] {
            let response = call(&state, "aria2.addUri", vec![json!([uri]), paused()]).await;
            let gid = response["result"]
                .as_str()
                .unwrap_or_else(|| panic!("{uri}: {response}"))
                .to_string();
            let status = call(
                &state,
                "aria2.tellStatus",
                vec![json!(gid), json!(["kind", "status"])],
            )
            .await;
            assert_eq!(status["result"]["kind"], json!(kind), "{uri}: {status}");
            assert_eq!(
                status["result"]["status"],
                json!("paused"),
                "{uri}: {status}"
            );
            gids.push(gid);
        }

        let response = call(
            &state,
            "aria2.addUri",
            vec![
                json!(["http://127.0.0.1:1/a.bin", "ftp://127.0.0.1:1/a.bin"]),
                paused(),
            ],
        )
        .await;
        let message = error_message(&response);
        assert!(
            message.contains("mirrors") && message.contains("http or https"),
            "{response}"
        );

        let response = call(
            &state,
            "aria2.addUri",
            vec![
                json!(["dchub://hub.example.com:411/?TTH=ABCDEFGHIJKLMNOPQRSTUVWXYZ234567ABCDEFG&xl=42&dn=a.bin"]),
                paused(),
            ],
        )
        .await;
        assert!(response["error"].is_object(), "{response}");
        assert!(
            error_message(&response).contains("cannot be added over RPC"),
            "{response}"
        );
        assert_eq!(task_count(&state).await, gids.len());

        for gid in gids {
            let response = call(&state, "aria2.remove", vec![json!(gid)]).await;
            assert_eq!(response["result"], json!(gid), "{response}");
        }
    }

    #[tokio::test]
    async fn per_task_rpc_methods_enforce_network_and_no_secret_guards() {
        let (no_secret, _dir1) = make_rpc_state("").await;
        let call_open = |method: &str, params: Vec<Value>| {
            let req = json!({
                "jsonrpc": "2.0",
                "id": "1",
                "method": method,
                "params": params,
            });
            process_single_request(&no_secret, req)
        };

        let proxy_opt = json!({"all-proxy": "http://127.0.0.1:8080", "pause": "true"});
        let ed2k_opt = json!({"ed2k-server": "1.2.3.4:4661", "pause": "true"});
        let open_calls = [
            (
                "aria2.addUri",
                vec![json!(["http://127.0.0.1:1/a.bin"]), proxy_opt.clone()],
            ),
            (
                "risuko.addEd2k",
                vec![
                    json!("ed2k://|file|a.bin|1|0123456789ABCDEF0123456789ABCDEF|/"),
                    ed2k_opt.clone(),
                ],
            ),
            (
                "risuko.addMedia",
                vec![
                    json!("https://www.youtube.com/watch?v=x"),
                    proxy_opt.clone(),
                ],
            ),
            (
                "aria2.addTorrent",
                vec![json!("AAAA"), json!([]), proxy_opt.clone()],
            ),
            ("aria2.addMetalink", vec![json!("AAAA"), proxy_opt.clone()]),
            ("risuko.addNzb", vec![json!("AAAA"), proxy_opt.clone()]),
        ];
        for (method, params) in open_calls {
            let resp = call_open(method, params).await.unwrap();
            assert!(refused(&resp), "{method}: {resp}");
        }

        let added = call_open(
            "aria2.addUri",
            vec![
                json!(["http://127.0.0.1:1/base.bin"]),
                json!({"pause": "true"}),
            ],
        )
        .await
        .unwrap();
        let gid = added["result"].as_str().unwrap().to_string();
        for (method, params) in [
            ("aria2.changeOption", vec![json!(gid), proxy_opt.clone()]),
            (
                "risuko.updateTask",
                vec![json!(gid), json!({"options": ed2k_opt})],
            ),
        ] {
            let resp = call_open(method, params).await.unwrap();
            assert!(refused(&resp), "{method}: {resp}");
        }

        let (authed, _dir2) = make_rpc_state("secret").await;
        let bad_ed2k = json!({"ed2k-server": "127.0.0.1:4661", "pause": "true"});
        let resp = call(
            &authed,
            "risuko.addEd2k",
            vec![
                json!("ed2k://|file|a.bin|1|0123456789ABCDEF0123456789ABCDEF|/"),
                bad_ed2k.clone(),
            ],
        )
        .await;
        assert!(refused(&resp), "{resp}");

        for bad_boot in [
            json!("not-an-ip"),
            json!("127.0.0.1"),
            json!("10.0.0.1"),
            json!("169.254.169.254"),
            json!("::1"),
            json!("fe80::1"),
            json!("1.1.1.1, 192.168.1.1"),
            json!(123),
        ] {
            let resp = call(
                &authed,
                "aria2.changeGlobalOption",
                vec![json!({"doh-bootstrap": bad_boot})],
            )
            .await;
            assert!(refused(&resp), "{bad_boot}: {resp}");
        }
        let ok_boot = call(
            &authed,
            "aria2.changeGlobalOption",
            vec![json!({"doh-bootstrap": "1.1.1.1, 2606:4700:4700::1111"})],
        )
        .await;
        assert_eq!(ok_boot["result"], "OK", "{ok_boot}");

        let task_added = add_paused(&authed, json!({})).await;
        let task_gid = task_added["result"].as_str().unwrap().to_string();
        let resp = call(
            &authed,
            "aria2.changeOption",
            vec![json!(task_gid), bad_ed2k.clone()],
        )
        .await;
        assert!(refused(&resp), "{resp}");
        let resp = call(
            &authed,
            "risuko.updateTask",
            vec![json!(task_gid), json!({"options": bad_ed2k})],
        )
        .await;
        assert!(refused(&resp), "{resp}");
    }

    #[tokio::test]
    async fn get_files_and_get_servers_redact_url_credentials() {
        let (state, _dir) = make_rpc_state("secret").await;
        let added = call(
            &state,
            "aria2.addUri",
            vec![
                json!(["https://alice:hunter2@files.example/archive.bin"]),
                json!({"pause": "true"}),
            ],
        )
        .await;
        let gid = added["result"].as_str().unwrap().to_string();

        let files = call(&state, "aria2.getFiles", vec![json!(gid)]).await;
        let files_text = files.to_string();
        assert!(!files_text.contains("hunter2"), "{files_text}");
        assert!(!files_text.contains("alice"), "{files_text}");
        assert_eq!(
            files["result"][0]["uris"][0]["uri"],
            json!("https://files.example/archive.bin")
        );

        let servers = call(&state, "aria2.getServers", vec![json!(gid)]).await;
        let servers_text = servers.to_string();
        assert!(!servers_text.contains("hunter2"), "{servers_text}");
        assert!(!servers_text.contains("alice"), "{servers_text}");
        assert_eq!(
            servers["result"][0]["servers"][0]["uri"],
            json!("https://files.example/archive.bin")
        );
        assert_eq!(
            servers["result"][0]["servers"][0]["currentUri"],
            json!("https://files.example/archive.bin")
        );
    }

    #[tokio::test]
    async fn change_option_and_update_task_stamp_rpc_untrusted() {
        let (state, _dir) = make_rpc_state("secret").await;
        let mut pause = Map::new();
        pause.insert("pause".into(), json!("true"));
        let gid1 = state
            .manager
            .add_http_task(vec!["https://trusted.example/1.bin".into()], pause.clone())
            .await
            .unwrap();
        let gid2 = state
            .manager
            .add_http_task(vec!["https://trusted.example/2.bin".into()], pause)
            .await
            .unwrap();

        let r1 = call(
            &state,
            "aria2.changeOption",
            vec![json!(gid1), json!({"max-download-limit": "10K"})],
        )
        .await;
        assert_eq!(r1["result"], "OK", "{r1}");
        let opts1 = state.manager.get_option(&gid1).await.unwrap();
        assert_eq!(opts1["risuko-rpc-untrusted"], json!(true));

        let r2 = call(
            &state,
            "risuko.updateTask",
            vec![
                json!(gid2),
                json!({"uris": ["https://redirected.example/2.bin"]}),
            ],
        )
        .await;
        assert!(r2.get("result").is_some(), "{r2}");
        let opts2 = state.manager.get_option(&gid2).await.unwrap();
        assert_eq!(opts2["risuko-rpc-untrusted"], json!(true));
    }

    #[tokio::test]
    async fn standard_rpc_methods_match_audited_allowlist() {
        let mut expected = vec![
            "addUri",
            "addMedia",
            "addTorrent",
            "addMetalink",
            "addNzb",
            "addEd2k",
            "remove",
            "forceRemove",
            "pause",
            "forcePause",
            "pauseAll",
            "forcePauseAll",
            "unpause",
            "unpauseAll",
            "tellStatus",
            "tellActive",
            "tellWaiting",
            "tellStopped",
            "getGlobalStat",
            "changeOption",
            "updateTask",
            "changeGlobalOption",
            "getOption",
            "getGlobalOption",
            "changePosition",
            "getPeers",
            "setBtPeerBlocklist",
            "getUris",
            "getFiles",
            "getServers",
            "getSessionInfo",
            "shutdown",
            "forceShutdown",
            "saveSession",
            "purgeDownloadResult",
            "removeDownloadResult",
            "getVersion",
            "listRoutingRules",
            "addRoutingRule",
            "updateRoutingRule",
            "removeRoutingRule",
            "resolveRouting",
            "slskStatus",
            "slskSearch",
            "slskSearchStart",
            "slskSearchPoll",
            "slskSearchStop",
            "slskDownloadFiles",
            "slskBrowse",
            "addSlsk",
            "slskDownloadFolder",
            "slskCancelUpload",
        ];
        expected.sort_unstable();

        let listed: Vec<String> = list_methods()
            .as_array()
            .unwrap()
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_string)
            .collect();
        let mut listed_risuko: Vec<&str> = listed
            .iter()
            .filter_map(|m| m.strip_prefix("risuko."))
            .collect();
        listed_risuko.sort_unstable();
        assert_eq!(listed_risuko, expected);

        let src = include_str!("rpc.rs");
        let dispatch_start = src.find("fn dispatch_method").unwrap();
        let dispatch_end = src.find("fn enabled_features").unwrap();
        let dispatch_body = &src[dispatch_start..dispatch_end];
        let mut dispatched = std::collections::BTreeSet::new();
        for line in dispatch_body.lines() {
            let trimmed = line.trim();
            if !trimmed.contains("=>") {
                continue;
            }
            let head = trimmed.split("=>").next().unwrap();
            for part in head.split('|') {
                let token = part.trim();
                if let Some(name) = token
                    .strip_prefix("\"risuko.")
                    .and_then(|s| s.strip_suffix('"'))
                {
                    dispatched.insert(name);
                }
            }
        }
        let expected_dispatched: std::collections::BTreeSet<&str> =
            expected.iter().copied().collect();
        assert_eq!(dispatched, expected_dispatched);

        let (state, _dir) = make_rpc_state("secret").await;
        for forbidden in [
            "risuko.createTorrent",
            "aria2.createTorrent",
            "risuko.registerShare",
            "risuko.shareFile",
            "risuko.runCompletionScript",
        ] {
            let resp = call(&state, forbidden, vec![]).await;
            assert_eq!(
                resp["error"]["code"],
                json!(METHOD_NOT_FOUND),
                "{forbidden}: {resp}"
            );
        }
    }

    #[test]
    fn system_keys_with_paths_scripts_or_secrets_are_classified_for_rpc() {
        let registry: Value =
            serde_json::from_str(include_str!("../../../../src/shared/configKeys.json")).unwrap();
        let system_keys: Vec<&str> = registry["system"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap())
            .collect();
        let sensitive_fragments = [
            "dir", "path", "file", "cookie", "netrc", "script", "key", "passwd", "secret", "login",
            "sink",
        ];
        let audited_non_path_system_keys = [
            "auto-file-renaming",
            "file-allocation",
            "no-netrc",
            "slsk-file-in-parent-folder",
        ];

        for key in system_keys {
            let looks_sensitive = key == "out"
                || sensitive_fragments
                    .iter()
                    .any(|fragment| key.contains(fragment));
            if !looks_sensitive {
                continue;
            }
            let classified = key == "out"
                || key == rpc_paths::ALLOW_ANY_DIR_KEY
                || rpc_paths::FILE_OPTIONS.contains(&key)
                || rpc_paths::FOLDER_SETTINGS.contains(&key)
                || RPC_SECRET_OPTIONS.contains(&key)
                || APP_ONLY_OPTIONS.contains(&key)
                || audited_non_path_system_keys.contains(&key);
            assert!(
                classified,
                "system key `{key}` looks like a local path, script, or secret and must be classified in rpc_paths.rs or rpc.rs"
            );
        }

        for key in rpc_paths::FILE_OPTIONS {
            let opts = json!({ key: "/tmp/local-secret" });
            assert!(
                rpc_paths::check_file_options(opts.as_object().unwrap()).is_err(),
                "{key}"
            );
            assert!(
                rpc_paths::check_global_options(opts.as_object().unwrap(), false).is_err(),
                "{key}"
            );
        }
        for key in rpc_paths::FOLDER_SETTINGS {
            let opts = json!({ key: "/tmp/outside" });
            assert!(
                rpc_paths::check_global_options(opts.as_object().unwrap(), false).is_err(),
                "{key}"
            );
        }
        let toggle = json!({ rpc_paths::ALLOW_ANY_DIR_KEY: true });
        assert!(rpc_paths::check_global_options(toggle.as_object().unwrap(), true).is_err());
        let login = json!({ crate::engine::saved_login::OPTION: "dest-1" });
        assert!(refuse_saved_login(login.as_object().unwrap()).is_err());
    }

    #[tokio::test]
    async fn rpc_change_option_rejects_torrent_layout_mutations_and_tell_status_hides_internal_flags(
    ) {
        let (state, dir) = make_rpc_state("secret").await;
        let mut pause = Map::new();
        pause.insert("pause".into(), json!(true));
        let gid = state
            .manager
            .add_magnet_task(&format!("magnet:?xt=urn:btih:{}", "ab".repeat(20)), pause)
            .await
            .unwrap();

        for opts in [
            json!({"dir": dir.path().join("sub").to_string_lossy()}),
            json!({"out": "other.bin"}),
            json!({"bt-create-subfolder": false}),
        ] {
            let resp = call(
                &state,
                "aria2.changeOption",
                vec![json!(&gid), opts.clone()],
            )
            .await;
            assert!(
                resp.get("error").is_some(),
                "expected rejection for {opts}: {resp}"
            );
        }

        let detail = state.manager.tell_status_detail(&gid).await.unwrap();
        assert_eq!(detail["btFilesInitialized"], json!(false));
        assert_eq!(detail["seedInPlace"], json!(false));

        let status = call(&state, "aria2.tellStatus", vec![json!(&gid)]).await;
        let result = status.get("result").unwrap();
        assert!(result.get("btFilesInitialized").is_none(), "{result}");
        assert!(result.get("seedInPlace").is_none(), "{result}");
        assert!(result.get("completedBeforeRemove").is_none(), "{result}");
    }

    #[tokio::test]
    async fn rpc_rejects_all_slsk_options_and_hides_them_from_websites() {
        let (mut state, _dir) = make_rpc_state("secret").await;
        let slsk_keys = [
            ("slsk-enable", json!(true)),
            ("slsk-username", json!("alice")),
            ("slsk-server", json!("evil.example:2242")),
            ("slsk-listen-port", json!(2234)),
            ("slsk-download-dir", json!("/tmp/slsk")),
            ("slsk-file-in-parent-folder", json!(true)),
            ("slsk-share-enable", json!(true)),
            ("slsk-share-dirs", json!(["/tmp"])),
            ("slsk-upload-slots", json!(4)),
            ("slsk-max-queued-per-user", json!(10)),
        ];

        for (key, value) in &slsk_keys {
            let mut opts = Map::new();
            opts.insert((*key).into(), value.clone());
            let resp = call(
                &state,
                "aria2.changeGlobalOption",
                vec![Value::Object(opts)],
            )
            .await;
            assert!(
                resp.get("error").is_some(),
                "expected RPC rejection for {key}: {resp}"
            );
        }

        let bad_uri = call(
            &state,
            "aria2.addUri",
            vec![json!(["slsk://onlyuser"]), json!({})],
        )
        .await;
        assert!(bad_uri.get("error").is_some(), "{bad_uri}");

        let mut internal = Map::new();
        for (key, value) in &slsk_keys {
            internal.insert((*key).into(), value.clone());
        }
        state.manager.change_global_option(internal).await;

        state.from_website = true;
        let global = call(&state, "aria2.getGlobalOption", vec![]).await;
        let result = global["result"].as_object().unwrap();
        for (key, _) in &slsk_keys {
            assert!(
                !result.contains_key(*key),
                "website getGlobalOption leaked {key}"
            );
        }
    }
}
