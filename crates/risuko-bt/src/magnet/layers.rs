use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use super::share::{ByteBudget, ReservedBytes};
use super::{BUDGET_POLL, MAX_PIECE_LAYER_HASHES};
use crate::core::merkle::MerkleProofTable;
use crate::core::{Id32, ValidatedTorrentMetaV2Info};
use crate::peer::{PeerCommand, PeerEvent};
use crate::wire::Message;

pub(super) const LAYER_FETCH_TIMEOUT: Duration = Duration::from_secs(20);

pub(super) struct LayerFetch {
    pub(super) file_len: u64,
    pub(super) piece_count: u32,
    pub(super) pending: Vec<(u32, u32)>,
    pub(super) chunks: BTreeMap<u32, Vec<u8>>,
}

impl LayerFetch {
    pub(super) fn new(file_len: u64, piece_count: u32) -> Self {
        Self {
            file_len,
            piece_count,
            pending: crate::core::merkle::piece_layer_requests(piece_count),
            chunks: BTreeMap::new(),
        }
    }

    pub(super) fn held(&self) -> usize {
        self.chunks.values().map(Vec::len).sum()
    }

    pub(super) fn restart(&mut self) -> usize {
        self.chunks.clear();
        self.pending = crate::core::merkle::piece_layer_requests(self.piece_count);
        self.pending
            .iter()
            .map(|&(_, length)| length as usize * 32)
            .sum()
    }
}

async fn send_layer_requests(
    handle: &crate::peer::PeerHandle,
    base_layer: u32,
    wanted: &BTreeMap<Id32, LayerFetch>,
) -> bool {
    for (root, fetch) in wanted {
        for &(index, length) in &fetch.pending {
            let req = Message::HashRequest {
                pieces_root: root.0,
                base_layer,
                index,
                length,
                proof_layers: 0,
            };
            if handle.tx.send(PeerCommand::Send(req)).await.is_err() {
                return false;
            }
        }
    }
    true
}

pub(super) async fn fetch_piece_layers(
    handle: &crate::peer::PeerHandle,
    rx: &mut tokio::sync::mpsc::Receiver<PeerEvent>,
    v2: &ValidatedTorrentMetaV2Info,
    budget: &Arc<ByteBudget>,
) -> Option<BTreeMap<Id32, Vec<u8>>> {
    use crate::core::merkle::BLOCK_SIZE;
    use tokio::sync::mpsc::error::TryRecvError;

    let piece_length = v2.piece_length;
    let base_layer = (piece_length / BLOCK_SIZE).trailing_zeros();

    let mut wanted: BTreeMap<Id32, LayerFetch> = BTreeMap::new();
    let mut total_hashes = 0u64;
    for f in &v2.files {
        if f.length <= piece_length as u64 || wanted.contains_key(&f.pieces_root) {
            continue;
        }
        let piece_count = f.length.div_ceil(piece_length as u64);
        let padded = piece_count
            .max(2)
            .checked_next_power_of_two()
            .unwrap_or(u64::MAX);
        total_hashes = total_hashes.saturating_add(padded);
        if total_hashes > MAX_PIECE_LAYER_HASHES {
            tracing::debug!("piece layers exceed {MAX_PIECE_LAYER_HASHES} hashes; not fetching");
            return Some(BTreeMap::new());
        }
        wanted.insert(f.pieces_root, LayerFetch::new(f.length, piece_count as u32));
    }
    if wanted.is_empty() {
        return Some(BTreeMap::new());
    }

    if !send_layer_requests(handle, base_layer, &wanted).await {
        return None;
    }

    let mut reserved = ReservedBytes::new(Arc::clone(budget));
    let mut starved = false;
    let mut out: BTreeMap<Id32, Vec<u8>> = BTreeMap::new();
    let mut deadline = tokio::time::Instant::now() + LAYER_FETCH_TIMEOUT;
    while out.len() < wanted.len() {
        let timeout_at = deadline.saturating_duration_since(tokio::time::Instant::now());
        if timeout_at.is_zero() {
            break;
        }
        let next = match tokio::time::timeout(timeout_at, rx.recv()).await {
            Ok(Some(ev)) => ev,
            Ok(None) | Err(_) => break,
        };
        match next {
            PeerEvent::Message(Message::Hashes {
                pieces_root,
                base_layer: rb,
                index,
                length,
                proof_layers: 0,
                hashes,
            }) => {
                let root = Id32(pieces_root);
                if rb != base_layer || out.contains_key(&root) {
                    continue;
                }
                let Some(fetch) = wanted.get_mut(&root) else {
                    continue;
                };
                let Some(pos) = fetch
                    .pending
                    .iter()
                    .position(|&chunk| chunk == (index, length))
                else {
                    continue;
                };
                if hashes.len() != length as usize * 32 {
                    continue;
                }
                if !reserved.reserve(hashes.len()) {
                    if starved {
                        tracing::debug!("piece layers exceed the in-flight memory budget");
                        return Some(out);
                    }
                    starved = true;
                    let mut needed = 0;
                    for (root, fetch) in &mut wanted {
                        if !out.contains_key(root) {
                            reserved.release(fetch.held());
                            needed += fetch.restart();
                        }
                    }
                    if reserved.held + needed > budget.limit {
                        tracing::debug!("piece layers exceed the in-flight memory budget");
                        return Some(out);
                    }
                    let give_up_at = tokio::time::Instant::now() + LAYER_FETCH_TIMEOUT;
                    while budget.available() < needed {
                        if tokio::time::Instant::now() >= give_up_at {
                            tracing::debug!("piece layers waited out the in-flight memory budget");
                            return Some(out);
                        }
                        tokio::time::sleep(BUDGET_POLL).await;
                        loop {
                            match rx.try_recv() {
                                Ok(PeerEvent::Disconnected { .. })
                                | Err(TryRecvError::Disconnected) => return None,
                                Ok(_) => {}
                                Err(TryRecvError::Empty) => break,
                            }
                        }
                    }
                    if !send_layer_requests(handle, base_layer, &wanted).await {
                        return None;
                    }
                    deadline = tokio::time::Instant::now() + LAYER_FETCH_TIMEOUT;
                    continue;
                }
                fetch.pending.swap_remove(pos);
                fetch.chunks.insert(index, hashes.to_vec());
                if !fetch.pending.is_empty() {
                    continue;
                }
                let received = std::mem::take(&mut fetch.chunks);
                let slices: Vec<&[u8]> = received.values().map(Vec::as_slice).collect();
                match MerkleProofTable::verify_piece_layer_chunks(
                    root,
                    fetch.file_len,
                    piece_length,
                    &slices,
                ) {
                    Ok(()) => {
                        let keep = fetch.piece_count as usize * 32;
                        let mut canonical = Vec::with_capacity(keep);
                        for chunk in received.into_values() {
                            let room = keep - canonical.len();
                            canonical.extend_from_slice(&chunk[..chunk.len().min(room)]);
                        }
                        out.insert(root, canonical);
                    }
                    Err(e) => {
                        tracing::debug!("piece-layer verify failed for {root:?}: {e}");
                        return Some(out);
                    }
                }
            }
            PeerEvent::Message(Message::HashReject { pieces_root, .. }) => {
                let root = Id32(pieces_root);
                if wanted.contains_key(&root) && !out.contains_key(&root) {
                    tracing::debug!("peer rejected piece-layer request for {root:?}");
                    return Some(out);
                }
            }
            PeerEvent::Disconnected { .. } => return None,
            _ => continue,
        }
    }
    Some(out)
}
