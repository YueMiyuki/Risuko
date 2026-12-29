use super::*;

#[test]
fn the_first_part_path_follows_the_name_or_the_remote_path() {
    assert_eq!(
        initial_part_path("/d", "", "ftp://h/pub/My%20File.iso"),
        Some(PathBuf::from("/d/My File.iso.part"))
    );
    assert_eq!(
        initial_part_path("/d", "named.iso", "sftp://h/pub/file.iso"),
        Some(PathBuf::from("/d/named.iso.part"))
    );
    assert_eq!(initial_part_path("/d", "", "http://h/file.iso"), None);
}

#[test]
fn links_give_their_protocol_login_and_path() {
    let parts = |uri: &str| {
        let uri = parse_ftp_uri(uri).unwrap();
        let login = (uri.user, uri.password);
        (uri.protocol, uri.host, uri.port, uri.path, login)
    };
    let owned = |text: &str| Some(text.to_string());
    assert_eq!(
        parts("FTP://example.com/pub/file.zip"),
        (
            FtpProtocol::Ftp,
            "example.com".into(),
            21,
            "/pub/file.zip".into(),
            (None, None)
        )
    );
    assert_eq!(
        parts("ftp://user:p%40ss@host:2121/dir/a%20b"),
        (
            FtpProtocol::Ftp,
            "host".into(),
            2121,
            "/dir/a b".into(),
            (owned("user"), owned("p@ss"))
        )
    );
    assert_eq!(
        parts("sftp://me@[2001:db8::1]"),
        (
            FtpProtocol::Sftp,
            "2001:db8::1".into(),
            22,
            "/".into(),
            (owned("me"), None)
        )
    );
    assert_eq!(parts("ftps://host/f").2, 990);
    assert!(parse_ftp_uri("http://host/file").is_err());
    assert!(!is_ftp_uri("magnet:?xt=urn:btih:abc"));
}
