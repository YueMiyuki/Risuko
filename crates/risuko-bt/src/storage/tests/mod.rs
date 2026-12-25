use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::*;
use crate::core::metainfo::{TorrentMetaInfo, ValidatedTorrentMetaV1Info};

mod files;
mod flush;
mod handles;
mod parts;

// Each file is a path, a length and the letters of its `attr` field
fn torrent(piece_length: u32, files: &[(&str, u64, &str)]) -> ValidatedTorrentMetaV1Info {
    let total: u64 = files.iter().map(|f| f.1).sum();
    ValidatedTorrentMetaV1Info {
        name: "root".into(),
        piece_length,
        pieces: vec![0; 20 * total.div_ceil(u64::from(piece_length)) as usize].into(),
        private: false,
        files: files
            .iter()
            .map(|&(path, length, attr)| TorrentMetaInfo {
                path: path.split_terminator('/').map(String::from).collect(),
                length,
                padding: attr.contains('p'),
                executable: attr.contains('x'),
            })
            .collect(),
        single_file_mode: false,
    }
}

// `a.txt` of 10 bytes and `sub/b.bin` of 20 in one piece
fn two_files() -> ValidatedTorrentMetaV1Info {
    torrent(16 * 1024, &[("a.txt", 10, ""), ("sub/b.bin", 20, "")])
}

fn numbered_files(count: usize, length: u64) -> ValidatedTorrentMetaV1Info {
    let names: Vec<String> = (0..count).map(|i| format!("f{i}")).collect();
    let files: Vec<_> = names.iter().map(|n| (n.as_str(), length, "")).collect();
    torrent((count as u64 * length).max(16 * 1024) as u32, &files)
}

struct Scratch {
    _tmp: tempfile::TempDir,
    root: PathBuf,
}

fn scratch() -> Scratch {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("root");
    Scratch { _tmp: tmp, root }
}

async fn doubtful(storage: &FilesystemStorage, needed: &[u64]) -> Vec<usize> {
    let deadline = Instant::now() + Duration::from_secs(60);
    let settled = storage.settled_disk_state(needed.to_vec(), deadline).await;
    settled.unwrap().1
}

fn only(indices: &[usize]) -> HashSet<usize> {
    indices.iter().copied().collect()
}

fn is_dirty(storage: &FilesystemStorage) -> bool {
    storage.owner.is_dirty.load(Ordering::Relaxed)
}
