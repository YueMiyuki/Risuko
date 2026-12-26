use std::collections::HashMap;

use super::super::*;

fn verify_piece_layer_response(
    file_root: Id32,
    file_length: u64,
    piece_length: u32,
    response_hashes: &[u8],
) -> Result<Vec<u8>, MerkleError> {
    MerkleProofTable::verify_piece_layer_chunks(
        file_root,
        file_length,
        piece_length,
        &[response_hashes],
    )?;
    let piece_count = file_length.div_ceil(piece_length as u64) as usize;
    Ok(response_hashes[..piece_count * 32].to_vec())
}

pub(super) fn synth_file(file_length: u64, piece_length: u32) -> (Vec<u8>, MerkleProofTable) {
    let data: Vec<u8> = (0..file_length).map(|i| (i & 0xff) as u8).collect();
    let blocks_per_piece = piece_length / BLOCK_SIZE;
    let piece_count = file_length.div_ceil(piece_length as u64) as u32;

    let mut piece_roots = Vec::with_capacity(piece_count as usize);
    for p in 0..piece_count {
        let start = (p as u64 * piece_length as u64) as usize;
        let end = (start + piece_length as usize).min(file_length as usize);
        let piece_bytes = &data[start..end];
        let mut block_hashes: Vec<Id32> = piece_bytes
            .chunks(BLOCK_SIZE as usize)
            .map(hash_block)
            .collect();
        let target = blocks_per_piece as usize;
        if block_hashes.len() < target {
            block_hashes.resize(target, Id32([0u8; 32]));
        }
        let root = if target == 1 {
            block_hashes[0]
        } else {
            compute_root_padded(&block_hashes, target.next_power_of_two())
        };
        piece_roots.push(root);
    }

    let file_root = if piece_count == 1 {
        let blocks: Vec<Id32> = data.chunks(BLOCK_SIZE as usize).map(hash_block).collect();
        compute_root(&blocks)
    } else {
        piece_layer_root(&piece_roots, blocks_per_piece)
    };

    let layer_bytes: Vec<u8> = if file_length <= piece_length as u64 {
        Vec::new()
    } else {
        let mut buf = Vec::with_capacity(piece_count as usize * 32);
        for r in &piece_roots {
            buf.extend_from_slice(&r.0);
        }
        buf
    };

    let table =
        MerkleProofTable::from_layer_bytes(file_root, file_length, piece_length, &layer_bytes)
            .expect("table builds");
    (data, table)
}

#[test]
fn single_block_file_verifies() {
    let (data, table) = synth_file(8 * 1024, 16 * 1024);
    assert_eq!(table.piece_count, 1);
    assert!(table.piece_root_hashes.is_empty());
    table.verify_piece(0, &data).unwrap();
}

#[test]
fn multi_piece_file_verifies() {
    let piece_len: u32 = 64 * 1024;
    let (data, table) = synth_file(4 * piece_len as u64, piece_len);
    assert_eq!(table.piece_count, 4);
    assert_eq!(table.piece_root_hashes.len(), 4);
    for p in 0..4 {
        let start = (p * piece_len) as usize;
        let end = start + piece_len as usize;
        table.verify_piece(p, &data[start..end]).unwrap();
    }
}

#[test]
fn last_piece_partial_verifies() {
    let piece_len: u32 = 64 * 1024;
    let file_len: u64 = (3 * piece_len + piece_len / 2) as u64;
    let (data, table) = synth_file(file_len, piece_len);
    assert_eq!(table.piece_count, 4);
    let last_size = table.piece_size(3).unwrap();
    let start = (3 * piece_len) as usize;
    table
        .verify_piece(3, &data[start..start + last_size as usize])
        .unwrap();
}

#[test]
fn corrupted_byte_rejected() {
    let piece_len: u32 = 64 * 1024;
    let (mut data, table) = synth_file(2 * piece_len as u64, piece_len);
    data[piece_len as usize + 100] ^= 0xff;
    let start = piece_len as usize;
    let end = 2 * piece_len as usize;
    let err = table.verify_piece(1, &data[start..end]).unwrap_err();
    assert!(matches!(err, MerkleError::RootMismatch));
    table.verify_piece(0, &data[..piece_len as usize]).unwrap();
}

#[test]
fn layer_length_mismatch_rejected() {
    let file_root = Id32([0x77u8; 32]);
    let bad_layer = vec![0u8; 33];
    let err = MerkleProofTable::from_layer_bytes(file_root, 1024 * 1024, 16 * 1024, &bad_layer)
        .unwrap_err();
    assert!(matches!(err, MerkleError::LayerNotAligned));
}

#[test]
fn wrong_root_rejected_at_build() {
    let piece_len: u32 = 16 * 1024;
    let file_len: u64 = (2 * piece_len) as u64;
    let bogus_layer = vec![0u8; 2 * 32];
    let bogus_root = Id32([0x88u8; 32]);
    let err = MerkleProofTable::from_layer_bytes(bogus_root, file_len, piece_len, &bogus_layer)
        .unwrap_err();
    assert!(matches!(err, MerkleError::RootMismatch));
}

#[test]
fn full_piece_layer_serve_and_verify_round_trip() {
    let piece_len: u32 = 64 * 1024;
    let file_len: u64 = 5 * piece_len as u64 - 1024;
    let (_data, table) = synth_file(file_len, piece_len);
    assert_eq!(table.piece_count, 5);
    assert_eq!(table.piece_layer_padded_len(), 8);
    let served = table.serve_full_piece_layer().expect("multi-piece serves");
    assert_eq!(served.len(), 8 * 32);
    let pad = pad_hash(4);
    assert_ne!(pad.0, [0u8; 32]);
    assert!(served[(5 * 32)..(8 * 32)]
        .as_chunks::<32>()
        .0
        .iter()
        .all(|entry| *entry == pad.0));
    let canonical = verify_piece_layer_response(table.file_root, file_len, piece_len, &served)
        .expect("verifies");
    assert_eq!(canonical.len(), 5 * 32);
    let rebuilt =
        MerkleProofTable::from_layer_bytes(table.file_root, file_len, piece_len, &canonical)
            .expect("rebuilds");
    assert_eq!(rebuilt.piece_root_hashes, table.piece_root_hashes);
}

#[test]
fn piece_layer_root_matches_the_leaf_level_tree() {
    let blocks: Vec<Id32> = (0u8..5)
        .map(|i| hash_block(&[i; BLOCK_SIZE as usize]))
        .collect();
    let truth = compute_root(&blocks);
    let pieces: Vec<Id32> = blocks
        .chunks(2)
        .map(|piece| compute_root_padded(piece, 2))
        .collect();
    assert_eq!(piece_layer_root(&pieces, 2), truth);
    assert_ne!(compute_root(&pieces), truth);

    let layer: Vec<u8> = pieces.iter().flat_map(|p| p.0).collect();
    let file_len = 5 * BLOCK_SIZE as u64;
    MerkleProofTable::from_layer_bytes(truth, file_len, 2 * BLOCK_SIZE, &layer)
        .expect("libtorrent-shaped layer validates");
}

#[test]
fn hash_requests_are_chunked_and_skip_pure_padding() {
    assert_eq!(piece_layer_requests(1), vec![(0, 2)]);
    assert_eq!(piece_layer_requests(300), vec![(0, 512)]);
    assert_eq!(piece_layer_requests(512), vec![(0, 512)]);
    assert_eq!(
        piece_layer_requests(1100),
        vec![(0, 512), (512, 512), (1024, 512)]
    );
}

#[test]
fn serves_piece_layer_ranges_with_uncle_proofs() {
    let piece_len = 2 * BLOCK_SIZE;
    let file_len = 6 * piece_len as u64 - 100;
    let (_data, table) = synth_file(file_len, piece_len);
    let base = table.piece_layer_base();
    let layers = table.upper_layers().to_vec();
    assert_eq!(layers.len(), 4);
    assert_eq!(layers[3][0], table.file_root);

    let whole = table.hashes_for_request(base, 0, 8, 0).unwrap();
    assert_eq!(whole, table.serve_full_piece_layer().unwrap());

    let ranged = table.hashes_for_request(base, 4, 2, 2).unwrap();
    assert_eq!(ranged.len(), 4 * 32);
    let hashes: Vec<Id32> = ranged
        .as_chunks::<32>()
        .0
        .iter()
        .map(|c| Id32::from_slice(c).unwrap())
        .collect();
    let pair = hash_pair(&hashes[0], &hashes[1]);
    let up = hash_pair(&pair, &hashes[2]);
    assert_eq!(hash_pair(&hashes[3], &up), table.file_root);
    assert!(table.hashes_for_request(base, 4, 2, 3).is_none());

    assert!(
        table.hashes_for_request(base, 3, 2, 0).is_none(),
        "unaligned index"
    );
    assert!(
        table.hashes_for_request(base, 0, 3, 0).is_none(),
        "length not a power of two"
    );
    assert!(
        table.hashes_for_request(base, 8, 2, 0).is_none(),
        "past the layer"
    );
    assert!(
        table.hashes_for_request(0, 0, 2, 0).is_none(),
        "leaf layer not held"
    );
}

fn leaf_tree_root(data: &[u8], leaves: usize) -> Id32 {
    let mut level: Vec<Id32> = data.chunks(BLOCK_SIZE as usize).map(hash_block).collect();
    level.resize(leaves, Id32([0u8; 32]));
    compute_root(&level)
}

fn piece_blocks(data: &[u8], piece_len: u32) -> HashMap<u32, Vec<Id32>> {
    data.chunks(piece_len as usize)
        .enumerate()
        .map(|(p, piece)| {
            (
                p as u32,
                piece.chunks(BLOCK_SIZE as usize).map(hash_block).collect(),
            )
        })
        .collect()
}

fn climb(response: &[u8], index: u32, length: u32) -> Id32 {
    let hashes: Vec<Id32> = response
        .as_chunks::<32>()
        .0
        .iter()
        .map(|c| Id32::from_slice(c).unwrap())
        .collect();
    let mut node = compute_root(&hashes[..length as usize]);
    let mut position = index / length;
    for uncle in &hashes[length as usize..] {
        node = if position.is_multiple_of(2) {
            hash_pair(&node, uncle)
        } else {
            hash_pair(uncle, &node)
        };
        position /= 2;
    }
    node
}

#[test]
fn leaf_requests_prove_up_to_the_root() {
    let piece_len = 4 * BLOCK_SIZE;
    let file_len = 4 * piece_len as u64 + BLOCK_SIZE as u64 + 100;
    let (data, table) = synth_file(file_len, piece_len);
    assert_eq!(leaf_tree_root(&data, 32), table.file_root);
    let blocks = piece_blocks(&data, piece_len);

    let full_proof = 32u32.trailing_zeros();
    assert_eq!(
        table.leaf_request_pieces(6, 2, full_proof - 1),
        Some(vec![1])
    );
    let response = table
        .answer_leaf_request(6, 2, full_proof - 1, &blocks)
        .unwrap();
    assert_eq!(response.len(), (2 + 4) * 32);
    assert_eq!(climb(&response, 6, 2), table.file_root);

    assert_eq!(table.leaf_request_pieces(8, 8, 4), Some(vec![2, 3]));
    let response = table.answer_leaf_request(8, 8, 4, &blocks).unwrap();
    assert_eq!(response.len(), (8 + 2) * 32);
    assert_eq!(climb(&response, 8, 8), table.file_root);

    let response = table.answer_leaf_request(16, 4, 4, &blocks).unwrap();
    assert_eq!(climb(&response, 16, 4), table.file_root);

    let mut partial = blocks.clone();
    partial.remove(&1);
    assert!(table.answer_leaf_request(6, 2, 4, &partial).is_none());
    assert!(table.leaf_request_pieces(6, 2, full_proof).is_none());
    assert!(table.leaf_request_pieces(5, 2, 0).is_none());
    assert!(table.leaf_request_pieces(0, 1024, 0).is_none());
}

#[test]
fn leaf_requests_work_for_single_piece_files() {
    let piece_len = 16 * BLOCK_SIZE;
    let file_len = 3 * BLOCK_SIZE as u64 - 10;
    let (data, table) = synth_file(file_len, piece_len);
    let blocks = piece_blocks(&data, piece_len);
    assert_eq!(table.leaf_request_pieces(2, 2, 1), Some(vec![0]));
    let response = table.answer_leaf_request(2, 2, 1, &blocks).unwrap();
    assert_eq!(climb(&response, 2, 2), table.file_root);
}

#[test]
fn full_piece_layer_response_rejects_tampered_padding() {
    let piece_len: u32 = 64 * 1024;
    let file_len: u64 = 5 * piece_len as u64 - 1024;
    let (_data, table) = synth_file(file_len, piece_len);
    let mut served = table.serve_full_piece_layer().unwrap();
    served[6 * 32] ^= 0xff;
    let err =
        verify_piece_layer_response(table.file_root, file_len, piece_len, &served).unwrap_err();
    assert!(matches!(err, MerkleError::RootMismatch));
}

#[test]
fn piece_layer_response_accepts_any_prefix_covering_the_pieces() {
    let piece_len: u32 = 64 * 1024;
    let file_len: u64 = 5 * piece_len as u64 - 1024;
    let (_data, table) = synth_file(file_len, piece_len);
    let served = table.serve_full_piece_layer().unwrap();
    let canonical = &served[..5 * 32];
    for entries in [5, 6, 7, 8] {
        let got = verify_piece_layer_response(
            table.file_root,
            file_len,
            piece_len,
            &served[..entries * 32],
        )
        .unwrap_or_else(|e| panic!("{entries} entries rejected: {e}"));
        assert_eq!(got, canonical);
    }
    for entries in [0, 4] {
        let err = verify_piece_layer_response(
            table.file_root,
            file_len,
            piece_len,
            &served[..entries * 32],
        )
        .unwrap_err();
        assert!(
            matches!(err, MerkleError::LayerLengthMismatch { .. }),
            "{entries} entries: {err}"
        );
    }
    let mut longer = served.clone();
    longer.extend_from_slice(&pad_hash(4).0);
    assert!(verify_piece_layer_response(table.file_root, file_len, piece_len, &longer,).is_err());
    let mut tampered = served[..7 * 32].to_vec();
    tampered[6 * 32] ^= 0xff;
    assert!(matches!(
        verify_piece_layer_response(table.file_root, file_len, piece_len, &tampered,),
        Err(MerkleError::RootMismatch)
    ));
}

#[test]
fn streamed_piece_layer_verification_matches_the_materialized_root() {
    for piece_length in [BLOCK_SIZE, 4 * BLOCK_SIZE] {
        let blocks_per_piece = piece_length / BLOCK_SIZE;
        let pad = pad_hash(blocks_per_piece);
        for piece_count in 2usize..=40 {
            let padded = piece_count.next_power_of_two();
            let pieces: Vec<Id32> = (0..piece_count as u32)
                .map(|i| sha256(&i.to_be_bytes()))
                .collect();
            let root = piece_layer_root(&pieces, blocks_per_piece);
            let file_length = piece_count as u64 * piece_length as u64 - 1;
            let mut layer: Vec<u8> = pieces.iter().flat_map(|p| p.0).collect();
            layer.extend(std::iter::repeat_n(pad.0, padded - piece_count).flatten());
            for received in piece_count..=padded {
                let bytes = &layer[..received * 32];
                for step in [1usize, 3, 512] {
                    let slices: Vec<&[u8]> = bytes.chunks(step * 32).collect();
                    MerkleProofTable::verify_piece_layer_chunks(
                        root,
                        file_length,
                        piece_length,
                        &slices,
                    )
                    .unwrap_or_else(|e| {
                        panic!("{piece_count} pieces, {received} received, step {step}: {e}")
                    });
                }
                let mut tampered = bytes.to_vec();
                tampered[(piece_count - 1) * 32] ^= 1;
                assert!(matches!(
                    MerkleProofTable::verify_piece_layer_chunks(
                        root,
                        file_length,
                        piece_length,
                        &[&tampered],
                    ),
                    Err(MerkleError::RootMismatch)
                ));
            }
        }
    }
}

#[test]
fn piece_layer_chunks_must_each_be_whole_hashes() {
    let piece_length = BLOCK_SIZE;
    let pieces: Vec<Id32> = (0u8..4).map(|i| hash_block(&[i; 8])).collect();
    let root = piece_layer_root(&pieces, 1);
    let layer: Vec<u8> = pieces.iter().flat_map(|p| p.0).collect();
    let (head, tail) = layer.split_at(48);
    assert!(matches!(
        MerkleProofTable::verify_piece_layer_chunks(
            root,
            4 * piece_length as u64,
            piece_length,
            &[head, tail],
        ),
        Err(MerkleError::LayerNotAligned)
    ));
    let (head, tail) = layer.split_at(64);
    MerkleProofTable::verify_piece_layer_chunks(
        root,
        4 * piece_length as u64,
        piece_length,
        &[head, tail],
    )
    .expect("whole-hash chunks verify");
}

#[test]
fn full_piece_layer_response_rejects_tampered_leaf() {
    let piece_len: u32 = 64 * 1024;
    let file_len: u64 = 4 * piece_len as u64;
    let (_data, table) = synth_file(file_len, piece_len);
    let mut served = table.serve_full_piece_layer().unwrap();
    served[100] ^= 0x01;
    let err =
        verify_piece_layer_response(table.file_root, file_len, piece_len, &served).unwrap_err();
    assert!(matches!(err, MerkleError::RootMismatch));
}

#[test]
fn pad_hash_matches_reference_across_u32_boundaries() {
    fn reference_pad_hash(blocks: u32) -> Id32 {
        let mut pad = Id32([0u8; 32]);
        let mut span = 1u32;
        while span < blocks {
            pad = hash_pair(&pad, &pad);
            span = span.saturating_mul(2);
        }
        pad
    }

    for blocks in [
        0,
        1,
        2,
        3,
        4,
        5,
        1 << 31,
        (1 << 31) + 1,
        u32::MAX - 1,
        u32::MAX,
    ] {
        assert_eq!(
            pad_hash(blocks),
            reference_pad_hash(blocks),
            "blocks={blocks}"
        );
    }
}
