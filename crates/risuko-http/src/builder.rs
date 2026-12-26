use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use http::header::{HeaderMap, HeaderValue};
use hyper_util::client::legacy::Client as HyperClient;
use hyper_util::rt::{TokioExecutor, TokioTimer};

use crate::client::Client;
use crate::connector::Connector;
use crate::cookies::Jar;
use crate::dial::Dialer;
use crate::error::Result;
use crate::no_proxy::NoProxy;
use crate::proxy::Proxy;
use crate::redirect::Policy;
use crate::resolver::SharedResolver;
use crate::tls;

const H2_STREAM_WINDOW: u32 = 6 << 20;
const H2_CONNECTION_WINDOW: u32 = 15 << 20;

pub struct ClientBuilder {
    dialer: Dialer,
    no_proxy: Option<NoProxy>,
    user_agent: Option<HeaderValue>,
    default_headers: HeaderMap,
    redirect: Policy,
    timeout: Option<Duration>,
    pool_idle_timeout: Duration,
    pool_max_idle_per_host: Option<usize>,
    gzip: bool,
    deflate: bool,
    accept_invalid_certs: bool,
    cookie_jar: Option<Arc<Jar>>,
    http1_only: bool,
}

impl Default for ClientBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl ClientBuilder {
    pub fn new() -> Self {
        Self {
            dialer: Dialer::default(),
            no_proxy: None,
            user_agent: None,
            default_headers: HeaderMap::new(),
            redirect: Policy::default(),
            timeout: None,
            pool_idle_timeout: Duration::from_secs(90),
            pool_max_idle_per_host: None,
            gzip: false,
            deflate: false,
            accept_invalid_certs: false,
            cookie_jar: None,
            http1_only: false,
        }
    }

    pub fn http1_only(mut self, on: bool) -> Self {
        self.http1_only = on;
        self
    }

    pub fn user_agent<V: TryInto<HeaderValue>>(mut self, user_agent: V) -> Self {
        self.user_agent = user_agent.try_into().ok();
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

    pub fn timeout(mut self, timeout: Duration) -> Self {
        self.timeout = Some(timeout);
        self
    }

    pub fn connect_timeout(mut self, timeout: Duration) -> Self {
        self.dialer.connect_timeout = Some(timeout);
        self
    }

    pub fn pool_idle_timeout(mut self, timeout: Duration) -> Self {
        self.pool_idle_timeout = timeout;
        self
    }

    pub fn pool_max_idle_per_host(mut self, max: usize) -> Self {
        self.pool_max_idle_per_host = Some(max);
        self
    }

    pub fn tcp_nodelay(mut self, on: bool) -> Self {
        self.dialer.nodelay = on;
        self
    }

    pub fn tcp_keepalive(mut self, idle: impl Into<Option<Duration>>) -> Self {
        self.dialer.keepalive = idle.into();
        self
    }

    pub fn gzip(mut self, on: bool) -> Self {
        self.gzip = on;
        self
    }

    pub fn deflate(mut self, on: bool) -> Self {
        self.deflate = on;
        self
    }

    pub fn danger_accept_invalid_certs(mut self, on: bool) -> Self {
        self.accept_invalid_certs = on;
        self
    }

    pub fn proxy(mut self, proxy: Proxy) -> Self {
        self.dialer.proxy = Some(Arc::new(proxy));
        self
    }

    pub fn no_proxy(mut self, no_proxy: NoProxy) -> Self {
        self.no_proxy = Some(no_proxy);
        self
    }

    pub fn cookie_provider(mut self, jar: Arc<Jar>) -> Self {
        self.cookie_jar = Some(jar);
        self
    }

    pub(crate) fn resolver(mut self, resolver: SharedResolver) -> Self {
        self.dialer.resolver = resolver;
        self
    }

    pub fn local_socket_address(mut self, address: SocketAddr) -> Self {
        self.dialer.local_addr = Some(address);
        self
    }

    pub fn direct_address_filter(
        mut self,
        filter: impl Fn(IpAddr) -> bool + Send + Sync + 'static,
    ) -> Self {
        self.dialer.allows_ip = Some(Arc::new(filter));
        self
    }

    pub fn build(self) -> Result<Client> {
        tls::install_crypto_provider();
        let mut dialer = self.dialer;
        let no_proxy = self
            .no_proxy
            .map(Arc::new)
            .or_else(|| dialer.proxy.as_ref()?.no_proxy.clone());
        dialer.no_proxy = no_proxy.unwrap_or_default();

        let mut hyper = HyperClient::builder(TokioExecutor::new());
        hyper
            .pool_timer(TokioTimer::new())
            .pool_idle_timeout(self.pool_idle_timeout)
            .http2_initial_stream_window_size(H2_STREAM_WINDOW)
            .http2_initial_connection_window_size(H2_CONNECTION_WINDOW);
        if let Some(max) = self.pool_max_idle_per_host {
            hyper.pool_max_idle_per_host(max);
        }
        let hyper = hyper.build(Connector {
            dialer: dialer.clone(),
            tls: Arc::default(),
            accept_invalid_certs: self.accept_invalid_certs,
            http1_only: self.http1_only,
        });

        let accept_encoding = match (self.gzip, self.deflate) {
            (true, true) => Some("gzip, deflate"),
            (true, false) => Some("gzip"),
            (false, true) => Some("deflate"),
            (false, false) => None,
        };
        let mut default_headers = self.default_headers;
        if let Some(user_agent) = self.user_agent {
            default_headers.insert(http::header::USER_AGENT, user_agent);
        }

        Ok(Client::new(crate::client::Inner {
            hyper,
            dialer,
            default_headers,
            redirect: self.redirect,
            timeout: self.timeout,
            gzip: self.gzip,
            deflate: self.deflate,
            accept_encoding: accept_encoding.map(HeaderValue::from_static),
            cookie_jar: self.cookie_jar,
        }))
    }
}
