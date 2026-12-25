use super::*;

#[cfg(unix)]
#[test]
fn symlinks_junk_and_excluded_files_are_skipped() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("pack");
    write_tree(&root, &[("keep", 10), (".DS_Store", 4), ("out.torrent", 9)]);
    std::os::unix::fs::symlink(root.join("keep"), root.join("link")).unwrap();
    std::os::unix::fs::symlink(tmp.path(), root.join("loop")).unwrap();
    let created = create(
        &root,
        &CreateOptions {
            exclude: vec![root.join("out.torrent")],
            ..opts(MetaVersion::Hybrid)
        },
    );
    assert_eq!(created.file_count, 1);
    assert_eq!(created.total_length, 10);
}

#[test]
fn the_internal_parts_directory_is_left_out() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("pack");
    write_tree(
        &root,
        &[
            ("keep", 10),
            (".risuko-parts/0123456789abcdef/0", 20),
            ("sub/.risuko-parts/1/0", 30),
        ],
    );
    let created = create(&root, &opts(MetaVersion::Hybrid));
    assert_eq!(created.file_count, 1);
    assert_eq!(created.total_length, 10);
}

#[test]
fn empty_inputs_and_bad_piece_lengths_are_rejected() {
    let tmp = tempfile::tempdir().unwrap();
    let empty_dir = tmp.path().join("nothing");
    std::fs::create_dir(&empty_dir).unwrap();
    let cancel = AtomicBool::new(false);
    let err = |root: &Path, opts: &CreateOptions| {
        create_torrent(root, opts, |_, _| {}, &cancel).unwrap_err()
    };
    assert!(matches!(
        err(&empty_dir, &opts(MetaVersion::V1)),
        CreateError::Empty
    ));
    let zero = tmp.path().join("zero");
    std::fs::write(&zero, b"").unwrap();
    assert!(matches!(
        err(&zero, &opts(MetaVersion::V2)),
        CreateError::Empty
    ));
    let file = tmp.path().join("f");
    std::fs::write(&file, b"abc").unwrap();
    for bad in [0, 8 * 1024, 48 * 1024, 128 * 1024 * 1024] {
        let o = CreateOptions {
            piece_length: Some(bad),
            ..opts(MetaVersion::V1)
        };
        assert!(
            matches!(err(&file, &o), CreateError::BadPieceLength),
            "{bad}"
        );
    }
}

#[test]
fn cancelling_stops_hashing() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f");
    let total = 64 * PIECE as u64;
    std::fs::write(&file, pattern(total as usize, 0)).unwrap();
    let cancel = AtomicBool::new(false);
    let mut calls = Vec::new();
    let result = create_torrent(
        &file,
        &opts(MetaVersion::Hybrid),
        |done, total| {
            calls.push((done, total));
            if done >= PIECE as u64 {
                cancel.store(true, Ordering::Relaxed);
            }
        },
        &cancel,
    );
    assert!(matches!(result, Err(CreateError::Cancelled)));
    assert_eq!(calls[0], (0, total));
    assert!(calls.iter().all(|&(done, _)| done < total), "{calls:?}");
}

#[test]
fn auto_piece_length_stays_in_range() {
    assert_eq!(auto_piece_length(1), MIN_PIECE_LENGTH);
    assert_eq!(auto_piece_length(1500 * 256 * 1024), 256 * 1024);
    assert_eq!(auto_piece_length(1501 * 256 * 1024), 512 * 1024);
    assert_eq!(auto_piece_length(u64::MAX), AUTO_MAX_PIECE_LENGTH);
}

#[test]
fn a_piece_size_too_small_for_the_data_is_refused() {
    let gib64 = 64u64 * 1024 * 1024 * 1024;
    assert!(check_piece_count(MetaVersion::V1, MIN_PIECE_LENGTH, [gib64].into_iter()).is_ok());
    assert!(matches!(
        check_piece_count(MetaVersion::V1, MIN_PIECE_LENGTH, [gib64 + 1].into_iter()),
        Err(CreateError::TooManyPieces {
            pieces: 4_194_305,
            limit: MAX_PIECES
        })
    ));
    let two_pieces_each = || std::iter::repeat_n(MIN_PIECE_LENGTH as u64 + 1, 2_097_153);
    for version in [MetaVersion::V2, MetaVersion::Hybrid] {
        assert!(matches!(
            check_piece_count(version, MIN_PIECE_LENGTH, two_pieces_each()),
            Err(CreateError::TooManyPieces {
                pieces: 4_194_306,
                limit: MAX_PIECES
            })
        ));
        assert!(check_piece_count(version, 2 * MIN_PIECE_LENGTH, two_pieces_each()).is_ok());
    }
}

#[test]
fn more_files_than_pieces_is_refused_whatever_the_piece_size() {
    let many = || std::iter::repeat_n(1u64, 4_194_305).chain([0, 0]);
    for version in [MetaVersion::V2, MetaVersion::Hybrid] {
        for piece_length in [MIN_PIECE_LENGTH, MAX_PIECE_LENGTH] {
            let refused = check_piece_count(version, piece_length, many());
            assert!(
                matches!(
                    refused,
                    Err(CreateError::TooManyFiles {
                        files: 4_194_305,
                        limit: MAX_PIECES
                    })
                ),
                "{version:?} {piece_length}"
            );
            assert!(!refused.unwrap_err().to_string().contains("piece size"));
        }
    }
    assert!(check_piece_count(MetaVersion::V1, MIN_PIECE_LENGTH, many()).is_ok());
}

#[test]
fn the_piece_count_is_checked_for_the_version_being_created_not_when_planning() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("one.bin");
    std::fs::write(&root, b"x").unwrap();
    let mut planned = plan(&root, &CreateOptions::default()).unwrap();
    planned.piece_length = MIN_PIECE_LENGTH;
    planned.files[0].length = 64 * 1024 * 1024 * 1024 + 1;
    let made = planned.create(&opts(MetaVersion::V1), |_, _| {}, &AtomicBool::new(false));
    assert!(matches!(made, Err(CreateError::TooManyPieces { .. })));
}
