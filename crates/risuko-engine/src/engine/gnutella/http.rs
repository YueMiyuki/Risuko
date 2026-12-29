use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::time::timeout;
use tokio_util::sync::CancellationToken;

use super::link::{split_ip_port, SourceAddr};
use crate::engine::segmented::{Exit, RangeSet};

const MAX_HEAD: usize = 32 * 1024;
const MAX_TREE_URI: usize = 512;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
pub(super) const IDLE_TIMEOUT: Duration = Duration::from_secs(30);

pub(super) type Conn = BufReader<risuko_http::BoxedIo>;

pub(super) struct Head {
    pub status_line: String,
    pub code: u16,
    pub persistent: bool,
    pub content_length: Option<u64>,
    pub content_range: Option<(u64, u64, Option<u64>)>,
    pub chunked: bool,
    pub retry_after: Option<u64>,
    pub alternates: Vec<SourceAddr>,
    pub available: Option<RangeSet>,
    pub tree_uri: Option<String>,
}

fn parse_content_range(value: &str) -> Option<(u64, u64, Option<u64>)> {
    let (unit, spec) = value.trim().split_at_checked(5)?;
    if !unit.eq_ignore_ascii_case("bytes") {
        return None;
    }
    let spec = spec.trim_start();
    let (range, total) = spec.split_once('/')?;
    let (first, last) = range.split_once('-')?;
    Some((
        first.trim().parse().ok()?,
        last.trim().parse().ok()?,
        total.trim().parse().ok(),
    ))
}

fn parse_compact_alternates(value: &str, urn: &str) -> Vec<SourceAddr> {
    value
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty() && !item.contains('='))
        .filter_map(split_ip_port)
        .map(|(host, port)| SourceAddr::n2r(host, port, urn))
        .collect()
}

fn parse_url_alternates(value: &str, urn: &str) -> Vec<SourceAddr> {
    let wanted = urn.to_ascii_lowercase();
    value
        .split(',')
        .filter_map(|item| item.split_whitespace().next())
        .filter_map(|url| {
            let rest = url
                .strip_prefix("http://")
                .or_else(|| url.strip_prefix("HTTP://"))?;
            let (authority, target) = match rest.find('/') {
                Some(index) => rest.split_at(index),
                None => return None,
            };
            if !target.to_ascii_lowercase().contains(&wanted) {
                return None;
            }
            let (host, port) = split_ip_port(authority)?;
            Some(SourceAddr {
                host,
                port,
                target: target.to_string(),
            })
        })
        .collect()
}

fn parse_available_ranges(value: &str) -> Option<RangeSet> {
    let rest = value.trim();
    let rest = rest
        .strip_prefix("bytes")
        .or_else(|| rest.strip_prefix("Bytes"))?
        .trim_start()
        .trim_start_matches('=')
        .trim();
    let mut set = RangeSet::default();
    for item in rest
        .split(',')
        .map(str::trim)
        .filter(|item| !item.is_empty())
    {
        let (first, last) = item.split_once('-')?;
        let first: u64 = first.trim().parse().ok()?;
        let last: u64 = last.trim().parse().ok()?;
        if last < first {
            return None;
        }
        set.insert(first, last.checked_add(1)?);
    }
    Some(set)
}

fn tree_uri(value: &str) -> Option<String> {
    let value = value.trim();
    let usable = value.starts_with('/')
        && value.len() <= MAX_TREE_URI
        && value.bytes().all(|byte| byte.is_ascii_graphic());
    usable.then(|| value.to_string())
}

pub(super) fn parse_head(text: &str, urn: &str) -> Result<Head, String> {
    let mut lines = text.lines();
    let status_line = lines.next().unwrap_or("").trim().to_string();
    let mut tokens = status_line.split_whitespace();
    let version = tokens.next().unwrap_or("");
    let code = tokens
        .next()
        .and_then(|token| token.parse().ok())
        .ok_or_else(|| format!("HTTP: {status_line}"))?;
    let mut head = Head {
        persistent: version.eq_ignore_ascii_case("HTTP/1.1"),
        status_line,
        code,
        content_length: None,
        content_range: None,
        chunked: false,
        retry_after: None,
        alternates: Vec::new(),
        available: None,
        tree_uri: None,
    };
    for line in lines {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let value = value.trim();
        match name.trim().to_ascii_lowercase().as_str() {
            "content-length" => head.content_length = value.parse().ok(),
            "content-range" => head.content_range = parse_content_range(value),
            "transfer-encoding" => {
                head.chunked = value.to_ascii_lowercase().contains("chunked");
            }
            "connection" => {
                let value = value.to_ascii_lowercase();
                if value.contains("close") {
                    head.persistent = false;
                } else if value.contains("keep-alive") {
                    head.persistent = true;
                }
            }
            "retry-after" => head.retry_after = value.parse().ok(),
            "x-alt" => head.alternates.extend(parse_compact_alternates(value, urn)),
            "x-gnutella-alternate-location" | "alternate-location" | "alt-location" => {
                head.alternates.extend(parse_url_alternates(value, urn));
            }
            "x-available-ranges" => head.available = parse_available_ranges(value),
            "x-thex-uri" => {
                head.tree_uri = tree_uri(value.split(';').next().unwrap_or_default());
            }
            "x-tigertree-path" if head.tree_uri.is_none() => head.tree_uri = tree_uri(value),
            _ => {}
        }
    }
    Ok(head)
}

pub(super) async fn connect(
    proxy: &risuko_http::ProxyConnector,
    cancel: &CancellationToken,
    addr: &SourceAddr,
) -> Result<Conn, Exit> {
    let stream = tokio::select! {
        () = cancel.cancelled() => return Err(Exit::Cancelled),
        connected = timeout(CONNECT_TIMEOUT, proxy.connect_tcp(&addr.host, addr.port)) => connected
            .map_err(|_| Exit::Failed("peer connect timeout".into()))?
            .map_err(|error| Exit::Failed(format!("peer connect: {error}")))?,
    };
    Ok(BufReader::with_capacity(64 * 1024, stream))
}

pub(super) async fn read_head(conn: &mut Conn, cancel: &CancellationToken) -> Result<String, Exit> {
    let mut buf = Vec::new();
    let read = async {
        loop {
            let start = buf.len();
            let room = (MAX_HEAD + 1).saturating_sub(start) as u64;
            let n = (&mut *conn)
                .take(room)
                .read_until(b'\n', &mut buf)
                .await
                .map_err(|error| error.to_string())?;
            if buf.len() > MAX_HEAD {
                return Err("header too large".to_string());
            }
            if n == 0 {
                return Err("eof in headers".to_string());
            }
            if start > 0 && matches!(&buf[start..], b"\n" | b"\r\n") {
                return Ok(());
            }
        }
    };
    tokio::select! {
        () = cancel.cancelled() => return Err(Exit::Cancelled),
        done = timeout(IDLE_TIMEOUT, read) => done
            .map_err(|_| Exit::Failed("header read timeout".into()))?
            .map_err(Exit::Failed)?,
    }
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

pub(super) fn request(addr: &SourceAddr, target: &str, extra: &str) -> String {
    let host = if addr.host.contains(':') {
        format!("[{}]", addr.host)
    } else {
        addr.host.clone()
    };
    format!(
        "GET {target} HTTP/1.1\r\nHost: {host}:{}\r\nUser-Agent: {}\r\n{extra}Accept: */*\r\nConnection: Keep-Alive\r\n\r\n",
        addr.port,
        crate::engine::USER_AGENT,
    )
}

pub(super) async fn send(
    conn: &mut Conn,
    cancel: &CancellationToken,
    request: &str,
) -> Result<String, Exit> {
    conn.write_all(request.as_bytes())
        .await
        .map_err(|error| Exit::Failed(error.to_string()))?;
    read_head(conn, cancel).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peers_can_name_other_sources_in_both_header_forms() {
        let urn = "urn:sha1:PLSTQHKO5F2F5OJG6DNCKEXNV6YLQ47A";
        let compact = parse_compact_alternates(
            "tls=F, 1.2.3.4:5000 ,5.6.7.8,[2001:db8::1]:7000,host.example:1,9.9.9.9:0",
            urn,
        );
        assert_eq!(
            compact,
            vec![
                SourceAddr::n2r("1.2.3.4".into(), 5000, urn),
                SourceAddr::n2r("5.6.7.8".into(), 6346, urn),
                SourceAddr::n2r("2001:db8::1".into(), 7000, urn),
            ]
        );
        let urls = parse_url_alternates(
            "http://1.2.3.4:6346/uri-res/N2R?urn:sha1:plstqhko5f2f5ojg6dnckexnv6ylq47a 2002-04-30T08:30Z, http://5.6.7.8:6346/uri-res/N2R?urn:sha1:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA, http://host.example/uri-res/N2R?urn:sha1:PLSTQHKO5F2F5OJG6DNCKEXNV6YLQ47A, ftp://1.2.3.4/x",
            urn,
        );
        assert_eq!(urls.len(), 1);
        assert_eq!((urls[0].host.as_str(), urls[0].port), ("1.2.3.4", 6346));
        assert!(urls[0].target.starts_with("/uri-res/N2R?urn:sha1:"));
    }

    #[test]
    fn available_ranges_are_read_as_inclusive_byte_ranges() {
        assert_eq!(
            parse_available_ranges("bytes 0-9, 20-29").unwrap().pairs(),
            [(0, 10), (20, 30)]
        );
        assert_eq!(
            parse_available_ranges("bytes=5-5").unwrap().pairs(),
            [(5, 6)]
        );
        assert!(parse_available_ranges("bytes").unwrap().is_empty());
        assert_eq!(parse_available_ranges("bytes 9-1"), None);
        assert_eq!(parse_available_ranges("items 0-9"), None);
    }

    #[test]
    fn a_peer_can_say_where_its_hash_tree_is() {
        let urn = "urn:sha1:ABC";
        let thex = parse_head(
            "HTTP/1.1 206 Partial Content\r\nX-Thex-URI: /uri-res/N2X?urn:sha1:ABC;ROOTHASH\r\n\r\n",
            urn,
        )
        .unwrap();
        assert_eq!(thex.tree_uri.as_deref(), Some("/uri-res/N2X?urn:sha1:ABC"));
        let path = parse_head(
            "HTTP/1.1 206 Partial Content\r\nX-TigerTree-Path: /gnutella/tigertree/v3?urn:tree:tiger/:R\r\n\r\n",
            urn,
        )
        .unwrap();
        assert_eq!(
            path.tree_uri.as_deref(),
            Some("/gnutella/tigertree/v3?urn:tree:tiger/:R")
        );
        for elsewhere in [
            "X-Thex-URI: http://other.example/tree;R",
            "X-Thex-URI: /a b;R",
            "X-TigerTree-Path: tree",
        ] {
            let head = parse_head(&format!("HTTP/1.1 200 OK\r\n{elsewhere}\r\n\r\n"), urn).unwrap();
            assert_eq!(head.tree_uri, None, "{elsewhere}");
        }
    }

    #[test]
    fn a_request_is_sent_byte_for_byte_as_before() {
        let addr = SourceAddr::n2r("::1".into(), 6346, "urn:sha1:A");
        assert_eq!(
            request(&addr, &addr.target, "Range: bytes=0-1\r\n"),
            format!(
                "GET /uri-res/N2R?urn:sha1:A HTTP/1.1\r\nHost: [::1]:6346\r\nUser-Agent: {}\r\nRange: bytes=0-1\r\nAccept: */*\r\nConnection: Keep-Alive\r\n\r\n",
                crate::engine::USER_AGENT
            )
        );
    }

    #[test]
    fn content_ranges_are_read_in_bytes_only() {
        assert_eq!(parse_content_range("bytes 5-9/10"), Some((5, 9, Some(10))));
        assert_eq!(parse_content_range("Bytes 5-9/*"), Some((5, 9, None)));
        assert_eq!(parse_content_range("items 5-9/10"), None);
        assert_eq!(parse_content_range("by"), None);
    }
}
