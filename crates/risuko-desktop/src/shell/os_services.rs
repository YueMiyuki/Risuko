use std::path::Path;
#[cfg(target_os = "linux")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
use std::sync::OnceLock;

use gpui_kit::WindowAppearance;

pub const RUN_MODE_STANDARD: i64 = 1;
#[cfg(target_os = "macos")]
pub const RUN_MODE_TRAY: i64 = 2;
#[cfg(target_os = "macos")]
pub const RUN_MODE_HIDE_TRAY: i64 = 3;

static SLEEP_INHIBIT_ACTIVE: AtomicBool = AtomicBool::new(false);

pub fn sleep_inhibit_active() -> bool {
    SLEEP_INHIBIT_ACTIVE.load(Ordering::Relaxed)
}

pub fn set_sleep_inhibit(active: bool) {
    static DESIRED: AtomicBool = AtomicBool::new(false);
    static APPLY: Mutex<()> = Mutex::new(());
    DESIRED.store(active, Ordering::SeqCst);
    let _guard = APPLY.lock().unwrap_or_else(|e| e.into_inner());
    loop {
        let want = DESIRED.load(Ordering::SeqCst);
        let applied = apply_sleep_inhibit_inner(want);
        SLEEP_INHIBIT_ACTIVE.store(applied, Ordering::Relaxed);
        if DESIRED.load(Ordering::SeqCst) == want {
            break;
        }
    }
}

pub fn cleanup_download_inhibit() {
    set_sleep_inhibit(false);
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn inhibit_child_slot() -> &'static Mutex<Option<std::process::Child>> {
    static SLOT: OnceLock<Mutex<Option<std::process::Child>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn clear_inhibit_child(slot: &mut Option<std::process::Child>) {
    if let Some(mut child) = slot.take() {
        if matches!(child.try_wait(), Ok(None)) {
            #[cfg(target_os = "linux")]
            {
                // SAFETY: SIGTERM to child process group still alive and spawned by us
                unsafe {
                    libc::kill(-(child.id() as i32), libc::SIGTERM);
                }
            }
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}

#[cfg(target_os = "macos")]
fn apply_sleep_inhibit_inner(active: bool) -> bool {
    let Ok(mut slot) = inhibit_child_slot().lock() else {
        return false;
    };
    if !active {
        clear_inhibit_child(&mut slot);
        return false;
    }
    if let Some(child) = slot.as_mut() {
        if matches!(child.try_wait(), Ok(None)) {
            return true;
        }
        *slot = None;
    }
    match std::process::Command::new("caffeinate")
        .args(["-ims", "-w", &std::process::id().to_string()])
        .spawn()
    {
        Ok(child) => {
            *slot = Some(child);
            true
        }
        Err(_) => false,
    }
}

#[cfg(target_os = "linux")]
fn linux_inhibit_cookie_slot() -> &'static Mutex<Option<u32>> {
    static SLOT: OnceLock<Mutex<Option<u32>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

#[cfg(target_os = "linux")]
fn screensaver_dbus_args(method: &str, extra: &[String]) -> Vec<String> {
    let mut args = vec![
        "--session".to_string(),
        "--dest=org.freedesktop.ScreenSaver".to_string(),
        "--type=method_call".to_string(),
        "--print-reply".to_string(),
        "--reply-timeout=3000".to_string(),
        "/org/freedesktop/ScreenSaver".to_string(),
        format!("org.freedesktop.ScreenSaver.{method}"),
    ];
    args.extend_from_slice(extra);
    args
}

#[cfg(target_os = "linux")]
fn spawn_logind_inhibit() -> Option<std::process::Child> {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let mut child = Command::new("systemd-inhibit")
        .args([
            "--what=sleep:idle",
            "--who=Risuko",
            "--why=Downloading active tasks",
            "--mode=block",
            "sh",
            "-c",
            "while kill -0 \"$0\" 2>/dev/null; do sleep 2; done",
            &std::process::id().to_string(),
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn()
        .ok()?;
    std::thread::sleep(std::time::Duration::from_millis(150));
    matches!(child.try_wait(), Ok(None)).then_some(child)
}

#[cfg(target_os = "linux")]
fn apply_sleep_inhibit_inner(active: bool) -> bool {
    let (Ok(mut slot), Ok(mut cookie_guard)) = (
        inhibit_child_slot().lock(),
        linux_inhibit_cookie_slot().lock(),
    ) else {
        return false;
    };
    if !active {
        clear_inhibit_child(&mut slot);
        if let Some(cookie) = cookie_guard.take() {
            let _ = std::process::Command::new("dbus-send")
                .args(screensaver_dbus_args(
                    "UnInhibit",
                    &[format!("uint32:{cookie}")],
                ))
                .output();
        }
        return false;
    }
    if slot
        .as_mut()
        .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
        || cookie_guard.is_some()
    {
        return true;
    }
    *slot = None;
    if let Some(child) = spawn_logind_inhibit() {
        *slot = Some(child);
        return true;
    }
    let extra = [
        "string:Risuko".to_string(),
        "string:Downloading active tasks".to_string(),
    ];
    let ok = std::process::Command::new("dbus-send")
        .args(screensaver_dbus_args("Inhibit", &extra))
        .output()
        .ok()
        .filter(|o| o.status.success())
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .find_map(|tok| tok.parse::<u32>().ok())
        });
    if let Some(cookie) = ok {
        *cookie_guard = Some(cookie);
        return true;
    }
    false
}

#[cfg(target_os = "windows")]
fn windows_inhibit_tx() -> &'static std::sync::mpsc::Sender<bool> {
    static TX: OnceLock<std::sync::mpsc::Sender<bool>> = OnceLock::new();
    TX.get_or_init(|| {
        let (tx, rx) = std::sync::mpsc::channel::<bool>();
        let _ = std::thread::Builder::new()
            .name("risuko-sleep-inhibit".into())
            .spawn(move || {
                use windows_sys::Win32::System::Power::{
                    SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
                };
                let mut inhibited = false;
                while let Ok(want) = rx.recv() {
                    if want == inhibited {
                        continue;
                    }
                    let flags = if want {
                        ES_CONTINUOUS | ES_SYSTEM_REQUIRED
                    } else {
                        ES_CONTINUOUS
                    };
                    // SAFETY: dedicated worker thread owns all SetThreadExecutionState calls
                    unsafe {
                        let _ = SetThreadExecutionState(flags);
                    }
                    inhibited = want;
                }
            });
        tx
    })
}

#[cfg(target_os = "windows")]
fn apply_sleep_inhibit_inner(active: bool) -> bool {
    windows_inhibit_tx().send(active).is_ok() && active
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn apply_sleep_inhibit_inner(_active: bool) -> bool {
    false
}

pub fn detect_os_appearance() -> WindowAppearance {
    #[cfg(target_os = "macos")]
    {
        let dark = std::process::Command::new("defaults")
            .args(["read", "-g", "AppleInterfaceStyle"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .is_some_and(|o| {
                String::from_utf8_lossy(&o.stdout)
                    .trim()
                    .eq_ignore_ascii_case("dark")
            });
        if dark {
            WindowAppearance::Dark
        } else {
            WindowAppearance::Light
        }
    }
    #[cfg(target_os = "windows")]
    {
        use windows_registry::CURRENT_USER;
        let light = CURRENT_USER
            .open(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize")
            .ok()
            .and_then(|k| k.get_u32("AppsUseLightTheme").ok())
            .unwrap_or(1);
        if light == 0 {
            WindowAppearance::Dark
        } else {
            WindowAppearance::Light
        }
    }
    #[cfg(target_os = "linux")]
    {
        let dark_env = std::env::var("GTK_THEME")
            .ok()
            .is_some_and(|v| v.to_ascii_lowercase().contains("dark"));
        if dark_env {
            return WindowAppearance::Dark;
        }
        let dark_gsettings = std::process::Command::new("gsettings")
            .args(["get", "org.gnome.desktop.interface", "color-scheme"])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .is_some_and(|o| String::from_utf8_lossy(&o.stdout).contains("prefer-dark"));
        if dark_gsettings {
            WindowAppearance::Dark
        } else {
            WindowAppearance::Light
        }
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
    {
        WindowAppearance::Light
    }
}

pub fn add_recent_document(path: &Path) {
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::{SHAddToRecentDocs, SHARD_PATHW};
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: SHARD_PATHW expects a NUL-terminated UTF-16 path pointer
        unsafe {
            SHAddToRecentDocs(SHARD_PATHW as u32, wide.as_ptr().cast());
        }
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = path;
    }
}

pub fn set_taskbar_progress(progress: f64, show_progress_bar: bool) {
    static LAST_PCT: Mutex<Option<Option<u64>>> = Mutex::new(None);
    let pct = (show_progress_bar && (0.0..=1.0).contains(&progress))
        .then_some((progress * 100.0).round() as u64);
    let changed = LAST_PCT.lock().ok().is_some_and(|mut slot| {
        if *slot == Some(pct) {
            false
        } else {
            *slot = Some(pct);
            true
        }
    });
    if !changed {
        return;
    }
    #[cfg(target_os = "macos")]
    {
        update_macos_dock_badge(pct);
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = pct;
    }
}

#[cfg(target_os = "macos")]
fn update_macos_dock_badge(pct: Option<u64>) {
    use objc2::runtime::AnyObject;
    use objc2::{class, msg_send};
    use objc2_app_kit::NSApplication;
    let Some(mtm) = objc2::MainThreadMarker::new() else {
        return;
    };
    let app = NSApplication::sharedApplication(mtm);
    // SAFETY: called on AppKit main thread with valid NSApplication instance
    unsafe {
        let dock_tile: *mut AnyObject = msg_send![&*app, dockTile];
        if dock_tile.is_null() {
            return;
        }
        let label_str = match pct {
            Some(p) => format!("{p}%"),
            None => String::new(),
        };
        let Ok(cstr) = std::ffi::CString::new(label_str) else {
            return;
        };
        let ns_str: *mut AnyObject = msg_send![
            class!(NSString),
            stringWithUTF8String: cstr.as_ptr()
        ];
        let _: () = msg_send![dock_tile, setBadgeLabel: ns_str];
        let _: () = msg_send![dock_tile, display];
    }
}

pub fn set_macos_activation_policy(run_mode: i64, main_visible: bool) {
    #[cfg(target_os = "macos")]
    {
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
        let policy = if !main_visible && matches!(run_mode, RUN_MODE_TRAY | RUN_MODE_HIDE_TRAY) {
            NSApplicationActivationPolicy::Accessory
        } else {
            NSApplicationActivationPolicy::Regular
        };
        if let Some(mtm) = objc2::MainThreadMarker::new() {
            let app = NSApplication::sharedApplication(mtm);
            app.setActivationPolicy(policy);
        }
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = (run_mode, main_visible);
    }
}

fn current_app_executable() -> Result<std::path::PathBuf, String> {
    #[cfg(target_os = "linux")]
    if let Ok(appimage) = std::env::var("APPIMAGE") {
        let trimmed = appimage.trim();
        if !trimmed.is_empty() {
            return Ok(std::path::PathBuf::from(trimmed));
        }
    }
    std::env::current_exe().map_err(|e| e.to_string())
}

pub fn relaunch_current_exe() -> Result<(), String> {
    use std::process::{Command, Stdio};

    let exe = current_app_executable()?;
    Command::new(exe)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn autostart_app_path() -> Result<String, String> {
    let exe_str = current_app_executable()?.to_string_lossy().to_string();
    #[cfg(target_os = "windows")]
    if exe_str.contains(' ') && !exe_str.starts_with('"') {
        return Ok(format!("\"{exe_str}\""));
    }
    Ok(exe_str)
}

fn build_auto_launch() -> Result<auto_launch::AutoLaunch, String> {
    let app_path = autostart_app_path()?;
    let mut builder = auto_launch::AutoLaunchBuilder::new();
    builder
        .set_app_name("Risuko")
        .set_app_path(&app_path)
        .set_args(&["--opened-at-login=1"]);
    #[cfg(target_os = "windows")]
    builder.set_windows_enable_mode(auto_launch::WindowsEnableMode::CurrentUser);
    builder.build().map_err(|e| e.to_string())
}

pub fn set_autostart(enabled: bool) -> Result<(), String> {
    let auto = build_auto_launch()?;
    if enabled {
        auto.enable().map_err(|e| e.to_string())
    } else if auto.is_enabled().unwrap_or(false) {
        auto.disable().map_err(|e| e.to_string())
    } else {
        Ok(())
    }
}

pub fn is_autostart_enabled() -> bool {
    build_auto_launch()
        .ok()
        .and_then(|a| a.is_enabled().ok())
        .unwrap_or(false)
}

pub fn is_opened_at_login() -> bool {
    std::env::args_os().any(|arg| arg == "--opened-at-login=1")
}

pub fn read_clipboard_text() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        use clipboard_rs::Clipboard as _;
        static LINUX_CB: OnceLock<Mutex<Option<clipboard_rs::ClipboardContext>>> = OnceLock::new();
        let slot = LINUX_CB.get_or_init(|| Mutex::new(None));
        let Ok(mut guard) = slot.lock() else {
            return None;
        };
        if guard.is_none() {
            *guard = clipboard_rs::ClipboardContext::new().ok();
        }
        if let Some(text) = guard.as_ref().and_then(|cb| cb.get_text().ok()) {
            return Some(text);
        }
        *guard = clipboard_rs::ClipboardContext::new().ok();
        guard.as_ref().and_then(|cb| cb.get_text().ok())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut cb = arboard::Clipboard::new().ok()?;
        cb.get_text().ok()
    }
}

fn validate_external_url(url: &str) -> Result<risuko_http::Url, String> {
    let parsed = risuko_http::Url::parse(url.trim()).map_err(|e| e.to_string())?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!("Unsupported URL scheme: {}", parsed.scheme()));
    }
    Ok(parsed)
}

pub fn open_url(url: &str) -> Result<(), String> {
    let parsed = validate_external_url(url)?;
    open::that_detached(parsed.as_str()).map_err(|e| e.to_string())
}

pub fn open_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("Path must be absolute".to_string());
    }
    open::that_detached(path).map_err(|e| e.to_string())
}

pub fn reveal_in_folder(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("Path must be absolute".to_string());
    }
    #[cfg(target_os = "macos")]
    {
        let is_plain_dir = path.is_dir()
            && !path
                .extension()
                .is_some_and(|e| e.eq_ignore_ascii_case("app"));
        let status = if is_plain_dir {
            std::process::Command::new("open")
                .arg("--")
                .arg(path)
                .status()
        } else {
            std::process::Command::new("open")
                .arg("-R")
                .arg("--")
                .arg(path)
                .status()
        };
        match status {
            Ok(s) if s.success() => Ok(()),
            Ok(s) => Err(format!("open exited with {s}")),
            Err(e) => Err(e.to_string()),
        }
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::UI::Shell::{
            ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems,
        };
        let wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        // SAFETY: wide is NUL-terminated UTF-16 and pidl is freed via ILFree when non-null
        let hr = unsafe {
            let pidl = ILCreateFromPathW(wide.as_ptr());
            if pidl.is_null() {
                -1
            } else {
                let res = SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0);
                ILFree(pidl);
                res
            }
        };
        if hr >= 0 {
            Ok(())
        } else {
            open_path(path.parent().unwrap_or(path))
        }
    }
    #[cfg(target_os = "linux")]
    {
        let target = if path.is_dir() {
            path
        } else {
            path.parent().unwrap_or(path)
        };
        open_path(target)
    }
}

#[cfg(target_os = "windows")]
fn ensure_windows_aumid() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        use windows_registry::CURRENT_USER;
        if let Ok(key) = CURRENT_USER.create(r"Software\Classes\AppUserModelId\app.risuko.Risuko") {
            let _ = key.set_string("DisplayName", "Risuko");
        }
    });
}

#[cfg(target_os = "macos")]
fn ensure_macos_notification_app() {
    static INIT: OnceLock<()> = OnceLock::new();
    INIT.get_or_init(|| {
        let in_bundle = std::env::current_exe()
            .ok()
            .is_some_and(|p| p.to_string_lossy().contains(".app/Contents/MacOS/"));
        if in_bundle {
            let _ = notify_rust::set_application("app.risuko.Risuko");
        }
    });
}

#[cfg(target_os = "linux")]
static LINUX_NOTIFY_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(target_os = "linux")]
fn escape_pango_markup(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

#[cfg(target_os = "linux")]
async fn send_linux_notification(
    title: &str,
    body: &str,
    folder_path: Option<String>,
) -> Result<(), String> {
    if ashpd::is_sandboxed() {
        use ashpd::desktop::notification::{Notification, NotificationProxy};
        use ashpd::desktop::Icon as PortalIcon;
        let proxy = NotificationProxy::new().await.map_err(|e| e.to_string())?;
        let seq = LINUX_NOTIFY_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("risuko-{}-{seq}", std::process::id());
        let notif = Notification::new(title)
            .body(body)
            .icon(PortalIcon::with_names(["app.risuko.Risuko"]));
        return proxy
            .add_notification(&id, notif)
            .await
            .map_err(|e| e.to_string());
    }
    let escaped_body = escape_pango_markup(body);
    let mut n = notify_rust::Notification::new();
    n.appname("Risuko")
        .icon("app.risuko.Risuko")
        .summary(title)
        .body(&escaped_body);
    if folder_path.is_some() {
        n.action("default", "Open");
    }
    let handle = n.show_async().await.map_err(|e| e.to_string())?;
    if let Some(folder) = folder_path {
        std::thread::Builder::new()
            .name("risuko-notify-click".into())
            .spawn(move || {
                handle.wait_for_action(|action| {
                    if action == "default" {
                        let _ = reveal_in_folder(Path::new(&folder));
                    }
                });
            })
            .ok();
    }
    Ok(())
}

pub async fn send_os_notification(title: String, body: String, folder_path: Option<String>) {
    #[cfg(target_os = "linux")]
    if let Err(err) = send_linux_notification(&title, &body, folder_path).await {
        tracing::warn!("Desktop notification failed: {err}");
    }
    #[cfg(target_os = "macos")]
    {
        let _ = folder_path;
        let _ = tokio::task::spawn_blocking(move || {
            ensure_macos_notification_app();
            let mut n = notify_rust::Notification::new();
            n.summary(&title).body(&body);
            if let Err(err) = n.show() {
                tracing::warn!("macOS notification failed, falling back to osascript: {err}");
                let _ = std::process::Command::new("osascript")
                    .args([
                        "-e",
                        "on run argv",
                        "-e",
                        "display notification (item 1 of argv) with title (item 2 of argv)",
                        "-e",
                        "end run",
                        "--",
                        &body,
                        &title,
                    ])
                    .status();
            }
        })
        .await;
    }
    #[cfg(target_os = "windows")]
    {
        let _ = folder_path;
        let _ = tokio::task::spawn_blocking(move || {
            ensure_windows_aumid();
            let mut n = notify_rust::Notification::new();
            n.app_id("app.risuko.Risuko").summary(&title).body(&body);
            if let Err(err) = n.show() {
                tracing::warn!("Windows notification failed: {err}");
            }
        })
        .await;
    }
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

pub fn updates_via_package_manager() -> bool {
    let flatpak = std::env::var_os("FLATPAK_ID").is_some() || Path::new("/.flatpak-info").exists();
    #[cfg(target_os = "linux")]
    {
        if flatpak {
            return true;
        }
        if let Ok(exe) = std::env::current_exe() {
            let s = exe.to_string_lossy();
            if s.starts_with("/usr/bin/") || s.starts_with("/usr/local/bin/") {
                return true;
            }
        }
        false
    }
    #[cfg(not(target_os = "linux"))]
    {
        flatpak
    }
}

#[cfg(test)]
mod tests {
    use super::validate_external_url;

    #[test]
    fn validate_external_url_allows_only_http_and_https() {
        assert!(validate_external_url("https://risuko.app/docs").is_ok());
        assert!(validate_external_url("http://example.com").is_ok());
        assert!(validate_external_url("file:///etc/passwd").is_err());
        assert!(validate_external_url("javascript:alert(1)").is_err());
        assert!(validate_external_url("not a url").is_err());
    }
}
