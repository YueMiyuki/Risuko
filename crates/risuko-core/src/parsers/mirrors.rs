use std::collections::HashSet;

use risuko_http::Url;
use serde::{Deserialize, Serialize};

const STREAM_OR_INDEX_SUFFIXES: &[&str] = &[".m3u8", ".m3u", ".nzb"];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct MirrorList {
    pub uris: Vec<String>,
    pub rejected: Vec<String>,
}

pub fn is_mirror_url(candidate: &str) -> bool {
    is_plain_file_url(candidate.trim())
}

fn is_plain_file_url(uri: &str) -> bool {
    let Ok(parsed) = Url::parse(uri) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
        return false;
    }
    if risuko_engine::engine::media::is_media_uri(uri) {
        return false;
    }
    let path = parsed.path().to_ascii_lowercase();
    !STREAM_OR_INDEX_SUFFIXES
        .iter()
        .any(|suffix| path.ends_with(suffix))
}

fn lower_scheme(uri: &str) -> String {
    match uri.split_once(':') {
        Some((scheme, rest)) => format!("{}:{rest}", scheme.to_ascii_lowercase()),
        None => uri.to_string(),
    }
}

fn dedupe_key(token: &str) -> String {
    match Url::parse(token) {
        Ok(parsed) => parsed.as_str().to_string(),
        Err(_) => token.to_ascii_lowercase(),
    }
}

pub fn parse_mirror_list(text: &str) -> MirrorList {
    let mut uris = Vec::new();
    let mut rejected = Vec::new();
    let mut seen = HashSet::new();

    for token in text.split_whitespace() {
        if token.is_empty() {
            continue;
        }
        let key = dedupe_key(token);
        if !seen.insert(key) {
            continue;
        }
        let uri = lower_scheme(token);
        if is_plain_file_url(&uri) {
            uris.push(uri);
        } else {
            rejected.push(token.to_string());
        }
    }
    MirrorList { uris, rejected }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filters_plain_http_mirrors_and_rejects_streams_and_non_http() {
        let list = parse_mirror_list(
            "HTTPS://a.example/file.iso https://b.example/file.iso https://c.example/live.m3u8 ftp://d.example/file.iso",
        );
        assert_eq!(
            list.uris,
            vec!["https://a.example/file.iso", "https://b.example/file.iso"]
        );
        assert_eq!(
            list.rejected,
            vec!["https://c.example/live.m3u8", "ftp://d.example/file.iso"]
        );
    }

    #[test]
    fn mirror_url_rejects_streams_and_dedupe_preserves_path_and_query_case() {
        assert!(is_mirror_url("https://a.example/File.iso"));
        assert!(!is_mirror_url("https://a.example/live.m3u8"));
        assert!(!is_mirror_url("https://a.example/list.m3u"));
        assert!(!is_mirror_url("https://a.example/post.nzb?a=1"));

        let list = parse_mirror_list(
            "HTTPS://A.EXAMPLE/File.iso https://a.example/File.iso https://a.example/file.iso https://a.example/File.iso?Tok=A https://a.example/File.iso?Tok=a",
        );
        assert_eq!(
            list.uris,
            vec![
                "https://A.EXAMPLE/File.iso",
                "https://a.example/file.iso",
                "https://a.example/File.iso?Tok=A",
                "https://a.example/File.iso?Tok=a",
            ]
        );
    }
}
