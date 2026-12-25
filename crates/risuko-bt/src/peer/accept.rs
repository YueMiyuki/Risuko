use std::io;
use std::net::SocketAddr;
use std::time::Duration;

use tokio::net::TcpStream;
use tokio::sync::mpsc;

use super::connection::{self, Delivery, PeerEvent, PeerHandle};
use super::link::Link;
use super::negotiate::{self, EncryptionPolicy, ExtHandshakeBuilder};
use crate::core::Id20;
use crate::utp::UtpStream;
use crate::wire::handshake::PROTOCOL;

#[derive(Clone)]
pub struct KnownInfoHash {
    pub info_hash: Id20,
    pub advertise_v2: bool,
    pub advertise_dht: bool,
    pub ext_handshake_builder: Option<ExtHandshakeBuilder>,
}

impl From<Id20> for KnownInfoHash {
    fn from(info_hash: Id20) -> Self {
        Self {
            info_hash,
            advertise_v2: true,
            advertise_dht: true,
            ext_handshake_builder: None,
        }
    }
}

pub async fn accept_deferred(
    stream: TcpStream,
    our_peer_id: Id20,
    known: Vec<KnownInfoHash>,
    deadline: Duration,
    policy: EncryptionPolicy,
) -> io::Result<(PeerHandle, mpsc::Receiver<PeerEvent>)> {
    let addr = stream.peer_addr()?;
    let link = Link::tcp(stream);
    let accept = accept(link, addr, our_peer_id, known, policy, Delivery::Deferred);
    within(deadline, accept).await
}

pub async fn accept_utp_deferred(
    stream: UtpStream,
    our_peer_id: Id20,
    known: Vec<KnownInfoHash>,
    deadline: Duration,
    policy: EncryptionPolicy,
) -> io::Result<(PeerHandle, mpsc::Receiver<PeerEvent>)> {
    let addr = stream.peer_addr();
    let link = Link::utp(stream);
    let accept = accept(link, addr, our_peer_id, known, policy, Delivery::Deferred);
    within(deadline, accept).await
}

async fn within<T>(
    deadline: Duration,
    handshake: impl std::future::Future<Output = io::Result<T>>,
) -> io::Result<T> {
    tokio::time::timeout(deadline, handshake)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "handshake timeout"))?
}

pub(super) async fn accept(
    mut link: Link,
    addr: SocketAddr,
    our_peer_id: Id20,
    known: Vec<KnownInfoHash>,
    policy: EncryptionPolicy,
    delivery: Delivery,
) -> io::Result<(PeerHandle, mpsc::Receiver<PeerEvent>)> {
    // Read 20 bytes: a one-byte check misclassifies ~1/256 MSE connections
    let probe = link.recv.take(1 + PROTOCOL.len()).await?;
    let plaintext = usize::from(probe[0]) == PROTOCOL.len() && probe[1..] == PROTOCOL[..];
    let mut buf = probe;
    buf.unsplit(std::mem::take(&mut link.recv.buf));
    link.recv.buf = buf;

    let refused = match policy {
        EncryptionPolicy::RequireEncryption if plaintext => {
            Some("policy requires encryption; rejecting plaintext")
        }
        EncryptionPolicy::PlaintextOnly if !plaintext => {
            Some("policy forbids encryption; rejecting MSE")
        }
        _ => None,
    };
    if let Some(reason) = refused {
        return Err(io::Error::new(io::ErrorKind::InvalidData, reason));
    }
    let (mut negotiated, ours) = if plaintext {
        negotiate::accept_plaintext(link, our_peer_id, &known).await?
    } else {
        negotiate::accept_mse(link, our_peer_id, &known, policy).await?
    };
    negotiated
        .send_ext_handshake(addr.ip(), ours.ext_handshake_builder.as_ref())
        .await?;
    connection::start(negotiated, addr, our_peer_id, delivery)
}
