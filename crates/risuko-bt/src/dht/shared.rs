use std::sync::Arc;

use super::{Dht, DhtOptions};

#[derive(Clone)]
pub(super) struct SharedDht {
    pub(super) dht: Option<Arc<Dht>>,
    pub(super) proxy_requested: Option<bool>,
    pub(super) options: DhtOptions,
}

impl SharedDht {
    const EMPTY: Self = Self {
        dht: None,
        proxy_requested: None,
        options: DhtOptions {
            port: None,
            routing_state_path: None,
        },
    };

    fn is_running_as(&self, proxied: bool, options: &DhtOptions) -> bool {
        self.proxy_requested == Some(proxied)
            && &self.options == options
            && self.dht.as_ref().is_some_and(|dht| dht.is_running())
    }
}

pub(super) static SHARED: tokio::sync::Mutex<SharedDht> =
    tokio::sync::Mutex::const_new(SharedDht::EMPTY);
// Held while a DHT starts, so the state lock stays free for readers
static STARTING: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

fn is_same(a: Option<&Arc<Dht>>, b: Option<&Arc<Dht>>) -> bool {
    match (a, b) {
        (Some(a), Some(b)) => Arc::ptr_eq(a, b),
        (None, None) => true,
        _ => false,
    }
}

pub struct DhtRouteSwap {
    before: SharedDht,
    next: Option<Arc<Dht>>,
}

impl DhtRouteSwap {
    pub fn next(&self) -> Option<Arc<Dht>> {
        self.next.clone()
    }

    pub async fn commit(self) {
        let is_current = is_same(SHARED.lock().await.dht.as_ref(), self.next.as_ref());
        let retired = if is_current {
            self.before
                .dht
                .filter(|previous| !is_same(Some(previous), self.next.as_ref()))
        } else {
            tracing::debug!("ignoring stale DHT route commit");
            self.next
        };
        if let Some(retired) = retired {
            retired.shutdown().await;
        }
    }

    pub async fn rollback(self) -> Option<Arc<Dht>> {
        let (retired, restored) = {
            let mut shared = SHARED.lock().await;
            if is_same(shared.dht.as_ref(), self.next.as_ref()) {
                let retired = shared
                    .dht
                    .take()
                    .filter(|next| !is_same(Some(next), self.before.dht.as_ref()));
                let restored = self.before.dht.clone();
                *shared = self.before;
                (retired, restored)
            } else {
                tracing::debug!("ignoring stale DHT route rollback");
                (self.next, shared.dht.clone())
            }
        };
        if let Some(retired) = retired {
            retired.shutdown().await;
        }
        restored
    }
}

impl Dht {
    pub async fn current_shared() -> Option<Arc<Dht>> {
        SHARED.lock().await.dht.clone()
    }

    pub async fn prepare_shared_with_proxy(
        proxy: Option<risuko_http::ProxyConnector>,
        options: DhtOptions,
    ) -> Result<DhtRouteSwap, String> {
        let _starting = STARTING.lock().await;
        let is_proxied = proxy.is_some();
        let before = {
            let mut shared = SHARED.lock().await;
            let before = shared.clone();
            shared.proxy_requested = Some(is_proxied);
            before
        };
        if !is_proxied && before.is_running_as(false, &options) {
            let next = before.dht.clone();
            return Ok(DhtRouteSwap { before, next });
        }
        let next = match Self::start_warm(proxy, options.clone(), before.dht.as_ref()).await {
            Ok(next) => next,
            Err(error) => {
                SHARED.lock().await.proxy_requested = before.proxy_requested.or(Some(is_proxied));
                return Err(error.to_string());
            }
        };
        {
            let mut shared = SHARED.lock().await;
            shared.dht = Some(next.clone());
            shared.options = options;
        }
        if let Some(previous) = &before.dht {
            previous.cancel_lookups();
        }
        Ok(DhtRouteSwap {
            before,
            next: Some(next),
        })
    }

    pub async fn shared_with_proxy(
        proxy: Option<risuko_http::ProxyConnector>,
        options: DhtOptions,
    ) -> Option<Arc<Dht>> {
        let _starting = STARTING.lock().await;
        let is_proxied = proxy.is_some();
        let previous = {
            let shared = SHARED.lock().await;
            if shared.is_running_as(is_proxied, &options) {
                return shared.dht.clone();
            }
            // A proxied DHT that failed to start must not be replaced by a direct one
            if !is_proxied && shared.proxy_requested == Some(true) && shared.dht.is_none() {
                return None;
            }
            shared.dht.clone()
        };
        let next = match Self::start_warm(proxy, options.clone(), previous.as_ref()).await {
            Ok(next) => next,
            Err(error) => {
                let mut shared = SHARED.lock().await;
                shared.proxy_requested = shared.proxy_requested.or(Some(is_proxied));
                tracing::warn!(
                    proxied = is_proxied,
                    "DHT runtime initialization failed: {error}"
                );
                return None;
            }
        };
        *SHARED.lock().await = SharedDht {
            dht: Some(next.clone()),
            proxy_requested: Some(is_proxied),
            options,
        };
        if let Some(previous) = previous {
            previous.shutdown().await;
        }
        Some(next)
    }

    async fn start_warm(
        proxy: Option<risuko_http::ProxyConnector>,
        options: DhtOptions,
        previous: Option<&Arc<Dht>>,
    ) -> std::io::Result<Arc<Dht>> {
        let known = previous
            .map(|dht| dht.routing_snapshot())
            .unwrap_or_default();
        let dht = Dht::spawn_with_options(proxy, options).await?;
        dht.add_bootstrap_nodes(known);
        #[cfg(not(test))]
        {
            let warming = dht.clone();
            tokio::spawn(async move { warming.bootstrap().await });
        }
        Ok(dht)
    }
}
