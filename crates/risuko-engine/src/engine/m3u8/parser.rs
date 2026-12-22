use tokio_util::sync::CancellationToken;
use url::Url;

use super::download::RequestHeaders;

#[derive(Clone)]
pub enum ParsedPlaylist {
    Master {
        variants: Vec<Variant>,
    },
    Media {
        segments: Vec<Segment>,
        media_sequence: u64,
        end_list: bool,
    },
}

#[derive(Clone)]
pub struct Variant {
    pub bandwidth: u64,
    pub url: String,
    pub separate_audio: bool,
}

#[derive(Clone)]
pub struct Segment {
    pub url: String,
    pub byte_range: Option<ByteRange>,
    pub encryption: Option<EncryptionInfo>,
}

#[derive(Clone)]
pub struct ByteRange {
    pub length: u64,
    pub offset: u64,
}

#[derive(Clone)]
pub struct EncryptionInfo {
    pub method: String,
    pub key_uri: String,
    pub iv: Option<Vec<u8>>,
}

pub fn is_m3u8_uri(uri: &str) -> bool {
    let trimmed = uri.trim();
    if trimmed.is_empty() {
        return false;
    }

    if let Ok(parsed) = Url::parse(trimmed) {
        let path = parsed.path().to_lowercase();
        return path.ends_with(".m3u8") || path.ends_with(".m3u");
    }

    let lower = trimmed.to_lowercase();
    let path = lower.split('?').next().unwrap_or(&lower);
    let path = path.split('#').next().unwrap_or(path);
    path.ends_with(".m3u8") || path.ends_with(".m3u")
}

pub fn resolve_segment_url(base_url: &str, segment_uri: &str) -> Result<String, String> {
    let base = Url::parse(base_url).map_err(|e| format!("Invalid base URL: {e}"))?;
    let resolved = base
        .join(segment_uri)
        .map_err(|e| format!("Failed to resolve segment URL: {e}"))?;
    Ok(resolved.to_string())
}

const PLAYLIST_FETCH_ATTEMPTS: u32 = 3;
const PLAYLIST_OFFLINE_ATTEMPTS: u32 = 5;
const MAX_PLAYLIST_BYTES: usize = 4 * 1024 * 1024;
const PLAYLIST_FETCH_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);

#[derive(Debug)]
enum FetchError {
    Network(String),
    Other(String),
}

pub(super) fn waiting_can_help(error: &risuko_http::Error) -> bool {
    use risuko_http::Error;
    match error {
        Error::Url(_)
        | Error::Builder(_)
        | Error::Redirect(_)
        | Error::ProxyAuthentication(_)
        | Error::Socks5Required => false,
        Error::Tls(message) => !message.contains("certificate"),
        _ => true,
    }
}

// A new task fails quickly on a bad link, one that has data waits for a lost network
fn retry_after(error: &FetchError, attempt: u32, has_data: bool) -> Option<std::time::Duration> {
    match error {
        FetchError::Network(_) if has_data => (attempt < PLAYLIST_OFFLINE_ATTEMPTS)
            .then(|| std::time::Duration::from_secs(1 << attempt)),
        FetchError::Network(_) | FetchError::Other(_) => (attempt < PLAYLIST_FETCH_ATTEMPTS)
            .then(|| std::time::Duration::from_millis(500 * u64::from(attempt))),
    }
}

pub(super) async fn fetch_and_parse_playlist(
    url: &str,
    client: &risuko_http::Client,
    headers: &RequestHeaders,
    has_data: bool,
    cancel_token: &CancellationToken,
) -> Result<ParsedPlaylist, String> {
    let mut attempt = 0;
    loop {
        attempt += 1;
        let fetched = tokio::select! {
            fetched = fetch_playlist_bytes(url, client, headers) => fetched,
            _ = cancel_token.cancelled() => return Err("cancelled".to_string()),
        };
        let error = match fetched {
            Ok(bytes) => return parse_playlist_bytes(&bytes, url),
            Err(error) => error,
        };
        let Some(delay) = retry_after(&error, attempt, has_data) else {
            let (FetchError::Network(message) | FetchError::Other(message)) = error;
            return Err(message);
        };
        tokio::select! {
            _ = tokio::time::sleep(delay) => {}
            _ = cancel_token.cancelled() => return Err("cancelled".to_string()),
        }
    }
}

async fn fetch_playlist_bytes(
    url: &str,
    client: &risuko_http::Client,
    headers: &RequestHeaders,
) -> Result<Vec<u8>, FetchError> {
    let fetch = async {
        let resp = client
            .get(url)
            .headers(headers.for_url(url))
            .send()
            .await
            .map_err(|e| {
                let message = format!("Failed to fetch playlist: {e}");
                match waiting_can_help(&e) {
                    true => FetchError::Network(message),
                    false => FetchError::Other(message),
                }
            })?;

        if !resp.status().is_success() {
            return Err(FetchError::Other(format!(
                "Playlist fetch failed with status {}",
                resp.status()
            )));
        }

        resp.bytes_limited(MAX_PLAYLIST_BYTES)
            .await
            .map(|b| b.to_vec())
            .map_err(|e| {
                let message = format!("Failed to read playlist body: {e}");
                match e {
                    risuko_http::Error::Body(_) => FetchError::Other(message),
                    _ => FetchError::Network(message),
                }
            })
    };
    tokio::time::timeout(PLAYLIST_FETCH_TIMEOUT, fetch)
        .await
        .map_err(|_| FetchError::Network("Playlist fetch timed out".to_string()))?
}

fn parse_playlist_bytes(bytes: &[u8], base_url: &str) -> Result<ParsedPlaylist, String> {
    let text = std::str::from_utf8(bytes)
        .map_err(|e| format!("Failed to parse M3U8 playlist: invalid UTF-8: {e}"))?;
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let lines: Vec<&str> = text.lines().map(str::trim).collect();
    if !lines.iter().any(|l| !l.is_empty() && *l == "#EXTM3U") {
        return Err("Failed to parse M3U8 playlist: missing #EXTM3U header".to_string());
    }

    let is_master = lines.iter().any(|l| {
        l.starts_with("#EXT-X-STREAM-INF:") || l.starts_with("#EXT-X-I-FRAME-STREAM-INF:")
    });

    if is_master {
        let mut audio_groups: Vec<String> = Vec::new();
        for line in &lines {
            if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA:") {
                let attrs = parse_attr_list(rest);
                let is_audio =
                    attr_value(&attrs, "TYPE").is_some_and(|v| v.eq_ignore_ascii_case("AUDIO"));
                if is_audio && attr_value(&attrs, "URI").is_some_and(|u| !u.is_empty()) {
                    if let Some(group) = attr_value(&attrs, "GROUP-ID") {
                        audio_groups.push(group.to_string());
                    }
                }
            }
        }

        let mut variants = Vec::new();
        let mut pending: Option<(u64, Option<String>)> = None;
        for line in &lines {
            if line.is_empty() {
                continue;
            }
            if let Some(rest) = line.strip_prefix("#EXT-X-STREAM-INF:") {
                let attrs = parse_attr_list(rest);
                let bandwidth = attr_value(&attrs, "BANDWIDTH")
                    .and_then(|v| v.parse::<u64>().ok())
                    .unwrap_or(0);
                let audio = attr_value(&attrs, "AUDIO").map(str::to_string);
                pending = Some((bandwidth, audio));
            } else if line.starts_with('#') {
                continue;
            } else if let Some((bandwidth, audio)) = pending.take() {
                let separate_audio = audio
                    .as_deref()
                    .is_some_and(|group| audio_groups.iter().any(|g| g == group));
                let url = resolve_segment_url(base_url, line).unwrap_or_else(|_| line.to_string());
                variants.push(Variant {
                    bandwidth,
                    url,
                    separate_audio,
                });
            }
        }

        return Ok(ParsedPlaylist::Master { variants });
    }

    let mut media_sequence: u64 = 0;
    let mut end_list = false;
    let mut current_encryption: Option<EncryptionInfo> = None;
    let mut pending_byte_range: Option<(u64, Option<u64>)> = None;
    let mut byte_range_offset: u64 = 0;
    let mut byte_range_url = String::new();
    let mut segments = Vec::new();

    for line in &lines {
        if line.is_empty() {
            continue;
        }
        if line.starts_with("#EXT-X-MAP:") {
            return Err("fMP4/CMAF HLS playlists (EXT-X-MAP) are not supported".to_string());
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-MEDIA-SEQUENCE:") {
            if let Ok(seq) = rest.trim().parse::<u64>() {
                media_sequence = seq;
            }
            continue;
        }
        if *line == "#EXT-X-ENDLIST" {
            end_list = true;
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-KEY:") {
            current_encryption = parse_key_attrs(rest, base_url)?;
            continue;
        }
        if let Some(rest) = line.strip_prefix("#EXT-X-BYTERANGE:") {
            pending_byte_range = parse_byte_range(rest.trim());
            continue;
        }
        if line.starts_with('#') {
            continue;
        }

        let url = resolve_segment_url(base_url, line).unwrap_or_else(|_| line.to_string());
        if byte_range_url != url {
            byte_range_offset = 0;
            byte_range_url = url.clone();
        }
        let byte_range = pending_byte_range.take().map(|(length, explicit_offset)| {
            let offset = explicit_offset.unwrap_or(byte_range_offset);
            byte_range_offset = offset.saturating_add(length);
            ByteRange { length, offset }
        });
        segments.push(Segment {
            url,
            byte_range,
            encryption: current_encryption.clone(),
        });
    }

    Ok(ParsedPlaylist::Media {
        segments,
        media_sequence,
        end_list,
    })
}

fn parse_attr_list(input: &str) -> Vec<(&str, &str)> {
    let mut out = Vec::new();
    let bytes = input.as_bytes();
    let mut start = 0;
    let mut in_quotes = false;
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => in_quotes = !in_quotes,
            b',' if !in_quotes => {
                if let Some((k, v)) = split_attr(&input[start..i]) {
                    out.push((k, v));
                }
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < input.len() {
        if let Some((k, v)) = split_attr(&input[start..]) {
            out.push((k, v));
        }
    }
    out
}

fn split_attr(pair: &str) -> Option<(&str, &str)> {
    let (k, v) = pair.split_once('=')?;
    let key = k.trim();
    let mut val = v.trim();
    if val.len() >= 2 && val.starts_with('"') && val.ends_with('"') {
        val = &val[1..val.len() - 1];
    }
    Some((key, val))
}

fn attr_value<'a>(attrs: &[(&'a str, &'a str)], name: &str) -> Option<&'a str> {
    attrs
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| *v)
}

fn parse_byte_range(raw: &str) -> Option<(u64, Option<u64>)> {
    match raw.split_once('@') {
        Some((len, off)) => Some((len.trim().parse().ok()?, Some(off.trim().parse().ok()?))),
        None => Some((raw.trim().parse().ok()?, None)),
    }
}

fn parse_key_attrs(input: &str, base_url: &str) -> Result<Option<EncryptionInfo>, String> {
    let attrs = parse_attr_list(input);
    let method = attr_value(&attrs, "METHOD").unwrap_or("NONE");
    let format = attr_value(&attrs, "KEYFORMAT").unwrap_or("identity");
    if method.eq_ignore_ascii_case("NONE") {
        return Ok(None);
    }
    if method.eq_ignore_ascii_case("AES-128") {
        if !format.eq_ignore_ascii_case("identity") {
            return Err(format!(
                "Unsupported HLS encryption AES-128 with KEYFORMAT {format}"
            ));
        }
        let Some(key_uri) = attr_value(&attrs, "URI").filter(|u| !u.is_empty()) else {
            return Err("Unsupported HLS encryption: AES-128 key has no URI".to_string());
        };
        let iv = match attr_value(&attrs, "IV") {
            Some(iv_str) => match parse_hex_iv(iv_str) {
                Some(bytes) => Some(bytes),
                None => {
                    return Err(
                        "Unsupported HLS encryption: AES-128 key has an invalid IV".to_string()
                    );
                }
            },
            None => None,
        };
        let resolved_uri =
            resolve_segment_url(base_url, key_uri).unwrap_or_else(|_| key_uri.to_string());
        return Ok(Some(EncryptionInfo {
            method: "AES-128".to_string(),
            key_uri: resolved_uri,
            iv,
        }));
    }
    if method.eq_ignore_ascii_case("SAMPLE-AES") {
        return Err(format!(
            "Unsupported HLS encryption SAMPLE-AES with KEYFORMAT {format}"
        ));
    }
    Err(format!("Unsupported HLS encryption {method}"))
}

fn parse_hex_iv(iv_str: &str) -> Option<Vec<u8>> {
    let hex = iv_str
        .strip_prefix("0x")
        .or_else(|| iv_str.strip_prefix("0X"))
        .unwrap_or(iv_str);
    if hex.is_empty() || hex.len() > 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    hex::decode(format!("{hex:0>32}")).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn serve_body(len: usize) -> String {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        tokio::spawn(async move {
            if let Ok((mut stream, _)) = listener.accept().await {
                let _ = stream.read(&mut [0u8; 4096]).await;
                let head = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {len}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(head.as_bytes()).await;
                let _ = stream.write_all(&vec![b'x'; len]).await;
            }
        });
        format!("http://127.0.0.1:{port}/")
    }

    async fn serve_and_record(
        body: &'static str,
    ) -> (u16, std::sync::Arc<std::sync::Mutex<String>>) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let head = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
        let seen = head.clone();
        tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let mut request = Vec::new();
            let mut buf = [0u8; 4096];
            while !request.windows(4).any(|w| w == b"\r\n\r\n") {
                match stream.read(&mut buf).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => request.extend_from_slice(&buf[..n]),
                }
            }
            *seen.lock().unwrap() = String::from_utf8_lossy(&request).to_ascii_lowercase();
            let response = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(response.as_bytes()).await;
        });
        (port, head)
    }

    #[tokio::test]
    async fn playlist_requests_carry_the_credentials_of_their_own_origin() {
        let (master_port, master_head) =
            serve_and_record("#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1000\nlow.m3u8\n").await;
        let (media_port, media_head) =
            serve_and_record("#EXTM3U\n#EXTINF:1,\nseg.ts\n#EXT-X-ENDLIST\n").await;
        let mut options = serde_json::Map::new();
        options.insert(
            "header".into(),
            serde_json::json!(["Authorization: Bearer t"]),
        );
        options.insert("cookie".into(), "sid=abc".into());
        options.insert(
            crate::engine::http::COOKIE_HOST_OPTION.into(),
            "127.0.0.1".into(),
        );
        options.insert("no-netrc".into(), true.into());
        let master_url = format!("http://127.0.0.1:{master_port}/a.m3u8");
        let headers = RequestHeaders::new(&options, &master_url);
        let client = risuko_http::Client::builder().build().unwrap();

        let token = CancellationToken::new();
        let master = fetch_and_parse_playlist(&master_url, &client, &headers, false, &token)
            .await
            .unwrap();
        assert!(matches!(master, ParsedPlaylist::Master { .. }));
        let media_url = format!("http://127.0.0.1:{media_port}/low.m3u8");
        let media = fetch_and_parse_playlist(&media_url, &client, &headers, false, &token)
            .await
            .unwrap();
        assert!(matches!(media, ParsedPlaylist::Media { .. }));

        let master_head = master_head.lock().unwrap().clone();
        let media_head = media_head.lock().unwrap().clone();
        assert!(
            master_head.contains("authorization: bearer t"),
            "{master_head}"
        );
        assert!(master_head.contains("cookie: sid=abc"), "{master_head}");
        assert!(!media_head.contains("authorization:"), "{media_head}");
        assert!(media_head.contains("cookie: sid=abc"), "{media_head}");
    }

    #[tokio::test]
    async fn oversized_playlists_are_rejected() {
        let url = serve_body(MAX_PLAYLIST_BYTES + 1).await;
        let client = risuko_http::Client::builder().build().unwrap();
        let headers = RequestHeaders::new(&serde_json::Map::new(), &url);
        let error = fetch_playlist_bytes(&url, &client, &headers)
            .await
            .unwrap_err();
        let FetchError::Other(error) = error else {
            panic!("an oversized playlist is not a network failure: {error:?}");
        };
        assert!(error.contains("Failed to read playlist body"), "{error}");
    }

    #[test]
    fn only_a_lost_network_is_waited_for_and_only_with_data_to_keep() {
        use risuko_http::Error;
        let waits = |error: FetchError, has_data: bool| -> Vec<u128> {
            (1..)
                .map_while(|attempt| retry_after(&error, attempt, has_data))
                .map(|delay| delay.as_millis())
                .collect()
        };
        let lost = || FetchError::Network(String::new());
        assert_eq!(waits(lost(), true), [2000, 4000, 8000, 16000]);
        assert_eq!(waits(lost(), false), [500, 1000]);
        assert_eq!(waits(FetchError::Other(String::new()), true), [500, 1000]);

        assert!(waiting_can_help(&Error::Timeout));
        assert!(waiting_can_help(&Error::Connect("no route".into())));
        assert!(waiting_can_help(&Error::Tls("handshake timeout".into())));
        for error in [
            Error::Tls("invalid peer certificate: Expired".into()),
            Error::Redirect("exceeded 10 redirects".into()),
            Error::Url("missing host".into()),
            Error::ProxyAuthentication("refused".into()),
        ] {
            assert!(!waiting_can_help(&error), "{error}");
        }
    }

    #[tokio::test]
    async fn a_dropped_connection_waits_before_the_playlist_is_asked_again() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://127.0.0.1:{}/a.m3u8",
            listener.local_addr().unwrap().port()
        );
        tokio::spawn(async move {
            drop(listener.accept().await);
            if let Ok((mut stream, _)) = listener.accept().await {
                let _ = stream.read(&mut [0u8; 4096]).await;
                let body = "#EXTM3U\n#EXTINF:1,\nseg.ts\n#EXT-X-ENDLIST\n";
                let response = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                let _ = stream.write_all(response.as_bytes()).await;
            }
        });
        let client = risuko_http::Client::builder().build().unwrap();
        let headers = RequestHeaders::new(&serde_json::Map::new(), &url);
        let started = std::time::Instant::now();
        fetch_and_parse_playlist(&url, &client, &headers, true, &CancellationToken::new())
            .await
            .unwrap();
        assert!(started.elapsed() >= std::time::Duration::from_millis(1900));
    }

    #[tokio::test]
    async fn cancelling_ends_the_wait_for_an_unreachable_playlist() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://127.0.0.1:{}/a.m3u8",
            listener.local_addr().unwrap().port()
        );
        drop(listener);
        let client = risuko_http::Client::builder().build().unwrap();
        let headers = RequestHeaders::new(&serde_json::Map::new(), &url);
        let token = CancellationToken::new();
        let stop = token.clone();
        tokio::spawn(async move {
            tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            stop.cancel();
        });
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(1),
            fetch_and_parse_playlist(&url, &client, &headers, true, &token),
        )
        .await
        .expect("a cancelled task must not sit out the retry wait");
        assert_eq!(result.err().as_deref(), Some("cancelled"));
    }

    #[test]
    fn test_is_m3u8_uri() {
        assert!(is_m3u8_uri("https://example.com/video.m3u8"));
        assert!(is_m3u8_uri("https://example.com/video.m3u8?token=abc"));
        assert!(is_m3u8_uri("https://example.com/path/index.M3U8"));
        assert!(is_m3u8_uri("https://example.com/video.m3u"));
        assert!(is_m3u8_uri("  https://example.com/video.m3u8  "));
        assert!(!is_m3u8_uri("https://example.com/video.mp4"));
        assert!(!is_m3u8_uri("https://example.com/m3u8/notaplaylist"));
        assert!(!is_m3u8_uri(""));
    }

    #[test]
    fn test_resolve_segment_url_absolute() {
        let result = resolve_segment_url(
            "https://cdn.example.com/hls/master.m3u8",
            "https://other.com/seg0.ts",
        );
        assert_eq!(result.unwrap(), "https://other.com/seg0.ts");
    }

    #[test]
    fn test_resolve_segment_url_relative() {
        let result = resolve_segment_url("https://cdn.example.com/hls/master.m3u8", "seg0.ts");
        assert_eq!(result.unwrap(), "https://cdn.example.com/hls/seg0.ts");
    }

    #[test]
    fn test_resolve_segment_url_absolute_path() {
        let result =
            resolve_segment_url("https://cdn.example.com/hls/master.m3u8", "/videos/seg0.ts");
        assert_eq!(result.unwrap(), "https://cdn.example.com/videos/seg0.ts");
    }

    #[test]
    fn test_parse_hex_iv() {
        let iv = parse_hex_iv("0x00000000000000000000000000000001");
        assert!(iv.is_some());
        let bytes = iv.unwrap();
        assert_eq!(bytes.len(), 16);
        assert_eq!(bytes[15], 1);
        assert_eq!(bytes[0], 0);
    }

    #[test]
    fn short_hex_ivs_are_left_padded() {
        let one = parse_hex_iv("0x1").unwrap();
        assert_eq!(one.len(), 16);
        assert_eq!(one[15], 1);
        assert!(one[..15].iter().all(|b| *b == 0));
        let abc = parse_hex_iv("ABCDEF").unwrap();
        assert_eq!(abc.len(), 16);
        assert_eq!(abc[13..], [0xAB, 0xCD, 0xEF]);
        assert!(abc[..13].iter().all(|b| *b == 0));
        assert!(parse_hex_iv("0x").is_none());
        assert!(parse_hex_iv("0xZZ").is_none());
        assert!(parse_hex_iv(&"1".repeat(33)).is_none());
    }

    #[test]
    fn playlists_with_an_unparsable_iv_are_rejected() {
        let pl = "#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
            #EXT-X-KEY:METHOD=AES-128,URI=\"https://e.com/k\",IV=0xZZ\n\
            #EXTINF:4.0,\ns.ts\n#EXT-X-ENDLIST\n";
        let err = parse_playlist_bytes(pl.as_bytes(), "https://e.com/a.m3u8").err();
        assert!(err.is_some_and(|e| e.contains("invalid IV")));
    }

    #[test]
    fn test_parse_playlist_master() {
        let data = b"#EXTM3U\n\
            #EXT-X-STREAM-INF:BANDWIDTH=1280000,RESOLUTION=720x480\n\
            low.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=2560000,RESOLUTION=1280x720\n\
            mid.m3u8\n\
            #EXT-X-STREAM-INF:BANDWIDTH=7680000,RESOLUTION=1920x1080\n\
            high.m3u8\n";

        let result = parse_playlist_bytes(data, "https://example.com/hls/master.m3u8");
        assert!(result.is_ok());
        if let ParsedPlaylist::Master { variants } = result.unwrap() {
            assert_eq!(variants.len(), 3);
            assert_eq!(variants[0].bandwidth, 1280000);
            assert_eq!(variants[0].url, "https://example.com/hls/low.m3u8");
            assert_eq!(variants[2].bandwidth, 7680000);
        } else {
            panic!("Expected master playlist");
        }
    }

    #[test]
    fn master_skips_iframe_variants_and_flags_separate_audio() {
        let data = b"#EXTM3U\n\
            #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"en\",DEFAULT=YES,URI=\"audio.m3u8\"\n\
            #EXT-X-STREAM-INF:BANDWIDTH=1000,AUDIO=\"aud\"\n\
            v.m3u8\n\
            #EXT-X-I-FRAME-STREAM-INF:BANDWIDTH=9999999,URI=\"iframe.m3u8\"\n";
        let Ok(ParsedPlaylist::Master { variants }) =
            parse_playlist_bytes(data, "https://e.com/m.m3u8")
        else {
            panic!("expected master playlist");
        };
        assert_eq!(variants.len(), 1);
        assert_eq!(variants[0].url, "https://e.com/v.m3u8");
        assert!(variants[0].separate_audio);
    }

    #[test]
    fn rejects_unsupported_encryption() {
        for key in [
            "#EXT-X-KEY:METHOD=SAMPLE-AES,URI=\"k\"",
            "#EXT-X-KEY:METHOD=AES-128,URI=\"skd://x\",KEYFORMAT=\"com.apple.streamingkeydelivery\"",
            "#EXT-X-KEY:METHOD=AES-128",
        ] {
            let pl = format!(
                "#EXTM3U\n#EXT-X-TARGETDURATION:4\n{key}\n#EXTINF:4.0,\ns.ts\n#EXT-X-ENDLIST\n"
            );
            let err = parse_playlist_bytes(pl.as_bytes(), "https://e.com/a.m3u8").err();
            assert!(
                err.is_some_and(|e| e.contains("Unsupported HLS encryption")),
                "{key}"
            );
        }
    }

    #[test]
    fn byte_range_offset_resets_for_a_new_resource() {
        let pl = b"#EXTM3U\n#EXT-X-TARGETDURATION:4\n\
            #EXTINF:4.0,\n#EXT-X-BYTERANGE:100@0\na.ts\n\
            #EXTINF:4.0,\n#EXT-X-BYTERANGE:50\na.ts\n\
            #EXTINF:4.0,\n#EXT-X-BYTERANGE:70\nb.ts\n#EXT-X-ENDLIST\n";
        let Ok(ParsedPlaylist::Media { segments, .. }) =
            parse_playlist_bytes(pl, "https://e.com/a.m3u8")
        else {
            panic!("expected media playlist");
        };
        let offsets: Vec<u64> = segments
            .iter()
            .map(|s| s.byte_range.as_ref().map(|r| r.offset).unwrap_or(u64::MAX))
            .collect();
        assert_eq!(offsets, [0, 100, 0]);
    }

    #[test]
    fn rejects_playlist_with_ext_x_map() {
        let pl = b"#EXTM3U\n#EXT-X-VERSION:7\n#EXT-X-TARGETDURATION:4\n#EXT-X-MAP:URI=\"init.mp4\"\n#EXTINF:4.0,\nseg1.m4s\n#EXT-X-ENDLIST\n";
        let err = parse_playlist_bytes(pl, "https://example.com/a.m3u8").err();
        assert!(err.is_some_and(|e| e.contains("EXT-X-MAP")));
    }

    #[test]
    fn test_parse_playlist_media() {
        let data = b"#EXTM3U\n\
            #EXT-X-TARGETDURATION:10\n\
            #EXT-X-MEDIA-SEQUENCE:0\n\
            #EXTINF:9.009,\n\
            seg0.ts\n\
            #EXTINF:9.009,\n\
            seg1.ts\n\
            #EXTINF:3.003,\n\
            seg2.ts\n\
            #EXT-X-ENDLIST\n";

        let result = parse_playlist_bytes(data, "https://example.com/hls/playlist.m3u8");
        assert!(result.is_ok());
        if let ParsedPlaylist::Media {
            segments, end_list, ..
        } = result.unwrap()
        {
            assert!(end_list);
            assert_eq!(segments.len(), 3);
            assert_eq!(segments[0].url, "https://example.com/hls/seg0.ts");
        } else {
            panic!("Expected media playlist");
        }
    }
}
