use std::collections::{HashMap, HashSet};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, SocketAddrV4, SocketAddrV6};
use std::sync::Arc;
use std::time::Duration;

use rand::RngExt;
use risuko_util::sync::Mutex;
use socket2::{Domain, Protocol, SockRef, Socket, Type};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;
use tokio::task::JoinSet;
use tokio::time::Instant;

use self::interfaces::{LanInterfaces, SourceFilter};
use super::core::Id20;

mod interfaces;
mod message;
#[cfg(test)]
mod tests;

const LSD_PORT: u16 = 6771;
const LSD_V4: Ipv4Addr = Ipv4Addr::new(239, 192, 152, 143);
const LSD_V6: Ipv6Addr = Ipv6Addr::new(0xff15, 0, 0, 0, 0, 0, 0xefc0, 0x988f);
const ANNOUNCE_INTERVAL: Duration = Duration::from_secs(5 * 60);
const WAKE_MIN_INTERVAL: Duration = Duration::from_secs(60);
const CHUNK_PACING: Duration = Duration::from_millis(100);
const HASHES_PER_DATAGRAM: usize = 20;
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(1);
const MAX_RATE_ENTRIES: usize = 8192;
const RECV_BUFFER: usize = 2048;
const RECV_ERROR_BACKOFF: Duration = Duration::from_millis(200);
const MAX_RECV_ERROR_BACKOFF: Duration = Duration::from_secs(30);

type Found = (Id20, SocketAddr);

pub struct LocalServiceDiscovery {
    inner: Arc<Inner>,
    _tasks: JoinSet<()>,
}

#[derive(Default)]
struct Hashes {
    all: HashSet<Id20>,
    unannounced: Vec<Id20>,
}

struct Inner {
    cookie: String,
    announce_port: u16,
    hashes: Mutex<Hashes>,
    rate: Mutex<HashMap<(Id20, IpAddr), Instant>>,
    sources: SourceFilter,
    found: mpsc::Sender<Found>,
    wake: mpsc::Sender<()>,
}

impl Inner {
    fn new(
        announce_port: u16,
        info_hashes: Vec<Id20>,
        found: mpsc::Sender<Found>,
        wake: mpsc::Sender<()>,
    ) -> Arc<Self> {
        Arc::new(Self {
            cookie: format!("{:016x}", rand::rng().random::<u64>()),
            announce_port,
            hashes: Mutex::new(Hashes {
                all: info_hashes.into_iter().collect(),
                unannounced: Vec::new(),
            }),
            rate: Mutex::default(),
            sources: SourceFilter::default(),
            found,
            wake,
        })
    }

    fn add(&self, hash: Id20) {
        let mut hashes = self.hashes.lock();
        if hashes.all.insert(hash) {
            hashes.unannounced.push(hash);
            let _ = self.wake.try_send(());
        }
    }

    // All torrents on the periodic round, otherwise the ones added since the last
    fn take_due(&self, is_full: bool) -> Vec<Id20> {
        let mut hashes = self.hashes.lock();
        let added = std::mem::take(&mut hashes.unannounced);
        if is_full {
            hashes.all.iter().copied().collect()
        } else {
            added
        }
    }

    // Once a second per torrent and sender, in a table that cannot grow without end
    fn is_within_rate(&self, hash: Id20, ip: IpAddr) -> bool {
        let now = Instant::now();
        let mut rate = self.rate.lock();
        if rate.len() > MAX_RATE_ENTRIES / 2 {
            rate.retain(|_, at| now.duration_since(*at) < RATE_LIMIT_WINDOW * 4);
        }
        if rate.len() > MAX_RATE_ENTRIES {
            return false;
        }
        let is_recent = rate
            .get(&(hash, ip))
            .is_some_and(|at| now.duration_since(*at) < RATE_LIMIT_WINDOW);
        if !is_recent {
            rate.insert((hash, ip), now);
        }
        !is_recent
    }

    fn handle_datagram(&self, datagram: &[u8], from: SocketAddr) {
        if !self.sources.accepts(from.ip()) {
            return;
        }
        let Some(announce) = message::parse(datagram) else {
            return;
        };
        if announce.cookie.as_deref() == Some(&self.cookie) {
            return;
        }
        // Keeps the scope of a link-local sender, without which it cannot be dialled
        let mut peer = from;
        peer.set_port(announce.port);
        for hash in announce.info_hashes {
            let is_ours = self.hashes.lock().all.contains(&hash);
            if is_ours && self.is_within_rate(hash, from.ip()) {
                let _ = self.found.try_send((hash, peer));
            }
        }
    }
}

impl LocalServiceDiscovery {
    pub fn spawn(
        announce_port: u16,
        info_hashes: Vec<Id20>,
    ) -> std::io::Result<(Arc<Self>, mpsc::Receiver<Found>)> {
        let (found, found_rx) = mpsc::channel(256);
        let (wake, wake_rx) = mpsc::channel(1);
        let inner = Inner::new(announce_port, info_hashes, found, wake);

        let v4 = usable("IPv4", bind_v4());
        let v6 = usable("IPv6", bind_v6());
        if v4.is_none() && v6.is_none() {
            return Err(std::io::Error::other(
                "lsd: no multicast sockets could be bound",
            ));
        }
        let mut tasks = JoinSet::new();
        for sock in [&v4, &v6].into_iter().flatten() {
            tasks.spawn(recv_loop(sock.clone(), inner.clone()));
        }
        tasks.spawn(announce_loop(v4, v6, inner.clone(), wake_rx));
        let service = Self {
            inner,
            _tasks: tasks,
        };
        Ok((Arc::new(service), found_rx))
    }

    pub fn add_infohash(&self, hash: Id20) {
        self.inner.add(hash);
    }

    pub fn remove_infohash(&self, hash: Id20) {
        let mut hashes = self.inner.hashes.lock();
        hashes.all.remove(&hash);
        hashes.unannounced.retain(|other| *other != hash);
    }
}

fn usable(family: &str, bound: std::io::Result<UdpSocket>) -> Option<Arc<UdpSocket>> {
    bound
        .map_err(|error| tracing::warn!("lsd: failed to bind {family} socket: {error}"))
        .ok()
        .map(Arc::new)
}

fn shared_socket(domain: Domain) -> std::io::Result<Socket> {
    let sock = Socket::new(domain, Type::DGRAM, Some(Protocol::UDP))?;
    sock.set_reuse_address(true)?;
    #[cfg(unix)]
    sock.set_reuse_port(true)?;
    sock.set_nonblocking(true)?;
    Ok(sock)
}

fn bind_v4() -> std::io::Result<UdpSocket> {
    let sock = shared_socket(Domain::IPV4)?;
    sock.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, LSD_PORT)).into())?;
    sock.join_multicast_v4(&LSD_V4, &Ipv4Addr::UNSPECIFIED)?;
    sock.set_multicast_ttl_v4(1)?;
    sock.set_multicast_loop_v4(false)?;
    UdpSocket::from_std(sock.into())
}

fn bind_v6() -> std::io::Result<UdpSocket> {
    let sock = shared_socket(Domain::IPV6)?;
    sock.set_only_v6(true)?;
    sock.bind(&SocketAddr::from((Ipv6Addr::UNSPECIFIED, LSD_PORT)).into())?;
    sock.join_multicast_v6(&LSD_V6, 0)?;
    sock.set_multicast_hops_v6(1)?;
    sock.set_multicast_loop_v6(false)?;
    UdpSocket::from_std(sock.into())
}

async fn announce_loop(
    v4: Option<Arc<UdpSocket>>,
    v6: Option<Arc<UdpSocket>>,
    inner: Arc<Inner>,
    mut wake: mpsc::Receiver<()>,
) {
    let mut tick = tokio::time::interval(ANNOUNCE_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    let _ = tick.tick().await;
    let mut interfaces = LanInterfaces::default();
    let mut is_full = true;
    let mut last = Instant::now()
        .checked_sub(WAKE_MIN_INTERVAL)
        .unwrap_or_else(Instant::now);
    loop {
        interfaces.refresh(v4.as_deref(), v6.as_deref());
        inner.sources.set(interfaces.nets.clone());
        let due = inner.take_due(is_full);
        if !due.is_empty() {
            announce(v4.as_deref(), v6.as_deref(), &inner, &interfaces, &due).await;
            last = Instant::now();
        }
        is_full = next_round(&mut wake, &mut tick, last).await;
    }
}

async fn next_round(
    wake: &mut mpsc::Receiver<()>,
    tick: &mut tokio::time::Interval,
    last: Instant,
) -> bool {
    tokio::select! {
        _ = tick.tick() => true,
        _ = wake.recv() => {
            let mut is_full = false;
            tokio::select! {
                _ = tokio::time::sleep_until(last + WAKE_MIN_INTERVAL) => {}
                _ = tick.tick() => is_full = true,
            }
            while wake.try_recv().is_ok() {}
            is_full
        }
    }
}

async fn announce(
    v4: Option<&UdpSocket>,
    v6: Option<&UdpSocket>,
    inner: &Inner,
    interfaces: &LanInterfaces,
    hashes: &[Id20],
) {
    let group4 = SocketAddr::from(SocketAddrV4::new(LSD_V4, LSD_PORT));
    let group6 = SocketAddr::from(SocketAddrV6::new(LSD_V6, LSD_PORT, 0, 0));
    for (i, chunk) in hashes.chunks(HASHES_PER_DATAGRAM).enumerate() {
        if i > 0 {
            tokio::time::sleep(CHUNK_PACING).await;
        }
        let build = |group| message::build(group, inner.announce_port, chunk, &inner.cookie);
        if let Some(sock) = v4 {
            let through = |ip: &Ipv4Addr| SockRef::from(sock).set_multicast_if_v4(ip);
            send_on_each(sock, &build(group4), group4, &interfaces.v4, through).await;
        }
        if let Some(sock) = v6 {
            let through = |index: &u32| SockRef::from(sock).set_multicast_if_v6(*index);
            send_on_each(sock, &build(group6), group6, &interfaces.v6, through).await;
        }
    }
}

async fn send_on_each<T>(
    sock: &UdpSocket,
    message: &str,
    group: SocketAddr,
    interfaces: &[T],
    through: impl Fn(&T) -> std::io::Result<()>,
) {
    if interfaces.is_empty() {
        let _ = sock.send_to(message.as_bytes(), group).await;
    }
    for interface in interfaces {
        if through(interface).is_ok() {
            let _ = sock.send_to(message.as_bytes(), group).await;
        }
    }
}

fn recv_pause(errors: u32) -> Duration {
    let doublings = errors.saturating_sub(1).min(8);
    (RECV_ERROR_BACKOFF * (1 << doublings)).min(MAX_RECV_ERROR_BACKOFF)
}

async fn recv_loop(sock: Arc<UdpSocket>, inner: Arc<Inner>) {
    let mut buf = [0u8; RECV_BUFFER];
    let mut errors = 0u32;
    loop {
        match sock.recv_from(&mut buf).await {
            Ok((n, from)) => {
                errors = 0;
                inner.sources.rescan_for(from.ip()).await;
                inner.handle_datagram(&buf[..n], from);
            }
            Err(error) => {
                errors = errors.saturating_add(1);
                tracing::debug!("lsd: recv failed: {error}");
                tokio::time::sleep(recv_pause(errors)).await;
            }
        }
    }
}
