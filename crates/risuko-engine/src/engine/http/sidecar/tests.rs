use super::*;

#[test]
fn piece_meta_round_trip_is_sparse() {
    let dir = std::env::temp_dir().join(format!("risuko_piecemeta_{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let part = dir.join("file.bin.part");
    std::fs::write(&part, vec![0u8; (PIECE_SIZE * 3) as usize]).unwrap();

    let q = Arc::new(PieceQueue::new(PIECE_SIZE * 3));
    q.pieces[0]
        .completed
        .store(PIECE_SIZE as u32, Ordering::Relaxed);
    q.complete(0);
    q.pieces[1]
        .completed
        .store(PIECE_SIZE as u32 / 2, Ordering::Relaxed);

    let etag = Some("\"abc\"".to_string());
    save_piece_meta(&part, &q, PIECE_SIZE * 3, &etag, &None, &None);

    let loaded = load_piece_meta(&part, PIECE_SIZE * 3, &etag, &None, &None).expect("meta");
    assert_eq!(loaded.version, META_VERSION);
    assert_eq!(loaded.content_length, PIECE_SIZE * 3);
    assert_eq!(loaded.pieces.len(), 2);
    let p0 = loaded.pieces.iter().find(|p| p.i == 0).unwrap();
    let p1 = loaded.pieces.iter().find(|p| p.i == 1).unwrap();
    assert_eq!(p0.c, PIECE_SIZE as u32);
    assert_eq!(p1.c, PIECE_SIZE as u32 / 2);

    let other = Some("\"xyz\"".to_string());
    assert!(load_piece_meta(&part, PIECE_SIZE * 3, &other, &None, &None).is_none());

    save_piece_meta(&part, &q, PIECE_SIZE * 3, &etag, &None, &None);
    let weak = Some("W/\"abc\"".to_string());
    assert!(load_piece_meta(&part, PIECE_SIZE * 3, &weak, &None, &None).is_none());

    let lm = Some("Wed, 21 Oct 2015 07:28:00 GMT".to_string());
    save_piece_meta(&part, &q, PIECE_SIZE * 3, &None, &lm, &None);
    assert!(load_piece_meta(&part, PIECE_SIZE * 3, &etag, &lm, &None).is_none());

    delete_chunk_meta(&part);
    let _ = std::fs::remove_dir_all(&dir);
}

fn meta_fixture(
    name: &str,
    file_len: u64,
    content_length: u64,
) -> (tempfile::TempDir, PathBuf, Arc<PieceQueue>) {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join(format!("{name}.part"));
    let f = fs::File::create(&part).unwrap();
    f.set_len(file_len).unwrap();
    let q = Arc::new(PieceQueue::new(content_length));
    (dir, part, q)
}

#[test]
fn short_part_file_resumes_and_clamps_progress() {
    let (_dir, part, q) = meta_fixture("short", PIECE_SIZE + PIECE_SIZE / 2, PIECE_SIZE * 4);
    q.pieces[0]
        .completed
        .store(PIECE_SIZE as u32, Ordering::Relaxed);
    q.pieces[1]
        .completed
        .store(PIECE_SIZE as u32, Ordering::Relaxed);
    q.pieces[3].completed.store(10, Ordering::Relaxed);
    let etag = Some("\"abc\"".to_string());
    save_piece_meta(&part, &q, PIECE_SIZE * 4, &etag, &None, &None);

    let meta = load_piece_meta(&part, PIECE_SIZE * 4, &etag, &None, &None).expect("meta");
    let c_of = |i: u32| meta.pieces.iter().find(|p| p.i == i).map(|p| p.c);
    assert_eq!(c_of(0), Some(PIECE_SIZE as u32));
    assert_eq!(c_of(1), Some(PIECE_SIZE as u32 / 2));
    assert_eq!(c_of(3), None, "piece wholly past EOF restarts");
}

#[test]
fn a_progress_snapshot_is_not_affected_by_later_writes() {
    let (_dir, part, q) = meta_fixture("snapshot", PIECE_SIZE * 2, PIECE_SIZE * 2);
    q.pieces[0].completed.store(5, Ordering::Relaxed);
    let etag = Some("\"abc\"".to_string());
    let meta = snapshot_piece_meta(&q, PIECE_SIZE * 2, &etag, &None, &None);
    q.pieces[0]
        .completed
        .store(PIECE_SIZE as u32, Ordering::Relaxed);
    write_piece_meta(&part, &meta).unwrap();

    let loaded = load_piece_meta(&part, PIECE_SIZE * 2, &etag, &None, &None).expect("meta");
    assert_eq!(loaded.pieces.len(), 1);
    assert_eq!(loaded.pieces[0].i, 0);
    assert_eq!(loaded.pieces[0].c, 5);
}

#[test]
fn oversized_part_file_discards_sidecar() {
    let (_dir, part, q) = meta_fixture("big", PIECE_SIZE * 2 + 1, PIECE_SIZE * 2);
    let etag = Some("\"abc\"".to_string());
    q.pieces[0].completed.store(1, Ordering::Relaxed);
    save_piece_meta(&part, &q, PIECE_SIZE * 2, &etag, &None, &None);
    assert!(load_piece_meta(&part, PIECE_SIZE * 2, &etag, &None, &None).is_none());
}

#[test]
fn oversized_part_is_cut_back_to_the_content_length() {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("big.part");
    let f = fs::File::create(&part).unwrap();
    f.set_len(100).unwrap();
    truncate_oversized_part(&f, 40).unwrap();
    assert_eq!(fs::metadata(&part).unwrap().len(), 40);

    f.set_len(100).unwrap();
    truncate_oversized_part(&f, 200).unwrap();
    assert_eq!(fs::metadata(&part).unwrap().len(), 100);
}

#[test]
fn last_modified_resumes_without_strong_etag() {
    let (_dir, part, q) = meta_fixture("lm", PIECE_SIZE * 2, PIECE_SIZE * 2);
    q.pieces[0].completed.store(5, Ordering::Relaxed);
    let lm = Some("Wed, 21 Oct 2015 07:28:00 GMT".to_string());
    let weak = Some("W/\"x\"".to_string());
    save_piece_meta(&part, &q, PIECE_SIZE * 2, &weak, &lm, &None);
    assert!(load_piece_meta(&part, PIECE_SIZE * 2, &None, &lm, &None).is_some());

    let other = Some("Thu, 22 Oct 2015 07:28:00 GMT".to_string());
    save_piece_meta(&part, &q, PIECE_SIZE * 2, &weak, &lm, &None);
    assert!(load_piece_meta(&part, PIECE_SIZE * 2, &weak, &other, &None).is_none());

    delete_chunk_meta(&part);
    save_piece_meta(&part, &q, PIECE_SIZE * 2, &weak, &None, &None);
    assert!(chunk_meta_path(&part).exists());
    assert!(probe_from_sidecar(&part).is_none());
    assert!(load_piece_meta(&part, PIECE_SIZE * 2, &weak, &None, &None).is_none());
    assert!(!chunk_meta_path(&part).exists());
}

#[test]
fn validators_from_another_mirror_do_not_discard_progress() {
    let (_dir, part, q) = meta_fixture("origin", PIECE_SIZE * 2, PIECE_SIZE * 2);
    q.pieces[0].completed.store(5, Ordering::Relaxed);
    let etag_a = Some("\"a\"".to_string());
    let etag_b = Some("\"b\"".to_string());
    let origin_a = url_origin("https://a.example/file.bin");
    let origin_b = url_origin("https://b.example/file.bin");
    assert_eq!(url_origin("HTTPS://A.Example:443/other"), origin_a);
    assert_ne!(origin_a, origin_b);

    save_piece_meta(&part, &q, PIECE_SIZE * 2, &etag_a, &None, &origin_a);
    let meta = load_piece_meta(&part, PIECE_SIZE * 2, &etag_b, &None, &origin_b).expect("meta");
    assert_eq!(meta.pieces.len(), 1);
    assert_eq!(meta.etag, etag_a);
    assert_eq!(meta.origin, origin_a);

    assert!(load_piece_meta(&part, PIECE_SIZE * 2, &etag_b, &None, &origin_a).is_none());

    save_piece_meta(&part, &q, PIECE_SIZE * 2, &etag_a, &None, &None);
    assert!(load_piece_meta(&part, PIECE_SIZE * 2, &etag_b, &None, &origin_b).is_none());

    for current in [&origin_a, &origin_b] {
        save_piece_meta(&part, &q, PIECE_SIZE * 2, &etag_a, &None, &origin_a);
        assert!(load_piece_meta(&part, PIECE_SIZE * 3, &etag_a, &None, current).is_none());
    }
}

#[test]
fn piece_size_scales_with_file_and_resume_keeps_saved_size() {
    assert_eq!(choose_piece_size(100 * PIECE_SIZE, 16), PIECE_SIZE);
    assert_eq!(choose_piece_size(1024 * PIECE_SIZE, 16), 16 * PIECE_SIZE);
    assert_eq!(choose_piece_size(10_000 * PIECE_SIZE, 16), MAX_PIECE_SIZE);
    let (_dir, part, _) = meta_fixture("ps", 0, 8 * PIECE_SIZE);
    let q = PieceQueue::with_piece_size(8 * PIECE_SIZE, 4 * PIECE_SIZE);
    assert_eq!(q.pieces.len(), 2);
    q.pieces[0].completed.store(7, Ordering::Relaxed);
    let etag = Some("\"abc\"".to_string());
    save_piece_meta(&part, &q, 8 * PIECE_SIZE, &etag, &None, &None);
    let meta = load_piece_meta(&part, 8 * PIECE_SIZE, &etag, &None, &None).expect("meta");
    assert_eq!(u64::from(meta.piece_size), 4 * PIECE_SIZE);
}

#[test]
fn the_sidecar_exists_before_the_part_is_preallocated() {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("f.part");
    fs::write(&part, b"partial").unwrap();
    let file = fs::OpenOptions::new().write(true).open(&part).unwrap();
    let queue = PieceQueue::new(4 * PIECE_SIZE);
    let meta = snapshot_piece_meta(&queue, 4 * PIECE_SIZE, &None, &None, &None);

    let result = preallocate_part(&file, &part, &meta, false, |file| {
        assert!(chunk_meta_path(&part).exists());
        file.set_len(2 * PIECE_SIZE)?;
        Err(std::io::Error::other("disk full"))
    });

    assert!(result.is_err());
    assert_eq!(fs::read(&part).unwrap(), b"partial");
    assert!(!chunk_meta_path(&part).exists());

    write_piece_meta(&part, &meta).unwrap();
    let full = |_: &fs::File| Err(std::io::Error::other("full"));
    let _ = preallocate_part(&file, &part, &meta, true, full);
    assert!(chunk_meta_path(&part).exists(), "an older sidecar stays");
}

#[test]
fn a_part_is_not_allocated_without_its_record() {
    let dir = tempfile::tempdir().unwrap();
    // Leaves no room for the longer name of the record
    let part = dir.path().join("a".repeat(250));
    let queue = PieceQueue::new(4 * PIECE_SIZE);
    let meta = snapshot_piece_meta(&queue, 4 * PIECE_SIZE, &None, &None, &None);
    for (on_disk, pieced, kept) in [
        (7, false, 7),
        (7, true, 0),
        (4 * PIECE_SIZE, false, 0),
        (0, false, 0),
    ] {
        let file = fs::File::create(&part).unwrap();
        file.set_len(on_disk).unwrap();
        let result = preallocate_part(&file, &part, &meta, pieced, |file| {
            file.set_len(4 * PIECE_SIZE)
        });
        assert!(result.is_err());
        assert_eq!(file.metadata().unwrap().len(), kept, "{on_disk} {pieced}");
    }
}

#[test]
fn an_older_record_makes_up_for_one_that_cannot_be_written() {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("f.part");
    let file = fs::File::create(&part).unwrap();
    fs::create_dir(chunk_meta_path(&part)).unwrap();
    let queue = PieceQueue::new(4 * PIECE_SIZE);
    let etag = Some("\"a\"".to_string());
    let meta = snapshot_piece_meta(&queue, 4 * PIECE_SIZE, &etag, &None, &None);
    assert!(write_piece_meta(&part, &meta).is_err());
    let allocate = |file: &fs::File| file.set_len(4 * PIECE_SIZE);
    preallocate_part(&file, &part, &meta, true, allocate).unwrap();
    assert_eq!(file.metadata().unwrap().len(), 4 * PIECE_SIZE);
}

#[test]
fn chunk_meta_save_is_atomic_and_probe_from_sidecar_roundtrips() {
    let dir = tempfile::tempdir().unwrap();
    let part = dir.path().join("f.bin.part");
    fs::write(&part, vec![0u8; 10]).unwrap();
    let queue = PieceQueue::new(PIECE_SIZE * 2);
    queue.pieces[0].completed.store(5, Ordering::Relaxed);
    let etag = Some("\"abc\"".to_string());
    save_piece_meta(&part, &queue, PIECE_SIZE * 2, &etag, &None, &None);
    assert!(!dir.path().join("f.bin.part.chunks.tmp").exists());
    let probe = probe_from_sidecar(&part).expect("sidecar usable");
    assert_eq!(probe.content_length, PIECE_SIZE * 2);
    assert_eq!(probe.etag, etag);
    assert!(probe.range_supported);
    delete_chunk_meta(&part);
    assert!(probe_from_sidecar(&part).is_none());
}
