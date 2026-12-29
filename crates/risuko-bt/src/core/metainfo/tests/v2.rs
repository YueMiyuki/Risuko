use super::*;

#[test]
fn pure_v2_small_file_parses_without_layers() {
    let pieces_root = Id32([0x22u8; 32]);
    let file_leaf = Value::Dict(vec![(
        b"".to_vec(),
        Value::Dict(vec![
            (b"length".to_vec(), Value::Int(2048)),
            (
                b"pieces root".to_vec(),
                Value::Bytes(pieces_root.0.to_vec()),
            ),
        ]),
    )]);
    let info = Value::Dict(vec![
        (
            b"file tree".to_vec(),
            Value::Dict(vec![(b"a".to_vec(), file_leaf)]),
        ),
        (b"meta version".to_vec(), Value::Int(2)),
        (b"name".to_vec(), Value::Bytes(b"a".to_vec())),
        (b"piece length".to_vec(), Value::Int(16 * 1024)),
    ]);
    let top = Value::Dict(vec![(b"info".to_vec(), info)]);
    let bytes = encode_to_vec(&top);
    let meta = parse_torrent(&bytes).expect("pure-v2 .torrent should parse");
    assert_eq!(meta.meta_version, MetaVersion::V2);
    assert!(meta.info_v2.is_some());
    assert!(meta.info_hash_v2.is_some());
}

#[test]
fn pure_v2_large_file_without_layers_rejected() {
    let pieces_root = Id32([0x55u8; 32]);
    let file_leaf = Value::Dict(vec![(
        b"".to_vec(),
        Value::Dict(vec![
            (b"length".to_vec(), Value::Int(64 * 1024)),
            (
                b"pieces root".to_vec(),
                Value::Bytes(pieces_root.0.to_vec()),
            ),
        ]),
    )]);
    let info = Value::Dict(vec![
        (
            b"file tree".to_vec(),
            Value::Dict(vec![(b"a".to_vec(), file_leaf)]),
        ),
        (b"meta version".to_vec(), Value::Int(2)),
        (b"name".to_vec(), Value::Bytes(b"a".to_vec())),
        (b"piece length".to_vec(), Value::Int(16 * 1024)),
    ]);
    let top = Value::Dict(vec![(b"info".to_vec(), info)]);
    let bytes = encode_to_vec(&top);
    assert!(matches!(
        parse_torrent(&bytes),
        Err(MetaError::MissingPieceLayers)
    ));
}

#[test]
fn v2_rejects_non_power_of_two_piece_length() {
    let bad_piece_len: u32 = 24 * 1024;
    let pieces_root = Id32([0x33u8; 32]);
    let file_leaf = Value::Dict(vec![(
        b"".to_vec(),
        Value::Dict(vec![
            (b"length".to_vec(), Value::Int(bad_piece_len as i64)),
            (
                b"pieces root".to_vec(),
                Value::Bytes(pieces_root.0.to_vec()),
            ),
        ]),
    )]);
    let info = Value::Dict(vec![
        (
            b"file tree".to_vec(),
            Value::Dict(vec![(b"f".to_vec(), file_leaf)]),
        ),
        (b"length".to_vec(), Value::Int(bad_piece_len as i64)),
        (b"meta version".to_vec(), Value::Int(2)),
        (b"name".to_vec(), Value::Bytes(b"f".to_vec())),
        (b"piece length".to_vec(), Value::Int(bad_piece_len as i64)),
        (b"pieces".to_vec(), Value::Bytes(vec![0u8; 20])),
    ]);
    let top = Value::Dict(vec![
        (b"info".to_vec(), info),
        (b"piece layers".to_vec(), Value::Dict(vec![])),
    ]);
    let bytes = encode_to_vec(&top);
    let err = parse_torrent(&bytes).unwrap_err();
    assert!(matches!(err, MetaError::BadInfoV2(_)), "got {err:?}");
}

#[test]
fn announce_infohashes_dedup_pure_v2() {
    let v2 = Id32([0xccu8; 32]);
    let h = TorrentInfoHashes {
        v1: None,
        v2: Some(v2),
    };
    assert_eq!(h.announce_infohashes().len(), 1);
    assert_eq!(h.announce_infohashes()[0], v2.truncate_to_id20());

    let v1 = Id20([0x11u8; 20]);
    let h = TorrentInfoHashes {
        v1: Some(v1),
        v2: Some(v2),
    };
    let all = h.announce_infohashes();
    assert_eq!(all.len(), 2);
    assert_eq!(all[0], v1);
    assert_eq!(all[1], v2.truncate_to_id20());

    let h = TorrentInfoHashes {
        v1: Some(v1),
        v2: None,
    };
    assert_eq!(h.announce_infohashes(), vec![v1]);
}

#[test]
fn pure_v2_multi_file_aligns_each_file_to_a_piece_boundary() {
    use crate::core::merkle::{hash_block, PieceVerifier};
    const PIECE: usize = 16 * 1024;
    let a: Vec<u8> = (0..10 * 1024).map(|i| (i % 251) as u8).collect();
    let b: Vec<u8> = (0..5 * 1024).map(|i| (i % 241) as u8).collect();
    let leaf = |data: &[u8]| {
        Value::Dict(vec![(
            b"".to_vec(),
            Value::Dict(vec![
                (b"length".to_vec(), Value::Int(data.len() as i64)),
                (
                    b"pieces root".to_vec(),
                    Value::Bytes(hash_block(data).0.to_vec()),
                ),
            ]),
        )])
    };
    let info = Value::Dict(vec![
        (
            b"file tree".to_vec(),
            Value::Dict(vec![(b"a".to_vec(), leaf(&a)), (b"b".to_vec(), leaf(&b))]),
        ),
        (b"meta version".to_vec(), Value::Int(2)),
        (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
        (b"piece length".to_vec(), Value::Int(PIECE as i64)),
    ]);
    let top = Value::Dict(vec![(b"info".to_vec(), info)]);
    let meta = parse_torrent(&encode_to_vec(&top)).unwrap();

    let layout: Vec<(String, u64, bool)> = meta
        .info
        .files
        .iter()
        .map(|f| (f.path.join("/"), f.length, f.padding))
        .collect();
    assert_eq!(
        layout,
        [
            ("a".to_string(), a.len() as u64, false),
            (".pad/6144".to_string(), (PIECE - a.len()) as u64, true),
            ("b".to_string(), b.len() as u64, false),
        ]
    );
    assert_eq!(meta.info.piece_count(), 2);

    let verifier = PieceVerifier::from_meta(&meta).unwrap();
    let mut piece0 = a.clone();
    piece0.resize(PIECE, 0);
    verifier.verify(0, &piece0).unwrap();
    verifier.verify(1, &b).unwrap();
    assert!(verifier.verify(1, &piece0[..b.len()]).is_err());
}

#[test]
fn v2_piece_count_includes_alignment_padding() {
    let files: Vec<TorrentMetaInfoV2> = (0..1000)
        .map(|i| TorrentMetaInfoV2 {
            path: vec![i.to_string()],
            length: 1,
            pieces_root: Id32([1u8; 32]),
            executable: false,
        })
        .collect();
    let v2 = ValidatedTorrentMetaV2Info {
        name: "tiny".into(),
        piece_length: 16 * 1024,
        private: false,
        files,
        empty_files: Vec::new(),
    };
    let total_length: u64 = v2.files.iter().map(|f| f.length).sum();
    assert_eq!(total_length.div_ceil(v2.piece_length as u64), 1);
    assert_eq!(facade_of(&v2).piece_count(), 1000);
}

#[test]
fn pure_v2_keeps_empty_files_in_layout() {
    let data = vec![7u8; 2048];
    let leaf = Value::Dict(vec![(
        b"".to_vec(),
        Value::Dict(vec![
            (b"length".to_vec(), Value::Int(2048)),
            (
                b"pieces root".to_vec(),
                Value::Bytes(crate::core::merkle::hash_block(&data).0.to_vec()),
            ),
        ]),
    )]);
    let empty = Value::Dict(vec![(
        b"".to_vec(),
        Value::Dict(vec![(b"length".to_vec(), Value::Int(0))]),
    )]);
    let info = Value::Dict(vec![
        (
            b"file tree".to_vec(),
            Value::Dict(vec![(b"a".to_vec(), leaf), (b".keep".to_vec(), empty)]),
        ),
        (b"meta version".to_vec(), Value::Int(2)),
        (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
        (b"piece length".to_vec(), Value::Int(16 * 1024)),
    ]);
    let top = Value::Dict(vec![(b"info".to_vec(), info)]);
    let meta = parse_torrent(&encode_to_vec(&top)).unwrap();
    let layout: Vec<(String, u64)> = meta
        .info
        .files
        .iter()
        .map(|f| (f.path.join("/"), f.length))
        .collect();
    assert_eq!(layout, [("a".to_string(), 2048), (".keep".to_string(), 0)]);
    assert_eq!(meta.info_v2.unwrap().files.len(), 1);
}

#[test]
fn v2_file_tree_leaves_carry_the_executable_attribute() {
    let leaf = |attr: Option<&[u8]>| {
        let mut inner = Vec::new();
        if let Some(attr) = attr {
            inner.push((b"attr".to_vec(), Value::Bytes(attr.to_vec())));
        }
        inner.push((b"length".to_vec(), Value::Int(10)));
        inner.push((b"pieces root".to_vec(), Value::Bytes(vec![7u8; 32])));
        Value::Dict(vec![(b"".to_vec(), Value::Dict(inner))])
    };
    let bytes = v2_info_bytes(
        b"root",
        vec![
            (b"a", leaf(Some(b"x"))),
            (b"b", leaf(None)),
            (b"c", leaf(Some(b"xl"))),
        ],
    );
    let meta = parse_torrent(&bytes).unwrap();
    let v2: Vec<(String, bool)> = meta
        .info_v2
        .as_ref()
        .unwrap()
        .files
        .iter()
        .map(|f| (f.path.join("/"), f.executable))
        .collect();
    assert_eq!(
        v2,
        [
            ("a".to_string(), true),
            ("b".to_string(), false),
            ("c".to_string(), false)
        ]
    );
    let facade: Vec<(String, bool)> = meta
        .info
        .files
        .iter()
        .filter(|f| !f.padding)
        .map(|f| (f.path.join("/"), f.executable))
        .collect();
    assert_eq!(facade, v2);
}

#[test]
fn v2_file_tree_root_that_is_a_file_is_rejected() {
    let info = Value::Dict(vec![
        (b"file tree".to_vec(), v2_leaf(10)),
        (b"meta version".to_vec(), Value::Int(2)),
        (b"name".to_vec(), Value::Bytes(b"root".to_vec())),
        (b"piece length".to_vec(), Value::Int(16384)),
    ]);
    assert!(parse_v2(&info).is_err());
    let bytes = encode_to_vec(&Value::Dict(vec![(b"info".to_vec(), info)]));
    assert!(parse_torrent(&bytes).is_err());
}

#[test]
fn pure_v2_file_named_like_the_torrent_keeps_a_non_empty_path() {
    let bytes = v2_info_bytes(b"x", vec![(b"x", v2_leaf(10)), (b"y", v2_leaf(10))]);
    let meta = parse_torrent(&bytes).unwrap();
    let shown: Vec<String> = meta
        .info
        .iter_file_details()
        .filter(|d| !d.padding)
        .map(|d| d.filename)
        .collect();
    assert_eq!(shown, ["x", "y"]);
}

#[test]
fn pure_v2_empty_file_named_like_the_torrent_keeps_a_non_empty_path() {
    let empty = Value::Dict(vec![(
        b"".to_vec(),
        Value::Dict(vec![(b"length".to_vec(), Value::Int(0))]),
    )]);
    let bytes = v2_info_bytes(b"x", vec![(b"x", empty), (b"y", v2_leaf(10))]);
    let meta = parse_torrent(&bytes).unwrap();
    assert!(meta.info.files.iter().all(|f| !f.path.is_empty()));
}

#[test]
fn pure_v2_tree_keeps_a_top_folder_named_like_the_torrent() {
    let dir = Value::Dict(vec![
        (b"a".to_vec(), v2_leaf(10)),
        (b"b".to_vec(), v2_leaf(10)),
    ]);
    let bytes = v2_info_bytes(b"root", vec![(b"root", dir)]);
    let meta = parse_torrent(&bytes).unwrap();
    let shown: Vec<String> = meta
        .info
        .iter_file_details()
        .filter(|d| !d.padding)
        .map(|d| d.filename)
        .collect();
    assert_eq!(shown, ["root/a", "root/b"]);
}

#[test]
fn meta_version_above_two_is_reported_as_unsupported() {
    for with_pieces in [false, true] {
        let mut info = vec![
            (
                b"file tree".to_vec(),
                Value::Dict(vec![(b"a".to_vec(), v2_leaf(10))]),
            ),
            (b"length".to_vec(), Value::Int(10)),
            (b"meta version".to_vec(), Value::Int(3)),
            (b"name".to_vec(), Value::Bytes(b"a".to_vec())),
            (b"piece length".to_vec(), Value::Int(16384)),
        ];
        if with_pieces {
            info.push((b"pieces".to_vec(), Value::Bytes(vec![0u8; 20])));
        }
        let bytes = encode_to_vec(&Value::Dict(vec![(
            b"info".to_vec(),
            Value::Dict(info.clone()),
        )]));
        assert!(
            matches!(
                parse_torrent(&bytes),
                Err(MetaError::UnsupportedMetaVersion(3))
            ),
            "with_pieces={with_pieces}"
        );
        let info_bytes = encode_to_vec(&Value::Dict(info));
        assert!(matches!(
            parse_info_v2_from_bytes(&info_bytes),
            Err(MetaError::UnsupportedMetaVersion(3))
        ));
    }
}
