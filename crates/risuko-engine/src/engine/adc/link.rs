use crate::engine::gnutella::link::url_decode;

#[derive(Debug, Clone)]
pub struct HubInfo {
    pub host: String,
    pub port: u16,
    pub tls: bool,
    pub dialect: HubDialect,
    pub keyprint: Option<[u8; 32]>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HubDialect {
    Adc,
    Nmdc,
}

#[derive(Debug, Clone, Default)]
pub struct FileEntry {
    pub file_name: String,
    pub file_size: u64,
    pub tth: Option<String>,
}

fn invalid(reason: impl std::fmt::Display) -> String {
    format!("invalid URI: {reason}")
}

pub fn is_adc_uri(uri: &str) -> bool {
    let lower = uri.trim().to_ascii_lowercase();
    lower.starts_with("adc://")
        || lower.starts_with("adcs://")
        || lower.starts_with("dchub://")
        || lower.starts_with("nmdc://")
}

pub fn parse_adc_hub_uri(uri: &str) -> Result<HubInfo, String> {
    let trimmed = uri.trim();
    let scheme_end = trimmed.find("://").map(|i| i + 3).unwrap_or(0);
    let scheme_lower = trimmed[..scheme_end].to_ascii_lowercase();
    let (dialect, tls, rest) = if let Some(len) = scheme_prefix_len(&scheme_lower, "adcs://") {
        (HubDialect::Adc, true, &trimmed[len..])
    } else if let Some(len) = scheme_prefix_len(&scheme_lower, "adc://") {
        (HubDialect::Adc, false, &trimmed[len..])
    } else if let Some(len) = scheme_prefix_len(&scheme_lower, "dchub://") {
        (HubDialect::Nmdc, false, &trimmed[len..])
    } else if let Some(len) = scheme_prefix_len(&scheme_lower, "nmdc://") {
        (HubDialect::Nmdc, false, &trimmed[len..])
    } else {
        return Err(invalid(format!("unknown scheme: {uri}")));
    };

    let default_port = match dialect {
        HubDialect::Adc => {
            if tls {
                412
            } else {
                411
            }
        }
        HubDialect::Nmdc => 411,
    };

    let host_port = rest.split(['/', '?']).next().unwrap_or("");
    if host_port.is_empty() {
        return Err(invalid("missing host"));
    }

    let (host, port) = split_host_port(host_port, default_port)?;
    let named = rest
        .split_once('?')
        .map(|(_, query)| query)
        .into_iter()
        .flat_map(|query| query.split('&'))
        .filter_map(|part| part.split_once('='))
        .find(|(key, _)| key.eq_ignore_ascii_case("kp"));
    // a keyprint that cannot be read must not turn into a connection without one
    let keyprint = match named {
        Some((_, value)) => Some(
            super::net::parse_keyprint(&url_decode(value))
                .ok_or_else(|| invalid("the keyprint (kp) is not valid"))?,
        ),
        None => None,
    };

    Ok(HubInfo {
        host,
        port,
        tls,
        dialect,
        keyprint,
    })
}

fn scheme_prefix_len(scheme: &str, full_scheme: &str) -> Option<usize> {
    scheme.starts_with(full_scheme).then_some(full_scheme.len())
}

fn split_host_port(host_port: &str, default_port: u16) -> Result<(String, u16), String> {
    if let Some(rest) = host_port.strip_prefix('[') {
        let close = rest
            .find(']')
            .ok_or_else(|| invalid("unterminated IPv6 host"))?;
        let host = rest[..close].to_string();
        if host.is_empty() {
            return Err(invalid("missing host"));
        }
        let after = &rest[close + 1..];
        let port = if let Some(p) = after.strip_prefix(':') {
            p.parse().map_err(|e| invalid(format!("bad port: {e}")))?
        } else if after.is_empty() {
            default_port
        } else {
            return Err(invalid(format!(
                "unexpected characters after IPv6 host: {after}"
            )));
        };
        return Ok((host, port));
    }

    match host_port.rfind(':') {
        Some(idx) => {
            let host = &host_port[..idx];
            if host.is_empty() {
                return Err(invalid("missing host"));
            }
            let port: u16 = host_port[idx + 1..]
                .parse()
                .map_err(|e| invalid(format!("bad port: {e}")))?;
            Ok((host.to_string(), port))
        }
        None => Ok((host_port.to_string(), default_port)),
    }
}

fn normalize_tth(v: &str) -> Option<String> {
    (v.len() == 39
        && v.bytes()
            .all(|b| matches!(b.to_ascii_uppercase(), b'A'..=b'Z' | b'2'..=b'7')))
    .then(|| v.to_ascii_uppercase())
}

pub fn parse_dchub_file_uri(uri: &str) -> Option<FileEntry> {
    let trimmed = uri.trim();
    let qpos = trimmed.find('?')?;
    let query = &trimmed[qpos + 1..];
    let mut tth: Option<String> = None;
    let mut size: u64 = 0;
    let mut name: String = String::new();
    for kv in query.split('&') {
        let mut it = kv.splitn(2, '=');
        let k = it.next().unwrap_or("");
        let v = it.next().unwrap_or("");
        match k.to_ascii_lowercase().as_str() {
            "tth" => {
                tth = normalize_tth(v);
            }
            "xl" | "size" => {
                size = v.parse().unwrap_or(0);
            }
            "dn" | "name" => {
                name = url_decode(v);
            }
            _ => {}
        }
    }
    if name.is_empty() && tth.is_none() {
        return None;
    }
    Some(FileEntry {
        file_name: name,
        file_size: size,
        tth,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_adc_schemes() {
        assert!(is_adc_uri("adc://hub:411"));
        assert!(is_adc_uri("ADCS://hub:412"));
        assert!(is_adc_uri("dchub://hub.example.com"));
        assert!(is_adc_uri("nmdc://hub.example.com"));
        assert!(!is_adc_uri("magnet:?xt=…"));
    }

    #[test]
    fn parses_hub_uri_with_default_ports() {
        let h = parse_adc_hub_uri("adc://hub.example.com").unwrap();
        assert_eq!(h.host, "hub.example.com");
        assert_eq!(h.port, 411);
        assert!(!h.tls);
        assert_eq!(h.dialect, HubDialect::Adc);

        let h = parse_adc_hub_uri("adcs://hub.example.com:9999/path?ignored").unwrap();
        assert_eq!(
            (h.host.as_str(), h.port, h.tls),
            ("hub.example.com", 9999, true)
        );
        assert_eq!(parse_adc_hub_uri("adcs://hub").unwrap().port, 412);
        for uri in ["dchub://hub", "nmdc://hub"] {
            let h = parse_adc_hub_uri(uri).unwrap();
            assert_eq!((h.port, h.dialect), (411, HubDialect::Nmdc));
        }
    }

    #[test]
    fn reads_the_keyprint_that_pins_a_hub_certificate() {
        let print = data_encoding::BASE32_NOPAD.encode(&[5u8; 32]);
        let pinned =
            parse_adc_hub_uri(&format!("adcs://hub:412/?TTH=X&kp=SHA256%2F{print}")).unwrap();
        assert_eq!(pinned.keyprint, Some([5u8; 32]));
        let plain = parse_adc_hub_uri(&format!("adcs://hub:412/?KP=SHA256/{print}")).unwrap();
        assert_eq!(plain.keyprint, Some([5u8; 32]));
        for unreadable in ["kp=junk", "kp=SHA1/AAAA", "kp=", "TTH=X&kp=SHA256%2FAAAA"] {
            assert!(
                parse_adc_hub_uri(&format!("adcs://hub:412/?{unreadable}")).is_err(),
                "{unreadable}"
            );
        }
        assert_eq!(parse_adc_hub_uri("adcs://hub:412").unwrap().keyprint, None);
    }

    #[test]
    fn parses_ipv6_hub_uri() {
        let h = parse_adc_hub_uri("adc://[::1]:411").unwrap();
        assert_eq!(h.host, "::1");
        assert_eq!(h.port, 411);

        let h = parse_adc_hub_uri("adc://[2001:db8::1]").unwrap();
        assert_eq!(h.host, "2001:db8::1");
        assert_eq!(h.port, 411);
    }

    #[test]
    fn rejects_an_unknown_scheme_a_missing_host_and_a_bad_port() {
        for uri in ["adc://", "adc://:411", "adc://[]:411"] {
            assert_eq!(
                parse_adc_hub_uri(uri).unwrap_err(),
                "invalid URI: missing host",
                "{uri}"
            );
        }
        for uri in ["ftp://h", "adc://h:notaport"] {
            assert!(parse_adc_hub_uri(uri).is_err(), "{uri}");
        }
        assert!(parse_dchub_file_uri("dchub://hub.example.com/").is_none());
        let bare = parse_dchub_file_uri("dchub://hub/?dn=hello+world").unwrap();
        assert_eq!(
            (bare.file_name.as_str(), bare.file_size, bare.tth),
            ("hello world", 0, None)
        );
    }

    #[test]
    fn parses_dchub_file_uri() {
        let link = parse_dchub_file_uri(
            "dchub://hub.example.com:411/?TTH=ABCDEFGHIJKLMNOPQRSTUVWXYZ2345ABCDEFGHI&xl=1024&dn=my+file.bin",
        )
        .unwrap();
        assert_eq!(link.file_name, "my file.bin");
        assert_eq!(link.file_size, 1024);
        assert_eq!(
            link.tth.as_deref(),
            Some("ABCDEFGHIJKLMNOPQRSTUVWXYZ2345ABCDEFGHI")
        );
    }

    #[test]
    fn rejects_malformed_tth() {
        for tth in [
            "ABC",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ2345ABCDEFGH1",
            "ABCDEFGHIJKLMNOPQRSTUVWXYZ2345ABCDEFGHIJ",
        ] {
            let f = parse_dchub_file_uri(&format!("dchub://h/?tth={tth}&dn=a")).unwrap();
            assert!(f.tth.is_none(), "{tth}");
        }
        let f = parse_dchub_file_uri("dchub://h/?kt=PLSTQHKO5F2F5OJG6DNCKEXNV6YLQ47APLSTQHK&dn=a")
            .unwrap();
        assert!(f.tth.is_none());
    }
}
