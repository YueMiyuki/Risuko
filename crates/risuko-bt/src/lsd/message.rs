use std::net::SocketAddr;

use crate::core::Id20;

pub(super) struct Announce {
    pub(super) port: u16,
    pub(super) info_hashes: Vec<Id20>,
    pub(super) cookie: Option<String>,
}

pub(super) fn build(host: SocketAddr, port: u16, hashes: &[Id20], cookie: &str) -> String {
    let hashes: String = hashes
        .iter()
        .map(|hash| format!("Infohash: {}\r\n", hash.to_hex().to_ascii_uppercase()))
        .collect();
    format!(
        "BT-SEARCH * HTTP/1.1\r\nHost: {host}\r\nPort: {port}\r\n{hashes}cookie: {cookie}\r\n\r\n\r\n"
    )
}

pub(super) fn parse(datagram: &[u8]) -> Option<Announce> {
    let mut headers = [httparse::EMPTY_HEADER; 32];
    let mut request = httparse::Request::new(&mut headers);
    request.parse(datagram).ok()?;
    if request.method? != "BT-SEARCH" {
        return None;
    }
    let mut announce = Announce {
        port: 0,
        info_hashes: Vec::new(),
        cookie: None,
    };
    for header in request.headers.iter() {
        let value = std::str::from_utf8(header.value).unwrap_or("").trim();
        if header.name.eq_ignore_ascii_case("Port") {
            announce.port = value.parse().unwrap_or(announce.port);
        } else if header.name.eq_ignore_ascii_case("Infohash") {
            let hash = hex::decode(value).ok();
            let hash = hash.and_then(|bytes| Id20::from_slice(&bytes).ok());
            announce.info_hashes.extend(hash);
        } else if header.name.eq_ignore_ascii_case("cookie") {
            announce.cookie = Some(value.to_string());
        }
    }
    (announce.port != 0 && !announce.info_hashes.is_empty()).then_some(announce)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_built_announce_reads_back() {
        let hashes = [Id20([0x11; 20]), Id20([0xab; 20])];
        let host = "239.192.152.143:6771".parse().unwrap();
        let text = build(host, 51413, &hashes, "cafe");
        assert!(text.starts_with("BT-SEARCH * HTTP/1.1\r\nHost: 239.192.152.143:6771\r\n"));
        assert!(text.contains("Infohash: ABABABABABABABABABABABABABABABABABABABAB\r\n"));
        assert!(text.ends_with("cookie: cafe\r\n\r\n\r\n"));
        let announce = parse(text.as_bytes()).unwrap();
        assert_eq!(announce.port, 51413);
        assert_eq!(announce.info_hashes, hashes);
        assert_eq!(announce.cookie.as_deref(), Some("cafe"));
    }
}
