use std::collections::VecDeque;
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use futures_util::stream::{FuturesUnordered, StreamExt};
use tokio::net::{TcpSocket, TcpStream};

use crate::error::{Error, Result};
use crate::io::BoxedIo;
use crate::no_proxy::NoProxy;
use crate::proxy::{self, socks5, Proxy, ProxyScheme};
use crate::resolver::{GlobalResolver, SharedResolver};

const ATTEMPT_DELAY: Duration = Duration::from_millis(300);
const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(15);
const KEEPALIVE_RETRIES: u32 = 4;

pub(crate) type IpFilter = Arc<dyn Fn(IpAddr) -> bool + Send + Sync>;

#[derive(Clone)]
pub(crate) struct Dialer {
    pub(crate) resolver: SharedResolver,
    pub(crate) proxy: Option<Arc<Proxy>>,
    pub(crate) no_proxy: Arc<NoProxy>,
    pub(crate) connect_timeout: Option<Duration>,
    pub(crate) nodelay: bool,
    pub(crate) keepalive: Option<Duration>,
    pub(crate) local_addr: Option<SocketAddr>,
    pub(crate) allows_ip: Option<IpFilter>,
}

impl Default for Dialer {
    fn default() -> Self {
        Self {
            resolver: Arc::new(GlobalResolver),
            proxy: None,
            no_proxy: Arc::default(),
            connect_timeout: None,
            nodelay: true,
            keepalive: None,
            local_addr: None,
            allows_ip: None,
        }
    }
}

impl Dialer {
    pub(crate) fn proxy_for(&self, host: &str, port: u16) -> Option<&Proxy> {
        self.proxy
            .as_deref()
            .filter(|_| !self.no_proxy.matches_host_port(host, Some(port)))
    }

    // An HTTP proxy that is handed plain requests whole instead of tunnelling them
    pub(crate) fn forwarding_proxy(&self, host: &str, port: u16, is_tls: bool) -> Option<&Proxy> {
        self.proxy_for(host, port)
            .filter(|proxy| !is_tls && proxy.scheme() == ProxyScheme::Http)
    }

    pub(crate) async fn within<T>(
        &self,
        timed_out: impl FnOnce() -> Error,
        operation: impl Future<Output = Result<T>>,
    ) -> Result<T> {
        match self.connect_timeout {
            Some(limit) => tokio::time::timeout(limit, operation)
                .await
                .map_err(|_| timed_out())?,
            None => operation.await,
        }
    }

    pub(crate) async fn resolve(&self, host: &str) -> Result<Vec<SocketAddr>> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(vec![SocketAddr::new(ip, 0)]);
        }
        let lookup = async { Ok(self.resolver.resolve(host).await?.collect()) };
        self.within(
            || Error::ConnectTimeout(format!("DNS resolution for {host}")),
            lookup,
        )
        .await
    }

    pub(crate) async fn resolve_one(&self, host: &str, port: u16) -> Result<SocketAddr> {
        first_of(self.resolve(host).await?, host, port)
    }

    // One blocked address refuses the whole name, so a rebinding answer cannot slip one in
    async fn resolve_allowed(&self, host: &str) -> Result<Vec<SocketAddr>> {
        let addrs = self.resolve(host).await?;
        if let Some(allows) = &self.allows_ip {
            if addrs.is_empty() || !addrs.iter().all(|addr| allows(addr.ip())) {
                return Err(Error::Connect(format!(
                    "destination {host} resolved to a blocked address"
                )));
            }
        }
        Ok(addrs)
    }

    pub(crate) async fn connect(&self, host: &str, port: u16) -> Result<BoxedIo> {
        let host = unbracket(host);
        match self.proxy_for(host, port) {
            None => Ok(BoxedIo::new(self.direct(host, port).await?)),
            Some(proxy) => self.tunnel(proxy, host, port).await,
        }
    }

    async fn direct(&self, host: &str, port: u16) -> Result<TcpStream> {
        let addrs = self.resolve_allowed(host).await?;
        self.within(
            || Error::ConnectTimeout(format!("TCP connection to {host}:{port}")),
            self.race(host, port, addrs, self.local_addr),
        )
        .await
    }

    // The source address and address filter are about destinations, not the proxy itself
    pub(crate) async fn dial_proxy(&self, proxy: &Proxy) -> Result<TcpStream> {
        let (host, port) = proxy.endpoint()?;
        let addrs = self.resolve(host).await.map_err(|error| match error {
            Error::ConnectTimeout(what) => Error::ProxyTimeout(what),
            error => error,
        })?;
        self.within(
            || Error::ProxyTimeout(format!("TCP connection to {host}:{port}")),
            self.race(host, port, addrs, None),
        )
        .await
    }

    async fn tunnel(&self, proxy: &Proxy, host: &str, port: u16) -> Result<BoxedIo> {
        match proxy.scheme() {
            ProxyScheme::Http => {
                let stream = self.dial_proxy(proxy).await?;
                self.within(
                    || Error::ProxyTimeout("proxy CONNECT".into()),
                    proxy::http::connect(stream, host, port, proxy),
                )
                .await
            }
            ProxyScheme::Socks5 { resolve_locally } => {
                let target = if resolve_locally {
                    let addrs = self.resolve_allowed(host).await?;
                    socks5::Target::Ip(first_of(addrs, host, port)?)
                } else {
                    socks5::Target::new(host, port)
                };
                let mut stream = self.dial_proxy(proxy).await?;
                let handshake = async {
                    socks5::negotiate(&mut stream, proxy).await?;
                    socks5::request(&mut stream, socks5::CONNECT, target).await
                };
                self.within(|| Error::ProxyTimeout("SOCKS5 connect".into()), handshake)
                    .await?;
                Ok(BoxedIo::new(stream))
            }
        }
    }

    // Happy eyeballs: a new attempt starts when one fails or has been quiet for a moment
    async fn race(
        &self,
        host: &str,
        port: u16,
        addrs: Vec<SocketAddr>,
        local_addr: Option<SocketAddr>,
    ) -> Result<TcpStream> {
        if addrs.is_empty() {
            return Err(Error::Connect(format!("no addresses for {host}")));
        }
        let targets = addrs
            .into_iter()
            .map(|addr| SocketAddr::new(addr.ip(), port))
            .filter(|target| local_addr.is_none_or(|local| local.is_ipv4() == target.is_ipv4()));
        let mut waiting = interleave_by_family(targets);
        let mut attempts = FuturesUnordered::new();
        let mut last_error = None;
        loop {
            if attempts.is_empty() {
                let Some(target) = waiting.pop_front() else {
                    break;
                };
                attempts.push(attempt(target, local_addr));
            }
            tokio::select! {
                biased;
                Some(finished) = attempts.next() => match finished {
                    Ok(stream) => {
                        self.tune(&stream, self.keepalive);
                        return Ok(stream);
                    }
                    Err(error) => last_error = Some(error),
                },
                () = tokio::time::sleep(ATTEMPT_DELAY), if !waiting.is_empty() => {
                    if let Some(target) = waiting.pop_front() {
                        attempts.push(attempt(target, local_addr));
                    }
                }
            }
        }
        Err(Error::Connect(last_error.map_or_else(
            || format!("no addresses for {host} match the configured local address"),
            |error| error.to_string(),
        )))
    }

    pub(crate) fn tune(&self, stream: &TcpStream, keepalive: Option<Duration>) {
        if self.nodelay {
            let _ = stream.set_nodelay(true);
        }
        if let Some(idle) = keepalive {
            let settings = socket2::TcpKeepalive::new()
                .with_time(idle)
                .with_interval(KEEPALIVE_INTERVAL)
                .with_retries(KEEPALIVE_RETRIES);
            let _ = socket2::SockRef::from(stream).set_tcp_keepalive(&settings);
        }
    }
}

pub(crate) fn unbracket(host: &str) -> &str {
    host.trim().trim_start_matches('[').trim_end_matches(']')
}

fn first_of(addrs: Vec<SocketAddr>, host: &str, port: u16) -> Result<SocketAddr> {
    addrs
        .first()
        .map(|addr| SocketAddr::new(addr.ip(), port))
        .ok_or_else(|| Error::Connect(format!("no addresses for {host}")))
}

async fn attempt(target: SocketAddr, local_addr: Option<SocketAddr>) -> io::Result<TcpStream> {
    let Some(local_addr) = local_addr else {
        return TcpStream::connect(target).await;
    };
    let socket = if target.is_ipv4() {
        TcpSocket::new_v4()?
    } else {
        TcpSocket::new_v6()?
    };
    socket.bind(local_addr)?;
    socket.connect(target).await
}

fn interleave_by_family(addrs: impl Iterator<Item = SocketAddr>) -> VecDeque<SocketAddr> {
    let mut addrs = addrs.peekable();
    let starts_v6 = addrs.peek().is_some_and(SocketAddr::is_ipv6);
    let (mut first, mut second): (VecDeque<_>, VecDeque<_>) =
        addrs.partition(|addr| addr.is_ipv6() == starts_v6);
    let mut out = VecDeque::with_capacity(first.len() + second.len());
    while !first.is_empty() || !second.is_empty() {
        out.extend(first.pop_front());
        out.extend(second.pop_front());
    }
    out
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use tokio::net::TcpListener;

    use super::*;

    fn v4(n: u8) -> SocketAddr {
        (Ipv4Addr::new(10, 0, 0, n), 443).into()
    }

    fn v6(n: u16) -> SocketAddr {
        (Ipv6Addr::new(0x2606, 0, 0, 0, 0, 0, 0, n), 443).into()
    }

    #[test]
    fn families_alternate_starting_with_the_first_resolved() {
        for (input, expected) in [
            (
                vec![v4(1), v4(2), v6(1), v6(2)],
                vec![v4(1), v6(1), v4(2), v6(2)],
            ),
            (
                vec![v6(1), v6(2), v6(3), v4(1)],
                vec![v6(1), v4(1), v6(2), v6(3)],
            ),
            (vec![v4(1), v4(2)], vec![v4(1), v4(2)]),
        ] {
            assert_eq!(interleave_by_family(input.into_iter()), expected);
        }
    }

    #[tokio::test]
    async fn a_refused_address_fails_over_to_the_next() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let dead: SocketAddr = "[::1]:0".parse().unwrap();
        let live: SocketAddr = "127.0.0.1:0".parse().unwrap();
        let dialer = Dialer::default();

        let stream = dialer
            .race("both", port, vec![dead, live], None)
            .await
            .unwrap();
        assert!(stream.peer_addr().unwrap().is_ipv4());

        drop(listener);
        assert!(matches!(
            dialer.race("both", port, vec![dead, live], None).await,
            Err(Error::Connect(_))
        ));
    }
}
