use super::*;
use serde_json::json;

const HELLO_SHA256: &str = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";

fn integrity(options: Value) -> Integrity {
    Integrity::parse(options.as_object().unwrap()).unwrap()
}

#[tokio::test]
async fn a_mismatch_removes_the_file_and_a_match_keeps_it() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hello.bin");
    std::fs::write(&path, b"hello").unwrap();
    let never = CancellationToken::new();

    let right = integrity(json!({
        "checksum": format!("sha-256={HELLO_SHA256}"),
        "piece-checksums": format!("sha-256={HELLO_SHA256}"),
    }));
    right.verify(&path, &never).await.unwrap();

    let wrong = integrity(json!({ "piece-checksums": format!("md5={}", "0".repeat(32)) }));
    let error = wrong.verify(&path, &never).await.unwrap_err();

    assert!(
        error.to_string().contains("piece 0 checksum mismatch"),
        "{error}"
    );
    assert!(!path.exists());
}

#[tokio::test]
async fn a_cancelled_verification_keeps_the_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("hello.bin");
    std::fs::write(&path, b"hello").unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    let wrong = integrity(json!({ "checksum": format!("sha-256={}", "0".repeat(64)) }));

    let result = wrong.verify(&path, &cancel).await;

    assert_eq!(result, Err(HttpError::Cancelled));
    assert!(path.exists());
}
