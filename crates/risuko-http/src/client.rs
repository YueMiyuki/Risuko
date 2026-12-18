use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use http::header::{HeaderMap, HeaderValue, CONTENT_LENGTH, HOST, USER_AGENT};
use http::{Method, Request, StatusCode, Uri};
use http_body_util::combinators::BoxBody;
use http_body_util::BodyExt;
use hyper_util::client::legacy::Client as HyperClient;
use hyper_util::rt::TokioExecutor;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::client::WebPkiServerVerifier;
use rustls::pki_types::CertificateDer;
use rustls::{ClientConfig, RootCertStore};
use url::Url;

use crate::body::ReqBody;
use crate::connector::Connector;
use crate::cookies::SharedJar;
use crate::decompress;
use crate::error::{Error, Result};
use crate::into_url::IntoUrl;
use crate::proxy::{NoProxy, Proxy};
use crate::redirect::Policy;
use crate::request::RequestBuilder;
use crate::resolver::{GlobalResolver, SharedResolver};
use crate::response::Response;

#[derive(Clone)]
pub struct Client {
    inner: Arc<ClientInner>,
}

struct ClientInner {
    hyper: HyperClient<Connector, BoxBody<Bytes, Error>>,
    proxy: Option<Arc<Proxy>>,
    no_proxy: Option<Arc<NoProxy>>,
    user_agent: Option<HeaderValue>,
    default_headers: HeaderMap,
    redirect: Policy,
    timeout: Option<Duration>,
    auto_gzip: bool,
    auto_deflate: bool,
    cookie_jar: Option<SharedJar>,
    accepts: HeaderValue,
    park_as: Option<PoolKey>,
}

impl Client {
    pub fn builder() -> ClientBuilder {
        ClientBuilder::new()
    }

    pub fn get<U: IntoUrl>(&self, url: U) -> RequestBuilder {
        self.request(Method::GET, url)
    }

    pub fn post<U: IntoUrl>(&self, url: U) -> RequestBuilder {
        self.request(Method::POST, url)
    }

    pub fn put<U: IntoUrl>(&self, url: U) -> RequestBuilder {
        self.request(Method::PUT, url)
    }

    pub fn delete<U: IntoUrl>(&self, url: U) -> RequestBuilder {
        self.request(Method::DELETE, url)
    }

    pub fn request<U: IntoUrl>(&self, method: Method, url: U) -> RequestBuilder {
        RequestBuilder::new(self.clone(), method, url.into_url())
    }

    pub fn jar_cookies(&self, url: &Url) -> Option<HeaderValue> {
        self.inner.cookie_jar.as_ref()?.cookies(url)
    }

    pub(crate) async fn execute(&self, mut rb: RequestBuilder) -> Result<Response> {
        let url = rb.url?;
        let timeout = rb.timeout.or(self.inner.timeout);

        let mut headers = HeaderMap::new();
        for (k, v) in self.inner.default_headers.iter() {
            headers.append(k.clone(), v.clone());
        }
        if let Some(ua) = &self.inner.user_agent {
            if !rb.headers.contains_key(USER_AGENT) {
                headers.insert(USER_AGENT, ua.clone());
            }
        }
        let mut last_name: Option<http::HeaderName> = None;
        let mut overridden: std::collections::HashSet<http::HeaderName> =
            std::collections::HashSet::new();
        for (k, v) in rb.headers.drain() {
            let name = match k {
                Some(n) => {
                    last_name = Some(n.clone());
                    n
                }
                None => match last_name.clone() {
                    Some(n) => n,
                    None => continue,
                },
            };
            if overridden.insert(name.clone()) {
                headers.remove(&name);
            }
            headers.append(name, v);
        }

        let body = std::mem::replace(&mut rb.body, ReqBody::Empty);
        let deadline = timeout.and_then(|d| tokio::time::Instant::now().checked_add(d));
        let fut = self.send_with_redirects(rb.method, url, headers, body);
        let mut response = match deadline {
            Some(deadline) => tokio::time::timeout_at(deadline, fut)
                .await
                .map_err(|_| Error::Timeout)??,
            None => fut.await?,
        };
        response.set_deadline(deadline);
        Ok(response)
    }

    async fn send_with_redirects(
        &self,
        method: Method,
        mut url: Url,
        mut headers: HeaderMap,
        mut body: ReqBody,
    ) -> Result<Response> {
        let mut method = method;
        let mut redirects = 0usize;

        loop {
            let resp = self
                .send_once(&method, &url, &headers, body.clone())
                .await?;
            let status = resp.status();
            if !is_redirect_status(status) || !self.inner.redirect.follow {
                return Ok(resp);
            }
            redirects += 1;
            if redirects > self.inner.redirect.max {
                return Err(Error::Redirect(format!(
                    "exceeded {} redirects",
                    self.inner.redirect.max
                )));
            }

            let location = resp
                .headers()
                .get(http::header::LOCATION)
                .and_then(|v| std::str::from_utf8(v.as_bytes()).ok())
                .ok_or_else(|| Error::Redirect("missing Location header".into()))?
                .to_string();
            let next = url
                .join(&location)
                .map_err(|e| Error::Redirect(e.to_string()))?;
            if !matches!(next.scheme(), "http" | "https") {
                return Err(Error::Redirect(format!(
                    "unsupported redirect scheme: {}",
                    next.scheme()
                )));
            }
            if self.inner.redirect.allow.is_some_and(|allow| !allow(&next)) {
                return Err(Error::Redirect(format!(
                    "redirect target not allowed: {}",
                    next.origin().ascii_serialization()
                )));
            }

            if matches!(
                status,
                StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND | StatusCode::SEE_OTHER
            ) && method != Method::GET
                && method != Method::HEAD
            {
                method = Method::GET;
                body = ReqBody::Empty;
                headers.remove(CONTENT_LENGTH);
                headers.remove(http::header::CONTENT_TYPE);
                headers.remove(http::header::TRANSFER_ENCODING);
            }

            if !same_origin(&url, &next) {
                headers.remove(http::header::AUTHORIZATION);
                headers.remove(http::header::COOKIE);
                headers.remove(HOST);
            }

            resp.drain_bounded().await;
            url = next;
        }
    }

    async fn send_once(
        &self,
        method: &Method,
        url: &Url,
        headers: &HeaderMap,
        body: ReqBody,
    ) -> Result<Response> {
        let uri: Uri = url
            .as_str()
            .parse()
            .map_err(|e: http::uri::InvalidUri| Error::Url(e.to_string()))?;

        let mut builder = Request::builder().method(method.clone()).uri(uri);
        let req_headers = builder
            .headers_mut()
            .ok_or_else(|| Error::Builder("no headers".into()))?;
        for (k, v) in headers.iter() {
            req_headers.append(k.clone(), v.clone());
        }
        if let Some(proxy) = &self.inner.proxy {
            let bypassed = self
                .inner
                .no_proxy
                .as_deref()
                .is_some_and(|matcher| matcher.matches_url(url));
            if url.scheme() != "https"
                && !bypassed
                && !req_headers.contains_key(http::header::PROXY_AUTHORIZATION)
            {
                if let Some(auth) = proxy.http_basic_authorization() {
                    if let Ok(value) = HeaderValue::from_str(&auth) {
                        req_headers.insert(http::header::PROXY_AUTHORIZATION, value);
                    }
                }
            }
        }
        if !self.inner.accepts.is_empty()
            && !req_headers.contains_key(http::header::ACCEPT_ENCODING)
        {
            req_headers.insert(http::header::ACCEPT_ENCODING, self.inner.accepts.clone());
        }
        if let Some(jar) = &self.inner.cookie_jar {
            if !req_headers.contains_key(http::header::COOKIE) {
                if let Some(cookie) = jar.cookies(url) {
                    req_headers.insert(http::header::COOKIE, cookie);
                }
            }
        }

        if matches!(body, ReqBody::Stream { .. }) {
            let has_length = req_headers.contains_key(CONTENT_LENGTH);
            let has_chunked = req_headers
                .get_all(http::header::TRANSFER_ENCODING)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .flat_map(|s| s.split(','))
                .any(|tok| tok.trim().eq_ignore_ascii_case("chunked"));
            let has_te = req_headers.contains_key(http::header::TRANSFER_ENCODING);
            if !has_length && !has_chunked && !has_te {
                if let Some(len) = body.content_length() {
                    if let Ok(v) = HeaderValue::from_str(&len.to_string()) {
                        req_headers.insert(CONTENT_LENGTH, v);
                    }
                } else {
                    req_headers.insert(
                        http::header::TRANSFER_ENCODING,
                        HeaderValue::from_static("chunked"),
                    );
                }
            }
        }

        let req = builder
            .body(body.into_hyper_body())
            .map_err(|e| Error::Builder(e.to_string()))?;

        let resp = self.inner.hyper.request(req).await?;

        let (parts, body) = resp.into_parts();

        if let Some(jar) = &self.inner.cookie_jar {
            let mut iter = parts.headers.get_all(http::header::SET_COOKIE).into_iter();
            jar.set_cookies(&mut iter, url);
        }

        let encoding = parts
            .headers
            .get(http::header::CONTENT_ENCODING)
            .and_then(|v| v.to_str().ok())
            .map(|s| s.trim().to_ascii_lowercase());
        let should_decode = match encoding.as_deref() {
            Some("gzip" | "x-gzip") => self.inner.auto_gzip,
            Some("deflate" | "x-deflate") => self.inner.auto_deflate,
            _ => false,
        };

        let resp_body = if should_decode {
            let boxed: crate::body::RespBody = body.map_err(Error::from).boxed();
            decompress::maybe_decompress(boxed, encoding.as_deref())
        } else {
            body.map_err(Error::from).boxed()
        };

        let mut response_headers = parts.headers;
        if should_decode {
            response_headers.remove(CONTENT_LENGTH);
            response_headers.remove(http::header::CONTENT_ENCODING);
        }

        Ok(Response::new(
            parts.status,
            parts.version,
            response_headers,
            url.clone(),
            resp_body,
        ))
    }
}

fn is_redirect_status(s: StatusCode) -> bool {
    matches!(
        s,
        StatusCode::MOVED_PERMANENTLY
            | StatusCode::FOUND
            | StatusCode::SEE_OTHER
            | StatusCode::TEMPORARY_REDIRECT
            | StatusCode::PERMANENT_REDIRECT
    )
}

fn same_origin(a: &Url, b: &Url) -> bool {
    a.scheme() == b.scheme()
        && a.host_str() == b.host_str()
        && a.port_or_known_default() == b.port_or_known_default()
}

pub struct ClientBuilder {
    user_agent: Option<HeaderValue>,
    default_headers: HeaderMap,
    redirect: Policy,
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
    pool_idle_timeout: Option<Duration>,
    pool_max_idle_per_host: Option<usize>,
    tcp_nodelay: bool,
    tcp_keepalive: Option<Duration>,
    auto_gzip: bool,
    auto_deflate: bool,
    danger_accept_invalid_certs: bool,
    proxy: Option<Proxy>,
    no_proxy: Option<NoProxy>,
    cookie_jar: Option<SharedJar>,
    resolver: Option<SharedResolver>,
    local_addr: Option<SocketAddr>,
    direct_address_filter: Option<Arc<dyn Fn(IpAddr) -> bool + Send + Sync>>,
    http1_only: bool,
    handoff_origin: Option<String>,
}

type PooledClient = HyperClient<Connector, BoxBody<Bytes, Error>>;

#[derive(PartialEq)]
struct PoolKey {
    runtime: tokio::runtime::Id,
    origin: String,
    proxy: Option<(Url, crate::proxy::ProxyScheme)>,
    no_proxy: Option<Arc<NoProxy>>,
    connect_timeout: Option<Duration>,
    tcp_keepalive: Option<Duration>,
    tcp_nodelay: bool,
    http1_only: bool,
    pool_idle_timeout: Option<Duration>,
    pool_max_idle_per_host: Option<usize>,
}

struct ParkedPool {
    id: u64,
    key: PoolKey,
    client: PooledClient,
}

const MAX_PARKED_POOLS: usize = 16;
// Many servers close an idle connection after 5 s, and a request sent into that close fails
const PARK_TIME: Duration = Duration::from_secs(2);

static PARKED_POOLS: std::sync::Mutex<Vec<ParkedPool>> = std::sync::Mutex::new(Vec::new());

fn parked_pools() -> std::sync::MutexGuard<'static, Vec<ParkedPool>> {
    PARKED_POOLS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

// A parked pool has one owner at a time, so two clients never add up to more connections than before
fn take_parked(key: &PoolKey) -> Option<PooledClient> {
    let mut parked = parked_pools();
    let found = parked.iter().rposition(|pool| pool.key == *key)?;
    Some(parked.remove(found).client)
}

struct ParkedUntilDropped(u64);

impl Drop for ParkedUntilDropped {
    fn drop(&mut self) {
        let expired = {
            let mut parked = parked_pools();
            let found = parked.iter().position(|pool| pool.id == self.0);
            found.map(|at| parked.remove(at))
        };
        drop(expired);
    }
}

fn park(key: PoolKey, client: PooledClient) {
    static NEXT_ID: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    if runtime.id() != key.runtime {
        return;
    }
    let id = NEXT_ID.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let evicted = {
        let mut parked = parked_pools();
        parked.push(ParkedPool { id, key, client });
        (parked.len() > MAX_PARKED_POOLS).then(|| parked.remove(0))
    };
    drop(evicted);
    // Dropped with the task, so a runtime that stops first still lets the pool go
    let parked = ParkedUntilDropped(id);
    runtime.spawn(async move {
        tokio::time::sleep(PARK_TIME).await;
        drop(parked);
    });
}

impl Drop for ClientInner {
    fn drop(&mut self) {
        if let Some(key) = self.park_as.take() {
            park(key, self.hyper.clone());
        }
    }
}

impl ClientBuilder {
    pub fn new() -> Self {
        Self {
            user_agent: None,
            default_headers: HeaderMap::new(),
            redirect: Policy::default(),
            timeout: None,
            connect_timeout: None,
            pool_idle_timeout: Some(Duration::from_secs(90)),
            pool_max_idle_per_host: None,
            tcp_nodelay: true,
            tcp_keepalive: None,
            auto_gzip: false,
            auto_deflate: false,
            danger_accept_invalid_certs: false,
            proxy: None,
            no_proxy: None,
            cookie_jar: None,
            resolver: None,
            local_addr: None,
            direct_address_filter: None,
            http1_only: false,
            handoff_origin: None,
        }
    }

    pub fn hand_off_connections(mut self, origin: impl Into<String>) -> Self {
        self.handoff_origin = Some(origin.into());
        self
    }

    pub fn http1_only(mut self, b: bool) -> Self {
        self.http1_only = b;
        self
    }

    pub fn user_agent<V: TryInto<HeaderValue>>(mut self, ua: V) -> Self {
        self.user_agent = ua.try_into().ok();
        self
    }

    pub fn default_headers(mut self, headers: HeaderMap) -> Self {
        self.default_headers = headers;
        self
    }

    pub fn redirect(mut self, policy: Policy) -> Self {
        self.redirect = policy;
        self
    }

    pub fn timeout(mut self, t: Duration) -> Self {
        self.timeout = Some(t);
        self
    }

    pub fn connect_timeout(mut self, t: Duration) -> Self {
        self.connect_timeout = Some(t);
        self
    }

    pub fn pool_idle_timeout(mut self, t: Duration) -> Self {
        self.pool_idle_timeout = Some(t);
        self
    }

    pub fn pool_max_idle_per_host(mut self, n: usize) -> Self {
        self.pool_max_idle_per_host = Some(n);
        self
    }

    pub fn tcp_nodelay(mut self, b: bool) -> Self {
        self.tcp_nodelay = b;
        self
    }

    pub fn tcp_keepalive<D: Into<Option<Duration>>>(mut self, d: D) -> Self {
        self.tcp_keepalive = d.into();
        self
    }

    pub fn gzip(mut self, b: bool) -> Self {
        self.auto_gzip = b;
        self
    }
    pub fn deflate(mut self, b: bool) -> Self {
        self.auto_deflate = b;
        self
    }

    pub fn danger_accept_invalid_certs(mut self, b: bool) -> Self {
        self.danger_accept_invalid_certs = b;
        self
    }

    pub fn proxy(mut self, p: Proxy) -> Self {
        if self.no_proxy.is_none() {
            self.no_proxy = p.no_proxy.as_deref().cloned();
        }
        self.proxy = Some(p);
        self
    }

    pub fn no_proxy(mut self, no_proxy: NoProxy) -> Self {
        self.no_proxy = Some(no_proxy);
        self
    }

    pub fn cookie_provider(mut self, jar: SharedJar) -> Self {
        self.cookie_jar = Some(jar);
        self
    }

    pub(crate) fn resolver_arc(mut self, r: SharedResolver) -> Self {
        self.resolver = Some(r);
        self
    }

    pub fn local_socket_address(mut self, address: SocketAddr) -> Self {
        self.local_addr = Some(address);
        self
    }

    pub fn direct_address_filter<F>(mut self, filter: F) -> Self
    where
        F: Fn(IpAddr) -> bool + Send + Sync + 'static,
    {
        self.direct_address_filter = Some(Arc::new(filter));
        self
    }

    pub fn build(self) -> Result<Client> {
        let tls = build_tls(self.danger_accept_invalid_certs, self.http1_only);

        let no_proxy_matcher = self
            .no_proxy
            .or_else(|| {
                self.proxy
                    .as_ref()
                    .and_then(|p| p.no_proxy.as_deref().cloned())
            })
            .unwrap_or_default();
        let has_proxy = self.proxy.is_some();
        let proxy = self.proxy.map(Arc::new);
        let no_proxy = has_proxy.then(|| Arc::new(no_proxy_matcher));
        let plain = !self.danger_accept_invalid_certs
            && self.resolver.is_none()
            && self.local_addr.is_none()
            && self.direct_address_filter.is_none();
        let park_as = self
            .handoff_origin
            .filter(|_| plain)
            .zip(tokio::runtime::Handle::try_current().ok())
            .map(|(origin, runtime)| PoolKey {
                runtime: runtime.id(),
                origin,
                proxy: proxy
                    .as_deref()
                    .map(|proxy| (proxy.url.clone(), proxy.scheme.clone())),
                no_proxy: no_proxy.clone(),
                connect_timeout: self.connect_timeout,
                tcp_keepalive: self.tcp_keepalive,
                tcp_nodelay: self.tcp_nodelay,
                http1_only: self.http1_only,
                pool_idle_timeout: self.pool_idle_timeout,
                pool_max_idle_per_host: self.pool_max_idle_per_host,
            });
        let connector = Connector {
            tls,
            resolver: self.resolver.unwrap_or_else(|| Arc::new(GlobalResolver)),
            proxy: proxy.clone(),
            no_proxy: no_proxy.clone(),
            connect_timeout: self.connect_timeout,
            tcp_nodelay: self.tcp_nodelay,
            tcp_keepalive: self.tcp_keepalive,
            local_addr: self.local_addr,
            direct_address_filter: self.direct_address_filter,
        };

        let mut hyper_builder = HyperClient::builder(TokioExecutor::new());
        hyper_builder
            .pool_timer(hyper_util::rt::TokioTimer::new())
            .http2_initial_stream_window_size(H2_STREAM_WINDOW)
            .http2_initial_connection_window_size(H2_CONN_WINDOW);
        if let Some(d) = self.pool_idle_timeout {
            hyper_builder.pool_idle_timeout(d);
        }
        if let Some(n) = self.pool_max_idle_per_host {
            hyper_builder.pool_max_idle_per_host(n);
        }
        let hyper = park_as
            .as_ref()
            .and_then(take_parked)
            .unwrap_or_else(|| hyper_builder.build::<Connector, BoxBody<Bytes, Error>>(connector));

        let mut accepts: Vec<&str> = Vec::new();
        if self.auto_gzip {
            accepts.push("gzip");
        }
        if self.auto_deflate {
            accepts.push("deflate");
        }
        let accepts = HeaderValue::from_str(&accepts.join(", "))
            .unwrap_or_else(|_| HeaderValue::from_static(""));

        let inner = ClientInner {
            hyper,
            proxy,
            no_proxy,
            user_agent: self.user_agent,
            default_headers: self.default_headers,
            redirect: self.redirect,
            timeout: self.timeout,
            auto_gzip: self.auto_gzip,
            auto_deflate: self.auto_deflate,
            cookie_jar: self.cookie_jar,
            accepts,
            park_as,
        };

        Ok(Client {
            inner: Arc::new(inner),
        })
    }
}

impl Default for ClientBuilder {
    fn default() -> Self {
        Self::new()
    }
}

const H2_STREAM_WINDOW: u32 = 6 << 20;
const H2_CONN_WINDOW: u32 = 15 << 20;

fn build_tls(danger_accept_invalid: bool, http1_only: bool) -> Arc<ClientConfig> {
    static VERIFIED: [std::sync::OnceLock<Arc<ClientConfig>>; 2] =
        [std::sync::OnceLock::new(), std::sync::OnceLock::new()];
    if danger_accept_invalid {
        return Arc::new(make_tls(true, http1_only));
    }
    VERIFIED[usize::from(http1_only)]
        .get_or_init(|| Arc::new(make_tls(false, http1_only)))
        .clone()
}

pub fn tls_roots() -> Arc<RootCertStore> {
    static ROOTS: std::sync::OnceLock<Arc<RootCertStore>> = std::sync::OnceLock::new();
    ROOTS
        .get_or_init(|| {
            let mut roots = RootCertStore::empty();
            roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
            let loaded = rustls_native_certs::load_native_certs();
            let added = add_system_certs(&mut roots, loaded.certs);
            tracing::debug!("added {added} system certificates to the TLS roots");
            if added == 0 {
                if let Some(error) = loaded.errors.first() {
                    tracing::warn!("could not read the system certificate store: {error}");
                }
            }
            Arc::new(roots)
        })
        .clone()
}

fn add_system_certs(roots: &mut RootCertStore, certs: Vec<CertificateDer<'static>>) -> usize {
    certs
        .into_iter()
        .filter_map(|cert| roots.add(cert).ok())
        .count()
}

fn make_tls(danger_accept_invalid: bool, http1_only: bool) -> ClientConfig {
    static INSTALL_PROVIDER: std::sync::Once = std::sync::Once::new();
    INSTALL_PROVIDER.call_once(|| {
        let _ = rustls::crypto::ring::default_provider().install_default();
    });

    let mut config = ClientConfig::builder()
        .dangerous()
        .with_custom_certificate_verifier(system_trust())
        .with_no_client_auth();
    config.alpn_protocols = if http1_only {
        vec![b"http/1.1".to_vec()]
    } else {
        vec![b"h2".to_vec(), b"http/1.1".to_vec()]
    };

    if danger_accept_invalid {
        config
            .dangerous()
            .set_certificate_verifier(Arc::new(NoCertVerifier));
    }

    config
}

fn system_trust() -> Arc<SystemTrust> {
    static TRUST: std::sync::OnceLock<Arc<SystemTrust>> = std::sync::OnceLock::new();
    TRUST
        .get_or_init(|| {
            let bundled = webpki_roots::TLS_SERVER_ROOTS.iter().cloned().collect();
            Arc::new(SystemTrust {
                bundled: webpki_verifier(Arc::new(bundled)),
                full: std::sync::OnceLock::new(),
            })
        })
        .clone()
}

fn webpki_verifier(roots: Arc<RootCertStore>) -> Arc<WebPkiServerVerifier> {
    WebPkiServerVerifier::builder(roots)
        .build()
        .expect("the bundled roots are never empty")
}

// Reading the system store takes about 100 ms on macOS, so it waits for a certificate that needs it
#[derive(Debug)]
struct SystemTrust {
    bundled: Arc<WebPkiServerVerifier>,
    full: std::sync::OnceLock<Arc<WebPkiServerVerifier>>,
}

impl ServerCertVerifier for SystemTrust {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> std::result::Result<ServerCertVerified, rustls::Error> {
        let check = |verifier: &WebPkiServerVerifier| {
            verifier.verify_server_cert(end_entity, intermediates, server_name, ocsp_response, now)
        };
        if self.full.get().is_none() {
            if let Ok(verified) = check(&self.bundled) {
                return Ok(verified);
            }
        }
        check(self.full.get_or_init(|| webpki_verifier(tls_roots())))
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.bundled.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<HandshakeSignatureValid, rustls::Error> {
        self.bundled.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.bundled.supported_verify_schemes()
    }
}

#[derive(Debug)]
struct NoCertVerifier;

impl rustls::client::danger::ServerCertVerifier for NoCertVerifier {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &rustls::pki_types::ServerName<'_>,
        _ocsp_response: &[u8],
        _now: rustls::pki_types::UnixTime,
    ) -> std::result::Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        Ok(rustls::client::danger::ServerCertVerified::assertion())
    }
    fn verify_tls12_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn verify_tls13_signature(
        &self,
        _message: &[u8],
        _cert: &CertificateDer<'_>,
        _dss: &rustls::DigitallySignedStruct,
    ) -> std::result::Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        Ok(rustls::client::danger::HandshakeSignatureValid::assertion())
    }
    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        use rustls::SignatureScheme::*;
        vec![
            RSA_PKCS1_SHA256,
            RSA_PKCS1_SHA384,
            RSA_PKCS1_SHA512,
            ECDSA_NISTP256_SHA256,
            ECDSA_NISTP384_SHA384,
            ED25519,
            RSA_PSS_SHA256,
            RSA_PSS_SHA384,
            RSA_PSS_SHA512,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::net::SocketAddr;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    struct RoutingResolver(HashMap<String, SocketAddr>);

    impl crate::resolver::Resolve for RoutingResolver {
        fn resolve(&self, host: &str) -> crate::resolver::Resolving {
            let address = self
                .0
                .get(host)
                .copied()
                .unwrap_or_else(|| "127.0.0.1:1".parse().unwrap());
            Box::pin(
                async move { Ok(Box::new(std::iter::once(address)) as crate::resolver::Addrs) },
            )
        }
    }

    #[test]
    fn tls_roots_hold_at_least_the_bundled_authorities() {
        assert!(tls_roots().len() >= webpki_roots::TLS_SERVER_ROOTS.len());
    }

    #[test]
    fn tls_roots_are_built_once() {
        assert!(Arc::ptr_eq(&tls_roots(), &tls_roots()));
    }

    #[test]
    fn certificates_that_are_not_trust_anchors_are_skipped() {
        let mut roots = RootCertStore::empty();
        let garbage = CertificateDer::from(vec![0u8, 1, 2, 3]);
        assert_eq!(add_system_certs(&mut roots, vec![garbage]), 0);
        assert!(roots.is_empty());
    }

    #[test]
    fn the_system_store_is_read_only_for_a_certificate_that_needs_it() {
        let name = "files.example".to_string();
        let signed = |authority: &str| {
            let ca_key = rcgen::KeyPair::generate().unwrap();
            let mut ca = rcgen::CertificateParams::new(Vec::<String>::new()).unwrap();
            ca.is_ca = rcgen::IsCa::Ca(rcgen::BasicConstraints::Unconstrained);
            ca.distinguished_name
                .push(rcgen::DnType::CommonName, authority);
            let root = ca.self_signed(&ca_key).unwrap();
            let issuer = rcgen::Issuer::new(ca, ca_key);
            let leaf = rcgen::CertificateParams::new(vec![name.clone()])
                .unwrap()
                .signed_by(&rcgen::KeyPair::generate().unwrap(), &issuer)
                .unwrap();
            (root.der().clone(), leaf.der().clone())
        };
        let (root, known) = signed("known");
        let (other_root, unknown) = signed("unknown");
        let trusting = |root: &CertificateDer<'static>| {
            let mut store = RootCertStore::empty();
            store.add(root.clone()).unwrap();
            webpki_verifier(Arc::new(store))
        };
        let trust = SystemTrust {
            bundled: trusting(&root),
            full: std::sync::OnceLock::new(),
        };
        let check = |trust: &SystemTrust, leaf: &CertificateDer<'_>, host: &str| {
            let host = rustls::pki_types::ServerName::try_from(host.to_string()).unwrap();
            let now = rustls::pki_types::UnixTime::now();
            trust.verify_server_cert(leaf, &[], &host, &[], now).is_ok()
        };

        assert!(check(&trust, &known, &name));
        assert!(trust.full.get().is_none());
        assert!(!check(&trust, &unknown, &name));
        assert!(trust.full.get().is_some());

        let loaded = SystemTrust {
            bundled: trusting(&other_root),
            full: std::sync::OnceLock::from(trusting(&root)),
        };
        assert!(check(&loaded, &known, &name));
        assert!(!check(&loaded, &known, "elsewhere.example"));
        assert!(!check(&loaded, &unknown, &name));
    }

    async fn counting_server() -> (SocketAddr, Arc<std::sync::atomic::AtomicUsize>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let open = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let opened = open.clone();
        tokio::spawn(async move {
            while let Ok((mut socket, _)) = listener.accept().await {
                opened.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                tokio::spawn(async move {
                    let mut seen = Vec::new();
                    let mut chunk = [0u8; 1024];
                    while let Ok(read @ 1..) = socket.read(&mut chunk).await {
                        seen.extend_from_slice(&chunk[..read]);
                        if seen.ends_with(b"\r\n\r\n") {
                            seen.clear();
                            let reply = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
                            socket.write_all(reply).await.unwrap();
                        }
                    }
                });
            }
        });
        (address, open)
    }

    async fn fetch_ok(client: &Client, address: SocketAddr) {
        let reply = client.get(format!("http://{address}/")).send().await;
        assert_eq!(reply.unwrap().text().await.unwrap(), "ok");
        tokio::time::sleep(Duration::from_millis(30)).await;
    }

    #[tokio::test]
    async fn a_finished_client_hands_its_connection_to_one_other() {
        let (address, opened) = counting_server().await;
        let opened = || opened.load(std::sync::atomic::Ordering::SeqCst);
        let origin = format!("http://{address}");
        let build = || {
            Client::builder()
                .hand_off_connections(&*origin)
                .build()
                .unwrap()
        };
        let first = build();
        fetch_ok(&first, address).await;
        let beside = build();
        fetch_ok(&beside, address).await;
        assert_eq!(opened(), 2, "a client in use keeps its own connections");

        drop(first);
        let second = build();
        let third = build();
        fetch_ok(&second, address).await;
        assert_eq!(
            opened(),
            2,
            "the next client takes the idle connection over"
        );
        fetch_ok(&third, address).await;
        assert_eq!(opened(), 3, "only one client takes it over");
    }

    #[tokio::test]
    async fn a_connection_is_handed_only_to_a_client_with_the_same_settings() {
        let (address, opened) = counting_server().await;
        let opened = || opened.load(std::sync::atomic::Ordering::SeqCst);
        let origin = format!("http://{address}");
        let builder = || Client::builder().hand_off_connections(&*origin);
        for (wanted, next) in [
            (1, builder()),
            (2, builder().connect_timeout(Duration::from_secs(3))),
            (3, builder().pool_idle_timeout(Duration::from_secs(5))),
            (4, builder().pool_max_idle_per_host(1)),
            (
                5,
                Client::builder().hand_off_connections("http://elsewhere"),
            ),
            (
                6,
                builder().local_socket_address(([127, 0, 0, 1], 0).into()),
            ),
            (7, Client::builder()),
        ] {
            let client = next.build().unwrap();
            fetch_ok(&client, address).await;
            assert_eq!(opened(), wanted);
        }
    }

    #[tokio::test]
    async fn a_parked_connection_is_let_go_after_a_short_time() {
        let (address, opened) = counting_server().await;
        let origin = format!("http://{address}");
        let build = || {
            Client::builder()
                .hand_off_connections(&*origin)
                .build()
                .unwrap()
        };
        let first = build();
        fetch_ok(&first, address).await;
        drop(first);
        tokio::time::sleep(PARK_TIME + Duration::from_millis(300)).await;
        fetch_ok(&build(), address).await;
        assert_eq!(opened.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[test]
    fn a_parked_connection_does_not_outlive_its_runtime() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let id = runtime.handle().id();
        let parked_here = || parked_pools().iter().any(|pool| pool.key.runtime == id);
        runtime.block_on(async {
            let (address, _opened) = counting_server().await;
            let client = Client::builder()
                .hand_off_connections(&*format!("http://{address}"))
                .build()
                .unwrap();
            fetch_ok(&client, address).await;
        });
        assert!(parked_here());
        drop(runtime);
        assert!(!parked_here());
    }

    #[test]
    fn build_tls_advertises_h2_then_http11_alpn() {
        let config = build_tls(false, false);
        assert_eq!(
            config.alpn_protocols,
            vec![b"h2".to_vec(), b"http/1.1".to_vec()]
        );
    }

    #[test]
    fn build_tls_http1_only_advertises_http11_alpn() {
        let config = build_tls(false, true);
        assert_eq!(config.alpn_protocols, vec![b"http/1.1".to_vec()]);
        assert!(Client::builder().http1_only(true).build().is_ok());
    }

    #[tokio::test]
    async fn direct_address_filter_rejects_resolved_destination() {
        let client = Client::builder()
            .resolver_arc(Arc::new(RoutingResolver(HashMap::from([(
                "blocked.example".to_string(),
                "127.0.0.1:0".parse().unwrap(),
            )]))))
            .direct_address_filter(|ip| !ip.is_loopback())
            .build()
            .unwrap();

        let error = client
            .get("http://blocked.example/")
            .send()
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("blocked"),
            "unexpected error: {error}"
        );
    }

    #[tokio::test]
    async fn connect_errors_keep_their_cause() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        let client = Client::builder()
            .timeout(Duration::from_secs(10))
            .build()
            .unwrap();

        let error = client
            .get(format!("http://127.0.0.1:{port}/"))
            .send()
            .await
            .unwrap_err();
        let message = error.to_string();
        assert_ne!(message, "request error: client error (Connect)");
        assert!(
            message.to_lowercase().contains("refused"),
            "unexpected error: {message}"
        );
    }

    #[tokio::test]
    async fn proxy_rejection_keeps_its_cause() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_once(
            listener,
            b"HTTP/1.1 407 Proxy Authentication Required\r\nContent-Length: 0\r\n\r\n".to_vec(),
        ));
        let client = Client::builder()
            .proxy(Proxy::all(format!("http://{address}")).unwrap())
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();

        let error = client
            .get("https://example.test/")
            .send()
            .await
            .unwrap_err();
        assert!(
            matches!(error, Error::ProxyAuthentication(_)),
            "unexpected error: {error}"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn direct_address_filter_applies_to_locally_resolved_socks5_targets() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let client = Client::builder()
            .resolver_arc(Arc::new(RoutingResolver(HashMap::from([(
                "blocked.example".to_string(),
                "127.0.0.1:0".parse().unwrap(),
            )]))))
            .proxy(Proxy::all(format!("socks5://{address}")).unwrap())
            .direct_address_filter(|ip| !ip.is_loopback())
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();

        let error = client
            .get("http://blocked.example/")
            .send()
            .await
            .unwrap_err();
        assert!(
            error.to_string().contains("blocked"),
            "unexpected error: {error}"
        );
        let contacted = tokio::time::timeout(Duration::from_millis(300), listener.accept()).await;
        assert!(contacted.is_err(), "proxy was asked to connect");
    }

    #[tokio::test]
    async fn locally_resolved_socks5_target_sends_the_validated_address() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut greeting = [0u8; 2];
            socket.read_exact(&mut greeting).await.unwrap();
            let mut methods = vec![0u8; usize::from(greeting[1])];
            socket.read_exact(&mut methods).await.unwrap();
            socket.write_all(&[5, 0]).await.unwrap();
            let mut request = [0u8; 10];
            socket.read_exact(&mut request).await.unwrap();
            request
        });
        let client = Client::builder()
            .resolver_arc(Arc::new(RoutingResolver(HashMap::from([(
                "mirror.example".to_string(),
                "192.0.2.7:0".parse().unwrap(),
            )]))))
            .proxy(Proxy::all(format!("socks5://{address}")).unwrap())
            .direct_address_filter(|ip| !ip.is_loopback())
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();

        let _ = client.get("http://mirror.example:8080/").send().await;
        let request = tokio::time::timeout(Duration::from_secs(5), server)
            .await
            .expect("proxy was never contacted")
            .unwrap();
        assert_eq!(&request[..4], &[5, 1, 0, 1]);
        assert_eq!(&request[4..8], &[192, 0, 2, 7]);
        assert_eq!(u16::from_be_bytes([request[8], request[9]]), 8080);
    }

    #[tokio::test]
    async fn plain_http_proxy_uses_absolute_form_and_authentication() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut chunk).await.unwrap();
                assert_ne!(read, 0, "proxy client closed before finishing headers");
                request.extend_from_slice(&chunk[..read]);
            }
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with("GET http://example.test/file?part=1 HTTP/1.1\r\n"));
            assert!(
                request.contains("proxy-authorization: Basic dXNlcjpwYXNz\r\n"),
                "unexpected proxy request: {request:?}"
            );
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .unwrap();
        });

        let client = Client::builder()
            .proxy(Proxy::all(format!("http://user:pass@{address}")).unwrap())
            .build()
            .unwrap();
        assert_eq!(
            client
                .get("http://example.test/file?part=1")
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "ok"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn direct_client_binds_configured_local_address() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, peer) = listener.accept().await.unwrap();
            assert_eq!(
                peer.ip(),
                std::net::IpAddr::V4(std::net::Ipv4Addr::LOCALHOST)
            );
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut chunk).await.unwrap();
                assert_ne!(read, 0);
                request.extend_from_slice(&chunk[..read]);
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .unwrap();
        });

        let client = Client::builder()
            .local_socket_address((std::net::Ipv4Addr::LOCALHOST, 0).into())
            .build()
            .unwrap();
        assert_eq!(
            client
                .get(format!("http://{address}/announce"))
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "ok"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn proxy_connection_does_not_inherit_direct_source_address() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, peer) = listener.accept().await.unwrap();
            assert!(peer.is_ipv4());
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut chunk).await.unwrap();
                assert_ne!(read, 0);
                request.extend_from_slice(&chunk[..read]);
            }
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .unwrap();
        });

        let client = Client::builder()
            .proxy(Proxy::all(format!("http://{address}")).unwrap())
            .local_socket_address((std::net::Ipv6Addr::LOCALHOST, 0).into())
            .build()
            .unwrap();
        assert_eq!(
            client
                .get("http://tracker.example/announce")
                .send()
                .await
                .unwrap()
                .text()
                .await
                .unwrap(),
            "ok"
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn redirect_recomputes_no_proxy_for_the_new_host() {
        let proxy_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let proxy_address = proxy_listener.local_addr().unwrap();
        let direct_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let direct_address = direct_listener.local_addr().unwrap();
        let direct_port = direct_address.port();

        let proxy = tokio::spawn(async move {
            let (mut socket, _) = proxy_listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut chunk).await.unwrap();
                assert_ne!(read, 0);
                request.extend_from_slice(&chunk[..read]);
            }
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with("GET http://start.example/ HTTP/1.1\r\n"));
            socket
                .write_all(
                    format!(
                        "HTTP/1.1 302 Found\r\nLocation: http://bypass.example:{direct_port}/end\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                    )
                    .as_bytes(),
                )
                .await
                .unwrap();
        });

        let direct = tokio::spawn(async move {
            let (mut socket, _) = direct_listener.accept().await.unwrap();
            let mut request = Vec::new();
            let mut chunk = [0u8; 1024];
            while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                let read = socket.read(&mut chunk).await.unwrap();
                assert_ne!(read, 0);
                request.extend_from_slice(&chunk[..read]);
            }
            let request = String::from_utf8(request).unwrap();
            assert!(request.starts_with("GET /end HTTP/1.1\r\n"));
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 6\r\nConnection: close\r\n\r\ndirect",
                )
                .await
                .unwrap();
        });

        let resolver = RoutingResolver(HashMap::from([
            ("proxy.example".to_string(), proxy_address),
            ("bypass.example".to_string(), direct_address),
        ]));
        let client = Client::builder()
            .proxy(Proxy::all(format!("http://proxy.example:{}", proxy_address.port())).unwrap())
            .no_proxy(NoProxy::parse("bypass.example"))
            .resolver_arc(Arc::new(resolver))
            .build()
            .unwrap();
        let response = client.get("http://start.example/").send().await.unwrap();
        assert_eq!(response.text().await.unwrap(), "direct");
        proxy.await.unwrap();
        direct.await.unwrap();
    }

    async fn serve_once(listener: TcpListener, response: Vec<u8>) {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut chunk = [0u8; 1024];
        while !request.windows(4).any(|window| window == b"\r\n\r\n") {
            let read = socket.read(&mut chunk).await.unwrap();
            if read == 0 {
                return;
            }
            request.extend_from_slice(&chunk[..read]);
        }
        let _ = socket.write_all(&response).await;
    }

    #[tokio::test]
    async fn ipv6_literal_host_connects_without_brackets() {
        let Ok(listener) = TcpListener::bind("[::1]:0").await else {
            return;
        };
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_once(
            listener,
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec(),
        ));
        let client = Client::builder().build().unwrap();
        let body = client
            .get(format!("http://[::1]:{port}/"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(body, "ok");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn ipv6_literal_proxy_hosts_reach_the_resolver_unbracketed() {
        let Ok(listener) = TcpListener::bind("[::1]:0").await else {
            return;
        };
        let port = listener.local_addr().unwrap().port();
        let client = Client::builder()
            .resolver_arc(Arc::new(RoutingResolver(HashMap::new())))
            .proxy(Proxy::all(format!("http://[::1]:{port}")).unwrap())
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();

        tokio::select! {
            accepted = tokio::time::timeout(Duration::from_secs(2), listener.accept()) => {
                assert!(matches!(accepted, Ok(Ok(_))), "proxy was never contacted");
            }
            result = client.get("http://example.test/").send() => {
                panic!("proxy was never contacted: {result:?}");
            }
        }
    }

    #[tokio::test]
    async fn redirect_to_another_scheme_is_refused() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_once(
            listener,
            b"HTTP/1.1 302 Found\r\nLocation: ftp://127.0.0.1/x.iso\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_vec(),
        ));
        let client = Client::builder().build().unwrap();
        let err = client
            .get(format!("http://127.0.0.1:{port}/"))
            .send()
            .await
            .unwrap_err();
        assert!(err.to_string().contains("unsupported redirect scheme"));
        server.await.unwrap();
    }

    #[tokio::test]
    async fn content_encoding_is_matched_case_insensitively() {
        let body: [u8; 22] = [
            31, 139, 8, 0, 0, 0, 0, 0, 0, 255, 203, 207, 6, 0, 71, 221, 220, 121, 2, 0, 0, 0,
        ];
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let mut response = format!(
            "HTTP/1.1 200 OK\r\nContent-Encoding: GZIP\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        )
        .into_bytes();
        response.extend_from_slice(&body);
        let server = tokio::spawn(serve_once(listener, response));
        let client = Client::builder().gzip(true).build().unwrap();
        let text = client
            .get(format!("http://127.0.0.1:{port}/"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(text, "ok");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn redirect_accepts_utf8_location_and_truncated_body() {
        let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first_port = first.local_addr().unwrap().port();
        let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second_port = second.local_addr().unwrap().port();

        let mut redirect =
            format!("HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:{second_port}/").into_bytes();
        redirect.extend_from_slice("文件".as_bytes());
        redirect.extend_from_slice(b"\r\nContent-Length: 100\r\n\r\npartial");
        let a = tokio::spawn(serve_once(first, redirect));
        let b = tokio::spawn(async move {
            let (mut socket, _) = second.accept().await.unwrap();
            let mut request = vec![0u8; 2048];
            let n = socket.read(&mut request).await.unwrap();
            let request = String::from_utf8_lossy(&request[..n]).to_string();
            assert!(
                request.starts_with("GET /%E6%96%87%E4%BB%B6 HTTP/1.1\r\n"),
                "{request}"
            );
            socket
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok")
                .await
                .unwrap();
        });

        let client = Client::builder().build().unwrap();
        let body = client
            .get(format!("http://127.0.0.1:{first_port}/"))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(body, "ok");
        a.await.unwrap();
        b.await.unwrap();
    }

    fn not_localhost(url: &Url) -> bool {
        url.host_str() != Some("localhost")
    }

    #[tokio::test]
    async fn redirect_policy_filter_refuses_disallowed_targets_without_connecting() {
        let first = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let first_port = first.local_addr().unwrap().port();
        let second = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let second_port = second.local_addr().unwrap().port();
        let redirect = format!(
            "HTTP/1.1 302 Found\r\nLocation: http://localhost:{second_port}/admin?token=SECRET\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
        );
        let a = tokio::spawn(serve_once(first, redirect.into_bytes()));

        let client = Client::builder()
            .redirect(Policy::limited(3).allow_only(not_localhost))
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let error = client
            .get(format!("http://127.0.0.1:{first_port}/"))
            .send()
            .await
            .unwrap_err();
        assert!(matches!(error, Error::Redirect(_)), "{error}");
        let message = error.to_string();
        assert!(
            message.contains(&format!("http://localhost:{second_port}")),
            "{message}"
        );
        assert!(
            !message.contains("SECRET") && !message.contains("/admin"),
            "{message}"
        );
        a.await.unwrap();
        let connected = tokio::time::timeout(Duration::from_millis(300), second.accept()).await;
        assert!(connected.is_err(), "redirect target was contacted");
    }

    #[tokio::test]
    async fn bytes_limited_rejects_oversized_bodies() {
        for headers in ["Content-Length: 10\r\n", "Connection: close\r\n"] {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let response = format!("HTTP/1.1 200 OK\r\n{headers}\r\n0123456789");
            let server = tokio::spawn(serve_once(listener, response.into_bytes()));
            let client = Client::builder().build().unwrap();
            let get = || client.get(format!("http://127.0.0.1:{port}/"));
            let error = get()
                .send()
                .await
                .unwrap()
                .bytes_limited(4)
                .await
                .unwrap_err();
            assert!(error.to_string().contains("exceeds"), "{error}");
            server.await.unwrap();
        }

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_once(
            listener,
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nabcd".to_vec(),
        ));
        let client = Client::builder().build().unwrap();
        let bytes = client
            .get(format!("http://127.0.0.1:{port}/"))
            .send()
            .await
            .unwrap()
            .bytes_limited(4)
            .await
            .unwrap();
        assert_eq!(&bytes[..], b"abcd");
        server.await.unwrap();
    }

    async fn serve_stalled_bodies(listener: TcpListener) {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            tokio::spawn(async move {
                let mut request = Vec::new();
                let mut chunk = [0u8; 1024];
                while !request.windows(4).any(|window| window == b"\r\n\r\n") {
                    let read = socket.read(&mut chunk).await.unwrap();
                    if read == 0 {
                        return;
                    }
                    request.extend_from_slice(&chunk[..read]);
                }
                socket
                    .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 10\r\n\r\nab")
                    .await
                    .unwrap();
                while socket.read(&mut chunk).await.is_ok_and(|read| read > 0) {}
            });
        }
    }

    #[tokio::test]
    async fn timeout_also_bounds_the_body() {
        use futures_util::StreamExt;

        tokio::time::timeout(Duration::from_secs(5), async {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let server = tokio::spawn(serve_stalled_bodies(listener));
            let client = Client::builder().build().unwrap();
            let get = || {
                client
                    .get(format!("http://127.0.0.1:{port}/"))
                    .timeout(Duration::from_millis(300))
            };

            let started = tokio::time::Instant::now();
            let error = get()
                .send()
                .await
                .unwrap()
                .bytes_limited(1024)
                .await
                .unwrap_err();
            assert!(matches!(error, Error::Timeout), "unexpected error: {error}");
            assert!(started.elapsed() < Duration::from_secs(2));

            let started = tokio::time::Instant::now();
            assert_eq!(get().send().await.unwrap().snippet(1024).await, "ab");
            assert!(started.elapsed() < Duration::from_secs(2));

            let mut stream = std::pin::pin!(get().send().await.unwrap().bytes_stream());
            tokio::time::sleep(Duration::from_millis(400)).await;
            let first = stream.next().await.unwrap().unwrap();
            assert_eq!(&first[..], b"ab");
            server.abort();
        })
        .await
        .expect("body read outlived the request timeout");
    }

    #[tokio::test]
    async fn snippet_truncates_instead_of_failing() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = tokio::spawn(serve_once(
            listener,
            b"HTTP/1.1 500 Oops\r\nContent-Length: 10\r\nConnection: close\r\n\r\n0123456789"
                .to_vec(),
        ));
        let client = Client::builder().build().unwrap();
        let text = client
            .get(format!("http://127.0.0.1:{port}/"))
            .send()
            .await
            .unwrap()
            .snippet(4)
            .await;
        assert_eq!(text, "0123");
        server.await.unwrap();
    }

    #[tokio::test]
    async fn direct_address_filter_resolves_once_per_connection() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct Counting(Arc<AtomicUsize>, SocketAddr);
        impl crate::resolver::Resolve for Counting {
            fn resolve(&self, _host: &str) -> crate::resolver::Resolving {
                self.0.fetch_add(1, Ordering::SeqCst);
                let address = self.1;
                Box::pin(
                    async move { Ok(Box::new(std::iter::once(address)) as crate::resolver::Addrs) },
                )
            }
        }
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(serve_once(
            listener,
            b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok".to_vec(),
        ));
        let lookups = Arc::new(AtomicUsize::new(0));
        let client = Client::builder()
            .resolver_arc(Arc::new(Counting(lookups.clone(), address)))
            .direct_address_filter(|_| true)
            .build()
            .unwrap();
        let body = client
            .get(format!("http://filtered.example:{}/", address.port()))
            .send()
            .await
            .unwrap()
            .text()
            .await
            .unwrap();
        assert_eq!(body, "ok");
        assert_eq!(lookups.load(Ordering::SeqCst), 1);
        server.await.unwrap();
    }
}
