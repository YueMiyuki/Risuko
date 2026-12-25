use serde::{Deserialize, Serialize};
use std::fmt;

use risuko_bt::storage::KEPT_FILES_CHANGED;

use super::torrent_paths::PATH_CONFLICT;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorCode(pub u16);

impl ErrorCode {
    pub const UNKNOWN: Self = Self(100);

    pub const DNS_RESOLUTION_FAILED: Self = Self(200);
    pub const CONNECTION_REFUSED: Self = Self(201);
    pub const CONNECTION_RESET: Self = Self(202);
    pub const CONNECTION_TIMEOUT: Self = Self(203);
    pub const NETWORK_UNREACHABLE: Self = Self(204);
    pub const TLS_HANDSHAKE_FAILED: Self = Self(205);
    pub const PROXY_CONNECTION_FAILED: Self = Self(206);

    pub const HTTP_UNAUTHORIZED: Self = Self(300);
    pub const HTTP_FORBIDDEN: Self = Self(301);
    pub const HTTP_NOT_FOUND: Self = Self(302);
    pub const HTTP_RANGE_NOT_SATISFIABLE: Self = Self(303);
    pub const HTTP_TOO_MANY_REQUESTS: Self = Self(304);
    pub const HTTP_SERVER_ERROR: Self = Self(305);
    pub const HTTP_SERVICE_UNAVAILABLE: Self = Self(306);
    pub const HTTP_REDIRECT_LOOP: Self = Self(307);
    pub const HTTP_RESPONSE_ERROR: Self = Self(308);
    pub const CLOUDFLARE_CHALLENGE: Self = Self(315);

    pub const DISK_FULL: Self = Self(400);
    pub const PERMISSION_DENIED: Self = Self(401);

    pub const TORRENT_METADATA_FAILED: Self = Self(500);
    pub const TORRENT_NO_SEEDS: Self = Self(501);
    pub const TORRENT_INVALID_FILE: Self = Self(502);
    pub const TORRENT_PIECE_LAYERS_UNAVAILABLE: Self = Self(503);
    pub const TORRENT_PATH_CONFLICT: Self = Self(504);
    pub const TORRENT_FILES_CHANGED: Self = Self(505);
    pub const ED2K_SERVER_UNREACHABLE: Self = Self(510);
    pub const ED2K_FILE_NOT_FOUND: Self = Self(511);
    pub const M3U8_PARSE_FAILED: Self = Self(520);
    pub const M3U8_SEGMENT_FAILED: Self = Self(521);
    pub const M3U8_DECRYPT_FAILED: Self = Self(522);
    pub const FTP_LOGIN_FAILED: Self = Self(530);
    pub const FTP_FILE_NOT_FOUND: Self = Self(531);
    pub const FTP_TRANSFER_FAILED: Self = Self(532);
    pub const SFTP_AUTH_FAILED: Self = Self(533);
    pub const SFTP_HOST_KEY_FAILED: Self = Self(534);
    pub const MEDIA_TOOL_NOT_FOUND: Self = Self(540);
    pub const MEDIA_AUTH_REQUIRED: Self = Self(541);
    pub const MEDIA_FORMAT_UNAVAILABLE: Self = Self(542);
    pub const USENET_AUTH_FAILED: Self = Self(550);
    pub const USENET_ARTICLE_UNAVAILABLE: Self = Self(551);
    pub const USENET_ARCHIVE_UNSAFE: Self = Self(552);
    pub const USENET_ARCHIVE_LIMIT: Self = Self(553);
    pub const USENET_REPAIR_FAILED: Self = Self(554);
    pub const P2P_HUB_STAY_AWAY: Self = Self(560);
    pub const SLSK_DISABLED: Self = Self(570);
    pub const SLSK_AUTH_FAILED: Self = Self(571);
    pub const SLSK_DENIED: Self = Self(572);

    pub const ENGINE_NOT_RUNNING: Self = Self(900);
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

pub(crate) const HUB_STAY_AWAY: &str = "the hub asks to stay away";

const COUNTER_WORDS: [&str; 11] = [
    "piece", "pieces", "segment", "segments", "block", "blocks", "chunk", "chunks", "part",
    "worker", "retries",
];

fn is_counter(haystack: &str, start: usize, end: usize) -> bool {
    let before = &haystack[..start];
    let word = before
        .trim_end()
        .rsplit(|c: char| !c.is_ascii_alphabetic())
        .next()
        .unwrap_or_default();
    if COUNTER_WORDS.contains(&word) {
        return true;
    }
    let list_item = |c: char| c.is_ascii_digit() || c == ',' || c == ' ';
    before.contains("unavailable segments:")
        && before.trim_end_matches(list_item).ends_with(":[")
        && haystack[end..]
            .trim_start_matches(list_item)
            .starts_with(']')
}

fn contains_status(haystack: &str, code: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(code) {
        let i = start + pos;
        let before_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
        let after = i + code.len();
        let after_ok = after >= bytes.len() || !bytes[after].is_ascii_digit();
        if before_ok && after_ok && !is_counter(haystack, i, after) {
            return true;
        }
        start = i + 1;
    }
    false
}

fn keyword_text(msg: &str) -> String {
    msg.split_whitespace()
        .filter(|token| !token.contains("://"))
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

fn has_word(haystack: &str, word: &str) -> bool {
    haystack
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|token| token == word)
}

pub fn classify_error(msg: &str, protocol: &str) -> ErrorCode {
    // The message names a file, and its name may hold any of the words below
    if msg.contains(PATH_CONFLICT) {
        return ErrorCode::TORRENT_PATH_CONFLICT;
    }
    if msg.contains(KEPT_FILES_CHANGED) {
        return ErrorCode::TORRENT_FILES_CHANGED;
    }

    let lower = keyword_text(msg);

    // The hub's own words come first in the message and may hold any of those below
    if protocol == "adc" && lower.contains(HUB_STAY_AWAY) {
        return ErrorCode::P2P_HUB_STAY_AWAY;
    }

    if protocol == "slsk" {
        if lower.contains("turned off")
            || lower.contains("one shared connection")
            || lower.contains("not a slsk://")
            || lower.contains("invalid soulseek")
            || lower.contains("needs a user and a file path")
        {
            return ErrorCode::SLSK_DISABLED;
        }
        if lower.contains("login rejected")
            || lower.contains("username and password")
            || lower.contains("soulseek password")
        {
            return ErrorCode::SLSK_AUTH_FAILED;
        }
        if lower.contains("file not shared") || lower.contains("keeps failing the upload") {
            return ErrorCode::SLSK_DENIED;
        }
        if lower.contains("timed out") || lower.contains("timeout") {
            return ErrorCode::CONNECTION_TIMEOUT;
        }
        if lower.contains("connection refused") {
            return ErrorCode::CONNECTION_REFUSED;
        }
        if lower.contains("connection reset") || lower.contains("broken pipe") {
            return ErrorCode::CONNECTION_RESET;
        }
        if lower.contains("no space left")
            || lower.contains("disk full")
            || lower.contains("not enough space")
        {
            return ErrorCode::DISK_FULL;
        }
        if lower.contains("permission denied") || lower.contains("access is denied") {
            return ErrorCode::PERMISSION_DENIED;
        }
        return ErrorCode::UNKNOWN;
    }

    if has_word(&lower, "dns")
        || lower.contains("name resolution")
        || lower.contains("resolve host")
    {
        return ErrorCode::DNS_RESOLUTION_FAILED;
    }
    if lower.contains("connection refused") {
        return ErrorCode::CONNECTION_REFUSED;
    }
    if lower.contains("connection reset") || lower.contains("broken pipe") {
        return ErrorCode::CONNECTION_RESET;
    }
    if lower.contains("timed out") || lower.contains("timeout") {
        return ErrorCode::CONNECTION_TIMEOUT;
    }
    if lower.contains("network unreachable") || lower.contains("no route") {
        return ErrorCode::NETWORK_UNREACHABLE;
    }
    if has_word(&lower, "tls") || has_word(&lower, "ssl") || lower.contains("certificate") {
        return ErrorCode::TLS_HANDSHAKE_FAILED;
    }
    if lower.contains("proxy") {
        return ErrorCode::PROXY_CONNECTION_FAILED;
    }

    if protocol != "media" {
        // Cloudflare must beat the generic 403/503/429 arms
        if lower.contains("[cloudflare-challenge]")
            || lower.contains("cloudflare challenge")
            || lower.contains("cf_clearance required")
        {
            return ErrorCode::CLOUDFLARE_CHALLENGE;
        }
        if contains_status(&lower, "401") || lower.contains("unauthorized") {
            return ErrorCode::HTTP_UNAUTHORIZED;
        }
        if contains_status(&lower, "403") || lower.contains("forbidden") {
            return ErrorCode::HTTP_FORBIDDEN;
        }
        if (contains_status(&lower, "404") || lower.contains("not found"))
            && (protocol == "http" || protocol == "m3u8")
        {
            return ErrorCode::HTTP_NOT_FOUND;
        }
        if contains_status(&lower, "416") || lower.contains("range not satisfiable") {
            return ErrorCode::HTTP_RANGE_NOT_SATISFIABLE;
        }
        if contains_status(&lower, "429") || lower.contains("too many requests") {
            return ErrorCode::HTTP_TOO_MANY_REQUESTS;
        }
        if contains_status(&lower, "503") || lower.contains("service unavailable") {
            return ErrorCode::HTTP_SERVICE_UNAVAILABLE;
        }
        if lower.contains("5xx")
            || contains_status(&lower, "500")
            || contains_status(&lower, "502")
            || lower.contains("server error")
        {
            return ErrorCode::HTTP_SERVER_ERROR;
        }
        if lower.contains("redirect") {
            return ErrorCode::HTTP_REDIRECT_LOOP;
        }
    }

    if lower.contains("no space") || lower.contains("disk full") || lower.contains("quota") {
        return ErrorCode::DISK_FULL;
    }
    if lower.contains("permission denied") || lower.contains("access denied") {
        return ErrorCode::PERMISSION_DENIED;
    }

    match protocol {
        "torrent" => {
            if lower.contains("piece layers unavailable") {
                return ErrorCode::TORRENT_PIECE_LAYERS_UNAVAILABLE;
            }
            if lower.contains("metadata") {
                return ErrorCode::TORRENT_METADATA_FAILED;
            }
            if lower.contains("no seeds") || lower.contains("no peers") {
                return ErrorCode::TORRENT_NO_SEEDS;
            }
            if lower.contains("invalid") || lower.contains("corrupt") {
                return ErrorCode::TORRENT_INVALID_FILE;
            }
        }
        "ed2k" => {
            if lower.contains("not found") {
                return ErrorCode::ED2K_FILE_NOT_FOUND;
            }
            if lower.contains("unreachable") || lower.contains("server") {
                return ErrorCode::ED2K_SERVER_UNREACHABLE;
            }
        }
        "m3u8" => {
            if lower.contains("parse") || lower.contains("playlist") {
                return ErrorCode::M3U8_PARSE_FAILED;
            }
            if lower.contains("decrypt") || has_word(&lower, "aes") {
                return ErrorCode::M3U8_DECRYPT_FAILED;
            }
            if lower.contains("segment") {
                return ErrorCode::M3U8_SEGMENT_FAILED;
            }
        }
        "usenet" => {
            if lower.contains("auth") || lower.contains("credential") {
                return ErrorCode::USENET_AUTH_FAILED;
            }
            if lower.contains("unsafe archive")
                || lower.contains("unsafe path")
                || lower.contains("unsafe par2")
            {
                return ErrorCode::USENET_ARCHIVE_UNSAFE;
            }
            if lower.contains("archive limit")
                || lower.contains("archive bomb")
                || lower.contains("par2 safety limit")
            {
                return ErrorCode::USENET_ARCHIVE_LIMIT;
            }
            if lower.contains("par2") || lower.contains("repair") {
                return ErrorCode::USENET_REPAIR_FAILED;
            }
            if lower.contains("article") || lower.contains("message id") {
                return ErrorCode::USENET_ARTICLE_UNAVAILABLE;
            }
        }
        "ftp" | "sftp" => {
            if lower.contains("login") || contains_status(&lower, "530") {
                return ErrorCode::FTP_LOGIN_FAILED;
            }
            if lower.contains("auth") {
                return ErrorCode::SFTP_AUTH_FAILED;
            }
            if lower.contains("host key") {
                return ErrorCode::SFTP_HOST_KEY_FAILED;
            }
            if lower.contains("not found") || contains_status(&lower, "550") {
                return ErrorCode::FTP_FILE_NOT_FOUND;
            }
            if lower.contains("transfer") {
                return ErrorCode::FTP_TRANSFER_FAILED;
            }
        }
        "media" => {
            if lower.contains("yt-dlp is not available") || lower.contains("command not found") {
                return ErrorCode::MEDIA_TOOL_NOT_FOUND;
            }
            if lower.contains("sign in")
                || lower.contains("login")
                || lower.contains("authentication")
                || lower.contains("members-only")
                || lower.contains("age-restricted")
            {
                return ErrorCode::MEDIA_AUTH_REQUIRED;
            }
            if lower.contains("requested format") || lower.contains("format is not available") {
                return ErrorCode::MEDIA_FORMAT_UNAVAILABLE;
            }
            if lower.contains("http error 404")
                || (contains_status(&lower, "404") && lower.contains("http"))
            {
                return ErrorCode::HTTP_NOT_FOUND;
            }
        }
        _ => {}
    }

    if (protocol == "http" || protocol == "m3u8")
        && (lower.contains("status") || lower.contains("http"))
    {
        return ErrorCode::HTTP_RESPONSE_ERROR;
    }

    ErrorCode::UNKNOWN
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_path_conflict_keeps_its_code_whatever_the_file_is_called() {
        let message = format!("{PATH_CONFLICT}: /downloads/dns proxy 404 timeout.bin");
        assert_eq!(
            classify_error(&message, "torrent"),
            ErrorCode::TORRENT_PATH_CONFLICT
        );
    }

    #[test]
    fn classify_ignores_keywords_inside_urls_and_words() {
        assert_eq!(
            classify_error("HTTP 404 for https://tlsfiles.example/x", "http"),
            ErrorCode::HTTP_NOT_FOUND
        );
        assert_eq!(
            classify_error("HTTP 404 for /dl/dnsmasq.tar", "http"),
            ErrorCode::HTTP_NOT_FOUND
        );
        assert_ne!(
            classify_error("segment Aesthetic.ts failed", "m3u8"),
            ErrorCode::M3U8_DECRYPT_FAILED
        );
        assert_eq!(
            classify_error("TLS handshake failed", "http"),
            ErrorCode::TLS_HANDSHAKE_FAILED
        );
    }

    #[test]
    fn classify_dns_error() {
        assert_eq!(
            classify_error("dns error: failed to lookup address", "http"),
            ErrorCode::DNS_RESOLUTION_FAILED
        );
    }

    #[test]
    fn classify_timeout() {
        assert_eq!(
            classify_error("operation timed out", "http"),
            ErrorCode::CONNECTION_TIMEOUT
        );
    }

    #[test]
    fn classify_http_404() {
        assert_eq!(
            classify_error("HTTP 404 Not Found", "http"),
            ErrorCode::HTTP_NOT_FOUND
        );
    }

    #[test]
    fn classify_cloudflare_marker_beats_403() {
        assert_eq!(
            classify_error("[cloudflare-challenge] host=example.com status=403", "http"),
            ErrorCode::CLOUDFLARE_CHALLENGE
        );
    }

    #[test]
    fn classify_ftp_login() {
        assert_eq!(
            classify_error("530 Login incorrect", "ftp"),
            ErrorCode::FTP_LOGIN_FAILED
        );
    }

    #[test]
    fn classify_m3u8_decrypt() {
        assert_eq!(
            classify_error("failed to decrypt AES segment", "m3u8"),
            ErrorCode::M3U8_DECRYPT_FAILED
        );
    }

    #[test]
    fn classify_unknown() {
        assert_eq!(
            classify_error("something weird happened", "http"),
            ErrorCode::UNKNOWN
        );
    }

    #[test]
    fn classify_torrent_resolve_not_dns() {
        assert_eq!(
            classify_error("Failed to resolve magnet: connection refused", "torrent"),
            ErrorCode::CONNECTION_REFUSED
        );
        assert_eq!(
            classify_error("Failed to resolve magnet metadata", "torrent"),
            ErrorCode::TORRENT_METADATA_FAILED
        );
    }

    #[test]
    fn classify_torrent_piece_layers_unavailable() {
        assert_eq!(
            classify_error(
                "Failed to resolve magnet: piece layers unavailable: no peer served the BEP 52 piece-layer hashes for this magnet",
                "torrent"
            ),
            ErrorCode::TORRENT_PIECE_LAYERS_UNAVAILABLE
        );
    }

    #[test]
    fn classify_fallback_http_only() {
        assert_eq!(
            classify_error("HTTP tracker returned bad status", "http"),
            ErrorCode::HTTP_RESPONSE_ERROR
        );
        assert_eq!(
            classify_error("HTTP tracker returned bad status", "torrent"),
            ErrorCode::UNKNOWN
        );
    }
    #[test]
    fn classify_media_tool_not_found() {
        assert_eq!(
            classify_error("yt-dlp is not available in PATH", "media"),
            ErrorCode::MEDIA_TOOL_NOT_FOUND
        );
        assert_eq!(
            classify_error("yt-dlp: command not found", "media"),
            ErrorCode::MEDIA_TOOL_NOT_FOUND
        );
    }

    #[test]
    fn classify_media_auth_required() {
        for msg in &[
            "This video requires you to sign in",
            "Please login to view this content",
            "authentication required",
            "This is a members-only video",
            "This content is age-restricted",
        ] {
            assert_eq!(
                classify_error(msg, "media"),
                ErrorCode::MEDIA_AUTH_REQUIRED,
                "expected MEDIA_AUTH_REQUIRED for: {msg}"
            );
        }
    }

    #[test]
    fn classify_media_format_unavailable() {
        assert_eq!(
            classify_error("ERROR: requested format is not available", "media"),
            ErrorCode::MEDIA_FORMAT_UNAVAILABLE
        );
        assert_eq!(
            classify_error("the format is not available for this video", "media"),
            ErrorCode::MEDIA_FORMAT_UNAVAILABLE
        );
    }

    #[test]
    fn classify_status_code_respects_digit_boundaries() {
        assert_eq!(
            classify_error("received 5003 bytes then the stream ended", "http"),
            ErrorCode::UNKNOWN
        );
        assert_eq!(
            classify_error("HTTP 500 returned by origin", "http"),
            ErrorCode::HTTP_SERVER_ERROR
        );
    }

    #[test]
    fn classify_media_wins_over_http_403() {
        assert_eq!(
            classify_error("HTTP Error 403: age-restricted content", "media"),
            ErrorCode::MEDIA_AUTH_REQUIRED
        );
    }

    #[test]
    fn classifies_par2_safety_failures_as_usenet_archive_failures() {
        assert_eq!(
            classify_error("PAR2 safety limit: too many recovery blocks", "usenet"),
            ErrorCode::USENET_ARCHIVE_LIMIT
        );
        assert_eq!(
            classify_error("unsafe PAR2 filename: ../escape.bin", "usenet"),
            ErrorCode::USENET_ARCHIVE_UNSAFE
        );
    }

    #[test]
    fn counters_in_a_message_are_not_http_status_codes() {
        let cases = [
            (
                "Worker 2 failed after 5 retries on piece 403: HTTP error: 503",
                "Worker 2 failed after 5 retries on piece 405: HTTP error: 503",
                "http",
            ),
            (
                "Worker 0 failed after 5 retries on piece 404: server closed stream early",
                "Worker 0 failed after 5 retries on piece 405: server closed stream early",
                "http",
            ),
            (
                "Worker 1: all mirrors failed on piece 401",
                "Worker 1: all mirrors failed on piece 405",
                "http",
            ),
            (
                "Worker 2 local storage failure on piece 404: Write failed: No space left on device (os error 28)",
                "Worker 2 local storage failure on piece 12: Write failed: No space left on device (os error 28)",
                "http",
            ),
            (
                "Piece 401 matches its v1 hash but not its v2 hash; the torrent's hashes disagree",
                "Piece 405 matches its v1 hash but not its v2 hash; the torrent's hashes disagree",
                "torrent",
            ),
            (
                "PAR2 recovery is insufficient: need 4 blocks, have 1; unavailable segments: archive.part1.rar:[503]",
                "PAR2 recovery is insufficient: need 4 blocks, have 1; unavailable segments: archive.part1.rar:[7]",
                "usenet",
            ),
        ];
        for (msg, control, protocol) in cases {
            assert_eq!(
                classify_error(msg, protocol),
                classify_error(control, protocol),
                "{msg}"
            );
        }
        assert_eq!(
            classify_error(cases[0].0, "http"),
            ErrorCode::HTTP_SERVICE_UNAVAILABLE
        );
    }

    #[test]
    fn real_http_statuses_are_still_recognised() {
        let cases = [
            ("HTTP error: 403", ErrorCode::HTTP_FORBIDDEN),
            ("HTTP error: 404", ErrorCode::HTTP_NOT_FOUND),
            (
                "Single download got HTTP 401 for https://example.com/f",
                ErrorCode::HTTP_UNAUTHORIZED,
            ),
            ("server returned 503", ErrorCode::HTTP_SERVICE_UNAVAILABLE),
            ("status 429", ErrorCode::HTTP_TOO_MANY_REQUESTS),
            (
                "Worker 1 failed after 5 retries on piece 7: HTTP error: 404",
                ErrorCode::HTTP_NOT_FOUND,
            ),
            (
                "Range probe HTTP error: 416",
                ErrorCode::HTTP_RANGE_NOT_SATISFIABLE,
            ),
            ("HTTP error: 502 Bad Gateway", ErrorCode::HTTP_SERVER_ERROR),
            (
                "mirrors answered with status:[503]",
                ErrorCode::HTTP_SERVICE_UNAVAILABLE,
            ),
        ];
        for (msg, expected) in cases {
            assert_eq!(classify_error(msg, "http"), expected, "{msg}");
        }
    }

    #[test]
    fn soulseek_errors_classify_permanently_and_ignore_peer_names() {
        assert_eq!(
            classify_error(
                "Soulseek is turned off; enable it in Preferences > Soulseek",
                "slsk"
            ),
            ErrorCode::SLSK_DISABLED
        );
        assert_eq!(
            classify_error("Soulseek login rejected: INVALIDPASS", "slsk"),
            ErrorCode::SLSK_AUTH_FAILED
        );
        assert_eq!(
            classify_error("Enter your Soulseek password in Preferences", "slsk"),
            ErrorCode::SLSK_AUTH_FAILED
        );
        assert_eq!(
            classify_error("user403: File not shared", "slsk"),
            ErrorCode::SLSK_DENIED
        );
        assert_eq!(
            classify_error("proxy_dj: peer went offline", "slsk"),
            ErrorCode::UNKNOWN
        );
        assert_eq!(
            classify_error("user403: connection timed out", "slsk"),
            ErrorCode::CONNECTION_TIMEOUT
        );
        for permanent in [
            ErrorCode::SLSK_DISABLED,
            ErrorCode::SLSK_AUTH_FAILED,
            ErrorCode::SLSK_DENIED,
        ] {
            assert!(
                crate::engine::headless_policy::is_permanent_error(Some(&permanent.to_string())),
                "{permanent:?} should be permanent"
            );
        }
    }
}
