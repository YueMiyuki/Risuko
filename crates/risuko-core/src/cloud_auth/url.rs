pub const DEFAULT_SYNC_SERVER_URL: &str = "https://api.risuko.app";

fn is_loopback_host(url: &risuko_http::Url) -> bool {
    url.host_str()
        .is_some_and(risuko_engine::engine::rpc::is_loopback_host)
}

pub fn sends_token_unencrypted(raw: &str) -> bool {
    risuko_http::Url::parse(raw.trim())
        .is_ok_and(|url| url.scheme() == "http" && !is_loopback_host(&url))
}

// Plain HTTP stays only for a server on this machine
pub fn normalize_sync_server_url(raw: Option<&str>) -> String {
    let trimmed = raw.unwrap_or_default().trim().trim_end_matches('/');
    if trimmed.is_empty() {
        return DEFAULT_SYNC_SERVER_URL.to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    let candidate = if lower.starts_with("http://") || lower.starts_with("https://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    let Ok(mut parsed) = risuko_http::Url::parse(&candidate) else {
        return DEFAULT_SYNC_SERVER_URL.to_string();
    };
    if parsed.scheme() == "http" && !is_loopback_host(&parsed) {
        let _ = parsed.set_scheme("https");
    }
    parsed.to_string().trim_end_matches('/').to_string()
}
