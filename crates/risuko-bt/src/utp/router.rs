use std::sync::Arc;

use bytes::{Bytes, BytesMut};
use rand::RngExt;
use risuko_http::{datagram_source_matches, ProxyAssociation, ProxyDatagramSource};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

use super::dontfrag::UdpSender;
use super::inbound::InboundGate;
use super::packet::{PacketType, UtpHeader};
use super::registry::{Packet, Registry};
use super::stream::UtpStream;

pub(super) const MAX_DATAGRAM: usize = 2048;
const SLAB_BYTES: usize = MAX_DATAGRAM * 64;

// Payloads are handed on as slices of one buffer, which is replaced once used up
struct Slab(BytesMut);

impl Slab {
    fn new() -> Self {
        Self(BytesMut::zeroed(SLAB_BYTES))
    }

    // One byte more than the limit, so an oversized datagram is seen instead of truncated
    fn space(&mut self) -> &mut [u8] {
        if self.0.len() <= MAX_DATAGRAM {
            self.0.resize(SLAB_BYTES, 0);
        }
        &mut self.0[..=MAX_DATAGRAM]
    }

    fn packet(&mut self, len: usize) -> Option<Packet> {
        if len > MAX_DATAGRAM {
            return None;
        }
        let (header, payload) = UtpHeader::decode(&self.0[..len]).ok()?;
        let offset = len - payload.len();
        let payload: Bytes = self.0.split_to(len).freeze().slice(offset..);
        Some((header, payload))
    }
}

pub(super) async fn route_direct(
    udp: Arc<UdpSocket>,
    sender: Arc<UdpSender>,
    registry: Registry,
    gate: Arc<InboundGate>,
    accept_tx: mpsc::Sender<UtpStream>,
) {
    let mut slab = Slab::new();
    loop {
        // ICMP port-unreachable on some platforms must not kill the endpoint
        let Ok((len, src)) = udp.recv_from(slab.space()).await else {
            continue;
        };
        let Some(packet) = slab.packet(len) else {
            continue;
        };
        let Some((header, _)) = registry.deliver(src, packet, false) else {
            continue;
        };
        if header.packet_type == PacketType::Syn {
            gate.open(&sender, &registry, &accept_tx, src, &header);
        } else {
            let _ = sender.try_send_to(&reset_for(&header), src);
        }
    }
}

pub(super) async fn route_proxied(association: Arc<ProxyAssociation>, registry: Registry) {
    let mut slab = Slab::new();
    loop {
        let (len, src) = match association.recv_from_target(slab.space()).await {
            Ok(value) => value,
            Err(error) => {
                tracing::warn!("uTP proxy receive loop terminated: {error}");
                return;
            }
        };
        let Some(packet) = slab.packet(len) else {
            continue;
        };
        match src {
            ProxyDatagramSource::Ip(src) => {
                registry.deliver(src, packet, true);
            }
            // A reply named by host is matched to its connection by id, which is unique among
            // the proxied ones
            ProxyDatagramSource::Host(host, port) => {
                let id = packet.0.connection_id;
                let remote = registry
                    .lock()
                    .iter()
                    .find(|(key, entry)| entry.is_proxied && key.1 == id)
                    .map(|(key, _)| key.0);
                let source = ProxyDatagramSource::Host(host, port);
                if let Some(remote) = remote.filter(|&remote| {
                    remote.port() == port && datagram_source_matches(&source, remote)
                }) {
                    registry.deliver(remote, packet, true);
                }
            }
        }
    }
}

fn reset_for(header: &UtpHeader) -> Vec<u8> {
    UtpHeader {
        packet_type: PacketType::Reset,
        connection_id: header.connection_id,
        timestamp_micros: super::now_micros(),
        timestamp_diff_micros: 0,
        wnd_size: 0,
        seq_nr: rand::rng().random(),
        ack_nr: header.seq_nr,
        selective_ack: None,
    }
    .encode(&[])
}
