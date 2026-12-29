use super::super::hash::Id32;
use super::{
    blocks_root, level_of, pad_hash, piece_layer_root, piece_root, reduce_layer, LayerFold,
    BLOCK_SIZE,
};

#[derive(Debug, Clone)]
pub struct MerkleProofTable {
    pub file_root: Id32,
    pub file_length: u64,
    pub piece_length: u32,
    pub piece_count: u32,
    pub blocks_per_piece: u32,
    pub piece_root_hashes: std::sync::Arc<[Id32]>,
    upper_layers: std::sync::OnceLock<Vec<Vec<Id32>>>,
}

pub const HASH_REQUEST_CHUNK: u32 = 512;
pub const MAX_SERVED_HASHES: u32 = 8192;
pub const MAX_SERVED_LEAF_HASHES: u32 = 512;

pub fn piece_layer_requests(piece_count: u32) -> Vec<(u32, u32)> {
    let padded = piece_count.max(2).next_power_of_two();
    if padded <= HASH_REQUEST_CHUNK {
        return vec![(0, padded)];
    }
    (0..padded)
        .step_by(HASH_REQUEST_CHUNK as usize)
        .take_while(|index| *index < piece_count)
        .map(|index| (index, HASH_REQUEST_CHUNK))
        .collect()
}

#[derive(Debug, thiserror::Error)]
pub enum MerkleError {
    #[error("merkle: layer length {got} does not match expected {expected}")]
    LayerLengthMismatch { got: usize, expected: usize },
    #[error("merkle: layer length not multiple of 32 bytes")]
    LayerNotAligned,
    #[error("merkle: piece index {0} out of range")]
    PieceOutOfRange(u32),
    #[error("merkle: declared file root does not match recomputed root")]
    RootMismatch,
}

impl MerkleProofTable {
    pub fn from_layer_bytes(
        file_root: Id32,
        file_length: u64,
        piece_length: u32,
        layer_bytes: &[u8],
    ) -> Result<Self, MerkleError> {
        check_piece_length(piece_length)?;
        let blocks_per_piece = piece_length / BLOCK_SIZE;
        let piece_count = file_length.div_ceil(piece_length as u64) as u32;

        // A file of one piece has no layer, its root covers the blocks
        let piece_root_hashes: std::sync::Arc<[Id32]> = if file_length <= piece_length as u64 {
            if !layer_bytes.is_empty() {
                return Err(MerkleError::LayerLengthMismatch {
                    got: layer_bytes.len(),
                    expected: 0,
                });
            }
            std::sync::Arc::from([])
        } else {
            let (hashes, rest) = layer_bytes.as_chunks::<32>();
            if !rest.is_empty() {
                return Err(MerkleError::LayerNotAligned);
            }
            if hashes.len() != piece_count as usize {
                return Err(MerkleError::LayerLengthMismatch {
                    got: hashes.len(),
                    expected: piece_count as usize,
                });
            }
            let hashes: std::sync::Arc<[Id32]> = hashes.iter().map(|h| Id32(*h)).collect();
            if piece_layer_root(&hashes, blocks_per_piece) != file_root {
                return Err(MerkleError::RootMismatch);
            }
            hashes
        };

        Ok(Self {
            file_root,
            file_length,
            piece_length,
            piece_count,
            blocks_per_piece,
            piece_root_hashes,
            upper_layers: std::sync::OnceLock::new(),
        })
    }

    pub fn piece_size(&self, piece_index: u32) -> Option<u32> {
        if piece_index >= self.piece_count {
            return None;
        }
        let start = piece_index as u64 * self.piece_length as u64;
        let end = (start + self.piece_length as u64).min(self.file_length);
        Some((end - start) as u32)
    }

    pub fn expected_piece_root(&self, piece_bytes: &[u8]) -> Id32 {
        piece_root(piece_bytes, self.blocks_per_piece)
    }

    pub fn piece_layer_padded_len(&self) -> u32 {
        if self.piece_root_hashes.is_empty() {
            0
        } else {
            (self.piece_count as usize).next_power_of_two().max(2) as u32
        }
    }

    pub fn piece_layer_base(&self) -> u32 {
        self.blocks_per_piece.trailing_zeros()
    }

    #[cfg(test)]
    pub fn serve_full_piece_layer(&self) -> Option<Vec<u8>> {
        let padded = self.piece_layer_padded_len() as usize;
        if padded == 0 {
            return None;
        }
        let pad = pad_hash(self.blocks_per_piece);
        let mut out = Vec::with_capacity(padded * 32);
        for h in self.piece_root_hashes.iter() {
            out.extend_from_slice(&h.0);
        }
        while out.len() < padded * 32 {
            out.extend_from_slice(&pad.0);
        }
        Some(out)
    }

    pub(super) fn upper_layers(&self) -> &[Vec<Id32>] {
        self.upper_layers.get_or_init(|| {
            let padded = self.piece_layer_padded_len() as usize;
            let mut layer = self.piece_root_hashes.to_vec();
            layer.resize(padded, pad_hash(self.blocks_per_piece));
            let mut layers = vec![layer];
            while let Some(next) = layers
                .last()
                .filter(|l| l.len() > 1)
                .map(|l| reduce_layer(l))
            {
                layers.push(next);
            }
            layers
        })
    }

    fn block_count(&self) -> u64 {
        self.file_length.div_ceil(BLOCK_SIZE as u64)
    }

    fn leaf_count(&self) -> u64 {
        if self.piece_root_hashes.is_empty() {
            self.block_count().max(1).next_power_of_two()
        } else {
            self.blocks_per_piece as u64 * self.piece_layer_padded_len() as u64
        }
    }

    pub fn leaf_request_pieces(
        &self,
        index: u32,
        length: u32,
        proof_layers: u32,
    ) -> Option<Vec<u32>> {
        if self.file_length == 0 || length < 2 || !length.is_power_of_two() {
            return None;
        }
        if length > MAX_SERVED_LEAF_HASHES || !index.is_multiple_of(length) {
            return None;
        }
        let leaves = self.leaf_count();
        if index as u64 + length as u64 > leaves {
            return None;
        }
        let height = leaves.trailing_zeros();
        let subtree_layers = length.trailing_zeros();
        let uncles = crate::wire::message::hashes_uncle_count(length, proof_layers) as u32;
        if subtree_layers.checked_add(uncles)? > height {
            return None;
        }
        let piece_layer = self.blocks_per_piece.trailing_zeros();
        let (mut lo, mut hi) = (index as u64, index as u64 + length as u64);
        let mut node = (index / length) as u64;
        for layer in subtree_layers..subtree_layers + uncles {
            if !self.piece_root_hashes.is_empty() && layer >= piece_layer {
                break;
            }
            let sibling = node ^ 1;
            lo = lo.min(sibling << layer);
            hi = hi.max((sibling + 1) << layer);
            node >>= 1;
        }
        let hi = hi.min(self.block_count());
        if lo >= hi {
            return Some(Vec::new());
        }
        let bpp = self.blocks_per_piece as u64;
        Some(((lo / bpp) as u32..=((hi - 1) / bpp) as u32).collect())
    }

    pub fn answer_leaf_request<B: std::ops::Deref<Target = [Id32]>>(
        &self,
        index: u32,
        length: u32,
        proof_layers: u32,
        piece_blocks: &std::collections::HashMap<u32, B>,
    ) -> Option<Vec<u8>> {
        self.leaf_request_pieces(index, length, proof_layers)?;
        let bpp = self.blocks_per_piece as u64;
        let blocks = self.block_count();
        let piece_layer = self.blocks_per_piece.trailing_zeros();
        let block_hash = |b: u64| -> Option<Id32> {
            if b >= blocks {
                return Some(Id32([0u8; 32]));
            }
            piece_blocks
                .get(&((b / bpp) as u32))?
                .get((b % bpp) as usize)
                .copied()
        };
        let node_hash = |layer: u32, i: u64| -> Option<Id32> {
            if !self.piece_root_hashes.is_empty() && layer >= piece_layer {
                let upper = self.upper_layers();
                return upper
                    .get((layer - piece_layer) as usize)?
                    .get(i as usize)
                    .copied();
            }
            let mut level: Vec<Id32> = ((i << layer)..((i + 1) << layer))
                .map(block_hash)
                .collect::<Option<_>>()?;
            while level.len() > 1 {
                level = reduce_layer(&level);
            }
            level.first().copied()
        };
        let subtree_layers = length.trailing_zeros();
        let uncles = crate::wire::message::hashes_uncle_count(length, proof_layers) as u32;
        let mut out = Vec::with_capacity((length + uncles) as usize * 32);
        for b in index as u64..index as u64 + length as u64 {
            out.extend_from_slice(&block_hash(b)?.0);
        }
        let mut node = (index / length) as u64;
        for layer in subtree_layers..subtree_layers + uncles {
            out.extend_from_slice(&node_hash(layer, node ^ 1)?.0);
            node >>= 1;
        }
        Some(out)
    }

    pub fn hashes_for_request(
        &self,
        base_layer: u32,
        index: u32,
        length: u32,
        proof_layers: u32,
    ) -> Option<Vec<u8>> {
        if self.piece_root_hashes.is_empty() || base_layer != self.piece_layer_base() {
            return None;
        }
        if length < 2 || !length.is_power_of_two() || length > MAX_SERVED_HASHES {
            return None;
        }
        if !index.is_multiple_of(length) {
            return None;
        }
        let layers = self.upper_layers();
        let base = &layers[0];
        let end = index.checked_add(length)? as usize;
        if end > base.len() {
            return None;
        }
        let subtree_layers = length.trailing_zeros();
        let uncles = crate::wire::message::hashes_uncle_count(length, proof_layers) as u32;
        let height = layers.len() as u32 - 1;
        if subtree_layers.checked_add(uncles)? > height {
            return None;
        }
        let mut out = Vec::with_capacity((length + uncles) as usize * 32);
        for hash in &base[index as usize..end] {
            out.extend_from_slice(&hash.0);
        }
        let mut node = index / length;
        for layer in &layers[subtree_layers as usize..(subtree_layers + uncles) as usize] {
            out.extend_from_slice(&layer[(node ^ 1) as usize].0);
            node >>= 1;
        }
        Some(out)
    }

    pub(crate) fn verify_piece_layer_chunks(
        file_root: Id32,
        file_length: u64,
        piece_length: u32,
        chunks: &[&[u8]],
    ) -> Result<(), MerkleError> {
        check_piece_length(piece_length)?;
        let piece_count = file_length.div_ceil(piece_length as u64) as u32;
        let received_bytes: usize = chunks.iter().map(|chunk| chunk.len()).sum();
        if piece_count <= 1 || file_length <= piece_length as u64 {
            return Err(MerkleError::LayerLengthMismatch {
                got: received_bytes,
                expected: 0,
            });
        }
        if chunks.iter().any(|chunk| !chunk.len().is_multiple_of(32)) {
            return Err(MerkleError::LayerNotAligned);
        }
        let piece_count = piece_count as usize;
        let padded = piece_count.next_power_of_two().max(2);
        let received = received_bytes / 32;
        if received < piece_count || received > padded {
            return Err(MerkleError::LayerLengthMismatch {
                got: received,
                expected: padded,
            });
        }
        let pad = pad_hash(piece_length / BLOCK_SIZE);
        let mut fold = LayerFold::default();
        let hashes = chunks.iter().flat_map(|chunk| chunk.as_chunks::<32>().0);
        for (index, hash) in hashes.enumerate() {
            let leaf = Id32(*hash);
            if index >= piece_count && leaf != pad {
                return Err(MerkleError::RootMismatch);
            }
            fold.push(leaf);
        }
        if fold.finish(padded.trailing_zeros(), level_of(piece_length / BLOCK_SIZE)) != file_root {
            return Err(MerkleError::RootMismatch);
        }
        Ok(())
    }

    pub fn verify_piece(&self, piece_index: u32, piece_bytes: &[u8]) -> Result<(), MerkleError> {
        let Some(expected_size) = self.piece_size(piece_index) else {
            return Err(MerkleError::PieceOutOfRange(piece_index));
        };
        if piece_bytes.len() != expected_size as usize {
            return Err(MerkleError::LayerLengthMismatch {
                got: piece_bytes.len(),
                expected: expected_size as usize,
            });
        }
        let (computed, expected) = if self.piece_root_hashes.is_empty() {
            (blocks_root(piece_bytes), self.file_root)
        } else {
            let expected = self.piece_root_hashes[piece_index as usize];
            (self.expected_piece_root(piece_bytes), expected)
        };
        if computed != expected {
            return Err(MerkleError::RootMismatch);
        }
        Ok(())
    }
}

fn check_piece_length(piece_length: u32) -> Result<(), MerkleError> {
    if !piece_length.is_power_of_two() || piece_length < BLOCK_SIZE {
        return Err(MerkleError::LayerLengthMismatch {
            got: piece_length as usize,
            expected: BLOCK_SIZE as usize,
        });
    }
    Ok(())
}
