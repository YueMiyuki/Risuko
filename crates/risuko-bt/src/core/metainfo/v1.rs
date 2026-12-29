use bytes::Bytes;

use super::names::is_safe_component;
use super::{check_piece_count, MetaError, TorrentMetaInfo, ValidatedTorrentMetaV1Info};
use crate::bencode::Value;

const BITCOMET_PADDING_PREFIX: &str = "_____padding_file_";

pub(super) fn component_text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).replace('\\', "_")
}

pub(super) fn get_str(value: &Value, key: &[u8]) -> Option<String> {
    value.get(key).and_then(|v| v.as_str().map(String::from))
}

pub fn torrent_name(value: &Value) -> Option<String> {
    let name = match value.get(b"name.utf-8").and_then(Value::as_str) {
        Some(name) => name.to_string(),
        None => String::from_utf8_lossy(value.get(b"name")?.as_bytes()?).into_owned(),
    };
    Some(name.replace('\\', "_"))
}

pub fn entry_path_list(entry: &Value) -> Option<&[Value]> {
    let path = entry.get(b"path").and_then(Value::as_list)?;
    Some(
        entry
            .get(b"path.utf-8")
            .and_then(Value::as_list)
            .filter(|l| l.len() == path.len() && l.iter().all(|c| c.as_str().is_some()))
            .unwrap_or(path),
    )
}

fn has_attr(entry: &Value, flag: u8) -> bool {
    entry
        .get(b"attr")
        .and_then(Value::as_bytes)
        .is_some_and(|attr| attr.contains(&flag))
}

pub fn is_padding_entry(entry: &Value) -> bool {
    has_attr(entry, b'p')
        || entry_path_list(entry)
            .and_then(|list| list.last())
            .and_then(Value::as_bytes)
            .is_some_and(|c| component_text(c).starts_with(BITCOMET_PADDING_PREFIX))
}

pub(super) fn is_executable_entry(entry: &Value) -> bool {
    has_attr(entry, b'x') && !has_attr(entry, b'l') && !has_attr(entry, b'p')
}

pub(super) fn check_meta_version(info: &Value) -> Result<(), MetaError> {
    match info.get(b"meta version").and_then(Value::as_int) {
        Some(version) if version > 2 => Err(MetaError::UnsupportedMetaVersion(version)),
        _ => Ok(()),
    }
}

pub(crate) fn info_private(info: &Value) -> bool {
    info.get(b"private")
        .and_then(Value::as_int)
        .is_some_and(|n| n != 0)
}

// `piece length` of either format, never zero
pub(super) fn piece_length_of(info: &Value) -> Result<u32, &'static str> {
    let length = info
        .get(b"piece length")
        .and_then(Value::as_int)
        .ok_or("piece length missing")?;
    u32::try_from(length)
        .ok()
        .filter(|length| *length > 0)
        .ok_or("piece length out of range")
}

fn file_entry(entry: &Value) -> Result<TorrentMetaInfo, MetaError> {
    entry
        .as_dict()
        .ok_or(MetaError::BadInfo("files entry not dict"))?;
    let length = entry
        .get(b"length")
        .and_then(Value::as_int)
        .ok_or(MetaError::BadInfo("file length missing"))?;
    let length = u64::try_from(length).map_err(|_| MetaError::BadInfo("file length negative"))?;
    let padding = is_padding_entry(entry);
    let components = match entry_path_list(entry) {
        Some(list) => list,
        None if padding => &[],
        None => return Err(MetaError::BadInfo("file path missing")),
    };
    let mut path = Vec::with_capacity(components.len());
    for component in components {
        let text = component
            .as_bytes()
            .map(component_text)
            .ok_or(MetaError::BadUtf8 { field: "file path" })?;
        if !is_safe_component(&text) {
            return Err(MetaError::BadInfo("file path component unsafe"));
        }
        path.push(text);
    }
    if path.is_empty() {
        if !padding {
            return Err(MetaError::BadInfo("file path empty"));
        }
        path = vec![".pad".into(), length.to_string()];
    }
    Ok(TorrentMetaInfo {
        path,
        length,
        padding,
        executable: !padding && is_executable_entry(entry),
    })
}

// The file list still has the names of the torrent, duplicates are numbered by the caller
pub(super) fn validate_info_v1(value: &Value) -> Result<ValidatedTorrentMetaV1Info, MetaError> {
    let piece_length = piece_length_of(value).map_err(MetaError::BadInfo)?;
    let pieces = value
        .get(b"pieces")
        .and_then(Value::as_bytes)
        .ok_or(MetaError::BadInfo("pieces missing"))?;
    if pieces.is_empty() || pieces.len() % 20 != 0 {
        return Err(MetaError::BadPieces);
    }
    let name = torrent_name(value).ok_or(MetaError::BadUtf8 { field: "name" })?;
    if !is_safe_component(&name) {
        return Err(MetaError::BadInfo("torrent name unsafe"));
    }

    let list = value.get(b"files").and_then(Value::as_list);
    let files = match list {
        Some(list) => list.iter().map(file_entry).collect::<Result<Vec<_>, _>>()?,
        None => {
            let length = value
                .get(b"length")
                .and_then(Value::as_int)
                .ok_or(MetaError::BadInfo("single-file length missing"))?;
            if length <= 0 {
                return Err(MetaError::ZeroLength);
            }
            vec![TorrentMetaInfo {
                path: vec![name.clone()],
                length: length as u64,
                padding: false,
                executable: is_executable_entry(value),
            }]
        }
    };

    let total = files
        .iter()
        .try_fold(0u64, |total, f| total.checked_add(f.length))
        .ok_or(MetaError::BadInfo("total file length overflow"))?;
    if total == 0 {
        return Err(MetaError::ZeroLength);
    }
    check_piece_count(total, piece_length)?;
    if pieces.len() as u64 != total.div_ceil(u64::from(piece_length)) * 20 {
        return Err(MetaError::BadPieces);
    }

    Ok(ValidatedTorrentMetaV1Info {
        name,
        piece_length,
        pieces: Bytes::copy_from_slice(pieces),
        private: info_private(value),
        files,
        single_file_mode: list.is_none(),
    })
}
