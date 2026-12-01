use std::collections::BTreeMap;

use serde::Serialize;
use tauri::AppHandle;

const GROUPS: [(&str, &[&str]); 6] = [
    ("magnet", &["magnet"]),
    ("thunder", &["thunder"]),
    ("ed2k", &["ed2k"]),
    ("adc", &["adc", "adcs", "dchub", "nmdc"]),
    ("gnutella", &["gnutella", "gnet"]),
    ("g2", &["g2"]),
];

fn schemes_of(group: &str) -> Option<&'static [&'static str]> {
    GROUPS
        .iter()
        .find(|(name, _)| *name == group)
        .map(|(_, schemes)| *schemes)
}

#[derive(Debug, Serialize)]
pub struct DefaultClients {
    supported: bool,
    groups: BTreeMap<&'static str, bool>,
}

fn read_state(app: &AppHandle) -> DefaultClients {
    let supported = platform::supported();
    let groups = GROUPS
        .iter()
        .map(|(group, schemes)| {
            let all = supported
                && schemes
                    .iter()
                    .all(|scheme| platform::is_default(app, scheme));
            (*group, all)
        })
        .collect();
    DefaultClients { supported, groups }
}

#[tauri::command]
pub async fn default_protocol_clients(app: AppHandle) -> Result<DefaultClients, String> {
    tauri::async_runtime::spawn_blocking(move || read_state(&app))
        .await
        .map_err(|e| e.to_string())
}

#[tauri::command]
pub async fn set_default_protocol_client(
    app: AppHandle,
    group: String,
    enabled: bool,
) -> Result<DefaultClients, String> {
    let schemes = schemes_of(&group).ok_or_else(|| format!("unknown protocol group: {group}"))?;
    if !platform::supported() {
        return Err("default clients cannot be changed on this platform".into());
    }
    tauri::async_runtime::spawn_blocking(move || {
        for scheme in schemes {
            platform::set_default(&app, scheme, enabled)?;
        }
        Ok(read_state(&app))
    })
    .await
    .map_err(|e| e.to_string())?
}

pub fn reapply_disabled(app: &AppHandle, disabled: &[String]) {
    if !platform::RESET_BY_INSTALLER {
        return;
    }
    for scheme in disabled
        .iter()
        .filter_map(|group| schemes_of(group))
        .flatten()
    {
        if let Err(error) = platform::set_default(app, scheme, false) {
            tracing::warn!("could not release the {scheme} link type again: {error}");
        }
    }
}

#[cfg(windows)]
mod platform {
    use tauri::AppHandle;
    use tauri_plugin_deep_link::DeepLinkExt;
    use windows_registry::CURRENT_USER;

    pub const RESET_BY_INSTALLER: bool = true;

    pub fn supported() -> bool {
        true
    }

    pub fn is_default(app: &AppHandle, scheme: &str) -> bool {
        app.deep_link().is_registered(scheme).unwrap_or(false)
    }

    pub fn set_default(app: &AppHandle, scheme: &str, enabled: bool) -> Result<(), String> {
        if enabled {
            return app.deep_link().register(scheme).map_err(|e| e.to_string());
        }
        if !is_default(app, scheme) {
            return Ok(());
        }
        // only the current user's key: a machine-wide key may belong to another program
        let path = format!("Software\\Classes\\{scheme}");
        if CURRENT_USER.open(&path).is_ok() {
            CURRENT_USER.remove_tree(&path).map_err(|e| e.to_string())?;
        }
        if is_default(app, scheme) {
            return Err(format!(
                "{scheme} links are registered for all users and need an administrator to change"
            ));
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use core_foundation::array::{CFArray, CFArrayRef};
    use core_foundation::base::{OSStatus, TCFType};
    use core_foundation::string::{CFString, CFStringRef};
    use tauri::AppHandle;

    use super::NO_OTHER_CLIENT;

    pub const RESET_BY_INSTALLER: bool = false;

    #[link(name = "CoreServices", kind = "framework")]
    extern "C" {
        fn LSCopyDefaultHandlerForURLScheme(scheme: CFStringRef) -> CFStringRef;
        fn LSCopyAllHandlersForURLScheme(scheme: CFStringRef) -> CFArrayRef;
        fn LSSetDefaultHandlerForURLScheme(scheme: CFStringRef, handler: CFStringRef) -> OSStatus;
    }

    pub(super) fn default_handler(scheme: &str) -> Option<String> {
        let scheme = CFString::new(scheme);
        // SAFETY: scheme is a live CFString; a non-null result is owned by us (Copy rule)
        let handler = unsafe { LSCopyDefaultHandlerForURLScheme(scheme.as_concrete_TypeRef()) };
        if handler.is_null() {
            return None;
        }
        // SAFETY: handler is a non-null CFString we own
        Some(unsafe { CFString::wrap_under_create_rule(handler) }.to_string())
    }

    pub(super) fn all_handlers(scheme: &str) -> Vec<String> {
        let scheme = CFString::new(scheme);
        // SAFETY: scheme is a live CFString; a non-null result is owned by us (Copy rule)
        let handlers = unsafe { LSCopyAllHandlersForURLScheme(scheme.as_concrete_TypeRef()) };
        if handlers.is_null() {
            return Vec::new();
        }
        // SAFETY: handlers is a non-null CFArray of CFString that we own
        let handlers: CFArray<CFString> = unsafe { CFArray::wrap_under_create_rule(handlers) };
        handlers.iter().map(|handler| handler.to_string()).collect()
    }

    pub fn supported() -> bool {
        true
    }

    pub fn is_default(app: &AppHandle, scheme: &str) -> bool {
        default_handler(scheme)
            .is_some_and(|handler| handler.eq_ignore_ascii_case(&app.config().identifier))
    }

    pub fn set_default(app: &AppHandle, scheme: &str, enabled: bool) -> Result<(), String> {
        let ours = app.config().identifier.clone();
        let target = if enabled {
            ours
        } else {
            if !is_default(app, scheme) {
                return Ok(());
            }
            all_handlers(scheme)
                .into_iter()
                .find(|handler| !handler.eq_ignore_ascii_case(&ours))
                .ok_or_else(|| NO_OTHER_CLIENT.to_string())?
        };
        let scheme = CFString::new(scheme);
        let target = CFString::new(&target);
        // SAFETY: both arguments are live CFStrings for the duration of the call
        let status = unsafe {
            LSSetDefaultHandlerForURLScheme(
                scheme.as_concrete_TypeRef(),
                target.as_concrete_TypeRef(),
            )
        };
        if status == 0 {
            Ok(())
        } else {
            Err(format!("LaunchServices refused the change ({status})"))
        }
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
const NO_OTHER_CLIENT: &str = "preferences.protocols-no-other-client";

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

    use tauri::AppHandle;
    use tauri_plugin_deep_link::DeepLinkExt;

    use super::{mimeapps, NO_OTHER_CLIENT};

    pub const RESET_BY_INSTALLER: bool = false;

    pub fn supported() -> bool {
        std::env::var_os("FLATPAK_ID").is_none() && !Path::new("/.flatpak-info").exists()
    }

    fn home() -> Option<PathBuf> {
        std::env::var_os("HOME").map(PathBuf::from)
    }

    fn config_file() -> Option<PathBuf> {
        let dir = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| home().map(|home| home.join(".config")))?;
        Some(dir.join("mimeapps.list"))
    }

    fn application_dirs() -> Vec<PathBuf> {
        let mut dirs = Vec::new();
        if let Some(data_home) = std::env::var_os("XDG_DATA_HOME")
            .filter(|value| !value.is_empty())
            .map(PathBuf::from)
            .or_else(|| home().map(|home| home.join(".local/share")))
        {
            dirs.push(data_home.join("applications"));
        }
        let system = std::env::var("XDG_DATA_DIRS")
            .ok()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| "/usr/local/share:/usr/share".to_string());
        dirs.extend(
            system
                .split(':')
                .filter(|dir| !dir.is_empty())
                .map(|dir| Path::new(dir).join("applications")),
        );
        dirs
    }

    fn handler_id() -> Option<String> {
        let exe = std::env::current_exe().ok()?;
        Some(format!("{}-handler.desktop", exe.file_name()?.to_str()?))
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

    fn our_desktop_ids() -> Vec<String> {
        let Some(exe_name) = std::env::current_exe().ok().and_then(|exe| {
            exe.file_name()
                .map(|name| name.to_string_lossy().into_owned())
        }) else {
            return Vec::new();
        };
        let appimage = std::env::var("APPIMAGE").ok();
        desktop_entries()
            .into_iter()
            .filter(|(_, text)| mimeapps::launches(text, &exe_name, appimage.as_deref()))
            .map(|(id, _)| id)
            .collect()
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

    fn restore_config(path: &Path, existed: bool, content: &str) {
        let restored = if existed {
            write_config(path, content)
        } else {
            std::fs::remove_file(path).map_err(|e| e.to_string())
        };
        if let Err(e) = restored {
            tracing::warn!("could not restore {}: {e}", path.display());
        }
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

    fn effective_default(mime: &str) -> Option<String> {
        let queried = std::process::Command::new("xdg-mime")
            .args(["query", "default", mime])
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|output| String::from_utf8_lossy(&output.stdout).trim().to_string());
        match queried {
            Some(id) => (!id.is_empty()).then_some(id),
            None => mimeapps::default_of(&read_config().1, mime),
        }
    }

    fn all_ids() -> Vec<String> {
        let mut ids = our_desktop_ids();
        if let Some(handler) = handler_id() {
            if !ids.contains(&handler) {
                ids.push(handler);
            }
        }
        ids
    }

    pub(super) fn handles(scheme: &str) -> bool {
        effective_default(&format!("x-scheme-handler/{scheme}"))
            .is_some_and(|id| all_ids().contains(&id))
    }

    pub(super) fn claim(scheme: &str, preferred: &str) -> Result<(), String> {
        let mime = format!("x-scheme-handler/{scheme}");
        let (path, content) = read_config();
        write_config(
            &path,
            &mimeapps::claim(&content, &mime, &all_ids(), preferred),
        )
    }

    pub(super) fn release(scheme: &str) -> Result<(), String> {
        let mime = format!("x-scheme-handler/{scheme}");
        let ours = all_ids();
        let (path, original) = read_config();
        let existed = path.exists();
        let released = mimeapps::release(&original, &mime, &ours);
        write_config(&path, &released)?;
        if !handles(scheme) {
            return Ok(());
        }
        // without a desktop environment xdg-open ignores removed associations
        let Some(other) = other_handler(&mime, &ours) else {
            restore_config(&path, existed, &original);
            return Err(NO_OTHER_CLIENT.to_string());
        };
        write_config(&path, &mimeapps::hand_over(&released, &mime, &other))?;
        if handles(scheme) {
            restore_config(&path, existed, &original);
            return Err(format!(
                "{scheme} links still open with Risuko; change it in the system settings"
            ));
        }
        Ok(())
    }

    pub fn is_default(_app: &AppHandle, scheme: &str) -> bool {
        handles(scheme)
    }

    pub fn set_default(app: &AppHandle, scheme: &str, enabled: bool) -> Result<(), String> {
        if enabled {
            let preferred = match our_desktop_ids().into_iter().next() {
                Some(id) => id,
                None => {
                    app.deep_link()
                        .register(scheme)
                        .map_err(|e| e.to_string())?;
                    handler_id().ok_or("the handler file has no usable name")?
                }
            };
            return claim(scheme, &preferred);
        }
        release(scheme)
    }
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
mod platform {
    use tauri::AppHandle;

    pub const RESET_BY_INSTALLER: bool = false;

    pub fn supported() -> bool {
        false
    }

    pub fn is_default(_app: &AppHandle, _scheme: &str) -> bool {
        false
    }

    pub fn set_default(_app: &AppHandle, _scheme: &str, _enabled: bool) -> Result<(), String> {
        Err("default clients cannot be changed on this platform".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_grouped_link_type_is_one_the_bundle_declares() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../../../tauri.conf.json")).unwrap();
        let declared: Vec<&str> = config["plugins"]["deep-link"]["desktop"]["schemes"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|scheme| scheme.as_str())
            .collect();
        let grouped: Vec<&str> = GROUPS
            .iter()
            .flat_map(|(_, schemes)| schemes.iter().copied())
            .collect();
        for scheme in &grouped {
            assert!(declared.contains(scheme), "{scheme} is not declared");
        }
        for scheme in declared.iter().filter(|scheme| **scheme != "risuko") {
            assert!(grouped.contains(scheme), "{scheme} has no checkbox");
        }
    }

    #[test]
    fn groups_resolve_to_their_link_types() {
        assert_eq!(
            schemes_of("adc"),
            Some(&["adc", "adcs", "dchub", "nmdc"][..])
        );
        assert_eq!(schemes_of("magnet"), Some(&["magnet"][..]));
        assert_eq!(schemes_of("risuko"), None);
        assert_eq!(schemes_of(""), None);
    }

    fn ours() -> Vec<String> {
        vec![
            "Risuko.desktop".to_string(),
            "risuko-handler.desktop".to_string(),
        ]
    }

    #[test]
    fn claiming_writes_a_default_into_an_empty_file() {
        let out = mimeapps::claim("", "x-scheme-handler/magnet", &ours(), "Risuko.desktop");
        assert_eq!(
            out,
            "[Default Applications]\nx-scheme-handler/magnet=Risuko.desktop;\n"
        );
        assert_eq!(
            mimeapps::default_of(&out, "x-scheme-handler/magnet").as_deref(),
            Some("Risuko.desktop")
        );
        assert_eq!(
            mimeapps::claim(&out, "x-scheme-handler/magnet", &ours(), "Risuko.desktop"),
            out
        );
    }

    #[test]
    fn claiming_keeps_other_apps_as_fallbacks_and_lifts_a_removal() {
        let before = "# kept comment\n[Default Applications]\ntext/html=firefox.desktop\nx-scheme-handler/magnet = transmission.desktop;Risuko.desktop\n\n[Removed Associations]\nx-scheme-handler/magnet=Risuko.desktop;other.desktop;\nx-scheme-handler/ed2k=Risuko.desktop;\n";
        let out = mimeapps::claim(before, "x-scheme-handler/magnet", &ours(), "Risuko.desktop");
        assert_eq!(
            out,
            "# kept comment\n[Default Applications]\ntext/html=firefox.desktop\nx-scheme-handler/magnet=Risuko.desktop;transmission.desktop;\n\n[Removed Associations]\nx-scheme-handler/magnet=other.desktop;\nx-scheme-handler/ed2k=Risuko.desktop;\n"
        );
    }

    #[test]
    fn releasing_removes_every_association_and_records_the_removal() {
        let before = "[Added Associations]\nx-scheme-handler/magnet=Risuko.desktop;transmission.desktop;\n\n[Default Applications]\nx-scheme-handler/magnet=Risuko.desktop;\nx-scheme-handler/ed2k=Risuko.desktop;\n";
        let out = mimeapps::release(before, "x-scheme-handler/magnet", &ours());
        assert_eq!(
            out,
            "[Added Associations]\nx-scheme-handler/magnet=transmission.desktop;\n\n[Default Applications]\nx-scheme-handler/ed2k=Risuko.desktop;\n\n[Removed Associations]\nx-scheme-handler/magnet=Risuko.desktop;risuko-handler.desktop;\n"
        );
        assert_eq!(mimeapps::default_of(&out, "x-scheme-handler/magnet"), None);
        assert_eq!(
            mimeapps::release(&out, "x-scheme-handler/magnet", &ours()),
            out
        );
        let again = mimeapps::claim(&out, "x-scheme-handler/magnet", &ours(), "Risuko.desktop");
        assert_eq!(
            mimeapps::default_of(&again, "x-scheme-handler/magnet").as_deref(),
            Some("Risuko.desktop")
        );
        assert!(!again.contains("[Removed Associations]\nx-scheme-handler/magnet"));
    }

    #[test]
    fn releasing_leaves_another_apps_default_in_place() {
        let before = "[Default Applications]\nx-scheme-handler/magnet=transmission.desktop;\n";
        let out = mimeapps::release(before, "x-scheme-handler/magnet", &ours());
        assert_eq!(
            mimeapps::default_of(&out, "x-scheme-handler/magnet").as_deref(),
            Some("transmission.desktop")
        );
    }

    #[test]
    fn handing_over_puts_the_other_app_first_and_keeps_our_removal() {
        let released = mimeapps::release(
            "[Default Applications]\nx-scheme-handler/magnet=Risuko.desktop;\n",
            "x-scheme-handler/magnet",
            &ours(),
        );
        let out = mimeapps::hand_over(&released, "x-scheme-handler/magnet", "other.desktop");
        assert_eq!(
            out,
            "[Default Applications]\nx-scheme-handler/magnet=other.desktop;\n\n[Removed Associations]\nx-scheme-handler/magnet=Risuko.desktop;risuko-handler.desktop;\n"
        );
        assert_eq!(
            mimeapps::hand_over(&out, "x-scheme-handler/magnet", "other.desktop"),
            out
        );
    }

    #[test]
    fn only_visible_entries_that_list_the_link_type_can_take_over() {
        let listed =
            "[Desktop Entry]\nExec=other %U\nMimeType=text/html;x-scheme-handler/magnet;\n";
        let hidden = "[Desktop Entry]\nHidden=true\nMimeType=x-scheme-handler/magnet;\n";
        let elsewhere = "[Desktop Entry]\nMimeType=x-scheme-handler/magnetic;\n[Desktop Action A]\nMimeType=x-scheme-handler/magnet;\n";
        assert!(mimeapps::declares(listed, "x-scheme-handler/magnet"));
        assert!(!mimeapps::declares(hidden, "x-scheme-handler/magnet"));
        assert!(!mimeapps::declares(elsewhere, "x-scheme-handler/magnet"));
    }

    #[test]
    fn desktop_entries_are_matched_by_the_program_they_start() {
        let packaged =
            "[Desktop Entry]\nName=Risuko\nExec=risuko %U\nMimeType=x-scheme-handler/magnet;\n";
        let quoted = "[Desktop Entry]\nExec=\"/opt/Risuko App/risuko\" %u\n";
        let appimage = "[Desktop Entry]\nExec=/home/u/Apps/Risuko.AppImage %U\n";
        let other =
            "[Desktop Entry]\nExec=transmission-gtk %U\n[Desktop Action New]\nExec=risuko --new\n";
        assert!(mimeapps::launches(packaged, "risuko", None));
        assert!(mimeapps::launches(quoted, "risuko", None));
        assert!(mimeapps::launches(
            appimage,
            "risuko",
            Some("/home/u/Apps/Risuko.AppImage")
        ));
        assert!(!mimeapps::launches(appimage, "risuko", None));
        assert!(!mimeapps::launches(other, "risuko", None));
        assert!(!mimeapps::launches("", "risuko", None));
    }

    #[cfg(target_os = "linux")]
    #[test]
    #[ignore = "rewrites XDG_* for the whole process; run alone with --ignored"]
    fn linux_claim_and_release_move_the_desktop_default() {
        let root = tempfile::tempdir().unwrap();
        let apps = root.path().join("data/applications");
        std::fs::create_dir_all(&apps).unwrap();
        let exe = std::env::current_exe().unwrap();
        std::fs::write(
            apps.join("Risuko.desktop"),
            format!("[Desktop Entry]\nType=Application\nName=Risuko\nExec={} %U\nMimeType=x-scheme-handler/magnet;\n", exe.display()),
        )
        .unwrap();
        std::fs::write(
            apps.join("other.desktop"),
            "[Desktop Entry]\nType=Application\nName=Other\nExec=/bin/true %U\nMimeType=x-scheme-handler/magnet;\n",
        )
        .unwrap();
        // SAFETY: this test is ignored by default and run on its own
        unsafe {
            std::env::set_var("HOME", root.path());
            std::env::set_var("XDG_CONFIG_HOME", root.path().join("config"));
            std::env::set_var("XDG_DATA_HOME", root.path().join("data"));
            std::env::set_var("XDG_DATA_DIRS", root.path().join("system"));
            std::env::remove_var("XDG_CURRENT_DESKTOP");
        }
        let _ = std::process::Command::new("update-desktop-database")
            .arg(&apps)
            .status();
        let gio_default = || {
            let out = std::process::Command::new("gio")
                .args(["mime", "x-scheme-handler/magnet"])
                .output()
                .expect("gio is needed for this check");
            String::from_utf8_lossy(&out.stdout).into_owned()
        };

        platform::claim("magnet", "Risuko.desktop").unwrap();
        assert!(platform::handles("magnet"));
        assert!(
            gio_default().contains("Risuko.desktop"),
            "{}",
            gio_default()
        );

        platform::release("magnet").unwrap();
        assert!(!platform::handles("magnet"));
        let after = gio_default();
        let default_line = after.lines().next().unwrap_or_default();
        assert!(default_line.contains("other.desktop"), "{after}");
        assert!(!after.contains("Risuko.desktop"), "{after}");

        platform::claim("magnet", "Risuko.desktop").unwrap();
        assert!(platform::handles("magnet"));
        assert!(gio_default()
            .lines()
            .next()
            .unwrap_or_default()
            .contains("Risuko.desktop"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn an_unclaimed_link_type_has_no_handler() {
        assert_eq!(platform::default_handler("risuko-no-such-link-type"), None);
        assert!(platform::all_handlers("risuko-no-such-link-type").is_empty());
        assert!(platform::default_handler("https").is_some());
    }
}
