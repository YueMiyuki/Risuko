use std::net::SocketAddr;
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::Duration;

use super::Session;
use crate::api::TorrentIdOrHash;
use crate::dht::Dht;
use crate::torrent::{ManagedTorrent, TorrentCommand};
use crate::upnp::MapProto;

#[derive(Debug, Clone, Copy, Default)]
pub struct UpnpStatus {
    pub enabled: bool,
    pub mapping_count: usize,
    pub discovery_attempts: usize,
    pub natpmp_mapping_count: usize,
    pub natpmp_attempts: usize,
}

pub struct PortMapper {
    ports: Vec<(u16, MapProto)>,
    upnp: crate::upnp::UpnpHandle,
    natpmp: crate::natpmp::NatPmpHandle,
}

impl PortMapper {
    pub fn spawn(
        ports: Vec<(u16, MapProto)>,
        lease: Option<Duration>,
        previous: Option<Self>,
    ) -> Self {
        let lease = lease.unwrap_or(DEFAULT_UPNP_LEASE);
        let (upnp_after, natpmp_after) = previous.map_or((None, None), |previous| {
            (previous.upnp.retire(), previous.natpmp.retire())
        });
        Self {
            upnp: crate::upnp::spawn(ports.clone(), lease, upnp_after),
            natpmp: crate::natpmp::spawn(ports.clone(), lease, natpmp_after),
            ports,
        }
    }

    pub async fn close(self) {
        futures_util::future::join(self.upnp.close(), self.natpmp.close()).await;
    }
}

const DEFAULT_UPNP_LEASE: Duration = Duration::from_secs(300);

pub(super) fn upnp_mapping_specs(
    tcp_port: u16,
    utp_port: Option<u16>,
    dht_port: Option<u16>,
) -> Vec<(u16, MapProto)> {
    let mut mappings = vec![(tcp_port, MapProto::Tcp)];
    for port in [utp_port, dht_port].into_iter().flatten() {
        if !mappings.contains(&(port, MapProto::Udp)) {
            mappings.push((port, MapProto::Udp));
        }
    }
    mappings
}

impl Session {
    fn start_lsd(self: &Arc<Self>) {
        if self.opts.disable_local_service_discovery || self.lsd.lock().is_some() {
            return;
        }
        match crate::lsd::LocalServiceDiscovery::spawn(self.listen_port, Vec::new()) {
            Ok((svc, mut rx)) => {
                let weak = Arc::downgrade(self);
                self.tasks.lock().spawn(async move {
                    while let Some((ih, addr)) = rx.recv().await {
                        let Some(s) = weak.upgrade() else {
                            return;
                        };
                        let Some(handle) = s.get(TorrentIdOrHash::Hash(ih)) else {
                            continue;
                        };
                        let is_private = handle
                            .metadata
                            .load()
                            .as_ref()
                            .is_some_and(|meta| meta.info.private);
                        if !is_private {
                            let _ = handle
                                .cmd_tx()
                                .send(crate::torrent::TorrentCommand::AddPeer(
                                    crate::torrent::PeerCandidate {
                                        addr,
                                        source: crate::torrent::PeerSource::Lsd,
                                    },
                                ))
                                .await;
                        }
                    }
                });
                *self.lsd.lock() = Some(svc);
            }
            Err(e) => tracing::warn!("lsd: not started: {e}"),
        }
    }

    pub async fn ensure_discovery(self: &Arc<Self>) {
        if self.discovery_started.load(Ordering::Acquire) {
            return;
        }
        let _guard = self.discovery_init.lock().await;
        if self.discovery_started.load(Ordering::Acquire) {
            return;
        }
        let existing_dht = self.dht.lock().clone();
        let dht = if self.opts.disable_dht {
            None
        } else if let Some(existing) = existing_dht {
            Some(existing)
        } else {
            let proxy = self.p2p_proxy.read().await.clone();
            let created = crate::dht::Dht::shared_with_proxy(proxy, self.opts.dht.clone()).await;
            if let Some(d) = created.as_ref() {
                d.set_announce_v6(self.v6_listening.load(Ordering::Relaxed));
            } else {
                tracing::warn!("dht: not started");
            }
            *self.dht.lock() = created.clone();
            created
        };
        if self
            .opts
            .listen
            .as_ref()
            .is_some_and(|l| l.enable_upnp_port_forwarding)
        {
            let mut forwarding = self.port_forwarding.lock();
            if forwarding.is_none() {
                let mappings = self.port_mappings(dht.as_ref());
                *forwarding = Some(PortMapper::spawn(mappings, self.upnp_lease(), None));
            }
        }
        self.start_lsd();
        self.discovery_started.store(true, Ordering::Release);
    }

    fn upnp_lease(&self) -> Option<Duration> {
        self.opts.listen.as_ref().and_then(|l| l.upnp_lease)
    }

    fn port_mappings(&self, dht: Option<&Arc<Dht>>) -> Vec<(u16, MapProto)> {
        let utp4_port = self
            .utp
            .as_ref()
            .map(|utp| utp.local_addr())
            .filter(SocketAddr::is_ipv4)
            .map(|addr| addr.port());
        upnp_mapping_specs(
            self.listen_port,
            utp4_port,
            dht.and_then(|dht| dht.local_port_for(false)),
        )
    }

    pub fn lsd_active(&self) -> bool {
        self.lsd.lock().is_some()
    }

    pub fn dht_active(&self) -> bool {
        self.dht.lock().is_some()
    }

    pub fn dht_local_port(&self) -> Option<u16> {
        self.dht.lock().as_ref()?.local_port_for(false)
    }

    pub fn dht_routing_table_len(&self) -> usize {
        self.dht
            .lock()
            .as_ref()
            .map(|d| d.routing_table_len())
            .unwrap_or(0)
    }

    pub fn dht_node_id_compliant(&self) -> Option<bool> {
        self.dht.lock().as_ref()?.node_id_compliant()
    }

    pub fn upnp_status(&self) -> UpnpStatus {
        let guard = self.port_forwarding.lock();
        let Some(forwarding) = guard.as_ref() else {
            return UpnpStatus::default();
        };
        UpnpStatus {
            enabled: true,
            mapping_count: forwarding.upnp.mapping_count(),
            discovery_attempts: forwarding.upnp.attempts(),
            natpmp_mapping_count: forwarding.natpmp.mapping_count(),
            natpmp_attempts: forwarding.natpmp.attempts(),
        }
    }

    pub async fn reconfigure_p2p_proxy(
        &self,
        proxy: Option<risuko_http::ProxyConnector>,
        dht: Option<Arc<Dht>>,
    ) -> Result<(), String> {
        let old_proxy = self.p2p_proxy.read().await.clone();
        let old_dht = self.dht.lock().clone();
        let handles: Vec<Arc<ManagedTorrent>> =
            self.with_torrents(|iter| iter.map(|(_, handle)| handle).collect());
        *self.p2p_proxy.write().await = proxy.clone();
        if let Some(utp) = self.utp.clone() {
            utp.reconfigure_proxy(proxy.clone()).await;
        }
        *self.dht.lock() = dht.clone();
        self.refresh_port_forwarding(dht.as_ref());
        if let Some(next) = dht.as_ref() {
            next.set_announce_v6(self.v6_listening.load(Ordering::Relaxed));
            for claim in self.inner.lock().claims.values() {
                claim.mark(next);
            }
        }

        for handle in &handles {
            if let Err(error) = self.apply_route(handle, proxy.clone(), dht.clone()).await {
                for handle in &handles {
                    let restored = self.apply_route(handle, old_proxy.clone(), old_dht.clone());
                    if let Err(error) = restored.await {
                        tracing::error!("P2P route rollback failed: {error}");
                    }
                }
                if let Some(utp) = self.utp.clone() {
                    utp.reconfigure_proxy(old_proxy.clone()).await;
                }
                *self.p2p_proxy.write().await = old_proxy;
                self.refresh_port_forwarding(old_dht.as_ref());
                *self.dht.lock() = old_dht;
                return Err(error);
            }
        }
        Ok(())
    }

    pub(super) async fn apply_route(
        &self,
        handle: &ManagedTorrent,
        proxy: Option<risuko_http::ProxyConnector>,
        dht: Option<Arc<Dht>>,
    ) -> Result<(), String> {
        let (ack, done) = tokio::sync::oneshot::channel();
        let command = TorrentCommand::ReconfigureP2p {
            proxy,
            replace_proxy: !handle.p2p_proxy_is_task_override,
            dht,
            ack,
        };
        let applied = match handle.cmd_tx().send(command).await {
            Ok(()) => done.await.map_err(|e| format!("interrupted: {e}")),
            Err(e) => Err(format!("failed: {e}")),
        };
        match applied {
            // A torrent removed since the list was taken needs no route
            Err(error) if self.get(TorrentIdOrHash::Id(handle.id)).is_some() => {
                Err(format!("torrent {} route update {error}", handle.id))
            }
            _ => Ok(()),
        }
    }

    fn refresh_port_forwarding(&self, dht: Option<&Arc<Dht>>) {
        let mut forwarding = self.port_forwarding.lock();
        let Some(current) = forwarding.as_ref() else {
            return;
        };
        let mappings = self.port_mappings(dht);
        if current.ports != mappings {
            let previous = forwarding.take();
            *forwarding = Some(PortMapper::spawn(mappings, self.upnp_lease(), previous));
        }
    }
}
