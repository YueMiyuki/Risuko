use crate::engine::gnutella::link::{extra_source_param, split_uri, url_decode, UrnLink};

pub(crate) fn is_g2_uri(uri: &str) -> bool {
    uri.trim().to_ascii_lowercase().starts_with("g2://")
}

pub(crate) fn parse_g2_uri(uri: &str) -> Option<UrnLink> {
    let uri = uri.trim();
    if !is_g2_uri(uri) {
        return None;
    }
    let (host, port, path, query) = split_uri(&uri["g2://".len()..])?;
    let named = |prefix: &str, urn: &str| {
        path.strip_prefix(prefix)
            .map(|hash| format!("{urn}{}", hash.trim_end_matches('/')))
    };
    // The path only names the hash, so the file is always asked for through N2R
    let mut link = UrnLink {
        host,
        port,
        urn: named("/sha1/", "urn:sha1:").or_else(|| named("/bitprint/", "urn:bitprint:")),
        file_name: String::new(),
        file_size: 0,
        path: String::new(),
        extra_sources: Vec::new(),
    };
    for part in query.split('&') {
        if let Some(source) = extra_source_param(part) {
            link.extra_sources.push(source);
        } else if let Some(name) = part.strip_prefix("dn=") {
            link.file_name = url_decode(name);
        } else if let Some(size) = part.strip_prefix("xl=") {
            link.file_size = size.parse().unwrap_or(0);
        } else if let Some(urn) = part.strip_prefix("urn=") {
            if link.urn.is_none() {
                link.urn = query_urn(urn);
            }
        }
    }
    Some(link)
}

fn query_urn(value: &str) -> Option<String> {
    if value.starts_with("urn:sha1:") || value.starts_with("urn:bitprint:") {
        return Some(value.to_string());
    }
    let is_bare_sha1 = value.len() == 32
        && value
            .bytes()
            .all(|b| matches!(b, b'A'..=b'Z' | b'a'..=b'z' | b'2'..=b'7'));
    is_bare_sha1.then(|| format!("urn:sha1:{}", value.to_ascii_uppercase()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_link_names_the_hash_in_its_path_or_its_query() {
        let link = parse_g2_uri(
            "G2://peer.example.com/sha1/ABCDEF?xl=42&dn=video%20clip%2Emp4&xs=1.2.3.4:7000&as=5.6.7.8",
        )
        .unwrap();
        assert_eq!((link.host.as_str(), link.port), ("peer.example.com", 6346));
        assert_eq!(link.urn.as_deref(), Some("urn:sha1:ABCDEF"));
        assert_eq!(
            (link.file_name.as_str(), link.file_size),
            ("video clip.mp4", 42)
        );
        assert_eq!(link.extra_sources, ["1.2.3.4:7000", "5.6.7.8"]);
        assert_eq!(link.sources("u")[0].target, "/uri-res/N2R?u");
        for (uri, urn) in [
            ("g2://p/bitprint/ABC.DEF?xl=1", "urn:bitprint:ABC.DEF"),
            ("g2://p/?urn=urn:bitprint:ABC.DEF", "urn:bitprint:ABC.DEF"),
            (
                "g2://p?urn=plstqhko5f2f5ojg6dnckexnv6ylq47a",
                "urn:sha1:PLSTQHKO5F2F5OJG6DNCKEXNV6YLQ47A",
            ),
        ] {
            assert_eq!(
                parse_g2_uri(uri).unwrap().urn.as_deref(),
                Some(urn),
                "{uri}"
            );
        }
        assert!(parse_g2_uri("gnutella://h/").is_none());
        assert!(parse_g2_uri("g2://h:notaport/sha1/A").is_none());
    }
}
