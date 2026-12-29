use std::net::{IpAddr, Ipv4Addr};
use std::time::Duration;

use tokio::task::JoinHandle;

use self::discovery::{fetch_wan_service, ssdp_discover};
use self::forwarder::{Forwarder, PortMapping};
use self::soap::Service;
use super::external_ip::{ExternalIp, Route, Source};

mod discovery;
pub(crate) mod forwarder;
mod soap;
#[cfg(test)]
mod tests;
mod xml;

const DISCOVER_TIMEOUT: Duration = Duration::from_secs(3);
const MIN_RENEWAL: Duration = Duration::from_secs(30);
const RELEASE_WAIT: Duration = Duration::from_millis(500);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MapProto {
    Tcp,
    Udp,
}

impl MapProto {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            MapProto::Tcp => "TCP",
            MapProto::Udp => "UDP",
        }
    }
}

pub(crate) type UpnpHandle = Forwarder;

pub(crate) fn spawn(
    ports: Vec<(u16, MapProto)>,
    lease: Duration,
    after: Option<JoinHandle<()>>,
) -> UpnpHandle {
    let mapping = Upnp {
        ports,
        lease,
        held: Vec::new(),
    };
    Forwarder::spawn(mapping, after)
}

#[derive(Debug, Clone)]
struct Held {
    service: Service,
    port: u16,
    proto: MapProto,
    internal_ip: Ipv4Addr,
}

struct Upnp {
    ports: Vec<(u16, MapProto)>,
    lease: Duration,
    held: Vec<Held>,
}

impl PortMapping for Upnp {
    async fn map(&mut self) -> Option<Duration> {
        match self.discover_and_map().await {
            Ok(0) => None,
            Ok(_) => Some((self.lease / 2).max(MIN_RENEWAL)),
            Err(error) => {
                tracing::debug!("upnp discover/map pass failed: {error}");
                None
            }
        }
    }

    fn mapped(&self) -> usize {
        self.held.len()
    }

    async fn release(&mut self) {
        for held in self.held.drain(..) {
            let release = held
                .service
                .release(held.internal_ip, held.port, held.proto);
            let _ = tokio::time::timeout(RELEASE_WAIT, release).await;
        }
    }
}

impl Upnp {
    async fn discover_and_map(&mut self) -> std::io::Result<usize> {
        let gateway = tokio::task::spawn_blocking(crate::natpmp::default_gateway_ipv4)
            .await
            .ok()
            .flatten();
        let mut mapped = 0;
        for device in ssdp_discover(DISCOVER_TIMEOUT, gateway).await? {
            let service = match fetch_wan_service(&device.location).await {
                Ok(Some(service)) => service,
                Ok(None) => continue,
                Err(error) => {
                    tracing::debug!("upnp description {}: {error}", device.location);
                    continue;
                }
            };
            let responder = *device.received_from.ip();
            let Some(local_ip) = route_local_ipv4(responder) else {
                continue;
            };
            let external_ip = service.external_ip().await.ok();
            // Only the default gateway is believed about our address
            if let Some(reported) = external_ip.filter(|_| gateway == Some(responder)) {
                report_external_address(ExternalIp::shared(), responder, reported);
            }
            for &(port, proto) in &self.ports {
                let url = &service.control_url;
                if let Err(error) = service.map(local_ip, port, proto, self.lease).await {
                    tracing::warn!(
                        "upnp AddPortMapping {} {port} failed via {url}: {error}",
                        proto.as_str()
                    );
                    continue;
                }
                mapped += 1;
                tracing::info!(
                    "upnp mapped {} {port} via {url} (external {external_ip:?})",
                    proto.as_str()
                );
                self.held.retain(|held| {
                    (&held.service.control_url, held.port, held.proto) != (url, port, proto)
                });
                self.held.push(Held {
                    service: service.clone(),
                    port,
                    proto,
                    internal_ip: local_ip,
                });
            }
        }
        Ok(mapped)
    }
}

pub(crate) fn report_external_address(
    external: &ExternalIp,
    gateway: Ipv4Addr,
    reported: Ipv4Addr,
) {
    external.vote(
        IpAddr::V4(reported),
        Source::Gateway,
        IpAddr::V4(gateway),
        Route::Direct,
    );
}

fn route_local_ipv4(gateway: Ipv4Addr) -> Option<Ipv4Addr> {
    let sock = std::net::UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    sock.connect((gateway, 1900)).ok()?;
    match sock.local_addr().ok()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() && !ip.is_loopback() => Some(ip),
        _ => None,
    }
}
