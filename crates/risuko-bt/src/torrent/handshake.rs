use super::*;

#[derive(Clone, Copy)]
pub(super) struct OurExtHandshake {
    pub(super) listen_port: u16,
    pub(super) metadata_size: u64,
    pub(super) private: bool,
    pub(super) holepunch: bool,
    pub(super) prefers_encryption: bool,
}

impl OurExtHandshake {
    pub(super) fn build(&self, peer_ip: IpAddr, upload_only: Option<bool>) -> ExtHandshake {
        let mut hs =
            ExtHandshake::new_outgoing(OUR_UT_METADATA_ID, OUR_UT_PEX_ID, Some(self.metadata_size))
                .with_yourip(peer_ip)
                .with_port(self.listen_port)
                .with_reqq(UPLOAD_REQQ)
                .with_encryption_preference(self.prefers_encryption);
        if self.private {
            hs.supported.remove(b"ut_pex".as_slice());
        }
        if self.holepunch {
            hs = hs.with_holepunch(OUR_UT_HOLEPUNCH_ID);
        }
        hs.upload_only = upload_only;
        hs
    }
}

pub(super) fn fast_bit(reserved: &[u8; 8]) -> bool {
    let (b, m) = crate::wire::handshake::reserved::FAST;
    reserved[b] & m != 0
}

fn dht_bit(reserved: &[u8; 8]) -> bool {
    let (b, m) = crate::wire::handshake::reserved::DHT;
    reserved[b] & m != 0
}

pub(super) fn allowed_fast_set(info_hash: &Id20, addr: SocketAddr, total_pieces: u32) -> Vec<u32> {
    if total_pieces == 0 {
        return Vec::new();
    }
    let mut out = Vec::with_capacity(MAX_FAST_PIECES.min(total_pieces as usize));
    let mut seed = Vec::with_capacity(36);
    match addr.ip().to_canonical() {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            seed.extend_from_slice(&[octets[0], octets[1], octets[2], 0]);
        }
        IpAddr::V6(v6) => {
            let octets = v6.octets();
            seed.extend_from_slice(&octets[..8]);
            seed.extend_from_slice(&[0; 8]);
        }
    }
    seed.extend_from_slice(info_hash.as_bytes());
    while out.len() < MAX_FAST_PIECES.min(total_pieces as usize) {
        let mut h = Sha1::new();
        h.update(&seed);
        seed = h.finalize().to_vec();
        for chunk in seed.as_chunks::<4>().0 {
            let index = u32::from_be_bytes(*chunk) % total_pieces;
            if !out.contains(&index) {
                out.push(index);
                if out.len() == MAX_FAST_PIECES.min(total_pieces as usize) {
                    break;
                }
            }
        }
    }
    out
}

pub(super) fn initial_availability_message(
    bitfield: &[u8],
    total_pieces: u32,
    supports_fast: bool,
) -> Option<Message> {
    if !supports_fast {
        return should_send_initial_bitfield(bitfield)
            .then(|| Message::Bitfield(Bytes::copy_from_slice(bitfield)));
    }

    let has_any = bitfield.iter().any(|byte| *byte != 0);
    if !has_any {
        return Some(Message::HaveNone);
    }
    let has_all = (0..total_pieces as usize).all(|index| {
        bitfield
            .get(index / 8)
            .is_some_and(|byte| byte & (1 << (7 - (index % 8))) != 0)
    });
    if has_all {
        Some(Message::HaveAll)
    } else {
        Some(Message::Bitfield(Bytes::copy_from_slice(bitfield)))
    }
}

fn send_initial_availability(
    cmd_tx: &mpsc::Sender<PeerCommand>,
    bitfield: &[u8],
    total_pieces: u32,
    supports_fast: bool,
) {
    if let Some(message) = initial_availability_message(bitfield, total_pieces, supports_fast) {
        let _ = cmd_tx.try_send(PeerCommand::Send(message));
    }
}

pub(super) fn accept_initial_availability(
    peer: &mut Peer,
    availability: InitialAvailability,
) -> bool {
    if peer.initial_availability.is_some() {
        return false;
    }
    peer.initial_availability = Some(availability);
    true
}

pub(super) fn accept_bitfield(peer: &mut Peer, len: usize) -> bool {
    if len != peer.bitfield.len() {
        return false;
    }
    if peer.supports_fast && !accept_initial_availability(peer, InitialAvailability::Bitfield) {
        return false;
    }
    peer.bitfield_messages = peer.bitfield_messages.saturating_add(1);
    peer.bitfield_messages <= MAX_BITFIELD_MESSAGES
}

fn send_allowed_fast(peer: &mut Peer, info_hash: &Id20, total_pieces: u32) {
    if !peer.supports_fast {
        return;
    }
    for index in allowed_fast_set(info_hash, peer.addr, total_pieces) {
        peer.sent_allowed_fast.insert(index);
        let _ = peer
            .cmd_tx
            .try_send(PeerCommand::Send(Message::AllowedFast(index)));
    }
}

pub(super) fn dht_port_for(
    dht: Option<&Arc<crate::dht::Dht>>,
    private_torrent: bool,
    addr: SocketAddr,
) -> Option<u16> {
    if private_torrent {
        return None;
    }
    dht.and_then(|node| node.local_port_for(addr.is_ipv6()))
}

fn send_dht_port(peer: &Peer, reserved: &[u8; 8], port: Option<u16>) {
    if let Some(port) = port.filter(|_| dht_bit(reserved)) {
        let _ = peer.cmd_tx.try_send(PeerCommand::Send(Message::Port(port)));
    }
}

pub(super) fn greet_peer(
    peers: &mut HashMap<u32, Peer>,
    pid: u32,
    piece_tracker: &PieceTracker,
    lengths: &Lengths,
    info_hash: &Id20,
    reserved: &[u8; 8],
    dht_port: Option<u16>,
) {
    let Some(peer) = peers.get_mut(&pid) else {
        return;
    };
    let bf = piece_tracker.bitfield();
    send_initial_availability(
        &peer.cmd_tx,
        &bf,
        lengths.total_pieces(),
        peer.supports_fast,
    );
    send_allowed_fast(peer, info_hash, lengths.total_pieces());
    send_dht_port(peer, reserved, dht_port);
}

pub(crate) fn vote_yourip(
    external: &ExternalIp,
    peer_ip: IpAddr,
    ext: &ExtHandshake,
    route: Route,
) {
    if let Some(seen) = ext.yourip {
        external.vote(seen, Source::Peer, peer_ip, route);
    }
}

pub(super) fn merge_ext_handshake(peer: &mut Peer, ext: &ExtHandshake) {
    let merged = |current: Option<u8>, name: &[u8]| match ext.advertised_id(name) {
        None => current,
        Some(0) => None,
        Some(id) => Some(id),
    };
    peer.their_ut_metadata_id = merged(peer.their_ut_metadata_id, EXT_NAME_UT_METADATA);
    peer.their_ut_holepunch_id = merged(peer.their_ut_holepunch_id, EXT_NAME_UT_HOLEPUNCH);
    peer.their_ut_pex_id = merged(peer.their_ut_pex_id, EXT_NAME_UT_PEX);
    if let Some(prefers) = ext.prefers_encryption {
        peer.prefers_encryption = prefers;
    }
    if let Some(upload_only) = ext.upload_only {
        peer.upload_only = upload_only;
    }
    if ext.yourip.is_some() {
        peer.their_yourip = ext.yourip;
    }
}

pub(super) fn peer_bitfield_is_full(bitfield: &[u8], total_pieces: usize) -> bool {
    if total_pieces == 0 {
        return false;
    }
    let needed_bytes = total_pieces.div_ceil(8);
    if bitfield.len() < needed_bytes {
        return false;
    }
    let full_bytes = total_pieces / 8;
    if bitfield[..full_bytes].iter().any(|b| *b != 0xff) {
        return false;
    }
    let trailing_bits = total_pieces % 8;
    if trailing_bits == 0 {
        return true;
    }
    let mask: u8 = 0xffu8 << (8 - trailing_bits);
    bitfield[full_bytes] & mask == mask
}

pub(super) fn should_send_initial_bitfield(bitfield: &[u8]) -> bool {
    bitfield.iter().any(|b| *b != 0)
}

pub(super) fn accept_dht_port(seen: &mut bool, port: u16) -> bool {
    if *seen || port == 0 {
        return false;
    }
    *seen = true;
    true
}
