use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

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
        #[cfg(target_os = "linux")]
        {
            // SAFETY: SIGTERM to child process group spawned by us
            unsafe {
                libc::kill(-(child.id() as i32), libc::SIGTERM);
            }
        }
        let _ = child.kill();
        let _ = child.wait();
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
    if slot
        .as_mut()
        .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    {
        return true;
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
    if slot
        .as_mut()
        .is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    {
        return true;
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

pub fn set_autostart(enabled: bool) -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let exe_str = exe.to_string_lossy().to_string();
    let auto = auto_launch::AutoLaunchBuilder::new()
        .set_app_name("Risuko")
        .set_app_path(&exe_str)
        .set_args(&["--opened-at-login=1"])
        .build()
        .map_err(|e| e.to_string())?;
    if enabled {
        auto.enable().map_err(|e| e.to_string())
    } else if auto.is_enabled().unwrap_or(false) {
        auto.disable().map_err(|e| e.to_string())
    } else {
        Ok(())
    }
}

pub fn is_autostart_enabled() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let exe_str = exe.to_string_lossy().to_string();
    auto_launch::AutoLaunchBuilder::new()
        .set_app_name("Risuko")
        .set_app_path(&exe_str)
        .set_args(&["--opened-at-login=1"])
        .build()
        .ok()
        .and_then(|a| a.is_enabled().ok())
        .unwrap_or(false)
}

pub fn is_opened_at_login() -> bool {
    std::env::args_os().any(|arg| arg == "--opened-at-login=1")
}

pub fn copy_to_clipboard(text: &str) -> Result<(), String> {
    let mut cb = arboard::Clipboard::new().map_err(|e| e.to_string())?;
    cb.set_text(text.to_string()).map_err(|e| e.to_string())
}

pub fn read_clipboard_text() -> Option<String> {
    let mut cb = arboard::Clipboard::new().ok()?;
    cb.get_text().ok()
}

pub fn open_url(url: &str) -> Result<(), String> {
    open::that(url).map_err(|e| e.to_string())
}

pub fn open_path(path: &Path) -> Result<(), String> {
    open::that(path).map_err(|e| e.to_string())
}

pub fn reveal_in_folder(path: &Path) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let status = std::process::Command::new("open")
            .arg("-R")
            .arg(path)
            .status()
            .map_err(|e| e.to_string())?;
        if status.success() {
            Ok(())
        } else {
            open_path(path.parent().unwrap_or(path))
        }
    }
    #[cfg(target_os = "windows")]
    {
        let arg = format!("/select,{}", path.display());
        let _ = std::process::Command::new("explorer").arg(arg).spawn();
        Ok(())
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

pub async fn pick_directory(initial: Option<&Path>) -> Option<PathBuf> {
    let mut dialog = rfd::AsyncFileDialog::new();
    if let Some(dir) = initial.filter(|d| d.exists()) {
        dialog = dialog.set_directory(dir);
    }
    dialog.pick_folder().await.map(|h| h.path().to_path_buf())
}

pub async fn pick_files(title: &str, filter_name: &str, exts: &[&str]) -> Vec<PathBuf> {
    let mut dialog = rfd::AsyncFileDialog::new().set_title(title);
    if !exts.is_empty() {
        dialog = dialog.add_filter(filter_name, exts);
    }
    dialog
        .pick_files()
        .await
        .map(|list| list.into_iter().map(|h| h.path().to_path_buf()).collect())
        .unwrap_or_default()
}

pub async fn save_file_dialog(title: &str, default_name: &str, ext: &str) -> Option<PathBuf> {
    rfd::AsyncFileDialog::new()
        .set_title(title)
        .set_file_name(default_name)
        .add_filter(ext, &[ext])
        .save_file()
        .await
        .map(|h| h.path().to_path_buf())
}

pub async fn send_os_notification(title: String, body: String) {
    #[cfg(target_os = "linux")]
    {
        if ashpd::is_sandboxed() {
            use ashpd::desktop::notification::{Notification, NotificationProxy};
            if let Ok(proxy) = NotificationProxy::new().await {
                let id = format!("risuko-{}", std::process::id());
                let _ = proxy
                    .add_notification(&id, Notification::new(&title).body(body.as_str()))
                    .await;
            }
            return;
        }
        let mut n = notify_rust::Notification::new();
        n.summary(&title).body(&body).auto_icon();
        let _ = n.show_async().await;
    }
    #[cfg(target_os = "macos")]
    {
        let safe_title = title.replace('"', "\\\"");
        let safe_body = body.replace('"', "\\\"");
        let script = format!("display notification \"{safe_body}\" with title \"{safe_title}\"");
        let _ = tokio::task::spawn_blocking(move || {
            let _ = std::process::Command::new("osascript")
                .args(["-e", &script])
                .status();
        })
        .await;
    }
    #[cfg(target_os = "windows")]
    {
        let _ = (title, body);
    }
}

pub async fn shutdown_system() -> Result<(), String> {
    #[cfg(target_os = "windows")]
    let (program, args) = ("shutdown", ["/s", "/t", "0"].as_slice());
    #[cfg(target_os = "macos")]
    let (program, args) = (
        "osascript",
        ["-e", "tell application \"System Events\" to shut down"].as_slice(),
    );
    #[cfg(target_os = "linux")]
    let (program, args) = ("shutdown", ["-h", "now"].as_slice());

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

pub fn relaunch_self() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    std::process::Command::new(exe)
        .env("RISUKO_RELAUNCHED", "1")
        .spawn()
        .map_err(|e| e.to_string())?;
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
