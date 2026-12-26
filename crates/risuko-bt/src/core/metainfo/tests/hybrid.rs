use super::*;

#[test]
fn parse_hybrid_torrent() {
    let bytes = synth_hybrid_single_file("hybrid.bin", 16 * 1024, 100_000);
    let meta = parse_torrent(&bytes).unwrap();
    assert_eq!(meta.meta_version, MetaVersion::Hybrid);
    assert!(meta.info_hash_v2.is_some());
    let v2 = meta.info_v2.as_ref().expect("v2 info present");
    assert_eq!(v2.name, "hybrid.bin");
    assert_eq!(v2.piece_length, 16 * 1024);
    assert_eq!(v2.files.len(), 1);
    assert_eq!(v2.files[0].length, 100_000);
    assert_eq!(v2.files[0].path, vec!["hybrid.bin"]);
    let layer = meta
        .piece_layers
        .get(&v2.files[0].pieces_root)
        .expect("piece layers entry present");
    assert_eq!(layer.len(), 7 * 32);
}

#[test]
fn parse_hybrid_torrent_small_file_no_layers() {
    let bytes = synth_hybrid_single_file("tiny.bin", 16 * 1024, 1024);
    let meta = parse_torrent(&bytes).unwrap();
    assert_eq!(meta.meta_version, MetaVersion::Hybrid);
    assert!(meta.piece_layers.is_empty());
}

#[test]
fn hybrid_with_different_v1_and_v2_files_is_rejected() {
    let v1 = v1_multi(&[(&[b"a"], 100, false)]);
    let bytes = hybrid_bytes(&v1, vec![(b"b", v2_leaf(200))]);
    assert!(matches!(
        parse_torrent(&bytes),
        Err(MetaError::HybridMismatch)
    ));
}

#[test]
fn hybrid_with_different_file_lengths_is_rejected() {
    let v1 = v1_multi(&[(&[b"a"], 100, false)]);
    let bytes = hybrid_bytes(&v1, vec![(b"a", v2_leaf(101))]);
    assert!(matches!(
        parse_torrent(&bytes),
        Err(MetaError::HybridMismatch)
    ));
}

#[test]
fn hybrid_with_extra_v2_file_is_rejected() {
    let v1 = v1_multi(&[(&[b"a"], 100, false)]);
    let bytes = hybrid_bytes(&v1, vec![(b"a", v2_leaf(100)), (b"b", v2_leaf(100))]);
    assert!(matches!(
        parse_torrent(&bytes),
        Err(MetaError::HybridMismatch)
    ));
}

#[test]
fn hybrid_with_reordered_v1_files_is_rejected() {
    let v1 = v1_multi(&[
        (&[b"b"], 100, false),
        (&[b".pad", b"16284"], 16284, true),
        (&[b"a"], 100, false),
    ]);
    let bytes = hybrid_bytes(&v1, vec![(b"a", v2_leaf(100)), (b"b", v2_leaf(100))]);
    assert!(matches!(
        parse_torrent(&bytes),
        Err(MetaError::HybridMismatch)
    ));
}

#[test]
fn hybrid_without_v1_padding_to_piece_boundaries_is_rejected() {
    let v1 = v1_multi(&[(&[b"a"], 100, false), (&[b"b"], 100, false)]);
    let bytes = hybrid_bytes(&v1, vec![(b"a", v2_leaf(100)), (b"b", v2_leaf(100))]);
    assert!(matches!(
        parse_torrent(&bytes),
        Err(MetaError::HybridMismatch)
    ));
}

#[test]
fn hybrid_with_wrong_pad_length_is_rejected() {
    let v1 = v1_multi(&[
        (&[b"a"], 100, false),
        (&[b".pad", b"16385"], 16385, true),
        (&[b"b"], 100, false),
    ]);
    let bytes = hybrid_bytes(&v1, vec![(b"a", v2_leaf(100)), (b"b", v2_leaf(100))]);
    assert!(matches!(
        parse_torrent(&bytes),
        Err(MetaError::HybridMismatch)
    ));
}

#[test]
fn hybrid_with_matching_padded_files_and_empty_file_is_accepted() {
    let v1 = v1_multi(&[
        (&[b"a"], 100, false),
        (&[b".pad", b"16284"], 16284, true),
        (&[b"b"], 100, false),
        (&[b"z"], 0, false),
    ]);
    let empty = Value::Dict(vec![(
        b"".to_vec(),
        Value::Dict(vec![(b"length".to_vec(), Value::Int(0))]),
    )]);
    let bytes = hybrid_bytes(
        &v1,
        vec![(b"a", v2_leaf(100)), (b"b", v2_leaf(100)), (b"z", empty)],
    );
    let meta = parse_torrent(&bytes).unwrap();
    assert!(matches!(meta.meta_version, MetaVersion::Hybrid));
}

#[test]
fn hybrid_with_nested_directories_in_both_views_is_accepted() {
    let v1 = v1_multi(&[
        (&[b"d", b"a"], 100, false),
        (&[b".pad", b"16284"], 16284, true),
        (&[b"d", b"b"], 100, false),
    ]);
    let dir = Value::Dict(vec![
        (b"a".to_vec(), v2_leaf(100)),
        (b"b".to_vec(), v2_leaf(100)),
    ]);
    let bytes = hybrid_bytes(&v1, vec![(b"d", dir)]);
    assert!(parse_torrent(&bytes).is_ok());
}

#[test]
fn hybrid_with_case_only_names_parses_on_every_platform() {
    let v1 = v1_multi(&[
        (&[b"A.txt"], 100, false),
        (&[b".pad", b"16284"], 16284, true),
        (&[b"a.txt"], 100, false),
    ]);
    let bytes = hybrid_bytes(
        &v1,
        vec![(b"A.txt", v2_leaf(100)), (b"a.txt", v2_leaf(100))],
    );
    assert!(parse_torrent(&bytes).is_ok());
}
