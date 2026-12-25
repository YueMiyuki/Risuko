#[cfg(not(target_os = "android"))]
pub use risuko_cookies::BrowserInfo;
#[cfg(not(target_os = "android"))]
use risuko_cookies::{cookies_for_url, list_browsers};
use std::sync::Arc;

use risuko_engine::engine;
#[cfg(not(target_os = "android"))]
use risuko_engine::engine::cookie_store::eligible_cookies;
use risuko_engine::engine::cookie_store::{CookieEntry, StoredCookie};
use risuko_engine::engine::manager::TaskManager;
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
mod user_agent;

pub use user_agent::capture_user_agent;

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

#[cfg(not(target_os = "android"))]
impl From<&StoredCookie> for ImportedCookieView {
    fn from(c: &StoredCookie) -> Self {
        Self {
            name: c.name.clone(),
            domain: c.domain.clone(),
            path: c.path.clone(),
            secure: c.secure,
            http_only: c.http_only,
            expires: c.expires,
        }
    }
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
    // The page whose later downloads use the pasted cookies too
    #[serde(default)]
    pub keep_for: Option<String>,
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
    let user_agent = user_agent
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(|| host_cookies.user_agent.clone(), str::to_string);
    let has_cf_clearance = stored
        .iter()
        .any(|c| c.name.eq_ignore_ascii_case("cf_clearance"));
    let cookies: Vec<ImportedCookieView> = stored.iter().map(Into::into).collect();

    if persist {
        running_engine().await?.cookie_store().upsert(CookieEntry {
            host: host_cookies.host.clone(),
            browser_id: browser.to_string(),
            user_agent: user_agent.clone(),
            cookies: stored,
            imported_at: 0,
            last_validated_at: 0,
        })?;
    }

    Ok(ImportedCookies {
        host: host_cookies.host,
        user_agent,
        count: cookies.len(),
        has_cf_clearance,
        cookie_names: cookies.iter().map(|c| c.name.clone()).collect(),
        cookies,
    })
}

async fn running_engine() -> Result<Arc<TaskManager>, String> {
    engine::get_manager()
        .await
        .ok_or_else(|| "Engine not running".to_string())
}

pub async fn list_cookie_entries() -> Result<Vec<CookieEntryView>, String> {
    let manager = running_engine().await?;
    Ok(manager
        .cookie_store()
        .list()
        .iter()
        .map(Into::into)
        .collect())
}

pub async fn delete_cookie_entry(host: &str) -> Result<bool, String> {
    let manager = running_engine().await?;
    manager.cookie_store().remove(host)
}

pub async fn clear_cookie_entries() -> Result<(), String> {
    let manager = running_engine().await?;
    manager.cookie_store().clear()
}

pub async fn retry_with_cookies(gid: &str, payload: RetryWithCookiesPayload) -> Result<(), String> {
    let manager = running_engine().await?;
    let agent = payload.user_agent;
    let Some(header) = payload.cookie.filter(|c| !c.trim().is_empty()) else {
        return manager.retry_with_stored_cookies(gid, agent).await;
    };
    manager
        .retry_with_cookies(gid, Some(header.clone()), agent.clone())
        .await?;
    let page = payload.keep_for.and_then(|page| Url::parse(&page).ok());
    match page.and_then(|page| pasted_entry(&page, &header, agent.unwrap_or_default())) {
        Some(entry) => manager.cookie_store().upsert(entry),
        None => Ok(()),
    }
}

fn pasted_entry(page: &Url, header: &str, user_agent: String) -> Option<CookieEntry> {
    let host = page.host_str()?.to_string();
    let pairs = header.split(';').filter_map(|pair| pair.split_once('='));
    let cookies = pairs.map(|(name, value)| StoredCookie {
        name: name.trim().to_string(),
        value: value.trim().to_string(),
        domain: host.clone(),
        path: "/".to_string(),
        secure: page.scheme() == "https",
        http_only: false,
        expires: None,
    });
    Some(CookieEntry {
        cookies: cookies.collect(),
        host,
        browser_id: String::new(),
        user_agent,
        imported_at: 0,
        last_validated_at: 0,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pasted_header_is_kept_cookie_by_cookie() {
        let page = Url::parse("https://dl.example.com/a/file.zip").unwrap();
        let entry = pasted_entry(&page, "cf_clearance=a=b; theme=dark;", "agent".into()).unwrap();
        let pairs: Vec<_> = entry
            .cookies
            .iter()
            .map(|c| (&*c.name, &*c.value))
            .collect();
        assert_eq!(pairs, [("cf_clearance", "a=b"), ("theme", "dark")]);
        assert_eq!(entry.host, "dl.example.com");
        assert!(entry
            .cookies
            .iter()
            .all(|c| c.secure && c.domain == "dl.example.com"));
    }
}
