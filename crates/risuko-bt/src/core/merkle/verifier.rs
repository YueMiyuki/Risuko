use std::sync::Arc;

use super::super::hash::{sha1, Id20};
use super::super::metainfo::{aligned_starts, TorrentMeta, TorrentMetaInfoV2};
use super::{MerkleError, MerkleProofTable};

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum VerifyError {
    #[error("verify: piece hash mismatch")]
    HashMismatch,
    #[error("verify: piece index {0} out of range")]
    PieceOutOfRange(u32),
    #[error("verify: merkle: {0}")]
    Merkle(String),
    #[error("verify: the piece matches its v1 hash but not its v2 hash")]
    InconsistentHashes,
}

fn build_v2_table(
    meta: &TorrentMeta,
    piece_length: u32,
    file: &TorrentMetaInfoV2,
) -> Result<MerkleProofTable, MerkleError> {
    let layer = meta.piece_layers.get(&file.pieces_root);
    MerkleProofTable::from_layer_bytes(
        file.pieces_root,
        file.length,
        piece_length,
        layer.map_or(&[], Vec::as_slice),
    )
}

pub fn build_v2_tables(meta: &TorrentMeta) -> Option<Result<Vec<MerkleProofTable>, MerkleError>> {
    let v2 = meta.info_v2.as_ref()?;
    Some(
        v2.files
            .iter()
            .map(|file| build_v2_table(meta, v2.piece_length, file))
            .collect(),
    )
}

// Where the files of a v2 tree lie in the torrent
#[derive(Debug, Clone)]
pub struct FileStarts {
    offsets: Arc<[u64]>,
    piece_length: u32,
}

impl FileStarts {
    fn new(files: &[TorrentMetaInfoV2], piece_length: u32) -> Self {
        let lengths = files.iter().map(|f| f.length);
        Self {
            offsets: aligned_starts(lengths, piece_length).into(),
            piece_length,
        }
    }

    // The file a piece belongs to and its number inside that file
    fn locate(&self, piece_index: u32) -> Option<(usize, u32)> {
        let offset = u64::from(piece_index) * u64::from(self.piece_length);
        let file = self.offsets.partition_point(|start| *start <= offset);
        let file = file.checked_sub(1)?;
        let local = (offset - self.offsets[file]) / u64::from(self.piece_length);
        Some((file, local as u32))
    }
}

#[derive(Debug, Clone)]
pub enum PieceVerifier {
    V1Sha1 {
        pieces: Arc<Vec<u8>>,
    },
    Hybrid {
        pieces: Arc<Vec<u8>>,
        tables: Arc<Vec<Option<MerkleProofTable>>>,
        starts: FileStarts,
    },
    V2Merkle {
        tables: Arc<Vec<MerkleProofTable>>,
        starts: FileStarts,
    },
}

impl PieceVerifier {
    pub fn from_meta(meta: &TorrentMeta) -> Result<Self, MerkleError> {
        if meta.meta_version.has_v1() {
            let pieces = Arc::new(meta.info.pieces.clone());
            return Ok(Self::hybrid(meta, pieces.clone()).unwrap_or(Self::V1Sha1 { pieces }));
        }
        let v2 = meta
            .info_v2
            .as_ref()
            .ok_or(MerkleError::PieceOutOfRange(0))?;
        let tables = build_v2_tables(meta).transpose()?.unwrap_or_default();
        Ok(Self::V2Merkle {
            tables: Arc::new(tables),
            starts: FileStarts::new(&v2.files, v2.piece_length),
        })
    }

    fn hybrid(meta: &TorrentMeta, pieces: Arc<Vec<u8>>) -> Option<Self> {
        let v2 = meta.info_v2.as_ref()?;
        let tables: Vec<Option<MerkleProofTable>> = v2
            .files
            .iter()
            .map(|file| {
                build_v2_table(meta, v2.piece_length, file)
                    .map_err(|e| {
                        tracing::debug!(
                            "hybrid torrent: v2 hashes unusable for {:?}, checking SHA-1 only: {e}",
                            file.path
                        )
                    })
                    .ok()
            })
            .collect();
        if tables.iter().all(Option::is_none) {
            return None;
        }
        Some(Self::Hybrid {
            pieces,
            tables: Arc::new(tables),
            starts: FileStarts::new(&v2.files, v2.piece_length),
        })
    }

    pub(crate) fn serving_tables(&self) -> Option<Arc<Vec<MerkleProofTable>>> {
        match self {
            Self::V1Sha1 { .. } => None,
            Self::Hybrid { tables, .. } => tables
                .iter()
                .cloned()
                .collect::<Option<Vec<_>>>()
                .map(Arc::new),
            Self::V2Merkle { tables, .. } => Some(Arc::clone(tables)),
        }
    }

    pub(crate) fn rejects(&self, piece_index: u32, sha1: &Id20) -> bool {
        match self {
            Self::V1Sha1 { pieces } | Self::Hybrid { pieces, .. } => pieces
                .as_chunks::<20>()
                .0
                .get(piece_index as usize)
                .is_some_and(|expected| expected != sha1.as_bytes()),
            Self::V2Merkle { .. } => false,
        }
    }

    pub fn verify(&self, piece_index: u32, piece_bytes: &[u8]) -> Result<(), VerifyError> {
        match self {
            Self::V1Sha1 { pieces } => verify_sha1(pieces, piece_index, piece_bytes),
            Self::Hybrid {
                pieces,
                tables,
                starts,
            } => {
                verify_sha1(pieces, piece_index, piece_bytes)?;
                let Some((file, local)) = starts.locate(piece_index) else {
                    return Ok(());
                };
                match tables.get(file) {
                    Some(Some(table)) if local < table.piece_count => {
                        verify_in_table(table, local, piece_bytes)
                            .map_err(|_| VerifyError::InconsistentHashes)
                    }
                    _ => Ok(()),
                }
            }
            Self::V2Merkle { tables, starts } => {
                let out_of_range = VerifyError::PieceOutOfRange(piece_index);
                let Some((file, local)) = starts.locate(piece_index) else {
                    return Err(out_of_range);
                };
                match tables.get(file) {
                    Some(table) if local < table.piece_count => {
                        verify_in_table(table, local, piece_bytes)
                    }
                    _ => Err(out_of_range),
                }
            }
        }
    }
}

fn verify_sha1(pieces: &[u8], piece_index: u32, piece_bytes: &[u8]) -> Result<(), VerifyError> {
    let expected = pieces
        .as_chunks::<20>()
        .0
        .get(piece_index as usize)
        .ok_or(VerifyError::PieceOutOfRange(piece_index))?;
    match sha1(piece_bytes).as_bytes() == expected {
        true => Ok(()),
        false => Err(VerifyError::HashMismatch),
    }
}

// The last piece of a file is followed by padding, which the v2 hashes leave out
fn verify_in_table(
    table: &MerkleProofTable,
    local: u32,
    piece_bytes: &[u8],
) -> Result<(), VerifyError> {
    let own = table.piece_size(local).unwrap_or(0) as usize;
    let piece_bytes = piece_bytes.get(..own).unwrap_or(piece_bytes);
    table.verify_piece(local, piece_bytes).map_err(|e| match e {
        MerkleError::PieceOutOfRange(i) => VerifyError::PieceOutOfRange(i),
        MerkleError::RootMismatch => VerifyError::HashMismatch,
        other => VerifyError::Merkle(other.to_string()),
    })
}
