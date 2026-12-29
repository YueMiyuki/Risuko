use std::net::IpAddr;

use data_encoding::BASE32_NOPAD;

pub(crate) const DEFAULT_PORT: u16 = 6346;
const MAX_LINK_SOURCES: usize = 16;
const N2R_PATH: &str = "/uri-res/N2R";

pub(crate) struct UrnLink {
    pub host: String,
    pub port: u16,
    pub urn: Option<String>,
    pub file_name: String,
    pub file_size: u64,
    // Empty when the link names no path of its own
    pub path: String,
    pub extra_sources: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SourceAddr {
    pub host: String,
    pub port: u16,
    pub target: String,
}

impl SourceAddr {
    pub(crate) fn n2r(host: String, port: u16, urn: &str) -> Self {
        Self {
            host,
            port,
            target: format!("{N2R_PATH}?{urn}"),
        }
    }

    pub(crate) fn wire_safe(&self) -> bool {
        wire_safe(&self.host) && wire_safe(&self.target)
    }
}

impl UrnLink {
    pub(crate) fn sources(&self, urn: &str) -> Vec<SourceAddr> {
        let path = match self.path.as_str() {
            "" => N2R_PATH,
            path => path,
        };
        let primary = SourceAddr {
            host: self.host.clone(),
            port: self.port,
            target: format!("{path}?{urn}"),
        };
        let mut sources = vec![primary];
        for value in self.extra_sources.iter().take(MAX_LINK_SOURCES) {
            if let Some(source) = link_source(value, urn) {
                if !sources.contains(&source) {
                    sources.push(source);
                }
            }
        }
        sources
    }
}

pub(crate) fn wire_safe(text: &str) -> bool {
    !text.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub(crate) fn split_authority(authority: &str, default_port: u16) -> Option<(String, u16)> {
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let (host, tail) = inner.split_once(']')?;
        let port = match tail {
            "" => default_port,
            tail => tail.strip_prefix(':')?.parse().ok()?,
        };
        (host, port)
    } else if let Some((host, port)) = authority.rsplit_once(':') {
        (host, port.parse().ok()?)
    } else {
        (authority, default_port)
    };
    (!host.is_empty() && port != 0).then(|| (host.to_string(), port))
}

// A peer names addresses as "ip" or "ip:port", where an IPv6 address may go without brackets
pub(crate) fn split_ip_port(item: &str) -> Option<(String, u16)> {
    if item.parse::<IpAddr>().is_ok() {
        return Some((item.to_string(), DEFAULT_PORT));
    }
    let (host, port) = split_authority(item, DEFAULT_PORT)?;
    host.parse::<IpAddr>().ok()?;
    Some((host, port))
}

fn link_source(value: &str, urn: &str) -> Option<SourceAddr> {
    let value = value.trim();
    if !wire_safe(value) {
        return None;
    }
    if value
        .get(..7)
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("http://"))
    {
        let rest = &value[7..];
        let index = rest.find('/')?;
        let (host, port) = split_authority(&rest[..index], 80)?;
        return Some(SourceAddr {
            host,
            port,
            target: rest[index..].to_string(),
        });
    }
    if value.contains("://") || value.contains('/') {
        return None;
    }
    let (host, port) = split_authority(value, DEFAULT_PORT)?;
    Some(SourceAddr::n2r(host, port, urn))
}

pub(crate) fn url_decode(text: &str) -> String {
    percent_encoding::percent_decode_str(&text.replace('+', " "))
        .decode_utf8_lossy()
        .into_owned()
}

pub(crate) fn split_uri(rest: &str) -> Option<(String, u16, &str, &str)> {
    let end = rest.find(['/', '?']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(end);
    let (host, port) = split_authority(authority, DEFAULT_PORT)?;
    let (path, query) = tail.split_once('?').unwrap_or((tail, ""));
    let path = if path == "/" { "" } else { path };
    Some((host, port, path, query))
}

pub(crate) fn extra_source_param(part: &str) -> Option<String> {
    part.strip_prefix("xs=")
        .or_else(|| part.strip_prefix("as="))
        .map(url_decode)
        .filter(|value| !value.trim().is_empty())
}

pub(crate) fn is_gnutella_uri(uri: &str) -> bool {
    let lower = uri.trim().to_ascii_lowercase();
    lower.starts_with("gnutella://") || lower.starts_with("gnet://")
}

pub(crate) fn parse_gnutella_uri(uri: &str) -> Option<UrnLink> {
    let uri = uri.trim();
    if !is_gnutella_uri(uri) {
        return None;
    }
    let (_, rest) = uri.split_once("://")?;
    let (host, port, path, query) = split_uri(rest)?;
    let mut link = UrnLink {
        host,
        port,
        urn: None,
        file_name: String::new(),
        file_size: 0,
        path: path.to_string(),
        extra_sources: Vec::new(),
    };
    for part in query.split('&') {
        if let Some(source) = extra_source_param(part) {
            link.extra_sources.push(source);
        } else if let Some(urn) = part.strip_prefix("urn=") {
            link.urn = Some(urn.to_string());
        } else if let Some(name) = part.strip_prefix("dn=") {
            link.file_name = url_decode(name);
        } else if let Some(size) = part.strip_prefix("xl=") {
            link.file_size = size.parse().unwrap_or(0);
        } else if part.starts_with("urn:sha1:") || part.starts_with("urn:bitprint:") {
            link.urn = Some(part.to_string());
        }
    }
    // The N2R service path is not the name of a file
    if link.file_name.is_empty() && !path.eq_ignore_ascii_case(N2R_PATH) {
        link.file_name = url_decode(path.rsplit('/').next().unwrap_or_default());
    }
    Some(link)
}

pub(crate) fn expected_sha1(urn: &str) -> Option<[u8; 20]> {
    let lower = urn.trim().to_ascii_lowercase();
    let hashes = lower
        .strip_prefix("urn:sha1:")
        .or_else(|| lower.strip_prefix("urn:bitprint:"))?;
    let sha1 = hashes.split('.').next()?.to_ascii_uppercase();
    BASE32_NOPAD.decode(sha1.as_bytes()).ok()?.try_into().ok()
}

pub(crate) fn expected_tree_root(urn: &str) -> Option<[u8; 24]> {
    let lower = urn.trim().to_ascii_lowercase();
    let (_, root) = lower.strip_prefix("urn:bitprint:")?.split_once('.')?;
    crate::engine::adc::proto::base32_hash(root)
}

#[cfg(test)]
pub(crate) fn urn_of(data: &[u8]) -> String {
    use sha1::{Digest, Sha1};

    format!("urn:sha1:{}", BASE32_NOPAD.encode(&Sha1::digest(data)))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn link(uri: &str) -> UrnLink {
        parse_gnutella_uri(uri).unwrap_or_else(|| panic!("{uri}"))
    }

    #[test]
    fn links_name_a_server_a_hash_a_name_and_a_size() {
        assert!(is_gnutella_uri("GNET://h"));
        assert!(!is_gnutella_uri("g2://h") && !is_gnutella_uri("ed2k://"));
        let n2r = link(
            "gnutella://peer.example.com/uri-res/N2R?urn:sha1:PLSTQHKO5F2F5OJG6DNCKEXNV6YLQ47A&dn=test%2Eiso&xl=4096",
        );
        assert_eq!((n2r.host.as_str(), n2r.port), ("peer.example.com", 6346));
        assert_eq!(n2r.path, "/uri-res/N2R");
        assert!(n2r.urn.unwrap().starts_with("urn:sha1:"));
        assert_eq!((n2r.file_name.as_str(), n2r.file_size), ("test.iso", 4096));

        let short = link("gnutella://[::1]:7000?urn=urn:bitprint:ABC.DEF&dn=a+b.bin&xl=10");
        assert_eq!((short.host.as_str(), short.port), ("::1", 7000));
        assert_eq!(short.urn.as_deref(), Some("urn:bitprint:ABC.DEF"));
        assert_eq!(short.file_name, "a b.bin");

        for bad in [
            "gnutella://:80/a",
            "gnutella://h:bad/a",
            "gnutella://h:bad?x=1",
        ] {
            assert!(parse_gnutella_uri(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn a_link_without_a_path_asks_the_n2r_service_and_names_no_file() {
        for uri in [
            "gnutella://h:6346?urn=urn:sha1:ABC",
            "gnutella://h:6346/?urn=urn:sha1:ABC",
            "gnutella://h:6346/uri-res/N2R?urn:sha1:ABC",
        ] {
            let parsed = link(uri);
            assert_eq!(parsed.file_name, "", "{uri}");
            assert_eq!(
                parsed.sources("urn:sha1:ABC")[0].target,
                "/uri-res/N2R?urn:sha1:ABC",
                "{uri}"
            );
        }
    }

    #[test]
    fn a_link_can_name_more_sources() {
        let urn = "urn:sha1:ABC";
        let parsed = link(
            "gnutella://peer:6346/?urn=urn:sha1:ABC&xl=10&xs=http%3A%2F%2F1.2.3.4%3A6347%2Furi-res%2FN2R%3Furn%3Asha1%3AABC&as=5.6.7.8&xs=&as=peer:6346&as=http%3A%2F%2Fpeer%3A6346%2Ffiles%2Fa.bin",
        );
        let direct = SourceAddr {
            host: "peer".into(),
            port: 6346,
            target: "/files/a.bin".into(),
        };
        let mirror = SourceAddr {
            host: "1.2.3.4".into(),
            port: 6347,
            target: "/uri-res/N2R?urn:sha1:ABC".into(),
        };
        assert_eq!(
            parsed.sources(urn),
            [
                SourceAddr::n2r("peer".into(), 6346, urn),
                mirror,
                SourceAddr::n2r("5.6.7.8".into(), 6346, urn),
                direct,
            ]
        );
        let mut crowded = parsed;
        crowded.extra_sources = (0..40).map(|i| format!("10.0.0.{i}")).collect();
        assert_eq!(crowded.sources(urn).len(), MAX_LINK_SOURCES + 1);
    }

    #[test]
    fn link_sources_are_http_urls_or_host_and_port_without_spaces_or_line_breaks() {
        let urn = "urn:sha1:ABC";
        assert_eq!(
            link_source("HTTP://host.example/files/a.bin", urn),
            Some(SourceAddr {
                host: "host.example".into(),
                port: 80,
                target: "/files/a.bin".into()
            })
        );
        assert_eq!(
            link_source("[2001:db8::1]:7000", urn),
            Some(SourceAddr::n2r("2001:db8::1".into(), 7000, urn))
        );
        for bad in [
            "https://h/a",
            "ftp://h/a",
            "http://h",
            "h/path",
            "h:0",
            ":80",
            "h:port",
            "http://h/a\r\nX-Evil: 1",
            "h\r\n:80",
            "http://h/a b",
        ] {
            assert_eq!(link_source(bad, urn), None, "{bad}");
        }
        assert!(!SourceAddr::n2r("h".into(), 1, "urn:sha1:A\r\nX: 1").wire_safe());
        assert!(SourceAddr::n2r("2001:db8::1".into(), 1, urn).wire_safe());
    }

    #[test]
    fn hashes_are_read_from_sha1_and_bitprint_names() {
        use sha1::{Digest, Sha1};

        let digest: [u8; 20] = Sha1::digest(b"hello").into();
        let root = [9u8; 24];
        let sha1 = urn_of(b"hello");
        let both = format!(
            "urn:bitprint:{}.{}",
            BASE32_NOPAD.encode(&digest),
            crate::engine::adc::proto::base32(&root)
        );
        for urn in [&sha1, &both, &sha1.to_ascii_lowercase()] {
            assert_eq!(expected_sha1(urn), Some(digest), "{urn}");
        }
        assert_eq!(expected_tree_root(&both), Some(root));
        assert_eq!(expected_tree_root(&both.to_ascii_uppercase()), Some(root));
        assert_eq!(expected_tree_root(&sha1), None);
        assert_eq!(expected_sha1("urn:sha1:SHORT"), None);
    }
}
