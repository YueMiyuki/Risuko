mod install;
mod package;
mod signature;
mod version;

use std::time::Duration;

use risuko_http::{Client, Policy};
use serde::Deserialize;

use super::os_services::updates_via_package_manager;

pub(crate) use install::install_and_relaunch_package;
pub(crate) use package::{download_update, DownloadError};

pub const UPDATE_URL: &str = "https://risuko.app/api/update/";
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const UPDATER_PUBKEY: &str = match option_env!("RISUKO_UPDATER_PUBKEY") {
    Some(v) => v,
    None => "",
};

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct UpdateInfo {
    pub version: String,
    #[serde(default)]
    pub notes: String,
    pub url: String,
    pub signature: Option<String>,
}

pub fn is_signed_updater_available() -> bool {
    !updates_via_package_manager() && !UPDATER_PUBKEY.trim().is_empty()
}

fn update_client(proxy_url: Option<&str>) -> Result<Client, String> {
    let mut builder = Client::builder()
        .redirect(Policy::limited(10).allow_only(|url| url.scheme() == "https"))
        .user_agent(format!("Risuko/{CURRENT_VERSION}"));
    if let Some(proxy) = proxy_url.map(str::trim).filter(|s| !s.is_empty()) {
        builder = builder.proxy(risuko_http::Proxy::all(proxy).map_err(|e| e.to_string())?);
    }
    builder.build().map_err(|e| e.to_string())
}

pub async fn check_for_updates(proxy_url: Option<String>) -> Result<Option<UpdateInfo>, String> {
    if updates_via_package_manager() {
        return Ok(None);
    }
    let target = match std::env::consts::OS {
        "macos" => "darwin",
        other => other,
    };
    let arch = match std::env::consts::ARCH {
        "x86" => "i686",
        other => other,
    };
    let endpoint = format!("{UPDATE_URL}{target}/{arch}/{CURRENT_VERSION}");
    let response = update_client(proxy_url.as_deref())?
        .get(endpoint)
        .timeout(Duration::from_secs(12))
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if response.status().as_u16() == 204 {
        return Ok(None);
    }
    if !response.status().is_success() {
        return Err(format!("Update server returned HTTP {}", response.status()));
    }
    let info: UpdateInfo = response.json().await.map_err(|e| e.to_string())?;
    let is_newer = version::is_newer(CURRENT_VERSION, &info.version);
    Ok(is_newer.then_some(info))
}
