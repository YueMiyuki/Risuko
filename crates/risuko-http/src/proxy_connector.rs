use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use crate::dial::{unbracket, Dialer};
use crate::error::{Error, Result};
use crate::io::BoxedIo;
use crate::no_proxy::NoProxy;
use crate::proxy::{Proxy, ProxyScheme};
use crate::udp::ProxyDatagram;

// Raw TCP and UDP for the peer protocols, each side with its own proxy if wanted
#[derive(Clone)]
pub struct ProxyConnector {
    tcp: Dialer,
    udp: Option<Dialer>,
}

impl Default for ProxyConnector {
    fn default() -> Self {
        Self::direct()
    }
}

impl fmt::Debug for ProxyConnector {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let redacted = |dialer: &Dialer| dialer.proxy.as_deref().map(Proxy::redacted_url);
        f.debug_struct("ProxyConnector")
            .field("proxy", &redacted(&self.tcp))
            .field("no_proxy", &self.tcp.no_proxy)
            .field("udp_proxy", &redacted(self.udp_dialer()))
            .field("udp_no_proxy", &self.udp_dialer().no_proxy)
            .finish()
    }
}

impl ProxyConnector {
    pub fn new(proxy: Option<Proxy>) -> Self {
        let no_proxy = proxy
            .as_ref()
            .and_then(|proxy| proxy.no_proxy.clone())
            .unwrap_or_default();
        Self {
            tcp: Dialer {
                proxy: proxy.map(Arc::new),
                no_proxy,
                ..Dialer::default()
            },
            udp: None,
        }
    }

    pub fn direct() -> Self {
        Self::new(None)
    }

    pub fn from_proxy(proxy: Proxy) -> Self {
        Self::new(Some(proxy))
    }

    pub(crate) fn udp_dialer(&self) -> &Dialer {
        self.udp.as_ref().unwrap_or(&self.tcp)
    }

    fn for_both(mut self, change: impl Fn(&mut Dialer)) -> Self {
        change(&mut self.tcp);
        if let Some(udp) = &mut self.udp {
            change(udp);
        }
        self
    }

    pub fn with_udp_proxy(mut self, udp: Option<ProxyConnector>) -> Self {
        self.udp = udp.map(|connector| connector.udp.unwrap_or(connector.tcp));
        self
    }

    pub fn with_no_proxy(self, no_proxy: NoProxy) -> Self {
        let no_proxy = Arc::new(no_proxy);
        self.for_both(|dialer| dialer.no_proxy = no_proxy.clone())
    }

    pub fn connect_timeout(self, timeout: Duration) -> Self {
        self.for_both(|dialer| dialer.connect_timeout = Some(timeout))
    }

    #[cfg(test)]
    pub(crate) fn resolver(self, resolver: impl crate::resolver::Resolve + 'static) -> Self {
        let resolver: crate::resolver::SharedResolver = Arc::new(resolver);
        self.for_both(|dialer| dialer.resolver = resolver.clone())
    }

    pub fn proxy(&self) -> Option<Proxy> {
        self.tcp.proxy.as_deref().cloned()
    }

    pub fn udp_proxy(&self) -> Option<Proxy> {
        self.udp_dialer().proxy.as_deref().cloned()
    }

    pub fn has_proxy(&self) -> bool {
        self.tcp.proxy.is_some() || self.udp_dialer().proxy.is_some()
    }

    pub fn supports_udp(&self) -> bool {
        self.udp_dialer()
            .proxy
            .as_deref()
            .is_none_or(|proxy| proxy.scheme() != ProxyScheme::Http)
    }

    pub fn no_proxy(&self) -> Option<NoProxy> {
        Some(NoProxy::clone(&self.tcp.no_proxy))
    }

    pub fn udp_no_proxy(&self) -> Option<NoProxy> {
        Some(NoProxy::clone(&self.udp_dialer().no_proxy))
    }

    pub async fn connect_tcp(&self, host: &str, port: u16) -> Result<BoxedIo> {
        let host = unbracket(host);
        let timed_out = || {
            let what = format!("TCP connection to {host}:{port}");
            match self.tcp.proxy_for(host, port) {
                Some(_) => Error::ProxyTimeout(what),
                None => Error::ConnectTimeout(what),
            }
        };
        self.tcp
            .within(timed_out, self.tcp.connect(host, port))
            .await
    }

    pub async fn bind_udp(&self) -> Result<ProxyDatagram> {
        let dialer = self.udp_dialer();
        dialer
            .within(
                || Error::ProxyTimeout("UDP association".into()),
                ProxyDatagram::bind(dialer.clone()),
            )
            .await
    }

    // With a bypass list, a proxy that cannot be reached still lets the bypassed peers through
    pub async fn bind_udp_with_bypass(&self) -> Result<ProxyDatagram> {
        match self.bind_udp().await {
            Err(error) if self.can_bypass_udp() => {
                ProxyDatagram::blocked(self.udp_dialer().clone(), error).await
            }
            bound => bound,
        }
    }

    pub(crate) fn can_bypass_udp(&self) -> bool {
        let udp = self.udp_dialer();
        udp.proxy.is_some() && !udp.no_proxy.is_empty()
    }
}

#[cfg(test)]
mod tests;
