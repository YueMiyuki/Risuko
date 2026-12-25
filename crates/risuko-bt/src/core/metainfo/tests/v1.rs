use super::*;

#[test]
fn rejects_piece_count_mismatch_and_huge_counts() {
    let info = |len: i64, pl: i64, pieces: usize| {
        Value::Dict(vec![
            (b"length".to_vec(), Value::Int(len)),
            (b"name".to_vec(), Value::Bytes(b"x".to_vec())),
            (b"piece length".to_vec(), Value::Int(pl)),
            (b"pieces".to_vec(), Value::Bytes(vec![0u8; pieces])),
        ])
    };
    assert!(validate_info(&info(4_294_967_295, 1, 20)).is_err());
    assert!(validate_info(&info(100, 10, 20)).is_err());
    assert!(validate_info(&info(100, 10, 200)).is_ok());
    assert!(validate_info(&info(100, 10, 220)).is_err());
}

#[test]
fn parse_single_file() {
    let bytes = synth_single_file("hello.bin", 16 * 1024, 100_000);
    let meta = parse_torrent(&bytes).unwrap();
    assert_eq!(meta.info.name, "hello.bin");
    assert_eq!(meta.info.piece_length, 16 * 1024);
    assert_eq!(meta.info.files.len(), 1);
    assert_eq!(meta.info.files[0].length, 100_000);
    assert!(meta.info.single_file_mode);
    assert_eq!(meta.announce.as_deref(), Some("http://tracker/announce"));
    assert_ne!(meta.info_hash.to_hex(), "0".repeat(40));
    let pieces = meta.info.pieces.as_ptr();
    assert!(meta.info_bytes.as_ptr_range().contains(&pieces));
}

#[test]
fn parse_multi_file_rejects_unsafe_path() {
    let info = Value::Dict(vec![
        (
            b"files".to_vec(),
            Value::List(vec![Value::Dict(vec![
                (b"length".to_vec(), Value::Int(10)),
                (
                    b"path".to_vec(),
                    Value::List(vec![
                        Value::Bytes(b"..".to_vec()),
                        Value::Bytes(b"escape".to_vec()),
                    ]),
                ),
            ])]),
        ),
        (b"name".to_vec(), Value::Bytes(b"multi".to_vec())),
        (b"piece length".to_vec(), Value::Int(16 * 1024)),
        (b"pieces".to_vec(), Value::Bytes(vec![0; 20])),
    ]);
    let top = Value::Dict(vec![(b"info".to_vec(), info)]);
    let bytes = encode_to_vec(&top);
    assert!(matches!(parse_torrent(&bytes), Err(MetaError::BadInfo(_))));
}

#[test]
fn parse_bep5_list_bootstrap_nodes() {
    let info = Value::Dict(vec![
        (b"length".to_vec(), Value::Int(1)),
        (b"name".to_vec(), Value::Bytes(b"x".to_vec())),
        (b"piece length".to_vec(), Value::Int(1)),
        (b"pieces".to_vec(), Value::Bytes(vec![0u8; 20])),
    ]);
    let nodes = Value::List(vec![
        Value::List(vec![Value::Bytes(b"127.0.0.1".to_vec()), Value::Int(6881)]),
        Value::List(vec![
            Value::Bytes(b"2001:db8::1".to_vec()),
            Value::Int(6882),
        ]),
        Value::List(vec![Value::Bytes(b"8.8.8.8".to_vec()), Value::Int(6884)]),
        Value::List(vec![
            Value::Bytes(b"router.example.org".to_vec()),
            Value::Int(6883),
        ]),
    ]);
    let top = Value::Dict(vec![(b"info".to_vec(), info), (b"nodes".to_vec(), nodes)]);
    let bytes = encode_to_vec(&top);
    let meta = parse_torrent(&bytes).unwrap();
    assert!(meta.bootstrap_nodes.is_empty());
    assert_eq!(meta.bootstrap_hosts.len(), 2);
    assert!(meta
        .bootstrap_hosts
        .contains(&("8.8.8.8".to_string(), 6884)));
    assert!(meta
        .bootstrap_hosts
        .contains(&("router.example.org".to_string(), 6883)));
}

#[test]
fn empty_path_list_in_a_multi_file_torrent_is_rejected() {
    let bytes = v1_multi(&[(&[], 5, false), (&[b"a"], 5, false)]);
    assert!(matches!(
        parse_torrent(&bytes),
        Err(MetaError::BadInfo("file path empty"))
    ));
}

#[test]
fn padding_entry_without_a_path_is_accepted() {
    let pad = Value::Dict(vec![
        (b"attr".to_vec(), Value::Bytes(b"p".to_vec())),
        (b"length".to_vec(), Value::Int(16284)),
    ]);
    let real = |name: &[u8]| {
        Value::Dict(vec![
            (b"length".to_vec(), Value::Int(100)),
            (
                b"path".to_vec(),
                Value::List(vec![Value::Bytes(name.to_vec())]),
            ),
        ])
    };
    let bytes = v1_info_bytes(vec![real(b"a"), pad, real(b"b")], 16484);
    let meta = parse_torrent(&bytes).unwrap();
    let flags: Vec<bool> = meta.info.files.iter().map(|f| f.padding).collect();
    assert_eq!(flags, [false, true, false]);
    assert!(!meta.info.files[1].path.is_empty());
}

#[test]
fn padding_entry_with_an_empty_path_list_is_accepted() {
    let bytes = v1_multi(&[
        (&[b"a"], 100, false),
        (&[], 16284, true),
        (&[b"b"], 100, false),
    ]);
    let meta = parse_torrent(&bytes).unwrap();
    assert!(meta.info.files[1].padding);
    assert!(!meta.info.files[1].path.is_empty());
}

#[test]
fn bitcomet_padding_names_without_attr_are_padding() {
    let bytes = v1_multi(&[
        (&[b"a"], 100, false),
        (&[b"_____padding_file_0_pad"], 16284, false),
        (&[b"d", b"_____padding_file_1"], 10, false),
        (&[b"_____padding_file"], 10, false),
    ]);
    let meta = parse_torrent(&bytes).unwrap();
    let flags: Vec<bool> = meta.info.files.iter().map(|f| f.padding).collect();
    assert_eq!(flags, [false, true, true, false]);
}

#[test]
fn is_padding_entry_agrees_with_the_parsed_flags() {
    let entry = |attr: Option<&[u8]>, path: &[u8], utf8: Option<&[u8]>| {
        let mut dict = Vec::new();
        if let Some(attr) = attr {
            dict.push((b"attr".to_vec(), Value::Bytes(attr.to_vec())));
        }
        dict.push((b"length".to_vec(), Value::Int(10)));
        dict.push((
            b"path".to_vec(),
            Value::List(vec![Value::Bytes(path.to_vec())]),
        ));
        if let Some(utf8) = utf8 {
            dict.push((
                b"path.utf-8".to_vec(),
                Value::List(vec![Value::Bytes(utf8.to_vec())]),
            ));
        }
        Value::Dict(dict)
    };
    let entries = vec![
        entry(None, b"a", None),
        entry(Some(b"p"), b"a", None),
        entry(None, b"_____padding_file_0", None),
        entry(None, b"_____padding_file_1", Some(b"b")),
        entry(None, b"b", Some(b"_____padding_file_2")),
    ];
    let expected: Vec<bool> = entries.iter().map(is_padding_entry).collect();
    assert_eq!(expected, [false, true, true, false, true]);
    let bytes = v1_info_bytes(entries, 50);
    let meta = parse_torrent(&bytes).unwrap();
    let flags: Vec<bool> = meta.info.files.iter().map(|f| f.padding).collect();
    assert_eq!(flags, expected);
}

#[test]
fn the_executable_attribute_marks_only_regular_non_padding_files() {
    let entries = vec![
        attr_entry(None, b"plain"),
        attr_entry(Some(b"x"), b"exec"),
        attr_entry(Some(b"hx"), b"hidden-exec"),
        attr_entry(Some(b"xl"), b"link"),
        attr_entry(Some(b"px"), b"pad"),
        attr_entry(Some(b"h"), b"hidden"),
        attr_entry(Some(b"?"), b"unknown"),
    ];
    let meta = parse_torrent(&v1_info_bytes(entries, 70)).unwrap();
    let flags: Vec<bool> = meta.info.files.iter().map(|f| f.executable).collect();
    assert_eq!(flags, [false, true, true, false, false, false, false]);
}

#[test]
fn a_single_file_torrent_takes_its_attribute_from_the_info_dict() {
    let single = |attr: Option<&[u8]>| {
        let mut info = Vec::new();
        if let Some(attr) = attr {
            info.push((b"attr".to_vec(), Value::Bytes(attr.to_vec())));
        }
        info.push((b"length".to_vec(), Value::Int(10)));
        info.push((b"name".to_vec(), Value::Bytes(b"tool".to_vec())));
        info.push((b"piece length".to_vec(), Value::Int(16384)));
        info.push((b"pieces".to_vec(), Value::Bytes(vec![0u8; 20])));
        let top = Value::Dict(vec![(b"info".to_vec(), Value::Dict(info))]);
        parse_torrent(&encode_to_vec(&top)).unwrap()
    };
    assert!(single(Some(b"x")).info.files[0].executable);
    assert!(!single(Some(b"h")).info.files[0].executable);
    assert!(!single(None).info.files[0].executable);
}
