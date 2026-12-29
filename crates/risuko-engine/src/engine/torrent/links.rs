use base64::{engine::general_purpose::STANDARD, Engine as _};

use super::bt;

pub struct MagnetInfo {
    pub info_hash: String,
    pub info_hash_v2: Option<String>,
    pub display_name: Option<String>,
}

pub fn inspect_magnet(uri: &str) -> Result<MagnetInfo, String> {
    let magnet = bt::Magnet::parse(uri).map_err(|e| e.to_string())?;
    Ok(MagnetInfo {
        info_hash: magnet.info_hash().to_hex(),
        info_hash_v2: magnet.info_hash_v2().map(|h| h.to_hex()),
        display_name: magnet.display_name.clone(),
    })
}

pub fn is_magnet_uri(uri: &str) -> bool {
    uri.trim().to_lowercase().starts_with("magnet:")
}

pub fn is_thunder_uri(uri: &str) -> bool {
    let trimmed = uri.trim();
    let Some(scheme_end) = trimmed.find("://") else {
        return false;
    };
    trimmed[..scheme_end].eq_ignore_ascii_case("thunder")
}

fn is_zero_prefixed_suffix(value: &str, suffix: &str) -> bool {
    value
        .strip_suffix(suffix)
        .is_some_and(|prefix| prefix.bytes().all(|byte| byte == b'0'))
}

fn thunder_ampersand_entity_len(value: &str) -> Option<usize> {
    if value
        .get(..5)
        .is_some_and(|entity| entity.eq_ignore_ascii_case("&amp;"))
    {
        return Some(5);
    }

    let end = value.find(';')?;
    let code = value.get(..=end)?.strip_prefix("&#")?.strip_suffix(';')?;
    let is_ampersand = if let Some(hex) = code.strip_prefix(['x', 'X']) {
        is_zero_prefixed_suffix(hex, "26")
    } else {
        is_zero_prefixed_suffix(code, "38")
    };
    is_ampersand.then_some(end + 1)
}

fn thunder_unknown_entity_len(value: &str) -> Option<usize> {
    let end = value.find(';')?;
    let nested_ampersand = value.get(1..end)?.find('&')?;
    let name_end = nested_ampersand + 1;
    let name = value.get(1..name_end)?;
    if name.is_empty()
        || !name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'#')
    {
        return None;
    }

    Some(end + 1)
}

fn decode_thunder_ampersands(value: &str) -> String {
    let mut result = String::with_capacity(value.len());
    let mut rest = value;

    while let Some(start) = rest.find('&') {
        result.push_str(&rest[..start]);
        let entity = &rest[start..];
        if let Some(entity_len) = thunder_ampersand_entity_len(entity) {
            result.push('&');
            rest = &entity[entity_len..];
        } else if let Some(entity_len) = thunder_unknown_entity_len(entity) {
            result.push_str(&entity[..entity_len]);
            rest = &entity[entity_len..];
        } else {
            result.push('&');
            rest = &entity[1..];
        }
    }

    result.push_str(rest);
    result
}

fn is_valid_thunder_base64(value: &str) -> bool {
    let mut padding = 0;
    for byte in value.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'+' | b'/' if padding == 0 => {}
            b'=' if padding < 2 => padding += 1,
            _ => return false,
        }
    }
    !value.is_empty()
}

pub fn decode_thunder_uri(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    let scheme_end = trimmed.find("://")?;
    if !is_thunder_uri(trimmed) {
        return None;
    }

    let mut encoded: String = trimmed[scheme_end + 3..]
        .trim_end_matches([')', '.'])
        .chars()
        .map(|ch| match ch {
            '-' => '+',
            '_' => '/',
            _ => ch,
        })
        .collect();
    if !is_valid_thunder_base64(&encoded) {
        return None;
    }

    let padding = (4 - (encoded.len() % 4)) % 4;
    encoded.extend(std::iter::repeat_n('=', padding));
    let bytes = STANDARD.decode(encoded.as_bytes()).ok()?;
    let decoded = String::from_utf8(bytes).ok()?;
    let wrapped = decoded.strip_prefix("AA")?.strip_suffix("ZZ")?.trim();
    if wrapped.is_empty() {
        return None;
    }

    let normalized = decode_thunder_ampersands(wrapped);
    Some(normalized)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOPIC: &str = "magnet:?xt=urn:btih:cab507494d02ebb1178b38f2e9d7be299c86b862";

    fn encoded(payload: &str) -> String {
        STANDARD.encode(payload)
    }

    #[test]
    fn thunder_links_decode_their_ampersand_entities() {
        let tracker = "&tr=udp%3A%2F%2Ftracker.example%3A80%2Fannounce";
        for (wrapped, ending, expected) in [
            ("&amp;dn=Example".to_string(), "", "&dn=Example".to_string()),
            (
                "&#x000026;dn=Example".to_string(),
                ").",
                "&dn=Example".to_string(),
            ),
            (format!("{tracker}&amp;dn=E"), "", format!("{tracker}&dn=E")),
            ("&foo&amp;bar".to_string(), "", "&foo&amp;bar".to_string()),
        ] {
            let link = format!(
                "THUNDER://{}{ending}",
                encoded(&format!("AA{TOPIC}{wrapped}ZZ"))
            );
            let decoded = decode_thunder_uri(&link);
            assert_eq!(decoded, Some(format!("{TOPIC}{expected}")), "{wrapped}");
        }
    }

    #[test]
    fn thunder_links_may_drop_padding_and_use_either_base64_alphabet() {
        let padded = format!("{TOPIC}&dn=Examplex");
        let full = encoded(&format!("AA{padded}ZZ"));
        assert!(full.ends_with("=="));
        let mixed = format!("{TOPIC}&dn=\u{0BFF}");
        let both = encoded(&format!("AA{mixed}ZZ"));
        assert!(both.contains('+') && both.contains('/'));
        for (payload, uri) in [
            (full.trim_end_matches('='), &padded),
            (full.strip_suffix('=').unwrap_or_default(), &padded),
            (&both.replacen('+', "-", 1), &mixed),
            (&both.replacen('/', "_", 1), &mixed),
        ] {
            assert_eq!(
                decode_thunder_uri(&format!("thunder://{payload}")).as_ref(),
                Some(uri)
            );
        }
    }

    #[test]
    fn thunder_links_without_their_envelope_or_with_junk_are_refused() {
        for link in [
            format!("thunder://{}", encoded("ABC")),
            format!("thunder://{}!", encoded(&format!("AA{TOPIC}ZZ"))),
        ] {
            assert_eq!(decode_thunder_uri(&link), None, "{link}");
        }
    }
}
