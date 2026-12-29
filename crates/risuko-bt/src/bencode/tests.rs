use super::*;

#[test]
fn decode_int() {
    assert_eq!(decode_all(b"i42e").unwrap(), Value::Int(42));
    assert_eq!(decode_all(b"i-7e").unwrap(), Value::Int(-7));
    assert_eq!(decode_all(b"i0e").unwrap(), Value::Int(0));
    assert!(decode_all(b"i-0e").is_err());
    assert!(decode_all(b"i01e").is_err());
    assert!(decode_all(b"ie").is_err());
}

#[test]
fn decode_bytes() {
    assert_eq!(
        decode_all(b"4:spam").unwrap(),
        Value::Bytes(b"spam".to_vec())
    );
    assert_eq!(decode_all(b"0:").unwrap(), Value::Bytes(vec![]));
    assert!(decode_all(b"5:abc").is_err());
}

#[test]
fn decode_list_and_dict() {
    let v = decode_all(b"l4:spami42ee").unwrap();
    assert_eq!(
        v,
        Value::List(vec![Value::Bytes(b"spam".to_vec()), Value::Int(42)])
    );
    let d = decode_all(b"d3:bar4:spam3:fooi42ee").unwrap();
    assert_eq!(
        d,
        Value::Dict(vec![
            (b"bar".to_vec(), Value::Bytes(b"spam".to_vec())),
            (b"foo".to_vec(), Value::Int(42)),
        ])
    );
}

#[test]
fn reject_duplicate_keys_accept_unsorted() {
    assert!(decode_all(b"d3:fooi1e3:fooi2ee").is_err());
    assert!(decode_all(b"d3:fooi1e3:bari2e3:fooi3ee").is_err());
    let v = decode_all(b"d3:fooi1e3:bari2ee").unwrap();
    assert_eq!(v.get(b"bar").and_then(Value::as_int), Some(2));
}

#[test]
fn external_decode_accepts_unsorted_and_duplicate_keys_first_wins() {
    let limits = DecodeLimits::new(128, 8, 32);
    let value = decode_all_external(b"d3:fooi1e3:bari2e3:fooi3ee", limits).unwrap();
    let items = value.as_dict().unwrap();

    assert_eq!(items.len(), 3);
    assert_eq!(value.get(b"foo").and_then(Value::as_int), Some(1));
}

#[test]
fn external_decode_allows_only_whitespace_tail() {
    let limits = DecodeLimits::new(128, 8, 32);

    assert_eq!(
        decode_all_external(b"i7e \t\n", limits).unwrap(),
        Value::Int(7)
    );
    assert!(matches!(
        decode_all_external(b"i7ejunk", limits),
        Err(Error::TrailingBytes)
    ));
}

#[test]
fn strict_decode_rejects_deep_nesting() {
    let deep = [b"l".repeat(100_000), b"e".repeat(100_000)].concat();
    assert!(matches!(decode_all(&deep), Err(Error::DepthLimit { .. })));
    let ok = [b"l".repeat(200), b"e".repeat(200)].concat();
    assert!(decode_all(&ok).is_ok());
}

#[test]
fn strict_decode_enforces_value_budget() {
    let over = [
        b"l".to_vec(),
        b"0:".repeat(MAX_STRICT_VALUES),
        b"e".to_vec(),
    ]
    .concat();
    assert!(matches!(
        decode_all(&over),
        Err(Error::ValueLimit {
            max: MAX_STRICT_VALUES
        })
    ));
    let large = [
        b"l".to_vec(),
        b"0:".repeat(MAX_STRICT_VALUES - 1),
        b"e".to_vec(),
    ]
    .concat();
    assert!(decode_all(&large).is_ok());
    let ok = [b"l".to_vec(), b"i0e".repeat(1_000), b"e".to_vec()].concat();
    assert!(decode_all(&ok).is_ok());
}

#[test]
fn external_decode_enforces_input_depth_and_value_limits() {
    assert!(matches!(
        decode_external(b"4:spam", DecodeLimits::new(5, 8, 8)),
        Err(Error::InputLimit { len: 6, max: 5 })
    ));
    assert!(matches!(
        decode_all_external(b"lli1eee", DecodeLimits::new(16, 1, 8)),
        Err(Error::DepthLimit { max: 1, .. })
    ));
    assert!(matches!(
        decode_all_external(b"li1ei2ee", DecodeLimits::new(16, 8, 2)),
        Err(Error::ValueLimit { max: 2 })
    ));
}

#[test]
fn external_decode_reports_consumed_header_before_binary_tail() {
    let limits = DecodeLimits::new(128, 8, 32);
    let decoded = decode_external(b"d1:ai1ee\0\xff", limits).unwrap();

    assert_eq!(decoded.span, 0..8);
    assert_eq!(decoded.value.get(b"a").and_then(Value::as_int), Some(1));
}

#[test]
fn encode_round_trip_sorts_dicts() {
    let v = Value::Dict(vec![
        (b"zeta".to_vec(), Value::Int(1)),
        (b"alpha".to_vec(), Value::Int(2)),
    ]);
    let encoded = encode_to_vec(&v);
    assert_eq!(encoded, b"d5:alphai2e4:zetai1ee");
    let round = decode_all(&encoded).unwrap();
    assert_eq!(
        round,
        Value::Dict(vec![
            (b"alpha".to_vec(), Value::Int(2)),
            (b"zeta".to_vec(), Value::Int(1)),
        ])
    );
}

#[test]
fn decode_records_spans() {
    let input = b"l4:spami42ee";
    let d = decode(input).unwrap();
    assert_eq!(d.span, 0..input.len());
}

#[test]
fn a_torrent_decodes_with_the_bytes_of_its_info_dict() {
    let input = b"d3:bar4:spam4:infod1:ai1e4:infoi2ee3:zzzi5ee";
    let (_, span) = decode_torrent(input).unwrap();
    assert_eq!(&input[span.unwrap()], b"d1:ai1e4:infoi2ee");
    assert_eq!(decode_torrent(b"de").unwrap().1, None);
}
