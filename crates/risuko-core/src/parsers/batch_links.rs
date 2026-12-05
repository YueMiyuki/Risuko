use risuko_engine::engine::torrent::decode_thunder_uri;
use risuko_http::Url;
use serde::{Deserialize, Serialize};

use super::curl::{is_curl_command, join_curl_lines, parse_curl_command, ParsedCurlCommand};

pub const DEFAULT_CLIPBOARD_WATCH_EXTENSIONS: &[&str] = &[
    "zip", "rar", "7z", "tar", "gz", "tgz", "bz2", "xz", "zst", "iso", "img", "dmg", "pkg", "exe",
    "msi", "deb", "rpm", "appimage", "apk", "aab", "ipa", "mp4", "mkv", "avi", "mov", "wmv", "flv",
    "webm", "ts", "m3u8", "mp3", "flac", "wav", "aac", "ogg", "opus", "m4a", "pdf", "epub", "mobi",
    "doc", "docx", "xls", "xlsx", "ppt", "pptx", "torrent", "nzb", "meta4", "metalink",
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParsedTaskLink {
    pub uri: String,
    pub out: Option<String>,
    pub curl: Option<ParsedCurlCommand>,
}

pub fn split_task_links_with_renames(raw: &str) -> Vec<ParsedTaskLink> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Vec::new();
    }
    let normalized = join_curl_lines(trimmed);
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
        let decoded = decode_thunder_uri(line).unwrap_or_else(|| line.to_string());
        result.push(ParsedTaskLink {
            uri: decoded,
            out: None,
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

pub fn detect_uri_protocol(uri: &str) -> &'static str {
    let trimmed = uri.trim();
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("magnet:") {
        return "Magnet";
    }
    if lower.starts_with("ed2k://") {
        return "ED2K";
    }
    if lower.starts_with("thunder://")
        || lower.starts_with("flashget://")
        || lower.starts_with("qqdl://")
    {
        return "Thunder";
    }
    if lower.starts_with("sftp://") {
        return "SFTP";
    }
    if lower.starts_with("ftps://") {
        return "FTPS";
    }
    if lower.starts_with("ftp://") {
        return "FTP";
    }
    if lower.starts_with("adc://")
        || lower.starts_with("adcs://")
        || lower.starts_with("dchub://")
        || lower.starts_with("nmdc://")
    {
        return "ADC";
    }
    if lower.starts_with("gnutella:") || lower.starts_with("gnet:") {
        return "Gnutella";
    }
    if lower.starts_with("g2:") {
        return "G2";
    }
    let path_only = lower.split(['?', '#']).next().unwrap_or(&lower);
    if path_only.ends_with(".m3u8") || path_only.ends_with(".m3u") {
        return "M3U8";
    }
    if lower.contains("youtube.com/") || lower.contains("youtu.be/") {
        return "YouTube";
    }
    if lower.starts_with("https://") {
        return "HTTPS";
    }
    if lower.starts_with("http://") {
        return "HTTP";
    }
    "URI"
}

pub fn is_clipboard_download_candidate(text: &str, allowed_extensions: &[String]) -> bool {
    let trimmed = text.trim();
    if trimmed.is_empty() || trimmed.contains('\n') || trimmed.len() > 8192 {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower.starts_with("magnet:?xt=")
        || lower.starts_with("ed2k://|file|")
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
    if allowed_extensions.is_empty() {
        DEFAULT_CLIPBOARD_WATCH_EXTENSIONS.contains(&ext_lower.as_str())
    } else {
        allowed_extensions.iter().any(|e| {
            e.trim()
                .trim_start_matches('.')
                .eq_ignore_ascii_case(&ext_lower)
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_links_with_inline_rename_directives() {
        let input = "https://example.com/a.bin\nRename: custom-a.bin\nhttps://example.com/b.bin\nout=custom-b.bin";
        let links = split_task_links_with_renames(input);
        assert_eq!(links.len(), 2);
        assert_eq!(links[0].out.as_deref(), Some("custom-a.bin"));
        assert_eq!(links[1].out.as_deref(), Some("custom-b.bin"));
    }

    #[test]
    fn detects_protocols_and_clipboard_candidates() {
        assert_eq!(detect_uri_protocol("magnet:?xt=urn:btih:abc"), "Magnet");
        assert_eq!(detect_uri_protocol("https://x.com/live.m3u8?a=1"), "M3U8");
        assert_eq!(detect_uri_protocol("https://youtu.be/abc"), "YouTube");
        assert!(is_clipboard_download_candidate(
            "https://example.com/release.tar.gz",
            &[]
        ));
        assert!(!is_clipboard_download_candidate(
            "https://example.com/about",
            &[]
        ));
        assert!(is_clipboard_download_candidate(
            "magnet:?xt=urn:btih:1234",
            &[]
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
