use std::collections::BTreeMap;

use serde::Serialize;

#[cfg(target_os = "macos")]
const APP_IDENTIFIER: &str = "app.risuko.Risuko";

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

#[derive(Debug, Clone, Serialize)]
pub struct DefaultProtocolClients {
    pub supported: bool,
    pub groups: BTreeMap<String, bool>,
}

pub fn ensure_app_scheme_registered() {
    #[cfg(target_os = "windows")]
    {
        if !platform::is_default("risuko") {
            let _ = platform::set_default("risuko", true);
        }
    }
}

pub fn query_default_clients() -> DefaultProtocolClients {
    let supported = platform::supported();
    let groups = PROTOCOL_GROUPS
        .iter()
        .map(|(group, schemes)| {
            let all = supported && schemes.iter().all(|s| platform::is_default(s));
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

#[cfg(target_os = "macos")]
mod platform {
    use core_foundation::array::{CFArray, CFArrayRef};
    use core_foundation::base::{OSStatus, TCFType};
    use core_foundation::string::{CFString, CFStringRef};

    use super::APP_IDENTIFIER;

    #[link(name = "CoreServices", kind = "framework")]
    extern "C" {
        fn LSCopyDefaultHandlerForURLScheme(scheme: CFStringRef) -> CFStringRef;
        fn LSCopyAllHandlersForURLScheme(scheme: CFStringRef) -> CFArrayRef;
        fn LSSetDefaultHandlerForURLScheme(scheme: CFStringRef, handler: CFStringRef) -> OSStatus;
    }

    pub fn supported() -> bool {
        true
    }

    fn default_handler(scheme: &str) -> Option<String> {
        let scheme = CFString::new(scheme);
        // SAFETY: scheme is a valid CFString; returned non-null CFString is owned per Copy rule
        let handler = unsafe { LSCopyDefaultHandlerForURLScheme(scheme.as_concrete_TypeRef()) };
        if handler.is_null() {
            return None;
        }
        // SAFETY: handler is a non-null owned CFString
        Some(unsafe { CFString::wrap_under_create_rule(handler) }.to_string())
    }

    fn all_handlers(scheme: &str) -> Vec<String> {
        let scheme = CFString::new(scheme);
        // SAFETY: scheme is a valid CFString; returned non-null CFArray is owned per Copy rule
        let handlers = unsafe { LSCopyAllHandlersForURLScheme(scheme.as_concrete_TypeRef()) };
        if handlers.is_null() {
            return Vec::new();
        }
        // SAFETY: handlers is a non-null owned CFArray of CFString
        let handlers: CFArray<CFString> = unsafe { CFArray::wrap_under_create_rule(handlers) };
        handlers.iter().map(|h| h.to_string()).collect()
    }

    pub fn is_default(scheme: &str) -> bool {
        default_handler(scheme).is_some_and(|h| h.eq_ignore_ascii_case(APP_IDENTIFIER))
    }

    pub fn set_default(scheme: &str, enabled: bool) -> Result<(), String> {
        let target = if enabled {
            APP_IDENTIFIER.to_string()
        } else {
            if !is_default(scheme) {
                return Ok(());
            }
            all_handlers(scheme)
                .into_iter()
                .find(|h| !h.eq_ignore_ascii_case(APP_IDENTIFIER))
                .ok_or_else(|| "preferences.protocols-no-other-client".to_string())?
        };
        let scheme_cf = CFString::new(scheme);
        let target_cf = CFString::new(&target);
        // SAFETY: both CFStrings remain alive for the duration of the call
        let status = unsafe {
            LSSetDefaultHandlerForURLScheme(
                scheme_cf.as_concrete_TypeRef(),
                target_cf.as_concrete_TypeRef(),
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(format!("LaunchServices refused change ({status})"))
        }
    }
}

#[cfg(target_os = "windows")]
mod platform {
    use windows_registry::CURRENT_USER;

    pub fn supported() -> bool {
        true
    }

    pub fn is_default(scheme: &str) -> bool {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let exe_str = exe.to_string_lossy().to_ascii_lowercase();
        let path = format!("Software\\Classes\\{scheme}\\shell\\open\\command");
        CURRENT_USER
            .open(&path)
            .ok()
            .and_then(|k| k.get_string("").ok())
            .is_some_and(|cmd| cmd.to_ascii_lowercase().contains(&exe_str))
    }

    pub fn set_default(scheme: &str, enabled: bool) -> Result<(), String> {
        let base = format!("Software\\Classes\\{scheme}");
        if !enabled {
            if !is_default(scheme) {
                return Ok(());
            }
            if CURRENT_USER.open(&base).is_ok() {
                CURRENT_USER.remove_tree(&base).map_err(|e| e.to_string())?;
            }
            return Ok(());
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let key = CURRENT_USER.create(&base).map_err(|e| e.to_string())?;
        key.set_string("", &format!("URL:{scheme} Protocol"))
            .map_err(|e| e.to_string())?;
        key.set_string("URL Protocol", "")
            .map_err(|e| e.to_string())?;
        let cmd_key = CURRENT_USER
            .create(format!("{base}\\shell\\open\\command"))
            .map_err(|e| e.to_string())?;
        cmd_key
            .set_string("", &format!("\"{}\" \"%1\"", exe.display()))
            .map_err(|e| e.to_string())
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::path::Path;
    use std::process::Command;

    const DESKTOP_ENTRY: &str = "app.risuko.Risuko.desktop";

    pub fn supported() -> bool {
        std::env::var_os("FLATPAK_ID").is_none() && !Path::new("/.flatpak-info").exists()
    }

    pub fn is_default(scheme: &str) -> bool {
        let mime = format!("x-scheme-handler/{scheme}");
        Command::new("xdg-mime")
            .args(["query", "default", &mime])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
            .is_some_and(|id| id.eq_ignore_ascii_case(DESKTOP_ENTRY))
    }

    pub fn set_default(scheme: &str, enabled: bool) -> Result<(), String> {
        if !enabled {
            return Err("preferences.protocols-no-other-client".to_string());
        }
        let mime = format!("x-scheme-handler/{scheme}");
        let status = Command::new("xdg-mime")
            .args(["default", DESKTOP_ENTRY, &mime])
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err("xdg-mime failed".to_string())
        }
    }
}
