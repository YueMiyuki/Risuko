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

impl ErrorCode {
    // Trying again cannot help with these
    const PERMANENT: [Self; 25] = [
        Self::HTTP_UNAUTHORIZED,
        Self::HTTP_FORBIDDEN,
        Self::HTTP_NOT_FOUND,
        Self::CLOUDFLARE_CHALLENGE,
        Self::DISK_FULL,
        Self::PERMISSION_DENIED,
        Self::TORRENT_INVALID_FILE,
        Self::TORRENT_PATH_CONFLICT,
        Self::TORRENT_FILES_CHANGED,
        Self::FTP_LOGIN_FAILED,
        Self::FTP_FILE_NOT_FOUND,
        Self::SFTP_AUTH_FAILED,
        Self::SFTP_HOST_KEY_FAILED,
        Self::MEDIA_TOOL_NOT_FOUND,
        Self::MEDIA_AUTH_REQUIRED,
        Self::MEDIA_FORMAT_UNAVAILABLE,
        Self::USENET_AUTH_FAILED,
        Self::USENET_ARTICLE_UNAVAILABLE,
        Self::USENET_REPAIR_FAILED,
        Self::USENET_ARCHIVE_UNSAFE,
        Self::USENET_ARCHIVE_LIMIT,
        Self::P2P_HUB_STAY_AWAY,
        Self::SLSK_DISABLED,
        Self::SLSK_AUTH_FAILED,
        Self::SLSK_DENIED,
    ];

    pub fn is_permanent(self) -> bool {
        Self::PERMANENT.contains(&self)
    }
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

pub(crate) const HUB_STAY_AWAY: &str = "the hub asks to stay away";

enum Needle {
    Text(&'static str),
    // A whole word, for short ones that turn up inside file and host names
    Word(&'static str),
    Status(&'static str),
    HttpStatus(&'static str),
}

use Needle::{HttpStatus, Status, Text, Word};

// The first rule with a needle in the message wins, so the order matters
type Rules = &'static [(ErrorCode, &'static [Needle])];

const CONNECTION: Rules = &[
    (ErrorCode::CONNECTION_REFUSED, &[Text("connection refused")]),
    (
        ErrorCode::CONNECTION_RESET,
        &[Text("connection reset"), Text("broken pipe")],
    ),
    (
        ErrorCode::CONNECTION_TIMEOUT,
        &[Text("timed out"), Text("timeout")],
    ),
];

const DNS: Rules = &[(
    ErrorCode::DNS_RESOLUTION_FAILED,
    &[Word("dns"), Text("name resolution"), Text("resolve host")],
)];

const ROUTE: Rules = &[
    (
        ErrorCode::NETWORK_UNREACHABLE,
        &[Text("network unreachable"), Text("no route")],
    ),
    (
        ErrorCode::TLS_HANDSHAKE_FAILED,
        &[Word("tls"), Word("ssl"), Text("certificate")],
    ),
    (ErrorCode::PROXY_CONNECTION_FAILED, &[Text("proxy")]),
];

// Cloudflare must come before the plain 403, 429 and 503
const HTTP_REFUSED: Rules = &[
    (
        ErrorCode::CLOUDFLARE_CHALLENGE,
        &[
            Text("[cloudflare-challenge]"),
            Text("cloudflare challenge"),
            Text("cf_clearance required"),
        ],
    ),
    (
        ErrorCode::HTTP_UNAUTHORIZED,
        &[Status("401"), Text("unauthorized")],
    ),
    (
        ErrorCode::HTTP_FORBIDDEN,
        &[Status("403"), Text("forbidden")],
    ),
];

// Only where a URL was asked for, elsewhere "not found" means something else
const WEB_NOT_FOUND: Rules = &[(
    ErrorCode::HTTP_NOT_FOUND,
    &[Status("404"), Text("not found")],
)];

const HTTP_STATUS: Rules = &[
    (
        ErrorCode::HTTP_RANGE_NOT_SATISFIABLE,
        &[Status("416"), Text("range not satisfiable")],
    ),
    (
        ErrorCode::HTTP_TOO_MANY_REQUESTS,
        &[Status("429"), Text("too many requests")],
    ),
    (
        ErrorCode::HTTP_SERVICE_UNAVAILABLE,
        &[Status("503"), Text("service unavailable")],
    ),
    (
        ErrorCode::HTTP_SERVER_ERROR,
        &[
            Text("5xx"),
            Status("500"),
            Status("502"),
            Text("server error"),
        ],
    ),
    (ErrorCode::HTTP_REDIRECT_LOOP, &[Text("redirect")]),
];

const STORAGE: Rules = &[
    (
        ErrorCode::DISK_FULL,
        &[
            Text("no space"),
            Text("disk full"),
            Text("quota"),
            Text("not enough space"),
        ],
    ),
    (
        ErrorCode::PERMISSION_DENIED,
        &[
            Text("permission denied"),
            Text("access denied"),
            Text("access is denied"),
        ],
    ),
];

const SLSK: Rules = &[
    (
        ErrorCode::SLSK_DISABLED,
        &[
            Text("turned off"),
            Text("one shared connection"),
            Text("not a slsk://"),
            Text("invalid soulseek"),
            Text("needs a user and a file path"),
        ],
    ),
    (
        ErrorCode::SLSK_AUTH_FAILED,
        &[
            Text("login rejected"),
            Text("username and password"),
            Text("soulseek password"),
        ],
    ),
    (
        ErrorCode::SLSK_DENIED,
        &[Text("file not shared"), Text("keeps failing the upload")],
    ),
];

// Narrower than STORAGE: a peer's refusal may name a quota, and that can be tried again
const SLSK_STORAGE: Rules = &[
    (
        ErrorCode::DISK_FULL,
        &[
            Text("no space left"),
            Text("disk full"),
            Text("not enough space"),
        ],
    ),
    (
        ErrorCode::PERMISSION_DENIED,
        &[Text("permission denied"), Text("access is denied")],
    ),
];

const TORRENT: Rules = &[
    (
        ErrorCode::TORRENT_PIECE_LAYERS_UNAVAILABLE,
        &[Text("piece layers unavailable")],
    ),
    (ErrorCode::TORRENT_METADATA_FAILED, &[Text("metadata")]),
    (
        ErrorCode::TORRENT_NO_SEEDS,
        &[Text("no seeds"), Text("no peers")],
    ),
    (
        ErrorCode::TORRENT_INVALID_FILE,
        &[Text("invalid"), Text("corrupt")],
    ),
];

const ED2K: Rules = &[
    (ErrorCode::ED2K_FILE_NOT_FOUND, &[Text("not found")]),
    (
        ErrorCode::ED2K_SERVER_UNREACHABLE,
        &[Text("unreachable"), Text("server")],
    ),
];

const M3U8: Rules = &[
    (
        ErrorCode::M3U8_PARSE_FAILED,
        &[Text("parse"), Text("playlist")],
    ),
    (
        ErrorCode::M3U8_DECRYPT_FAILED,
        &[Text("decrypt"), Word("aes")],
    ),
    (ErrorCode::M3U8_SEGMENT_FAILED, &[Text("segment")]),
];

const USENET: Rules = &[
    (
        ErrorCode::USENET_AUTH_FAILED,
        &[Text("auth"), Text("credential")],
    ),
    (
        ErrorCode::USENET_ARCHIVE_UNSAFE,
        &[
            Text("unsafe archive"),
            Text("unsafe path"),
            Text("unsafe par2"),
        ],
    ),
    (
        ErrorCode::USENET_ARCHIVE_LIMIT,
        &[
            Text("archive limit"),
            Text("archive bomb"),
            Text("par2 safety limit"),
        ],
    ),
    (
        ErrorCode::USENET_REPAIR_FAILED,
        &[Text("par2"), Text("repair")],
    ),
    (
        ErrorCode::USENET_ARTICLE_UNAVAILABLE,
        &[Text("article"), Text("message id")],
    ),
];

const FTP: Rules = &[
    (ErrorCode::FTP_LOGIN_FAILED, &[Text("login"), Status("530")]),
    (ErrorCode::SFTP_AUTH_FAILED, &[Text("auth")]),
    (ErrorCode::SFTP_HOST_KEY_FAILED, &[Text("host key")]),
    (
        ErrorCode::FTP_FILE_NOT_FOUND,
        &[Text("not found"), Status("550")],
    ),
    (ErrorCode::FTP_TRANSFER_FAILED, &[Text("transfer")]),
];

const MEDIA: Rules = &[
    (
        ErrorCode::MEDIA_TOOL_NOT_FOUND,
        &[Text("yt-dlp is not available"), Text("command not found")],
    ),
    (
        ErrorCode::MEDIA_AUTH_REQUIRED,
        &[
            Text("sign in"),
            Text("login"),
            Text("authentication"),
            Text("members-only"),
            Text("age-restricted"),
        ],
    ),
    (
        ErrorCode::MEDIA_FORMAT_UNAVAILABLE,
        &[Text("requested format"), Text("format is not available")],
    ),
    (ErrorCode::HTTP_NOT_FOUND, &[HttpStatus("404")]),
];

const COUNTER_WORDS: [&str; 11] = [
    "piece", "pieces", "segment", "segments", "block", "blocks", "chunk", "chunks", "part",
    "worker", "retries",
];

fn is_counted(before: &str) -> bool {
    let word = before
        .trim_end()
        .rsplit(|c: char| !c.is_ascii_alphabetic())
        .next();
    word.is_some_and(|word| COUNTER_WORDS.contains(&word))
}

fn contains_status(haystack: &str, code: &str) -> bool {
    let bytes = haystack.as_bytes();
    let mut start = 0;
    while let Some(pos) = haystack[start..].find(code) {
        let i = start + pos;
        let before_ok = i == 0 || !bytes[i - 1].is_ascii_digit();
        let after = i + code.len();
        let after_ok = after >= bytes.len() || !bytes[after].is_ascii_digit();
        if before_ok && after_ok && !is_counted(&haystack[..i]) {
            return true;
        }
        start = i + 1;
    }
    false
}

fn keyword_text(msg: &str) -> String {
    // The list at the end names files and counts articles
    let (msg, _) = msg.split_once("unavailable segments:").unwrap_or((msg, ""));
    msg.split_whitespace()
        .filter(|token| !token.contains("://"))
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

impl Needle {
    fn is_in(&self, message: &str) -> bool {
        match *self {
            Text(text) => message.contains(text),
            Word(word) => message
                .split(|c: char| !c.is_ascii_alphanumeric())
                .any(|token| token == word),
            Status(code) => contains_status(message, code),
            HttpStatus(code) => message.contains("http") && contains_status(message, code),
        }
    }
}

pub fn classify_error(msg: &str, protocol: &str) -> ErrorCode {
    // The message names a file, and its name may hold any of the words below
    if msg.contains(PATH_CONFLICT) {
        return ErrorCode::TORRENT_PATH_CONFLICT;
    }
    if msg.contains(KEPT_FILES_CHANGED) {
        return ErrorCode::TORRENT_FILES_CHANGED;
    }

    let message = keyword_text(msg);
    // The hub's own words come first in the message and may hold any of those below
    if protocol == "adc" && message.contains(HUB_STAY_AWAY) {
        return ErrorCode::P2P_HUB_STAY_AWAY;
    }

    // Not a page that was not found
    if protocol == "m3u8" && message.contains("needs ffmpeg") {
        return ErrorCode::MEDIA_TOOL_NOT_FOUND;
    }

    let is_web = matches!(protocol, "http" | "m3u8");
    let not_found = if is_web { WEB_NOT_FOUND } else { &[] };
    let own = match protocol {
        "torrent" => TORRENT,
        "ed2k" => ED2K,
        "m3u8" => M3U8,
        "usenet" => USENET,
        "ftp" | "sftp" => FTP,
        "media" => MEDIA,
        _ => &[],
    };
    // Soulseek messages hold user and file names, so only few general words count there
    let order: &[Rules] = match protocol {
        "slsk" => &[SLSK, CONNECTION, SLSK_STORAGE],
        "media" => &[DNS, CONNECTION, ROUTE, STORAGE, own],
        _ => &[
            DNS,
            CONNECTION,
            ROUTE,
            HTTP_REFUSED,
            not_found,
            HTTP_STATUS,
            STORAGE,
            own,
        ],
    };
    order
        .iter()
        .flat_map(|rules| rules.iter())
        .find(|(_, needles)| needles.iter().any(|needle| needle.is_in(&message)))
        .map(|(code, _)| *code)
        .unwrap_or_else(|| {
            if is_web && (message.contains("status") || message.contains("http")) {
                ErrorCode::HTTP_RESPONSE_ERROR
            } else {
                ErrorCode::UNKNOWN
            }
        })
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
        assert_eq!(
            classify_error(crate::engine::m3u8::NEEDS_FFMPEG, "m3u8"),
            ErrorCode::MEDIA_TOOL_NOT_FOUND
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
                "PAR2 recovery is insufficient: need 4 blocks, have 1; unavailable segments: connection refused.rar:[503]",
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
                "Soulseek is turned off; turn it on in Settings > P2P > Soulseek",
                "slsk"
            ),
            ErrorCode::SLSK_DISABLED
        );
        assert_eq!(
            classify_error("Soulseek login rejected: INVALIDPASS", "slsk"),
            ErrorCode::SLSK_AUTH_FAILED
        );
        assert_eq!(
            classify_error(
                "Enter your Soulseek password in Settings > P2P > Soulseek",
                "slsk"
            ),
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
                crate::engine::policy::is_permanent_error(Some(&permanent.to_string())),
                "{permanent:?} should be permanent"
            );
        }
    }
}
