use risuko_engine::engine::torrent::decode_thunder_uri;
use risuko_http::Url;
use serde::{Deserialize, Serialize};

use super::curl::{is_curl_command, join_curl_lines, parse_curl_command, ParsedCurlCommand};

pub const DEFAULT_CLIPBOARD_WATCH_EXTENSIONS: &[&str] = &[
    "zip", "7z", "rar", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso", "img", "dmg", "pkg", "exe",
    "msi", "apk", "apks", "xapk", "deb", "rpm", "appimage", "bin", "mp4", "mkv", "avi", "mov",
    "webm", "flv", "wmv", "m4v", "mp3", "flac", "wav", "m4a", "aac", "ogg", "opus", "pdf", "epub",
    "mobi", "azw3", "docx", "xlsx", "pptx", "odt", "jar", "torrent", "meta4", "metalink",
];

pub const MEDIA_HOST_SUFFIXES: &[&str] = &[
    "youtube.com",
    "youtu.be",
    "youtube-nocookie.com",
    "twitch.tv",
    "vimeo.com",
    "dailymotion.com",
    "dai.ly",
    "bilibili.com",
    "b23.tv",
    "nicovideo.jp",
    "tiktok.com",
    "twitter.com",
    "x.com",
    "instagram.com",
    "facebook.com",
    "fb.watch",
    "reddit.com",
    "redd.it",
    "soundcloud.com",
    "bandcamp.com",
    "streamable.com",
    "rumble.com",
    "odysee.com",
    "bitchute.com",
    "ted.com",
    "vk.com",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedTaskLink {
    pub uri: String,
    pub out: Option<String>,
    pub curl: Option<ParsedCurlCommand>,
}

fn join_backslash_continuations(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let bytes = raw.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\\' {
            if i + 2 < bytes.len() && bytes[i + 1] == b'\r' && bytes[i + 2] == b'\n' {
                out.push(' ');
                i += 3;
                continue;
            }
            if i + 1 < bytes.len() && (bytes[i + 1] == b'\n' || bytes[i + 1] == b'\r') {
                out.push(' ');
                i += 2;
                continue;
            }
        }
        let ch = raw[i..].chars().next().unwrap_or('\0');
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

fn split_inline_rename(line: &str) -> (&str, Option<String>) {
    let bytes = line.as_bytes();
    let mut pos = 0;
    let mut found_idx = None;
    while pos + 7 < bytes.len() {
        if bytes[pos].is_ascii_whitespace() {
            let mut next = pos;
            while next < bytes.len() && bytes[next].is_ascii_whitespace() {
                next += 1;
            }
            if line
                .get(next..next + 7)
                .is_some_and(|s| s.eq_ignore_ascii_case("rename:"))
            {
                let after = line[next + 7..].trim();
                if !after.is_empty() && !after.chars().next().is_some_and(char::is_whitespace) {
                    found_idx = Some((pos, after));
                }
            }
        }
        pos += 1;
    }
    if let Some((split_at, raw_name)) = found_idx {
        let uri_part = line[..split_at].trim();
        if !uri_part.is_empty() && is_safe_rename_filename(raw_name) {
            return (uri_part, Some(raw_name.to_string()));
        }
    }
    (line, None)
}

pub fn split_task_links_with_renames(raw: &str) -> Vec<ParsedTaskLink> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let normalized = if trimmed.lines().any(is_curl_command) {
        join_curl_lines(trimmed)
    } else {
        join_backslash_continuations(trimmed)
    };
    if !normalized.contains('\n') && is_curl_command(&normalized) {
        if let Some(parsed) = parse_curl_command(&normalized) {
            return vec![ParsedTaskLink {
                uri: parsed.uri.clone(),
                out: parsed.out.clone(),
                curl: Some(parsed),
            }];
        }
    }

    let mut result: Vec<ParsedTaskLink> = Vec::new();
    for line in normalized.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if is_curl_command(line) {
            if let Some(parsed) = parse_curl_command(line) {
                result.push(ParsedTaskLink {
                    uri: parsed.uri.clone(),
                    out: parsed.out.clone(),
                    curl: Some(parsed),
                });
                continue;
            }
        }
        if let Some(rename) = parse_rename_directive(line) {
            if let Some(last) = result.last_mut() {
                if !rename.is_empty() {
                    last.out = Some(rename);
                }
            }
            continue;
        }
        let (uri_part, inline_out) = split_inline_rename(line);
        let decoded = decode_thunder_uri(uri_part).unwrap_or_else(|| uri_part.to_string());
        result.push(ParsedTaskLink {
            uri: decoded,
            out: inline_out,
            curl: None,
        });
    }
    result
}

fn is_safe_rename_filename(name: &str) -> bool {
    if name.is_empty() || name == "." || name == ".." {
        return false;
    }
    if name.contains(['/', '\\', ':']) || name.chars().any(char::is_control) {
        return false;
    }
    if name.contains("..") && name.chars().all(|c| c == '.' || c.is_whitespace()) {
        return false;
    }
    if cfg!(windows) && name.ends_with(['.', ' ']) {
        return false;
    }
    !risuko_util::is_windows_device_name(name)
}

fn parse_rename_directive(line: &str) -> Option<String> {
    let lower = line.to_ascii_lowercase();
    let raw = if lower.starts_with("out=") {
        line[4..].trim()
    } else if lower.starts_with("rename:") || lower.starts_with("rename=") {
        line[7..].trim()
    } else {
        return None;
    };
    is_safe_rename_filename(raw).then(|| raw.to_string())
}

fn hostname_of(uri: &str) -> Option<String> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    let has_scheme = trimmed.split_once("://").is_some_and(|(s, _)| {
        let mut chars = s.chars();
        chars.next().is_some_and(|c| c.is_ascii_alphabetic())
            && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
    });
    let with_scheme = if has_scheme {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let parsed = Url::parse(&with_scheme).ok()?;
    parsed.host_str().map(|h| h.to_ascii_lowercase())
}

pub fn is_youtube_uri(uri: &str) -> bool {
    let Some(host) = hostname_of(uri) else {
        return false;
    };
    host == "youtu.be"
        || host == "youtube.com"
        || host == "youtube-nocookie.com"
        || host.ends_with(".youtube.com")
        || host.ends_with(".youtube-nocookie.com")
}

pub fn is_media_uri(uri: &str) -> bool {
    let lower = uri.trim().to_ascii_lowercase();
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return false;
    }
    let Some(host) = hostname_of(uri) else {
        return false;
    };
    MEDIA_HOST_SUFFIXES
        .iter()
        .any(|suffix| host == *suffix || host.ends_with(&format!(".{suffix}")))
}

pub fn is_m3u8_uri(uri: &str) -> bool {
    let lower = uri.trim().to_ascii_lowercase();
    let path_only = lower
        .split('#')
        .next()
        .unwrap_or(&lower)
        .split('?')
        .next()
        .unwrap_or(&lower);
    path_only.ends_with(".m3u8") || path_only.ends_with(".m3u")
}

pub fn detect_uri_protocol_opt(uri: &str) -> Option<&'static str> {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return None;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("magnet:") {
        return Some("Magnet");
    }
    if lower.starts_with("ed2k:") {
        return Some("ED2K");
    }
    if lower.starts_with("slsk://") {
        return Some("Soulseek");
    }
    if lower.starts_with("adc:")
        || lower.starts_with("adcs:")
        || lower.starts_with("dchub:")
        || lower.starts_with("nmdc:")
    {
        return Some("ADC / Direct Connect");
    }
    if lower.starts_with("gnutella:") || lower.starts_with("gnet:") {
        return Some("Gnutella");
    }
    if lower.starts_with("g2:") {
        return Some("Gnutella2 (G2)");
    }
    if lower.starts_with("thunder:") || lower.starts_with("flashget:") || lower.starts_with("qqdl:")
    {
        return Some("Thunder");
    }
    if lower.starts_with("sftp://") {
        return Some("SFTP");
    }
    if lower.starts_with("ftps://") {
        return Some("FTPS");
    }
    if lower.starts_with("ftp://") {
        return Some("FTP");
    }
    if is_youtube_uri(trimmed) {
        return Some("YouTube");
    }
    if is_media_uri(trimmed) {
        return Some("Media (yt-dlp)");
    }
    if is_m3u8_uri(trimmed) {
        return Some("M3U8 / HLS");
    }
    if lower.starts_with("https://") {
        return Some("HTTPS");
    }
    if lower.starts_with("http://") {
        return Some("HTTP");
    }
    None
}

pub fn is_clipboard_download_candidate_with_config(
    text: &str,
    allowed_extensions: Option<&[String]>,
) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.contains('\n') || trimmed.len() > 8192 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("magnet:")
        || lower.starts_with("ed2k://")
        || lower.starts_with("slsk://")
        || lower.starts_with("adc://")
        || lower.starts_with("adcs://")
        || lower.starts_with("dchub://")
        || lower.starts_with("nmdc://")
        || lower.starts_with("gnutella:")
        || lower.starts_with("gnet:")
        || lower.starts_with("g2:")
        || lower.starts_with("thunder://")
        || lower.starts_with("flashget://")
        || lower.starts_with("qqdl://")
        || lower.starts_with("ftp://")
        || lower.starts_with("ftps://")
        || lower.starts_with("sftp://")
    {
        return true;
    }
    if !lower.starts_with("http://") && !lower.starts_with("https://") {
        return false;
    }
    if is_media_uri(trimmed) {
        return false;
    }
    if is_m3u8_uri(trimmed) {
        return true;
    }
    let Ok(url) = Url::parse(trimmed) else {
        return false;
    };
    let last_segment = url
        .path_segments()
        .and_then(|mut s| s.next_back())
        .unwrap_or("");
    let Some((_, ext)) = last_segment.rsplit_once('.') else {
        return false;
    };
    let ext_lower = ext.to_ascii_lowercase();
    match allowed_extensions {
        None => DEFAULT_CLIPBOARD_WATCH_EXTENSIONS.contains(&ext_lower.as_str()),
        Some(list) => list.iter().any(|e| {
            e.trim()
                .trim_start_matches('.')
                .eq_ignore_ascii_case(&ext_lower)
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_links_with_inline_and_same_line_rename_directives() {
        let input = "https://example.com/a.bin Rename: custom-a.bin\nhttps://example.com/b.bin\nout=custom-b.bin";
        let links = split_task_links_with_renames(input);
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].uri, "https://example.com/a.bin");
        assert_eq!(links[0].out.as_deref(), Some("custom-a.bin"));
        assert_eq!(links[1].uri, "https://example.com/b.bin");
        assert_eq!(links[1].out.as_deref(), Some("custom-b.bin"));
    }

    #[test]
    fn detects_protocols_and_clipboard_candidates() {
        assert_eq!(
            detect_uri_protocol_opt("magnet:?xt=urn:btih:abc"),
            Some("Magnet")
        );
        assert_eq!(
            detect_uri_protocol_opt("https://x.com/live.m3u8?a=1"),
            Some("Media (yt-dlp)")
        );
        assert_eq!(
            detect_uri_protocol_opt("https://cdn.example.com/live.m3u8?a=1"),
            Some("M3U8 / HLS")
        );
        assert_eq!(
            detect_uri_protocol_opt("https://youtu.be/abc"),
            Some("YouTube")
        );
        assert_eq!(
            detect_uri_protocol_opt("https://www.youtube-nocookie.com/embed/abc"),
            Some("YouTube")
        );
        assert_eq!(
            detect_uri_protocol_opt("https://vimeo.com/12345"),
            Some("Media (yt-dlp)")
        );
        assert_eq!(
            detect_uri_protocol_opt("adc://hub.example:1511"),
            Some("ADC / Direct Connect")
        );
        assert_eq!(
            detect_uri_protocol_opt("slsk://bob/Music/a.mp3"),
            Some("Soulseek")
        );
        assert_eq!(
            detect_uri_protocol_opt("g2:?xt=urn:sha1:abc"),
            Some("Gnutella2 (G2)")
        );
        assert!(is_clipboard_download_candidate_with_config(
            "https://example.com/release.tar.gz",
            None
        ));
        assert!(!is_clipboard_download_candidate_with_config(
            "https://example.com/release.tar.gz",
            Some(&[])
        ));
        assert!(!is_clipboard_download_candidate_with_config(
            "https://www.youtube.com/watch?v=123.mp4",
            None
        ));
        assert!(is_clipboard_download_candidate_with_config(
            "magnet:?dn=test&xt=urn:btih:1234",
            Some(&[])
        ));
        assert!(is_clipboard_download_candidate_with_config(
            "adc://hub.example:1511",
            Some(&[])
        ));
    }

    #[test]
    fn parses_multiple_pasted_curl_commands_without_leaking_headers() {
        let input =
            "curl 'https://a.example/one.zip' -H 'Cookie: a=1' -H 'Referer: https://a.example/'\n\
                     curl 'https://b.example/two.zip' -H 'Cookie: b=2'";
        let links = split_task_links_with_renames(input);
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].uri, "https://a.example/one.zip");
        assert_eq!(
            links[0].curl.as_ref().unwrap().headers.cookie.as_deref(),
            Some("a=1")
        );
        assert_eq!(
            links[0].curl.as_ref().unwrap().headers.referer.as_deref(),
            Some("https://a.example/")
        );
        assert_eq!(links[1].uri, "https://b.example/two.zip");
        assert_eq!(
            links[1].curl.as_ref().unwrap().headers.cookie.as_deref(),
            Some("b=2")
        );
        assert_eq!(links[1].curl.as_ref().unwrap().headers.referer, None);
    }
}
