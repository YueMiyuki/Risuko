use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::os_services::updates_via_package_manager;

const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const UPDATER_PUBKEY: &str = match option_env!("RISUKO_UPDATER_PUBKEY") {
    Some(v) => v,
    None => "",
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub version: String,
    pub notes: String,
    pub url: String,
    pub signature: Option<String>,
}

pub fn is_signed_updater_available() -> bool {
    !updates_via_package_manager() && !UPDATER_PUBKEY.trim().is_empty()
}

pub async fn check_for_updates(proxy_url: Option<String>) -> Result<Option<UpdateInfo>, String> {
    if updates_via_package_manager() {
        return Ok(None);
    }
    let target = if cfg!(target_os = "macos") {
        "darwin"
    } else if cfg!(target_os = "windows") {
        "windows"
    } else {
        "linux"
    };
    let arch = std::env::consts::ARCH;
    let endpoint = format!("https://risuko.app/api/update/{target}/{arch}/{CURRENT_VERSION}");
    let mut builder = risuko_http::Client::builder()
        .timeout(Duration::from_secs(12))
        .user_agent(format!("Risuko/{CURRENT_VERSION}"));
    if let Some(proxy_str) = proxy_url.filter(|s| !s.trim().is_empty()) {
        if let Ok(proxy) = risuko_http::Proxy::all(&proxy_str) {
            builder = builder.proxy(proxy);
        }
    }
    let client = builder.build().map_err(|e| e.to_string())?;
    let resp = client
        .get(endpoint)
        .send()
        .await
        .map_err(|e| e.to_string())?;
    if resp.status().as_u16() == 204 {
        return Ok(None);
    }
    if !resp.status().is_success() {
        return Err(format!("Update server returned HTTP {}", resp.status()));
    }
    let info: UpdateInfo = resp.json().await.map_err(|e| e.to_string())?;
    if info.version.trim().is_empty() || info.version.trim() == CURRENT_VERSION {
        return Ok(None);
    }
    Ok(Some(info))
}

pub fn verify_minisign_payload(payload: &[u8], signature_text: &str) -> Result<(), String> {
    if UPDATER_PUBKEY.trim().is_empty() {
        return Err("No signing public key configured".to_string());
    }
    let pk = minisign_verify::PublicKey::from_base64(UPDATER_PUBKEY).map_err(|e| e.to_string())?;
    let sig = minisign_verify::Signature::decode(signature_text).map_err(|e| e.to_string())?;
    pk.verify(payload, &sig, false).map_err(|e| e.to_string())
}
