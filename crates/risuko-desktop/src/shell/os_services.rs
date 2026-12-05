use std::path::Path;
#[cfg(target_os = "linux")]
use std::sync::atomic::AtomicU64;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Mutex;
#[cfg(any(target_os = "macos", target_os = "linux", target_os = "windows"))]
use std::sync::OnceLock;

pub const RUN_MODE_STANDARD: i64 = 1;
pub const RUN_MODE_TRAY: i64 = 2;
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
fn apply_sleep_inhibit_inner(active: bool) -> bool {
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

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
    match Command::new("systemd-inhibit")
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
    {
        Ok(child) => {
            *slot = Some(child);
            true
        }
        Err(_) => false,
    }
}

#[cfg(target_os = "windows")]
fn apply_sleep_inhibit_inner(active: bool) -> bool {
    use windows_sys::Win32::System::Power::{
        SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
    };
    let flags = if active {
        ES_CONTINUOUS | ES_SYSTEM_REQUIRED
    } else {
        ES_CONTINUOUS
    };
    // SAFETY: Win32 thread execution state API with valid flag mask
    unsafe { SetThreadExecutionState(flags) != 0 && active }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
fn apply_sleep_inhibit_inner(_active: bool) -> bool {
    false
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

fn autostart_app_path() -> Result<String, String> {
    #[cfg(target_os = "linux")]
    if let Ok(appimage) = std::env::var("APPIMAGE") {
        let trimmed = appimage.trim();
        if !trimmed.is_empty() {
            return Ok(trimmed.to_string());
        }
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe_str = exe.to_string_lossy().to_string();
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

pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    #[cfg(target_os = "linux")]
    {
        use clipboard_rs::Clipboard as _;
        let cb = clipboard_rs::ClipboardContext::new().map_err(|e| e.to_string())?;
        cb.set_text(text.to_string()).map_err(|e| e.to_string())
    }
    #[cfg(not(target_os = "linux"))]
    {
        let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
        cb.set_text(text.to_string()).map_err(|e| e.to_string())
    }
}

pub fn read_clipboard_text() -> Option<String> {
    #[cfg(target_os = "linux")]
    {
        use clipboard_rs::Clipboard as _;
        let cb = clipboard_rs::ClipboardContext::new().ok()?;
        cb.get_text().ok()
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
    open::that_detached(path).map_err(|e| e.to_string())
}

pub fn reveal_in_folder(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let target = path.to_path_buf();
        let _ = std::thread::Builder::new()
            .name("risuko-reveal".into())
            .spawn(move || {
                let ok = std::process::Command::new("open")
                    .arg("-R")
                    .arg("--")
                    .arg(&target)
                    .status()
                    .is_ok_and(|s| s.success());
                if !ok {
                    let _ = open::that_detached(target.parent().unwrap_or(&target));
                }
            });
        Ok(())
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

pub async fn send_os_notification(title: String, body: String) {
    #[cfg(target_os = "linux")]
    {
        if ashpd::is_sandboxed() {
            use ashpd::desktop::notification::{Notification, NotificationProxy};
            match NotificationProxy::new().await {
                Ok(proxy) => {
                    let seq = LINUX_NOTIFY_SEQ.fetch_add(1, Ordering::Relaxed);
                    let id = format!("risuko-{}-{seq}", std::process::id());
                    if let Err(err) = proxy
                        .add_notification(&id, Notification::new(&title).body(body.as_str()))
                        .await
                    {
                        tracing::warn!("Flatpak notification failed: {err}");
                    }
                }
                Err(err) => {
                    tracing::warn!("Flatpak notification proxy unavailable: {err}");
                }
            }
            return;
        }
        let mut n = notify_rust::Notification::new();
        n.appname("Risuko")
            .icon("app.risuko.Risuko")
            .summary(&title)
            .body(&body);
        if let Err(err) = n.show_async().await {
            tracing::warn!("Desktop notification failed: {err}");
        }
    }
    #[cfg(target_os = "macos")]
    {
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
    #[cfg(target_os = "linux")]
    {
        let status = tokio::task::spawn_blocking(move || {
            match std::process::Command::new("systemctl")
                .arg("poweroff")
                .status()
            {
                Ok(st) if st.success() => Ok(st),
                _ => std::process::Command::new("shutdown")
                    .args(["-h", "now"])
                    .status(),
            }
        })
        .await
        .map_err(|e| format!("shutdown failed: {e}"))?
        .map_err(|e| format!("shutdown failed: {e}"))?;
        if !status.success() {
            return Err(format!("shutdown command failed: {status:?}"));
        }
        return Ok(());
    }
    #[cfg(not(target_os = "linux"))]
    {
        #[cfg(target_os = "windows")]
        let (program, args) = ("shutdown", ["/s", "/t", "0"].as_slice());
        #[cfg(target_os = "macos")]
        let (program, args) = (
            "osascript",
            ["-e", "tell application \"System Events\" to shut down"].as_slice(),
        );

        let status = tokio::task::spawn_blocking(move || {
            std::process::Command::new(program).args(args).status()
        })
        .await
        .map_err(|e| format!("shutdown failed: {e}"))?
        .map_err(|e| format!("shutdown failed: {e}"))?;
        if !status.success() {
            return Err(format!("shutdown command failed: {status:?}"));
        }
        Ok(())
    }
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
