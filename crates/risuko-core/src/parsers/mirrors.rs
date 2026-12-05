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
    let Ok(parsed) = Url::parse(candidate.trim()) else {
        return false;
    };
    matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_some()
}

fn is_plain_file_url(uri: &str) -> bool {
    let Ok(parsed) = Url::parse(uri) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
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

pub fn parse_mirror_list(text: &str) -> MirrorList {
    let mut uris = Vec::new();
    let mut rejected = Vec::new();
    let mut seen = HashSet::new();

    for token in text.split_whitespace() {
        let key = token.to_ascii_lowercase();
        if token.is_empty() || !seen.insert(key) {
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
}
