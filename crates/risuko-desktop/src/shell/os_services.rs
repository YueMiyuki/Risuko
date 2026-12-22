#[cfg(any(target_os = "linux", test))]
use std::collections::BTreeMap;
#[cfg(any(target_os = "macos", target_os = "windows"))]
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, OnceLock};

#[cfg(any(target_os = "macos", target_os = "windows"))]
use gpui_kit::SystemNotification;
use gpui_kit::{ActivityGuard, App};

pub const RUN_MODE_STANDARD: i64 = 1;
#[cfg(target_os = "macos")]
pub const RUN_MODE_TRAY: i64 = 2;
#[cfg(target_os = "macos")]
pub const RUN_MODE_HIDE_TRAY: i64 = 3;

const AUTOSTART_APP_NAME: &str = "Risuko";
const AUTOSTART_LOGIN_ARG: &str = "--opened-at-login=1";

static SLEEP_INHIBIT_ACTIVE: AtomicBool = AtomicBool::new(false);
static SLEEP_INHIBIT_GEN: AtomicU64 = AtomicU64::new(0);

fn sleep_guard_slot() -> &'static Mutex<Option<ActivityGuard>> {
    static SLOT: OnceLock<Mutex<Option<ActivityGuard>>> = OnceLock::new();
    SLOT.get_or_init(|| Mutex::new(None))
}

pub fn sleep_inhibit_active() -> bool {
    SLEEP_INHIBIT_ACTIVE.load(Ordering::Relaxed)
}

pub fn set_sleep_inhibit(active: bool, cx: &mut App) {
    if !active {
        cleanup_download_inhibit();
        return;
    }
    if SLEEP_INHIBIT_ACTIVE.load(Ordering::SeqCst) {
        return;
    }
    let gen = SLEEP_INHIBIT_GEN.fetch_add(1, Ordering::SeqCst) + 1;
    let task = cx.prevent_idle_sleep("Downloading active tasks");
    cx.spawn(async move |_cx: &mut gpui_kit::AsyncApp| match task.await {
        Ok(guard) => {
            if SLEEP_INHIBIT_GEN.load(Ordering::SeqCst) != gen {
                drop(guard);
                return;
            }
            if let Ok(mut slot) = sleep_guard_slot().lock() {
                if SLEEP_INHIBIT_GEN.load(Ordering::SeqCst) == gen {
                    *slot = Some(guard);
                    SLEEP_INHIBIT_ACTIVE.store(true, Ordering::SeqCst);
                }
            }
        }
        Err(err) => {
            tracing::warn!("Idle sleep prevention unavailable: {err}");
        }
    })
    .detach();
}

pub fn cleanup_download_inhibit() {
    SLEEP_INHIBIT_GEN.fetch_add(1, Ordering::SeqCst);
    SLEEP_INHIBIT_ACTIVE.store(false, Ordering::SeqCst);
    let dropped = sleep_guard_slot().lock().ok().and_then(|mut s| s.take());
    drop(dropped);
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

fn current_app_executable() -> Result<PathBuf, String> {
    #[cfg(target_os = "linux")]
    if let Ok(appimage) = std::env::var("APPIMAGE") {
        let trimmed = appimage.trim();
        if !trimmed.is_empty() {
            return Ok(PathBuf::from(trimmed));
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

#[cfg(target_os = "macos")]
mod autostart {
    use std::path::{Path, PathBuf};

    use plist::{Dictionary, Value};

    use super::{current_app_executable, AUTOSTART_APP_NAME, AUTOSTART_LOGIN_ARG};
    use crate::APP_IDENTIFIER;

    const BUNDLE_IDS: &str = "AssociatedBundleIdentifiers";

    pub(super) fn plist_path() -> Result<PathBuf, String> {
        let home = std::env::var_os("HOME")
            .filter(|v| !v.is_empty())
            .ok_or_else(|| "HOME is not set".to_string())?;
        Ok(PathBuf::from(home)
            .join("Library")
            .join("LaunchAgents")
            .join(format!("{AUTOSTART_APP_NAME}.plist")))
    }

    fn write_plist(file: &Path, mut agent: Dictionary) -> Result<(), String> {
        agent.insert(BUNDLE_IDS.into(), Value::Array(vec![APP_IDENTIFIER.into()]));
        let parent = file.parent().ok_or("Missing LaunchAgents directory")?;
        std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        let mut temp = tempfile::NamedTempFile::new_in(parent).map_err(|e| e.to_string())?;
        plist::to_writer_xml(&mut temp, &agent).map_err(|e| e.to_string())?;
        temp.persist(file).map_err(|e| e.to_string())?;
        Ok(())
    }

    pub(super) fn install(file: &Path, app_path: &str) -> Result<(), String> {
        let mut agent = Dictionary::new();
        agent.insert("Label".into(), AUTOSTART_APP_NAME.into());
        agent.insert(
            "ProgramArguments".into(),
            Value::Array(vec![app_path.into(), AUTOSTART_LOGIN_ARG.into()]),
        );
        agent.insert("RunAtLoad".into(), true.into());
        write_plist(file, agent)
    }

    pub(super) fn repair_plist(file: &Path) -> Result<(), String> {
        let agent: Dictionary = plist::from_file(file).map_err(|e| e.to_string())?;
        if agent.get("Label").and_then(Value::as_string) != Some(AUTOSTART_APP_NAME) {
            return Ok(());
        }
        match agent.get(BUNDLE_IDS) {
            None => (),
            Some(Value::Array(ids)) if ids.is_empty() => (),
            Some(_) => return Ok(()),
        }
        write_plist(file, agent)
    }

    pub(super) fn set(enabled: bool) -> Result<(), String> {
        let file = plist_path()?;
        if !enabled {
            if file.exists() {
                std::fs::remove_file(&file).map_err(|e| e.to_string())?;
            }
            return Ok(());
        }
        let exe = current_app_executable()?;
        if !exe.is_absolute() || !exe.exists() {
            return Err("executable path does not exist".to_string());
        }
        install(&file, &exe.to_string_lossy())
    }

    pub(super) fn is_enabled() -> bool {
        plist_path().ok().is_some_and(|p| p.exists())
    }
}

#[cfg(target_os = "linux")]
mod autostart {
    use std::path::PathBuf;

    use super::{current_app_executable, AUTOSTART_APP_NAME, AUTOSTART_LOGIN_ARG};

    fn desktop_file_path() -> Result<PathBuf, String> {
        let config_base = std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("HOME")
                    .filter(|v| !v.is_empty())
                    .map(|h| PathBuf::from(h).join(".config"))
            })
            .ok_or_else(|| "cannot resolve XDG autostart directory".to_string())?;
        Ok(config_base
            .join("autostart")
            .join(format!("{AUTOSTART_APP_NAME}.desktop")))
    }

    pub(super) fn set(enabled: bool) -> Result<(), String> {
        let file = desktop_file_path()?;
        if !enabled {
            if file.exists() {
                std::fs::remove_file(&file).map_err(|e| e.to_string())?;
            }
            return Ok(());
        }
        let exe = current_app_executable()?;
        if let Some(parent) = file.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let app_path = exe.to_string_lossy();
        let content = format!(
            "[Desktop Entry]\n\
            Type=Application\n\
            Version=1.0\n\
            Name={AUTOSTART_APP_NAME}\n\
            Comment={AUTOSTART_APP_NAME} startup script\n\
            Exec={app_path} {AUTOSTART_LOGIN_ARG}\n\
            StartupNotify=false\n\
            Terminal=false"
        );
        std::fs::write(&file, content.as_bytes()).map_err(|e| e.to_string())
    }

    pub(super) fn is_enabled() -> bool {
        desktop_file_path().ok().is_some_and(|p| p.exists())
    }
}

#[cfg(target_os = "windows")]
mod autostart {
    use windows_registry::{Key, Type, CURRENT_USER, LOCAL_MACHINE};

    use super::{current_app_executable, AUTOSTART_APP_NAME, AUTOSTART_LOGIN_ARG};

    const RUN_KEY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Run";
    const APPROVED_KEY: &str =
        r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
    const APPROVED_ENABLED: [u8; 12] = [2, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0];

    fn is_not_found(code: i32) -> bool {
        code as u32 == 0x8007_0002
    }

    fn is_access_denied(code: i32) -> bool {
        code as u32 == 0x8007_0005
    }

    fn is_registered(root: &Key) -> bool {
        root.open(RUN_KEY)
            .and_then(|k| k.get_string(AUTOSTART_APP_NAME))
            .is_ok()
    }

    fn is_task_manager_approved(root: &Key) -> bool {
        match root
            .open(APPROVED_KEY)
            .and_then(|k| k.get_value(AUTOSTART_APP_NAME))
        {
            Ok(val) => {
                let bytes: &[u8] = &val;
                bytes.len() < 8 || bytes.iter().rev().take(8).all(|&b| b == 0)
            }
            Err(_) => true,
        }
    }

    fn remove_from(root: &Key) -> windows_registry::Result<()> {
        match root
            .options()
            .write()
            .open(RUN_KEY)
            .and_then(|k| k.remove_value(AUTOSTART_APP_NAME))
        {
            Ok(()) => Ok(()),
            Err(err) if is_not_found(err.code().0) => Ok(()),
            Err(err) => Err(err),
        }
    }

    pub(super) fn set(enabled: bool) -> Result<(), String> {
        if !enabled {
            match remove_from(LOCAL_MACHINE) {
                Ok(()) => {}
                Err(err) if is_access_denied(err.code().0) => {}
                Err(err) => return Err(err.to_string()),
            }
            return remove_from(CURRENT_USER).map_err(|e| e.to_string());
        }
        let exe = current_app_executable()?.to_string_lossy().to_string();
        let quoted = if exe.contains(' ') && !exe.starts_with('"') {
            format!("\"{exe}\"")
        } else {
            exe
        };
        let cmd = format!("{quoted} {AUTOSTART_LOGIN_ARG}");
        CURRENT_USER
            .create(RUN_KEY)
            .and_then(|k| k.set_string(AUTOSTART_APP_NAME, &cmd))
            .map_err(|e| e.to_string())?;
        if let Ok(key) = CURRENT_USER.options().write().open(APPROVED_KEY) {
            let _ = key.set_bytes(AUTOSTART_APP_NAME, Type::Bytes, &APPROVED_ENABLED);
        }
        Ok(())
    }

    pub(super) fn is_enabled() -> bool {
        (is_registered(LOCAL_MACHINE) || is_registered(CURRENT_USER))
            && is_task_manager_approved(LOCAL_MACHINE)
            && is_task_manager_approved(CURRENT_USER)
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux", target_os = "windows")))]
mod autostart {
    pub(super) fn set(_enabled: bool) -> Result<(), String> {
        Err("autostart unsupported on this platform".to_string())
    }

    pub(super) fn is_enabled() -> bool {
        false
    }
}

pub fn sync_autostart(enabled: bool) -> Result<(), String> {
    if is_autostart_enabled() != enabled {
        return set_autostart(enabled);
    }
    #[cfg(target_os = "macos")]
    if enabled {
        return autostart::repair_plist(&autostart::plist_path()?);
    }
    Ok(())
}

pub fn set_autostart(enabled: bool) -> Result<(), String> {
    autostart::set(enabled)
}

pub fn is_autostart_enabled() -> bool {
    autostart::is_enabled()
}

pub fn is_opened_at_login() -> bool {
    std::env::args_os().any(|arg| arg == AUTOSTART_LOGIN_ARG)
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
    #[cfg(target_os = "macos")]
    {
        objc2::rc::autoreleasepool(|_| {
            use objc2_app_kit::{NSPasteboard, NSPasteboardTypeString};
            let pb = NSPasteboard::generalPasteboard();
            // SAFETY: NSPasteboardTypeString is a static AppKit NSString constant
            let kind = unsafe { NSPasteboardTypeString };
            pb.stringForType(kind).map(|s| s.to_string())
        })
    }
    #[cfg(target_os = "windows")]
    {
        read_windows_clipboard_text()
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        None
    }
}

#[cfg(target_os = "windows")]
fn read_windows_clipboard_text() -> Option<String> {
    use std::ptr;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, GetClipboardData, OpenClipboard,
    };
    use windows_sys::Win32::System::Memory::{GlobalLock, GlobalUnlock};

    const CF_UNICODETEXT: u32 = 13;

    struct ClipboardGuard;
    impl Drop for ClipboardGuard {
        fn drop(&mut self) {
            // SAFETY: clipboard was successfully opened by OpenClipboard
            unsafe {
                let _ = CloseClipboard();
            }
        }
    }

    let mut opened = false;
    for attempt in 0..5 {
        // SAFETY: NULL hwnd opens the system clipboard for the current task
        if unsafe { OpenClipboard(ptr::null_mut()) } != 0 {
            opened = true;
            break;
        }
        if attempt < 4 {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    if !opened {
        return None;
    }
    let _cb_guard = ClipboardGuard;
    // SAFETY: clipboard is open; handle remains valid until CloseClipboard
    let handle = unsafe { GetClipboardData(CF_UNICODETEXT) };
    if handle.is_null() {
        return None;
    }
    // SAFETY: CF_UNICODETEXT handle is a global memory block containing NUL-terminated UTF-16
    let locked = unsafe { GlobalLock(handle) };
    if locked.is_null() {
        return None;
    }
    let wide_ptr = locked.cast::<u16>();
    let mut len = 0usize;
    const MAX_CHARS: usize = 64 * 1024;
    // SAFETY: CF_UNICODETEXT data is NUL-terminated UTF-16 while locked
    unsafe {
        while len < MAX_CHARS && *wide_ptr.add(len) != 0 {
            len += 1;
        }
    }
    // SAFETY: wide_ptr..wide_ptr+len is valid locked UTF-16 memory
    let slice = unsafe { std::slice::from_raw_parts(wide_ptr, len) };
    let text = String::from_utf16_lossy(slice);
    // SAFETY: handle was locked by GlobalLock above
    unsafe {
        let _ = GlobalUnlock(handle);
    }
    Some(text)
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
    launch(parsed.as_str().as_ref())
}

pub fn open_url_detached(url: &'static str) {
    let _ = std::thread::Builder::new()
        .name("risuko-open".into())
        .spawn(move || {
            let _ = open_url(url);
        });
}

pub fn open_path(path: &Path) -> Result<(), String> {
    if !path.is_absolute() {
        return Err("Path must be absolute".to_string());
    }
    #[cfg(target_os = "windows")]
    let path = &shell_path(path);
    launch(path.as_os_str())
}

// ShellExecute can run `name.exe` for a folder `name` given without a trailing separator
#[cfg(target_os = "windows")]
fn shell_path(path: &Path) -> PathBuf {
    let path: PathBuf = path.components().collect();
    if path.is_dir() {
        path.join("")
    } else {
        path
    }
}

#[cfg(not(target_os = "windows"))]
fn launch(target: &std::ffi::OsStr) -> Result<(), String> {
    open::that_detached(target).map_err(|e| e.to_string())
}

// open::that_detached starts PowerShell, and its ShellExecute feature treats folders differently
#[cfg(target_os = "windows")]
fn launch(target: &std::ffi::OsStr) -> Result<(), String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Foundation::ERROR_CANCELLED;
    use windows_sys::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let _com = ComApartment::enter();
    let wide: Vec<u16> = target.encode_wide().chain(std::iter::once(0)).collect();
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC,
        lpFile: wide.as_ptr(),
        nShow: SW_SHOWNORMAL,
        ..SHELLEXECUTEINFOW::default()
    };
    // SAFETY: info is initialised and lpFile is NUL-terminated UTF-16 that outlives the call
    if unsafe { ShellExecuteExW(&mut info) } != 0 {
        return Ok(());
    }
    let err = std::io::Error::last_os_error();
    // the user dismissed the elevation or security prompt
    if err.raw_os_error() == Some(ERROR_CANCELLED as i32) {
        return Ok(());
    }
    Err(err.to_string())
}

#[cfg(target_os = "windows")]
struct ComApartment(bool);

#[cfg(target_os = "windows")]
impl ComApartment {
    fn enter() -> Self {
        use windows_sys::Win32::System::Com::{
            CoInitializeEx, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
        };
        let flags = (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32;
        // SAFETY: the reserved pointer is null; a successful call is balanced in drop
        Self(unsafe { CoInitializeEx(std::ptr::null(), flags) } >= 0)
    }
}

#[cfg(target_os = "windows")]
impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx on this thread
            unsafe { windows_sys::Win32::System::Com::CoUninitialize() }
        }
    }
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
        let _com = ComApartment::enter();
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

static NOTIFY_SEQ: AtomicU64 = AtomicU64::new(1);

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn notification_folders() -> &'static Mutex<HashMap<String, String>> {
    static MAP: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

pub fn install_notification_handler(cx: &mut App) {
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    {
        cx.on_system_notification_response(|response, cx| {
            let folder = notification_folders()
                .lock()
                .ok()
                .and_then(|mut map| map.remove(response.tag.as_ref()));
            if let Some(folder) = folder {
                cx.background_executor()
                    .spawn(async move {
                        let _ = reveal_in_folder(Path::new(&folder));
                    })
                    .detach();
            }
        });
    }
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    {
        let _ = cx;
    }
}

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
        let seq = NOTIFY_SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("risuko-{}-{seq}", std::process::id());
        let notif = Notification::new(title)
            .body(body)
            .icon(PortalIcon::with_names(["app.risuko.Risuko"]));
        return proxy
            .add_notification(&id, notif)
            .await
            .map_err(|e| e.to_string());
    }
    linux_notifications::send(title, &escape_pango_markup(body), folder_path)
        .await
        .map_err(|e| e.to_string())
}

#[cfg(any(target_os = "linux", test))]
#[derive(Default)]
struct ClickTargets {
    daemon: String,
    folders: BTreeMap<u32, String>,
}

#[cfg(any(target_os = "linux", test))]
impl ClickTargets {
    fn insert(&mut self, daemon: &str, id: u32, folder: String) {
        // a restarted daemon numbers its notifications from the start again
        if self.daemon != daemon {
            self.folders.clear();
            self.daemon = daemon.to_string();
        }
        self.folders.insert(id, folder);
        if self.folders.len() > 1024 {
            self.folders.pop_first();
        }
    }

    fn take(&mut self, daemon: &str, id: u32, action: Option<&str>) -> Option<String> {
        if daemon != self.daemon || action.is_some_and(|a| a != "default") {
            return None;
        }
        let folder = self.folders.remove(&id);
        action.and(folder)
    }
}

// one connection for every notification; GNOME sends the click signals to the sender only
#[cfg(target_os = "linux")]
mod linux_notifications {
    use std::collections::HashMap;
    use std::path::Path;
    use std::sync::{Arc, Mutex};

    use ashpd::zbus::{self, message::Type, zvariant::Value};
    use futures_lite::StreamExt as _;

    use super::ClickTargets;

    const SERVICE: &str = "org.freedesktop.Notifications";
    const PATH: &str = "/org/freedesktop/Notifications";

    #[derive(Clone)]
    struct Notifier {
        connection: zbus::Connection,
        targets: Arc<Mutex<ClickTargets>>,
        listener: Option<tokio::task::AbortHandle>,
    }

    async fn notifier() -> zbus::Result<Notifier> {
        static NOTIFIER: tokio::sync::Mutex<Option<Notifier>> = tokio::sync::Mutex::const_new(None);
        let mut slot = NOTIFIER.lock().await;
        // the listener only ends with its connection
        let alive = slot
            .take()
            .filter(|n| !n.listener.as_ref().is_some_and(|l| l.is_finished()));
        let notifier = match alive {
            Some(notifier) => notifier,
            None => connect().await?,
        };
        Ok(slot.insert(notifier).clone())
    }

    async fn connect() -> zbus::Result<Notifier> {
        let connection = zbus::Connection::session().await?;
        let targets = Arc::<Mutex<ClickTargets>>::default();
        let rule = zbus::MatchRule::builder()
            .msg_type(Type::Signal)
            .path(PATH)?
            .interface(SERVICE)?
            .build();
        // subscribes before the first Notify; without it notifications are still shown
        let listener = match zbus::MessageStream::for_match_rule(rule, &connection, None).await {
            Ok(signals) => Some(tokio::spawn(listen(signals, targets.clone())).abort_handle()),
            Err(err) => {
                tracing::warn!("Notification clicks unavailable: {err}");
                None
            }
        };
        Ok(Notifier {
            connection,
            targets,
            listener,
        })
    }

    async fn listen(mut signals: zbus::MessageStream, targets: Arc<Mutex<ClickTargets>>) {
        while let Some(Ok(message)) = signals.next().await {
            let header = message.header();
            let (Some(daemon), Some(member)) = (header.sender(), header.member()) else {
                continue;
            };
            let body = message.body();
            let (id, action) = match member.as_str() {
                "ActionInvoked" => match body.deserialize::<(u32, String)>() {
                    Ok((id, action)) => (id, Some(action)),
                    Err(_) => continue,
                },
                "NotificationClosed" => match body.deserialize::<(u32, u32)>() {
                    Ok((id, _)) => (id, None),
                    Err(_) => continue,
                },
                _ => continue,
            };
            let folder = targets
                .lock()
                .ok()
                .and_then(|mut t| t.take(daemon.as_str(), id, action.as_deref()));
            if let Some(folder) = folder {
                tokio::task::spawn_blocking(move || {
                    let _ = super::reveal_in_folder(Path::new(&folder));
                });
            }
        }
    }

    pub(super) async fn send(title: &str, body: &str, folder: Option<String>) -> zbus::Result<()> {
        let notifier = notifier().await?;
        let actions: &[&str] = if folder.is_some() {
            &["default", "Open"]
        } else {
            &[]
        };
        let reply = notifier
            .connection
            .call_method(
                Some(SERVICE),
                PATH,
                Some(SERVICE),
                "Notify",
                &(
                    "Risuko",
                    0_u32,
                    "app.risuko.Risuko",
                    title,
                    body,
                    actions,
                    HashMap::<&str, Value<'_>>::new(),
                    -1_i32,
                ),
            )
            .await?;
        let header = reply.header();
        if let (Some(folder), Some(daemon)) = (folder, header.sender()) {
            let id = reply.body().deserialize::<u32>()?;
            if let Ok(mut targets) = notifier.targets.lock() {
                targets.insert(daemon.as_str(), id, folder);
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "macos")]
fn running_in_macos_app_bundle() -> bool {
    std::env::current_exe()
        .ok()
        .is_some_and(|p| p.to_string_lossy().contains(".app/Contents/MacOS/"))
}

#[cfg(any(target_os = "macos", target_os = "windows"))]
fn record_notification_folder(tag: &str, folder_path: Option<String>) {
    let Some(folder) = folder_path else {
        return;
    };
    if let Ok(mut map) = notification_folders().lock() {
        if map.len() >= 64 {
            map.clear();
        }
        map.insert(tag.to_string(), folder);
    }
}

pub fn show_os_notification(
    core: &std::sync::Arc<risuko_core::RisukoCore>,
    title: String,
    body: String,
    folder_path: Option<String>,
    cx: &mut App,
) {
    #[cfg(target_os = "linux")]
    {
        let _ = cx;
        crate::ui::spawn_on_core(core, |_| async move {
            if let Err(err) = send_linux_notification(&title, &body, folder_path).await {
                tracing::warn!("Desktop notification failed: {err}");
            }
        });
    }
    #[cfg(target_os = "macos")]
    {
        if running_in_macos_app_bundle() {
            let seq = NOTIFY_SEQ.fetch_add(1, Ordering::Relaxed);
            let tag = format!("risuko-notify-{seq}");
            record_notification_folder(&tag, folder_path);
            cx.show_system_notification(SystemNotification {
                tag: tag.into(),
                title: title.into(),
                body: body.into(),
                actions: Vec::new(),
            });
            return;
        }
        let _ = folder_path;
        crate::ui::spawn_on_core(core, |_| async move {
            let _ = tokio::task::spawn_blocking(move || {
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
            })
            .await;
        });
        let _ = cx;
    }
    #[cfg(target_os = "windows")]
    {
        let _ = core;
        let seq = NOTIFY_SEQ.fetch_add(1, Ordering::Relaxed);
        let tag = format!("risuko-notify-{seq}");
        record_notification_folder(&tag, folder_path);
        cx.show_system_notification(SystemNotification {
            tag: tag.into(),
            title: title.into(),
            body: body.into(),
            actions: Vec::new(),
        });
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    {
        let _ = (core, title, body, folder_path, cx);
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
    use super::{validate_external_url, ClickTargets};

    #[test]
    fn notification_clicks_open_only_their_own_folder() {
        let mut targets = ClickTargets::default();
        targets.insert(":1.5", 1, "/a".into());
        targets.insert(":1.5", 2, "/b".into());
        assert_eq!(targets.take(":1.9", 1, Some("default")), None);
        assert_eq!(targets.take(":1.5", 1, Some("other")), None);
        assert_eq!(
            targets.take(":1.5", 1, Some("default")).as_deref(),
            Some("/a")
        );
        assert_eq!(targets.take(":1.5", 2, None), None);
        assert!(targets.folders.is_empty());

        for id in 0..2000 {
            targets.insert(":1.5", id, "/c".into());
        }
        assert_eq!(targets.folders.len(), 1024);
        targets.insert(":1.7", 1, "/d".into());
        assert_eq!(targets.folders.len(), 1);
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn folders_are_launched_with_a_trailing_separator() {
        let dir = std::env::temp_dir();
        let forward = dir.to_string_lossy().replace('\\', "/");
        let launched = super::shell_path(std::path::Path::new(forward.trim_end_matches('/')));
        let launched = launched.to_string_lossy();
        assert!(launched.ends_with('\\') && !launched.contains('/'));
    }

    #[test]
    fn validate_external_url_allows_only_http_and_https() {
        assert!(validate_external_url("https://risuko.app/docs").is_ok());
        assert!(validate_external_url("http://example.com").is_ok());
        assert!(validate_external_url("file:///etc/passwd").is_err());
        assert!(validate_external_url("javascript:alert(1)").is_err());
        assert!(validate_external_url("not a url").is_err());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_autostart_associates_app_and_escapes_path() {
        use plist::{Dictionary, Value};

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("LaunchAgents/Risuko.plist");
        let exe = "/Applications/R&D/Risuko.app/Contents/MacOS/Risuko";
        super::autostart::install(&file, exe).unwrap();
        let agent: Dictionary = plist::from_file(file).unwrap();
        assert_eq!(agent["Label"], Value::from("Risuko"));
        assert_eq!(
            agent["AssociatedBundleIdentifiers"],
            Value::Array(vec!["app.risuko.Risuko".into()])
        );
        assert_eq!(
            agent["ProgramArguments"],
            Value::Array(vec![exe.into(), "--opened-at-login=1".into()])
        );
        assert_eq!(agent["RunAtLoad"], Value::from(true));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_autostart_repairs_only_missing_association_once() {
        use std::fs;
        use std::os::unix::fs::MetadataExt;

        use plist::{Dictionary, Value};

        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("Risuko.plist");
        for association in ["", "<key>AssociatedBundleIdentifiers</key><array></array>"] {
            let old = format!(
                r#"<plist version="1.0"><dict>
                <key>Label</key><string>Risuko</string>{association}
                <key>ProgramArguments</key><array>
                <string>/Applications/Risuko.app/Contents/MacOS/Risuko</string>
                <string>--opened-at-login=1</string></array>
                <key>RunAtLoad</key><true/><key>Disabled</key><true/>
                </dict></plist>"#
            );
            fs::write(&file, old).unwrap();
            let mut expected: Dictionary = plist::from_file(&file).unwrap();
            expected.insert(
                "AssociatedBundleIdentifiers".into(),
                Value::Array(vec!["app.risuko.Risuko".into()]),
            );
            super::autostart::repair_plist(&file).unwrap();
            let repaired: Dictionary = plist::from_file(&file).unwrap();
            assert_eq!(repaired, expected);
            let inode = fs::metadata(&file).unwrap().ino();
            super::autostart::repair_plist(&file).unwrap();
            assert_eq!(fs::metadata(&file).unwrap().ino(), inode);
        }
    }
}
