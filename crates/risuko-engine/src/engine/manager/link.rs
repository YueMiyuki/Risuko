use super::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UriKind {
    Magnet,
    M3u8,
    Ed2k,
    Ftp,
    Media,
    LegacyP2p(TaskKind),
    Http,
}

pub fn media_downloads_supported() -> bool {
    !cfg!(target_os = "android")
}

pub fn uri_kind(uri: &str, options: &Map<String, Value>) -> UriKind {
    let uri = uri.trim();
    if torrent::is_magnet_uri(uri) {
        UriKind::Magnet
    } else if crate::engine::m3u8::is_m3u8_uri(uri) {
        UriKind::M3u8
    } else if crate::engine::ed2k::is_ed2k_uri(uri) {
        UriKind::Ed2k
    } else if crate::engine::ftp::is_ftp_uri(uri) {
        UriKind::Ftp
    } else if media::is_media_uri(uri) || media::is_force_ytdlp(options) {
        UriKind::Media
    } else if crate::engine::adc::is_adc_uri(uri) {
        UriKind::LegacyP2p(TaskKind::Adc)
    } else if crate::engine::gnutella::is_gnutella_uri(uri) {
        UriKind::LegacyP2p(TaskKind::Gnutella)
    } else if crate::engine::g2::is_g2_uri(uri) {
        UriKind::LegacyP2p(TaskKind::G2)
    } else if crate::engine::slsk::is_slsk_uri(uri) {
        UriKind::LegacyP2p(TaskKind::Slsk)
    } else {
        UriKind::Http
    }
}

pub(super) fn decode_thunder_http_uris(uris: Vec<String>) -> Result<Vec<String>, String> {
    uris.into_iter()
        .map(|uri| match torrent::decode_thunder_uri(&uri) {
            Some(decoded) if decoded.contains(['\r', '\n']) => {
                Err("URIs must not contain line breaks".to_string())
            }
            Some(decoded)
                if torrent::is_magnet_uri(&decoded)
                    || url::Url::parse(&decoded)
                        .ok()
                        .is_some_and(|parsed| matches!(parsed.scheme(), "http" | "https")) =>
            {
                Ok(decoded)
            }
            Some(_) => Err("Unsupported Thunder URI payload".to_string()),
            None if torrent::is_thunder_uri(&uri) => Err("Invalid Thunder URI".to_string()),
            None => Ok(uri),
        })
        .collect()
}

pub(super) fn is_supported_http_task_uri(uri: &str) -> bool {
    url::Url::parse(uri)
        .ok()
        .is_some_and(|parsed| matches!(parsed.scheme(), "http" | "https"))
}

pub(super) fn extract_filename_from_uri(uri: &str) -> String {
    let name = if let Ok(parsed) = url::Url::parse(uri) {
        let segment = parsed.path_segments().and_then(|mut s| s.next_back());
        segment.map(|s| {
            percent_encoding::percent_decode_str(s)
                .decode_utf8_lossy()
                .into_owned()
        })
    } else {
        // What does not parse as a URL still ends in a name more often than not
        let path = uri
            .split_once("://")
            .and_then(|(_, rest)| rest.split_once('/'));
        let last = path.map(|(_, path)| path.rsplit('/').next().unwrap_or(path));
        last.map(|name| name.split(['?', '#']).next().unwrap_or("").to_string())
    };
    name.unwrap_or_default()
}

pub(super) fn header_contains_cookie(value: &Value) -> bool {
    let lines: Vec<&str> = if let Some(s) = value.as_str() {
        s.split('\n').collect()
    } else if let Some(arr) = value.as_array() {
        arr.iter().filter_map(|v| v.as_str()).collect()
    } else {
        return false;
    };
    lines.iter().any(|l| {
        let lower = l.trim().to_ascii_lowercase();
        lower.starts_with("cookie:") || lower.starts_with("cookie ")
    })
}

pub(super) fn parse_cf_host(msg: &str) -> Option<String> {
    let key = "host=";
    let start = msg.find(key)? + key.len();
    let rest = &msg[start..];
    let end = rest.find(|c: char| c.is_whitespace()).unwrap_or(rest.len());
    let host = rest[..end].trim();
    if host.is_empty() {
        None
    } else {
        Some(host.to_lowercase())
    }
}
