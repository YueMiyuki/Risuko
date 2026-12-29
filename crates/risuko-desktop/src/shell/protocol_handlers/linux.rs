use std::path::{Path, PathBuf};
use std::process::Command;

use super::mimeapps;
use crate::shell::os_services::{appimage, desktop_exec_argument, is_flatpak};

const DEFAULT_DESKTOP_ENTRY: &str = "app.risuko.Risuko.desktop";
const NO_OTHER_CLIENT: &str = "preferences.protocols-no-other-client";
pub const RESET_BY_INSTALLER: bool = false;

pub fn supported() -> bool {
    !is_flatpak()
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
    let exe = appimage().or_else(|| std::env::current_exe().ok())?;
    let exe_name = exe.file_name()?.to_string_lossy().into_owned();
    let dir = application_dirs().into_iter().next()?;
    std::fs::create_dir_all(&dir).ok()?;
    let desktop_id = format!("{exe_name}-handler.desktop");
    let path = dir.join(&desktop_id);
    let program = desktop_exec_argument(&exe);
    let body = format!(
        "[Desktop Entry]\nType=Application\nName=Risuko\nExec={program} %u\nNoDisplay=true\nTerminal=false\n"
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
    let appimage = appimage().map(|path| path.to_string_lossy().into_owned());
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

fn read_config() -> Result<(PathBuf, String), String> {
    let path = config_file().ok_or("cannot resolve the mimeapps.list directory")?;
    // a link into a dotfiles folder stays a link
    let path = std::fs::canonicalize(&path).unwrap_or(path);
    let content = mimeapps::read(&path)?;
    Ok((path, content))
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
        None => mimeapps::default_of(&read_config().ok()?.1, mime),
    }
}

fn handles(scheme: &str, ours: &[String]) -> bool {
    let mime = format!("x-scheme-handler/{scheme}");
    effective_default(&mime).is_some_and(|id| ours.contains(&id))
}

pub fn is_default(scheme: &str) -> bool {
    handles(scheme, &our_desktop_ids())
}

pub fn default_check() -> impl Fn(&str) -> bool {
    let ours = our_desktop_ids();
    move |scheme| handles(scheme, &ours)
}

pub fn set_default(scheme: &str, enabled: bool) -> Result<(), String> {
    let mime = format!("x-scheme-handler/{scheme}");
    let ours = our_desktop_ids();
    let (path, original) = read_config()?;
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
