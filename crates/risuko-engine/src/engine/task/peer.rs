use std::sync::Arc;

use percent_encoding::{percent_encode, NON_ALPHANUMERIC};
use risuko_bt::PeerSnapshot;
use serde::Serialize;

fn as_hex<S: serde::Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&hex::encode(bytes))
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PeerInfo {
    pub ip: String,
    #[serde(with = "super::as_text")]
    pub port: u16,
    pub percent: u8,
    #[serde(with = "super::as_text")]
    pub am_choking: bool,
    #[serde(with = "super::as_text")]
    pub peer_choking: bool,
    #[serde(with = "super::as_text")]
    pub seeder: bool,
    pub peer_id: String,
    pub peer_client_name: String,
    #[serde(with = "super::as_text")]
    pub am_interested: bool,
    #[serde(with = "super::as_text")]
    pub peer_interested: bool,
    pub download_speed: u64,
    pub upload_speed: u64,
    pub downloaded: u64,
    pub uploaded: u64,
    pub progress: f64,
    pub incoming: bool,
    pub snubbed: bool,
    pub handshaking: bool,
    pub optimistic_unchoke: bool,
    #[serde(serialize_with = "as_hex")]
    pub bitfield: Arc<[u8]>,
}

impl From<&PeerSnapshot> for PeerInfo {
    fn from(peer: &PeerSnapshot) -> Self {
        let id = |id: [u8; 20]| percent_encode(&id, NON_ALPHANUMERIC).to_string();
        Self {
            ip: peer.addr.ip().to_string(),
            port: peer.addr.port(),
            percent: if peer.seeder {
                100
            } else {
                (peer.progress * 100.0).round().min(99.0) as u8
            },
            am_choking: peer.am_choking,
            peer_choking: peer.peer_choking,
            seeder: peer.seeder,
            peer_id: peer.peer_id.map(id).unwrap_or_default(),
            peer_client_name: peer.client.clone().unwrap_or_default(),
            am_interested: peer.am_interested,
            peer_interested: peer.peer_interested,
            download_speed: peer.dl_speed,
            upload_speed: peer.up_speed,
            downloaded: peer.downloaded,
            uploaded: peer.uploaded,
            progress: peer.progress,
            incoming: peer.incoming,
            snubbed: peer.snubbed,
            handshaking: false,
            optimistic_unchoke: peer.optimistic_unchoke,
            bitfield: peer.bitfield.clone(),
        }
    }
}
