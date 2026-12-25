use super::conflict::taken_path;
use super::folders::{folder_keys, MAX_LOOKUPS_PER_ROOT};
use super::layout::{Layout, ListedFile, ListedTorrent};
use risuko_bt::core::MetaVersion;
use risuko_bt::create::{create_torrent, CreateOptions};
use risuko_bt::storage::parts_dir_for;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::Semaphore;

const PIECE: usize = 16 * 1024;

fn layout_in(
    root: &Path,
    files: &[(&str, &[u8])],
    version: MetaVersion,
    piece_length: usize,
) -> Layout {
    let dir = tempfile::tempdir().unwrap();
    let pack = dir.path().join("pack");
    std::fs::create_dir_all(&pack).unwrap();
    for (name, data) in files {
        std::fs::write(pack.join(name), data).unwrap();
    }
    let options = CreateOptions {
        version,
        piece_length: Some(piece_length as u32),
        ..Default::default()
    };
    let stop = std::sync::atomic::AtomicBool::new(false);
    let created = create_torrent(&pack, &options, |_, _| {}, &stop).unwrap();
    let meta = risuko_bt::parse_torrent(&created.bytes).unwrap();
    Layout::new(Arc::new(meta), root)
}

fn layout(files: &[(&str, &[u8])], version: MetaVersion, piece_length: usize) -> Layout {
    layout_in(Path::new("/pack"), files, version, piece_length)
}

fn index_of(layout: &Layout, name: &str) -> usize {
    let named = |&&index: &&usize| layout.file(index).path.ends_with(name);
    *layout.selectable.iter().find(named).unwrap()
}

fn may_match(a: &Layout, b: &Layout) -> bool {
    a.may_hold_the_same(index_of(a, "x.bin"), b, index_of(b, "x.bin"))
}

#[test]
fn files_of_one_size_differ_when_a_hash_of_both_does() {
    let same = vec![7u8; 40_000];
    let (mut start, mut end) = (same.clone(), same.clone());
    start[0] = 1;
    end[39_999] = 1;
    for version in [MetaVersion::V1, MetaVersion::V2, MetaVersion::Hybrid] {
        let own = layout(&[("x.bin", &same)], version, PIECE);
        for (data, piece_length, expected) in [
            (&same, PIECE, true),
            (&start, PIECE, false),
            (&end, PIECE, false),
            (&same, 2 * PIECE, true),
            (&start, 2 * PIECE, version == MetaVersion::V1),
            (&end, 2 * PIECE, false),
        ] {
            let other = layout(&[("x.bin", data)], version, piece_length);
            assert_eq!(
                may_match(&own, &other),
                expected,
                "{version:?} {piece_length}"
            );
            assert_eq!(may_match(&other, &own), expected);
        }
    }
}

#[test]
fn a_file_at_another_offset_is_compared_where_the_pieces_line_up() {
    let (same, mut changed) = (vec![7u8; 3 * PIECE], vec![7u8; 3 * PIECE]);
    changed[PIECE] = 1;
    let own = layout(&[("x.bin", &same)], MetaVersion::V1, PIECE);
    let before = vec![9u8; 2 * PIECE];
    for (data, before, expected) in [
        (&same, &before[..], true),
        (&changed, &before[..], false),
        (&changed, &before[..100], true),
    ] {
        let files = [("a.bin", before), ("x.bin", &data[..])];
        let other = layout(&files, MetaVersion::V1, PIECE);
        assert_eq!(may_match(&own, &other), expected);
        assert_eq!(may_match(&other, &own), expected);
    }
    let shorter = layout(&[("x.bin", &same[1..])], MetaVersion::V1, PIECE);
    assert!(!may_match(&own, &shorter));
}

#[test]
fn an_unselected_file_counts_while_it_shares_a_piece_and_has_no_part_file() {
    let dir = tempfile::tempdir().unwrap();
    let whole = vec![1u8; PIECE];
    let uneven = vec![1u8; PIECE + 1];
    for (first, has_part, expected) in [
        (&whole, false, &["a.bin"][..]),
        (&uneven, false, &["a.bin", "b.bin"]),
        (&uneven, true, &["a.bin"]),
    ] {
        let files = [("a.bin", &first[..]), ("b.bin", &whole), ("c.bin", &whole)];
        let layout = layout_in(dir.path(), &files, MetaVersion::V1, PIECE);
        let parts = parts_dir_for(dir.path(), &layout.meta.info_hash.to_hex());
        if has_part {
            std::fs::create_dir_all(&parts).unwrap();
            std::fs::write(parts.join(index_of(&layout, "b.bin").to_string()), b"").unwrap();
        }
        let selection = layout.select(std::iter::once(index_of(&layout, "a.bin")));
        let written: Vec<_> = (layout.selectable.iter())
            .filter(|&&index| layout.may_write(index, &selection, dir.path()))
            .map(|&index| layout.file(index).path.file_name().unwrap())
            .collect();
        assert_eq!(written, expected);
    }
}

#[tokio::test]
async fn a_folder_that_does_not_answer_is_compared_by_its_name() {
    static LOOKUPS: Semaphore = Semaphore::const_new(2);
    let folders = ["/dead/./a", "/linked"].map(PathBuf::from);
    let limit = Duration::from_millis(500);
    let keys = folder_keys(folders.into(), limit, &LOOKUPS, |folder| {
        if folder.starts_with("/dead") {
            std::thread::sleep(Duration::from_secs(2));
        }
        Path::new("/real").join(folder.file_name().unwrap())
    });
    let keys = keys.await;
    assert_eq!(keys[Path::new("/dead/./a")], Path::new("/dead/a"));
    assert_eq!(keys[Path::new("/linked")], Path::new("/real/linked"));
}

#[tokio::test]
async fn folders_that_do_not_answer_take_only_a_few_threads() {
    static LOOKUPS: Semaphore = Semaphore::const_new(3);
    static STARTED: AtomicUsize = AtomicUsize::new(0);
    let limit = Duration::from_millis(100);
    for _ in 0..2 {
        let folders = (0..20).map(|n| PathBuf::from(format!("/dead/./{n}")));
        let keys = folder_keys(folders.collect(), limit, &LOOKUPS, |folder| {
            STARTED.fetch_add(1, Ordering::Relaxed);
            std::thread::sleep(Duration::from_secs(2));
            folder.to_path_buf()
        });
        let keys = keys.await;
        assert_eq!(keys.len(), 20);
        assert_eq!(keys[Path::new("/dead/./7")], Path::new("/dead/7"));
    }
    tokio::time::sleep(limit).await;
    assert_eq!(STARTED.load(Ordering::Relaxed), 3);
}

#[test]
fn an_empty_file_does_not_replace_a_filled_one() {
    let dir = tempfile::tempdir().unwrap();
    let files: [(&str, &[u8]); 2] = [("x.bin", b""), ("y.bin", b"data")];
    let new = layout_in(dir.path(), &files, MetaVersion::V1, PIECE);
    let path = dir.path().join("x.bin");
    let folders = HashMap::from([(dir.path().to_path_buf(), dir.path().to_path_buf())]);
    let taken = |length: u64, finished: bool| {
        let listed = ListedTorrent {
            info_hash: "ab".repeat(20),
            finished,
            selected: HashSet::from([0]),
            files: vec![ListedFile {
                position: 0,
                path: path.clone(),
                length,
            }],
        };
        taken_path(&new, None, &[listed], &folders, |_| None)
    };
    assert_eq!(taken(10, false), Some(path.clone()));
    assert_eq!(taken(0, false), None);
    assert_eq!(taken(10, true), None);
    std::fs::write(&path, b"0123456789").unwrap();
    assert_eq!(taken(10, true), Some(path.clone()));
}

#[test]
fn missing_metadata_fails_closed_for_non_empty_and_unselected_files() {
    let dir = tempfile::tempdir().unwrap();
    let data = vec![5u8; PIECE];
    let files: [(&str, &[u8]); 2] = [("a.bin", &data), ("b.bin", &data)];
    let new = layout_in(dir.path(), &files, MetaVersion::V1, PIECE);
    let path_a = dir.path().join("a.bin");
    let path_b = dir.path().join("b.bin");
    let folders = HashMap::from([(dir.path().to_path_buf(), dir.path().to_path_buf())]);

    std::fs::write(&path_a, &data).unwrap();
    let finished_same_len = ListedTorrent {
        info_hash: "cd".repeat(20),
        finished: true,
        selected: HashSet::from([0]),
        files: vec![ListedFile {
            position: 0,
            path: path_a.clone(),
            length: PIECE as u64,
        }],
    };
    assert_eq!(
        taken_path(&new, None, &[finished_same_len], &folders, |_| None),
        Some(path_a.clone())
    );

    let unfinished_unselected = ListedTorrent {
        info_hash: "ef".repeat(20),
        finished: false,
        selected: HashSet::from([0]),
        files: vec![ListedFile {
            position: 1,
            path: path_b.clone(),
            length: PIECE as u64,
        }],
    };
    assert_eq!(
        taken_path(&new, None, &[unfinished_unselected], &folders, |_| None),
        Some(path_b)
    );
}

#[tokio::test]
async fn a_hung_share_cannot_exhaust_all_global_folder_lookup_permits() {
    static LOOKUPS: Semaphore = Semaphore::const_new(32);
    let hung = (0..20).map(|n| PathBuf::from(format!("/Volumes/hung/sub{n}")));
    let keys = folder_keys(
        hung.collect(),
        Duration::from_millis(80),
        &LOOKUPS,
        |folder| {
            std::thread::sleep(Duration::from_secs(2));
            folder.to_path_buf()
        },
    )
    .await;
    assert_eq!(keys.len(), 20);
    assert!(LOOKUPS.available_permits() >= 32 - MAX_LOOKUPS_PER_ROOT);

    let local = HashSet::from([PathBuf::from("/local/./ok")]);
    let fast = folder_keys(local, Duration::from_secs(1), &LOOKUPS, |folder| {
        Path::new("/real").join(folder.file_name().unwrap())
    })
    .await;
    assert_eq!(fast[Path::new("/local/./ok")], Path::new("/real/ok"));
}
