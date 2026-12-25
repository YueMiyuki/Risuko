use super::*;

#[tokio::test]
async fn a_cancelled_verification_keeps_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("f.part");
    fs::write(&path, b"abc").unwrap();
    let whole = Some(
        super::super::hasher::WholeChecksum::parse(&format!("sha-256={}", "0".repeat(64))).unwrap(),
    );
    let pieces = Some(
        super::super::hasher::PieceChecksums::parse(&format!("sha-256={}", "0".repeat(64)))
            .unwrap(),
    );
    let cancel = CancellationToken::new();
    cancel.cancel();

    for (pieces, whole) in [(&None, &whole), (&pieces, &None), (&pieces, &whole)] {
        let result = verify_output(&path, 3, pieces, whole, &cancel).await;
        assert_eq!(result, Err(VERIFY_CANCELLED.to_string()));
        assert!(path.exists());
    }
}

#[tokio::test]
async fn a_checksum_option_is_verified_and_a_mismatch_removes_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("file.bin");
    std::fs::write(&path, b"abc").unwrap();
    let mut options = Map::new();
    assert!(verify_checksum_option(&path, &options).await.is_ok());

    options.insert(
        "checksum".into(),
        Value::String(
            "sha-256=ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".into(),
        ),
    );
    assert!(verify_checksum_option(&path, &options).await.is_ok());
    assert!(path.exists());

    options.insert(
        "checksum".into(),
        Value::String(
            "sha-256=0000000000000000000000000000000000000000000000000000000000000000".into(),
        ),
    );
    assert!(verify_checksum_option(&path, &options).await.is_err());
    assert!(!path.exists());
}
