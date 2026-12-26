#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(any(target_os = "linux", test))]
mod mimeapps;
#[cfg(target_os = "windows")]
mod windows;

use std::collections::BTreeMap;

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(target_os = "windows")]
use windows as platform;

pub const PROTOCOL_GROUPS: [(&str, &[&str]); 6] = [
    ("magnet", &["magnet"]),
    ("thunder", &["thunder"]),
    ("ed2k", &["ed2k"]),
    ("adc", &["adc", "adcs", "dchub", "nmdc"]),
    ("gnutella", &["gnutella", "gnet"]),
    ("g2", &["g2"]),
];

fn schemes_of(group: &str) -> Option<&'static [&'static str]> {
    PROTOCOL_GROUPS
        .iter()
        .find(|(name, _)| *name == group)
        .map(|(_, schemes)| *schemes)
}

#[derive(Debug, Clone)]
pub struct DefaultProtocolClients {
    pub supported: bool,
    pub groups: BTreeMap<String, bool>,
}

pub fn reapply_disabled(disabled: &[String]) {
    if !platform::RESET_BY_INSTALLER {
        return;
    }
    for scheme in disabled
        .iter()
        .filter_map(|group| schemes_of(group))
        .flatten()
    {
        if let Err(err) = platform::set_default(scheme, false) {
            tracing::warn!("Could not release {scheme} link type again: {err}");
        }
    }
}

pub fn ensure_app_scheme_registered() {
    #[cfg(target_os = "windows")]
    {
        if !platform::is_default("risuko") {
            let _ = platform::set_default("risuko", true);
        }
    }
}

impl DefaultProtocolClients {
    pub fn unqueried() -> Self {
        Self {
            supported: platform::supported(),
            groups: BTreeMap::new(),
        }
    }
}

pub fn query_default_clients() -> DefaultProtocolClients {
    let supported = platform::supported();
    let is_default = platform::default_check();
    let groups = PROTOCOL_GROUPS
        .iter()
        .map(|(group, schemes)| {
            let all = supported && schemes.iter().all(|s| is_default(s));
            ((*group).to_string(), all)
        })
        .collect();
    DefaultProtocolClients { supported, groups }
}

pub fn set_default_client(group: &str, enabled: bool) -> Result<DefaultProtocolClients, String> {
    let schemes = schemes_of(group).ok_or_else(|| format!("unknown protocol group: {group}"))?;
    if !platform::supported() {
        return Err("default clients cannot be changed on this platform".to_string());
    }
    for scheme in schemes {
        platform::set_default(scheme, enabled)?;
    }
    Ok(query_default_clients())
}
