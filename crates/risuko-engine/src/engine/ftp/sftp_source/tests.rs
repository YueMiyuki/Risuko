use serde_json::Map;

use super::*;
use crate::engine::ftp::parse_ftp_uri;

#[tokio::test]
async fn a_key_that_cannot_be_read_is_only_passed_over_for_a_password() {
    let uri = parse_ftp_uri("sftp://me@h/f").unwrap();
    let options = Map::new();
    let mut server = Server::new(&uri, &options).await.unwrap();
    server.private_key = Some("/no/such/key".into());
    let error = key_for(&server).await.err();
    assert!(
        matches!(&error, Some(Error::Fatal(m)) if m.starts_with("Failed to read SSH key")),
        "{error:?}"
    );
    server.password = Some("secret".into());
    let (key, key_error) = key_for(&server).await.unwrap();
    assert!(key.is_none() && key_error.is_some());
}
