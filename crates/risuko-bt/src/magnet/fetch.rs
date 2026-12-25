use std::collections::{BTreeMap, HashSet};
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::mpsc;

use super::layers::fetch_piece_layers;
use super::share::{assemble_checked, Assembled, Claims, MetadataShare};
use super::{FetchCtx, MAX_METADATA_SIZE};
use crate::core::{parse_info_v2_from_bytes, Id32, TorrentInfoHashes};
use crate::external_ip::{ExternalIp, Route};
use crate::peer::{connect_with_utp_fallback, PeerCommand, PeerEvent, SpawnPeer};
use crate::wire::extended::{
    parse_ut_metadata, ut_metadata_reject, ut_metadata_request, ut_metadata_type, ExtHandshake,
    EXT_HANDSHAKE_ID,
};
use crate::wire::handshake::reserved as handshake_reserved;
use crate::wire::{Message, MessageEncoder};

pub(super) const OUR_UT_METADATA_ID: u8 = 3;
const OUR_UT_PEX_ID: u8 = 4;
const PEER_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const PEER_READ_TIMEOUT: Duration = Duration::from_secs(10);
const PEER_METADATA_WINDOW: usize = 16;

// The info dictionary, its piece layers, and whether every needed layer arrived
type Metadata = (Vec<u8>, BTreeMap<Id32, Vec<u8>>, bool);

pub(super) async fn try_fetch_from_peer(addr: SocketAddr, ctx: &FetchCtx) -> Option<Metadata> {
    let route = Route::of(ctx.proxy.as_ref());
    let ext_handshake_builder: crate::peer::ExtHandshakeBuilder = Arc::new(|peer_ip: IpAddr| {
        let hs = ExtHandshake::new_outgoing(OUR_UT_METADATA_ID, OUR_UT_PEX_ID, None)
            .with_yourip(peer_ip);
        MessageEncoder::encode(&Message::Extended {
            ext_id: EXT_HANDSHAKE_ID,
            payload: hs.encode(),
        })
    });
    let (handle, rx) = connect_with_utp_fallback(
        SpawnPeer {
            addr,
            info_hash: ctx.info_hash,
            our_peer_id: ctx.our_peer_id,
            connect_timeout: PEER_CONNECT_TIMEOUT,
            read_timeout: PEER_READ_TIMEOUT,
            encryption: ctx.encryption,
            advertise_v2: ctx.want.v1.is_none() && ctx.want.v2.is_some(),
            advertise_dht: true,
            ext_handshake_builder: Some(ext_handshake_builder),
            proxy: ctx.proxy.clone(),
            deferred: false,
        },
        ctx.utp.clone(),
    )
    .await
    .ok()?;

    let result = try_fetch_from_peer_inner(&handle, rx, ctx.want, &ctx.share, &|hs| {
        crate::torrent::vote_yourip(ExternalIp::shared(), addr.ip(), hs, route)
    })
    .await;
    let _ = handle.tx.send(PeerCommand::Disconnect).await;
    result
}

pub(super) async fn try_fetch_from_peer_inner(
    handle: &crate::peer::PeerHandle,
    mut rx: mpsc::Receiver<PeerEvent>,
    want: TorrentInfoHashes,
    share: &MetadataShare,
    observe: &(dyn Fn(&ExtHandshake) + Sync),
) -> Option<Metadata> {
    let mut peer_supports_ext: Option<bool> = None;
    let mut peer_supports_v2 = false;
    let peer_ext = loop {
        match rx.recv().await? {
            PeerEvent::Handshook { reserved, .. } => {
                if !reserved_bit(&reserved, handshake_reserved::EXT_PROTOCOL) {
                    return None;
                }
                peer_supports_v2 = reserved_bit(&reserved, handshake_reserved::V2);
                peer_supports_ext = Some(true);
                announce_empty_availability(handle, &reserved).await?;
            }
            PeerEvent::Message(Message::Extended { ext_id: 0, payload }) => {
                let h = ExtHandshake::decode(&payload)?;
                if peer_supports_ext.is_none() {
                    match wait_for_handshook(&mut rx).await {
                        Some(reserved)
                            if reserved_bit(&reserved, handshake_reserved::EXT_PROTOCOL) =>
                        {
                            peer_supports_v2 = reserved_bit(&reserved, handshake_reserved::V2);
                            announce_empty_availability(handle, &reserved).await?;
                            break h;
                        }
                        _ => return None,
                    }
                }
                break h;
            }
            PeerEvent::Disconnected { .. } => return None,
            _ => continue,
        }
    };

    observe(&peer_ext);
    let their_ut_metadata_id = peer_ext.ut_metadata_id()?;
    let total_size = peer_ext.metadata_size? as usize;
    if total_size == 0 || total_size > MAX_METADATA_SIZE {
        return None;
    }
    let mut assembly = share.attach(total_size);
    let mut private = false;
    let mut rejected: HashSet<usize> = HashSet::new();

    let info_bytes = loop {
        let mut claims = Claims {
            assembly: assembly.clone(),
            mine: HashSet::new(),
        };
        while !assembly.is_complete() {
            let room = PEER_METADATA_WINDOW.saturating_sub(claims.mine.len());
            if room > 0 {
                let skip: HashSet<usize> = claims.mine.union(&rejected).copied().collect();
                for idx in assembly.claim(room, &skip) {
                    claims.mine.insert(idx);
                    handle
                        .tx
                        .send(PeerCommand::Send(Message::Extended {
                            ext_id: their_ut_metadata_id,
                            payload: ut_metadata_request(idx as i64),
                        }))
                        .await
                        .ok()?;
                }
            }
            if claims.mine.is_empty() && assembly.missing_all_in(&rejected) {
                return None;
            }
            let event = match tokio::time::timeout(Duration::from_millis(250), rx.recv()).await {
                Ok(event) => event?,
                Err(_) => continue,
            };
            match event {
                PeerEvent::Message(Message::Extended { ext_id, payload })
                    if ext_id == OUR_UT_METADATA_ID =>
                {
                    let msg = parse_ut_metadata(payload)?;
                    let idx = msg.piece as usize;
                    if msg.msg_type == ut_metadata_type::DATA {
                        if claims.mine.contains(&idx) && msg.block.len() == assembly.piece_len(idx)
                        {
                            if !share.store(&assembly, idx, &msg.block) {
                                tracing::debug!(
                                    "peer {}: metadata memory budget exhausted",
                                    handle.addr
                                );
                                return None;
                            }
                            claims.release(idx);
                        }
                    } else if msg.msg_type == ut_metadata_type::REJECT && claims.mine.contains(&idx)
                    {
                        claims.release(idx);
                        rejected.insert(idx);
                    } else if msg.msg_type == ut_metadata_type::REQUEST {
                        handle
                            .tx
                            .send(PeerCommand::Send(Message::Extended {
                                ext_id: their_ut_metadata_id,
                                payload: ut_metadata_reject(msg.piece),
                            }))
                            .await
                            .ok()?;
                    }
                }
                PeerEvent::Disconnected { .. } => return None,
                _ => continue,
            }
        }
        drop(claims);

        match assemble_checked(&assembly, want) {
            Assembled::Verified(bytes) => break bytes,
            Assembled::Incomplete => {}
            Assembled::Mismatch if !private => {
                tracing::debug!(
                    "peer {}: info hash mismatch; refetching without shared blocks",
                    handle.addr
                );
                assembly.reset();
                assembly = share.private_assembly(total_size);
                private = true;
            }
            Assembled::Mismatch => {
                tracing::debug!("peer {}: info hash mismatch", handle.addr);
                return None;
            }
        }
    };

    let v2 = match parse_info_v2_from_bytes(&info_bytes) {
        Ok(v) => v,
        Err(_) => return None,
    };
    let Some(v2) = v2 else {
        return Some((info_bytes, BTreeMap::new(), true));
    };
    if !peer_supports_v2 {
        tracing::debug!("peer does not advertise v2; cannot serve piece layers");
        return Some((info_bytes, BTreeMap::new(), false));
    }
    let layers = fetch_piece_layers(handle, &mut rx, &v2, &share.layer_budget).await;
    let complete = layers
        .as_ref()
        .map(|m| {
            v2.files
                .iter()
                .filter(|f| f.length > v2.piece_length as u64)
                .all(|f| m.contains_key(&f.pieces_root))
        })
        .unwrap_or(false);
    Some((info_bytes, layers.unwrap_or_default(), complete))
}

fn reserved_bit(reserved: &[u8; 8], (byte, mask): (usize, u8)) -> bool {
    reserved[byte] & mask != 0
}

async fn wait_for_handshook(rx: &mut mpsc::Receiver<PeerEvent>) -> Option<[u8; 8]> {
    loop {
        match rx.recv().await? {
            PeerEvent::Handshook { reserved, .. } => return Some(reserved),
            PeerEvent::Disconnected { .. } => return None,
            _ => continue,
        }
    }
}

async fn announce_empty_availability(
    handle: &crate::peer::PeerHandle,
    remote_reserved: &[u8; 8],
) -> Option<()> {
    if reserved_bit(remote_reserved, handshake_reserved::FAST) {
        handle
            .tx
            .send(PeerCommand::Send(Message::HaveNone))
            .await
            .ok()?;
    }
    Some(())
}
