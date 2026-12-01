#[derive(Debug, thiserror::Error)]
pub enum GnutellaError {
    #[error("invalid URI: {0}")]
    InvalidUri(String),
    #[error("io: {0}")]
    Io(#[from] std::io::Error),
    #[error("network: {0}")]
    Network(String),
    #[error("no source has the requested file")]
    NoSource,
}

pub(crate) const DEFAULT_PORT: u16 = 6346;
const MAX_LINK_SOURCES: usize = 16;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceAddr {
    pub host: String,
    pub port: u16,
    pub target: String,
}

impl SourceAddr {
    pub fn n2r(host: String, port: u16, urn: &str) -> Self {
        Self {
            host,
            port,
            target: format!("/uri-res/N2R?{urn}"),
        }
    }

    pub(crate) fn wire_safe(&self) -> bool {
        wire_safe(&self.host) && wire_safe(&self.target)
    }
}

// these go into a request line and headers as they are
pub(crate) fn wire_safe(text: &str) -> bool {
    !text.chars().any(|c| c.is_whitespace() || c.is_control())
}

pub struct GnutellaLink {
    pub host: String,
    pub port: u16,
    pub urn: Option<String>,
    pub file_name: String,
    pub file_size: u64,
    pub n2r_path: String,
    pub extra_sources: Vec<String>,
}

fn split_authority(authority: &str, default_port: u16) -> Option<(String, u16)> {
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let close = inner.find(']')?;
        let port = match &inner[close + 1..] {
            "" => default_port,
            tail => tail.strip_prefix(':')?.parse().ok()?,
        };
        (&inner[..close], port)
    } else if let Some(idx) = authority.rfind(':') {
        (&authority[..idx], authority[idx + 1..].parse().ok()?)
    } else {
        (authority, default_port)
    };
    (!host.is_empty() && port != 0).then(|| (host.to_string(), port))
}

pub(crate) fn link_source(value: &str, urn: &str) -> Option<SourceAddr> {
    let value = value.trim();
    if !wire_safe(value) {
        return None;
    }
    let lower = value.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("http://").map(|_| &value[7..]) {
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

pub(crate) fn link_sources(primary: SourceAddr, extra: &[String], urn: &str) -> Vec<SourceAddr> {
    let mut sources = vec![primary];
    for value in extra.iter().take(MAX_LINK_SOURCES) {
        if let Some(source) = link_source(value, urn) {
            if !sources.contains(&source) {
                sources.push(source);
            }
        }
    }
    sources
}

pub(crate) fn extra_source_param(part: &str) -> Option<String> {
    part.strip_prefix("xs=")
        .or_else(|| part.strip_prefix("as="))
        .map(url_decode)
        .filter(|value| !value.trim().is_empty())
}

pub fn is_gnutella_uri(uri: &str) -> bool {
    let lower = uri.trim().to_ascii_lowercase();
    lower.starts_with("gnutella://") || lower.starts_with("gnet://")
}

pub fn parse_gnutella_uri(uri: &str) -> Option<GnutellaLink> {
    let s = uri.trim();
    let lower = s.to_ascii_lowercase();
    let prefix_len = if lower.starts_with("gnutella://") {
        "gnutella://".len()
    } else if lower.starts_with("gnet://") {
        "gnet://".len()
    } else {
        return None;
    };
    let (host, port, path, query) = split_uri(&s[prefix_len..])?;

    let mut file_name = String::new();
    let mut file_size: u64 = 0;
    let mut urn: Option<String> = None;
    let mut extra_sources = Vec::new();
    if !query.is_empty() {
        for part in query.split('&') {
            if let Some(source) = extra_source_param(part) {
                extra_sources.push(source);
            } else if let Some(rest) = part.strip_prefix("urn=") {
                urn = Some(rest.to_string());
            } else if let Some(rest) = part.strip_prefix("dn=") {
                file_name = url_decode(rest);
            } else if let Some(rest) = part.strip_prefix("xl=") {
                file_size = rest.parse().unwrap_or(0);
            } else if part.starts_with("urn:sha1:") || part.starts_with("urn:bitprint:") {
                urn = Some(part.to_string());
            }
        }
    }
    if file_name.is_empty() {
        if let Some(name) = path.rsplit('/').next() {
            file_name = url_decode(name);
        }
    }
    Some(GnutellaLink {
        host,
        port,
        urn,
        file_name,
        file_size,
        n2r_path: path.to_string(),
        extra_sources,
    })
}

pub(crate) fn url_decode(s: &str) -> String {
    percent_encoding::percent_decode_str(&s.replace('+', " "))
        .decode_utf8_lossy()
        .to_string()
}

pub(crate) fn split_uri(rest: &str) -> Option<(String, u16, &str, &str)> {
    let (authority, path_query) = match rest.find(['/', '?']) {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    let (host, port) = if let Some(inner) = authority.strip_prefix('[') {
        let close = inner.find(']')?;
        let port = match &inner[close + 1..] {
            "" => DEFAULT_PORT,
            tail => tail.strip_prefix(':')?.parse().ok()?,
        };
        (inner[..close].to_string(), port)
    } else if let Some(idx) = authority.rfind(':') {
        (
            authority[..idx].to_string(),
            authority[idx + 1..].parse().ok()?,
        )
    } else {
        (authority.to_string(), DEFAULT_PORT)
    };
    if host.is_empty() {
        return None;
    }
    let (path, query) = match path_query.find('?') {
        Some(idx) => (&path_query[..idx], &path_query[idx + 1..]),
        None => (path_query, ""),
    };
    Some((host, port, path, query))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detects() {
        assert!(is_gnutella_uri(
            "gnutella://host:6346/uri-res/N2R?urn:sha1:ABC"
        ));
        assert!(is_gnutella_uri("gnet://x"));
        assert!(!is_gnutella_uri("ed2k://"));
    }
    #[test]
    fn parses_n2r() {
        let l = parse_gnutella_uri(
            "gnutella://peer.example.com:6346/uri-res/N2R?urn:sha1:PLSTQHKO5F2F5OJG6DNCKEXNV6YLQ47A",
        )
        .unwrap();
        assert_eq!(l.host, "peer.example.com");
        assert_eq!(l.port, 6346);
        assert_eq!(l.n2r_path, "/uri-res/N2R");
        assert!(l.urn.unwrap().starts_with("urn:sha1:"));
    }
    #[test]
    fn a_link_can_name_more_sources() {
        let link = parse_gnutella_uri(
            "gnutella://peer:6346/?urn=urn:sha1:ABC&xl=10&xs=http%3A%2F%2F1.2.3.4%3A6347%2Furi-res%2FN2R%3Furn%3Asha1%3AABC&as=5.6.7.8&xs=&dn=a.bin",
        )
        .unwrap();
        assert_eq!(
            link.extra_sources,
            vec![
                "http://1.2.3.4:6347/uri-res/N2R?urn:sha1:ABC".to_string(),
                "5.6.7.8".to_string()
            ]
        );
        assert_eq!(link.file_name, "a.bin");
        let primary = SourceAddr::n2r("peer".into(), 6346, "urn:sha1:ABC");
        let sources = link_sources(primary.clone(), &link.extra_sources, "urn:sha1:ABC");
        assert_eq!(
            sources,
            vec![
                primary.clone(),
                SourceAddr {
                    host: "1.2.3.4".into(),
                    port: 6347,
                    target: "/uri-res/N2R?urn:sha1:ABC".into()
                },
                SourceAddr::n2r("5.6.7.8".into(), 6346, "urn:sha1:ABC"),
            ]
        );
        let repeated = vec!["peer:6346".to_string(); 3];
        assert_eq!(
            link_sources(primary.clone(), &repeated, "urn:sha1:ABC"),
            vec![primary.clone()]
        );
        let direct = vec!["http://peer:6346/files/a.bin".to_string()];
        assert_eq!(
            link_sources(primary.clone(), &direct, "urn:sha1:ABC"),
            vec![
                primary,
                SourceAddr {
                    host: "peer".into(),
                    port: 6346,
                    target: "/files/a.bin".into()
                }
            ]
        );
    }

    #[test]
    fn a_source_with_a_line_break_or_space_is_dropped() {
        let urn = "urn:sha1:ABC";
        let link = parse_gnutella_uri(
            "gnutella://peer:6346/?urn=urn:sha1:ABC&xl=10&xs=http%3A%2F%2Fh%2Fa%0D%0AX-Evil%3A+1&xs=h%0D%0A:80&as=http%3A%2F%2Fh%2Fa+b",
        )
        .unwrap();
        assert_eq!(link.extra_sources.len(), 3);
        let primary = SourceAddr::n2r("peer".into(), 6346, urn);
        assert_eq!(
            link_sources(primary.clone(), &link.extra_sources, urn),
            vec![primary]
        );
        assert!(!SourceAddr::n2r("h".into(), 1, "urn:sha1:A\r\nX: 1").wire_safe());
        assert!(SourceAddr::n2r("2001:db8::1".into(), 1, urn).wire_safe());
    }

    #[test]
    fn link_sources_are_http_urls_or_host_and_port() {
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
        ] {
            assert_eq!(link_source(bad, urn), None, "{bad}");
        }
        let many: Vec<String> = (0..40).map(|i| format!("10.0.0.{i}")).collect();
        assert_eq!(
            link_sources(SourceAddr::n2r("p".into(), 1, urn), &many, urn).len(),
            17
        );
    }

    #[test]
    fn splits_ipv6_and_rejects_empty_host() {
        let (h, p, path, q) = split_uri("[::1]:7000/uri-res/N2R?x=1").unwrap();
        assert_eq!(
            (h.as_str(), p, path, q),
            ("::1", 7000, "/uri-res/N2R", "x=1")
        );
        let (h, p, _, _) = split_uri("[2001:db8::1]/a").unwrap();
        assert_eq!((h.as_str(), p), ("2001:db8::1", 6346));
        assert!(split_uri(":80/a").is_none());
        assert!(split_uri("h:bad/a").is_none());
    }
    #[test]
    fn query_directly_after_authority_is_not_host() {
        let (h, p, path, q) = split_uri("host:7000?urn=urn:sha1:ABC&xl=5").unwrap();
        assert_eq!(
            (h.as_str(), p, path, q),
            ("host", 7000, "", "urn=urn:sha1:ABC&xl=5")
        );
        let (h, p, _, q) = split_uri("[::1]?dn=a").unwrap();
        assert_eq!((h.as_str(), p, q), ("::1", 6346, "dn=a"));
        assert!(split_uri("host:bad?x=1").is_none());
        let l =
            parse_gnutella_uri("gnutella://peer:6346?urn=urn:sha1:ABC&dn=a+b.bin&xl=10").unwrap();
        assert_eq!((l.host.as_str(), l.port), ("peer", 6346));
        assert_eq!(l.urn.as_deref(), Some("urn:sha1:ABC"));
        assert_eq!((l.file_name.as_str(), l.file_size), ("a b.bin", 10));
    }
}
