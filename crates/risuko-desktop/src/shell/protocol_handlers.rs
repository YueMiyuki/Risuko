use std::collections::BTreeMap;

use serde::Serialize;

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

#[cfg(target_os = "macos")]
mod platform {
    use core_foundation::array::{CFArray, CFArrayRef};
    use core_foundation::base::{OSStatus, TCFType};
    use core_foundation::string::{CFString, CFStringRef};

    use crate::APP_IDENTIFIER;

    pub const RESET_BY_INSTALLER: bool = false;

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

    pub fn default_check() -> fn(&str) -> bool {
        is_default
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
    use windows_registry::{CURRENT_USER, LOCAL_MACHINE};

    pub const RESET_BY_INSTALLER: bool = true;

    pub fn supported() -> bool {
        true
    }

    fn key_points_to_exe(root: &windows_registry::Key, scheme: &str, exe_lower: &str) -> bool {
        let path = format!("Software\\Classes\\{scheme}\\shell\\open\\command");
        root.open(&path)
            .ok()
            .and_then(|k| k.get_string("").ok())
            .is_some_and(|cmd| cmd.to_ascii_lowercase().contains(exe_lower))
    }

    pub fn default_check() -> fn(&str) -> bool {
        is_default
    }

    pub fn is_default(scheme: &str) -> bool {
        let Ok(exe) = std::env::current_exe() else {
            return false;
        };
        let exe_lower = exe.to_string_lossy().to_ascii_lowercase();
        key_points_to_exe(CURRENT_USER, scheme, &exe_lower)
            || key_points_to_exe(LOCAL_MACHINE, scheme, &exe_lower)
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
            if is_default(scheme) {
                return Err(format!(
                    "{scheme} links are registered for all users and need an administrator to change"
                ));
            }
            return Ok(());
        }
        let exe = std::env::current_exe().map_err(|e| e.to_string())?;
        let key = CURRENT_USER.create(&base).map_err(|e| e.to_string())?;
        key.set_string("", &format!("URL:{scheme} Protocol"))
            .map_err(|e| e.to_string())?;
        key.set_string("URL Protocol", "")
            .map_err(|e| e.to_string())?;
        let icon_key = CURRENT_USER
            .create(format!("{base}\\DefaultIcon"))
            .map_err(|e| e.to_string())?;
        icon_key
            .set_string("", &format!("\"{}\",0", exe.display()))
            .map_err(|e| e.to_string())?;
        let cmd_key = CURRENT_USER
            .create(format!("{base}\\shell\\open\\command"))
            .map_err(|e| e.to_string())?;
        cmd_key
            .set_string("", &format!("\"{}\" \"%1\"", exe.display()))
            .map_err(|e| e.to_string())
    }
}

#[cfg(any(target_os = "linux", test))]
mod mimeapps {
    const DEFAULTS: &str = "Default Applications";
    const ADDED: &str = "Added Associations";
    const REMOVED: &str = "Removed Associations";

    fn group_of(line: &str) -> Option<&str> {
        line.trim().strip_prefix('[')?.strip_suffix(']')
    }

    fn entry_of(line: &str) -> Option<(&str, &str)> {
        let line = line.trim();
        if line.starts_with('#') {
            return None;
        }
        let (key, value) = line.split_once('=')?;
        Some((key.trim(), value.trim()))
    }

    fn ids_of(value: &str) -> Vec<String> {
        value
            .split(';')
            .map(str::trim)
            .filter(|id| !id.is_empty())
            .map(str::to_string)
            .collect()
    }

    fn list_of(content: &str, group: &str, key: &str) -> Vec<String> {
        let mut current = "";
        for line in content.lines() {
            if let Some(name) = group_of(line) {
                current = name;
            } else if current == group {
                if let Some((found, value)) = entry_of(line) {
                    if found == key {
                        return ids_of(value);
                    }
                }
            }
        }
        Vec::new()
    }

    fn with_list(
        content: &str,
        group: &str,
        key: &str,
        change: impl FnOnce(Vec<String>) -> Vec<String>,
    ) -> String {
        let mut lines: Vec<String> = content.lines().map(str::to_string).collect();
        let mut current = String::new();
        let mut entry_at = None;
        let mut group_end = None;
        for (index, line) in lines.iter().enumerate() {
            if let Some(name) = group_of(line) {
                current = name.to_string();
                if current == group && group_end.is_none() {
                    group_end = Some(index + 1);
                }
            } else if current == group {
                if entry_at.is_none() && entry_of(line).is_some_and(|(found, _)| found == key) {
                    entry_at = Some(index);
                }
                if !line.trim().is_empty() {
                    group_end = Some(index + 1);
                }
            }
        }
        let existing = entry_at
            .and_then(|index| entry_of(&lines[index]).map(|(_, value)| ids_of(value)))
            .unwrap_or_default();
        let next = change(existing);
        let rendered = (!next.is_empty()).then(|| format!("{key}={};", next.join(";")));
        match (entry_at, rendered) {
            (Some(index), Some(line)) => lines[index] = line,
            (Some(index), None) => {
                lines.remove(index);
            }
            (None, Some(line)) => match group_end {
                Some(index) => lines.insert(index, line),
                None => {
                    if lines.last().is_some_and(|last| !last.trim().is_empty()) {
                        lines.push(String::new());
                    }
                    lines.push(format!("[{group}]"));
                    lines.push(line);
                }
            },
            (None, None) => {}
        }
        let mut out = lines.join("\n");
        if !out.is_empty() {
            out.push('\n');
        }
        out
    }

    fn without(list: Vec<String>, ours: &[String]) -> Vec<String> {
        list.into_iter().filter(|id| !ours.contains(id)).collect()
    }

    pub fn default_of(content: &str, mime: &str) -> Option<String> {
        list_of(content, DEFAULTS, mime).into_iter().next()
    }

    pub fn claim(content: &str, mime: &str, ours: &[String], preferred: &str) -> String {
        let content = with_list(content, REMOVED, mime, |list| without(list, ours));
        with_list(&content, DEFAULTS, mime, |list| {
            let mut next = vec![preferred.to_string()];
            next.extend(without(list, ours));
            next
        })
    }

    pub fn release(content: &str, mime: &str, ours: &[String]) -> String {
        let content = with_list(content, DEFAULTS, mime, |list| without(list, ours));
        let content = with_list(&content, ADDED, mime, |list| without(list, ours));
        with_list(&content, REMOVED, mime, |list| {
            let mut next = without(list, ours);
            next.extend(ours.iter().cloned());
            next
        })
    }

    pub fn hand_over(content: &str, mime: &str, other: &str) -> String {
        with_list(content, DEFAULTS, mime, |list| {
            let mut next = vec![other.to_string()];
            next.extend(list.into_iter().filter(|id| id != other));
            next
        })
    }

    fn entry_value<'a>(desktop_entry: &'a str, key: &str) -> Option<&'a str> {
        let mut in_entry = false;
        for line in desktop_entry.lines() {
            if let Some(name) = group_of(line) {
                in_entry = name == "Desktop Entry";
            } else if in_entry {
                if let Some((found, value)) = entry_of(line) {
                    if found == key {
                        return Some(value);
                    }
                }
            }
        }
        None
    }

    pub fn exec_program(desktop_entry: &str) -> Option<String> {
        let value = entry_value(desktop_entry, "Exec")?;
        let program = match value.strip_prefix('"') {
            Some(quoted) => quoted.split('"').next()?,
            None => value.split_whitespace().next()?,
        };
        Some(program.to_string())
    }

    pub fn declares(desktop_entry: &str, mime: &str) -> bool {
        entry_value(desktop_entry, "Hidden") != Some("true")
            && entry_value(desktop_entry, "MimeType")
                .is_some_and(|value| value.split(';').any(|listed| listed.trim() == mime))
    }

    pub fn launches(desktop_entry: &str, exe_name: &str, appimage: Option<&str>) -> bool {
        exec_program(desktop_entry).is_some_and(|program| {
            appimage.is_some_and(|path| path == program)
                || program.rsplit('/').next() == Some(exe_name)
        })
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use super::mimeapps;

    const DEFAULT_DESKTOP_ENTRY: &str = "app.risuko.Risuko.desktop";
    const NO_OTHER_CLIENT: &str = "preferences.protocols-no-other-client";
    pub const RESET_BY_INSTALLER: bool = false;

    pub fn supported() -> bool {
        std::env::var_os("FLATPAK_ID").is_none() && !Path::new("/.flatpak-info").exists()
    }

    fn home() -> Option<PathBuf> {
        std::env::var_os("HOME").map(PathBuf::from)
    }

    fn config_file() -> Option<PathBuf> {
        let dir = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home().map(|h| h.join(".config")))?;
        Some(dir.join("mimeapps.list"))
    }

    fn application_dirs() -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(data_home) = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| home().map(|h| h.join(".local/share")))
        {
            dirs.push(data_home.join("applications"));
        }
        let system = std::env::var("XDG_DATA_DIRS")
            .ok()
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
        dirs.extend(
            system
                .split(':')
                .filter(|d| !d.is_empty())
                .map(|d| Path::new(d).join("applications")),
        );
        dirs
    }

    fn desktop_entries() -> Vec<(String, String)> {
        let mut found: Vec<(String, String)> = Vec::new();
        for dir in application_dirs() {
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let Some(id) = entry.file_name().to_str().map(str::to_string) else {
                    continue;
                };
                if !id.ends_with(".desktop") || found.iter().any(|(seen, _)| *seen == id) {
                    continue;
                }
                if let Ok(text) = std::fs::read_to_string(entry.path()) {
                    found.push((id, text));
                }
            }
        }
        found
    }

    fn ensure_fallback_desktop_entry() -> Option<String> {
        let exe = std::env::var("APPIMAGE")
            .ok()
            .filter(|s| !s.trim().is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::current_exe().ok())?;
        let exe_name = exe.file_name()?.to_string_lossy().into_owned();
        let dir = application_dirs().into_iter().next()?;
        std::fs::create_dir_all(&dir).ok()?;
        let desktop_id = format!("{exe_name}-handler.desktop");
        let path = dir.join(&desktop_id);
        let exec_escaped = exe.to_string_lossy().replace('"', "\\\"");
        let body = format!(
            "[Desktop Entry]\nType=Application\nName=Risuko\nExec=\"{exec_escaped}\" %u\nNoDisplay=true\nTerminal=false\n"
        );
        std::fs::write(&path, body).ok()?;
        Some(desktop_id)
    }

    fn our_desktop_ids() -> Vec<String> {
        let Some(exe_name) = std::env::current_exe().ok().and_then(|exe| {
            exe.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        }) else {
            return vec![DEFAULT_DESKTOP_ENTRY.to_string()];
        };
        let appimage = std::env::var("APPIMAGE").ok();
        let mut ids: Vec<String> = desktop_entries()
            .into_iter()
            .filter(|(_, text)| mimeapps::launches(text, &exe_name, appimage.as_deref()))
            .map(|(id, _)| id)
            .collect();
        if !ids.iter().any(|id| id == DEFAULT_DESKTOP_ENTRY) {
            ids.push(DEFAULT_DESKTOP_ENTRY.to_string());
        }
        ids
    }

    fn other_handler(mime: &str, ours: &[String]) -> Option<String> {
        desktop_entries()
            .into_iter()
            .find(|(id, text)| !ours.contains(id) && mimeapps::declares(text, mime))
            .map(|(id, _)| id)
    }

    fn read_config() -> (PathBuf, String) {
        let path = config_file().unwrap_or_else(|| PathBuf::from("mimeapps.list"));
        let content = std::fs::read_to_string(&path).unwrap_or_default();
        (path, content)
    }

    fn write_config(path: &Path, content: &str) -> Result<(), String> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let temp = path.with_extension(format!("list.{}.tmp", std::process::id()));
        std::fs::write(&temp, content).map_err(|e| e.to_string())?;
        std::fs::rename(&temp, path).map_err(|e| {
            let _ = std::fs::remove_file(&temp);
            e.to_string()
        })
    }

    fn restore_config(path: &Path, existed: bool, content: &str) {
        let _ = if existed {
            write_config(path, content)
        } else {
            std::fs::remove_file(path).map_err(|e| e.to_string())
        };
    }

    fn effective_default(mime: &str) -> Option<String> {
        let queried = Command::new("xdg-mime")
            .args(["query", "default", mime])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string());
        match queried {
            Some(id) => (!id.is_empty()).then_some(id),
            None => mimeapps::default_of(&read_config().1, mime),
        }
    }

    fn handles(scheme: &str, ours: &[String]) -> bool {
        let mime = format!("x-scheme-handler/{scheme}");
        effective_default(&mime).is_some_and(|id| ours.contains(&id))
    }

    pub fn is_default(scheme: &str) -> bool {
        handles(scheme, &our_desktop_ids())
    }

    // finding our desktop ids reads every desktop file, so once serves all the schemes
    pub fn default_check() -> impl Fn(&str) -> bool {
        let ours = our_desktop_ids();
        move |scheme| handles(scheme, &ours)
    }

    pub fn set_default(scheme: &str, enabled: bool) -> Result<(), String> {
        let mime = format!("x-scheme-handler/{scheme}");
        let ours = our_desktop_ids();
        let (path, original) = read_config();
        if enabled {
            let mut ours = ours;
            let has_installed = ours
                .iter()
                .any(|id| desktop_entries().iter().any(|(entry_id, _)| entry_id == id));
            if !has_installed {
                if let Some(fallback_id) = ensure_fallback_desktop_entry() {
                    ours.insert(0, fallback_id);
                }
            }
            let preferred = ours
                .first()
                .map(String::as_str)
                .unwrap_or(DEFAULT_DESKTOP_ENTRY);
            return write_config(&path, &mimeapps::claim(&original, &mime, &ours, preferred));
        }
        let existed = path.exists();
        let released = mimeapps::release(&original, &mime, &ours);
        write_config(&path, &released)?;
        if !is_default(scheme) {
            return Ok(());
        }
        let Some(other) = other_handler(&mime, &ours) else {
            restore_config(&path, existed, &original);
            return Err(NO_OTHER_CLIENT.to_string());
        };
        write_config(&path, &mimeapps::hand_over(&released, &mime, &other))?;
        if is_default(scheme) {
            restore_config(&path, existed, &original);
            return Err(format!(
                "{scheme} links still open with Risuko; change it in the system settings"
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::mimeapps;

    #[test]
    fn mimeapps_claim_release_and_handover_round_trip() {
        let ours = vec!["app.risuko.Risuko.desktop".to_string()];
        let claimed = mimeapps::claim("", "x-scheme-handler/magnet", &ours, &ours[0]);
        assert_eq!(
            mimeapps::default_of(&claimed, "x-scheme-handler/magnet").as_deref(),
            Some("app.risuko.Risuko.desktop")
        );
        let released = mimeapps::release(&claimed, "x-scheme-handler/magnet", &ours);
        assert_eq!(
            mimeapps::default_of(&released, "x-scheme-handler/magnet"),
            None
        );
        assert!(released.contains("[Removed Associations]"));
        let handed = mimeapps::hand_over(&released, "x-scheme-handler/magnet", "other.desktop");
        assert_eq!(
            mimeapps::default_of(&handed, "x-scheme-handler/magnet").as_deref(),
            Some("other.desktop")
        );
        let entry = "[Desktop Entry]\nExec=/usr/bin/risuko %U\nMimeType=x-scheme-handler/magnet;\n";
        assert!(mimeapps::declares(entry, "x-scheme-handler/magnet"));
        assert!(mimeapps::launches(entry, "risuko", None));
        assert!(!mimeapps::declares(entry, "x-scheme-handler/ed2k"));
    }
}
