mod names;
mod parse;
#[cfg(test)]
mod tests;
mod v1;
mod v2;

use std::net::SocketAddr;

use bytes::Bytes;

use super::hash::{Id20, Id32};

pub use names::{dedupe_paths, fs_component, legacy_fs_component, sanitize_windows_component};
pub(crate) use names::{is_parts_dir_name, is_safe_component};
pub use parse::parse_torrent;
pub(crate) use v1::info_private;
pub use v1::{entry_path_list, is_padding_entry, torrent_name};
pub(crate) use v2::aligned_starts;
pub use v2::parse_info_v2_from_bytes;

#[derive(Debug, thiserror::Error)]
pub enum MetaError {
    #[error("bencode: {0}")]
    Bencode(#[from] crate::bencode::Error),
    #[error("metainfo: missing `info` dict")]
    MissingInfo,
    #[error("metainfo: malformed info dict: {0}")]
    BadInfo(&'static str),
    #[error("metainfo: invalid UTF-8 in {field}")]
    BadUtf8 { field: &'static str },
    #[error("metainfo: torrent has zero length")]
    ZeroLength,
    #[error("metainfo: pieces field is not a multiple of 20 bytes")]
    BadPieces,
    #[error("metainfo: malformed v2 info dict: {0}")]
    BadInfoV2(&'static str),
    #[error("metainfo: missing required piece layers for one or more files")]
    MissingPieceLayers,
    #[error("metainfo: hybrid torrent v1 and v2 file lists describe different data")]
    HybridMismatch,
    #[error("metainfo: unsupported meta version {0}")]
    UnsupportedMetaVersion(i64),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MetaVersion {
    V1,
    V2,
    Hybrid,
}

impl MetaVersion {
    pub fn from_name(s: &str) -> Option<Self> {
        match s {
            "v1" => Some(Self::V1),
            "v2" => Some(Self::V2),
            "hybrid" => Some(Self::Hybrid),
            _ => None,
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::V1 => "v1",
            Self::V2 => "v2",
            Self::Hybrid => "hybrid",
        }
    }

    pub fn has_v1(&self) -> bool {
        matches!(self, Self::V1 | Self::Hybrid)
    }

    pub fn has_v2(&self) -> bool {
        matches!(self, Self::V2 | Self::Hybrid)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TorrentInfoHashes {
    pub v1: Option<Id20>,
    pub v2: Option<Id32>,
}

impl TorrentInfoHashes {
    pub fn announce_infohashes(&self) -> Vec<Id20> {
        let mut out: Vec<Id20> = self.v1.into_iter().collect();
        if let Some(v2) = self.v2.map(|v2| v2.truncate_to_id20()) {
            if !out.contains(&v2) {
                out.push(v2);
            }
        }
        out
    }
}

#[derive(Debug, Clone)]
pub struct TorrentMeta {
    pub info: ValidatedTorrentMetaV1Info,
    pub announce: Option<String>,
    pub announce_list: Vec<Vec<String>>,
    pub obfuscate_announce_list: Vec<Vec<String>>,
    pub url_list: Vec<String>,
    pub bootstrap_nodes: Vec<(Id20, SocketAddr)>,
    pub bootstrap_hosts: Vec<(String, u16)>,
    pub comment: Option<String>,
    pub creation_date: Option<i64>,
    pub info_hash: Id20,
    pub info_v2: Option<ValidatedTorrentMetaV2Info>,
    pub info_hash_v2: Option<Id32>,
    pub meta_version: MetaVersion,
    pub piece_layers: std::collections::BTreeMap<Id32, Vec<u8>>,
    pub info_bytes: Bytes,
}

impl TorrentMeta {
    pub fn info_hashes(&self) -> TorrentInfoHashes {
        TorrentInfoHashes {
            v1: self.meta_version.has_v1().then_some(self.info_hash),
            v2: self.info_hash_v2,
        }
    }

    pub fn announce_infohashes(&self) -> Vec<Id20> {
        self.info_hashes().announce_infohashes()
    }
}

#[derive(Debug, Clone)]
pub struct ValidatedTorrentMetaV1Info {
    pub name: String,
    pub piece_length: u32,
    pub pieces: Bytes,
    pub private: bool,
    pub files: Vec<TorrentMetaInfo>,
    pub single_file_mode: bool,
}

#[derive(Debug, Clone)]
pub struct TorrentMetaInfo {
    pub path: Vec<String>,
    pub length: u64,
    pub padding: bool,
    pub executable: bool,
}

#[derive(Debug, Clone)]
pub struct FileDetails {
    pub filename: String,
    pub len: u64,
    pub padding: bool,
}

impl ValidatedTorrentMetaV1Info {
    pub fn iter_file_details(&self) -> impl Iterator<Item = FileDetails> + '_ {
        self.files.iter().map(|f| FileDetails {
            filename: f.path.join("/"),
            len: f.length,
            padding: f.padding,
        })
    }

    pub fn selectable_file_indices(&self) -> Vec<usize> {
        (0..self.files.len())
            .filter(|&idx| !self.files[idx].padding)
            .collect()
    }

    pub fn piece_count(&self) -> u32 {
        if !self.pieces.is_empty() {
            return (self.pieces.len() / 20) as u32;
        }
        match self.piece_length {
            0 => 0,
            length => self.total_length().div_ceil(u64::from(length)) as u32,
        }
    }

    pub fn total_length(&self) -> u64 {
        self.files.iter().map(|f| f.length).sum()
    }
}

#[derive(Debug, Clone)]
pub struct TorrentMetaInfoV2 {
    pub path: Vec<String>,
    pub length: u64,
    pub pieces_root: Id32,
    pub executable: bool,
}

#[derive(Debug, Clone)]
pub struct ValidatedTorrentMetaV2Info {
    pub name: String,
    pub piece_length: u32,
    pub private: bool,
    pub files: Vec<TorrentMetaInfoV2>,
    pub empty_files: Vec<Vec<String>>,
}

pub(crate) const MAX_PIECES: u64 = 1 << 22;
const MAX_PIECE_LENGTH: u32 = 256 * 1024 * 1024;

fn check_piece_count(total_len: u64, piece_length: u32) -> Result<(), MetaError> {
    if piece_length > MAX_PIECE_LENGTH {
        return Err(MetaError::BadInfo("piece length too large"));
    }
    if total_len.div_ceil(u64::from(piece_length)) > MAX_PIECES {
        return Err(MetaError::BadInfo("too many pieces"));
    }
    Ok(())
}
