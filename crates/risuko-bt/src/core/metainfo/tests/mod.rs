use std::collections::HashSet;

use super::super::hash::Id32;
use super::names::{dedupe_file_list, disk_path_key, storage_ignores_case};
use super::v1::validate_info_v1;
use super::v2::{facade_of, parse_v2};
use super::*;
use crate::bencode::{encode_to_vec, Value};
use crate::storage::PARTS_DIR;

mod hybrid;
mod names;
mod v1;
mod v2;

fn validate_info(value: &Value) -> Result<ValidatedTorrentMetaV1Info, MetaError> {
    let mut info = validate_info_v1(value)?;
    dedupe_file_list(&mut info.files);
    Ok(info)
}

fn synth_single_file(name: &str, piece_len: u32, data_len: u64) -> Vec<u8> {
    let piece_count = data_len.div_ceil(piece_len as u64);
    let pieces = vec![0u8; (piece_count * 20) as usize];
    let info = Value::Dict(vec![
        (b"length".to_vec(), Value::Int(data_len as i64)),
        (b"name".to_vec(), Value::Bytes(name.as_bytes().to_vec())),
        (b"piece length".to_vec(), Value::Int(piece_len as i64)),
        (b"pieces".to_vec(), Value::Bytes(pieces)),
    ]);
    let top = Value::Dict(vec![
        (
            b"announce".to_vec(),
            Value::Bytes(b"http://tracker/announce".to_vec()),
        ),
        (b"info".to_vec(), info),
    ]);
    encode_to_vec(&top)
}

fn synth_hybrid_single_file(name: &str, piece_len: u32, data_len: u64) -> Vec<u8> {
    let piece_count = data_len.div_ceil(piece_len as u64);
    let v1_pieces = vec![0u8; (piece_count * 20) as usize];
    let pieces_root = Id32([0x11u8; 32]);
    let file_leaf = Value::Dict(vec![(
        b"".to_vec(),
        Value::Dict(vec![
            (b"length".to_vec(), Value::Int(data_len as i64)),
            (
                b"pieces root".to_vec(),
                Value::Bytes(pieces_root.0.to_vec()),
            ),
        ]),
    )]);
    let file_tree = Value::Dict(vec![(name.as_bytes().to_vec(), file_leaf)]);
    let info = Value::Dict(vec![
        (b"file tree".to_vec(), file_tree),
        (b"length".to_vec(), Value::Int(data_len as i64)),
        (b"meta version".to_vec(), Value::Int(2)),
        (b"name".to_vec(), Value::Bytes(name.as_bytes().to_vec())),
        (b"piece length".to_vec(), Value::Int(piece_len as i64)),
        (b"pieces".to_vec(), Value::Bytes(v1_pieces)),
    ]);
    let layers = if piece_count > 1 {
        let bytes = vec![0u8; (piece_count * 32) as usize];
        Value::Dict(vec![(pieces_root.0.to_vec(), Value::Bytes(bytes))])
    } else {
        Value::Dict(vec![])
    };
    let top = Value::Dict(vec![
        (b"info".to_vec(), info),
        (b"piece layers".to_vec(), layers),
    ]);
    encode_to_vec(&top)
}

fn names(files: &[TorrentMetaInfo]) -> Vec<String> {
    files.iter().map(|f| f.path.join("/")).collect()
}

fn v1_info_bytes(files: Vec<Value>, total: u64) -> Vec<u8> {
    let pieces = vec![0u8; (total.div_ceil(16384) * 20) as usize];
    let info = Value::Dict(vec![
        (b"files".to_vec(), Value::List(files)),
        (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
        (b"piece length".to_vec(), Value::Int(16384)),
        (b"pieces".to_vec(), Value::Bytes(pieces)),
    ]);
    encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]))
}

fn v1_multi(entries: &[(&[&[u8]], u64, bool)]) -> Vec<u8> {
    let total: u64 = entries.iter().map(|e| e.1).sum();
    let files = entries
        .iter()
        .map(|(path, len, pad)| {
            let mut d = vec![
                (b"length".to_vec(), Value::Int(*len as i64)),
                (
                    b"path".to_vec(),
                    Value::List(path.iter().map(|c| Value::Bytes(c.to_vec())).collect()),
                ),
            ];
            if *pad {
                d.insert(0, (b"attr".to_vec(), Value::Bytes(b"p".to_vec())));
            }
            Value::Dict(d)
        })
        .collect();
    v1_info_bytes(files, total)
}

fn v2_leaf(len: i64) -> Value {
    Value::Dict(vec![(
        b"".to_vec(),
        Value::Dict(vec![
            (b"length".to_vec(), Value::Int(len)),
            (b"pieces root".to_vec(), Value::Bytes(vec![7u8; 32])),
        ]),
    )])
}

fn hybrid_bytes(v1: &[u8], tree: Vec<(&[u8], Value)>) -> Vec<u8> {
    let top = crate::bencode::decode_all(v1).unwrap();
    let info = top.get(b"info").unwrap();
    let mut dict = info.as_dict().unwrap().to_vec();
    dict.push((b"meta version".to_vec(), Value::Int(2)));
    let mut tree: Vec<(Vec<u8>, Value)> = tree.into_iter().map(|(k, v)| (k.to_vec(), v)).collect();
    tree.sort_by(|a, b| a.0.cmp(&b.0));
    dict.push((b"file tree".to_vec(), Value::Dict(tree)));
    dict.sort_by(|a, b| a.0.cmp(&b.0));
    let outer = Value::Dict(vec![(b"info".to_vec(), Value::Dict(dict))]);
    encode_to_vec(&outer)
}

fn attr_entry(attr: Option<&[u8]>, name: &[u8]) -> Value {
    let mut dict = Vec::new();
    if let Some(attr) = attr {
        dict.push((b"attr".to_vec(), Value::Bytes(attr.to_vec())));
    }
    dict.push((b"length".to_vec(), Value::Int(10)));
    dict.push((
        b"path".to_vec(),
        Value::List(vec![Value::Bytes(name.to_vec())]),
    ));
    Value::Dict(dict)
}

fn v2_info_bytes(name: &[u8], tree: Vec<(&[u8], Value)>) -> Vec<u8> {
    let mut tree: Vec<(Vec<u8>, Value)> = tree.into_iter().map(|(k, v)| (k.to_vec(), v)).collect();
    tree.sort_by(|a, b| a.0.cmp(&b.0));
    let info = Value::Dict(vec![
        (b"file tree".to_vec(), Value::Dict(tree)),
        (b"meta version".to_vec(), Value::Int(2)),
        (b"name".to_vec(), Value::Bytes(name.to_vec())),
        (b"piece length".to_vec(), Value::Int(16384)),
    ]);
    encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]))
}
