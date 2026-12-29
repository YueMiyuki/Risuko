mod table;
#[cfg(test)]
mod tests;
mod verifier;

use super::hash::{sha256, Id32};

pub use table::{
    piece_layer_requests, MerkleError, MerkleProofTable, HASH_REQUEST_CHUNK, MAX_SERVED_HASHES,
    MAX_SERVED_LEAF_HASHES,
};
pub use verifier::{build_v2_tables, PieceVerifier, VerifyError};

pub const BLOCK_SIZE: u32 = 16 * 1024;

pub fn hash_block(block: &[u8]) -> Id32 {
    sha256(block)
}

pub fn hash_pair(left: &Id32, right: &Id32) -> Id32 {
    let mut buf = [0u8; 64];
    buf[..32].copy_from_slice(&left.0);
    buf[32..].copy_from_slice(&right.0);
    sha256(&buf)
}

fn reduce_layer(layer: &[Id32]) -> Vec<Id32> {
    layer
        .as_chunks::<2>()
        .0
        .iter()
        .map(|pair| hash_pair(&pair[0], &pair[1]))
        .collect()
}

const ZERO_ID: Id32 = Id32([0u8; 32]);
const MAX_LEVELS: usize = 64;

// The root of a tree of zeros at each height
fn zero_pads() -> &'static [Id32; MAX_LEVELS] {
    static TABLE: std::sync::OnceLock<[Id32; MAX_LEVELS]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut pads = [ZERO_ID; MAX_LEVELS];
        for i in 1..pads.len() {
            pads[i] = hash_pair(&pads[i - 1], &pads[i - 1]);
        }
        pads
    })
}

// How many levels above the blocks a node covering `blocks` of them sits
fn level_of(blocks: u32) -> usize {
    (u32::BITS - blocks.saturating_sub(1).leading_zeros()) as usize
}

// Folds the leaves of a tree one at a time, `pad_level` is the height of the leaves over the blocks
struct LayerFold {
    stack: [(u32, Id32); MAX_LEVELS],
    len: usize,
}

impl Default for LayerFold {
    fn default() -> Self {
        Self {
            stack: [(0, ZERO_ID); MAX_LEVELS],
            len: 0,
        }
    }
}

impl LayerFold {
    fn push(&mut self, leaf: Id32) {
        let mut node = (0u32, leaf);
        while self.len > 0 {
            let (height, left) = self.stack[self.len - 1];
            if height != node.0 {
                break;
            }
            self.len -= 1;
            node = (height + 1, hash_pair(&left, &node.1));
        }
        self.stack[self.len] = node;
        self.len += 1;
    }

    fn finish(mut self, height: u32, pad_level: usize) -> Id32 {
        if self.len == 0 {
            return zero_pads()[pad_level + height as usize];
        }
        self.len -= 1;
        let mut node = self.stack[self.len];
        while node.0 < height {
            node = if self.len > 0 && self.stack[self.len - 1].0 == node.0 {
                self.len -= 1;
                let (left_height, left) = self.stack[self.len];
                (left_height + 1, hash_pair(&left, &node.1))
            } else {
                let right = &zero_pads()[pad_level + node.0 as usize];
                (node.0 + 1, hash_pair(&node.1, right))
            };
        }
        node.1
    }
}

fn fold(leaves: impl IntoIterator<Item = Id32>, height: u32, pad_level: usize) -> Id32 {
    let mut fold = LayerFold::default();
    for leaf in leaves {
        fold.push(leaf);
    }
    fold.finish(height, pad_level)
}

pub fn pad_hash(blocks: u32) -> Id32 {
    zero_pads()[level_of(blocks)]
}

pub fn compute_root_padded(leaves: &[Id32], padded_len: usize) -> Id32 {
    assert!(padded_len.is_power_of_two() || padded_len == 0);
    assert!(leaves.len() <= padded_len);
    if padded_len == 0 {
        return ZERO_ID;
    }
    fold(leaves.iter().copied(), padded_len.trailing_zeros(), 0)
}

pub fn compute_root(leaves: &[Id32]) -> Id32 {
    match leaves {
        [] => ZERO_ID,
        _ => compute_root_padded(leaves, leaves.len().next_power_of_two()),
    }
}

pub fn blocks_root(bytes: &[u8]) -> Id32 {
    if bytes.is_empty() {
        return ZERO_ID;
    }
    let blocks = bytes.chunks(BLOCK_SIZE as usize);
    let height = blocks.len().next_power_of_two().trailing_zeros();
    fold(blocks.map(hash_block), height, 0)
}

pub fn piece_root(piece_bytes: &[u8], blocks_per_piece: u32) -> Id32 {
    let padded_len = blocks_per_piece as usize;
    assert!(padded_len.is_power_of_two() || padded_len == 0);
    if padded_len == 0 {
        return ZERO_ID;
    }
    let blocks = piece_bytes.chunks(BLOCK_SIZE as usize);
    assert!(blocks.len() <= padded_len);
    fold(blocks.map(hash_block), padded_len.trailing_zeros(), 0)
}

pub fn piece_layer_root(piece_hashes: &[Id32], blocks_per_piece: u32) -> Id32 {
    if piece_hashes.is_empty() {
        return pad_hash(blocks_per_piece);
    }
    let height = piece_hashes.len().next_power_of_two().trailing_zeros();
    fold(
        piece_hashes.iter().copied(),
        height,
        level_of(blocks_per_piece),
    )
}
