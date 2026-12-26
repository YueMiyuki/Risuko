mod accept;
pub mod connection;
mod dial;
mod link;
mod negotiate;
mod pump;
#[cfg(test)]
mod tests;

pub(crate) use accept::accept_deferred;
pub use accept::KnownInfoHash;
pub use connection::{PeerCommand, PeerEvent, PeerEventSink, PeerHandle, RecvGate};
pub use dial::{connect, connect_prefer_utp, connect_with_utp_fallback, SpawnPeer};
pub(crate) use link::Link;
pub use negotiate::{EncryptionPolicy, ExtHandshakeBuilder};
