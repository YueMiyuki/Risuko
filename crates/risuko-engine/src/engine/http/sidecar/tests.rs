use std::fs;

use super::*;
use crate::engine::http::error::HttpError;
use crate::engine::http::probe::url_origin;

const LENGTH: u64 = 4 * PIECE_SIZE;

fn some(text: &str) -> Option<String> {
    Some(text.to_string())
}

fn validators(etag: Option<&str>, last_modified: Option<&str>, origin: Option<&str>) -> Validators {
    Validators {
        etag: etag.map(str::to_string),
        last_modified: last_modified.map(str::to_string),
        origin: origin.and_then(url_origin),
    }
}

fn plan(length: u64, piece_size: u64, written: &[(usize, u32)]) -> Plan {
    let plan = Plan::new(
        length,
        piece_size,
        &["http://a.test/f".to_string()],
        1,
        false,
    );
    for &(piece, bytes) in written {
        plan.restore(piece, bytes);
    }
    plan
}

fn part_of(length: u64) -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("f.part");
    fs::File::create(&part).unwrap().set_len(length).unwrap();
    (dir, part)
}

fn save(part: &Path, written: &[(usize, u32)], validators: &Validators) {
    ChunkMeta::capture(&plan(LENGTH, PIECE_SIZE, written), validators)
        .write(part)
        .unwrap();
}

fn saved(part: &Path, current: &Validators) -> Option<Vec<(u32, u32)>> {
    ChunkMeta::load(part, LENGTH, current)
        .map(|meta| meta.pieces.iter().map(|piece| (piece.i, piece.c)).collect())
}

#[test]
fn saved_progress_is_sparse_and_never_longer_than_the_part() {
    let (_dir, part) = part_of(PIECE_SIZE + PIECE_SIZE / 2);
    let tag = validators(Some("\"a\""), None, None);
    let full = PIECE_SIZE as u32;
    save(&part, &[(0, full), (1, full), (3, 10)], &tag);
    assert_eq!(
        saved(&part, &tag).unwrap(),
        [(0, full), (1, full / 2), (3, 0)]
    );
    assert!(!part.with_extension("part.chunks.tmp").exists());
    let (length, kept) = saved_file(&part).unwrap();
    assert_eq!((length, kept.etag), (LENGTH, some("\"a\"")));
    delete(&part);
    assert!(saved_file(&part).is_none());
}

#[test]
fn a_record_of_another_file_is_removed() {
    let (_dir, part) = part_of(LENGTH);
    let tag = validators(Some("\"a\""), None, None);
    let dated = validators(Some("W/\"a\""), Some("Wed, 21 Oct 2015"), None);
    for (kept, current) in [
        (&tag, validators(Some("\"b\""), None, None)),
        (&tag, validators(Some("W/\"a\""), None, None)),
        (
            &dated,
            validators(Some("\"a\""), Some("Wed, 21 Oct 2015"), None),
        ),
        (&dated, validators(None, Some("Thu, 22 Oct 2015"), None)),
    ] {
        save(&part, &[(0, 5)], kept);
        assert!(saved(&part, &current).is_none());
        assert!(!path(&part).exists());
    }
    save(&part, &[(0, 5)], &dated);
    assert!(saved(&part, &dated).is_some());
    assert!(ChunkMeta::load(&part, LENGTH + 1, &dated).is_none());

    fs::File::create(&part)
        .unwrap()
        .set_len(LENGTH + 1)
        .unwrap();
    save(&part, &[(0, 5)], &tag);
    assert!(saved(&part, &tag).is_none(), "the part is too long");
}

#[test]
fn a_record_without_validators_cannot_be_resumed() {
    let (_dir, part) = part_of(LENGTH);
    let weak = validators(Some("W/\"a\""), None, None);
    save(&part, &[(0, 5)], &weak);
    assert!(path(&part).exists());
    assert!(saved_file(&part).is_none());
    assert!(saved(&part, &weak).is_none());
}

#[test]
fn validators_from_another_mirror_do_not_discard_progress() {
    let (_dir, part) = part_of(LENGTH);
    assert_eq!(
        url_origin("HTTPS://A.Example:443/other"),
        url_origin("https://a.example/file.bin")
    );
    let first = validators(Some("\"a\""), None, Some("https://a.test/f"));
    let other = validators(Some("\"b\""), None, Some("https://b.test/f"));
    save(&part, &[(0, 5)], &first);
    let meta = ChunkMeta::load(&part, LENGTH, &other).expect("record");
    assert!(meta.was_saved_by_another_server(&other.origin));
    assert_eq!(meta.validators().etag, first.etag);

    let same_server = validators(Some("\"b\""), None, Some("https://a.test/f"));
    assert!(saved(&part, &same_server).is_none());
    save(&part, &[(0, 5)], &validators(Some("\"a\""), None, None));
    assert!(saved(&part, &other).is_none());
}

#[test]
fn a_record_keeps_its_piece_size() {
    let (_dir, part) = part_of(0);
    let tag = validators(Some("\"a\""), None, None);
    ChunkMeta::capture(&plan(8 * PIECE_SIZE, 4 * PIECE_SIZE, &[(0, 7)]), &tag)
        .write(&part)
        .unwrap();
    let meta = ChunkMeta::load(&part, 8 * PIECE_SIZE, &tag).expect("record");
    assert_eq!(u64::from(meta.piece_size), 4 * PIECE_SIZE);
}

#[test]
fn the_record_exists_before_the_part_is_preallocated() {
    let (_dir, part) = part_of(7);
    let file = fs::OpenOptions::new().write(true).open(&part).unwrap();
    let meta = ChunkMeta::capture(&plan(LENGTH, PIECE_SIZE, &[]), &Validators::default());
    let full = |file: &fs::File| {
        assert!(path(&part).exists());
        file.set_len(2 * PIECE_SIZE)?;
        Err(std::io::Error::other("disk full"))
    };
    assert!(preallocate(&file, &part, &meta, false, full).is_err());
    assert_eq!(fs::metadata(&part).unwrap().len(), 7);
    assert!(!path(&part).exists());

    meta.write(&part).unwrap();
    let full = |_: &fs::File| Err(std::io::Error::other("full"));
    assert!(preallocate(&file, &part, &meta, true, full).is_err());
    assert!(path(&part).exists(), "an older record stays");

    file.set_len(LENGTH + 1).unwrap();
    preallocate(&file, &part, &meta, true, |_| Ok(())).unwrap();
    assert_eq!(fs::metadata(&part).unwrap().len(), LENGTH);
}

#[test]
fn a_part_is_not_allocated_without_its_record() {
    let dir = tempfile::tempdir().unwrap();
    // Leaves no room for the longer name of the record
    let part = dir.path().join("a".repeat(250));
    let meta = ChunkMeta::capture(&plan(LENGTH, PIECE_SIZE, &[]), &Validators::default());
    for (on_disk, had_pieces, kept) in [(7, false, 7), (7, true, 0), (LENGTH, false, 0)] {
        let file = fs::File::create(&part).unwrap();
        file.set_len(on_disk).unwrap();
        let result = preallocate(&file, &part, &meta, had_pieces, |file| file.set_len(LENGTH));
        assert!(matches!(result, Err(HttpError::NoRecord(_))));
        assert_eq!(
            file.metadata().unwrap().len(),
            kept,
            "{on_disk} {had_pieces}"
        );
    }
}
