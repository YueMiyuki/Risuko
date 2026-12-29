mod message;

use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio::sync::watch;

use crate::builder::ClientBuilder;
use crate::client::Client;
use crate::error::{Error, Result};
use crate::redirect::Policy;
use crate::resolver::{Addrs, GaiResolver, Resolve, Resolving};
use message::{encode_query, parse_response, TYPE_A, TYPE_AAAA};

const MIN_TTL: Duration = Duration::from_secs(30);
const MAX_TTL: Duration = Duration::from_secs(3600);
const NEGATIVE_TTL: Duration = Duration::from_secs(5);
const QUERY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_CACHE_ENTRIES: usize = 1024;

#[derive(Clone, Debug)]
pub struct DohConfig {
    pub url: String,
    pub bootstrap: Vec<IpAddr>,
    pub fallback: bool,
}

#[derive(Clone)]
enum Answer {
    Found(Vec<IpAddr>),
    NoSuchName,
    Failed,
}

#[derive(Clone)]
pub struct DohResolver {
    inner: Arc<Inner>,
}

struct Inner {
    url: String,
    fallback: bool,
    client: Client,
    cache: Mutex<HashMap<String, (Answer, Instant)>>,
    // One lookup per name at a time; the others wait for its sender to go
    inflight: Mutex<HashMap<String, watch::Receiver<()>>>,
    next_id: AtomicU16,
}

struct Claim {
    inner: Arc<Inner>,
    host: String,
    _done: watch::Sender<()>,
}

impl Drop for Claim {
    fn drop(&mut self) {
        lock(&self.inner.inflight).remove(&self.host);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl DohResolver {
    pub fn new(cfg: DohConfig) -> Result<Self> {
        let url = url::Url::parse(&cfg.url).map_err(|e| Error::Url(e.to_string()))?;
        if url.scheme() != "https" {
            return Err(Error::Url(format!(
                "DoH endpoint must be https://, got {}",
                url.scheme()
            )));
        }
        let host = url
            .host_str()
            .ok_or_else(|| Error::Url("DoH endpoint missing host".into()))?
            .to_string();
        let bootstrap = Arc::new(BootstrapResolver {
            host,
            ips: cfg.bootstrap,
        });
        let client = ClientBuilder::new()
            .resolver(bootstrap)
            .redirect(Policy::none())
            .connect_timeout(QUERY_TIMEOUT)
            .timeout(QUERY_TIMEOUT)
            .pool_max_idle_per_host(2)
            .build()?;

        Ok(Self {
            inner: Arc::new(Inner {
                url: cfg.url,
                fallback: cfg.fallback,
                client,
                cache: Mutex::default(),
                inflight: Mutex::default(),
                next_id: AtomicU16::new(1),
            }),
        })
    }

    fn cached(&self, host: &str) -> Option<Answer> {
        let mut cache = lock(&self.inner.cache);
        let (answer, expires) = cache.get(host)?;
        if *expires > Instant::now() {
            return Some(answer.clone());
        }
        cache.remove(host);
        None
    }

    fn remember(&self, host: &str, answer: Answer, ttl: Duration) {
        let mut cache = lock(&self.inner.cache);
        let now = Instant::now();
        if cache.len() >= MAX_CACHE_ENTRIES {
            cache.retain(|_, (_, expires)| *expires > now);
        }
        if cache.len() >= MAX_CACHE_ENTRIES {
            let oldest = cache
                .iter()
                .min_by_key(|(_, (_, expires))| *expires)
                .map(|(host, _)| host.clone());
            if let Some(oldest) = oldest {
                cache.remove(&oldest);
            }
        }
        cache.insert(host.to_string(), (answer, now + ttl));
    }

    fn claim(&self, host: &str) -> std::result::Result<Claim, watch::Receiver<()>> {
        let mut inflight = lock(&self.inner.inflight);
        if let Some(done) = inflight.get(host) {
            return Err(done.clone());
        }
        let (done, waiting) = watch::channel(());
        inflight.insert(host.to_string(), waiting);
        Ok(Claim {
            inner: self.inner.clone(),
            host: host.to_string(),
            _done: done,
        })
    }

    async fn query(&self, host: &str, record: u16) -> Result<(Vec<IpAddr>, Duration)> {
        let id = self.inner.next_id.fetch_add(1, Ordering::Relaxed);
        let response = self
            .inner
            .client
            .post(self.inner.url.as_str())
            .header("content-type", "application/dns-message")
            .header("accept", "application/dns-message")
            .body(encode_query(id, host, record)?)
            .send()
            .await?;
        let status = response.status();
        if !status.is_success() {
            return Err(Error::Status(status));
        }
        parse_response(&response.bytes_limited(64 * 1024).await?, record)
    }

    async fn query_both(&self, host: &str) -> Result<(Vec<IpAddr>, Duration)> {
        let (v4, v6) = tokio::join!(self.query(host, TYPE_A), self.query(host, TYPE_AAAA));
        let mut addrs = Vec::new();
        let mut ttl = MAX_TTL;
        let mut failure = None;
        for answer in [v6, v4] {
            match answer {
                Ok((found, found_ttl)) => {
                    if !found.is_empty() {
                        ttl = ttl.min(found_ttl);
                    }
                    addrs.extend(found);
                }
                Err(Error::NoRecords) => {}
                Err(error) => failure = Some(error),
            }
        }
        if addrs.is_empty() {
            return Err(failure.unwrap_or(Error::NoRecords));
        }
        Ok((addrs, ttl.clamp(MIN_TTL, MAX_TTL)))
    }

    // Only a failure to ask falls back to system DNS; a name that does not exist stays that way
    async fn answer(&self, host: &str, answer: Answer, error: Option<Error>) -> Result<Addrs> {
        match answer {
            Answer::Found(ips) => Ok(to_addrs(ips)),
            Answer::Failed if self.inner.fallback => {
                if let Some(error) = error {
                    tracing::warn!("DoH resolve failed for {host}: {error}; using system DNS");
                }
                GaiResolver.resolve(host).await
            }
            Answer::Failed | Answer::NoSuchName => Err(error.unwrap_or(Error::NoRecords)),
        }
    }

    async fn lookup(self, host: String) -> Result<Addrs> {
        if let Ok(ip) = host.parse::<IpAddr>() {
            return Ok(to_addrs(vec![ip]));
        }
        let claim = loop {
            if let Some(answer) = self.cached(&host) {
                return self.answer(&host, answer, None).await;
            }
            match self.claim(&host) {
                Ok(claim) => break claim,
                Err(mut done) => {
                    let _ = done.changed().await;
                }
            }
        };
        // Somebody may have finished between the cache check and the claim
        if let Some(answer) = self.cached(&host) {
            drop(claim);
            return self.answer(&host, answer, None).await;
        }
        let (answer, ttl, error) = match self.query_both(&host).await {
            Ok((ips, ttl)) => (Answer::Found(ips), ttl, None),
            Err(Error::NoRecords) => (Answer::NoSuchName, NEGATIVE_TTL, None),
            Err(error) => (Answer::Failed, NEGATIVE_TTL, Some(error)),
        };
        self.remember(&host, answer.clone(), ttl);
        drop(claim);
        self.answer(&host, answer, error).await
    }
}

impl Resolve for DohResolver {
    fn resolve(&self, host: &str) -> Resolving {
        Box::pin(self.clone().lookup(host.to_string()))
    }
}

fn to_addrs(ips: Vec<IpAddr>) -> Addrs {
    Box::new(ips.into_iter().map(|ip| SocketAddr::new(ip, 0)))
}

// Resolves the endpoint itself and nothing else
struct BootstrapResolver {
    host: String,
    ips: Vec<IpAddr>,
}

impl Resolve for BootstrapResolver {
    fn resolve(&self, host: &str) -> Resolving {
        if !host.eq_ignore_ascii_case(&self.host) {
            return Box::pin(async {
                Err(Error::Connect(
                    "DoH bootstrap refused unexpected host".into(),
                ))
            });
        }
        if self.ips.is_empty() {
            return GaiResolver.resolve(host);
        }
        let addrs = to_addrs(self.ips.clone());
        Box::pin(async move { Ok(addrs) })
    }
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use super::*;

    fn resolver(fallback: bool) -> DohResolver {
        DohResolver::new(DohConfig {
            url: "https://127.0.0.1:1/dns-query".into(),
            bootstrap: vec![IpAddr::V4(Ipv4Addr::LOCALHOST)],
            fallback,
        })
        .unwrap()
    }

    #[test]
    fn a_plain_http_endpoint_is_refused() {
        let cfg = DohConfig {
            url: "http://insecure.example/dns-query".into(),
            bootstrap: vec![],
            fallback: true,
        };
        assert!(DohResolver::new(cfg).is_err());
    }

    #[tokio::test]
    async fn a_waiter_wakes_and_reads_the_negative_answer() {
        let resolver = resolver(true);
        let host = "nxdomain.example";
        let claim = resolver
            .claim(host)
            .unwrap_or_else(|_| panic!("name is free"));
        let waiting = resolver.clone();
        let waiter = tokio::spawn(async move { waiting.resolve(host).await });
        tokio::task::yield_now().await;

        resolver.remember(host, Answer::NoSuchName, NEGATIVE_TTL);
        drop(claim);

        let answer = tokio::time::timeout(Duration::from_secs(2), waiter)
            .await
            .expect("waiter wakes when the claim goes")
            .unwrap();
        assert!(matches!(answer, Err(Error::NoRecords)));
        assert!(lock(&resolver.inner.inflight).is_empty());
    }
}
