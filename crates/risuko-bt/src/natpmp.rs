use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use rand::RngExt;
use tokio::net::UdpSocket;
use tokio::task::JoinHandle;

use self::packet::{
    natpmp_map_request, parse_natpmp_external_response, parse_natpmp_map_response,
    parse_pcp_map_response, pcp_map_request, Reply, NATPMP_OPCODE_EXTERNAL, NATPMP_VERSION,
};
use super::external_ip::ExternalIp;
use super::upnp::forwarder::{Forwarder, PortMapping};
use super::upnp::{report_external_address, MapProto};

pub(crate) use gateway::default_gateway_ipv4;

mod gateway;
mod packet;
#[cfg(test)]
mod tests;

const SERVER_PORT: u16 = 5351;
const FIRST_WAIT: Duration = Duration::from_millis(250);
const ATTEMPTS: u32 = 3;
const RELEASE_WAIT: Duration = Duration::from_millis(500);
const DEFAULT_LIFETIME: u32 = 7200;
const MIN_RENEWAL: Duration = Duration::from_secs(30);
const MAX_RENEWAL: Duration = Duration::from_secs(3600);

type GatewayLookup = Arc<dyn Fn() -> Option<SocketAddr> + Send + Sync>;

pub(crate) type NatPmpHandle = Forwarder;

pub(crate) fn spawn(
    ports: Vec<(u16, MapProto)>,
    lease: Duration,
    after: Option<JoinHandle<()>>,
) -> NatPmpHandle {
    spawn_with(ports, lease, Arc::new(default_gateway), after)
}

fn spawn_with(
    ports: Vec<(u16, MapProto)>,
    lease: Duration,
    lookup: GatewayLookup,
    after: Option<JoinHandle<()>>,
) -> NatPmpHandle {
    Forwarder::spawn(Mapper::new(ports, lease, lookup), after)
}

fn default_gateway() -> Option<SocketAddr> {
    default_gateway_ipv4().map(|ip| SocketAddr::from((ip, SERVER_PORT)))
}

fn renewal_after(granted: Duration, requested: Duration) -> Duration {
    (granted.min(requested) / 2).clamp(MIN_RENEWAL, MAX_RENEWAL)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Dialect {
    Pcp,
    NatPmp,
}

impl Dialect {
    fn name(self) -> &'static str {
        match self {
            Dialect::Pcp => "pcp",
            Dialect::NatPmp => "nat-pmp",
        }
    }
}

#[derive(Debug, Clone)]
struct Held {
    port: u16,
    proto: MapProto,
    nonce: [u8; 12],
    dialect: Dialect,
}

struct Mapper {
    ports: Vec<(u16, MapProto, [u8; 12])>,
    lifetime: u32,
    lookup: GatewayLookup,
    gateway: Option<SocketAddr>,
    dialect: Option<Dialect>,
    // What the router may still hold for us, also when the last renewal got no answer
    held: Vec<Held>,
    mapped: usize,
}

impl PortMapping for Mapper {
    async fn map(&mut self) -> Option<Duration> {
        let lookup = self.lookup.clone();
        let gateway = tokio::task::spawn_blocking(move || lookup())
            .await
            .ok()
            .flatten();
        let Some(gateway) = gateway else {
            tracing::debug!("nat-pmp/pcp: no IPv4 default gateway");
            self.mapped = 0;
            return None;
        };
        self.pass(gateway).await.unwrap_or_else(|error| {
            tracing::debug!("nat-pmp/pcp pass failed: {error}");
            None
        })
    }

    fn mapped(&self) -> usize {
        self.mapped
    }

    async fn release(&mut self) {
        self.mapped = 0;
        let Some(gateway) = self.gateway.filter(|_| !self.held.is_empty()) else {
            return;
        };
        let Ok((sock, client)) = connect(gateway).await else {
            self.held.clear();
            return;
        };
        // Forgotten only once sent, as closing can cut a pass off in the middle of this
        while let Some(m) = self.held.first().cloned() {
            let request = match m.dialect {
                Dialect::Pcp => pcp_map_request(&m.nonce, m.proto, m.port, client, 0).to_vec(),
                Dialect::NatPmp => natpmp_map_request(m.proto, m.port, 0, 0).to_vec(),
            };
            let _ = transact(&sock, &request, RELEASE_WAIT, 1, |_| Some(())).await;
            self.held.remove(0);
        }
    }
}

impl Mapper {
    fn new(ports: Vec<(u16, MapProto)>, lease: Duration, lookup: GatewayLookup) -> Self {
        let lifetime = match u32::try_from(lease.as_secs()).unwrap_or(u32::MAX) {
            0 => DEFAULT_LIFETIME,
            secs => secs,
        };
        Self {
            ports: ports
                .into_iter()
                .map(|(port, proto)| (port, proto, rand::rng().random()))
                .collect(),
            lifetime,
            lookup,
            gateway: None,
            dialect: None,
            held: Vec::new(),
            mapped: 0,
        }
    }

    async fn pass(&mut self, gateway: SocketAddr) -> std::io::Result<Option<Duration>> {
        if self.gateway != Some(gateway) {
            self.release().await;
            self.gateway = Some(gateway);
            self.dialect = None;
        }
        self.mapped = 0;
        let (sock, client) = connect(gateway).await?;
        let requested = Duration::from_secs(self.lifetime.into());
        let mut renewal: Option<Duration> = None;
        let mut external_ip = None;
        for (port, proto, nonce) in self.ports.clone() {
            let reply = match self
                .request_map(&sock, client, port, proto, nonce, self.lifetime)
                .await
            {
                Ok(reply) => reply,
                Err(e) if self.mapped == 0 => return Err(e),
                Err(e) => {
                    tracing::debug!("nat-pmp/pcp map {} {port}: {e}", proto.as_str());
                    continue;
                }
            };
            let dialect = self.dialect.unwrap_or(Dialect::Pcp);
            self.held
                .retain(|held| (held.port, held.proto) != (port, proto));
            match reply {
                Reply::Granted(granted) if granted.lifetime == 0 => {}
                Reply::Granted(granted) if granted.external_port != port => {
                    tracing::debug!(
                        "nat-pmp/pcp gave external {} port {} for {port}, releasing it",
                        proto.as_str(),
                        granted.external_port
                    );
                    let _ = self.request_map(&sock, client, port, proto, nonce, 0).await;
                }
                Reply::Granted(granted) => {
                    external_ip = external_ip.or(granted.external_ip);
                    tracing::info!(
                        "{} mapped {} {port} via {gateway} for {}s",
                        dialect.name(),
                        proto.as_str(),
                        granted.lifetime
                    );
                    let after =
                        renewal_after(Duration::from_secs(granted.lifetime.into()), requested);
                    renewal = Some(renewal.map_or(after, |current| current.min(after)));
                    self.mapped += 1;
                    self.held.push(Held {
                        port,
                        proto,
                        nonce,
                        dialect,
                    });
                }
                Reply::Refused(code) => {
                    tracing::warn!(
                        "{} refused {} {port} via {gateway}: result {code}",
                        dialect.name(),
                        proto.as_str()
                    );
                }
                Reply::Downgrade => {}
            }
        }
        if external_ip.is_none() && self.dialect == Some(Dialect::NatPmp) && self.mapped > 0 {
            external_ip = natpmp_external_address(&sock).await;
        }
        if let (Some(ip), IpAddr::V4(gateway_ip)) = (external_ip, gateway.ip()) {
            report_external_address(ExternalIp::shared(), gateway_ip, ip);
        }
        Ok(renewal)
    }

    async fn request_map(
        &mut self,
        sock: &UdpSocket,
        client: Ipv4Addr,
        port: u16,
        proto: MapProto,
        nonce: [u8; 12],
        lifetime: u32,
    ) -> std::io::Result<Reply> {
        if self.dialect != Some(Dialect::NatPmp) {
            let request = pcp_map_request(&nonce, proto, port, client, lifetime);
            let outcome = transact(sock, &request, FIRST_WAIT, ATTEMPTS, |buf| {
                parse_pcp_map_response(buf, &nonce, proto, port)
            })
            .await;
            match outcome {
                Ok(Reply::Downgrade) => self.dialect = Some(Dialect::NatPmp),
                Ok(reply) => {
                    self.dialect = Some(Dialect::Pcp);
                    return Ok(reply);
                }
                Err(e) if self.dialect.is_some() => return Err(e),
                Err(e) if e.kind() != std::io::ErrorKind::TimedOut => return Err(e),
                Err(_) => {}
            }
        }
        let external_port = if lifetime == 0 { 0 } else { port };
        let request = natpmp_map_request(proto, port, external_port, lifetime);
        let reply = transact(sock, &request, FIRST_WAIT, ATTEMPTS, |buf| {
            parse_natpmp_map_response(buf, proto, port)
        })
        .await?;
        self.dialect = Some(Dialect::NatPmp);
        Ok(reply)
    }
}

async fn connect(gateway: SocketAddr) -> std::io::Result<(UdpSocket, Ipv4Addr)> {
    let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
    sock.connect(gateway).await?;
    match sock.local_addr()?.ip() {
        IpAddr::V4(ip) if !ip.is_unspecified() => Ok((sock, ip)),
        other => Err(std::io::Error::other(format!(
            "no usable IPv4 source address towards {gateway} ({other})"
        ))),
    }
}

async fn transact<T>(
    sock: &UdpSocket,
    request: &[u8],
    first_wait: Duration,
    attempts: u32,
    accept: impl Fn(&[u8]) -> Option<T>,
) -> std::io::Result<T> {
    let mut wait = first_wait;
    let mut buf = [0u8; 1100];
    for _ in 0..attempts {
        sock.send(request).await?;
        let deadline = tokio::time::Instant::now() + wait;
        loop {
            match tokio::time::timeout_at(deadline, sock.recv(&mut buf)).await {
                Ok(Ok(n)) => {
                    if let Some(reply) = accept(&buf[..n]) {
                        return Ok(reply);
                    }
                }
                Ok(Err(e)) => return Err(e),
                Err(_) => break,
            }
        }
        wait = wait.saturating_mul(2);
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::TimedOut,
        "no NAT-PMP/PCP response",
    ))
}

async fn natpmp_external_address(sock: &UdpSocket) -> Option<Ipv4Addr> {
    transact(
        sock,
        &[NATPMP_VERSION, NATPMP_OPCODE_EXTERNAL],
        FIRST_WAIT,
        ATTEMPTS,
        parse_natpmp_external_response,
    )
    .await
    .ok()
    .flatten()
}
