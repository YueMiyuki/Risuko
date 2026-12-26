use super::*;

#[test]
fn single_files_of_awkward_sizes_round_trip() {
    let block = BLOCK_SIZE as usize;
    let piece = PIECE as usize;
    for len in [
        1,
        block - 1,
        block,
        block + 1,
        piece,
        piece + 1,
        3 * piece + 5,
    ] {
        let tmp = tempfile::tempdir().unwrap();
        let file = tmp.path().join("payload.bin");
        std::fs::write(&file, pattern(len, 7)).unwrap();
        for version in VERSIONS {
            let created = create(&file, &opts(version));
            assert_eq!(created.name, "payload.bin");
            assert_eq!(created.total_length, len as u64);
            assert_eq!(created.file_count, 1);
            assert_every_piece_verifies(&created, &file, version);
        }
    }
}

#[test]
fn directories_round_trip_in_file_tree_order() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("album");
    let block = BLOCK_SIZE as usize;
    let piece = PIECE as usize;
    write_tree(
        &root,
        &[
            ("a-b", 10),
            ("a/b", block + 3),
            ("a/c/deep.bin", 2 * piece + 1),
            ("empty", 0),
            ("z.bin", piece),
            ("m/one", 1),
            ("m/exact", block),
        ],
    );
    for version in VERSIONS {
        let created = create(&root, &opts(version));
        assert_eq!(created.name, "album");
        assert_eq!(created.file_count, 7);
        assert_every_piece_verifies(&created, &root, version);
        let meta = parse_torrent(&created.bytes).unwrap();
        let paths: Vec<String> = meta
            .info
            .files
            .iter()
            .filter(|f| !f.padding)
            .map(|f| f.path.join("/"))
            .collect();
        let expected: &[&str] = if version == MetaVersion::V2 {
            &[
                "a/b",
                "a/c/deep.bin",
                "a-b",
                "m/exact",
                "m/one",
                "z.bin",
                "empty",
            ]
        } else {
            &[
                "a/b",
                "a/c/deep.bin",
                "a-b",
                "empty",
                "m/exact",
                "m/one",
                "z.bin",
            ]
        };
        assert_eq!(paths, expected, "{version:?}");
        if version == MetaVersion::V1 {
            assert!(meta.info.files.iter().all(|f| !f.padding));
        }
    }
}

#[test]
fn hybrid_pads_every_file_but_the_last_to_a_piece_boundary() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("set");
    write_tree(&root, &[("a", 100), ("b", 200), ("c", 300)]);
    let created = create(&root, &opts(MetaVersion::Hybrid));
    let meta = parse_torrent(&created.bytes).unwrap();
    let layout: Vec<(bool, u64)> = meta
        .info
        .files
        .iter()
        .map(|f| (f.padding, f.length))
        .collect();
    let pad = |len: u64| (true, PIECE as u64 - len);
    assert_eq!(
        layout,
        [(false, 100), pad(100), (false, 200), pad(200), (false, 300)]
    );
    let planned = plan(&root, &opts(MetaVersion::Hybrid)).unwrap();
    assert_eq!(planned.hybrid_padding(), 2 * PIECE as u64 - 300);
    assert_eq!(
        planned.hybrid_padding_with(2 * PIECE),
        4 * PIECE as u64 - 300
    );
}

#[test]
fn piece_layers_cover_only_files_longer_than_a_piece() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("layers");
    let piece = PIECE as usize;
    write_tree(&root, &[("big", 3 * piece), ("exact", piece), ("small", 5)]);
    let created = create(&root, &opts(MetaVersion::V2));
    let meta = parse_torrent(&created.bytes).unwrap();
    assert_eq!(meta.piece_layers.len(), 1);
    let big = &meta.info_v2.as_ref().unwrap().files[0];
    assert_eq!(big.path.last().map(String::as_str), Some("big"));
    assert_eq!(meta.piece_layers[&big.pieces_root].len(), 3 * 32);
}

#[test]
fn identical_files_share_one_piece_layer() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("twins");
    let data = pattern(3 * PIECE as usize, 1);
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("a.bin"), &data).unwrap();
    std::fs::write(root.join("b.bin"), &data).unwrap();
    for version in [MetaVersion::V2, MetaVersion::Hybrid] {
        let created = create(&root, &opts(version));
        assert_every_piece_verifies(&created, &root, version);
        assert_eq!(parse_torrent(&created.bytes).unwrap().piece_layers.len(), 1);
    }
}

#[test]
fn v2_keeps_a_top_folder_named_like_the_torrent() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Pack");
    write_tree(&root, &[("Pack/a.bin", 1000)]);
    let created = create(&root, &opts(MetaVersion::V2));
    assert_every_piece_verifies(&created, &root, MetaVersion::V2);
    let meta = parse_torrent(&created.bytes).unwrap();
    assert!(!meta.info.single_file_mode);
    assert_eq!(meta.info.files[0].path, ["Pack", "a.bin"]);
}

#[test]
fn v2_folder_holding_only_its_namesake_seeds_from_the_folder() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("Same");
    write_tree(&root, &[("Same", 1000)]);
    let file = root.join("Same");
    let created = create(&root, &opts(MetaVersion::V2));
    assert!(parse_torrent(&created.bytes).unwrap().info.single_file_mode);
    assert_eq!(
        created.seed_dir.join(&created.name),
        dunce::canonicalize(&file).unwrap()
    );
    assert_every_piece_verifies(&created, &file, MetaVersion::V2);
    for version in [MetaVersion::V1, MetaVersion::Hybrid] {
        let created = create(&root, &opts(version));
        assert!(!parse_torrent(&created.bytes).unwrap().info.single_file_mode);
        assert_eq!(created.seed_dir, dunce::canonicalize(tmp.path()).unwrap());
    }
}

#[test]
fn metadata_options_are_written() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("f.bin");
    std::fs::write(&file, pattern(1000, 1)).unwrap();
    let created = create(
        &file,
        &CreateOptions {
            trackers: vec![
                vec!["udp://t1.example:80/announce".into(), " ".into()],
                vec![],
                vec!["https://t2.example/announce".into()],
            ],
            web_seeds: vec!["https://cdn.example/f.bin".into()],
            comment: Some("hello".into()),
            source: Some("SRC".into()),
            private: true,
            ..opts(MetaVersion::Hybrid)
        },
    );
    let meta = parse_torrent(&created.bytes).unwrap();
    assert_eq!(
        meta.announce.as_deref(),
        Some("udp://t1.example:80/announce")
    );
    assert_eq!(
        meta.announce_list,
        [
            vec!["udp://t1.example:80/announce".to_string()],
            vec!["https://t2.example/announce".to_string()]
        ]
    );
    assert_eq!(meta.url_list, ["https://cdn.example/f.bin"]);
    assert_eq!(meta.comment.as_deref(), Some("hello"));
    assert_eq!(meta.creation_date, Some(1_700_000_000));
    assert!(meta.info.private);
    let info = crate::bencode::decode_all(&meta.info_bytes).unwrap();
    assert_eq!(info.get(b"source").and_then(Value::as_str), Some("SRC"));
    let magnet = crate::core::Magnet::parse(&created.magnet).unwrap();
    assert_eq!(magnet.info_hash_v1(), created.info_hash_v1);
    assert_eq!(magnet.info_hash_v2(), created.info_hash_v2);
    assert_eq!(magnet.display_name.as_deref(), Some("f.bin"));
    assert_eq!(magnet.trackers.len(), 2);
}

#[test]
fn the_same_input_gives_the_same_info_hash() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("same");
    write_tree(&root, &[("x", 70_000), ("y/z", 3)]);
    let a = create(&root, &opts(MetaVersion::Hybrid));
    let b = create(&root, &opts(MetaVersion::Hybrid));
    assert_eq!(a.bytes, b.bytes);
    let v1 = create(&root, &opts(MetaVersion::V1));
    assert_eq!(v1.info_hash_v2, None);
    assert_ne!(v1.info_hash_v1, a.info_hash_v1);
}

#[cfg(unix)]
#[test]
fn executable_files_carry_the_x_attribute() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("bin");
    write_tree(&root, &[("run.sh", 10), ("data", 10)]);
    std::fs::set_permissions(root.join("run.sh"), std::fs::Permissions::from_mode(0o755)).unwrap();
    for version in VERSIONS {
        let meta = parse_torrent(&create(&root, &opts(version)).bytes).unwrap();
        let exec: Vec<(String, bool)> = meta
            .info
            .files
            .iter()
            .filter(|f| !f.padding)
            .map(|f| (f.path.join("/"), f.executable))
            .collect();
        assert_eq!(
            exec,
            [("data".to_string(), false), ("run.sh".to_string(), true)],
            "{version:?}"
        );
    }
}

#[test]
fn hashing_threads_do_not_change_the_torrent() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().join("mixed");
    let piece = PIECE as usize;
    write_tree(
        &root,
        &[
            ("a", piece / 3),
            ("b/c", 2 * piece + 7),
            ("b/d", 1),
            ("e", 0),
            ("f", piece),
            ("g", 3 * piece - 1),
            ("h", piece / 2),
        ],
    );
    for version in VERSIONS {
        let made = |threads| {
            plan(&root, &opts(version))
                .unwrap()
                .create_on(threads, &opts(version), |_, _| {}, &AtomicBool::new(false))
                .unwrap()
        };
        let one = made(1);
        for threads in [2, 4] {
            assert_eq!(one.bytes, made(threads).bytes, "{version:?} {threads}");
        }
        assert_every_piece_verifies(&one, &root, version);
    }
}

#[test]
fn info_hashes_match_libtorrent() {
    let tmp = tempfile::tempdir().unwrap();
    let single = tmp.path().join("single.bin");
    std::fs::write(&single, pattern(100_003, 6)).unwrap();
    let album = tmp.path().join("album2");
    for (path, len, seed) in [
        ("a/b", 16_387, 1),
        ("a/c/deep.bin", 65_537, 2),
        ("m/exact", 16_384, 3),
        ("m/one", 1, 4),
        ("z.bin", 32_768, 5),
        ("m/empty", 0, 0),
    ] {
        let path = album.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, pattern(len, seed)).unwrap();
    }
    let hashes = |root: &Path, version| {
        let created = create(root, &opts(version));
        (
            created.info_hash_v1.map(|h| h.to_hex()),
            created.info_hash_v2.map(|h| h.to_hex()),
        )
    };
    let expect = |v1: Option<&str>, v2: &str| (v1.map(String::from), Some(v2.to_string()));
    assert_eq!(
        hashes(&single, MetaVersion::V2),
        expect(
            None,
            "9a5fb2b7d62a2109571c9cd445f5217a55b38a6fd7339f53d81c040fff49b80c"
        )
    );
    assert_eq!(
        hashes(&single, MetaVersion::Hybrid),
        expect(
            Some("de15f4e0d7d8eca1fdcb2f933985975a40789246"),
            "118b0f647d9344dc53495863899e7c950ccaf6892434a80f22ec1885761d20b6"
        )
    );
    assert_eq!(
        hashes(&album, MetaVersion::V2),
        expect(
            None,
            "f8ac6394dac28154c2431521e565e655fb8cfab4160d37a6518ad90fed210976"
        )
    );
    assert_eq!(
        hashes(&album, MetaVersion::Hybrid),
        expect(
            Some("3b78f378b81a089bb1a2d8c742b9bcc81fd194ff"),
            "b1c3c4c7083c5f818279c02d7f438dc572c81d9fc71d1b1d4e1739e0b6843532"
        )
    );
}
