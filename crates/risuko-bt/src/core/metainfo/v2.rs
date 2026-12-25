use std::collections::{HashMap, HashSet};

use bytes::Bytes;

use super::super::hash::Id32;
use super::names::{dedupe_file_list, is_safe_component, numbered_name};
use super::v1::{
    check_meta_version, component_text, info_private, is_executable_entry, piece_length_of,
    torrent_name,
};
use super::{
    check_piece_count, MetaError, TorrentMetaInfo, TorrentMetaInfoV2, ValidatedTorrentMetaV1Info,
    ValidatedTorrentMetaV2Info, MAX_PIECES,
};
use crate::bencode::Value;

pub(super) fn has_v2(info: &Value) -> bool {
    info.get(b"meta version").and_then(Value::as_int) == Some(2) && info.get(b"file tree").is_some()
}

pub fn parse_info_v2_from_bytes(
    info_bytes: &[u8],
) -> Result<Option<ValidatedTorrentMetaV2Info>, MetaError> {
    let value = crate::bencode::decode_all(info_bytes)?;
    value.as_dict().ok_or(MetaError::BadInfo("info not dict"))?;
    check_meta_version(&value)?;
    match has_v2(&value) {
        true => Ok(Some(parse_v2(&value)?.info)),
        false => Ok(None),
    }
}

pub(super) struct ParsedV2 {
    pub(super) info: ValidatedTorrentMetaV2Info,
    // Every file in tree order under its own name, to compare with the v1 list of a hybrid
    listed: Vec<(Vec<String>, u64)>,
}

#[derive(Default)]
struct Tree {
    // The path to the node being read, under the names of the torrent and under unique ones
    listed_path: Vec<String>,
    path: Vec<String>,
    listed: Vec<(Vec<String>, u64)>,
    files: Vec<TorrentMetaInfoV2>,
    empty_files: Vec<Vec<String>>,
}

fn as_leaf(dict: &[(Vec<u8>, Value)]) -> Option<&Value> {
    match dict {
        [(key, leaf)] if key.is_empty() => Some(leaf),
        _ => None,
    }
}

impl Tree {
    fn walk(&mut self, node: &Value) -> Result<(), MetaError> {
        let dict = node
            .as_dict()
            .ok_or(MetaError::BadInfoV2("file tree node not dict"))?;
        if let Some(leaf) = as_leaf(dict) {
            return self.file(leaf);
        }
        let mut used = HashSet::<String>::with_capacity(dict.len());
        let mut suffixes = HashMap::<String, usize>::new();
        for (key, child) in dict {
            let listed = component_text(key);
            if !is_safe_component(&listed) {
                return Err(MetaError::BadInfoV2("file tree key unsafe"));
            }
            // Names that only differ in bytes that are not UTF-8 read the same
            let mut name = listed.clone();
            while used.contains(&name) {
                let next = suffixes.entry(listed.clone()).or_default();
                *next += 1;
                name = numbered_name(&listed, *next);
            }
            used.insert(name.clone());
            self.listed_path.push(listed);
            self.path.push(name);
            self.walk(child)?;
            self.listed_path.pop();
            self.path.pop();
        }
        Ok(())
    }

    fn file(&mut self, leaf: &Value) -> Result<(), MetaError> {
        leaf.as_dict()
            .ok_or(MetaError::BadInfoV2("file tree leaf payload not dict"))?;
        let length = leaf
            .get(b"length")
            .and_then(Value::as_int)
            .ok_or(MetaError::BadInfoV2("file tree leaf length missing"))?;
        let length = u64::try_from(length)
            .map_err(|_| MetaError::BadInfoV2("file tree leaf length negative"))?;
        let pieces_root = leaf
            .get(b"pieces root")
            .and_then(Value::as_bytes)
            .map(Id32::from_slice)
            .transpose()
            .map_err(|_| MetaError::BadInfoV2("pieces root not 32 bytes"))?;
        self.listed.push((self.listed_path.clone(), length));
        if length == 0 {
            self.empty_files.push(self.path.clone());
            return Ok(());
        }
        let pieces_root = pieces_root.ok_or(MetaError::BadInfoV2(
            "file tree leaf missing pieces root for non-empty file",
        ))?;
        self.files.push(TorrentMetaInfoV2 {
            path: self.path.clone(),
            length,
            pieces_root,
            executable: is_executable_entry(leaf),
        });
        Ok(())
    }
}

pub(super) fn parse_v2(value: &Value) -> Result<ParsedV2, MetaError> {
    if value.get(b"meta version").and_then(Value::as_int) != Some(2) {
        return Err(MetaError::BadInfoV2("unsupported meta version"));
    }
    let piece_length = piece_length_of(value).map_err(MetaError::BadInfoV2)?;
    if piece_length < 16 * 1024 || !piece_length.is_power_of_two() {
        return Err(MetaError::BadInfoV2(
            "piece length must be a power of two and >= 16 KiB",
        ));
    }
    let name = torrent_name(value).ok_or(MetaError::BadUtf8 { field: "v2 name" })?;
    if !is_safe_component(&name) {
        return Err(MetaError::BadInfoV2("v2 name unsafe"));
    }

    let root = value
        .get(b"file tree")
        .ok_or(MetaError::BadInfoV2("file tree missing"))?;
    if root.as_dict().and_then(as_leaf).is_some() {
        return Err(MetaError::BadInfoV2("file tree root is a file"));
    }
    let mut tree = Tree::default();
    tree.walk(root)?;
    if tree.files.is_empty() {
        return Err(MetaError::BadInfoV2("file tree has no files"));
    }
    let total = tree
        .files
        .iter()
        .try_fold(0u64, |total, f| total.checked_add(f.length))
        .ok_or(MetaError::BadInfoV2("total file length overflow"))?;
    check_piece_count(total, piece_length)?;
    let pieces: u64 = tree
        .files
        .iter()
        .map(|f| f.length.div_ceil(u64::from(piece_length)))
        .sum();
    if pieces > MAX_PIECES {
        return Err(MetaError::BadInfoV2("too many pieces"));
    }

    Ok(ParsedV2 {
        info: ValidatedTorrentMetaV2Info {
            name,
            piece_length,
            private: info_private(value),
            files: tree.files,
            empty_files: tree.empty_files,
        },
        listed: tree.listed,
    })
}

// Where each file of a v2 torrent starts: every file begins on a piece boundary
pub(crate) fn aligned_starts(lengths: impl Iterator<Item = u64>, piece_length: u32) -> Vec<u64> {
    let mut end = 0u64;
    lengths
        .map(|length| {
            let start = end.next_multiple_of(u64::from(piece_length.max(1)));
            end = start.saturating_add(length);
            start
        })
        .collect()
}

// Both lists of a hybrid must describe the same files at the same places
pub(super) fn check_hybrid_layout(
    v1: &ValidatedTorrentMetaV1Info,
    v2: &ParsedV2,
) -> Result<(), MetaError> {
    let piece_length = u64::from(v2.info.piece_length);
    let mut expected = v2.listed.iter();
    let mut v1_offset = 0u64;
    let mut v2_end = 0u64;
    for file in &v1.files {
        if !file.padding {
            let Some((path, length)) = expected.next() else {
                return Err(MetaError::HybridMismatch);
            };
            if file.path != *path || file.length != *length {
                return Err(MetaError::HybridMismatch);
            }
            if file.length > 0 {
                let start = v2_end.next_multiple_of(piece_length);
                if v1_offset != start {
                    return Err(MetaError::HybridMismatch);
                }
                v2_end = start + file.length;
            }
        }
        v1_offset += file.length;
    }
    let v1_pieces = v1_offset.div_ceil(u64::from(v1.piece_length));
    if expected.next().is_some() || v1_pieces != v2_end.div_ceil(piece_length) {
        return Err(MetaError::HybridMismatch);
    }
    Ok(())
}

// The v1 shaped view the rest of the client works with, padding put between the files
pub(super) fn facade_of(v2: &ValidatedTorrentMetaV2Info) -> ValidatedTorrentMetaV1Info {
    let single_file_mode = v2.empty_files.is_empty()
        && matches!(v2.files.as_slice(), [only] if only.path == [v2.name.as_str()]);
    let plain = |path: &[String], length, executable| TorrentMetaInfo {
        path: path.to_vec(),
        length,
        padding: false,
        executable,
    };

    let mut files = Vec::with_capacity(v2.files.len());
    let mut offset = 0u64;
    let starts = aligned_starts(v2.files.iter().map(|f| f.length), v2.piece_length);
    for (file, start) in v2.files.iter().zip(starts) {
        let pad = start - offset;
        if pad > 0 {
            files.push(TorrentMetaInfo {
                path: vec![".pad".into(), pad.to_string()],
                length: pad,
                padding: true,
                executable: false,
            });
        }
        files.push(plain(&file.path, file.length, file.executable));
        offset = start + file.length;
    }
    files.extend(v2.empty_files.iter().map(|path| plain(path, 0, false)));
    dedupe_file_list(&mut files);
    ValidatedTorrentMetaV1Info {
        name: v2.name.clone(),
        piece_length: v2.piece_length,
        pieces: Bytes::new(),
        private: v2.private,
        files,
        single_file_mode,
    }
}
