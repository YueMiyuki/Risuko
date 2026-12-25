#[cfg(not(target_os = "android"))]
mod browsers;
#[cfg(not(target_os = "android"))]
mod chromium;
#[cfg(not(target_os = "android"))]
mod firefox;
#[cfg(not(target_os = "android"))]
mod host;
#[cfg(not(target_os = "android"))]
mod platform;
#[cfg(target_os = "macos")]
mod safari;
#[cfg(not(target_os = "android"))]
mod snapshot;

use serde::{Deserialize, Serialize};
use url::Url;

pub const APP_BOUND_UNSUPPORTED: &str = "risuko:app-bound-cookies";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Cookie {
    pub name: String,
    pub value: String,
    pub domain: String,
    pub path: String,
    pub secure: bool,
    pub http_only: bool,
    pub expires: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct BrowserInfo {
    pub id: String,
    pub name: String,
    pub available: bool,
    pub user_agent: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HostCookies {
    pub host: String,
    pub user_agent: String,
    pub cookies: Vec<Cookie>,
}

pub async fn list_browsers() -> Vec<BrowserInfo> {
    #[cfg(target_os = "android")]
    {
        Vec::new()
    }
    #[cfg(not(target_os = "android"))]
    {
        tokio::task::spawn_blocking(browsers::list)
            .await
            .unwrap_or_default()
    }
}

pub async fn cookies_for_url(browser: &str, target: &str) -> Result<HostCookies, String> {
    let url = Url::parse(target)
        .or_else(|_| Url::parse(&format!("https://{target}")))
        .map_err(|e| e.to_string())?;
    let host = url.host_str().ok_or("invalid url")?.to_string();
    let cookies = cookies_for_host(browser, &host).await?;
    tracing::debug!("{browser}: {} cookies for {host}", cookies.len());
    Ok(HostCookies {
        host,
        user_agent: default_user_agent(browser),
        cookies,
    })
}

async fn cookies_for_host(browser: &str, host: &str) -> Result<Vec<Cookie>, String> {
    #[cfg(target_os = "android")]
    {
        let _ = (browser, host);
        Err("not supported on android".into())
    }
    #[cfg(not(target_os = "android"))]
    {
        let (browser, host) = (browser.to_string(), host.to_string());
        tokio::task::spawn_blocking(move || browsers::cookies(&browser, &host))
            .await
            .map_err(|e| e.to_string())?
    }
}

fn default_user_agent(browser: &str) -> String {
    match browser {
        "firefox" | "librewolf" | "zen" => {
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64; rv:133.0) Gecko/20100101 Firefox/133.0"
        }
        "safari" => {
            "Mozilla/5.0 (Macintosh; Intel Mac OS X 14_7_2) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.2 Safari/605.1.15"
        }
        _ => {
            "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36"
        }
    }
    .into()
}
