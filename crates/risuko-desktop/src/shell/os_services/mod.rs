mod autostart;
mod notifications;
mod open;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use gpui_kit::{ActivityGuard, App, Global, Task};

pub use autostart::{is_autostart_enabled, is_opened_at_login, set_autostart, sync_autostart};
pub use notifications::{install_notification_handler, show_os_notification};
pub use open::{open_path, open_url, open_url_detached, reveal_in_folder};

#[cfg(target_os = "macos")]
pub const RUN_MODE_TRAY: i64 = 2;
#[cfg(target_os = "macos")]
pub const RUN_MODE_HIDE_TRAY: i64 = 3;

static IS_KEEPING_AWAKE: AtomicBool = AtomicBool::new(false);

struct KeptAwake {
    // Dropping it lets the computer sleep again
    _holding: Task<()>,
}

impl Global for KeptAwake {}

struct Awake(#[expect(dead_code, reason = "held until dropped")] ActivityGuard);

impl Drop for Awake {
    fn drop(&mut self) {
        IS_KEEPING_AWAKE.store(false, Ordering::SeqCst);
    }
}

pub fn sleep_inhibit_active() -> bool {
    IS_KEEPING_AWAKE.load(Ordering::SeqCst)
}

pub fn set_sleep_inhibit(is_wanted: bool, cx: &mut App) {
    if !is_wanted {
        if cx.has_global::<KeptAwake>() {
            cx.remove_global::<KeptAwake>();
        }
    } else if !cx.has_global::<KeptAwake>() {
        let asked = cx.prevent_idle_sleep("Downloading active tasks");
        let holding = cx.spawn(async move |_| match asked.await {
            Ok(guard) => {
                IS_KEEPING_AWAKE.store(true, Ordering::SeqCst);
                let _awake = Awake(guard);
                std::future::pending::<()>().await;
            }
            Err(err) => tracing::warn!("Idle sleep prevention unavailable: {err}"),
        });
        cx.set_global(KeptAwake { _holding: holding });
    }
}

pub fn add_recent_document(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        use windows_sys::Win32::UI::Shell::{SHAddToRecentDocs, SHARD_PATHW};
        let wide = open::wide(path.as_os_str());
        // SAFETY: SHARD_PATHW expects a NUL-terminated UTF-16 path pointer
        unsafe {
            SHAddToRecentDocs(SHARD_PATHW as u32, wide.as_ptr().cast());
        }
    }
    #[cfg(not(target_os = "windows"))]
    let _ = path;
}

// Shown on the Dock icon, other systems have no place for it yet
pub fn set_taskbar_progress(progress: Option<f64>) {
    const NONE: u64 = u64::MAX;
    static SHOWN: AtomicU64 = AtomicU64::new(NONE);
    let percent = progress.map(|part| (part.clamp(0.0, 1.0) * 100.0).round() as u64);
    let next = percent.unwrap_or(NONE);
    if SHOWN.swap(next, Ordering::SeqCst) != next {
        #[cfg(target_os = "macos")]
        set_dock_badge(percent);
    }
}

#[cfg(target_os = "macos")]
fn set_dock_badge(percent: Option<u64>) {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_app_kit::NSApplication;
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    let label = percent.map(|p| format!("{p}%")).unwrap_or_default();
    let Ok(label) = std::ffi::CString::new(label) else {
        return;
    };
    // SAFETY: called on the AppKit main thread with a valid NSApplication
    unsafe {
        let tile: *mut AnyObject = msg_send![&*app, dockTile];
        if tile.is_null() {
            return;
        }
        let label: *mut AnyObject =
            msg_send![class!(NSString), stringWithUTF8String: label.as_ptr()];
        let _: () = msg_send![tile, setBadgeLabel: label];
        let _: () = msg_send![tile, display];
    }
}

pub fn set_macos_activation_policy(run_mode: i64, is_main_visible: bool) {
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
        let is_in_tray = matches!(run_mode, RUN_MODE_TRAY | RUN_MODE_HIDE_TRAY);
        let policy = if is_in_tray && !is_main_visible {
            NSApplicationActivationPolicy::Accessory
        } else {
            NSApplicationActivationPolicy::Regular
        };
        if let Some(mtm) = objc2::MainThreadMarker::new() {
            NSApplication::sharedApplication(mtm).setActivationPolicy(policy);
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = (run_mode, is_main_visible);
}

fn current_app_executable() -> Result<PathBuf, String> {
    #[cfg(target_os = "linux")]
    if let Some(appimage) = appimage() {
        return Ok(appimage);
    }
    std::env::current_exe().map_err(|e| e.to_string())
}

#[cfg(target_os = "linux")]
pub fn appimage() -> Option<PathBuf> {
    let path = std::env::var_os("APPIMAGE").filter(|path| !path.is_empty());
    path.map(PathBuf::from)
}

pub fn relaunch_current_exe() -> Result<(), String> {
    use std::process::{Command, Stdio};

    Command::new(current_app_executable()?)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

pub fn is_flatpak() -> bool {
    std::env::var_os("FLATPAK_ID").is_some() || Path::new("/.flatpak-info").exists()
}

pub fn updates_via_package_manager() -> bool {
    let is_system_install = cfg!(target_os = "linux")
        && std::env::current_exe()
            .is_ok_and(|exe| exe.starts_with("/usr/bin") || exe.starts_with("/usr/local/bin"));
    is_flatpak() || is_system_install
}

// An argument of the Exec line of a desktop entry
#[cfg(any(target_os = "linux", test))]
pub fn desktop_exec_argument(path: &Path) -> String {
    let mut quoted = String::from('"');
    for c in path.to_string_lossy().chars() {
        match c {
            // escaped once for the quotes and once more for the value
            '\\' => quoted.push_str(r"\\\\"),
            '"' | '`' | '$' => {
                quoted.push_str(r"\\");
                quoted.push(c);
            }
            '%' => quoted.push_str("%%"),
            c => quoted.push(c),
        }
    }
    quoted.push('"');
    quoted
}

pub async fn shutdown_system() -> Result<(), String> {
    let status = tokio::task::spawn_blocking(|| {
        #[cfg(target_os = "linux")]
        {
            match std::process::Command::new("systemctl")
                .arg("poweroff")
                .status()
            {
                Ok(st) if st.success() => Ok(st),
                _ => std::process::Command::new("shutdown")
                    .args(["-h", "now"])
                    .status(),
            }
        }
        #[cfg(target_os = "windows")]
        {
            std::process::Command::new("shutdown")
                .args(["/s", "/t", "0"])
                .status()
        }
        #[cfg(target_os = "macos")]
        {
            std::process::Command::new("osascript")
                .args(["-e", "tell application \"System Events\" to shut down"])
                .status()
        }
    })
    .await
    .map_err(|e| format!("shutdown failed: {e}"))?
    .map_err(|e| format!("shutdown failed: {e}"))?;
    if !status.success() {
        return Err(format!("shutdown command failed: {status:?}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::desktop_exec_argument;

    #[test]
    fn a_program_path_stays_one_argument_of_a_desktop_entry() {
        let quoted = desktop_exec_argument("/home/a b/$x 50%.AppImage".as_ref());
        assert_eq!(quoted, r#""/home/a b/\\$x 50%%.AppImage""#);
    }
}
