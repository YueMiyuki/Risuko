use risuko_http::header::{
    HeaderMap, HeaderValue, CONTENT_ENCODING, CONTENT_RANGE, CONTENT_TYPE, ETAG, IF_MATCH,
    IF_UNMODIFIED_SINCE, LAST_MODIFIED,
};
use risuko_http::{RequestBuilder, Response};

use tokio_util::sync::CancellationToken;

use super::error::HttpError;
use super::transfer::within;
use crate::engine::util::redact_url;

pub(super) fn text(headers: &HeaderMap, name: impl AsRef<str>) -> Option<&str> {
    headers
        .get(name.as_ref())
        .and_then(|value| value.to_str().ok())
}

pub(super) fn owned(headers: &HeaderMap, name: impl AsRef<str>) -> Option<String> {
    text(headers, name).map(str::to_string)
}

pub(super) fn etag(headers: &HeaderMap) -> Option<String> {
    owned(headers, ETAG)
}

pub(super) fn last_modified(headers: &HeaderMap) -> Option<String> {
    owned(headers, LAST_MODIFIED)
}

pub(super) fn media_type(headers: &HeaderMap) -> Option<String> {
    let mime = text(headers, CONTENT_TYPE)?.split(';').next()?.trim();
    (!mime.is_empty()).then(|| mime.to_ascii_lowercase())
}

pub(super) fn coding(headers: &HeaderMap) -> Option<&str> {
    text(headers, CONTENT_ENCODING)
        .map(str::trim)
        .filter(|coding| !coding.is_empty() && !coding.eq_ignore_ascii_case("identity"))
}

pub(super) fn is_strong_etag(tag: &str) -> bool {
    tag.len() >= 2 && tag.starts_with('"') && tag.ends_with('"')
}

pub(super) fn strong(etag: Option<&str>) -> Option<&str> {
    etag.filter(|tag| is_strong_etag(tag))
}

pub(super) fn etag_differs(headers: &HeaderMap, expected: Option<&str>) -> bool {
    matches!(
        (strong(expected), text(headers, ETAG)),
        (Some(expected), Some(actual)) if actual != expected
    )
}

pub(super) fn with_validators(
    request: RequestBuilder,
    etag: Option<&str>,
    last_modified: Option<&str>,
) -> RequestBuilder {
    let (name, value) = match (strong(etag), last_modified) {
        (Some(etag), _) => (IF_MATCH, etag),
        (None, Some(last_modified)) => (IF_UNMODIFIED_SINCE, last_modified),
        (None, None) => return request,
    };
    match HeaderValue::from_str(value) {
        Ok(value) => request.header(name, value),
        Err(_) => request,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(super) struct ContentRange {
    pub start: u64,
    pub end: u64,
    pub total: Option<u64>,
}

pub(super) fn content_range(headers: &HeaderMap) -> Option<ContentRange> {
    parse_content_range(text(headers, CONTENT_RANGE)?)
}

fn parse_content_range(value: &str) -> Option<ContentRange> {
    let (unit, rest) = value.trim().split_once(' ')?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let (span, total) = rest.trim().split_once('/')?;
    let (start, end) = span.split_once('-')?;
    let start = start.trim().parse().ok()?;
    let end = end.trim().parse().ok()?;
    let total = match total.trim() {
        "*" => None,
        total => Some(total.parse().ok()?),
    };
    (end >= start).then_some(ContentRange { start, end, total })
}

pub(super) fn unsatisfied_total(headers: &HeaderMap) -> Option<u64> {
    let value = text(headers, CONTENT_RANGE)?.trim();
    let rest = value
        .strip_prefix("bytes")?
        .trim_start()
        .strip_prefix("*/")?;
    rest.trim().parse().ok()
}

fn is_cloudflare_block(headers: &HeaderMap, status: u16) -> bool {
    let has = |name: &str, word: &str| {
        text(headers, name).is_some_and(|value| value.to_ascii_lowercase().contains(word))
    };
    matches!(status, 403 | 429 | 503)
        && (headers.contains_key("cf-ray")
            || has("server", "cloudflare")
            || has("cf-mitigated", "challenge"))
}

// Turns a Cloudflare challenge into its error, so that the task can ask for new cookies
pub(super) async fn refuse_cloudflare(
    response: Response,
    uri: &str,
    cancel: &CancellationToken,
) -> Result<Response, HttpError> {
    let status = response.status().as_u16();
    if !is_cloudflare_block(response.headers(), status) {
        return Ok(response);
    }
    let header = |name: &str| owned(response.headers(), name).unwrap_or_default();
    tracing::warn!(
        "Cloudflare blocked {}: status={status} cf-ray={} cf-mitigated={}",
        redact_url(uri),
        header("cf-ray"),
        header("cf-mitigated"),
    );
    let host = url::Url::parse(uri)
        .ok()
        .and_then(|url| url.host_str().map(str::to_string))
        .unwrap_or_else(|| "unknown".to_string());
    drain(response, cancel).await;
    Err(HttpError::Cloudflare { host, status })
}

pub(super) async fn drain(response: Response, cancel: &CancellationToken) {
    const LIMIT: std::time::Duration = std::time::Duration::from_secs(10);
    let _ = within(Some(LIMIT), cancel, response.bytes_limited(64 << 10)).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        pairs
            .iter()
            .map(|(name, value)| {
                (
                    risuko_http::header::HeaderName::from_static(name),
                    HeaderValue::from_str(value).unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn content_ranges_are_parsed_strictly() {
        let range = |start, end, total| Some(ContentRange { start, end, total });
        assert_eq!(
            parse_content_range("bytes 0-99/200"),
            range(0, 99, Some(200))
        );
        assert_eq!(parse_content_range("Bytes 5-9/*"), range(5, 9, None));
        for bad in ["bytes 9-5/10", "items 0-1/2", "bytes */10", "bytes 0-1/x"] {
            assert_eq!(parse_content_range(bad), None, "{bad}");
        }
        let star = headers(&[("content-range", "bytes */1234")]);
        assert_eq!(unsatisfied_total(&star), Some(1234));
    }

    #[test]
    fn only_matching_strong_etags_allow_a_resume() {
        let answer = headers(&[("etag", "\"v2\"")]);
        assert!(etag_differs(&answer, Some("\"v1\"")));
        assert!(!etag_differs(&answer, Some("\"v2\"")));
        assert!(!etag_differs(&answer, Some("W/\"v1\"")));
        assert!(!etag_differs(&headers(&[]), Some("\"v1\"")));
        assert!(!is_strong_etag("W/\"v1\"") && !is_strong_etag("v1"));
    }

    #[test]
    fn cloudflare_is_told_apart_from_a_plain_refusal() {
        assert!(is_cloudflare_block(&headers(&[("cf-ray", "1")]), 403));
        assert!(is_cloudflare_block(
            &headers(&[("server", "Cloudflare")]),
            503
        ));
        assert!(is_cloudflare_block(
            &headers(&[("cf-mitigated", "challenge")]),
            429
        ));
        assert!(!is_cloudflare_block(&headers(&[("cf-ray", "1")]), 200));
        assert!(!is_cloudflare_block(&headers(&[("server", "nginx")]), 403));
    }
}
