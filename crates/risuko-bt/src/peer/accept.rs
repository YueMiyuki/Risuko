use std::io;
use std::net::SocketAddr;

use tokio::sync::mpsc;

use super::connection::{self, Delivery, PeerEvent, PeerHandle};
use super::link::Link;
use super::negotiate::{self, EncryptionPolicy, ExtHandshakeBuilder};
use crate::core::Id20;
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

// Nothing is read from the peer until a torrent takes it
pub(crate) async fn accept_deferred(
    link: Link,
    addr: SocketAddr,
    our_peer_id: Id20,
    known: Vec<KnownInfoHash>,
    policy: EncryptionPolicy,
) -> io::Result<(PeerHandle, mpsc::Receiver<PeerEvent>)> {
    accept(link, addr, our_peer_id, known, policy, Delivery::Deferred).await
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
