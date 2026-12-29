use std::sync::Arc;

use super::super::super::hash::sha1;
use super::super::super::metainfo::{parse_torrent, TorrentMeta};
use super::super::*;
use super::table::synth_file;

fn v2_meta_with_layer(layer_tamper: bool) -> TorrentMeta {
    use crate::bencode::{encode_to_vec, Value};
    let piece_len: u32 = 16 * 1024;
    let (_, small) = synth_file(8 * 1024, piece_len);
    let (_, big) = synth_file(2 * piece_len as u64, piece_len);
    let mut layer: Vec<u8> = big.piece_root_hashes.iter().flat_map(|h| h.0).collect();
    if layer_tamper {
        layer[0] ^= 1;
    }
    let leaf = |len: u64, root: Id32| {
        Value::Dict(vec![(
            Vec::new(),
            Value::Dict(vec![
                (b"length".to_vec(), Value::Int(len as i64)),
                (b"pieces root".to_vec(), Value::Bytes(root.0.to_vec())),
            ]),
        )])
    };
    let info = Value::Dict(vec![
        (
            b"file tree".to_vec(),
            Value::Dict(vec![
                (b"a".to_vec(), leaf(small.file_length, small.file_root)),
                (b"b".to_vec(), leaf(big.file_length, big.file_root)),
            ]),
        ),
        (b"meta version".to_vec(), Value::Int(2)),
        (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
        (b"piece length".to_vec(), Value::Int(piece_len as i64)),
    ]);
    let top = Value::Dict(vec![
        (b"info".to_vec(), info),
        (
            b"piece layers".to_vec(),
            Value::Dict(vec![(big.file_root.0.to_vec(), Value::Bytes(layer))]),
        ),
    ]);
    parse_torrent(&encode_to_vec(&top)).unwrap()
}

#[test]
fn v2_wire_support_requires_every_file_table_to_build() {
    assert!(build_v2_tables(&v2_meta_with_layer(true)).unwrap().is_err());
    assert_eq!(
        build_v2_tables(&v2_meta_with_layer(false))
            .unwrap()
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn small_file_has_no_piece_layer() {
    let piece_len: u32 = 16 * 1024;
    let (_data, table) = synth_file(8 * 1024, piece_len);
    assert_eq!(table.piece_layer_padded_len(), 0);
    assert!(table.serve_full_piece_layer().is_none());
}

fn v2_roots_for(data: &[u8], piece_length: u32) -> (Id32, Vec<u8>) {
    let blocks_per_piece = piece_length / BLOCK_SIZE;
    if data.len() as u64 <= piece_length as u64 {
        let blocks: Vec<Id32> = data.chunks(BLOCK_SIZE as usize).map(hash_block).collect();
        return (compute_root(&blocks), Vec::new());
    }
    let piece_roots: Vec<Id32> = data
        .chunks(piece_length as usize)
        .map(|piece| {
            let mut hashes: Vec<Id32> = piece.chunks(BLOCK_SIZE as usize).map(hash_block).collect();
            hashes.resize(blocks_per_piece as usize, Id32([0u8; 32]));
            compute_root_padded(&hashes, hashes.len().next_power_of_two())
        })
        .collect();
    let layer = piece_roots.iter().flat_map(|h| h.0).collect();
    (piece_layer_root(&piece_roots, blocks_per_piece), layer)
}

fn hybrid_meta(v1_files: &[&[u8]], v2_files: &[&[u8]], include_layers: bool) -> TorrentMeta {
    use crate::bencode::{encode_to_vec, Value};
    let piece_len: u32 = 16 * 1024;
    let mut stream = Vec::new();
    let mut v1_entries = Vec::new();
    for (i, data) in v1_files.iter().enumerate() {
        v1_entries.push(Value::Dict(vec![
            (b"length".to_vec(), Value::Int(data.len() as i64)),
            (
                b"path".to_vec(),
                Value::List(vec![Value::Bytes(format!("f{i}").into_bytes())]),
            ),
        ]));
        stream.extend_from_slice(data);
        let rem = stream.len() % piece_len as usize;
        if i + 1 < v1_files.len() && rem != 0 {
            let pad = piece_len as usize - rem;
            v1_entries.push(Value::Dict(vec![
                (b"attr".to_vec(), Value::Bytes(b"p".to_vec())),
                (b"length".to_vec(), Value::Int(pad as i64)),
                (
                    b"path".to_vec(),
                    Value::List(vec![
                        Value::Bytes(b".pad".to_vec()),
                        Value::Bytes(pad.to_string().into_bytes()),
                    ]),
                ),
            ]));
            stream.resize(stream.len() + pad, 0);
        }
    }
    let v1_pieces: Vec<u8> = stream
        .chunks(piece_len as usize)
        .flat_map(|piece| sha1(piece).0)
        .collect();
    let mut tree = Vec::new();
    let mut layers = Vec::new();
    for (i, data) in v2_files.iter().enumerate() {
        let (root, layer) = v2_roots_for(data, piece_len);
        tree.push((
            format!("f{i}").into_bytes(),
            Value::Dict(vec![(
                Vec::new(),
                Value::Dict(vec![
                    (b"length".to_vec(), Value::Int(data.len() as i64)),
                    (b"pieces root".to_vec(), Value::Bytes(root.0.to_vec())),
                ]),
            )]),
        ));
        if !layer.is_empty() {
            layers.push((root.0.to_vec(), Value::Bytes(layer)));
        }
    }
    layers.sort_by(|a, b| a.0.cmp(&b.0));
    let info = Value::Dict(vec![
        (b"file tree".to_vec(), Value::Dict(tree)),
        (b"files".to_vec(), Value::List(v1_entries)),
        (b"meta version".to_vec(), Value::Int(2)),
        (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
        (b"piece length".to_vec(), Value::Int(piece_len as i64)),
        (b"pieces".to_vec(), Value::Bytes(v1_pieces)),
    ]);
    let mut top = vec![(b"info".to_vec(), info)];
    if include_layers {
        top.push((b"piece layers".to_vec(), Value::Dict(layers)));
    }
    parse_torrent(&encode_to_vec(&Value::Dict(top))).unwrap()
}

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u8).wrapping_mul(7).wrapping_add(seed))
        .collect()
}

#[test]
fn hybrid_pieces_that_pass_sha1_but_not_v2_are_a_hash_conflict() {
    let good = pattern(3 * 16 * 1024, 1);
    let other = pattern(3 * 16 * 1024, 2);
    let meta = hybrid_meta(&[&good], &[&other], true);
    let verifier = PieceVerifier::from_meta(&meta).unwrap();
    for (i, piece) in good.chunks(16 * 1024).enumerate() {
        assert_eq!(
            verifier.verify(i as u32, piece),
            Err(VerifyError::InconsistentHashes),
            "piece {i}"
        );
    }
    for (i, piece) in other.chunks(16 * 1024).enumerate() {
        assert_eq!(
            verifier.verify(i as u32, piece),
            Err(VerifyError::HashMismatch),
            "piece {i}"
        );
    }
}

#[test]
fn hybrid_pieces_that_match_both_hash_formats_verify() {
    let a = pattern(2 * 16 * 1024 + 5000, 3);
    let b = pattern(16 * 1024 + 100, 4);
    let meta = hybrid_meta(&[&a, &b], &[&a, &b], true);
    let verifier = PieceVerifier::from_meta(&meta).unwrap();
    let mut stream = a.clone();
    stream.resize(3 * 16 * 1024, 0);
    stream.extend_from_slice(&b);
    for (i, piece) in stream.chunks(16 * 1024).enumerate() {
        verifier.verify(i as u32, piece).unwrap();
    }
    let mut bad = stream[16 * 1024..2 * 16 * 1024].to_vec();
    bad[0] ^= 1;
    assert_eq!(verifier.verify(1, &bad), Err(VerifyError::HashMismatch));
}

#[test]
fn hybrid_serving_tables_share_the_verifiers_piece_hashes() {
    let a = pattern(3 * 16 * 1024, 6);
    let b = pattern(2 * 16 * 1024 + 7, 7);
    let meta = hybrid_meta(&[&a, &b], &[&a, &b], true);
    let verifier = PieceVerifier::from_meta(&meta).unwrap();
    let PieceVerifier::Hybrid { tables, .. } = &verifier else {
        panic!("expected a hybrid verifier");
    };
    let serving = verifier.serving_tables().expect("every layer is present");
    assert_eq!(serving.len(), tables.len());
    for (serving, own) in serving.iter().zip(tables.iter()) {
        let own = own.as_ref().unwrap();
        assert!(Arc::ptr_eq(
            &serving.piece_root_hashes,
            &own.piece_root_hashes
        ));
    }
}

#[test]
fn hybrid_with_a_missing_layer_serves_no_tables() {
    let a = pattern(3 * 16 * 1024, 8);
    let b = pattern(2 * 16 * 1024 + 7, 9);
    let mut meta = hybrid_meta(&[&a, &b], &[&a, &b], true);
    let first_root = meta.info_v2.as_ref().unwrap().files[0].pieces_root;
    assert!(meta.piece_layers.remove(&first_root).is_some());
    let verifier = PieceVerifier::from_meta(&meta).unwrap();
    assert!(matches!(verifier, PieceVerifier::Hybrid { .. }));
    assert!(verifier.serving_tables().is_none());
}

#[test]
fn hybrid_without_piece_layers_falls_back_to_sha1() {
    let data = pattern(3 * 16 * 1024, 5);
    let meta = hybrid_meta(&[&data], &[&data], false);
    let verifier = PieceVerifier::from_meta(&meta).unwrap();
    for (i, piece) in data.chunks(16 * 1024).enumerate() {
        verifier.verify(i as u32, piece).unwrap();
    }
    let mut bad = data[..16 * 1024].to_vec();
    bad[7] ^= 1;
    assert_eq!(verifier.verify(0, &bad), Err(VerifyError::HashMismatch));
}
