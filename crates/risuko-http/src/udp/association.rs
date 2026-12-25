use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::task::AbortHandle;

use super::{ProxyDatagram, ProxyDatagramSource, Route};
use crate::error::{Error, Result};
use crate::proxy_connector::ProxyConnector;

const REBIND_INITIAL_DELAY: Duration = Duration::from_millis(500);
const REBIND_MAX_DELAY: Duration = Duration::from_secs(30);

// A datagram route that is bound again whenever the proxy drops it
pub struct ProxyAssociation {
    current: watch::Receiver<Arc<ProxyDatagram>>,
    keeper: AbortHandle,
}

impl Drop for ProxyAssociation {
    fn drop(&mut self) {
        self.keeper.abort();
    }
}

impl ProxyAssociation {
    pub fn new(connector: ProxyConnector, with_bypass: bool, datagram: ProxyDatagram) -> Self {
        let (sender, current) = watch::channel(Arc::new(datagram));
        let keeper = tokio::spawn(keep_bound(connector, with_bypass, sender)).abort_handle();
        Self { current, keeper }
    }

    pub fn current(&self) -> Arc<ProxyDatagram> {
        self.current.borrow().clone()
    }

    pub fn local_addr(&self) -> Result<SocketAddr> {
        self.current().local_addr()
    }

    pub async fn send_to(&self, payload: &[u8], target: SocketAddr) -> Result<usize> {
        self.current().send_to(payload, target).await
    }

    pub async fn send_to_host(&self, payload: &[u8], host: &str, port: u16) -> Result<usize> {
        self.current().send_to_host(payload, host, port).await
    }

    pub async fn recv_from_target(
        &self,
        buffer: &mut [u8],
    ) -> Result<(usize, ProxyDatagramSource)> {
        let mut changes = self.current.clone();
        loop {
            let datagram = changes.borrow_and_update().clone();
            tokio::select! {
                biased;
                received = datagram.recv_from_target(buffer) => match received {
                    Err(Error::AssociationClosed) => {
                        changes.changed().await.map_err(|_| Error::AssociationClosed)?;
                    }
                    received => return received,
                },
                Ok(()) = changes.changed() => {}
            }
        }
    }
}

async fn keep_bound(
    connector: ProxyConnector,
    with_bypass: bool,
    sender: watch::Sender<Arc<ProxyDatagram>>,
) {
    loop {
        let current = sender.borrow().clone();
        match &current.route {
            Route::Direct => return std::future::pending().await,
            Route::Relayed { closed, .. } => closed.cancelled().await,
            Route::Blocked(_) => {}
        }
        drop(current);
        tracing::warn!("SOCKS5 UDP association unavailable; binding again");
        let mut delay = REBIND_INITIAL_DELAY;
        loop {
            tokio::time::sleep(delay).await;
            let error = match connector.bind_udp().await {
                Ok(datagram) => {
                    sender.send_replace(Arc::new(datagram));
                    break;
                }
                Err(error) => error,
            };
            tracing::debug!("SOCKS5 UDP rebind failed: {error}");
            delay = (delay * 2).min(REBIND_MAX_DELAY);
            // Bypassed peers keep working while the proxy is away
            let is_blocked = sender.borrow().is_blocked();
            if with_bypass && !is_blocked && connector.can_bypass_udp() {
                let dialer = connector.udp_dialer().clone();
                if let Ok(datagram) = ProxyDatagram::blocked(dialer, error).await {
                    sender.send_replace(Arc::new(datagram));
                }
            }
        }
    }
}
