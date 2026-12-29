use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use risuko_bt::core::Id32;
use risuko_bt::storage::{parts_dir_for, FileInfo, FileSet};
use risuko_bt::TorrentMeta;

pub(super) struct ListedTorrent {
    pub(super) info_hash: String,
    pub(super) finished: bool,
    pub(super) selected: HashSet<usize>,
    pub(super) files: Vec<ListedFile>,
}

pub(super) struct ListedFile {
    pub(super) position: usize,
    pub(super) path: PathBuf,
    pub(super) length: u64,
}

pub(super) struct Selection {
    pub(super) files: HashSet<usize>,
    pub(super) pieces: HashSet<u64>,
}

pub(super) struct Layout {
    pub(super) meta: Arc<TorrentMeta>,
    pub(super) files: FileSet,
    pub(super) selectable: Vec<usize>,
    pub(super) roots: HashMap<Vec<String>, Id32>,
}

impl Layout {
    pub(super) fn new(meta: Arc<TorrentMeta>, root: &Path) -> Self {
        Self {
            files: FileSet::from_meta(&meta.info, root),
            selectable: meta.info.selectable_file_indices(),
            roots: meta
                .info_v2
                .iter()
                .flat_map(|v2| &v2.files)
                .map(|file| (file.path.clone(), file.pieces_root))
                .collect(),
            meta,
        }
    }

    pub(super) fn file(&self, index: usize) -> &FileInfo {
        &self.files.files()[index]
    }

    pub(super) fn outer_pieces(&self, index: usize) -> [u64; 2] {
        let piece = u64::from(self.meta.info.piece_length);
        let file = self.file(index);
        let last = file.offset + file.length.max(1) - 1;
        [file.offset / piece, last / piece]
    }

    pub(super) fn select(&self, files: impl Iterator<Item = usize>) -> Selection {
        let files: HashSet<usize> = files.collect();
        let filled = files.iter().filter(|&&index| self.file(index).length > 0);
        Selection {
            pieces: filled.flat_map(|&index| self.outer_pieces(index)).collect(),
            files,
        }
    }

    pub(super) fn may_write(&self, index: usize, selection: &Selection, root: &Path) -> bool {
        if selection.files.contains(&index) {
            return true;
        }
        let shares_a_piece = || {
            let pieces = self.outer_pieces(index);
            pieces.iter().any(|piece| selection.pieces.contains(piece))
        };
        // The end of a neighbour's piece stays in the part file once there is one
        let has_part = || {
            let parts = parts_dir_for(root, &self.meta.info_hash.to_hex());
            parts.join(index.to_string()).exists()
        };
        self.file(index).length > 0 && shares_a_piece() && !has_part()
    }

    pub(super) fn whole_piece(&self, file: &FileInfo, at: u64) -> Option<(u64, &[u8])> {
        let piece = u64::from(self.meta.info.piece_length);
        let start = file.offset + at;
        let len = piece.min(self.files.total_length() - start);
        if !start.is_multiple_of(piece) || at + len > file.length {
            return None;
        }
        let index = usize::try_from(start / piece).ok()?;
        let hash = self.meta.info.pieces.as_chunks::<20>().0.get(index)?;
        Some((len, hash))
    }

    pub(super) fn may_hold_the_same(&self, index: usize, other: &Self, other_index: usize) -> bool {
        let (mine, theirs) = (self.file(index), other.file(other_index));
        if mine.length != theirs.length {
            return false;
        }
        let root = |layout: &Self, index: usize| {
            let path = &layout.meta.info.files[index].path;
            layout.roots.get(path).copied()
        };
        if let (Some(mine), Some(theirs)) = (root(self, index), root(other, other_index)) {
            return mine == theirs;
        }
        let piece = u64::from(self.meta.info.piece_length);
        let first = mine.offset.next_multiple_of(piece) - mine.offset;
        (first..mine.length)
            .step_by(self.meta.info.piece_length as usize)
            .all(
                |at| match (self.whole_piece(mine, at), other.whole_piece(theirs, at)) {
                    (Some((len, hash)), Some((other_len, other_hash))) => {
                        len != other_len || hash == other_hash
                    }
                    _ => true,
                },
            )
    }
}
