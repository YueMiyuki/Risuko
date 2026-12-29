use super::*;
use crate::bencode::Value;
use crate::core::merkle::{PieceVerifier, BLOCK_SIZE};

mod contents;
mod refusals;

const PIECE: u32 = 32 * 1024;

fn pattern(len: usize, seed: u8) -> Vec<u8> {
    (0..len)
        .map(|i| (i as u32).wrapping_mul(2_654_435_761).to_le_bytes()[1] ^ seed)
        .collect()
}

fn opts(version: MetaVersion) -> CreateOptions {
    CreateOptions {
        version,
        piece_length: Some(PIECE),
        creation_date: Some(1_700_000_000),
        ..Default::default()
    }
}

fn create(root: &Path, opts: &CreateOptions) -> CreatedTorrent {
    create_torrent(root, opts, |_, _| {}, &AtomicBool::new(false)).unwrap()
}

fn assert_every_piece_verifies(created: &CreatedTorrent, root: &Path, version: MetaVersion) {
    let meta = parse_torrent(&created.bytes).unwrap();
    assert_eq!(meta.meta_version, version);
    assert_eq!(meta.info.piece_length, created.piece_length);
    assert_eq!(meta.info_hashes().v1, created.info_hash_v1);
    assert_eq!(meta.info_hash_v2, created.info_hash_v2);
    let mut stream = Vec::new();
    for file in &meta.info.files {
        if file.padding {
            stream.resize(stream.len() + file.length as usize, 0);
        } else if meta.info.single_file_mode {
            stream.extend(std::fs::read(root).unwrap());
        } else {
            stream.extend(std::fs::read(root.join(file.path.join("/"))).unwrap());
        }
    }
    let verifier = PieceVerifier::from_meta(&meta).unwrap();
    if version == MetaVersion::Hybrid {
        assert!(matches!(verifier, PieceVerifier::Hybrid { .. }));
    }
    let pieces = stream.len().div_ceil(created.piece_length as usize);
    assert_eq!(pieces as u32, meta.info.piece_count());
    for (index, piece) in stream.chunks(created.piece_length as usize).enumerate() {
        verifier
            .verify(index as u32, piece)
            .unwrap_or_else(|e| panic!("{version:?} piece {index}: {e}"));
    }
    let mut corrupt = stream[..stream.len().min(created.piece_length as usize)].to_vec();
    corrupt[0] ^= 1;
    assert!(verifier.verify(0, &corrupt).is_err());
}

fn write_tree(root: &Path, files: &[(&str, usize)]) {
    for (i, (path, len)) in files.iter().enumerate() {
        let path = root.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, pattern(*len, i as u8)).unwrap();
    }
}

const VERSIONS: [MetaVersion; 3] = [MetaVersion::V1, MetaVersion::V2, MetaVersion::Hybrid];
