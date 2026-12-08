#[cfg(not(target_os = "android"))]
use std::time::Duration;

#[cfg(not(target_os = "android"))]
pub use risuko_cookies::BrowserInfo;
#[cfg(not(target_os = "android"))]
use risuko_cookies::{cookies_for_url, list_browsers};
use risuko_engine::engine;
use risuko_engine::engine::cookie_store::CookieEntry;
#[cfg(not(target_os = "android"))]
use risuko_engine::engine::cookie_store::{eligible_cookies, StoredCookie};
#[cfg(not(target_os = "android"))]
use risuko_http::Url;
use serde::{Deserialize, Serialize};

#[cfg(target_os = "android")]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserInfo {
    pub id: String,
    pub name: String,
    pub available: bool,
    pub user_agent: String,
}
#[cfg(not(target_os = "android"))]
use tokio::io::{AsyncReadExt, AsyncWriteExt};
#[cfg(not(target_os = "android"))]
use tokio::net::TcpListener;
#[cfg(not(target_os = "android"))]
use tokio::time::timeout;

pub const APP_BOUND_COOKIES_ERROR: &str = "APP_BOUND_COOKIES_UNSUPPORTED";

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedCookieView {
    pub name: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub expires: Option<u64>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ImportedCookies {
    pub host: String,
    pub user_agent: String,
    pub count: usize,
    pub has_cf_clearance: bool,
    pub cookie_names: Vec<String>,
    pub cookies: Vec<ImportedCookieView>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CookieEntryView {
    pub host: String,
    pub browser_id: String,
    pub user_agent: String,
    pub cookie_count: usize,
    pub imported_at: u64,
    pub last_validated_at: u64,
}

impl From<&CookieEntry> for CookieEntryView {
    fn from(e: &CookieEntry) -> Self {
        Self {
            host: e.host.clone(),
            browser_id: e.browser_id.clone(),
            user_agent: e.user_agent.clone(),
            cookie_count: e.cookies.len(),
            imported_at: e.imported_at,
            last_validated_at: e.last_validated_at,
        }
    }
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RetryWithCookiesPayload {
    pub cookie: Option<String>,
    pub user_agent: Option<String>,
}

pub async fn available_browsers() -> Vec<BrowserInfo> {
    #[cfg(target_os = "android")]
    {
        Vec::new()
    }
    #[cfg(not(target_os = "android"))]
    {
        list_browsers().await
    }
}

pub async fn import_browser_cookies(
    browser: &str,
    url: &str,
    persist: bool,
    user_agent: Option<String>,
) -> Result<ImportedCookies, String> {
    #[cfg(target_os = "android")]
    {
        let _ = (browser, url, persist, user_agent);
        Err("Browser cookie import is not supported on Android".to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        import_browser_cookies_desktop(browser, url, persist, user_agent).await
    }
}

#[cfg(not(target_os = "android"))]
async fn import_browser_cookies_desktop(
    browser: &str,
    url: &str,
    persist: bool,
    user_agent: Option<String>,
) -> Result<ImportedCookies, String> {
    let ok_url = Url::parse(url)
        .is_ok_and(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some());
    if !ok_url {
        return Err("Only http and https URLs can be used for cookie import".to_string());
    }
    let host_cookies = cookies_for_url(browser, url).await.map_err(|e| {
        if e.contains(risuko_cookies::APP_BOUND_UNSUPPORTED) {
            APP_BOUND_COOKIES_ERROR.to_string()
        } else {
            e
        }
    })?;
    if host_cookies.cookies.is_empty() {
        return Err(format!(
            "no cookies found in {browser} for {}",
            host_cookies.host
        ));
    }
    let extracted: Vec<StoredCookie> = host_cookies
        .cookies
        .iter()
        .map(|c| StoredCookie {
            name: c.name.clone(),
            value: c.value.clone(),
            domain: c.domain.clone(),
            path: c.path.clone(),
            secure: c.secure,
            http_only: c.http_only,
            expires: c.expires,
        })
        .collect();
    let stored: Vec<StoredCookie> = eligible_cookies(&extracted).into_iter().cloned().collect();
    if stored.is_empty() {
        return Err(format!(
            "no unexpired, header-safe cookies found in {browser} for {}",
            host_cookies.host
        ));
    }
    let has_cf_clearance = stored
        .iter()
        .any(|c| c.name.eq_ignore_ascii_case("cf_clearance"));
    let cookie_names: Vec<String> = stored.iter().map(|c| c.name.clone()).collect();
    let effective_user_agent = user_agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| host_cookies.user_agent.clone());

    if persist {
        let manager = engine::get_manager()
            .await
            .ok_or_else(|| "Engine not running".to_string())?;
        manager.cookie_store().upsert(CookieEntry {
            host: host_cookies.host.clone(),
            browser_id: browser.to_string(),
            user_agent: effective_user_agent.clone(),
            cookies: stored.clone(),
            imported_at: 0,
            last_validated_at: 0,
        })?;
    }

    let cookies = stored
        .iter()
        .map(|c| ImportedCookieView {
            name: c.name.clone(),
            domain: c.domain.clone(),
            path: c.path.clone(),
            secure: c.secure,
            http_only: c.http_only,
            expires: c.expires,
        })
        .collect();

    Ok(ImportedCookies {
        host: host_cookies.host,
        user_agent: effective_user_agent,
        count: stored.len(),
        has_cf_clearance,
        cookie_names,
        cookies,
    })
}

pub async fn list_cookie_entries() -> Result<Vec<CookieEntryView>, String> {
    let manager = engine::get_manager().await.ok_or("Engine not running")?;
    Ok(manager
        .cookie_store()
        .list()
        .iter()
        .map(Into::into)
        .collect())
}

pub async fn delete_cookie_entry(host: &str) -> Result<bool, String> {
    let manager = engine::get_manager().await.ok_or("Engine not running")?;
    manager.cookie_store().remove(host)
}

pub async fn clear_cookie_entries() -> Result<(), String> {
    let manager = engine::get_manager().await.ok_or("Engine not running")?;
    manager.cookie_store().clear()
}

pub async fn retry_with_cookies(gid: &str, payload: RetryWithCookiesPayload) -> Result<(), String> {
    let manager = engine::get_manager().await.ok_or("Engine not running")?;
    match payload.cookie.filter(|c| !c.trim().is_empty()) {
        Some(cookie) => {
            manager
                .retry_with_cookies(gid, Some(cookie), payload.user_agent)
                .await
        }
        None => {
            manager
                .retry_with_stored_cookies(gid, payload.user_agent)
                .await
        }
    }
}

pub async fn capture_user_agent() -> Result<String, String> {
    #[cfg(target_os = "android")]
    {
        Err("Browser User-Agent capture is not supported on Android".to_string())
    }
    #[cfg(not(target_os = "android"))]
    {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("bind localhost listener failed: {e}"))?;
        let port = listener
            .local_addr()
            .map_err(|e| format!("read local addr failed: {e}"))?
            .port();
        let url = format!("http://127.0.0.1:{port}/risuko-ua-capture");
        if let Err(e) = open::that_detached(&url) {
            tracing::warn!("failed to open browser for User-Agent capture ({url}): {e}");
        }
        capture_user_agent_from_listener(listener, Duration::from_secs(60)).await
    }
}

#[cfg(not(target_os = "android"))]
async fn capture_user_agent_from_listener(
    listener: TcpListener,
    overall_timeout: Duration,
) -> Result<String, String> {
    timeout(overall_timeout, async {
        let mut accept_errors = 0u32;
        loop {
            let (mut stream, _) = match listener.accept().await {
                Ok(conn) => {
                    accept_errors = 0;
                    conn
                }
                Err(e) => {
                    accept_errors += 1;
                    if accept_errors >= 5 {
                        return Err(format!("accept failed: {e}"));
                    }
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    continue;
                }
            };
            let mut buf = vec![0u8; 16 * 1024];
            let mut total = 0usize;
            let parsed = loop {
                match timeout(Duration::from_secs(5), stream.read(&mut buf[total..])).await {
                    Ok(Ok(0)) => break None,
                    Ok(Ok(n)) => {
                        total += n;
                        if let Some(end) = buf[..total]
                            .windows(4)
                            .position(|w| w == b"\r\n\r\n")
                            .map(|i| i + 4)
                        {
                            break parse_ua_request(&buf[..end]);
                        }
                        if total == buf.len() {
                            break None;
                        }
                    }
                    _ => break None,
                }
            };
            let valid_ua = parsed
                .filter(|(path, ua)| path.starts_with("/risuko-ua-capture") && !ua.is_empty())
                .map(|(_, ua)| ua);
            if let Some(ua) = valid_ua {
                let body = "<!doctype html><meta charset=utf-8><title>Risuko</title><h1>User-Agent captured</h1><script>setTimeout(()=>window.close(),1500)</script>";
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    body.len(),
                    body
                );
                let _ = stream.write_all(resp.as_bytes()).await;
                let _ = stream.shutdown().await;
                return Ok(ua);
            }
            let resp = "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
            let _ = stream.write_all(resp.as_bytes()).await;
            let _ = stream.shutdown().await;
        }
    })
    .await
    .map_err(|_| "timed out waiting for browser to open the capture URL".to_string())?
}

#[cfg(not(target_os = "android"))]
fn parse_ua_request(buf: &[u8]) -> Option<(String, String)> {
    let text = std::str::from_utf8(buf).ok()?;
    let mut lines = text.split("\r\n");
    let first = lines.next()?;
    let path = first.split_whitespace().nth(1)?.to_string();
    for line in lines {
        if let Some((name, val)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("user-agent") {
                return Some((path, val.trim().to_string()));
            }
        }
    }
    None
}

#[cfg(all(test, not(target_os = "android")))]
mod tests {
    use super::*;

    #[tokio::test]
    async fn capture_user_agent_rejects_missing_ua_and_accepts_large_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let task = tokio::spawn(capture_user_agent_from_listener(
            listener,
            Duration::from_secs(5),
        ));

        let mut s1 = tokio::net::TcpStream::connect(addr).await.unwrap();
        s1.write_all(b"GET /favicon.ico HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n")
            .await
            .unwrap();
        let mut r1 = Vec::new();
        s1.read_to_end(&mut r1).await.unwrap();
        assert!(String::from_utf8_lossy(&r1).starts_with("HTTP/1.1 404"));

        let mut s2 = tokio::net::TcpStream::connect(addr).await.unwrap();
        let pad = "x".repeat(6000);
        let req = format!(
            "GET /risuko-ua-capture HTTP/1.1\r\nHost: 127.0.0.1\r\nX-Pad: {pad}\r\nUser-Agent: RisukoTest/1.0\r\n\r\n"
        );
        s2.write_all(req.as_bytes()).await.unwrap();
        let mut r2 = Vec::new();
        s2.read_to_end(&mut r2).await.unwrap();
        assert!(String::from_utf8_lossy(&r2).starts_with("HTTP/1.1 200"));

        let ua = task.await.unwrap().unwrap();
        assert_eq!(ua, "RisukoTest/1.0");
    }
}
