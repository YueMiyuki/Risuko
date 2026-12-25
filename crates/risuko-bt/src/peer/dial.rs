use std::future::Future;
use std::io;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::sync::mpsc;
use tokio::time::{timeout, Instant};

use super::connection::{self, Delivery, PeerEvent, PeerHandle};
use super::link::Link;
use super::negotiate::{self, EncryptionPolicy, ExtHandshakeBuilder, Negotiated};
use crate::core::Id20;
use crate::utp::UtpSocket;
use crate::wire::Handshake;

// Past the 1 s SYN retransmit, so one lost SYN does not move a peer to µTP
const UTP_HEDGE_DELAY: Duration = Duration::from_millis(1500);
// Peers reset a µTP connection left silent for 10 s
const UTP_HEDGE_MAX_IDLE: Duration = Duration::from_secs(5);

#[derive(Clone)]
pub struct SpawnPeer {
    pub addr: SocketAddr,
    pub info_hash: Id20,
    pub our_peer_id: Id20,
    pub connect_timeout: Duration,
    pub read_timeout: Duration,
    pub encryption: EncryptionPolicy,
    pub advertise_v2: bool,
    pub advertise_dht: bool,
    pub ext_handshake_builder: Option<ExtHandshakeBuilder>,
    pub proxy: Option<risuko_http::ProxyConnector>,
    pub deferred: bool,
}

type Connected = io::Result<(PeerHandle, mpsc::Receiver<PeerEvent>)>;

#[derive(Clone, Copy)]
enum Transport<'a> {
    Tcp,
    Utp(&'a UtpSocket),
}

pub async fn connect(spawn: SpawnPeer) -> Connected {
    negotiate_over(Transport::Tcp, &spawn, None).await
}

pub async fn connect_prefer_utp(spawn: SpawnPeer, utp: Option<Arc<UtpSocket>>) -> Connected {
    let Some(utp) = utp else {
        return connect(spawn).await;
    };
    match negotiate_over(Transport::Utp(&utp), &spawn, None).await {
        Err(e) if !negotiate::alternate_dial_cannot_help(&e) => {
            tracing::debug!("µTP-first to {} failed ({e}); trying TCP", spawn.addr);
            connect(spawn).await
        }
        result => result,
    }
}

pub async fn connect_with_utp_fallback(spawn: SpawnPeer, utp: Option<Arc<UtpSocket>>) -> Connected {
    let Some(utp) = utp else {
        return connect(spawn).await;
    };
    let addr = spawn.addr;
    // A proxy dial is often slower than the delay, so only direct dials are hedged
    let delay = match spawn.proxy {
        Some(_) => Duration::MAX,
        None => UTP_HEDGE_DELAY,
    };
    let (tcp, hedged) = hedge(
        Transport::Tcp.dial(&spawn),
        async {
            let link = Transport::Utp(&utp).dial(&spawn).await?;
            Ok((link, Instant::now()))
        },
        delay,
    )
    .await;
    let tcp = match tcp {
        Ok(link) => negotiate_over(Transport::Tcp, &spawn, Some(Ok(link))).await,
        Err(e) => Err(e),
    };
    let tcp_err = match tcp {
        Ok(connected) => return Ok(connected),
        Err(e) if negotiate::alternate_dial_cannot_help(&e) => return Err(e),
        Err(e) => e,
    };
    let ready = hedged.and_then(unless_stale);
    match negotiate_over(Transport::Utp(&utp), &spawn, ready).await {
        Ok(connected) => {
            tracing::debug!("tcp dial to {addr} failed ({tcp_err}); connected via µTP");
            Ok(connected)
        }
        Err(utp_err) => {
            tracing::debug!("tcp+µTP dial to {addr} both failed (tcp={tcp_err}, utp={utp_err})");
            Err(tcp_err)
        }
    }
}

async fn negotiate_over(
    transport: Transport<'_>,
    spawn: &SpawnPeer,
    ready: Option<io::Result<Link>>,
) -> Connected {
    let (first_mse, fallback_mse) = match spawn.encryption {
        EncryptionPolicy::PlaintextOnly => (false, None),
        EncryptionPolicy::RequireEncryption => (true, None),
        EncryptionPolicy::PreferEncrypted => (true, Some(false)),
        EncryptionPolicy::Prefer => (false, Some(true)),
    };
    // Only a failed handshake is worth a second dial, a failed dial is final
    let link = match ready {
        Some(ready) => ready?,
        None => transport.dial(spawn).await?,
    };
    let limit = spawn.connect_timeout;
    let expired = |_| timed_out("handshake timeout");
    let first = timeout(limit, handshake(link, spawn, first_mse))
        .await
        .map_err(expired)
        .flatten();
    let negotiated = match (first, fallback_mse) {
        (Err(e), Some(mse)) if !negotiate::alternate_dial_cannot_help(&e) => {
            tracing::debug!(
                "handshake to {} failed (mse={first_mse}): {e}; trying mse={mse}",
                spawn.addr
            );
            match transport {
                Transport::Tcp => timeout(limit, async {
                    handshake(transport.dial(spawn).await?, spawn, mse).await
                })
                .await
                .map_err(expired)?,
                Transport::Utp(_) => {
                    let link = transport.dial(spawn).await?;
                    timeout(limit, handshake(link, spawn, mse))
                        .await
                        .map_err(expired)?
                }
            }
        }
        (result, _) => result,
    }?;
    finish(negotiated, spawn)
}

async fn handshake(link: Link, spawn: &SpawnPeer, mse: bool) -> io::Result<Negotiated> {
    let ours = Handshake::new_with_features(
        spawn.info_hash,
        spawn.our_peer_id,
        spawn.advertise_v2,
        spawn.advertise_dht,
    );
    let mut negotiated = if mse {
        let require = spawn.encryption == EncryptionPolicy::RequireEncryption;
        negotiate::connect_mse(link, ours, require).await?
    } else {
        negotiate::connect_plaintext(link, ours).await?
    };
    let builder = spawn.ext_handshake_builder.as_ref();
    negotiated
        .send_ext_handshake(spawn.addr.ip(), builder)
        .await?;
    Ok(negotiated)
}

fn finish(negotiated: Negotiated, spawn: &SpawnPeer) -> Connected {
    let delivery = if spawn.deferred {
        Delivery::Deferred
    } else {
        Delivery::Own
    };
    connection::start(negotiated, spawn.addr, spawn.our_peer_id, delivery)
}

fn timed_out(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, what)
}

impl Transport<'_> {
    async fn dial(self, spawn: &SpawnPeer) -> io::Result<Link> {
        match self {
            Transport::Tcp => timeout(spawn.connect_timeout, dial_tcp(spawn))
                .await
                .map_err(|_| timed_out("connect timeout"))?,
            Transport::Utp(utp) => utp
                .connect_timeout(spawn.addr, spawn.connect_timeout)
                .await
                .map(Link::utp)
                .inspect_err(|e| tracing::debug!("µTP dial to {} failed: {e}", spawn.addr)),
        }
    }
}

async fn dial_tcp(spawn: &SpawnPeer) -> io::Result<Link> {
    match &spawn.proxy {
        Some(proxy) => proxy
            .connect_tcp(&spawn.addr.ip().to_string(), spawn.addr.port())
            .await
            .map(Link::proxied)
            .map_err(|e| io::Error::other(e.to_string())),
        None => {
            let stream = TcpStream::connect(spawn.addr).await?;
            let _ = stream.set_nodelay(true);
            Ok(Link::tcp(stream))
        }
    }
}

async fn hedge<T, U>(
    primary: impl Future<Output = io::Result<T>>,
    backup: impl Future<Output = io::Result<U>>,
    delay: Duration,
) -> (io::Result<T>, Option<io::Result<U>>) {
    tokio::pin!(primary);
    if let Ok(result) = timeout(delay, &mut primary).await {
        return (result, None);
    }
    tokio::pin!(backup);
    let mut ready = None;
    let result = loop {
        tokio::select! {
            biased;
            result = &mut primary => break result,
            done = &mut backup, if ready.is_none() => ready = Some(done),
        }
    };
    if result.is_ok() {
        return (result, None);
    }
    let backup = match ready {
        Some(done) => done,
        None => backup.await,
    };
    (result, Some(backup))
}

fn unless_stale<T>(dialled: io::Result<(T, Instant)>) -> Option<io::Result<T>> {
    match dialled {
        Ok((_, since)) if since.elapsed() > UTP_HEDGE_MAX_IDLE => None,
        other => Some(other.map(|(stream, _)| stream)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn timed_hedge(
        tcp_secs: u64,
        tcp_ok: bool,
    ) -> (bool, Option<io::Result<u8>>, bool, Duration) {
        let started = Instant::now();
        let mut backup_started = false;
        let (primary, backup) = hedge(
            async move {
                tokio::time::sleep(Duration::from_secs(tcp_secs)).await;
                if tcp_ok {
                    Ok(())
                } else {
                    Err(io::Error::from(io::ErrorKind::TimedOut))
                }
            },
            async {
                backup_started = true;
                tokio::time::sleep(Duration::from_secs(5)).await;
                Ok(7u8)
            },
            UTP_HEDGE_DELAY,
        )
        .await;
        (primary.is_ok(), backup, backup_started, started.elapsed())
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_address_costs_one_timeout_plus_the_hedge_delay() {
        let (ok, backup, started, took) = timed_hedge(5, false).await;
        assert!(!ok && started);
        assert_eq!(backup.map(Result::unwrap), Some(7));
        assert_eq!(took, UTP_HEDGE_DELAY + Duration::from_secs(5));
    }

    #[tokio::test(start_paused = true)]
    async fn the_hedge_never_replaces_a_tcp_connect_that_succeeds() {
        let (ok, backup, started, took) = timed_hedge(1, true).await;
        assert!(ok && backup.is_none() && !started);
        assert_eq!(took, Duration::from_secs(1));

        let (ok, backup, started, took) = timed_hedge(8, true).await;
        assert!(ok && backup.is_none() && started);
        assert_eq!(took, Duration::from_secs(8));

        let (ok, backup, started, took) = timed_hedge(1, false).await;
        assert!(!ok && backup.is_none() && !started);
        assert_eq!(took, Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_hedged_utp_stream_left_idle_too_long_is_dialled_again() {
        let since = Instant::now();
        let failed = || Err::<((), _), _>(io::Error::other("no answer"));
        tokio::time::advance(Duration::from_secs(4)).await;
        assert!(matches!(unless_stale(Ok(((), since))), Some(Ok(()))));
        tokio::time::advance(Duration::from_secs(6)).await;
        assert!(unless_stale(Ok(((), since))).is_none());
        assert!(matches!(unless_stale(failed()), Some(Err(_))));
    }

    #[tokio::test]
    async fn a_hedged_utp_result_is_used_instead_of_a_second_dial() {
        let utp = UtpSocket::bind("127.0.0.1:0".parse().unwrap())
            .await
            .unwrap();
        let silent = tokio::net::UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let spawn = SpawnPeer {
            addr: silent.local_addr().unwrap(),
            info_hash: Id20([7u8; 20]),
            our_peer_id: Id20([1u8; 20]),
            connect_timeout: Duration::from_secs(30),
            read_timeout: Duration::from_secs(5),
            encryption: EncryptionPolicy::Prefer,
            advertise_v2: false,
            advertise_dht: true,
            ext_handshake_builder: None,
            proxy: None,
            deferred: false,
        };
        let dialled = Some(Err(io::Error::other("already failed")));
        let result = timeout(
            Duration::from_secs(5),
            negotiate_over(Transport::Utp(&utp), &spawn, dialled),
        )
        .await
        .expect("dialled again");
        assert_eq!(result.err().unwrap().to_string(), "already failed");
    }
}
